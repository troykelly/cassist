// SPDX-License-Identifier: Apache-2.0
//! Same-user control server on a private Unix socket. The network part, if the
//! owner turned it on, runs beside it: see `lan.rs`.

use super::{
    audio::{Changes, Command, Error, Opener, Percent, Player, Repeat, State, VolumeFrom},
    confirm::{self, Challenge},
    lan::{helpers_without_network_control, Lan, Off},
    library::{Library, Listing, Selection},
    preparing::{self, Preparing, Press},
    protocol::{
        current_user, socket_directory, Request, Response, Skipped, StatusReport, COMMAND_LIMIT,
        IO_LIMIT, MAX_REQUEST, SOCKET,
    },
    remote::RemotePlayer,
    source::{place, service},
    volume::{self, Memory, Saved},
    ServeOptions,
};
use crate::lan_service::PlayerLink;
use nix::fcntl::{Flock, FlockArg};
#[cfg(test)]
use std::cell::Cell;
use std::{
    fs::{File, Permissions},
    io::{self, Write as _},
    net::TcpListener,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    runtime::Handle,
    signal::unix::{signal, SignalKind},
    sync::{oneshot, OwnedSemaphorePermit, Semaphore},
    task::{spawn_blocking, JoinHandle, JoinSet},
    time::{sleep_until, timeout, timeout_at, Instant},
};
use zeroize::Zeroizing;

/// Connections served at once. Others wait in the kernel's bounded backlog.
const MAX_CONNECTIONS: usize = 8;
/// Library calls at once. Fewer than the connections, so that hung storage
/// always leaves room for commands that do not touch it.
const LIBRARY_CALLS: usize = 4;
/// A command that must not run beside a player has the same lock for a moment: see
/// `backup::stopped`. That must not keep the music from starting.
const LOCK_LIMIT: Duration = Duration::from_secs(2);
/// For the answers that have begun when the player becomes ready.
const FINISH_LIMIT: Duration = Duration::from_millis(200);
/// What every command is told before the player is ready.
const STARTING: &str = "player_starting";
/// How long a client waits for the player to finish its command. After that the
/// command may still take effect.
const ANSWER_LIMIT: Duration = Duration::from_secs(4);
/// For the whole shutdown. An installed service is killed after 15 seconds.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(10);
/// Without another change of the volume for so long, it goes to the disk.
const SETTLES: Duration = Duration::from_secs(2);
/// The part of it that the network may use. It needs about 3 seconds if the
/// disk hangs. The rest is enough for the player, which needs 4 at most.
const LAN_SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);
/// Holds an answer with a pairing code without growing, which would leave a
/// copy of the code behind.
pub(crate) const ANSWER_ROOM: usize = 4_096;

pub(super) struct Shared {
    pub(super) library: Arc<Library>,
    pub(super) library_calls: Arc<Semaphore>,
    /// Empty once shutdown has begun. Locked only to hand over a command or to
    /// read the status, neither of which waits.
    player: Mutex<Option<Player>>,
    pub(super) preparing: Preparing,
    left_open: LeftOpen,
    /// Held by the one storage call that closes what was left open.
    closing: Mutex<()>,
    user: u32,
    /// `None` if network control is off.
    lan: Option<Arc<Lan>>,
    /// Only then, and only if there can be a key.
    off: Option<Off>,
    /// Tests hold this for writing to make closing a refused file hang.
    #[cfg(test)]
    pub(super) hang_closing: tokio::sync::RwLock<()>,
    /// Left open just after a call found nothing more to close, once.
    #[cfg(test)]
    late: Mutex<Vec<(Command, OwnedSemaphorePermit)>>,
}

/// Files of refused plays that found no thread to close them. A later call to
/// storage does it before it opens anything.
struct LeftOpen(Mutex<Vec<LeftOpenFile>>);

struct LeftOpenFile {
    command: Command,
    /// What limits the threads that close files, if this many wait already. They
    /// do if closing one of them hangs. So there can never be more than one for
    /// each storage slot and connection beyond that.
    kept: Option<Box<dyn Send>>,
}

const MAX_LEFT_OPEN: usize = LIBRARY_CALLS + MAX_CONNECTIONS;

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
    fn new(
        library: Arc<Library>,
        player: Player,
        user: u32,
        lan: Option<Arc<Lan>>,
        off: Option<Off>,
    ) -> Arc<Self> {
        Arc::new(Self {
            library,
            library_calls: Arc::new(Semaphore::new(LIBRARY_CALLS)),
            player: Mutex::new(Some(player)),
            preparing: Preparing::default(),
            left_open: LeftOpen(Mutex::new(Vec::new())),
            closing: Mutex::new(()),
            user,
            lan,
            off,
            #[cfg(test)]
            hang_closing: tokio::sync::RwLock::new(()),
            #[cfg(test)]
            late: Mutex::new(Vec::new()),
        })
    }

    /// Storage can hang without limit. Each call gets its slot to keep until it
    /// really returns, so stuck calls can use up neither threads nor all
    /// connections. `None` if no slot is free or no thread can start; `call` is
    /// then dropped right here. An error instead of an answer means that `call`
    /// panicked, which frees the slot as well.
    ///
    /// The answer goes to the caller alone. If that has given up, nothing is done
    /// with it. It is then dropped with no lock held: on this thread, or by a
    /// caller that gives up in the very moment between answer and wake-up. So an
    /// answer that holds a file must leave closing it to [`Self::close`].
    ///
    /// This is a thread of its own, not one of Tokio's. That pool queues calls
    /// for which no thread can start, some of them behind one that hangs, and a
    /// runtime waits for its pool when it is dropped. Here a call has either
    /// begun or it never will, and nobody waits for it but the caller.
    ///
    /// Files that were left open are closed first, unless another call is at it.
    /// That can hang as well, even if the refused play was somebody else's. It
    /// then costs this one call and its slot, like any other hung call.
    pub(super) fn call_storage<T: Send + 'static>(
        self: &Arc<Self>,
        call: impl FnOnce(&Arc<Self>, OwnedSemaphorePermit) -> T + Send + 'static,
    ) -> Option<oneshot::Receiver<T>> {
        let slot = Arc::clone(&self.library_calls).try_acquire_owned().ok()?;
        let (answer, answered) = oneshot::channel();
        let shared = Arc::clone(self);
        thread_builder("local-player-storage")
            .spawn(move || {
                shared.close_left_open();
                // Refused if the caller has given up, and then dropped here.
                let _ = answer.send(call(&shared, slot));
            })
            .ok()?;
        Some(answered)
    }

    /// Closes the file of a refused play. That may never return, so it is left to
    /// a thread of its own. `kept` is what limits these threads.
    pub(super) fn close<K: Send + 'static>(self: &Arc<Self>, command: Command, kept: K) {
        if !matches!(command, Command::Play(_)) {
            return;
        }
        let (offer, offered) = Offer::new((command, kept));
        let shared = Arc::clone(self);
        let started = thread_builder("local-player-close").spawn(move || {
            if let Some((command, kept)) = offered.take() {
                shared.close_here(command);
                drop(kept);
            }
        });
        if started.is_err() {
            if let Some((command, kept)) = offer.take() {
                self.leave_open(command, kept);
            }
        }
    }

    fn leave_open<K: Send + 'static>(&self, command: Command, kept: K) {
        let mut files = self.lock_left_open();
        if files.len() >= MAX_LEFT_OPEN {
            let kept: Option<Box<dyn Send>> = Some(Box::new(kept));
            files.push(LeftOpenFile { command, kept });
        } else {
            let file = LeftOpenFile {
                command,
                kept: None,
            };
            files.push(file);
            drop(files);
            drop(kept);
        }
    }

    /// Only one call does this at a time, and the others go on without it. So if
    /// closing hangs, it costs that call, however many files there are.
    ///
    /// Whoever skips this relies on the call that does it. A file can be added
    /// after that call saw the list empty, but before others can take over. So
    /// it looks again afterwards. Each further round closes a file, or another
    /// call has taken over and looks again itself.
    fn close_left_open(&self) {
        loop {
            {
                let _closing = match self.closing.try_lock() {
                    Ok(closing) => closing,
                    // One that panicked does it no more.
                    Err(TryLockError::Poisoned(error)) => error.into_inner(),
                    Err(TryLockError::WouldBlock) => return,
                };
                while let Some(file) = self.next_left_open() {
                    self.close_here(file.command);
                    drop(file.kept);
                }
                #[cfg(test)]
                self.leave_late_files_open();
            }
            let done = self.lock_left_open().is_empty();
            if done {
                return;
            }
        }
    }

    #[cfg(test)]
    fn leave_late_files_open(&self) {
        let late = std::mem::take(&mut *self.late.lock().unwrap());
        for (command, permit) in late {
            self.leave_open(command, permit);
        }
    }

    fn next_left_open(&self) -> Option<LeftOpenFile> {
        self.lock_left_open().pop()
    }

    fn close_here(&self, command: Command) {
        #[cfg(test)]
        drop(self.hang_closing.blocking_read());
        drop(command);
    }

    fn lock_left_open(&self) -> MutexGuard<'_, Vec<LeftOpenFile>> {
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
        let config = super::audio::Config {
            ffmpeg: "/nonexistent".into(),
            sink: super::audio::Sink::Card {
                aplay: "/nonexistent".into(),
                device: "none".into(),
            },
            helpers: Default::default(),
        };
        Self::with_test_tools(root, config)
    }

    #[cfg(test)]
    pub(super) fn with_test_tools(
        root: &std::path::Path,
        config: super::audio::Config,
    ) -> Arc<Self> {
        let library = Arc::new(Library::open(root).unwrap());
        let player = Player::start(config, opener(&library)).unwrap();
        Self::new(library, player, current_user().unwrap(), None, None)
    }
}

fn open_library(options: &ServeOptions) -> Result<Library, &'static str> {
    let mut library = Library::open(&options.library)?;
    if let Some(copies) = &options.copies {
        if let Some(problem) = place::problem() {
            // Music does not depend on it either.
            let _ = writeln!(io::stderr(), "{problem}");
        }
        library = library.with_copies(&options.library, copies);
        if library.copies_are_missing() {
            // Music does not depend on it.
            let _ = writeln!(io::stderr(), "source_cache_unavailable");
        }
    }
    Ok(library)
}

/// `passed` is the listener that systemd passed, if any.
pub(super) fn run(
    options: Option<ServeOptions>,
    passed: Result<Option<TcpListener>, &'static str>,
) -> Result<(), &'static str> {
    let configured = options
        .map(|options| open_library(&options).map(|library| (options, library)))
        .transpose()?;
    let user = current_user()?;
    let directory = socket_directory(true)?;
    let mut lock = File::open(&directory).map_err(|_| "socket_unavailable")?;
    let end = std::time::Instant::now() + LOCK_LIMIT;
    // The kernel drops this lock with the process, so it cannot become stale.
    let _lock = loop {
        match Flock::lock(lock, FlockArg::LockExclusiveNonblock) {
            Ok(locked) => break locked,
            Err((file, nix::errno::Errno::EWOULDBLOCK)) => {
                if std::time::Instant::now() >= end {
                    return Err("already_running");
                }
                lock = file;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return Err("socket_unavailable"),
        }
    };
    if configured.is_some() {
        confirm::remove_old(&directory);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "server_io")?;
    let path = directory.join(SOCKET);
    let result = runtime.block_on(async {
        match configured {
            Some((options, library)) => serve(options, passed, library, user, path).await,
            None => serve_unconfigured(user, path).await,
        }
    });
    runtime.shutdown_background();
    result
}

const UNCONFIGURED: &str = "not_configured";

// Connections this thread's responder has accepted, then whether its drain has begun.
// A test resets both. Production never reads them, and another test thread has its own.
#[cfg(test)]
thread_local! {
    static ACCEPTED_FOR_TEST: Cell<usize> = const { Cell::new(0) };
    static DRAINING_FOR_TEST: Cell<bool> = const { Cell::new(false) };
}

/// Answers until `stop` finishes, then drops its sender and waits for every
/// accepted answer. That wait is bounded by `FINISH_LIMIT` inside
/// `say_unavailable`. A signal uses this with the three stop signals. Dropping
/// the responder instead would cancel an accepted reply.
async fn until_stopped(
    listener: &UnixListener,
    user: u32,
    category: &'static str,
    stop: impl std::future::Future<Output = ()>,
) {
    let (sender, stopped) = oneshot::channel();
    let mut answering = std::pin::pin!(say_unavailable(listener, user, stopped, category));
    let mut stopping = std::pin::pin!(async move {
        stop.await;
        drop(sender);
    });
    tokio::select! {
        biased;
        () = &mut stopping => answering.await,
        () = &mut answering => {}
    }
}

async fn serve_unconfigured(user: u32, path: PathBuf) -> Result<(), &'static str> {
    let handler = |kind| signal(kind).map_err(|_| "server_io");
    let mut terminate = handler(SignalKind::terminate())?;
    let mut interrupt = handler(SignalKind::interrupt())?;
    let mut hangup = handler(SignalKind::hangup())?;
    let socket = Socket::bind(path)?;
    let _ = writeln!(io::stderr(), "{UNCONFIGURED}");
    until_stopped(&socket.listener, user, UNCONFIGURED, async {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
            _ = hangup.recv() => {}
        }
    })
    .await;
    Ok(())
}

async fn serve(
    mut options: ServeOptions,
    passed: Result<Option<TcpListener>, &'static str>,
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

    // Without network control, a passed listener is closed right here.
    let runtime = path.parent().ok_or("server_io")?.to_owned();
    // The start can take many seconds on a busy computer. From here until it is done, a
    // command is told so. While `run` opens the library, which can hang with its disk, it
    // still hears that there is no player.
    let socket = Arc::new(Socket::bind(path)?);
    let early = Arc::clone(&socket);
    let (ready, is_ready) = oneshot::channel::<()>();
    let early = tokio::spawn(async move { say_starting(&early.listener, user, is_ready).await });
    let lan = options
        .lan
        .map(|options| Lan::new(options, passed, user, &runtime));
    if let Some(lan) = &lan {
        options.audio.helpers = tokio::select! {
            helpers = lan.claim(&options.audio) => helpers,
            // No helper runs yet. The next start closes what may still be open.
            _ = terminate.recv() => return Ok(()),
            _ = interrupt.recv() => return Ok(()),
            _ = hangup.recv() => return Ok(()),
        };
    } else {
        options.audio.helpers = helpers_without_network_control(&runtime);
    }
    // Without a folder there is nothing to read.
    let state_volume = lan.as_ref().map_or(Saved::Never, |lan| lan.volume());
    // From here on, only `status` differs from a player without network control.
    let off = lan.as_ref().and_then(|lan| lan.off(&options.audio));
    let lan = lan.filter(|_| off.is_none());
    let library = Arc::new(library);
    let opener = opener(&library);
    let start = spawn_blocking(move || Player::start(options.audio, opener));
    let player = timeout(COMMAND_LIMIT, start)
        .await
        .map_err(|_| "timed_out")?
        .map_err(|_| "server_io")?
        .map_err(|error| error.category())?;
    // Before anything can be played.
    let memory = Arc::new(Memory::new(
        runtime.clone(),
        lan.as_ref().and_then(|lan| lan.folder()).as_ref(),
    ));
    let noted = Arc::clone(&memory);
    let (volume, from) = start_volume(move || noted.noted(), state_volume, IO_LIMIT).await;
    if from == VolumeFrom::Choice {
        memory.found(volume);
    }
    // The first command of this player, so nothing can sound before it, however long it takes. It
    // is refused only if the thread that makes the sound has ended.
    if let Ok(mut set) = player.hand_over(Command::StartVolume(volume, from)) {
        let _ = timeout(COMMAND_LIMIT, set.finished()).await;
    }
    let changes = player.changes();
    let shared = Shared::new(library, player, user, lan.clone(), off);
    let remember = tokio::spawn(remember_volume(
        Arc::clone(&shared),
        changes,
        Arc::clone(&memory),
        (volume, from),
    ));

    // It still answers those that it has begun with, each within a moment.
    drop(ready);
    let _ = early.await;
    let result = match Arc::into_inner(socket).ok_or("server_io") {
        Ok(socket) => {
            // On a task of its own, so that even a panic there ends nothing else.
            let network = lan.as_ref().map(|lan| {
                // The only one of this process, made outside the restarts of the
                // service, so that these forget no command. This runtime ends last.
                let player = RemotePlayer::new(Arc::clone(&shared));
                let link = PlayerLink::new(player, Handle::current());
                tokio::spawn(Arc::clone(lan).run(Arc::new(link)))
            });
            tokio::select! {
                () = accept(&socket.listener, &shared) => {}
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
                _ = hangup.recv() => {}
            }
            // No private command is accepted any more.
            drop(socket);
            if let Some(network) = network {
                network.abort();
                let _ = network.await;
            }
            Ok(())
        }
        Err(error) => Err(error),
    };

    remember.abort();
    let _ = remember.await;
    let end = Instant::now() + SHUTDOWN_LIMIT;
    if let Some(lan) = lan {
        lan.stop(LAN_SHUTDOWN_LIMIT).await;
    }
    // A command still running finishes first; those behind it never run. The
    // lock is free again before the player is dropped, which can take long.
    finish_stop(shared, memory, end).await.and(result)
}

/// Drops the player and saves the volume. If that does not finish by `end`, the
/// installed service is about to be killed, so this says so instead of waiting.
async fn finish_stop(
    shared: Arc<Shared>,
    memory: Arc<Memory>,
    end: Instant,
) -> Result<(), &'static str> {
    let stop = spawn_blocking(move || stop_player(shared, memory));
    match timeout_at(end, stop).await {
        Ok(Ok(())) => Ok(()),
        _ => Err("shutdown_incomplete"),
    }
}

/// The lock is free again before the player is dropped, which can take long.
fn stop_player(shared: Arc<Shared>, memory: Arc<Memory>) {
    shared.preparing.forget();
    let player = lock_player(&shared).take();
    let status = player.as_ref().map(Player::status);
    drop(player);
    // It may have changed just now.
    if let Some(status) = status {
        memory.end(status.volume, status.volume_from);
    }
}

/// `noted` reads the runtime directory. If it takes longer or fails, what the state folder says
/// still counts as far as it is quiet.
async fn start_volume(
    noted: impl FnOnce() -> Saved + Send + 'static,
    state: Saved,
    limit: Duration,
) -> (Percent, VolumeFrom) {
    let runtime = timeout(limit, spawn_blocking(noted)).await;
    let runtime = runtime.ok().and_then(Result::ok);
    volume::resolve(runtime.unwrap_or(Saved::Unread), state)
}

/// Whoever changes it.
async fn remember_volume(
    shared: Arc<Shared>,
    mut changes: Changes,
    memory: Arc<Memory>,
    mut noted: (Percent, VolumeFrom),
) {
    // When the state folder gets it. Each further change puts that off.
    let mut settled: Option<Instant> = None;
    // At most one, because that disk can hang. It takes the latest value when it writes.
    let mut keeping: Option<JoinHandle<()>> = None;
    loop {
        let wait = async {
            match settled {
                Some(at) => sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        let changed = tokio::select! {
            more = changes.wait() => {
                if !more {
                    return;
                }
                true
            }
            () = wait => false,
        };
        let now = lock_player(&shared).as_ref().map(Player::status);
        let Some(now) = now.map(|status| (status.volume, status.volume_from)) else {
            return;
        };
        let memory = Arc::clone(&memory);
        if !changed {
            if keeping
                .as_ref()
                .is_some_and(|keeping| !keeping.is_finished())
            {
                settled = Some(Instant::now() + SETTLES);
            } else {
                settled = None;
                keeping = Some(spawn_blocking(move || memory.keep()));
            }
        } else if now != noted {
            noted = now;
            let noted = spawn_blocking(move || memory.note(now.0)).await;
            let wait = if matches!(noted, Ok(true)) {
                SETTLES
            } else {
                Duration::ZERO
            };
            settled = Some(Instant::now() + wait);
        }
    }
}

/// Opens each track of a folder when the player reaches it.
fn opener(library: &Arc<Library>) -> Opener {
    let library = Arc::clone(library);
    Arc::new(move |path: &str| library.track(path))
}

#[cfg(test)]
thread_local! {
    /// No thread can be started from this one while it is set.
    pub(crate) static NO_THREADS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// For threads that call storage or serve the network part. Their stack is what
/// Rust and Tokio give a thread by default, but not changed by the environment.
/// It only reserves addresses: memory is used as far as the stack really grows.
/// These calls do not recurse, and keep lists and names on the heap.
pub(crate) fn thread_builder(name: &str) -> std::thread::Builder {
    let stack = 2 * 1024 * 1024;
    // More than there are addresses, so the system refuses it.
    #[cfg(test)]
    let stack = if NO_THREADS.get() { 1 << 50 } else { stack };
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(stack)
}

pub(super) fn lock_player(shared: &Shared) -> MutexGuard<'_, Option<Player>> {
    shared.player.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The listening socket, removed on drop if it is still the one bound here.
pub(super) struct Socket {
    pub(super) listener: UnixListener,
    path: PathBuf,
    identity: (u64, u64),
}

impl Socket {
    /// Call only while holding the directory lock: any socket found is stale.
    pub(super) fn bind(path: PathBuf) -> Result<Self, &'static str> {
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

/// Runs until `ready` is dropped, and then finishes what it has begun with. Nothing of a
/// request is carried out, or kept for later.
async fn say_starting(listener: &UnixListener, user: u32, ready: oneshot::Receiver<()>) {
    say_unavailable(listener, user, ready, STARTING).await;
}

async fn say_unavailable(
    listener: &UnixListener,
    user: u32,
    mut ready: oneshot::Receiver<()>,
    category: &'static str,
) {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        // As in `accept`: more than these wait, and none is closed without a word.
        let permit = Arc::clone(&permits).acquire_owned();
        let next = async {
            let permit = permit.await.ok()?;
            Some((listener.accept().await, permit))
        };
        let (accepted, permit) = tokio::select! {
            biased;
            _ = &mut ready => break,
            next = next => match next {
                Some(next) => next,
                None => break,
            },
        };
        match accepted {
            Ok((stream, _)) => {
                #[cfg(test)]
                ACCEPTED_FOR_TEST.with(|count| count.set(count.get() + 1));
                connections.spawn(async move {
                    answer_unavailable(stream, user, category).await;
                    drop(permit);
                });
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    // One that says nothing must not hold up the player.
    #[cfg(test)]
    DRAINING_FOR_TEST.with(|draining| draining.set(true));
    let finish = async { while connections.join_next().await.is_some() {} };
    let _ = timeout(FINISH_LIMIT, finish).await;
}

async fn answer_unavailable(mut stream: UnixStream, user: u32, category: &'static str) {
    if !stream.peer_cred().is_ok_and(|peer| peer.uid() == user) {
        return;
    }
    // Read all the same, or the answer could be lost with the connection.
    let _ = timeout(IO_LIMIT, read_request(&mut stream)).await;
    let response = Response {
        error: Some(category.to_owned()),
        ..Response::default()
    };
    if let Ok(mut line) = serde_json::to_vec(&response) {
        line.push(b'\n');
        let _ = timeout(IO_LIMIT, stream.write_all(&line)).await;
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
        Ok(request) => match confirmed(&mut stream, &shared, &request).await {
            Ok(()) => timeout(COMMAND_LIMIT, execute(&shared, &permit, request))
                .await
                .unwrap_or(Err("timed_out")),
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };
    let response = outcome.unwrap_or_else(|error| Response {
        error: Some(error.to_owned()),
        ..Response::default()
    });
    let mut line = Zeroizing::new(Vec::with_capacity(ANSWER_ROOM));
    if serde_json::to_writer(&mut *line, &response).is_ok() {
        line.push(b'\n');
        let _ = timeout(IO_LIMIT, stream.write_all(&line)).await;
    }
}

/// Makes sure that the commands about pairing do not come from a helper program
/// of this player. See `confirm`.
async fn confirmed(
    stream: &mut UnixStream,
    shared: &Shared,
    request: &Request,
) -> Result<(), &'static str> {
    // Every command is named here, so that a new one cannot be forgotten.
    let about_pairing = match request {
        Request::Pair { .. }
        | Request::PairBrowser { .. }
        | Request::Paired {}
        | Request::Unpair { .. } => true,
        Request::List { .. }
        | Request::Play { .. }
        | Request::Pause {}
        | Request::Resume {}
        | Request::Stop {}
        | Request::Next {}
        | Request::Previous {}
        | Request::Status {}
        | Request::Seek { .. }
        | Request::Volume { .. }
        | Request::Repeat { .. }
        | Request::Shuffle { .. }
        | Request::Sleep { .. }
        | Request::CancelSleep { .. } => false,
    };
    // Without network control, all of them are refused anyway.
    if !about_pairing || shared.lan.is_none() {
        return Ok(());
    }
    let socket = stream.local_addr().map_err(|_| "server_io")?;
    let directory = socket.as_pathname().and_then(Path::parent);
    // For example, the runtime folder is full.
    let (challenge, question) =
        Challenge::new(directory.ok_or("server_io")?).map_err(|_| "confirmation_unavailable")?;
    let mut line = serde_json::to_vec(&question).map_err(|_| "server_io")?;
    line.push(b'\n');
    let mut answer = [0];
    let exchange = async {
        stream.write_all(&line).await?;
        stream.read_exact(&mut answer).await
    };
    let answered = matches!(timeout(IO_LIMIT, exchange).await, Ok(Ok(_)));
    if answered && answer == *b"\n" && challenge.is_confirmed() {
        Ok(())
    } else {
        Err("owner_not_confirmed")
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
    let _press = matches!(request, Request::Play { .. }).then(|| Press::new(shared));
    let command = match request {
        Request::List { path } => {
            let list = move |library: &Library| library.list(path.as_deref());
            return Ok(Response {
                listing: Some(library_call(shared, list).await?),
                ..Response::default()
            });
        }
        Request::Status {} => {
            // Before the player is locked: a paired device may hold a lock of
            // the service while it asks the player.
            let lan = match &shared.lan {
                Some(lan) => lan.report(),
                None => shared.off.as_ref().and_then(Off::report),
            };
            let player = lock_player(shared);
            return Ok(Response {
                status: Some(StatusReport {
                    lan,
                    source_cache: shared
                        .library
                        .copies_are_missing()
                        .then(|| "unavailable".to_owned()),
                    // Asked anew, as for each copy and each question to the service: the variables
                    // cannot change while this runs, but the list of users can.
                    source: (shared.library.has_copies())
                        .then(|| place::problem().or_else(service::problem_of_version))
                        .flatten()
                        .map(str::to_owned),
                    ..report(player.as_ref().ok_or("shutting_down")?)
                }),
                ..Response::default()
            });
        }
        Request::Play { path, start } => {
            // If this wait is given up, the choice is dropped, not played late.
            let chosen = choose(shared, path, start).ok_or("library_busy")?;
            let chosen = match chosen.await.map_err(|_| "server_io")? {
                Ok(chosen) => chosen,
                Err((error, listing)) => {
                    return Ok(Response {
                        error: Some(error.to_owned()),
                        listing,
                        ..Response::default()
                    });
                }
            };
            let (command, left_out) = chosen.take();
            listing = left_out;
            command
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
        Request::Volume { percent } => Command::Volume(percent),
        Request::Repeat { mode } => Command::Repeat(mode),
        Request::Shuffle { on } => Command::Shuffle(on),
        Request::Sleep { after_ms } => {
            let instance = current_playback(shared).ok_or("not_playing")?;
            Command::Sleep { after_ms, instance }
        }
        Request::CancelSleep { timer } => {
            let instance = current_playback(shared).ok_or("not_playing")?;
            Command::CancelSleep { timer, instance }
        }
        Request::Pair { right } => return Ok(network(shared)?.pair(right)),
        Request::PairBrowser { right, first_only } => {
            return Ok(network(shared)?.pair_browser(right, first_only))
        }
        Request::Paired {} => return Ok(network(shared)?.paired().await),
        Request::Unpair { pairing } => return Ok(network(shared)?.unpair(&pairing).await),
    };
    let timer = carry_out(shared, permit, command)
        .await
        .map_err(|error| error.category())?;
    Ok(Response {
        listing,
        timer,
        ..Response::default()
    })
}

/// The playback shown when this request is accepted. A command keeps this
/// number, so a later playback is not the one it acts on.
fn current_playback(shared: &Shared) -> Option<u64> {
    lock_player(shared).as_ref()?.status().instance
}

fn network(shared: &Shared) -> Result<&Lan, &'static str> {
    shared.lan.as_deref().ok_or("lan_off")
}

async fn carry_out(
    shared: &Arc<Shared>,
    permit: &Arc<OwnedSemaphorePermit>,
    command: Command,
) -> Result<Option<u64>, Error> {
    let mut completion = match preparing::hand_over(shared, command) {
        Ok(completion) => completion,
        Err((refusal, command)) => {
            let error = refusal.map_or(Error::ShuttingDown, Error::from);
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

/// What a client asked to play, opened, with the storage slot that it took. If
/// the client has gone, its file is closed on a thread of its own, never on the
/// one that serves all clients.
struct Chosen {
    opened: Option<(Command, OwnedSemaphorePermit)>,
    listing: Option<Listing>,
    shared: Arc<Shared>,
}

impl Chosen {
    fn take(mut self) -> (Command, Option<Listing>) {
        let (command, _slot) = self.opened.take().expect("only taken here or on drop");
        (command, self.listing.take())
    }
}

impl Drop for Chosen {
    fn drop(&mut self) {
        if let Some((command, slot)) = self.opened.take() {
            self.shared.close(command, slot);
        }
    }
}

type PlayChoice = Result<Chosen, (&'static str, Option<Listing>)>;

/// Whoever awaits this hands the result over, and nobody else can. So a `play`
/// that was given up never starts, however late storage answers.
fn choose(
    shared: &Arc<Shared>,
    path: String,
    start: Option<(usize, u64)>,
) -> Option<oneshot::Receiver<PlayChoice>> {
    shared.call_storage(move |shared, slot| {
        let mut refused_listing = None;
        let selection = shared
            .library
            .select_with_warnings(&path, &mut refused_listing);
        let (command, listing) = match selection.map_err(|error| (error, refused_listing))? {
            Selection::Track(track) => (Command::Play(track), None),
            Selection::Folder(mut folder, left_out) => {
                folder.begin_at(start);
                (Command::PlayFolder(folder), left_out)
            }
        };
        Ok(Chosen {
            opened: Some((command, slot)),
            listing,
            shared: Arc::clone(shared),
        })
    })
}

/// For results that hold no file.
async fn library_call<T: Send + 'static>(
    shared: &Arc<Shared>,
    call: impl FnOnce(&Library) -> Result<T, &'static str> + Send + 'static,
) -> Result<T, &'static str> {
    // The slot comes last, so a result nobody waits for is closed before it.
    let call = move |shared: &Arc<Shared>, slot| (call(&shared.library), slot);
    let answered = shared.call_storage(call).ok_or("library_busy")?;
    let (result, _slot) = answered.await.map_err(|_| "server_io")?;
    result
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
        volume: Some(status.volume).filter(|volume| *volume != Percent::FULL),
        volume_unread: (status.volume_from == VolumeFrom::Unread).then_some(true),
        repeat: Some(status.modes.repeat).filter(|repeat| *repeat != Repeat::Off),
        shuffle: status.modes.shuffle.then_some(true),
        track_instance: status.instance,
        duration_ms: status.instance.map(|_| status.duration_ms),
        title: status.tags.title,
        artist: status.tags.artist,
        album: status.tags.album,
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
        lan: None,
        source_cache: None,
        source: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::Scratch;
    use serde_json::{json, Value};
    use std::future::Future;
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

    /// The connection is queued before the server is polled. This thread's
    /// counter says that it was accepted. The same select that a signal uses
    /// reaches its drain before the line is finished, and the reply and that
    /// select then finish together inside the bounded drain.
    #[test]
    fn an_accepted_unconfigured_request_is_answered_when_shutdown_begins() {
        let scratch = Scratch::new();
        let path = scratch.0.join(SOCKET);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = runtime.enter();
        ACCEPTED_FOR_TEST.with(|count| count.set(0));
        DRAINING_FOR_TEST.with(|draining| draining.set(false));
        let listener = UnixListener::bind(&path).unwrap();
        let client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        client.set_nonblocking(true).unwrap();
        let mut client = UnixStream::from_std(client).unwrap();
        let (fire, stop) = oneshot::channel::<()>();
        let mut serving = std::pin::pin!(until_stopped(
            &listener,
            current_user().unwrap(),
            UNCONFIGURED,
            async {
                let _ = stop.await;
            },
        ));
        runtime.block_on(async {
            // The connection is already queued. Poll until this thread accepts it.
            let accepted =
                futures_util::future::poll_fn(|context| match serving.as_mut().poll(context) {
                    std::task::Poll::Ready(()) => panic!("the server ended before accepting"),
                    std::task::Poll::Pending => {
                        if ACCEPTED_FOR_TEST.with(Cell::get) == 1 {
                            std::task::Poll::Ready(())
                        } else {
                            std::task::Poll::Pending
                        }
                    }
                });
            timeout(Duration::from_millis(50), accepted)
                .await
                .expect("the queued stream was not accepted");
            // Accepted, but the line is not finished, so the answer has not begun.
            client.write_all(br#"{"command":"status""#).await.unwrap();
            let (read, mut write) = client.into_split();
            let mut client = tokio::io::BufReader::new(read);
            let mut line = String::new();
            let reply = client.read_line(&mut line);
            tokio::pin!(reply);
            let begun = futures_util::future::poll_fn(|context| {
                assert!(reply.as_mut().poll(context).is_pending());
                std::task::Poll::Ready(())
            });
            timeout(Duration::from_millis(50), begun)
                .await
                .expect("the partial line was already answered");
            drop(fire);
            // The stop is in. Poll the real select until its drain begins,
            // while the request line is still unfinished.
            let draining =
                futures_util::future::poll_fn(|context| match serving.as_mut().poll(context) {
                    std::task::Poll::Ready(()) => panic!("the server ended before its drain"),
                    std::task::Poll::Pending => {
                        if DRAINING_FOR_TEST.with(Cell::get) {
                            std::task::Poll::Ready(())
                        } else {
                            std::task::Poll::Pending
                        }
                    }
                });
            timeout(Duration::from_millis(50), draining)
                .await
                .expect("shutdown had not reached its drain");
            // The wrapper stays polled while the line is finished and read, so
            // both must end inside the same bounded drain.
            let answered = async {
                write.write_all(b"}\n").await.unwrap();
                reply.await.unwrap()
            };
            timeout(
                FINISH_LIMIT + Duration::from_millis(50),
                futures_util::future::join(serving, answered),
            )
            .await
            .expect("the accepted reply or its drain did not finish");
            assert_eq!(line, format!("{}\n", json!({ "error": UNCONFIGURED })));
        });
    }

    #[test]
    fn a_command_still_running_at_stop_is_named_and_not_waited_for() {
        let scratch = Scratch::new();
        let shared = Shared::idle(&scratch.0);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (running, is_running) = std::sync::mpsc::channel();
            let (held, release) = std::sync::mpsc::channel::<()>();
            {
                let player = lock_player(&shared);
                assert!(player
                    .as_ref()
                    .unwrap()
                    .hand_over(Command::Hold { running, release })
                    .is_ok());
            }
            is_running.recv_timeout(Duration::from_secs(20)).unwrap();
            // Hold blocks on `release` until this sender is dropped. Drop of the
            // player waits at most END_LIMIT (4 s): a timeout means the owner is
            // still there, so it returns without joining. That bounds a stop
            // that wrongly waits. A panic here drops `held` as well.
            let memory = Arc::new(Memory::new(scratch.0.clone(), None));
            let stopped =
                finish_stop(shared, memory, Instant::now() + Duration::from_millis(50)).await;
            drop(held);
            assert_eq!(stopped, Err("shutdown_incomplete"));
        });
    }

    #[test]
    fn every_command_is_told_that_the_player_is_starting() {
        let scratch = Scratch::new();
        let path = scratch.0.join(SOCKET);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let starting = json!({ "error": STARTING });
        let user = current_user().unwrap();
        runtime.block_on(async {
            let socket = Arc::new(Socket::bind(path.clone()).unwrap());
            let early = Arc::clone(&socket);
            let (ready, is_ready) = oneshot::channel::<()>();
            let early =
                tokio::spawn(async move { say_starting(&early.listener, user, is_ready).await });
            // Some that say nothing do not keep the others waiting.
            let mut silent = Vec::new();
            for _ in 0..MAX_CONNECTIONS - 1 {
                silent.push(UnixStream::connect(&path).await.unwrap());
            }
            for request in [
                json!({ "command": "status" }),
                json!({ "command": "play", "path": "a.flac" }),
                json!({ "command": "pair", "viewOnly": false }),
                json!("nonsense"),
            ] {
                let told = answer(send(&path, &request).await);
                assert_eq!(timeout(IO_LIMIT, told).await.unwrap(), starting);
            }
            // The player takes over the same socket, and nobody finds none in between.
            let begun = send(&path, &json!({ "command": "status" })).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(ready);
            let handover = std::time::Instant::now();
            early.await.unwrap();
            assert!(handover.elapsed() < IO_LIMIT, "the silent ones held it up");
            assert_eq!(answer(begun).await, starting);
            let socket = Arc::into_inner(socket).unwrap();
            assert!(path.exists());
            drop(socket);
            assert!(!path.exists());
        });
    }

    /// It is quieter than, or as loud as, what is known. Nothing of it counts as a choice, so it
    /// is not saved.
    #[test]
    fn a_volume_that_does_not_come_in_time_hides_no_quieter_one() {
        let saved = |percent: u8| Saved::Volume(percent.try_into().unwrap());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            for (state, wanted) in [
                (saved(0), 0),
                (saved(10), 10),
                (saved(90), 35),
                (Saved::Never, 35),
                (Saved::Unread, 35),
            ] {
                let wanted = (wanted.try_into().unwrap(), VolumeFrom::Unread);
                let (release, held) = std::sync::mpsc::channel::<()>();
                let late = move || {
                    let _ = held.recv();
                    Saved::Volume(Percent::FULL)
                };
                let limit = Duration::from_millis(20);
                assert_eq!(start_volume(late, state, limit).await, wanted);
                drop(release);
                let fails = || panic!("as a job that ends without an answer");
                assert_eq!(start_volume(fails, state, IO_LIMIT).await, wanted);
            }
            let in_time = start_volume(move || saved(40), saved(10), IO_LIMIT).await;
            assert_eq!(in_time, saved(40).start());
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
            .build()
            .unwrap();
        let list = || runtime.block_on(library_call(&shared, |library| library.list(None)));
        NO_THREADS.set(true);
        // More often than there are slots.
        for _ in 0..=LIBRARY_CALLS {
            assert_eq!(list().err(), Some("library_busy"));
            assert_eq!(shared.library_calls.available_permits(), LIBRARY_CALLS);
        }
        NO_THREADS.set(false);
        assert!(list().is_ok());
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
    }

    async fn until_free(shared: &Shared, slots: usize) {
        let wait = async {
            while shared.library_calls.available_permits() != slots {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        timeout(Duration::from_secs(20), wait).await.unwrap();
    }

    #[test]
    fn a_play_that_was_given_up_never_starts() {
        let scratch = Scratch::new();
        std::fs::write(scratch.0.join("1.flac"), "").unwrap();
        let shared = Shared::idle(&scratch.0);
        let permits = Arc::new(Semaphore::new(1));
        let permit = Arc::new(permits.try_acquire_owned().unwrap());
        let instance = || lock_player(&shared).as_ref().unwrap().status().instance;
        runtime().block_on(async {
            let play = || {
                let path = "1.flac".to_owned();
                execute(&shared, &permit, Request::Play { path, start: None })
            };
            let hang = shared.library.hang.write().await;
            assert!(timeout(Duration::from_millis(20), play()).await.is_err());
            // Given up, but storage has not answered.
            assert_eq!(shared.library_calls.available_permits(), 3);
            drop(hang);
            until_free(&shared, 4).await;
            assert_eq!(instance(), None);
            // The same request does start if somebody waits for it.
            assert!(play().await.is_ok());
            assert_eq!(instance(), Some(1));
        });
    }

    #[test]
    fn a_panic_in_a_call_is_an_error_and_frees_the_slot() {
        let scratch = Scratch::new();
        let shared = Shared::idle(&scratch.0);
        runtime().block_on(async {
            // More often than there are slots.
            for _ in 0..=LIBRARY_CALLS {
                let call = library_call(&shared, |_| -> Result<(), _> {
                    panic!("a storage call ends on purpose")
                });
                assert_eq!(call.await, Err("server_io"));
                assert_eq!(shared.library_calls.available_permits(), LIBRARY_CALLS);
            }
            let list = library_call(&shared, |library| library.list(None));
            assert!(list.await.is_ok());
        });
    }

    /// Like a file whose closing hangs.
    #[test]
    fn an_unwanted_result_keeps_its_slot_until_it_is_closed() {
        struct Closing(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);
        impl Drop for Closing {
            fn drop(&mut self) {
                let _ = self.0.send(());
                let _ = self.1.recv();
            }
        }
        let scratch = Scratch::new();
        let shared = Shared::idle(&scratch.0);
        let (closing, is_closing) = std::sync::mpsc::channel();
        let (close, closed) = std::sync::mpsc::channel::<()>();
        let (answer, may_answer) = std::sync::mpsc::channel::<()>();
        runtime().block_on(async {
            let call = library_call(&shared, move |_| {
                let _ = may_answer.recv();
                Ok(Closing(closing, closed))
            });
            assert!(timeout(Duration::from_millis(20), call).await.is_err());
            drop(answer);
            is_closing.recv_timeout(Duration::from_secs(20)).unwrap();
            assert_eq!(shared.library_calls.available_permits(), 3);
            // No lock is held meanwhile.
            assert!(shared.player.try_lock().is_ok());
            assert!(shared.left_open.0.try_lock().is_ok());
            drop(close);
            until_free(&shared, 4).await;
        });
    }

    /// The client gives up when storage has answered but nobody has looked yet.
    /// Closing the file hangs, which must not reach the thread that serves all.
    #[test]
    fn an_answer_that_comes_too_late_does_not_stop_the_server() {
        let scratch = Scratch::new();
        std::fs::write(scratch.0.join("1.flac"), "").unwrap();
        let shared = Shared::idle(&scratch.0);
        let path = scratch.0.join(SOCKET);
        let body = async {
            for threads in [true, false] {
                let hang = shared.hang_closing.write().await;
                let answered = choose(&shared, "1.flac".into(), None).unwrap();
                while answered.is_empty() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                NO_THREADS.set(!threads);
                drop(answered);
                NO_THREADS.set(false);
                // The file is still open: closing hangs, or was left for later.
                let left_open = shared.count_left_open();
                let free = shared.library_calls.available_permits();
                assert_eq!((left_open, free), if threads { (0, 3) } else { (1, 4) });
                let status = answer(send(&path, &json!({ "command": "status" })).await).await;
                assert_eq!(status["status"]["state"], "stopped");
                let stop = answer(send(&path, &json!({ "command": "stop" })).await).await;
                assert_eq!(stop, json!({}));
                drop(hang);
                until_free(&shared, 4).await;
                let list = answer(send(&path, &json!({ "command": "list", "path": null })).await);
                assert!(list.await["listing"].is_object());
                assert_eq!(shared.count_left_open(), 0);
            }
        };
        serve_while(&path, &shared, body);
    }

    #[test]
    fn a_panic_while_closing_leaves_the_rest_to_the_next_call() {
        let scratch = Scratch::new();
        std::fs::write(scratch.0.join("1.flac"), "").unwrap();
        let shared = Shared::idle(&scratch.0);
        let track = shared.library.track("1.flac").ok().unwrap();
        NO_THREADS.set(true);
        shared.close(Command::Play(track), ());
        NO_THREADS.set(false);
        std::thread::scope(|scope| {
            let closing = scope.spawn(|| {
                let _closing = shared.closing.lock().unwrap();
                panic!("ends while closing on purpose");
            });
            assert!(closing.join().is_err());
        });
        assert_eq!(shared.count_left_open(), 1);
        let list = library_call(&shared, |library| library.list(None));
        assert!(runtime().block_on(list).is_ok());
        assert_eq!(shared.count_left_open(), 0);
    }

    /// Opened outside a runtime, where a test may wait for the library.
    fn tracks(shared: &Shared, count: usize) -> Vec<Command> {
        let open = |_| Command::Play(shared.library.track("1.flac").ok().unwrap());
        (0..count).map(open).collect()
    }

    /// Nobody else closes them: the only call has already seen the list empty.
    #[test]
    fn files_added_while_a_call_stops_closing_are_not_forgotten() {
        let scratch = Scratch::new();
        std::fs::write(scratch.0.join("1.flac"), "").unwrap();
        let shared = Shared::idle(&scratch.0);
        let count = MAX_LEFT_OPEN + 1;
        // The last one is beyond the limit, so it keeps its permit.
        let permits = Arc::new(Semaphore::new(count));
        let take = || Arc::clone(&permits).try_acquire_owned().unwrap();
        let late = tracks(&shared, count)
            .into_iter()
            .map(|track| (track, take()));
        shared.late.lock().unwrap().extend(late);
        assert_eq!(permits.available_permits(), 0);

        let list = library_call(&shared, |library| library.list(None));
        assert!(runtime().block_on(list).is_ok());
        assert_eq!(shared.count_left_open(), 0);
        assert_eq!(permits.available_permits(), count);
    }

    #[test]
    fn a_file_beyond_the_limit_keeps_its_connection_until_it_is_closed() {
        let scratch = Scratch::new();
        std::fs::write(scratch.0.join("1.flac"), "").unwrap();
        let shared = Shared::idle(&scratch.0);
        let mut tracks = tracks(&shared, MAX_LEFT_OPEN + 2);
        let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        runtime().block_on(async {
            // The player is busy and its queue full, so it refuses every play.
            let (running, is_running) = std::sync::mpsc::channel();
            let (busy, release) = std::sync::mpsc::channel::<()>();
            let hand_over = |command| {
                let player = lock_player(&shared);
                assert!(player.as_ref().unwrap().hand_over(command).is_ok());
            };
            hand_over(Command::Hold { running, release });
            is_running.recv_timeout(Duration::from_secs(20)).unwrap();
            for _ in 0..4 {
                hand_over(Command::Pause);
            }
            // As for a client that is refused and then leaves.
            let refuse = async |track| {
                let permit = Arc::clone(&connections).try_acquire_owned().unwrap();
                let permit = Arc::new(permit);
                NO_THREADS.set(true);
                let result = carry_out(&shared, &permit, track).await;
                NO_THREADS.set(false);
                assert_eq!(result, Err(Error::Busy));
            };

            // One call hangs closing the first file, so the others pile up.
            let hang = shared.hang_closing.write().await;
            refuse(tracks.pop().unwrap()).await;
            let list = library_call(&shared, |library| library.list(None));
            assert!(timeout(Duration::from_millis(20), list).await.is_err());
            let begun = async {
                while shared.count_left_open() > 0 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            };
            timeout(Duration::from_secs(20), begun).await.unwrap();
            for count in 1..=MAX_LEFT_OPEN {
                refuse(tracks.pop().unwrap()).await;
                assert_eq!(shared.count_left_open(), count);
                assert_eq!(connections.available_permits(), MAX_CONNECTIONS);
            }
            refuse(tracks.pop().unwrap()).await;
            assert_eq!(shared.count_left_open(), MAX_LEFT_OPEN + 1);
            assert_eq!(connections.available_permits(), MAX_CONNECTIONS - 1);

            drop(hang);
            until_free(&shared, LIBRARY_CALLS).await;
            assert_eq!(shared.count_left_open(), 0);
            assert_eq!(connections.available_permits(), MAX_CONNECTIONS);
            drop(busy);
        });
    }
}
