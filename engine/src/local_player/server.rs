// SPDX-License-Identifier: Apache-2.0
//! Same-user control server on a private Unix socket. It never uses a network.

use super::{
    audio::{Player, State},
    library::Library,
    protocol::{
        current_user, socket_directory, Request, Response, StatusReport, COMMAND_LIMIT, IO_LIMIT,
        MAX_REQUEST, SOCKET,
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

struct Shared {
    library: Library,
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

    let start = spawn_blocking(move || Player::start(options.audio));
    let player = timeout(COMMAND_LIMIT, start)
        .await
        .map_err(|_| "timed_out")?
        .map_err(|_| "server_io")?
        .map_err(|error| error.category())?;
    let shared = Arc::new(Shared {
        library,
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
        Ok(request) => {
            // The job keeps the permit even if this wait gives up, so slow
            // commands cannot accumulate threads.
            let held = Arc::clone(&permit);
            let job = spawn_blocking(move || {
                let _held = held;
                execute(&shared, request)
            });
            match timeout(COMMAND_LIMIT, job).await {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(_)) => Err("server_io"),
                Err(_) => Err("timed_out"),
            }
        }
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

fn execute(shared: &Shared, request: Request) -> Result<Response, &'static str> {
    // Library work never holds the player, and a refused file never reaches it.
    let track = match &request {
        Request::List { path } => {
            return Ok(Response {
                listing: Some(shared.library.list(path.as_deref())?),
                ..Response::default()
            });
        }
        Request::Play { path } => Some(shared.library.track(path)?),
        _ => None,
    };
    let guard = lock_player(shared);
    let player = guard.as_ref().ok_or("shutting_down")?;
    let outcome = if let Some(track) = track {
        player.play(track)
    } else {
        match request {
            Request::Pause {} => player.pause(),
            Request::Resume {} => player.resume(),
            Request::Stop {} => player.stop(),
            Request::Seek { milliseconds } => player.seek(milliseconds),
            _ => {
                return Ok(Response {
                    status: Some(report(player)),
                    ..Response::default()
                });
            }
        }
    };
    outcome.map_err(|error| error.category())?;
    Ok(Response::default())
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
    }
}
