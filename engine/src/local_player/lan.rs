// SPDX-License-Identifier: Apache-2.0
//! Runs the LAN service inside the player, and carries out the owner's commands
//! for its pairings.
//!
//! Playback never waits for any of this. Whatever can block runs on a thread of
//! its own, and a failure is only reported: by the commands, `status` and the
//! log. The service can end and start again while the player runs.

use super::{
    identity::{self, Folder},
    protocol::{LanAnswer, LanReport, PairCode, PairingEntry, RemovalSave, Response},
    LanListener, LanOptions,
};
use crate::{
    lan::{
        AccessList, ClockSample, GrantId, PairingError, Permission, RedeemError, GRANT_SECS,
        MAX_PAIRINGS,
    },
    lan_service::{
        LocalService, PairingHealth, PairingRevocation, PairingShutdownError, PairingStartError,
        RevocationSave,
    },
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use nix::fcntl::OFlag;
use std::{
    fs::OpenOptions,
    io::{self, Write},
    net::{IpAddr, SocketAddr, TcpListener},
    os::{fd::OwnedFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    pin::pin,
    sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    sync::oneshot,
    time::{sleep, timeout, Instant},
};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

const ADDRESS_MISSING: &str = "lan_address_missing";
const PORT_IN_USE: &str = "lan_port_in_use";
const LISTENER_FAILED: &str = "lan_listener_failed";
const NOT_PROTECTED: &str = "lan_process_not_protected";
const SERVICE_ENDED: &str = "lan_service_ended";
const STORAGE_SLOW: &str = "lan_storage_slow";
const UNAVAILABLE: &str = "lan_unavailable";
/// This version pairs nobody, as devices could not use the player.
const NOT_OFFERED: &str = "lan_player_not_offered";
const IDENTITY_IN_USE: &str = "identity_in_use";
const STORE_IN_USE: &str = "pairing_store_in_use";

/// Between two connections that are closed at once: under 32 a second.
const TURN_AWAY_PAUSE: Duration = Duration::from_millis(32);
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);
/// More than any sequence of failures says at once.
const LOG_LINES: usize = 16;
const FLUSH_WAIT: Duration = Duration::from_millis(500);
/// How long `unpair` waits for the disk. Well below the limit of a command.
const REMOVAL_WAIT: Duration = Duration::from_secs(5);
/// A save that runs for this long means that the storage does not answer.
const SLOW_SAVE: Duration = Duration::from_secs(3);
/// 1 January 2026. A clock before this was never set.
const EARLIEST_CLOCK: u64 = 1_767_225_600;

struct Timing {
    /// Before the first new attempt. Each further pause is twice as long.
    first_pause: Duration,
    longest_pause: Duration,
    /// How long an attempt may take, and an earlier player may still use the
    /// state, before that counts as a failure.
    patience: Duration,
}

const TIMING: Timing = Timing {
    first_pause: Duration::from_secs(1),
    longest_pause: Duration::from_secs(60),
    patience: Duration::from_secs(20),
};

/// Failures that can end without the owner. All others wait for a restart.
fn may_pass(category: &str) -> bool {
    matches!(
        category,
        ADDRESS_MISSING
            | PORT_IN_USE
            | LISTENER_FAILED
            | SERVICE_ENDED
            | IDENTITY_IN_USE
            | STORE_IN_USE
    )
}

enum Source {
    Address(SocketAddr),
    /// Kept for the life of the process. Each start gets a copy, and only one
    /// copy accepts at a time. Never `shutdown(2)` one: that ends them all.
    Passed(TcpListener),
    Unusable(&'static str),
}

/// Categories for the log. One thread writes them, as writing can block: only
/// that thread then waits, and what no longer fits is left out.
#[derive(Clone)]
struct Log(mpsc::SyncSender<Line>);

enum Line {
    Category(&'static str),
    /// Answered once everything before it is written.
    Flush(oneshot::Sender<()>),
}

impl Log {
    fn start(mut output: impl Write + Send + 'static) -> Self {
        let (lines, waiting) = mpsc::sync_channel(LOG_LINES);
        // Without a thread, nothing is logged. The commands still tell.
        let _ = std::thread::Builder::new()
            .name("local-player-log".into())
            .spawn(move || {
                for line in waiting {
                    match line {
                        // It may be full or closed, which must change nothing.
                        Line::Category(category) => {
                            let _ = writeln!(output, "{category}");
                        }
                        Line::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            });
        Self(lines)
    }

    fn say(&self, category: &'static str) {
        let _ = self.0.try_send(Line::Category(category));
    }

    async fn flush(&self) {
        let (done, written) = oneshot::channel();
        if self.0.try_send(Line::Flush(done)).is_ok() {
            let _ = timeout(FLUSH_WAIT, written).await;
        }
    }
}

pub(super) struct Lan {
    source: Source,
    state: PathBuf,
    owner: u32,
    timing: Timing,
    began: Instant,
    /// Keeps the key out of core dumps, and away from debuggers.
    protect: fn() -> nix::Result<()>,
    log: Log,
    /// The grant of the code that was issued last, however often the service
    /// starts.
    latest_code: Mutex<Option<GrantId>>,
    /// Locked only for steps that never wait for the disk.
    phase: Mutex<Phase>,
    /// Tests of pairing set this, as the service has no player yet.
    #[cfg(test)]
    pretend_offered: std::sync::atomic::AtomicBool,
}

enum Phase {
    Starting,
    Failed(&'static str),
    Running(Running),
    Stopped,
}

struct Running {
    /// Only `Lan::watch` has another one.
    service: Arc<LocalService>,
    /// Keeps other players away from the key.
    _folder: Folder,
    origin: String,
}

impl Running {
    /// Blocks for a few seconds at most, unless the service itself hangs.
    fn shut_down(self, log: &Log) {
        let Some(service) = Arc::into_inner(self.service) else {
            return log.say(UNAVAILABLE);
        };
        let Err(error) = service.shutdown() else {
            return;
        };
        let parts = error
            .get_ref()
            .and_then(|error| error.downcast_ref::<PairingShutdownError>());
        let Some(parts) = parts else {
            return log.say("lan_service_failed");
        };
        if parts.service.is_some() {
            log.say("lan_service_failed");
        }
        if parts.save.is_some() {
            log.say("pairing_save_unconfirmed");
        }
        if parts.directory_in_use {
            log.say("pairing_directory_in_use");
        }
    }
}

/// Why a command was not carried out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Refusal {
    error: &'static str,
    reason: Option<&'static str>,
}

impl From<&'static str> for Refusal {
    fn from(error: &'static str) -> Self {
        Self {
            error,
            reason: None,
        }
    }
}

impl Refusal {
    fn failed(reason: &'static str) -> Self {
        Self {
            error: "lan_failed",
            reason: Some(reason),
        }
    }
}

fn respond(answer: Result<LanAnswer, Refusal>) -> Response {
    match answer {
        Ok(answer) => Response {
            lan: Some(answer),
            ..Response::default()
        },
        Err(refusal) => Response {
            error: Some(refusal.error.to_owned()),
            reason: refusal.reason.map(str::to_owned),
            ..Response::default()
        },
    }
}

struct Removal {
    number: Option<u32>,
    found: bool,
    /// `None` if there was nothing to save.
    save: Option<PairingRevocation>,
}

impl Lan {
    /// `passed` is what systemd passed. Starts only the thread of the log.
    pub(super) fn new(
        options: LanOptions,
        passed: Result<Option<TcpListener>, &'static str>,
        owner: u32,
    ) -> Arc<Self> {
        let source = match (options.listener, passed) {
            (LanListener::Address(address), _) => Source::Address(address),
            (LanListener::Systemd, Ok(Some(listener))) => Source::Passed(listener),
            (LanListener::Systemd, Ok(None)) => Source::Unusable("lan_listener_not_passed"),
            (LanListener::Systemd, Err(category)) => Source::Unusable(category),
        };
        let protect = || nix::sys::prctl::set_dumpable(false);
        let log = Log::start(io::stderr());
        let state = options.state;
        Arc::new(Self::with(source, state, owner, TIMING, protect, log))
    }

    fn with(
        source: Source,
        state: PathBuf,
        owner: u32,
        timing: Timing,
        protect: fn() -> nix::Result<()>,
        log: Log,
    ) -> Self {
        Self {
            source,
            state,
            owner,
            timing,
            began: Instant::now(),
            protect,
            log,
            latest_code: Mutex::default(),
            phase: Mutex::new(Phase::Starting),
            #[cfg(test)]
            pretend_offered: true.into(),
        }
    }

    /// Keeps the service running. Never returns: abort it, and then call `stop`.
    pub(super) async fn run(self: Arc<Self>) {
        let mut pause = self.timing.first_pause;
        loop {
            let begun = Instant::now();
            let category = match self.start().await {
                Ok(running) => {
                    self.watch(running).await;
                    SERVICE_ENDED
                }
                Err(category) => category,
            };
            self.fail(category);
            if !may_pass(category) {
                self.turn_away().await;
            }
            if begun.elapsed() > self.timing.longest_pause {
                pause = self.timing.first_pause;
            }
            // The timeout is the usual end: this waits until the next attempt.
            let _ = timeout(pause, self.turn_away()).await;
            pause = (pause * 2).min(self.timing.longest_pause);
        }
    }

    /// Call it only after `run` was aborted and has ended. Waits for `limit` at
    /// most, and reports what went wrong only to the log.
    pub(super) async fn stop(&self, limit: Duration) {
        let phase = std::mem::replace(&mut *self.lock(), Phase::Stopped);
        if let Phase::Running(running) = phase {
            let log = self.log.clone();
            let ended = on_a_thread(move || running.shut_down(&log));
            if timeout(limit, ended).await.is_err() {
                self.log.say("pairing_save_unconfirmed");
            }
        }
        self.log.flush().await;
    }

    /// Makes one attempt. The thread opens the store first and takes the
    /// listener last, so that nothing here accepts beside the service.
    async fn start(&self) -> Result<Running, &'static str> {
        let (address, passed) = match &self.source {
            Source::Address(address) => (*address, false),
            Source::Passed(listener) => {
                let address = listener.local_addr().map_err(|_| LISTENER_FAILED)?;
                (address, true)
            }
            Source::Unusable(category) => return Err(category),
        };
        let (ask, mut asked) = oneshot::channel::<mpsc::Sender<io::Result<TcpListener>>>();
        let listener = move || {
            if !passed {
                return TcpListener::bind(address);
            }
            let gone = || io::Error::other("the player is shutting down");
            let (give, given) = mpsc::channel();
            ask.send(give).map_err(|_| gone())?;
            given.recv().map_err(|_| gone())?
        };
        let (state, owner, protect) = (self.state.clone(), self.owner, self.protect);
        let log = self.log.clone();
        // PLAYER LINK: `run` gets the only one, and lends it to each start here.
        let mut started = pin!(on_a_thread(move || {
            protect().map_err(|_| NOT_PROTECTED)?;
            // systemd can listen on an address that this computer lacks.
            if passed && is_ours(address.ip()) == Some(false) {
                return Err(ADDRESS_MISSING);
            }
            open(&state, owner, address, listener, &log)
        }));
        let mut patience = pin!(sleep(self.timing.patience));
        let (mut slow, mut given) = (false, false);
        loop {
            tokio::select! {
                biased;
                started = &mut started => return started.unwrap_or(Err(UNAVAILABLE)),
                // Nothing turns clients away any more when this runs.
                give = &mut asked, if !given => {
                    given = true;
                    if let Ok(give) = give {
                        let _ = give.send(self.copy_of_passed());
                    }
                }
                () = &mut patience, if !slow => {
                    slow = true;
                    self.fail(STORAGE_SLOW);
                }
                () = self.turn_away(), if slow && !given => {}
            }
        }
    }

    /// Returns once the service has ended by itself, and is shut down.
    async fn watch(&self, running: Running) {
        let service = Arc::clone(&running.service);
        *self.lock() = Phase::Running(running);
        service.terminated().await;
        drop(service);
        let phase = std::mem::replace(&mut *self.lock(), Phase::Failed(SERVICE_ENDED));
        if let Phase::Running(running) = phase {
            self.log.say(SERVICE_ENDED);
            let log = self.log.clone();
            on_a_thread(move || running.shut_down(&log)).await;
        }
    }

    /// Shows a failure, and logs it unless it is the same as before.
    fn fail(&self, category: &'static str) {
        let mut phase = self.lock();
        // An earlier player may still be ending.
        let handover = matches!(category, IDENTITY_IN_USE | STORE_IN_USE)
            && matches!(*phase, Phase::Starting)
            && self.began.elapsed() < self.timing.patience;
        let known = matches!(*phase, Phase::Failed(before) if before == category);
        if !handover && !known {
            *phase = Phase::Failed(category);
            self.log.say(category);
        }
    }

    /// Closes the connections to a passed listener at once, until cancelled.
    /// Nobody serves them, and their clients would wait in vain.
    async fn turn_away(&self) {
        let listener = self.copy_of_passed().and_then(|copy| {
            copy.set_nonblocking(true)?;
            tokio::net::TcpListener::from_std(copy)
        });
        let Ok(listener) = listener else {
            return std::future::pending().await;
        };
        loop {
            let accepted = listener.accept().await.is_ok();
            // An error can last, for example without free descriptors.
            sleep(if accepted {
                TURN_AWAY_PAUSE
            } else {
                ACCEPT_PAUSE
            })
            .await;
        }
    }

    fn copy_of_passed(&self) -> io::Result<TcpListener> {
        match &self.source {
            Source::Passed(listener) => listener.try_clone(),
            _ => Err(io::ErrorKind::NotFound.into()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn latest_code(&self) -> MutexGuard<'_, Option<GrantId>> {
        let latest = &self.latest_code;
        latest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `None` once the player shuts down.
    pub(super) fn report(&self) -> Option<LanReport> {
        let known = match &self.source {
            Source::Address(address) => Some(*address),
            Source::Passed(listener) => listener.local_addr().ok(),
            Source::Unusable(_) => None,
        };
        let (state, reason) = match &*self.lock() {
            Phase::Starting => ("starting", None),
            Phase::Failed(category) => ("failed", Some((*category).to_owned())),
            Phase::Running(running) if running.service.is_terminated() => {
                ("failed", Some(SERVICE_ENDED.to_owned()))
            }
            Phase::Running(_) => ("running", None),
            Phase::Stopped => return None,
        };
        Some(LanReport {
            state: state.to_owned(),
            reason,
            address: known.map(|address| format!("https://{address}")),
        })
    }

    /// Uses the running service. `work` must not wait for the disk.
    fn with_service<T>(
        &self,
        work: impl FnOnce(&Running) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        match &*self.lock() {
            Phase::Starting => Err("lan_starting".into()),
            Phase::Failed(category) => Err(Refusal::failed(*category)),
            Phase::Stopped => Err("shutting_down".into()),
            Phase::Running(running) if running.service.is_terminated() => {
                Err(Refusal::failed(SERVICE_ENDED))
            }
            Phase::Running(running) => work(running),
        }
    }

    pub(super) fn pair(&self, view_only: bool) -> Response {
        respond(self.with_service(|running| self.issue(running, view_only)))
    }

    fn is_offered(&self, service: &LocalService) -> bool {
        #[cfg(test)]
        if self
            .pretend_offered
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return true;
        }
        service.offers_player()
    }

    fn issue(&self, running: &Running, view_only: bool) -> Result<LanAnswer, Refusal> {
        let service = &running.service;
        if !self.is_offered(service) {
            return Err(NOT_OFFERED.into());
        }
        let now = ClockSample::now().map_err(|_| "clock_not_set")?;
        if now.unix_seconds < EARLIEST_CLOCK {
            return Err("clock_not_set".into());
        }
        let clock_warning = service.pairing_health().map_err(refusal)?.clock_behind;
        if service.paired_controllers().map_err(refusal)?.len() >= MAX_PAIRINGS {
            return Err("pairing_no_place".into());
        }
        let new_key = service.last_pairing_number().map_err(refusal)? == 0;
        let permission = if view_only {
            Permission::Read
        } else {
            Permission::Control
        };
        let handoff = service
            .issue_grant(permission, AccessList::for_local_player())
            .map_err(refusal)?;
        let code = Zeroizing::new(URL_SAFE_NO_PAD.encode(&*handoff.envelope));
        let code = PairCode::new(code).ok_or(Refusal::failed(UNAVAILABLE))?;
        *self.latest_code() = Some(handoff.id);
        Ok(LanAnswer::Pair {
            address: running.origin.clone(),
            code,
            expires_in_seconds: GRANT_SECS,
            new_key,
            clock_warning,
        })
    }

    pub(super) fn paired(&self) -> Response {
        let latest = *self.latest_code();
        respond(self.with_service(|running| {
            let controllers = running.service.paired_controllers().map_err(refusal)?;
            let health = running.service.pairing_health().map_err(refusal)?;
            Ok(LanAnswer::Paired {
                health: health_names(&health, controllers.len()),
                pairings: controllers
                    .iter()
                    .map(|controller| PairingEntry {
                        number: controller.number,
                        control: controller.permission == Permission::Control,
                        paired_at: controller.paired_at_unix_seconds,
                        expires_at: controller.expires_at_unix_seconds,
                        latest_code: latest == Some(controller.grant_id),
                    })
                    .collect(),
            })
        }))
    }

    pub(super) async fn unpair(&self, pairing: &str) -> Response {
        let removal = match self.with_service(|running| self.remove(running, pairing)) {
            Ok(removal) => removal,
            Err(refusal) => return respond(Err(refusal)),
        };
        let saved = match removal.save {
            None => RemovalSave::RemovedBefore,
            Some(save) => match on_a_thread(move || save.wait(REMOVAL_WAIT)).await {
                Some(Ok(RevocationSave::Saved)) => RemovalSave::Saved,
                Some(Ok(RevocationSave::NotSaved(_))) => RemovalSave::NotSaved,
                Some(Ok(RevocationSave::DirectoryReplaced)) => RemovalSave::DirectoryReplaced,
                // Also if no thread can wait: the save itself still runs.
                Some(Err(_)) | None => RemovalSave::StillSaving,
            },
        };
        respond(Ok(LanAnswer::Unpair {
            number: removal.number,
            found: removal.found,
            saved,
        }))
    }

    /// Up to 10 digits are a number, and anything else must be a grant ID.
    fn remove(&self, running: &Running, pairing: &str) -> Result<Removal, Refusal> {
        let service = &running.service;
        let digits = pairing.bytes().all(|byte| byte.is_ascii_digit());
        let named = if (1..=10).contains(&pairing.len()) && digits {
            Err(pairing.parse::<u32>().ok()) // `None` if it is too large.
        } else {
            Ok(GrantId::parse(pairing).map_err(|_| "malformed_request")?)
        };
        let listed = service.paired_controllers().map_err(refusal)?;
        let listed = listed.iter().find(|controller| match named {
            Ok(id) => controller.grant_id == id,
            Err(number) => Some(controller.number) == number,
        });
        let path = self.state.join("pairings");
        let reopen = move || open_directory(&path);

        let grant = listed.map(|controller| controller.grant_id).or(named.ok());
        if let Some(id) = grant {
            // Saves again even if that grant is gone.
            let save = service.revoke_grant_saved(id, reopen).map_err(refusal)?;
            return Ok(Removal {
                number: listed.map(|controller| controller.number),
                found: save.found,
                save: Some(save),
            });
        }
        // The list does not name it. If it ever existed, this is a repetition.
        let last = service.last_pairing_number().map_err(refusal)?;
        let number = named.err().flatten();
        let number = number.filter(|number| (1..=last).contains(number));
        let save = number.map(|_| service.save_pairings(reopen));
        Ok(Removal {
            number,
            found: false,
            save: save.transpose().map_err(refusal)?,
        })
    }
}

fn refusal(error: PairingError) -> Refusal {
    match error {
        PairingError::Capacity => "pairing_capacity".into(),
        PairingError::InvalidGrant | PairingError::Unavailable => Refusal::failed(UNAVAILABLE),
    }
}

/// Fixed names of what the owner should know, without repetition.
fn health_names(health: &PairingHealth, paired: usize) -> Vec<String> {
    let failed_save = match (health.save_error, health.failed_pairing) {
        (Some(error), _) | (None, Some(RedeemError::NotSaved(error))) => Some(error),
        _ => None,
    };
    let full = failed_save.is_some_and(|error| error.no_space());
    let slow = health.saving_for.is_some_and(|time| time >= SLOW_SAVE);
    // The others are shown by what is true now.
    let failed_pairing = matches!(
        health.failed_pairing,
        Some(RedeemError::NotSaved(_) | RedeemError::Pairing(_))
    );
    [
        (health.restart_needed, "restart_needed"),
        (health.unsaved_removal, "unsaved_removal"),
        (full, "storage_full"),
        (health.save_error.is_some() && !full, "save_failed"),
        (slow, "storage_slow"),
        (health.clock_behind, "clock_behind"),
        (paired >= MAX_PAIRINGS, "pairing_no_place"),
        (failed_pairing && !full, "pairing_failed"),
    ]
    .into_iter()
    .filter(|(applies, _)| *applies)
    .map(|(_, name)| name.to_owned())
    .collect()
}

/// Opens the key and the store, and starts the service. Blocks on the disk,
/// without a limit.
fn open(
    state: &Path,
    owner: u32,
    address: SocketAddr,
    listener: impl FnOnce() -> io::Result<TcpListener>,
    log: &Log,
) -> Result<Running, &'static str> {
    let folder = Folder::open(state, owner).map_err(identity::Error::category)?;
    let now = ClockSample::now().map_err(|_| identity::Error::Clock.category())?;
    let identity = folder
        .load(address.ip(), now.unix_seconds)
        .map_err(identity::Error::category)?;
    if identity.created {
        log.say("identity_key_created");
    }
    if let Some(error) = identity.not_renewed {
        log.say(error.category());
    }
    let pairings = folder.pairings().map_err(identity::Error::category)?;
    let origin = format!("https://{address}");
    let service = LocalService::start_stored(
        address,
        &origin,
        identity.leaf.clone(),
        identity.key().clone_key(),
        pairings,
        listener,
    )
    .map_err(|error| start_category(&error))?;
    Ok(Running {
        service: Arc::new(service),
        _folder: folder,
        origin,
    })
}

fn start_category(error: &PairingStartError) -> &'static str {
    match error {
        PairingStartError::Store(error) => error.category(),
        PairingStartError::Listener(error) => match error.kind() {
            io::ErrorKind::AddrNotAvailable => ADDRESS_MISSING,
            io::ErrorKind::AddrInUse => PORT_IN_USE,
            _ if error.raw_os_error().is_some() => LISTENER_FAILED,
            _ => UNAVAILABLE,
        },
    }
}

/// By its path, as the next start will find it.
fn open_directory(path: &Path) -> io::Result<OwnedFd> {
    let flags = OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW;
    let mut options = OpenOptions::new();
    options.read(true).custom_flags(flags.bits());
    options.open(path).map(OwnedFd::from)
}

/// Whether this computer has the address now. Asks `/proc`, as the player may
/// not open a network socket. `None` if that does not tell.
fn is_ours(address: IpAddr) -> Option<bool> {
    if address.is_loopback() {
        return Some(true);
    }
    match address {
        IpAddr::V4(address) => {
            let table = std::fs::read_to_string("/proc/net/fib_trie").ok()?;
            lists_v4(&table, &address.to_string())
        }
        IpAddr::V6(address) => {
            let table = std::fs::read_to_string("/proc/net/if_inet6").ok()?;
            let own = format!("{:032x}", u128::from(address));
            Some(table.lines().any(|line| line.starts_with(&own)))
        }
    }
}

/// An own address is a leaf of the tree, followed by its routes:
/// `|-- 192.168.1.20`, then `/32 host LOCAL`.
fn lists_v4(table: &str, address: &str) -> Option<bool> {
    let (mut leaf, mut any) = (None, false);
    for line in table.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix("|-- ") {
            leaf = Some(name);
        } else if line == "/32 host LOCAL" {
            any = true;
            if leaf == Some(address) {
                return Some(true);
            }
        }
    }
    // Every computer has 127.0.0.1. Without it, this is not the format we know.
    any.then_some(false)
}

/// Not on Tokio's pool: that panics if no thread can start. `None` if so, or if
/// `work` panicked. Whoever gives up waiting leaves the thread behind.
async fn on_a_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (answer, answered) = oneshot::channel();
    std::thread::Builder::new()
        .name("local-player-network".into())
        .spawn(move || drop(answer.send(work())))
        .ok()?;
    answered.await.ok()
}
