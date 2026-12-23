// SPDX-License-Identifier: Apache-2.0
//! Keeps one account open and answers on a private socket.
//!
//! It reads the key once, at its start. So it can start before a player with
//! network control and stay, although the account file is not opened then. Nobody
//! gets the key, the address or a connection from it: only names, and copies.

use super::{cache::Cache, episodes, items, libraries, plain, Problem, INTERNAL, USAGE};
use crate::{
    audiobookshelf::{Client, Id, Target},
    local_player::{
        owner::NO_RUNTIME,
        protocol::{current_user, socket_directory, IO_LIMIT, MAX_REQUEST, MAX_RESPONSE},
        server::Socket,
    },
};
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{borrow::Cow, fs::File, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::Mutex,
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
const ENDED: Problem = "The source service gave no usable answer. It may have stopped.";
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
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Answer {
    Text(String),
    Problem(String),
}

struct Service<'a> {
    client: &'a Client,
    /// Locked while a copy is being made.
    cache: Mutex<Cache>,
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
    let service = Service {
        client,
        cache: Mutex::new(cache),
        user: place.user,
    };
    // Whoever comes while all are busy waits in the kernel.
    let mut connections = FuturesUnordered::new();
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
            Ok(text) => Answer::Text(text),
            Err(problem) => Answer::Problem(problem.into()),
        };
        if let Ok(mut line) = serde_json::to_vec(&answer) {
            line.push(b'\n');
            let _ = timeout(IO_LIMIT, stream.get_mut().write_all(&line)).await;
        }
    }

    async fn carry_out(&self, request: Request) -> Result<String, Problem> {
        let id = |id: &str| Id::new(id).map_err(|_| USAGE);
        match request {
            Request::Libraries {} => libraries(self.client).await,
            Request::Items { library, page } => items(self.client, &id(&library)?, page).await,
            Request::Episodes { podcast } => episodes(self.client, &id(&podcast)?).await,
            Request::Copy { item, episode } => {
                let target = match episode {
                    Some(episode) => Target::episode(id(&item)?, id(&episode)?),
                    None => Target::book(id(&item)?),
                };
                let mut cache = self.cache.try_lock().map_err(|_| COPYING)?;
                cache.get(self.client, target).await
            }
        }
    }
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

/// Waits for as long as a copy takes. Leaving earlier ends it.
pub(super) fn ask(request: &Request) -> Result<String, Cow<'static, str>> {
    let user = current_user().map_err(|_| INTERNAL)?;
    let path = folder()?.join(SOCKET);
    let mut line = serde_json::to_vec(request).map_err(|_| INTERNAL)?;
    line.push(b'\n');
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| INTERNAL)?;
    let answer = runtime.block_on(async {
        let mut stream = UnixStream::connect(path).await.map_err(|_| NOT_RUNNING)?;
        if !stream.peer_cred().is_ok_and(|peer| peer.uid() == user) {
            return Err(NOT_RUNNING);
        }
        stream.write_all(&line).await.map_err(|_| ENDED)?;
        read_line(&mut BufReader::new(stream), MAX_RESPONSE)
            .await
            .ok_or(ENDED)
    })?;
    match answer {
        Answer::Text(text) => Ok(text),
        // Its lines are kept, and nothing else that could control a terminal.
        Answer::Problem(problem) => {
            let lines: Vec<_> = problem.lines().map(plain).collect();
            Err(lines.join("\n").into())
        }
    }
}
