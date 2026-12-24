// SPDX-License-Identifier: Apache-2.0
//! Keeps one account open and answers on a private socket.
//!
//! It reads the key once, at its start. So it can start before a player with
//! network control and stay, although the account file is not opened then. Nobody
//! gets the key, the address or a connection from it: only names, and copies.

use super::{
    cache::{self, Cache, Label},
    episodes, explain, items, libraries, plain,
    shelf::{self, Rows},
    Problem, INTERNAL, TOO_SLOW, USAGE,
};
use crate::{
    audiobookshelf::{Client, Error, Id, Originals, Target, Track},
    local_player::{
        owner::NO_RUNTIME,
        protocol::{current_user, socket_directory, IO_LIMIT, MAX_REQUEST, MAX_RESPONSE},
        server::Socket,
    },
};
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    borrow::Cow,
    cell::Cell,
    ffi::OsStr,
    fs::File,
    os::{
        linux::net::SocketAddrExt,
        unix::{
            ffi::OsStrExt,
            net::{SocketAddr, UnixDatagram},
        },
    },
    path::PathBuf,
    sync::PoisonError,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, oneshot, Mutex, MutexGuard},
    time::{sleep, timeout},
};

/// Beside the player's own socket, but in a folder that only a service locks.
const FOLDER: &str = "source";
const SOCKET: &str = "source.sock";
const MAX_CONNECTIONS: usize = 8;

const RUNNING: Problem = "A source service is running already.";
pub(super) const NOT_RUNNING: Problem = "\
No source service is running for this user. Start one with \"player source serve\",
or name the account with --account.";
const ENDED: Problem = "\
The source service gave no usable answer. It may have stopped, or be of another
version than this command. Restart it.";
/// A device waits for 5 seconds, and the player needs a part of them.
const DEVICE_LIMIT: Duration = Duration::from_secs(3);
/// The part of it for others who ask the server.
const ASKING_LIMIT: Duration = Duration::from_secs(1);
/// For whoever asks how things are, and does not want to wait long.
const CHECK_LIMIT: Duration = Duration::from_secs(5);
/// While somebody follows a copy.
const PROGRESS_EVERY: Duration = Duration::from_secs(5);
pub(super) const UNREACHABLE: shelf::Refusal = "source_unavailable";
/// And the part for the server itself. Better a copy without its place than nothing.
const SERVER_LIMIT: Duration = Duration::from_millis(1_700);
const COPYING: Problem = "Another copy is being made. Wait until it is done.";

#[derive(Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Request {
    /// Whether the server can be reached and accepts the key. Names nothing.
    Check {},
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
    /// The copy for a path of `shelf`. If there is none yet and it is to `begin`, it
    /// goes on after the answer, which is a refusal.
    Ready {
        path: String,
        begin: bool,
    },
    /// The same, but answered once the copy is complete, with its progress before. It
    /// ends if the client leaves.
    Follow {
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
    /// It is not copied yet.
    Missing {},
    Percent(u8),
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
    // The key was read before, so a player may start now.
    tell_systemd();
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

/// If this runs as a service of the type `notify`. Nobody else needs it.
fn tell_systemd() {
    let Some(name) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let address = match name.as_bytes() {
        [b'@', name @ ..] => SocketAddr::from_abstract_name(name),
        path => SocketAddr::from_pathname(OsStr::from_bytes(path)),
    };
    // If this fails, systemd gives up by itself after a while, and says so.
    let _ = address.and_then(|address| {
        let socket = UnixDatagram::unbound()?;
        // It never waits here, whoever listens there.
        socket.set_nonblocking(true)?;
        socket.send_to_addr(b"READY=1", &address)
    });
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
        if let Request::Follow { path } = &request {
            return self.follow(stream.into_inner(), path).await;
        }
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
            Ok(originals) => {
                let done = Cell::default();
                self.cache.get(&target, &originals, &done).await.is_ok()
            }
            Err(_) => false,
        };
        if !copied {
            *self.lock_failed() = Some(target);
        }
    }

    fn lock_failed(&self) -> std::sync::MutexGuard<'_, Option<Target>> {
        self.failed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn follow(&self, stream: UnixStream, path: &str) {
        let (mut read, mut write) = stream.into_split();
        let (done, total) = (Cell::new(0_u64), Cell::new(None));
        let mut copy = std::pin::pin!(self.copy_for(path, &done, &total));
        let mut told: Option<(u8, Instant)> = None;
        let mut more = [0];
        let mut send = async |answer: &Answer| {
            let Ok(mut line) = serde_json::to_vec(answer) else {
                return false;
            };
            line.push(b'\n');
            matches!(timeout(IO_LIMIT, write.write_all(&line)).await, Ok(Ok(())))
        };
        loop {
            tokio::select! {
                copied = &mut copy => {
                    let answer = copied.map_or_else(
                        |name| Answer::Refused(name.to_owned()),
                        Answer::Copy,
                    );
                    send(&answer).await;
                    return;
                }
                _ = read.read(&mut more) => return,
                () = sleep(Duration::from_secs(1)) => {
                    let Some(total) = total.get().filter(|total| *total > 0) else {
                        continue;
                    };
                    let percent = (done.get().saturating_mul(100) / total).min(100) as u8;
                    let due = told.is_none_or(|(last, at)| {
                        last != percent && at.elapsed() >= PROGRESS_EVERY
                    });
                    if due {
                        if !send(&Answer::Percent(percent)).await {
                            return;
                        }
                        told = Some((percent, Instant::now()));
                    }
                }
            }
        }
    }

    async fn copy_for(
        &self,
        path: &str,
        done: &Cell<u64>,
        total: &Cell<Option<u64>>,
    ) -> Result<Copy, shelf::Refusal> {
        let (target, file) = shelf::target(path)?;
        let originals = {
            let _asking = self.asking.lock().await;
            self.client.resumable(target.clone()).await
        };
        let originals = originals.map_err(|error| match shelf::refusal(error) {
            shelf::BUSY | shelf::FAILED => UNREACHABLE,
            refusal => refusal,
        })?;
        let file = chosen(originals.tracks(), file)?;
        shelf::check(originals.tracks())?;
        total.set(originals.bytes());
        let _copying = self.copying.lock().await;
        let name = self.cache.get(&target, &originals, done).await;
        Ok(Copy {
            name: name.map_err(cache::refusal)?,
            file,
            start: place(&originals),
        })
    }

    async fn browse(&self, path: &str) -> Result<Rows, shelf::Refusal> {
        if let Some(copies) = shelf::list_copies(&self.cache, path).await {
            return copies;
        }
        let listed = match self.asking().await {
            Some(_asking) => {
                let list = shelf::list(self.client, &self.cache, path);
                let list = timeout(SERVER_LIMIT, list).await;
                list.unwrap_or(Err(shelf::FAILED))
            }
            None => Err(shelf::BUSY),
        };
        match listed {
            Err(refusal) if refusal == shelf::FAILED => {
                let known = shelf::list_without_server(&self.cache, path).await;
                known.ok_or(refusal)
            }
            listed => listed,
        }
    }

    /// Asked in time for a device, or not at all.
    async fn resumable(&self, target: &Target) -> Result<Originals<'_>, shelf::Refusal> {
        let _asking = self.asking().await.ok_or(shelf::BUSY)?;
        let asked = timeout(SERVER_LIMIT, self.client.resumable(target.clone())).await;
        asked.map_or(Err(shelf::FAILED), |found| found.map_err(shelf::refusal))
    }

    /// A copy that was chosen as such, or because the server does not answer.
    fn copy_of(
        &self,
        name: String,
        label: &Label,
        file: Option<Id>,
        start: Option<(usize, u64)>,
    ) -> Result<Answer, shelf::Refusal> {
        let file = match file {
            Some(file) => {
                let mut files = label.files.iter();
                let index = files.position(|(id, _)| id == file.as_str());
                Some(index.ok_or("not_found")? + 1)
            }
            None => None,
        };
        if !self.cache.is_here(&name) {
            return Err("not_found");
        }
        Ok(Answer::Copy(Copy { name, file, start }))
    }

    async fn ready(&self, path: &str, begin: bool) -> Result<Answer, shelf::Refusal> {
        if let Some((name, file)) = shelf::copy(path) {
            let label = self.cache.label(&name).await.ok_or("not_found")?;
            // Only for the place at which the account stopped.
            let start = match label.target().filter(|_| file.is_none()) {
                Some(target) => self.resumable(&target).await.ok().and_then(|originals| {
                    let same = Cache::is_of(&name, &target, &originals);
                    place(&originals).filter(|_| same)
                }),
                None => None,
            };
            return self.copy_of(name, &label, file, start);
        }
        let (target, file) = shelf::target(path)?;
        let originals = match self.resumable(&target).await {
            Ok(originals) => originals,
            // Whoever can wait for a copy can wait for its turn, too.
            Err(shelf::BUSY) if !begin => return Ok(Answer::Missing {}),
            Err(shelf::FAILED) => {
                let mut labels = self.cache.labels().await.into_iter();
                let found = labels.find(|(_, label)| label.is_for(&target));
                let (name, label) = found.ok_or(shelf::FAILED)?;
                return self.copy_of(name, &label, file, None);
            }
            Err(refusal) => return Err(refusal),
        };
        let tracks = originals.tracks();
        let number = chosen(tracks, file)?;
        shelf::check(tracks)?;
        if let Some(name) = self.cache.find(&target, &originals) {
            let start = place(&originals);
            return Ok(Answer::Copy(Copy {
                name,
                file: number,
                start,
            }));
        }
        if !begin {
            return Ok(Answer::Missing {});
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
            Request::Browse { path } => self.browse(&path).await.map_or_else(refused, Answer::Rows),
            Request::Ready { path, begin } => {
                self.ready(&path, begin).await.unwrap_or_else(refused)
            }
            Request::Copy { item, episode } => Answer::Copy(self.copy_now(item, episode).await?),
            Request::Check {} => Answer::Text(self.check().await?),
            request => Answer::Text(self.text(request).await?),
        })
    }

    async fn check(&self) -> Result<String, Problem> {
        let answer = timeout(CHECK_LIMIT, async {
            let _asking = self.asking.lock().await;
            self.client.libraries().await
        });
        let answer = answer.await.map_err(|_| TOO_SLOW)?;
        answer.map_err(explain)?;
        Ok("The server answers and accepts the API key.\n".to_owned())
    }

    async fn text(&self, request: Request) -> Result<String, Problem> {
        let _asking = self.asking.lock().await;
        let id = |id: &str| Id::new(id).map_err(|_| USAGE);
        match request {
            Request::Libraries {} => libraries(self.client).await,
            Request::Items { library, page } => items(self.client, &id(&library)?, page).await,
            Request::Episodes { podcast } => episodes(self.client, &id(&podcast)?).await,
            Request::Check {}
            | Request::Copy { .. }
            | Request::Browse { .. }
            | Request::Ready { .. }
            | Request::Follow { .. } => Err(INTERNAL),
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
                self.cache
                    .get(&target, &originals, &Cell::default())
                    .await?
            }
        };
        Ok(Copy {
            name,
            file: None,
            start: place(&originals),
        })
    }
}

/// Counted from 1.
fn chosen(tracks: &[Track], file: Option<Id>) -> Result<Option<usize>, shelf::Refusal> {
    let Some(file) = file else {
        return Ok(None);
    };
    let index = tracks.iter().position(|track| track.id == file);
    Ok(Some(index.ok_or("not_found")? + 1))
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
    // Longer than the service itself takes for that.
    let limit = matches!(request, Request::Check {}).then_some(CHECK_LIMIT * 2);
    match exchange(request, limit)? {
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
pub(in crate::local_player) fn ready(
    path: &str,
    begin: bool,
) -> Result<Option<Copy>, &'static str> {
    let path = path.to_owned();
    match exchange(&Request::Ready { path, begin }, Some(DEVICE_LIMIT)) {
        Ok(Answer::Copy(copy)) => Ok(Some(copy)),
        Ok(Answer::Missing {}) => Ok(None),
        answer => Err(refused(answer)),
    }
}

/// Waits for the copy of such a path, however long that takes, and tells of its progress
/// or every 5 seconds. `None` if the sender of `ended` was dropped, which also ends the
/// copy.
pub(in crate::local_player) fn follow(
    path: &str,
    mut ended: oneshot::Receiver<()>,
    tell: impl Fn(Option<u8>),
) -> Option<Result<Copy, &'static str>> {
    let lost = Some(Err(UNREACHABLE));
    let (Ok(user), Ok(folder)) = (current_user(), folder()) else {
        return lost;
    };
    let path = path.to_owned();
    let Ok(mut line) = serde_json::to_vec(&Request::Follow { path }) else {
        return lost;
    };
    line.push(b'\n');
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let Ok(runtime) = runtime else {
        return lost;
    };
    let talk = async {
        let mut stream = UnixStream::connect(folder.join(SOCKET)).await.ok()?;
        if !stream.peer_cred().is_ok_and(|peer| peer.uid() == user) {
            return None;
        }
        stream.write_all(&line).await.ok()?;
        let mut lines = BufReader::new(stream.take(MAX_RESPONSE)).lines();
        loop {
            let line = tokio::select! {
                line = lines.next_line() => line.ok()??,
                () = sleep(PROGRESS_EVERY) => {
                    tell(None);
                    continue;
                }
            };
            match serde_json::from_str(&line).ok()? {
                Answer::Percent(percent) => tell(Some(percent.min(100))),
                Answer::Copy(copy) => return Some(Ok(copy)),
                Answer::Refused(name) => return Some(Err(known(&name).unwrap_or(UNREACHABLE))),
                _ => return None,
            }
        }
    };
    runtime.block_on(async {
        tokio::select! {
            _ = &mut ended => None,
            copied = talk => copied.or(lost),
        }
    })
}

fn refused(answer: Result<Answer, Problem>) -> &'static str {
    let Ok(Answer::Refused(name)) = answer else {
        return shelf::FAILED;
    };
    known(&name).unwrap_or(shelf::FAILED)
}

fn known(name: &str) -> Option<&'static str> {
    let known = [
        "not_found",
        "nothing_playable",
        "unsupported_type",
        "source_no_space",
        UNREACHABLE,
        shelf::BUSY,
        shelf::FAILED,
    ];
    known.into_iter().find(|known| *known == name)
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
