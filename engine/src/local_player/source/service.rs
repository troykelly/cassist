// SPDX-License-Identifier: Apache-2.0
//! Keeps one account open and answers on a private socket.
//!
//! It reads the key once, at its start. So it can start before a player with
//! network control and stay, although the account file is not opened then. Nobody
//! gets the key, the address or a connection from it: only names, and copies.

use super::{
    cache::Cache,
    episodes, explain, items, libraries, plain,
    shelf::{self, Rows},
    Problem, INTERNAL, USAGE,
};
use crate::{
    audiobookshelf::{Client, Error, Id, Originals, Target},
    local_player::{
        owner::NO_RUNTIME,
        protocol::{current_user, socket_directory, IO_LIMIT, MAX_REQUEST, MAX_RESPONSE},
        server::Socket,
    },
};
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{borrow::Cow, fs::File, path::PathBuf, sync::PoisonError, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, Mutex, MutexGuard},
    time::{sleep, timeout},
};

/// Beside the player's own socket, but in a folder that only a service locks.
const FOLDER: &str = "source";
const SOCKET: &str = "source.sock";
const MAX_CONNECTIONS: usize = 8;

const RUNNING: Problem = "A source service is running already.";
const NOT_RUNNING: Problem = "\
No source service is running for this user. Start one with \"player source serve\",
or name the account with --account.";
const ENDED: Problem = "\
The source service gave no usable answer. It may have stopped, or be of another
version than this command. Restart it.";
/// A device waits for 5 seconds, and the player needs a part of them.
const DEVICE_LIMIT: Duration = Duration::from_secs(3);
/// The part of it for others who ask the server.
const ASKING_LIMIT: Duration = Duration::from_secs(1);
const COPYING: Problem = "Another copy is being made. Wait until it is done.";

#[derive(Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Request {
    Libraries {},
    Items {
        library: String,
        page: u32,
    },
    Episodes {
        podcast: String,
    },
    /// Answered once the copy is complete, with the name of its folder. It ends if
    /// the client leaves.
    Copy {
        item: String,
        episode: Option<String>,
    },
    /// For paired devices: one folder of `shelf`.
    Browse {
        path: String,
    },
    /// The copy for a path of `shelf`. If there is none yet, it is begun and goes on
    /// after the answer, which is a refusal.
    Ready {
        path: String,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Answer {
    Text(String),
    Problem(String),
    Rows(Rows),
    Copy(Copy),
    /// A name that the player knows.
    Refused(String),
}

/// What the player has to know of a copy.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::local_player) struct Copy {
    /// Of its folder.
    pub(in crate::local_player) name: String,
    /// Which file of it, from 1, if only one was chosen.
    pub(in crate::local_player) file: Option<usize>,
    /// Where the account stopped: the file, from 0, and the milliseconds in it.
    pub(in crate::local_player) start: Option<(usize, u64)>,
}

struct Service<'a> {
    client: &'a Client,
    cache: Cache,
    /// Locked while a copy is being made.
    copying: Mutex<()>,
    /// Locked while the server is asked for a list.
    asking: Mutex<()>,
    /// Copies to make while nobody waits for them.
    begin: mpsc::Sender<Target>,
    /// The last one of these that failed, until somebody was told.
    failed: std::sync::Mutex<Option<Target>>,
    user: u32,
}

fn folder() -> Result<PathBuf, Problem> {
    Ok(socket_directory(true).map_err(|_| NO_RUNTIME)?.join(FOLDER))
}

/// The one service of this user.
pub(super) struct Place {
    socket: PathBuf,
    user: u32,
    /// The kernel drops it with the process, so a socket that is left is stale.
    _lock: File,
}

impl Place {
    /// Not inside a runtime: see `current_user`.
    pub(super) fn take() -> Result<Self, Problem> {
        let folder = folder()?;
        match std::fs::create_dir(&folder) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(NO_RUNTIME)
            }
            _ => {}
        }
        let lock = File::open(&folder).map_err(|_| NO_RUNTIME)?;
        lock.try_lock().map_err(|_| RUNNING)?;
        Ok(Self {
            socket: folder.join(SOCKET),
            user: current_user().map_err(|_| INTERNAL)?,
            _lock: lock,
        })
    }
}

/// Runs until it is dropped, which ends every copy.
pub(super) async fn run(client: &Client, cache: Cache, place: Place) -> Result<String, Problem> {
    let socket = Socket::bind(place.socket.clone()).map_err(|_| NO_RUNTIME)?;
    let (begin, mut begun) = mpsc::channel(1);
    let service = Service {
        client,
        cache,
        copying: Mutex::default(),
        asking: Mutex::default(),
        begin,
        failed: std::sync::Mutex::default(),
        user: place.user,
    };
    // Whoever comes while all are busy waits in the kernel.
    let mut connections = FuturesUnordered::new();
    let mut copies = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = socket.listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                match accepted {
                    Ok((stream, _)) => connections.push(service.connection(stream)),
                    // For example, no free descriptors. Do not spin on a lasting error.
                    Err(_) => sleep(Duration::from_millis(100)).await,
                }
            }
            Some(()) = connections.next() => {}
            Some(target) = begun.recv(), if copies.is_empty() => copies.push(service.copy(target)),
            Some(()) = copies.next() => {}
        }
    }
}

impl Service<'_> {
    async fn connection(&self, stream: UnixStream) {
        if !stream.peer_cred().is_ok_and(|peer| peer.uid() == self.user) {
            return;
        }
        let mut stream = BufReader::new(stream);
        let read = timeout(IO_LIMIT, read_line(&mut stream, MAX_REQUEST as u64));
        let Ok(Some(request)) = read.await else {
            return;
        };
        let mut more = [0];
        let result = tokio::select! {
            result = self.carry_out(request) => result,
            // It has left, or does not keep to the protocol.
            _ = stream.read(&mut more) => return,
        };
        let answer = match result {
            Ok(answer) => answer,
            Err(problem) => Answer::Problem(problem.into()),
        };
        if let Ok(mut line) = serde_json::to_vec(&answer) {
            line.push(b'\n');
            let _ = timeout(IO_LIMIT, stream.get_mut().write_all(&line)).await;
        }
    }

    /// The client refuses a second request beside one that runs. Here they wait.
    async fn originals(&self, target: &Target) -> Result<Originals<'_>, Error> {
        let _asking = self.asking.lock().await;
        self.client.originals(target.clone()).await
    }

    /// For a device, which does not wait long. `None` if the server is still busy with
    /// somebody else's question.
    async fn asking(&self) -> Option<MutexGuard<'_, ()>> {
        timeout(ASKING_LIMIT, self.asking.lock()).await.ok()
    }

    async fn copy(&self, target: Target) {
        let _copying = self.copying.lock().await;
        let copied = match self.originals(&target).await {
            Ok(originals) => self.cache.get(&target, &originals).await.is_ok(),
            Err(_) => false,
        };
        if !copied {
            *self.lock_failed() = Some(target);
        }
    }

    fn lock_failed(&self) -> std::sync::MutexGuard<'_, Option<Target>> {
        self.failed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn ready(&self, path: &str) -> Result<Answer, shelf::Refusal> {
        let (target, file) = shelf::target(path)?;
        let originals = {
            let _asking = self.asking().await.ok_or(shelf::BUSY)?;
            self.client.resumable(target.clone()).await
        };
        let originals = originals.map_err(shelf::refusal)?;
        let tracks = originals.tracks();
        let number = match file {
            Some(file) => {
                let index = tracks.iter().position(|track| track.id == file);
                Some(index.ok_or("not_found")? + 1)
            }
            None => None,
        };
        shelf::check(tracks)?;
        if let Some(name) = self.cache.find(&target, &originals) {
            let start = place(&originals);
            return Ok(Answer::Copy(Copy {
                name,
                file: number,
                start,
            }));
        }
        let failed = self.lock_failed().take_if(|failed| *failed == target);
        if failed.is_some() {
            return Err(shelf::FAILED);
        }
        if self.copying.try_lock().is_ok() {
            // Full only if another one was begun just now.
            let _ = self.begin.try_send(target);
        }
        Err(shelf::BUSY)
    }

    async fn carry_out(&self, request: Request) -> Result<Answer, Problem> {
        let refused = |refusal: shelf::Refusal| Answer::Refused(refusal.to_owned());
        Ok(match request {
            Request::Browse { path } => {
                let Some(_asking) = self.asking().await else {
                    return Ok(refused(shelf::BUSY));
                };
                let list = shelf::list(self.client, &path).await;
                list.map_or_else(refused, Answer::Rows)
            }
            Request::Ready { path } => self.ready(&path).await.unwrap_or_else(refused),
            Request::Copy { item, episode } => Answer::Copy(self.copy_now(item, episode).await?),
            request => Answer::Text(self.text(request).await?),
        })
    }

    async fn text(&self, request: Request) -> Result<String, Problem> {
        let _asking = self.asking.lock().await;
        let id = |id: &str| Id::new(id).map_err(|_| USAGE);
        match request {
            Request::Libraries {} => libraries(self.client).await,
            Request::Items { library, page } => items(self.client, &id(&library)?, page).await,
            Request::Episodes { podcast } => episodes(self.client, &id(&podcast)?).await,
            Request::Copy { .. } | Request::Browse { .. } | Request::Ready { .. } => Err(INTERNAL),
        }
    }

    async fn copy_now(&self, item: String, episode: Option<String>) -> Result<Copy, Problem> {
        let id = |id: &str| Id::new(id).map_err(|_| USAGE);
        let target = match episode {
            Some(episode) => Target::episode(id(&item)?, id(&episode)?),
            None => Target::book(id(&item)?),
        };
        let originals = {
            let _asking = self.asking.lock().await;
            self.client
                .resumable(target.clone())
                .await
                .map_err(explain)?
        };
        let name = match self.cache.find(&target, &originals) {
            Some(name) => name,
            None => {
                let _copying = self.copying.try_lock().map_err(|_| COPYING)?;
                self.cache.get(&target, &originals).await?
            }
        };
        Ok(Copy {
            name,
            file: None,
            start: place(&originals),
        })
    }
}

fn place(originals: &Originals<'_>) -> Option<(usize, u64)> {
    let start = originals.start()?;
    Some((start.file, start.milliseconds))
}

async fn read_line<T: DeserializeOwned>(
    stream: &mut BufReader<UnixStream>,
    limit: u64,
) -> Option<T> {
    let mut line = Vec::new();
    stream.take(limit).read_until(b'\n', &mut line).await.ok()?;
    let line = line.strip_suffix(b"\n")?;
    serde_json::from_slice(line).ok()
}

pub(super) fn ask(request: &Request) -> Result<String, Cow<'static, str>> {
    match exchange(request, None)? {
        Answer::Text(text) => Ok(text),
        answer => Err(problem(answer)),
    }
}

/// Waits for as long as a copy takes. Leaving earlier ends it.
pub(super) fn copy(item: String, episode: Option<String>) -> Result<Copy, Cow<'static, str>> {
    match exchange(&Request::Copy { item, episode }, None)? {
        Answer::Copy(copy) => Ok(copy),
        answer => Err(problem(answer)),
    }
}

fn problem(answer: Answer) -> Cow<'static, str> {
    match answer {
        // Its lines are kept, and nothing else that could control a terminal.
        Answer::Problem(problem) => {
            let lines: Vec<_> = problem.lines().map(plain).collect();
            lines.join("\n").into()
        }
        _ => ENDED.into(),
    }
}

/// One folder of the server, for a paired device. Blocks, but not for long.
pub(in crate::local_player) fn browse(path: &str) -> Result<Rows, &'static str> {
    let path = path.to_owned();
    match exchange(&Request::Browse { path }, Some(DEVICE_LIMIT)) {
        Ok(Answer::Rows(rows)) => Ok(rows),
        answer => Err(refused(answer)),
    }
}

/// The copy for such a path. See `Request::Ready`.
pub(in crate::local_player) fn ready(path: &str) -> Result<Copy, &'static str> {
    let path = path.to_owned();
    match exchange(&Request::Ready { path }, Some(DEVICE_LIMIT)) {
        Ok(Answer::Copy(copy)) => Ok(copy),
        answer => Err(refused(answer)),
    }
}

fn refused(answer: Result<Answer, Problem>) -> &'static str {
    let Ok(Answer::Refused(name)) = answer else {
        return shelf::FAILED;
    };
    let known = [
        "not_found",
        "nothing_playable",
        "unsupported_type",
        shelf::BUSY,
    ];
    let found = known.into_iter().find(|known| *known == name);
    found.unwrap_or(shelf::FAILED)
}

/// Not inside a runtime: see `current_user`.
fn exchange(request: &Request, limit: Option<Duration>) -> Result<Answer, Problem> {
    let user = current_user().map_err(|_| INTERNAL)?;
    let path = folder()?.join(SOCKET);
    let mut line = serde_json::to_vec(request).map_err(|_| INTERNAL)?;
    line.push(b'\n');
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| INTERNAL)?;
    let talk = async {
        let mut stream = UnixStream::connect(path).await.map_err(|_| NOT_RUNNING)?;
        if !stream.peer_cred().is_ok_and(|peer| peer.uid() == user) {
            return Err(NOT_RUNNING);
        }
        stream.write_all(&line).await.map_err(|_| ENDED)?;
        read_line(&mut BufReader::new(stream), MAX_RESPONSE)
            .await
            .ok_or(ENDED)
    };
    runtime.block_on(async {
        match limit {
            Some(limit) => timeout(limit, talk).await.map_err(|_| ENDED)?,
            None => talk.await,
        }
    })
}
