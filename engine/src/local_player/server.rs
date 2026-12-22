// SPDX-License-Identifier: Apache-2.0
//! Same-user control server on a private Unix socket. It never uses a network.

use super::{
    audio::{Command, Error, Opener, Player, State},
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
    panic::{catch_unwind, AssertUnwindSafe},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    runtime::Handle,
    signal::unix::{signal, SignalKind},
    sync::{OwnedSemaphorePermit, Semaphore},
    task::{spawn_blocking, JoinHandle, JoinSet},
    time::timeout,
};

/// Connections served at once. Others wait in the kernel's bounded backlog.
const MAX_CONNECTIONS: usize = 8;
/// Library calls at once. Fewer than the connections, so that hung storage
/// always leaves room for commands that do not touch it.
const LIBRARY_CALLS: usize = 4;
/// How long a client waits for the player to finish its command. After that the
/// command may still take effect.
const ANSWER_LIMIT: Duration = Duration::from_secs(4);

pub(super) struct Shared {
    pub(super) library: Arc<Library>,
    pub(super) library_calls: Arc<Semaphore>,
    /// Empty once shutdown has begun. Locked only to hand over a command or to
    /// read the status, neither of which waits.
    player: Mutex<Option<Player>>,
    left_open: LeftOpen,
    user: u32,
}

/// Files of refused plays that found no thread to close them. The next call to
/// storage does it before it opens anything. So at most one is here for each
/// storage slot and each connection, which are what kept them open until then.
struct LeftOpen(Mutex<Vec<Command>>);

impl Drop for LeftOpen {
    /// The process is ending and closes them. Doing it here might never return.
    fn drop(&mut self) {
        let files = self.0.get_mut().unwrap_or_else(PoisonError::into_inner);
        std::mem::forget(std::mem::take(files));
    }
}

/// Work for a thread that may fail to start. Whoever comes first takes it.
struct Offer<T>(Arc<Mutex<Option<T>>>);

impl<T> Offer<T> {
    fn new(work: T) -> (Self, Self) {
        let work = Arc::new(Mutex::new(Some(work)));
        (Self(Arc::clone(&work)), Self(work))
    }

    fn take(&self) -> Option<T> {
        let mut work = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        work.take()
    }
}

impl Shared {
    fn new(library: Arc<Library>, player: Player, user: u32) -> Arc<Self> {
        Arc::new(Self {
            library,
            library_calls: Arc::new(Semaphore::new(LIBRARY_CALLS)),
            player: Mutex::new(Some(player)),
            left_open: LeftOpen(Mutex::new(Vec::new())),
            user,
        })
    }

    /// Storage can hang without limit. Each call gets its slot to keep until it
    /// really returns, so stuck calls can use up neither threads nor all
    /// connections. `None` if no slot is free or no thread can start; `call` is
    /// then dropped right here.
    pub(super) fn call_storage<T: Send + 'static>(
        self: &Arc<Self>,
        runtime: &Handle,
        call: impl FnOnce(&Arc<Self>, OwnedSemaphorePermit) -> T + Send + 'static,
    ) -> Option<JoinHandle<Option<T>>> {
        let slot = Arc::clone(&self.library_calls).try_acquire_owned().ok()?;
        let (offer, offered) = Offer::new((call, slot));
        let shared = Arc::clone(self);
        let work = move || {
            let (call, slot) = offered.take()?;
            shared.close_left_open();
            Some(call(&shared, slot))
        };
        // Tokio panics if it cannot start a thread, but leaves the work queued,
        // where it would keep the slot. So that must be taken back.
        let started = catch_unwind(AssertUnwindSafe(|| runtime.spawn_blocking(work)));
        if started.is_err() {
            drop(offer.take());
        }
        started.ok()
    }

    /// Closes the file of a refused play. That may never return, so it is left to
    /// a thread of its own. `kept` is what limits these threads.
    pub(super) fn close<K: Send + 'static>(self: &Arc<Self>, command: Command, kept: K) {
        if !matches!(command, Command::Play(_)) {
            return;
        }
        let (offer, offered) = Offer::new((command, kept));
        let shared = Arc::clone(self);
        let thread = std::thread::Builder::new().name("local-player-close".into());
        #[cfg(test)]
        let thread = if NO_THREADS.get() {
            thread.stack_size(IMPOSSIBLE_STACK)
        } else {
            thread
        };
        let started = thread.spawn(move || {
            if let Some((command, kept)) = offered.take() {
                shared.close_here(command);
                drop(kept);
            }
        });
        if started.is_err() {
            if let Some((command, kept)) = offer.take() {
                self.lock_left_open().push(command);
                // Only now, or there could be more of them than is said above.
                drop(kept);
            }
        }
    }

    fn close_left_open(&self) {
        let files = std::mem::take(&mut *self.lock_left_open());
        for command in files {
            self.close_here(command);
        }
    }

    fn close_here(&self, command: Command) {
        // Tests make storage hang here as well.
        #[cfg(test)]
        drop(self.library.hang.blocking_read());
        drop(command);
    }

    fn lock_left_open(&self) -> MutexGuard<'_, Vec<Command>> {
        let files = &self.left_open.0;
        files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(super) fn count_left_open(&self) -> usize {
        self.lock_left_open().len()
    }

    /// Its tools do not exist, so nothing can be played.
    #[cfg(test)]
    pub(super) fn idle(root: &std::path::Path) -> Arc<Self> {
        let library = Arc::new(Library::open(root).unwrap());
        let config = super::audio::Config {
            ffmpeg: "/nonexistent".into(),
            aplay: "/nonexistent".into(),
            device: "none".into(),
        };
        let player = Player::start(config, opener(&library)).unwrap();
        Self::new(library, player, current_user().unwrap())
    }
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
    let shared = Shared::new(library, player, user);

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

    // A command still running finishes first; those behind it never run. The
    // lock is free again before the player is dropped, which can take long.
    let stop = spawn_blocking(move || {
        let player = lock_player(&shared).take();
        drop(player);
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

/// More than there are addresses, so no thread can start with it.
#[cfg(test)]
pub(super) const IMPOSSIBLE_STACK: usize = 1 << 50;

#[cfg(test)]
thread_local! {
    /// Closing a file finds no thread to spare, if asked for on this one.
    pub(super) static NO_THREADS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn lock_player(shared: &Shared) -> MutexGuard<'_, Option<Player>> {
    shared.player.lock().unwrap_or_else(PoisonError::into_inner)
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
    let mut listing = None;
    let command = match request {
        Request::List { path } => {
            let list = move |library: &Library| library.list(path.as_deref());
            return Ok(Response {
                listing: Some(library_call(shared, list).await?),
                ..Response::default()
            });
        }
        Request::Status {} => {
            let player = lock_player(shared);
            return Ok(Response {
                status: Some(report(player.as_ref().ok_or("shutting_down")?)),
                ..Response::default()
            });
        }
        Request::Play { path } => {
            // If this wait is given up, the choice is dropped, not played late.
            match library_call(shared, move |library| library.select(&path)).await? {
                Selection::Track(track) => Command::Play(track),
                Selection::Folder(folder, left_out) => {
                    listing = left_out;
                    Command::PlayFolder(folder)
                }
            }
        }
        Request::Next {} => Command::Next,
        Request::Previous {} => Command::Previous,
        Request::Pause {} => Command::Pause,
        Request::Resume {} => Command::Resume,
        Request::Stop {} => Command::Stop,
        Request::Seek { milliseconds } => Command::Seek {
            position_ms: milliseconds,
            instance: None,
        },
    };
    carry_out(shared, permit, command)
        .await
        .map_err(|error| error.category())?;
    Ok(Response {
        listing,
        ..Response::default()
    })
}

async fn carry_out(
    shared: &Arc<Shared>,
    permit: &Arc<OwnedSemaphorePermit>,
    command: Command,
) -> Result<(), Error> {
    let handed = match lock_player(shared).as_ref() {
        Some(player) => player
            .hand_over(command)
            .map_err(|refused| (Error::from(refused.refusal), refused.command)),
        None => Err((Error::ShuttingDown, command)),
    };
    let mut completion = match handed {
        Ok(completion) => completion,
        Err((error, command)) => {
            // It may hold a file. The connection's permit is kept until that is
            // closed.
            shared.close(command, Arc::clone(permit));
            return Err(error);
        }
    };
    match timeout(ANSWER_LIMIT, completion.finished()).await {
        Ok(Some(result)) => result,
        Ok(None) => Err(Error::Unavailable),
        Err(_) => Err(Error::Busy),
    }
}

async fn library_call<T: Send + 'static>(
    shared: &Arc<Shared>,
    call: impl FnOnce(&Library) -> Result<T, &'static str> + Send + 'static,
) -> Result<T, &'static str> {
    let call = move |shared: &Arc<Shared>, _slot: OwnedSemaphorePermit| call(&shared.library);
    let started = shared
        .call_storage(&Handle::current(), call)
        .ok_or("library_busy")?;
    started.await.ok().flatten().unwrap_or(Err("server_io"))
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
    use crate::local_player::Scratch;
    use serde_json::{json, Value};
    use std::{future::Future, path::Path};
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

    fn serve_while(path: &Path, shared: &Arc<Shared>, body: impl Future<Output = ()>) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = UnixListener::bind(path).unwrap();
                tokio::select! {
                    () = accept(&listener, shared) => panic!("server stopped"),
                    done = timeout(Duration::from_secs(20), body) => done.unwrap(),
                }
            });
    }

    #[test]
    fn hung_storage_leaves_the_player_controllable() {
        let scratch = Scratch::new();
        let shared = Shared::idle(&scratch.0);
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
        serve_while(&path, &shared, body);
    }

    /// Neither the lock nor a thread is kept while a client waits.
    #[test]
    fn a_busy_player_keeps_answering_what_it_can() {
        let scratch = Scratch::new();
        let shared = Shared::idle(&scratch.0);
        let path = scratch.0.join(SOCKET);
        let body = async {
            let (running, is_running) = std::sync::mpsc::channel();
            let (held, release) = std::sync::mpsc::channel::<()>();
            let hand_over = |command| {
                let player = lock_player(&shared);
                player.as_ref().unwrap().hand_over(command).is_ok()
            };
            assert!(hand_over(Command::Hold { running, release }));
            is_running.recv_timeout(Duration::from_secs(20)).unwrap();

            let busy = json!({ "error": "player_busy" });
            let mut waiting = send(&path, &json!({ "command": "pause" })).await;
            // Its answer cannot come yet, and it has the first of four places.
            let mut byte = [0];
            let early = timeout(Duration::from_millis(500), waiting.read(&mut byte)).await;
            assert!(early.is_err());
            for _ in 0..3 {
                assert!(hand_over(Command::Pause));
            }
            let started = std::time::Instant::now();
            let refused = answer(send(&path, &json!({ "command": "resume" })).await).await;
            assert_eq!(refused, busy);
            let status = answer(send(&path, &json!({ "command": "status" })).await).await;
            assert_eq!(status["status"]["state"], "stopped");
            assert!(started.elapsed() < ANSWER_LIMIT / 2);
            // A stop is taken, although the queue is full, and waited for.
            let stop = answer(send(&path, &json!({ "command": "stop" })).await).await;
            assert_eq!(stop, busy);
            assert!(started.elapsed() >= ANSWER_LIMIT);
            assert_eq!(answer(waiting).await, busy);

            drop(held);
            let stop = answer(send(&path, &json!({ "command": "stop" })).await).await;
            assert_eq!(stop, json!({}));
            let pause = answer(send(&path, &json!({ "command": "pause" })).await).await;
            assert_eq!(pause, json!({ "error": "not_active" }));
        };
        serve_while(&path, &shared, body);
    }

    #[test]
    fn a_call_that_finds_no_thread_is_refused_and_keeps_no_slot() {
        let scratch = Scratch::new();
        let shared = Shared::idle(&scratch.0);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .thread_stack_size(IMPOSSIBLE_STACK)
            .build()
            .unwrap();
        // More often than there are slots. Tokio prints a panic each time.
        for _ in 0..=LIBRARY_CALLS {
            let listed = runtime.block_on(library_call(&shared, |library| library.list(None)));
            assert_eq!(listed.err(), Some("library_busy"));
            assert_eq!(shared.library_calls.available_permits(), LIBRARY_CALLS);
        }
    }
}
