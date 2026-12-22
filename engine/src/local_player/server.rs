// SPDX-License-Identifier: Apache-2.0
//! Same-user control server on a private Unix socket. It never uses a network.

use super::{
    audio::{Error, Opener, Player, State},
    library::{Library, Selection},
    protocol::{
        current_user, socket_directory, Request, Response, Skipped, StatusReport, COMMAND_LIMIT,
        IO_LIMIT, MAX_REQUEST, SOCKET,
    },
    ServeOptions,
};
use nix::fcntl::{Flock, FlockArg};
use std::{
    fs::{File, Permissions},
    io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    signal::unix::{signal, SignalKind},
    sync::{OwnedSemaphorePermit, Semaphore},
    task::{spawn_blocking, JoinSet},
    time::timeout,
};

/// Connections served at once. Others wait in the kernel's bounded backlog.
const MAX_CONNECTIONS: usize = 8;
/// Library calls at once. Fewer than the connections, so that hung storage
/// always leaves room for commands that do not touch it.
const LIBRARY_CALLS: usize = 4;

struct Shared {
    library: Arc<Library>,
    library_calls: Arc<Semaphore>,
    /// Empty once shutdown has begun.
    player: Mutex<Option<Player>>,
    user: u32,
}

pub(super) fn run(options: ServeOptions) -> Result<(), &'static str> {
    let library = Library::open(&options.library)?;
    let user = current_user()?;
    let directory = socket_directory(true)?;
    let lock = File::open(&directory).map_err(|_| "socket_unavailable")?;
    // The kernel drops this lock with the process, so it cannot become stale.
    let _lock = Flock::lock(lock, FlockArg::LockExclusiveNonblock).map_err(|(_, error)| {
        if error == nix::errno::Errno::EWOULDBLOCK {
            "already_running"
        } else {
            "socket_unavailable"
        }
    })?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "server_io")?;
    let result = runtime.block_on(serve(options, library, user, directory.join(SOCKET)));
    runtime.shutdown_background();
    result
}

async fn serve(
    options: ServeOptions,
    library: Library,
    user: u32,
    path: PathBuf,
) -> Result<(), &'static str> {
    // Install handlers before any child can exist.
    let handler = |kind| signal(kind).map_err(|_| "server_io");
    let mut terminate = handler(SignalKind::terminate())?;
    let mut interrupt = handler(SignalKind::interrupt())?;
    let mut hangup = handler(SignalKind::hangup())?;
    // Replaces an inherited SIG_IGN, under which the kernel would discard the
    // exit status of every child.
    let _child = handler(SignalKind::child())?;

    let library = Arc::new(library);
    let opener = opener(&library);
    let start = spawn_blocking(move || Player::start(options.audio, opener));
    let player = timeout(COMMAND_LIMIT, start)
        .await
        .map_err(|_| "timed_out")?
        .map_err(|_| "server_io")?
        .map_err(|error| error.category())?;
    let shared = Arc::new(Shared {
        library,
        library_calls: Arc::new(Semaphore::new(LIBRARY_CALLS)),
        player: Mutex::new(Some(player)),
        user,
    });

    let result = match Socket::bind(path) {
        Ok(socket) => {
            tokio::select! {
                () = accept(&socket.listener, &shared) => {}
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
                _ = hangup.recv() => {}
            }
            Ok(())
        }
        Err(error) => Err(error),
    };

    // A command still running finishes first; later ones find no player.
    let stop = spawn_blocking(move || {
        let mut player = lock_player(&shared);
        *player = None;
    });
    match timeout(COMMAND_LIMIT, stop).await {
        Ok(Ok(())) => result,
        _ => Err("shutdown_incomplete"),
    }
}

/// Opens each track of a folder when the player reaches it.
fn opener(library: &Arc<Library>) -> Opener {
    let library = Arc::clone(library);
    Arc::new(move |path: &str| library.track(path))
}

fn lock_player(shared: &Shared) -> std::sync::MutexGuard<'_, Option<Player>> {
    shared
        .player
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The listening socket, removed on drop if it is still the one bound here.
struct Socket {
    listener: UnixListener,
    path: PathBuf,
    identity: (u64, u64),
}

impl Socket {
    /// Call only while holding the directory lock: any socket found is stale.
    fn bind(path: PathBuf) -> Result<Self, &'static str> {
        match std::fs::symlink_metadata(&path) {
            Ok(found) if found.file_type().is_socket() => {
                std::fs::remove_file(&path).map_err(|_| "socket_unavailable")?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err("socket_refused"),
        }
        // The 0700 directory protects the socket until its own mode is set.
        let listener = UnixListener::bind(&path).map_err(|_| "socket_unavailable")?;
        let metadata = std::fs::symlink_metadata(&path).map_err(|_| "socket_unavailable")?;
        let socket = Self {
            listener,
            identity: (metadata.dev(), metadata.ino()),
            path,
        };
        std::fs::set_permissions(&socket.path, Permissions::from_mode(0o600))
            .map_err(|_| "socket_unavailable")?;
        Ok(socket)
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let ours = std::fs::symlink_metadata(&self.path)
            .is_ok_and(|found| (found.dev(), found.ino()) == self.identity);
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Runs until cancelled. Cancelling it closes every open connection.
async fn accept(listener: &UnixListener, shared: &Arc<Shared>) {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let Ok(permit) = Arc::clone(&permits).acquire_owned().await else {
            return;
        };
        match listener.accept().await {
            Ok((stream, _)) => {
                connections.spawn(connection(stream, Arc::clone(shared), Arc::new(permit)));
            }
            // For example, no free descriptors. Do not spin on a lasting error.
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

async fn connection(
    mut stream: UnixStream,
    shared: Arc<Shared>,
    permit: Arc<OwnedSemaphorePermit>,
) {
    if !stream
        .peer_cred()
        .is_ok_and(|peer| peer.uid() == shared.user)
    {
        return;
    }
    let request = timeout(IO_LIMIT, read_request(&mut stream))
        .await
        .unwrap_or(Err("request_timed_out"));
    let outcome = match request {
        Ok(request) => timeout(COMMAND_LIMIT, execute(&shared, &permit, request))
            .await
            .unwrap_or(Err("timed_out")),
        Err(error) => Err(error),
    };
    let response = outcome.unwrap_or_else(|error| Response {
        error: Some(error.to_owned()),
        ..Response::default()
    });
    if let Ok(mut line) = serde_json::to_vec(&response) {
        line.push(b'\n');
        let _ = timeout(IO_LIMIT, stream.write_all(&line)).await;
    }
}

async fn read_request(stream: &mut UnixStream) -> Result<Request, &'static str> {
    let mut buffer = [0; MAX_REQUEST];
    let mut length = 0;
    loop {
        let read = stream
            .read(&mut buffer[length..])
            .await
            .map_err(|_| "malformed_request")?;
        let end = length + read;
        if let Some(newline) = buffer[length..end].iter().position(|byte| *byte == b'\n') {
            let line = length + newline;
            if line + 1 != end {
                return Err("malformed_request");
            }
            return serde_json::from_slice(&buffer[..line]).map_err(|_| "malformed_request");
        }
        if end == MAX_REQUEST {
            return Err("request_too_large");
        }
        if read == 0 {
            return Err("malformed_request");
        }
        length = end;
    }
}

async fn execute(
    shared: &Arc<Shared>,
    permit: &Arc<OwnedSemaphorePermit>,
    request: Request,
) -> Result<Response, &'static str> {
    let command: fn(&Player) -> Result<Response, &'static str> = match request {
        Request::List { path } => {
            let list = move |library: &Library| library.list(path.as_deref());
            return Ok(Response {
                listing: Some(library_call(shared, list).await?),
                ..Response::default()
            });
        }
        Request::Play { path } => {
            // If this wait is given up, the choice is dropped, not played late.
            let selection = library_call(shared, move |library| library.select(&path)).await?;
            return player_call(shared, permit, |player| match selection {
                Selection::Track(track) => accepted(player.play(track)),
                Selection::Folder(folder, listing) => {
                    accepted(player.play_folder(folder)).map(|response| Response {
                        listing,
                        ..response
                    })
                }
            })
            .await;
        }
        Request::Seek { milliseconds } => {
            return player_call(shared, permit, move |player| {
                accepted(player.seek(milliseconds))
            })
            .await;
        }
        Request::Pause {} => |player: &Player| accepted(player.pause()),
        Request::Resume {} => |player: &Player| accepted(player.resume()),
        Request::Stop {} => |player: &Player| accepted(player.stop()),
        Request::Next {} => |player: &Player| accepted(player.next()),
        Request::Previous {} => |player: &Player| accepted(player.previous()),
        Request::Status {} => |player: &Player| {
            Ok(Response {
                status: Some(report(player)),
                ..Response::default()
            })
        },
    };
    player_call(shared, permit, command).await
}

fn accepted(result: Result<(), Error>) -> Result<Response, &'static str> {
    result
        .map(|()| Response::default())
        .map_err(|error| error.category())
}

/// Storage can hang without limit. Each call keeps its slot until it really
/// returns, so stuck calls can use up neither threads nor all connections.
async fn library_call<T: Send + 'static>(
    shared: &Arc<Shared>,
    call: impl FnOnce(&Library) -> Result<T, &'static str> + Send + 'static,
) -> Result<T, &'static str> {
    let slot = Arc::clone(&shared.library_calls)
        .try_acquire_owned()
        .map_err(|_| "library_busy")?;
    let shared = Arc::clone(shared);
    spawn_blocking(move || {
        let _slot = slot;
        call(&shared.library)
    })
    .await
    .map_err(|_| "server_io")?
}

/// Keeps the connection's permit until the player answers, for the same reason.
async fn player_call(
    shared: &Arc<Shared>,
    permit: &Arc<OwnedSemaphorePermit>,
    call: impl FnOnce(&Player) -> Result<Response, &'static str> + Send + 'static,
) -> Result<Response, &'static str> {
    let shared = Arc::clone(shared);
    let permit = Arc::clone(permit);
    spawn_blocking(move || {
        let _permit = permit;
        let player = lock_player(&shared);
        call(player.as_ref().ok_or("shutting_down")?)
    })
    .await
    .map_err(|_| "server_io")?
}

fn report(player: &Player) -> StatusReport {
    let status = player.status();
    let state = match status.state {
        State::Stopped => "stopped",
        State::Playing => "playing",
        State::Paused => "paused",
        State::Failed => "failed",
    };
    StatusReport {
        state: state.to_owned(),
        track: status.track,
        rendered_position_ms: status.rendered_position_ms,
        error: status.error.map(str::to_owned),
        presentation: "unknown".to_owned(),
        track_instance: status.instance,
        duration_ms: status.instance.map(|_| status.duration_ms),
        queue_position: status.queue.map(|queue| queue.position),
        queue_length: status.queue.map(|queue| queue.length),
        queue_truncated: status
            .queue
            .and_then(|queue| queue.truncated.then_some(true)),
        skipped_tracks: Some(status.skipped).filter(|skipped| *skipped > 0),
        last_skipped: status.last_skipped.map(|(track, error)| Skipped {
            track,
            error: error.to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::{audio::Config, Scratch};
    use serde_json::{json, Value};
    use std::path::Path;
    use tokio::io::{AsyncBufReadExt, BufReader};

    async fn send(socket: &Path, request: &Value) -> UnixStream {
        let mut stream = UnixStream::connect(socket).await.unwrap();
        let line = format!("{request}\n");
        stream.write_all(line.as_bytes()).await.unwrap();
        stream
    }

    async fn answer(stream: UnixStream) -> Value {
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn hung_storage_leaves_the_player_controllable() {
        let scratch = Scratch::new();
        let library = Arc::new(Library::open(&scratch.0).unwrap());
        let shared = Arc::new(Shared {
            library: Arc::clone(&library),
            library_calls: Arc::new(Semaphore::new(LIBRARY_CALLS)),
            // Never started: no request here reaches `play`.
            player: Mutex::new(Some(
                Player::start(
                    Config {
                        ffmpeg: "/nonexistent".into(),
                        aplay: "/nonexistent".into(),
                        device: "none".into(),
                    },
                    opener(&library),
                )
                .unwrap(),
            )),
            user: current_user().unwrap(),
        });
        let path = scratch.0.join(SOCKET);
        let list = json!({ "command": "list", "path": null });
        let play = json!({ "command": "play", "path": "missing.flac" });

        let body = async {
            let hang = shared.library.hang.write().await;
            let mut stuck = Vec::new();
            for index in 0..LIBRARY_CALLS {
                let request = if index % 2 == 0 { &list } else { &play };
                stuck.push(send(&path, request).await);
            }
            while shared.library_calls.available_permits() > 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }

            // More requests than there are connections, all answered at once.
            for _ in 0..MAX_CONNECTIONS {
                for request in [&list, &play] {
                    assert_eq!(
                        answer(send(&path, request).await).await,
                        json!({ "error": "library_busy" })
                    );
                }
                let status = answer(send(&path, &json!({ "command": "status" })).await).await;
                assert_eq!(status["status"]["state"], "stopped");
                let stop = answer(send(&path, &json!({ "command": "stop" })).await).await;
                assert_eq!(stop, json!({}));
            }
            assert_eq!(shared.library_calls.available_permits(), 0);

            drop(hang);
            for (index, stream) in stuck.into_iter().enumerate() {
                let answer = answer(stream).await;
                if index % 2 == 0 {
                    assert_eq!(answer["listing"]["entries"], json!([]));
                } else {
                    assert_eq!(answer, json!({ "error": "not_found" }));
                }
            }
            let listed = answer(send(&path, &list).await).await;
            assert_eq!(listed["listing"]["entries"], json!([]));
        };
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = UnixListener::bind(&path).unwrap();
                tokio::select! {
                    () = accept(&listener, &shared) => panic!("server stopped"),
                    done = timeout(Duration::from_secs(20), body) => done.unwrap(),
                }
            });
    }
}
