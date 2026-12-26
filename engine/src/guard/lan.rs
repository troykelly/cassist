// SPDX-License-Identifier: Apache-2.0
//! Runs the LAN service inside the player, and carries out the owner's commands
//! for its pairings.
//!
//! Playback never waits for any of this. Whatever can block runs on a thread of
//! its own, and a failure is only reported: by the commands, `status` and the
//! log. The service can end and start again while the player runs.

use super::{
    addresses::{self, NoHome, Reachable},
    announce::{self, Announced},
    audio::{self, try_limits, try_limits_again, Helpers, Limits, Trial},
    backup::{spool, Archive},
    identity::{self, Access, Folder, When},
    protocol::{LanAnswer, LanReport, LastBackup, PairCode, PairingEntry, RemovalSave, Response},
    server::thread_builder,
    volume::Saved,
    LanListener, LanOptions,
};
use crate::{
    cards::{self, Cards},
    lan::{
        last_used, AccessList, AccessReason, AccessRefused, AccessState, ClockSample, CodeRefused,
        ControllerId, GrantId, PairedController, PairingError, Permission, RedeemError, Removals,
        GRANT_SECS, MAX_PAIRINGS,
    },
    lan_service::{
        networks::{self, Networks},
        Everywhere, LocalService, PairingHealth, PairingRevocation, PairingShutdownError,
        PairingStartError, PlayerLink, RevocationSave, WebName,
    },
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rustls::pki_types::CertificateDer;
use socket2::{Domain, Socket, Type};
use std::{
    convert::Infallible,
    fs::File,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    pin::pin,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering},
        mpsc, Arc, Mutex, MutexGuard, OnceLock, PoisonError,
    },
    time::Duration,
};
use tokio::{
    sync::{oneshot, watch, Semaphore},
    time::{sleep, timeout, Instant},
};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

const ADDRESS_MISSING: &str = "lan_address_missing";
const PORT_IN_USE: &str = "lan_port_in_use";
const LISTENER_FAILED: &str = "lan_listener_failed";
/// Also a note in the list of pairings.
const ADDRESS_CHANGED: &str = "address_changed";
/// No device could reach it at an address that stays.
const NO_PRIVATE_ADDRESS: &str = "no_private_address";
/// The network cards cannot be read now, so only this computer gets in. It is tried again
/// all the time.
const HOME_UNKNOWN: &str = "home_network_unknown";
/// The network cards were read, and none of them is at home. So only this computer gets in.
const NO_HOME: &str = "no_home_network";
/// Nobody can tell what kind one of the cards is, so only this computer gets in over it. That
/// can stay, if it is of a kind that the reader of the cards does not know.
const CARD_UNCLEAR: &str = "network_card_unclear";
/// The networks that the owner added could not be read.
const NETWORKS_LOST: &str = "home_networks_lost";
const PUBLIC_CARD: &str = "This computer has a public address, so devices with only a public \
                           IPv6 address are not let in.";
const NOT_PROTECTED: &str = "lan_process_not_protected";
const HELPERS_NOT_PROTECTED: &str = "lan_helpers_not_protected";
/// The same, but a key lies open, so `ffmpeg` keeps them and no music plays.
const KEY_OPEN: &str = "lan_key_unprotected";
/// `ffmpeg` failed when it was tried out with its limits.
const HELPERS_UNCLEAR: &str = "lan_helpers_unclear";
/// That took too long. It is tried again while the music plays.
const HELPERS_SLOW: &str = "lan_helpers_slow";
const SOUND_NOT_DIRECT: &str = "lan_sound_not_direct";
const SERVICE_ENDED: &str = "lan_service_ended";
const STORAGE_SLOW: &str = "lan_storage_slow";
/// The system had no thread to spare, which can pass within moments.
const NO_THREAD: &str = "lan_no_thread";
const CLOCK_WRONG: &str = "identity_clock_wrong";
const CLOCK_AHEAD: &str = "pairing_clock_ahead";
const STORED_CLOCK_AHEAD: &str = "pairing_stored_clock_ahead";
const UNAVAILABLE: &str = "lan_unavailable";
/// It was in use, or its disk was slow, when the player had to start. Lasts until
/// the next start.
const STATE_NOT_READY: &str = "state_directory_not_ready";
const STATE_OPENED: &str = "state_directory_opened";
/// Nobody wants network control, but there can be a key.
const OFF: &str = "lan_off";
/// The lock for helpers in the runtime folder could not be made.
const NO_LOCK: &str = "lan_lock_unavailable";
const CLAIM_PAUSE: Duration = Duration::from_millis(50);
/// How long `ffmpeg` may take for a moment of silence in every format.
const CHECK_LIMIT: Duration = Duration::from_secs(4);
/// The same with the lowest priority, once the music no longer waits for it.
const LATER_CHECK_LIMIT: Duration = Duration::from_secs(60);
/// How often to see whether a track is still being opened.
const QUIET_PAUSE: Duration = Duration::from_millis(100);
/// A device could not use the player, so nobody is paired. The player always lends
/// itself to the service, so this protects only against a fault here.
const NOT_OFFERED: &str = "lan_player_not_offered";
pub(crate) const NOT_FIRST: &str = "not_first_setup";
const PAIRING_NOW: &str = "pairing_now";
const IDENTITY_IN_USE: &str = "identity_in_use";
const STORE_IN_USE: &str = "pairing_store_in_use";
const SAVE_UNKNOWN: &str = "pairing_save_unknown";
const SAVE_FAILED: &str = "pairing_save_failed";
const SAVE_NO_SPACE: &str = "pairing_save_no_space";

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
/// Work that is only quick ends within this time.
const SETTLE_WAIT: Duration = Duration::from_secs(1);
/// Between two tries to save the certificates of the addresses.
const LONGEST_SAVE_PAUSE: Duration = Duration::from_secs(60 * 60);
/// A clock before this was never set.
const EARLIEST_CLOCK: u64 = crate::BUILT;

struct Timing {
    /// How long the player waits at its start for each lock and for the state
    /// folder, and again if that is just being opened then.
    claim: Duration,
    /// What the look at other programs may take beyond the two seconds that fit into the
    /// rest of that wait.
    longer_look: Duration,
    /// Before the first new attempt. Each further pause is twice as long.
    first_pause: Duration,
    longest_pause: Duration,
    /// How long an attempt may take, and an earlier player may still use the
    /// state, before that counts as a failure.
    patience: Duration,
    /// How often to see whether the state folder is still closed.
    look_again: Duration,
    /// How often to see whether the certificate has to be renewed.
    look_at_certificate: Duration,
    /// For how long the clock must have gone on without a jump before that. Otherwise,
    /// one that is years ahead for a moment would lock devices out.
    steady: Duration,
    /// The same before a start replaces a certificate that seems to have ended.
    settled: Duration,
}

/// Notices if the clock jumps, by the time since the computer started, which goes on
/// while it sleeps.
#[derive(Default)]
struct Clock {
    /// The clock and that time when both were first seen, or since the last jump.
    since: Option<(u64, Duration)>,
    has_jumped: bool,
}

impl Clock {
    /// Looks at both now. Returns for how long they have gone on together.
    fn look(&mut self, now: u64, up: Duration) -> Duration {
        const JUMP: u64 = 60 * 60;
        // Before this it was never set, so its first jump is none.
        if now < EARLIEST_CLOCK {
            return Duration::ZERO;
        }
        if let Some((then, start)) = self.since {
            let passed = up.saturating_sub(start);
            if now.abs_diff(then + passed.as_secs()) <= JUMP {
                return passed;
            }
            self.has_jumped = true;
        }
        self.since = Some((now, up));
        Duration::ZERO
    }
}

const TIMING: Timing = Timing {
    claim: Duration::from_secs(5),
    longer_look: Duration::from_secs(8),
    first_pause: Duration::from_secs(1),
    longest_pause: Duration::from_secs(60),
    patience: Duration::from_secs(20),
    look_again: Duration::from_secs(60),
    look_at_certificate: Duration::from_secs(24 * 60 * 60),
    steady: Duration::from_secs(20 * 60 * 60),
    settled: Duration::from_secs(10 * 60),
};

/// Failures that can end without the owner. All others wait for a restart.
fn may_pass(category: &str) -> bool {
    matches!(
        category,
        ADDRESS_MISSING
            | PORT_IN_USE
            | LISTENER_FAILED
            | SERVICE_ENDED
            | NO_THREAD
            // Many small computers have no battery for their clock. It is right
            // once the time has come over the network, often after this start.
            // The other two compare it with the time in the saved pairings.
            | CLOCK_WRONG
            | CLOCK_AHEAD
            | STORED_CLOCK_AHEAD
            | IDENTITY_IN_USE
            | STORE_IN_USE
            // The first save of a start. The disk can have room again a minute later, and
            // a restart by hand would forget whom this player has removed.
            | SAVE_UNKNOWN
            | SAVE_FAILED
            | SAVE_NO_SPACE
    )
}

/// What this needs from the system, so that tests can replace it.
#[derive(Clone, Copy)]
struct System {
    /// Keeps the key out of core dumps, and away from debuggers.
    protect: fn() -> nix::Result<()>,
    /// Makes sure that nobody else is inside the state folder.
    settle: fn(identity::Unsettled) -> Result<Folder, identity::Error>,
    /// Whether `ffmpeg` works with its limits.
    try_limits: fn(&Path) -> Trial,
    /// The same beside the music, until it is done or the function says to give up.
    try_again: fn(&Path, &dyn Fn() -> bool) -> Trial,
    /// The clock, in Unix seconds. `None` if it is before 1970.
    now: fn() -> Option<u64>,
    /// Since the computer started, with the time that it slept.
    up: fn() -> Duration,
}

const SYSTEM: System = System {
    protect: || nix::sys::prctl::set_dumpable(false),
    settle: identity::Unsettled::settle,
    try_limits: |ffmpeg| try_limits(ffmpeg, CHECK_LIMIT),
    try_again: |ffmpeg, give_up| try_limits_again(ffmpeg, LATER_CHECK_LIMIT, give_up),
    now: || ClockSample::now().ok().map(|now| now.unix_seconds),
    up: || {
        let clock = nix::time::ClockId::CLOCK_BOOTTIME;
        clock.now().map_or(Duration::ZERO, Duration::from)
    },
};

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
    Text(String),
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
                        Line::Text(text) => {
                            let _ = writeln!(output, "{text}");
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

    /// Which program is in the way. It chose its name, of which only plain characters
    /// are left. No path.
    fn unseen(&self, program: identity::Program, error: nix::errno::Errno) {
        let text = format!("state_directory_unclear: {program} ({error:?})");
        let _ = self.0.try_send(Line::Text(text));
    }

    /// Whether somebody is surely inside, after one look of a running service. If nobody
    /// knows, that is said again only for another reason, or once a look has found nobody.
    fn looked(&self, entered: Result<bool, identity::Error>, said: &mut Option<&str>) -> bool {
        match entered {
            Ok(entered) => {
                *said = None;
                return entered;
            }
            Err(error) if *said == Some(error.category()) => {}
            Err(identity::Error::Unseen(program, number)) => {
                *said = Some("state_directory_unclear");
                self.unseen(program, number);
            }
            Err(error) => self.say_once(error.category(), said),
        }
        false
    }

    /// Home Assistant's page made a code that can change everything. Never the code.
    fn setup_code(&self, reason: AccessReason, user: &str) {
        let user = known_user(user);
        let reason = match reason {
            AccessReason::First => "first",
            AccessReason::Lost => "lost",
        };
        let text = format!("setup_code_made: home_assistant, {reason}, user {user}");
        let _ = self.0.try_send(Line::Text(text));
    }

    /// Never the name of the device, which comes from outside.
    fn removed(&self, id: ControllerId, user: &str) {
        let (id, user) = (id.wire(), known_user(user));
        let text = format!("device_removed: home_assistant, {id}, user {user}");
        let _ = self.0.try_send(Line::Text(text));
    }

    fn say_once(&self, category: &'static str, said: &mut Option<&str>) {
        if said.replace(category) != Some(category) {
            self.say(category);
        }
    }

    async fn flush(&self) {
        let (done, written) = oneshot::channel();
        if self.0.try_send(Line::Flush(done)).is_ok() {
            let _ = timeout(FLUSH_WAIT, written).await;
        }
    }
}

pub(crate) struct Lan {
    source: Source,
    state: PathBuf,
    announce: bool,
    owner: u32,
    timing: Timing,
    began: Instant,
    system: System,
    log: Log,
    /// The grant of the code that was issued last, however often the service
    /// starts.
    latest_code: Mutex<Option<GrantId>>,
    /// Pairings up to this number may look for an earlier address, or 0. Known
    /// only to the start that changed it, so it is kept until the player ends.
    moved_with: Arc<AtomicU32>,
    /// The private directory of the socket.
    runtime: PathBuf,
    /// The time and the pairings of the backup that was handed over last, until the
    /// command says that it is on a disk.
    exported: Mutex<Option<HandedOver>>,
    /// For `status`: see `full_report`.
    looks: Arc<Semaphore>,
    /// Locked exclusively while the state folder is opened, and then shared with
    /// every helper. `None` if it could not be made.
    barrier: Option<File>,
    /// The state folder, or why there is none. Set by `claim`, and after that only given up.
    claimed: Mutex<Option<Claimed>>,
    /// The volume in the state folder, read as soon as that is shut. So it is also known if the
    /// folder cannot be used after that, for example because the look at other programs failed.
    volume: Arc<OnceLock<Saved>>,
    /// The program that could not be looked at, for `status`.
    unseen: Arc<Mutex<Option<identity::Program>>>,
    /// How `ffmpeg` runs since `claim`.
    limits: OnceLock<Arc<Limits>>,
    /// For another trial.
    ffmpeg: OnceLock<PathBuf>,
    /// Locked only for steps that never wait for the disk.
    phase: Mutex<Phase>,
    /// The owner's own name for this engine, with its certificate, for every start of the
    /// service.
    web: Arc<WebName>,
    /// Whom any service of this process has removed, for the next one.
    removals: Arc<Removals>,
    clock: Arc<Mutex<Clock>>,
    certifying: tokio::sync::Mutex<()>,
    /// For announcements. See `reachable`.
    reachable: watch::Sender<Vec<Reachable>>,
    /// The networks that the owner added, once they are read.
    networks: Arc<Mutex<Option<Networks>>>,
    /// One change at a time, until it is on the disk.
    changing: tokio::sync::Mutex<()>,
    /// The addresses whose certificates were to be stored when that worked last. One can
    /// become temporary, or stop being so, while it stays the same address.
    stored_for: Mutex<Vec<IpAddr>>,
    /// Whether a certificate in use could not be saved. `follow_cards` tries it again.
    unsaved: watch::Sender<bool>,
    /// The address that new devices got last, also while it is away.
    last_own: Arc<Mutex<Option<IpAddr>>>,
    /// Only if it listens on all addresses, and then for every start.
    cards: OnceLock<watch::Receiver<Cards>>,
}

type Claimed = Result<Arc<Folder>, &'static str>;

struct HandedOver {
    time: u64,
    pairings: Option<Zeroizing<Vec<u8>>>,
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
    folder: Arc<Folder>,
    /// Only while the service runs, and with its own key.
    announced: Option<Announced>,
}

impl Running {
    /// Why the service cannot be used, until it has started again.
    fn trouble(&self) -> Option<&'static str> {
        if self.service.is_terminated() {
            Some(SERVICE_ENDED)
        } else if !self.service.certificate_fits() {
            Some(CLOCK_WRONG)
        } else {
            None
        }
    }

    /// Blocks for a few seconds at most, unless the service itself hangs.
    fn shut_down(self, log: &Log) {
        // First, so that nobody comes any more.
        if let Some(announced) = self.announced {
            announced.end();
        }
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

/// Tells a trial to end once nobody waits for it any more.
#[derive(Default)]
struct GiveUp(Arc<AtomicBool>);

impl Drop for GiveUp {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[allow(dead_code, reason = "for the operations of the owner's page")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NetworkError {
    Refused(networks::Error),
    /// Nothing has changed.
    NotSaved,
    /// Network control does not run, or not on all addresses.
    Unavailable,
}

/// Announces nothing any more once it is dropped.
struct Quiet<'a>(&'a watch::Sender<Vec<Reachable>>);

impl Drop for Quiet<'_> {
    fn drop(&mut self) {
        self.0.send_replace(Vec::new());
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

/// It comes from outside, so it is written only in the form that it has there.
fn known_user(user: &str) -> &str {
    let known = (1..=64).contains(&user.len()) && user.bytes().all(|b| b.is_ascii_hexdigit());
    if known {
        user
    } else {
        "unknown"
    }
}

/// One paired device, for the page in Home Assistant. Times are in Unix seconds.
#[allow(dead_code, reason = "that page is not in the engine yet")]
pub(crate) struct AccessDevice {
    /// Never given to another device.
    pub(crate) id: ControllerId,
    /// The device chose it. Cleaned, and can be empty.
    pub(crate) name: String,
    pub(crate) right: Permission,
    pub(crate) paired_at: u64,
    /// `None` if it was never used.
    pub(crate) last_used: Option<u64>,
    /// It has no access any more, but a restart may bring it back.
    pub(crate) removed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccessRemoval {
    Saved,
    /// It has no access now. A restart may bring it back, so try again.
    NotSaved,
    /// The same, but the disk may still answer.
    StillSaving,
    /// There is no such device, and nothing is left to save about it.
    Gone,
}

/// As the page in Home Assistant shows it, `XXXX-XXXX`.
#[allow(dead_code, reason = "that page is not in the engine yet")]
pub(crate) struct AccessCode {
    /// Tells this code from every other one. Not a secret, and not to be shown.
    pub(crate) id: GrantId,
    pub(crate) code: Zeroizing<String>,
    pub(crate) life: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccessCodeRefused {
    /// Another reason holds than the one that the person saw.
    Changed,
    /// A code lives that must not be ended.
    Living,
    Unavailable(AccessTrouble),
}

/// Why this page can offer no code now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccessTrouble {
    Starting,
    /// A device is being paired just now. Try again in a moment.
    Saving,
    Clock,
    /// The pairings cannot be used, or network control failed.
    Pairings,
    /// No place for another device.
    Full,
    /// No new device could reach this computer now: it is not connected, has no network of a
    /// home, or does not know its networks.
    Network,
}

impl From<Refusal> for AccessTrouble {
    fn from(refusal: Refusal) -> Self {
        match refusal.error {
            "lan_starting" => Self::Starting,
            "clock_not_set" | "clock_behind" | "certificate_renewing" => Self::Clock,
            "pairing_no_place" => Self::Full,
            HOME_UNKNOWN | NO_HOME | NO_PRIVATE_ADDRESS => Self::Network,
            _ => Self::Pairings,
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

/// What is left of network control that is off, but whose key can still be there.
pub(crate) struct Off {
    limits: Arc<Limits>,
    is_direct: bool,
    /// Why the folder may not be shut, if that is so.
    open: Option<&'static str>,
}

impl Off {
    /// `None` only if this start showed that the key is out of reach of the helpers of this
    /// player. Nobody looks again later, or for one that an earlier player left over.
    pub(crate) fn report(&self) -> Option<LanReport> {
        // The worst first: every program could get into an open folder.
        let reason = if let Some(category) = self.open {
            category
        } else if !self.limits.apply() {
            HELPERS_NOT_PROTECTED
        } else if !self.is_direct {
            SOUND_NOT_DIRECT
        } else {
            return None;
        };
        Some(LanReport {
            state: "off".to_owned(),
            program: None,
            reason: Some(reason.to_owned()),
            address: None,
            fingerprint: None,
            last_backup: None,
            cards: Vec::new(),
            closed: Vec::new(),
            saw: Vec::new(),
        })
    }
}

impl Lan {
    /// `passed` is what systemd passed, and `runtime` the private directory of the
    /// socket. Starts only the thread of the log.
    pub(crate) fn new(
        options: LanOptions,
        passed: Result<Option<TcpListener>, &'static str>,
        owner: u32,
        runtime: &Path,
    ) -> Arc<Self> {
        let source = match (options.listener, passed) {
            (LanListener::Address(address), _) => Source::Address(address),
            (LanListener::Systemd, Ok(Some(listener))) => Source::Passed(listener),
            (LanListener::Systemd, Ok(None)) => Source::Unusable("lan_listener_not_passed"),
            (LanListener::Systemd, Err(category)) => Source::Unusable(category),
            (LanListener::None, _) => Source::Unusable(OFF),
        };
        let log = Log::start(io::stderr());
        let (state, announce) = (options.state, options.announce);
        let mut lan = Self::with(source, state, owner, TIMING, SYSTEM, log);
        lan.barrier = identity::open_barrier(runtime).ok();
        lan.runtime = runtime.to_owned();
        lan.announce = announce;
        Arc::new(lan)
    }

    fn with(
        source: Source,
        state: PathBuf,
        owner: u32,
        timing: Timing,
        system: System,
        log: Log,
    ) -> Self {
        Self {
            source,
            state,
            announce: false,
            owner,
            timing,
            began: Instant::now(),
            system,
            log,
            latest_code: Mutex::default(),
            moved_with: Arc::default(),
            runtime: PathBuf::new(),
            exported: Mutex::default(),
            looks: Arc::new(Semaphore::new(1)),
            barrier: None,
            claimed: Mutex::default(),
            volume: Arc::default(),
            unseen: Arc::default(),
            limits: OnceLock::new(),
            ffmpeg: OnceLock::new(),
            phase: Mutex::new(Phase::Starting),
            web: Arc::default(),
            removals: Arc::default(),
            clock: Arc::default(),
            certifying: tokio::sync::Mutex::default(),
            reachable: watch::Sender::default(),
            networks: Arc::default(),
            changing: tokio::sync::Mutex::default(),
            stored_for: Mutex::default(),
            unsaved: watch::Sender::default(),
            last_own: Arc::default(),
            cards: OnceLock::new(),
        }
    }

    fn cards(&self) -> &watch::Receiver<Cards> {
        let runtime = tokio::runtime::Handle::current();
        self.cards.get_or_init(|| cards::watch(&runtime))
    }

    /// Opens the state folder and closes it behind itself. Call this once, before
    /// any helper program can run: one that was taken over could use that moment.
    /// So a failure lasts until the player is started again. Holds up the music
    /// only if something is wrong: for some seconds, or for as long as the disk
    /// hangs while the folder is open.
    ///
    /// Returns how the helpers have to run from now on. `ffmpeg` gets limits also
    /// if the folder cannot be used now, because there can be a key in it. It runs
    /// without them only if this system can never limit a helper, and no key lies
    /// open.
    pub(crate) async fn claim(&self, audio: &audio::Config) -> Helpers {
        const WAITING: u8 = 0;
        const OPENING: u8 = 1;
        const TOO_LATE: u8 = 2;
        const SHUT: u8 = 3;
        // First, because a helper could keep a way into this process.
        let protected = (self.system.protect)();
        let off = self.is_off();
        let alone = match audio.is_direct() {
            // The folder is not opened then, so nothing is waited for.
            _ if off => Err(OFF),
            true => self.wait_until_alone().await,
            false => Err(SOUND_NOT_DIRECT),
        };
        let step = Arc::new(AtomicU8::new(WAITING));
        let turn = |step: &AtomicU8, to| {
            let turned = step.compare_exchange(WAITING, to, Ordering::SeqCst, Ordering::SeqCst);
            turned.is_ok()
        };
        let (state, owner, system) = (self.state.clone(), self.owner, self.system);
        let (ffmpeg, limit) = (audio.ffmpeg.clone(), self.timing.claim);
        let own = Arc::clone(&step);
        let limits = Arc::new(Limits::default());
        limits.wanted.store(true, Ordering::SeqCst);
        let tried = Arc::clone(&limits);
        // Not part of the answer, because the disk can delay that. One that comes
        // after the answer still counts for the helpers from then on.
        let lifelines = Arc::<Mutex<Vec<OwnedFd>>>::default();
        let keep = {
            let lifelines = Arc::clone(&lifelines);
            move |lifeline: OwnedFd| {
                lock(&lifelines).push(lifeline);
            }
        };
        let keep_barrier = keep.clone();
        let (unseen, log) = (Arc::clone(&self.unseen), self.log.clone());
        let volume = Arc::clone(&self.volume);
        let claim = move || {
            let trial = (system.try_limits)(&ffmpeg);
            tried.work.store(trial == Trial::Work, Ordering::SeqCst);
            tried
                .refused
                .store(trial == Trial::NotPossible, Ordering::SeqCst);
            let opened = || {
                protected.map_err(|_| NOT_PROTECTED)?;
                match trial {
                    // Every helper of this run has its limits or does not start, so the
                    // folder can be opened now. Later, it cannot. `run` tries again.
                    Trial::Work | Trial::Slow => {}
                    Trial::NotPossible => return Err(HELPERS_NOT_PROTECTED),
                    Trial::Unclear => return Err(HELPERS_UNCLEAR),
                }
                alone?;
                let locked = Instant::now() + limit;
                loop {
                    let begin = || turn(&own, OPENING);
                    match Folder::open(&state, owner, Access::Closed, begin) {
                        // An earlier player, or one of its helpers, is still ending.
                        Err(identity::Error::InUse)
                            if own.load(Ordering::SeqCst) == WAITING && Instant::now() < locked =>
                        {
                            std::thread::sleep(CLAIM_PAUSE);
                        }
                        Err(identity::Error::InUse) => return Err(STATE_NOT_READY),
                        Ok(folder) => {
                            own.store(SHUT, Ordering::SeqCst);
                            keep(folder.lifeline().map_err(|_| STATE_NOT_READY)?);
                            let _ = volume.set(Saved::from(folder.volume()));
                            return (system.settle)(folder).map(Arc::new).map_err(|error| {
                                if let identity::Error::Unseen(program, number) = error {
                                    *lock(&unseen) = Some(program);
                                    log.unseen(program, number);
                                }
                                error.category()
                            });
                        }
                        Err(error) => return Err(error.category()),
                    }
                }
            };
            let result = opened();
            if result.is_ok() {
                return result;
            }
            let (lifeline, shut) = identity::keep_shut(&state, keep.clone());
            if let Some(lifeline) = lifeline {
                keep(lifeline);
            }
            // Only after the locks are there. This is the only moment in a run at which
            // the limits can go.
            // With network control off, not even an open key keeps the music from playing on
            // a system without limits.
            tried.shut.store(shut || off, Ordering::SeqCst);
            match shut {
                true => result,
                false => Err(identity::Error::NotClosed.category()),
            }
        };
        let mut claimed = pin!(on_a_thread(claim));
        let mut result = timeout(
            limit + 2 * CHECK_LIMIT + self.timing.longer_look,
            &mut claimed,
        )
        .await;
        if result.is_err() {
            // It ends at its next look, unless it has begun.
            turn(&step, TOO_LATE);
            // No helper may run while the folder is open, so the music waits here
            // if the disk hangs at that very moment.
            while result.is_err() && step.load(Ordering::SeqCst) == OPENING {
                result = timeout(CLAIM_PAUSE, &mut claimed).await;
            }
            if result.is_err() {
                result = timeout(limit, &mut claimed).await;
            }
        }
        // From here on, that thread never opens the folder any more.
        let result = match result {
            Ok(Ok(claimed)) => claimed,
            Ok(Err(NoAnswer::Panicked)) => Err(UNAVAILABLE),
            // Also without a thread to spare. There is no second attempt.
            Ok(Err(NoAnswer::NotStarted)) | Err(_) => Err(STATE_NOT_READY),
        };
        let result = match self.share_barrier() {
            Ok(lifeline) => {
                keep_barrier(lifeline);
                result
            }
            Err(category) => result.and(Err(category)),
        };
        *lock(&self.claimed) = Some(result);
        let _ = self.limits.set(Arc::clone(&limits));
        let _ = self.ffmpeg.set(audio.ffmpeg.clone());
        Helpers { limits, lifelines }
    }

    /// Whether it was only made to keep the folder shut and the helpers limited.
    fn is_off(&self) -> bool {
        matches!(self.source, Source::Unusable(OFF))
    }

    /// The state folder, once `claim` has taken it. It stays open for this process, although
    /// it is shut for every other. Do not keep it: network control can still give it up.
    pub(crate) fn folder(&self) -> Option<Arc<Folder>> {
        self.claimed()?.ok()
    }

    /// The volume in the state folder. Call this after `claim`. A missing folder is no sign that
    /// nobody ever set one: its disk may not be mounted.
    pub(crate) fn volume(&self) -> Saved {
        self.volume.get().copied().unwrap_or(Saved::Unread)
    }

    fn claimed(&self) -> Option<Claimed> {
        lock(&self.claimed).clone()
    }

    /// Call this after `claim`. `Some` if that was all that was wanted: then nothing else
    /// of this is needed any more.
    pub(crate) fn off(&self, audio: &audio::Config) -> Option<Off> {
        // With these, `claim` has seen that no key lies open. Any other failure can mean
        // that it does, or that nobody knows.
        let shut = [OFF, HELPERS_NOT_PROTECTED, HELPERS_UNCLEAR, NOT_PROTECTED];
        let failure = self.claimed().and_then(Result::err);
        let open = failure.filter(|category| !shut.contains(category));
        self.is_off().then(|| Off {
            limits: Arc::clone(&audio.helpers.limits),
            is_direct: audio.is_direct(),
            open,
        })
    }

    /// The reason to show. What is known about the limits can change after a start
    /// has failed, and matters most if it keeps the music from playing.
    fn explain(&self, category: &'static str) -> &'static str {
        let limits = self.limits.get();
        match limits.filter(|limits| limits.refused.load(Ordering::SeqCst)) {
            Some(limits) if limits.apply() => KEY_OPEN,
            Some(_) => HELPERS_NOT_PROTECTED,
            None => category,
        }
    }

    /// Waits for the helpers of an earlier player to be gone, which share this
    /// lock. Nobody opens the state folder without it.
    async fn wait_until_alone(&self) -> Result<(), &'static str> {
        let barrier = self.barrier.as_ref().ok_or(NO_LOCK)?;
        let end = Instant::now() + self.timing.claim;
        while barrier.try_lock().is_err() {
            if Instant::now() >= end {
                return Err(STATE_NOT_READY);
            }
            sleep(CLAIM_PAUSE).await;
        }
        Ok(())
    }

    /// For the helpers of this run, whether or not it opened the state folder.
    fn share_barrier(&self) -> Result<OwnedFd, &'static str> {
        share(self.barrier.as_ref().ok_or(NO_LOCK)?)
    }

    /// Keeps the service running. Never returns: abort it, and then call `stop`.
    /// `player` is the only link of this process, and lent to each service here.
    pub(crate) async fn run(self: Arc<Self>, player: Arc<PlayerLink>) {
        if let Err(category) = self.wait_for_helpers().await {
            // Nothing was read from it but the volume and the time of the last backup. The
            // locks for the helpers are others, and stay.
            *lock(&self.claimed) = Some(Err(category));
            self.fail(category);
            self.turn_away().await;
        }
        let mut pause = self.timing.first_pause;
        loop {
            let begun = Instant::now();
            let category = match self.start(&player).await {
                Ok(running) => self.watch(running).await,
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

    /// If the trial at the start took too long, repeats it until it does not. Until then,
    /// nothing uses the key or the port. The limits stay whatever it shows.
    async fn wait_for_helpers(&self) -> Result<(), &'static str> {
        // Without the folder, that is the reason to show.
        let (Some(limits), Some(ffmpeg), Some(_)) =
            (self.limits.get(), self.ffmpeg.get(), self.folder())
        else {
            return Ok(());
        };
        let mut pause = self.timing.first_pause;
        while !limits.work.load(Ordering::SeqCst) {
            self.fail(HELPERS_SLOW);
            // The timeout is the usual end.
            let _ = timeout(pause, self.turn_away()).await;
            pause = (pause * 2).min(self.timing.longest_pause);
            while limits.opening.load(Ordering::Relaxed) {
                let _ = timeout(QUIET_PAUSE, self.turn_away()).await;
            }
            // Also if this is aborted, so that the trial ends with the player.
            let guard = GiveUp::default();
            let (ffmpeg, try_again) = (ffmpeg.clone(), self.system.try_again);
            let (over, limits) = (Arc::clone(&guard.0), Arc::clone(limits));
            let trial = on_a_thread(move || {
                try_again(&ffmpeg, &|| {
                    over.load(Ordering::Relaxed) || limits.opening.load(Ordering::Relaxed)
                })
            });
            let trial = tokio::select! {
                trial = trial => trial,
                () = self.turn_away() => return Err(UNAVAILABLE),
            };
            match trial {
                Ok(Trial::Work) => break,
                Ok(Trial::Slow) | Err(NoAnswer::NotStarted) => {}
                // Too late to do without limits, whatever the reason is.
                Ok(Trial::Unclear | Trial::NotPossible) => return Err(HELPERS_UNCLEAR),
                Err(NoAnswer::Panicked) => return Err(UNAVAILABLE),
            }
        }
        limits.work.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Always call this at the end: the running service has the link to the player,
    /// whose shared state has this. Only taking the service out here ends that
    /// circle, so that all of it is freed.
    ///
    /// Call it only after `run` was aborted and has ended. Waits for `limit` at
    /// most, and reports what went wrong only to the log.
    pub(crate) async fn stop(&self, limit: Duration) {
        let phase = std::mem::replace(&mut *self.lock(), Phase::Stopped);
        if let Phase::Running(running) = phase {
            let log = self.log.clone();
            let ended = on_a_thread(move || running.shut_down(&log));
            if !matches!(timeout(limit, ended).await, Ok(Ok(()))) {
                self.log.say("pairing_save_unconfirmed");
            }
        }
        self.log.flush().await;
    }

    /// Makes one attempt. The thread opens the store first and takes the
    /// listener last, so that nothing here accepts beside the service.
    async fn start(&self, player: &Arc<PlayerLink>) -> Result<Running, &'static str> {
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
                return bind(address);
            }
            let gone = || io::Error::other("the player is shutting down");
            let (give, given) = mpsc::channel();
            ask.send(give).map_err(|_| gone())?;
            given.recv().map_err(|_| gone())?
        };
        let (state, owner, system) = (self.state.clone(), self.owner, self.system);
        let announce = self.announce;
        let claimed = self.claimed();
        let (log, moved_with) = (self.log.clone(), Arc::clone(&self.moved_with));
        // The thread can stay behind if the disk hangs.
        let player = Arc::clone(player);
        let web = Arc::clone(&self.web);
        let removals = Arc::clone(&self.removals);
        let (clock, settled) = (Arc::clone(&self.clock), self.timing.settled);
        let everywhere = address.ip().is_unspecified();
        let cards = everywhere.then(|| self.cards().clone());
        let last_own = Arc::clone(&self.last_own);
        let networks = Arc::clone(&self.networks);
        let mut started = pin!(on_a_thread(move || {
            (system.protect)().map_err(|_| NOT_PROTECTED)?;
            // Before the store saves the address. It may be mistyped, or systemd
            // can listen on one that this computer lacks. The installed service cannot
            // tell: there, only the installer looks, at `lan on` and in its `status`.
            if !everywhere && is_ours(address.ip()) == Some(false) {
                return Err(ADDRESS_MISSING);
            }
            // Nor may a start that finds the port in use change what is stored.
            // The port is taken for good only once the disk has answered.
            // Without IPv6, that also shows that only IPv4 is served.
            let mut listens = address.ip();
            if !passed {
                let free = bind(address).and_then(|free| free.local_addr());
                let free = free.map_err(|error| start_category(&error.into()))?;
                listens = free.ip();
            }
            let listener = |moved: Option<u32>| {
                if let Some(number) = moved {
                    moved_with.store(number, Ordering::Relaxed);
                    log.say(ADDRESS_CHANGED);
                }
                listener()
            };
            let folder = claimed.unwrap_or_else(|| unclaimed(&state, owner))?;
            // A clock that jumped for a moment must not cost devices the certificate that
            // is still right for them. It is tried again soon.
            let now = (system.now)().unwrap_or(0);
            let is_unsettled = {
                let mut clock = lock(&clock);
                clock.look(now, (system.up)()) < settled && clock.has_jumped
            };
            // With all addresses, any of them will do for the first certificate. Keep the
            // one that is there.
            let own = cards.as_ref().map(|cards| {
                let certified = folder.certified_address();
                let mut last = lock(&last_own);
                let stored = || Some(folder.earlier_origin()?.ip());
                let before = last.or_else(stored).or(certified);
                let own = addresses::own(&cards.borrow(), listens, before);
                *last = own.or(before);
                let first = certified.or(own).unwrap_or(Ipv6Addr::LOCALHOST.into());
                (cards.clone(), own, first)
            });
            let certified = own.as_ref().map_or(address.ip(), |(_, _, first)| *first);
            if is_unsettled && folder.has_ended(certified, now) {
                return Err(CLOCK_WRONG);
            }
            let address = SocketAddr::new(certified, address.port());
            let own = own.map(|(cards, own, _)| {
                let mut known = lock(&networks);
                if known.is_none() {
                    *known = match folder.networks() {
                        Ok(networks) => Some(networks),
                        // Until they are there again, nobody more gets in.
                        Err(error) => {
                            log.say(NETWORKS_LOST);
                            // A damaged list has to be made again. Any other may only be out of
                            // reach now, so nothing may replace it.
                            (error == identity::Error::Failed).then(Networks::default)
                        }
                    };
                }
                let networks = known.clone().unwrap_or_default();
                (cards, own, networks, listens)
            });
            let mut running = open(
                folder, address, own, system.now, &player, web, &removals, listener, &log,
            )?;
            // Only for one address. With all of them, `address` is only the one in the first
            // certificate, which this computer may not have any more.
            if announce && !everywhere {
                // Devices that are paired do not need it, so the service goes on without.
                running.announced = Announced::start(address, running.service.pin())
                    .map_err(|_| log.say(announce::FAILED))
                    .ok();
            }
            Ok(running)
        }));
        let mut patience = pin!(sleep(self.timing.patience));
        let (mut slow, mut given) = (false, false);
        loop {
            tokio::select! {
                biased;
                started = &mut started => {
                    return started.unwrap_or_else(|failed| Err(failed.category()));
                }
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

    /// Returns why the service has to start again, once it is shut down.
    async fn watch(&self, running: Running) -> &'static str {
        let service = Arc::clone(&running.service);
        let folder = Arc::clone(&running.folder);
        {
            let mut phase = self.lock();
            // They may have changed while it started.
            if let Some(networks) = &*lock(&self.networks) {
                running.service.let_in(networks);
            }
            *phase = Phase::Running(running);
        }
        let category = tokio::select! {
            () = service.terminated() => SERVICE_ENDED,
            // The clock was changed after the certificate was made.
            () = service.certificate_unfit() => CLOCK_WRONG,
            () = self.opened_again() => STATE_OPENED,
            category = self.keep_certificate(&service, Arc::clone(&folder)) => category,
            never = self.follow_cards(&service, folder) => match never {},
        };
        drop(service);
        let phase = std::mem::replace(&mut *self.lock(), Phase::Failed(category));
        if let Phase::Running(running) = phase {
            self.log.say(category);
            let log = self.log.clone();
            let _ = on_a_thread(move || running.shut_down(&log)).await;
        }
        category
    }

    /// Renews the certificate for paired devices long before it ends, from the same key
    /// and without ending a connection. Never returns: a failure is tried again.
    async fn keep_certificate(&self, service: &LocalService, folder: Arc<Folder>) -> &'static str {
        let mut said = None;
        loop {
            let begun = |now: u64| {
                let from = service.certificate_validity().0;
                i64::try_from(now).is_ok_and(|now| now >= from)
            };
            let look = || {
                let now = (self.system.now)().unwrap_or(0);
                (now, lock(&self.clock).look(now, (self.system.up)()))
            };
            // Devices refuse one that begins later, so that cannot wait for a day.
            let is_early = tokio::select! {
                () = sleep(self.timing.look_at_certificate) => false,
                () = service.certificate_early() => true,
            };
            if is_early {
                look();
                sleep(self.timing.settled).await;
            }
            let (now, steady) = look();
            // If the clock is behind after all, devices still accept what is made then,
            // unless it is behind by more than the certificate lives.
            let needed = match begun(now) {
                true => self.timing.steady,
                false => self.timing.settled,
            };
            if steady < needed || !Folder::is_due(service.certificate_validity(), now) {
                continue;
            }
            let (address, validity) = service.own_certificate();
            let is_everywhere = service.local_addr().ip().is_unspecified();
            if is_everywhere && !Folder::is_due(validity, now) {
                let failed = self
                    .certify_all(service, &folder, When::Renewal)
                    .await
                    .err();
                if let Some(category) = failed.filter(|_| said != failed) {
                    self.log.say(category);
                }
                said = failed;
                continue;
            }
            let own = Arc::clone(&folder);
            let loaded = on_a_thread(move || own.renew(address, now)).await;
            let mut failed = match loaded {
                Ok(Ok(leaf)) => {
                    let shown = service.renew_certificate(leaf.into());
                    shown.is_err().then_some(UNAVAILABLE)
                }
                Ok(Err(error)) => Some(error.category()),
                Err(error) => Some(error.category()),
            };
            if is_everywhere {
                let others = self.certify_all(service, &folder, When::Renewal).await;
                failed = failed.or(others.err());
            }
            if let Some(category) = failed.filter(|_| said != failed) {
                self.log.say(category);
            }
            said = failed;
        }
    }

    /// Answers to the addresses that this computer has now, as they come and go.
    async fn follow_cards(&self, service: &LocalService, folder: Arc<Folder>) -> Infallible {
        if !service.local_addr().ip().is_unspecified() {
            std::future::pending::<()>().await;
        }
        // Also if this is aborted.
        let _quiet = Quiet(&self.reachable);
        // The start may not have been able to save them.
        self.unsaved.send_replace(true);
        let mut unsaved = self.unsaved.subscribe();
        let mut pause = self.timing.look_again;
        let mut cards = self.cards().clone();
        let (mut said, mut is_told) = (None, false);
        loop {
            // Marks this list as seen, so a change from here on is noticed.
            let shuts_out = LocalService::shuts_out_neighbours(&cards.borrow_and_update());
            if shuts_out && !is_told {
                let _ = self.log.0.try_send(Line::Text(PUBLIC_CARD.into()));
            }
            is_told = shuts_out;
            let failed = self.certify_all(service, &folder, When::Change).await.err();
            if let Some(category) = failed.filter(|_| said != failed) {
                self.log.say(category);
            }
            said = failed;
            let changed = async {
                // The reader ends only with the player.
                if cards.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            // Something can stay wrong for ever, such as a file that nobody may read. So the
            // pauses get longer.
            if failed.is_some() {
                pause = match timeout(pause, changed).await {
                    // Perhaps a new address, which must not wait for an old trouble.
                    Ok(()) => self.timing.look_again,
                    Err(_) => (pause * 2).min(LONGEST_SAVE_PAUSE),
                };
                continue;
            }
            pause = self.timing.look_again;
            tokio::select! {
                () = changed => {}
                // A renewal, which nothing else would repeat. This state has the sender.
                _ = unsaved.wait_for(|is_unsaved| *is_unsaved) => {}
            }
        }
    }

    /// The addresses to announce, as they come and go. One is in it only while the service
    /// listens there, takes it as `Host` and shows its certificate: it comes last, and goes
    /// first. Empty while the service does not run, or runs on one address only.
    #[allow(dead_code, reason = "for the announcements")]
    pub(crate) fn reachable(&self) -> watch::Receiver<Vec<Reachable>> {
        self.reachable.subscribe()
    }

    fn announce(&self, cards: &Cards, shown: &[(IpAddr, CertificateDer<'static>)]) {
        let shown: Vec<_> = shown.iter().map(|(address, _)| *address).collect();
        let new = addresses::reachable(cards, &shown);
        self.reachable.send_if_modified(|now| {
            let is_new = *now != new;
            *now = new;
            is_new
        });
    }

    /// Changes the networks that the owner added. They are saved first: after an error,
    /// nothing has changed until the next start. If `change` changes nothing, nothing is saved.
    ///
    /// Must be settled before any command or page uses this: if the disk fails only at the
    /// very end, or if nobody waits for this any more, the new list can be on the disk. Then
    /// the next start would let in a network of which the owner was told that it was not saved.
    #[allow(dead_code, reason = "for the operations of the owner's page")]
    pub(crate) async fn change_networks<T>(
        &self,
        change: impl FnOnce(&mut Networks) -> Result<T, networks::Error>,
    ) -> Result<T, NetworkError> {
        let _one_at_a_time = self.changing.lock().await;
        let folder = self.folder_of_all_addresses()?;
        let before = lock(&self.networks).clone();
        let mut new = before.clone().ok_or(NetworkError::Unavailable)?;
        let done = change(&mut new).map_err(NetworkError::Refused)?;
        if before.as_ref() == Some(&new) {
            return Ok(done);
        }
        let stored = new.clone();
        let saved = on_a_thread(move || folder.save_networks(&stored)).await;
        if !matches!(saved, Ok(Ok(()))) {
            return Err(NetworkError::NotSaved);
        }
        // A service that starts at this moment gets the new ones either here or by itself.
        let phase = self.lock();
        *lock(&self.networks) = Some(new.clone());
        if let Phase::Running(running) = &*phase {
            running.service.let_in(&new);
        }
        Ok(done)
    }

    #[allow(dead_code, reason = "for the operations of the owner's page")]
    fn folder_of_all_addresses(&self) -> Result<Arc<Folder>, NetworkError> {
        match &*self.lock() {
            Phase::Running(running) if running.service.local_addr().ip().is_unspecified() => {
                Ok(Arc::clone(&running.folder))
            }
            _ => Err(NetworkError::Unavailable),
        }
    }

    /// Remembers the address for new devices.
    fn note_own(&self, service: &LocalService, before: Option<IpAddr>, own: Option<IpAddr>) {
        *lock(&self.last_own) = own;
        // Paired devices look for the earlier one.
        let paired = service.last_pairing_number().unwrap_or(0);
        if before.is_some() && own != before && paired > 0 {
            self.moved_with.store(paired, Ordering::Relaxed);
            self.log.say(ADDRESS_CHANGED);
        }
    }

    /// Answers at those of these addresses that this computer still has. Returns how many
    /// they are, and the one for new devices, if it is among them.
    fn show_present(
        &self,
        service: &LocalService,
        mut leaves: identity::Leaves,
    ) -> Result<(usize, Option<IpAddr>), &'static str> {
        let cards = self.cards().borrow().clone();
        let listens = service.local_addr().ip();
        let before = *lock(&self.last_own);
        let wanted = addresses::wanted(&cards, listens, before);
        leaves.retain(|(address, _)| wanted.iter().any(|wanted| wanted.address == *address));
        let own = addresses::own(&cards, listens, before);
        let own = own.filter(|own| leaves.iter().any(|(address, _)| address == own));
        // What goes is no longer announced before its certificate goes. What comes is
        // announced only once its certificate is in use.
        let mut both = service.shown();
        both.retain(|(old, _)| leaves.iter().any(|(new, _)| new == old));
        self.announce(&cards, &both);
        service.show(leaves.clone(), own).map_err(|_| UNAVAILABLE)?;
        self.announce(&cards, &leaves);
        Ok((leaves.len(), own))
    }

    /// Shows a certificate at each present address, and at no other one.
    async fn certify_all(
        &self,
        service: &LocalService,
        folder: &Arc<Folder>,
        when: When,
    ) -> Result<(), &'static str> {
        let _one_at_a_time = self.certifying.lock().await;
        let mut cards = self.cards().clone();
        let listens = service.local_addr().ip();
        let before = *lock(&self.last_own);
        let wanted = addresses::wanted(&cards.borrow_and_update(), listens, before);
        let shown = service.shown();
        // What is gone goes at once, whatever the disk does.
        let (count, own) = self.show_present(service, shown.clone())?;
        let is_same = count == wanted.len() && shown.len() == wanted.len();
        let mut stable: Vec<_> = wanted
            .iter()
            .filter(|own| own.is_stable)
            .map(|own| own.address)
            .collect();
        stable.sort_unstable();
        let is_saved = !*self.unsaved.borrow() && *lock(&self.stored_for) == stable;
        // `own` is in use already, as all addresses have their certificates.
        if is_same && is_saved && when == When::Change {
            if own.is_some() {
                self.note_own(service, before, own);
            }
            return Ok(());
        }

        let (folder, now) = (Arc::clone(folder), (self.system.now)().unwrap_or(0));
        let mut made = pin!(on_a_thread(move || {
            folder.certify_all(&wanted, &shown, when, now)
        }));
        let made = loop {
            tokio::select! {
                biased;
                made = &mut made => break made,
                changed = cards.changed() => {
                    if changed.is_err() {
                        break made.await;
                    }
                    self.show_present(service, service.shown())?;
                }
            }
        };
        let (leaves, failed) = made
            .map_err(NoAnswer::category)?
            .map_err(identity::Error::category)?;
        if failed.is_none() {
            *lock(&self.stored_for) = stable;
        }
        self.unsaved.send_replace(failed.is_some());
        let (_, own) = self.show_present(service, leaves)?;
        if own.is_some() {
            self.note_own(service, before, own);
        }
        failed.map_or(Ok(()), |error| Err(error.category()))
    }

    /// Waits until somebody opens the closed state folder. Closing it again would
    /// not undo that a helper may have been inside.
    async fn opened_again(&self) {
        let Some(folder) = self.folder() else {
            return std::future::pending().await;
        };
        let mut search = None;
        let mut said = None;
        while folder.is_untouched() {
            sleep(self.timing.look_again).await;
            // Somebody may have come in who could not be seen before. If that cannot
            // be told now, the service goes on, as it could be told at the start, and
            // the log says so once. One search at a time, as it can hang, and the look
            // above must not wait for it.
            let running = search.get_or_insert_with(|| {
                let folder = Arc::clone(&folder);
                Box::pin(on_a_thread(move || folder.is_entered(identity::LATER_LOOK)))
            });
            let answer = timeout(SETTLE_WAIT, running.as_mut()).await;
            if let Ok(entered) = answer {
                search = None;
                match entered {
                    Ok(entered) if self.log.looked(entered, &mut said) => return,
                    Ok(_) => {}
                    Err(failed) => self.log.say_once(failed.category(), &mut said),
                }
            }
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

    /// Why no new device can be paired now, if it listens on all addresses. The reader of the
    /// cards goes on, so this ends without a restart.
    fn no_home(&self, running: &Running) -> Option<&'static str> {
        let listens = running.service.local_addr().ip();
        if !listens.is_unspecified() {
            return None;
        }
        let known = self.cards.get().map(|cards| cards.borrow().clone());
        addresses::no_home(&known.flatten(), listens).map(|why| match why {
            NoHome::Unknown => HOME_UNKNOWN,
            NoHome::Elsewhere => NO_HOME,
            NoHome::NotConnected => NO_PRIVATE_ADDRESS,
        })
    }

    /// `None` once the player shuts down.
    pub(crate) fn report(&self) -> Option<LanReport> {
        let known = match &self.source {
            Source::Address(address) => Some(*address),
            Source::Passed(listener) => listener.local_addr().ok(),
            Source::Unusable(_) => None,
        };
        let mut address = known
            .filter(|address| !address.ip().is_unspecified())
            .map(|address| format!("https://{address}"));
        let (mut fingerprint, mut cards, mut saw) = (None, Vec::new(), Vec::new());
        let mut closed = Vec::new();
        let (state, reason) = match &*self.lock() {
            Phase::Starting => ("starting", None),
            Phase::Failed(category) => ("failed", Some(self.explain(category).to_owned())),
            Phase::Running(running) => match running.trouble() {
                Some(category) => ("failed", Some(category.to_owned())),
                None => {
                    fingerprint = running.service.certificate_fingerprint();
                    address = running.service.handoff_origin();
                    if let Some(known) = self.cards.get() {
                        cards = addresses::unclear(&known.borrow());
                        closed = addresses::closed(&known.borrow());
                    }
                    let why = self.no_home(running);
                    if let (Some(NO_HOME), Some(known)) = (why, self.cards.get()) {
                        let words = addresses::saw(&known.borrow());
                        saw = words.into_iter().map(str::to_owned).collect();
                    }
                    let reason = why.or((!cards.is_empty()).then_some(CARD_UNCLEAR));
                    ("running", reason.map(str::to_owned))
                }
            },
            Phase::Stopped => return None,
        };
        Some(LanReport {
            state: state.to_owned(),
            program: lock(&self.unseen)
                .filter(|_| reason.as_deref() == Some("state_directory_unclear"))
                .map(|program| program.to_string()),
            reason,
            address,
            fingerprint,
            last_backup: None,
            cards,
            closed,
            saw,
        })
    }

    /// Uses the running service. `work` must not wait for the disk.
    fn with_service<T>(
        &self,
        work: impl FnOnce(&Running) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        match &*self.lock() {
            Phase::Starting => Err("lan_starting".into()),
            Phase::Failed(category) => Err(Refusal::failed(self.explain(category))),
            Phase::Stopped => Err("shutting_down".into()),
            Phase::Running(running) => match running.trouble() {
                Some(category) => Err(Refusal::failed(category)),
                None => work(running),
            },
        }
    }

    pub(crate) fn pair(&self, right: Permission) -> Response {
        respond(self.with_service(|running| self.issue(running, right)))
    }

    pub(crate) fn pair_browser(&self, right: Permission, first_only: bool) -> Response {
        respond(self.with_service(|running| {
            // Before all other reasons, so that a repeated installation is told this one.
            if first_only && running.service.ever_paired().map_err(refusal)? {
                return Err(NOT_FIRST.into());
            }
            self.may_pair(running)?;
            let address = running.service.handoff_origin();
            let address = address.ok_or(NO_PRIVATE_ADDRESS)?;
            let full = Self::is_full(running)?;
            let made = running.service.issue_browser_code(right, first_only);
            let made = made.map_err(|refused| match refused {
                CodeRefused::NotFirst => NOT_FIRST.into(),
                CodeRefused::Saving => PAIRING_NOW.into(),
                CodeRefused::Pairing(error) => refusal(error),
            })?;
            let code = PairCode::new(made.code).ok_or(Refusal::failed(UNAVAILABLE))?;
            *self.latest_code() = Some(made.id);
            Ok(LanAnswer::PairBrowser {
                address,
                code,
                expires_in_seconds: GRANT_SECS,
                fingerprint: running.service.certificate_fingerprint(),
                full,
            })
        }))
    }

    /// For the page for administrators in Home Assistant: why it offers a code, and
    /// which one lives that it must not end. Never waits for the disk.
    #[allow(dead_code, reason = "that page is not in the engine yet")]
    pub(crate) fn access(&self) -> Result<AccessState, AccessTrouble> {
        self.with_service(|running| {
            self.may_pair(running)?;
            Self::has_place(running)?;
            running.service.access().map_err(refusal)
        })
        .map_err(AccessTrouble::from)
    }

    /// Makes the code that this page shows. `reason` is what the person saw there.
    /// `user` is Home Assistant's id of that person: only a claim, for the log.
    #[allow(dead_code, reason = "that page is not in the engine yet")]
    pub(crate) fn make_access_code(
        &self,
        reason: AccessReason,
        user: &str,
    ) -> Result<AccessCode, AccessCodeRefused> {
        let made = self.with_service(|running| {
            self.may_pair(running)?;
            Self::has_place(running)?;
            Ok(running.service.issue_access_code(reason))
        });
        let made = made.map_err(|refusal| AccessCodeRefused::Unavailable(refusal.into()))?;
        let made = made.map_err(|refused| match refused {
            AccessRefused::Changed => AccessCodeRefused::Changed,
            AccessRefused::Living => AccessCodeRefused::Living,
            AccessRefused::Saving => AccessCodeRefused::Unavailable(AccessTrouble::Saving),
            AccessRefused::Pairing(error) => AccessCodeRefused::Unavailable(refusal(error).into()),
        })?;
        *self.latest_code() = Some(made.id);
        self.log.setup_code(reason, user);
        Ok(AccessCode {
            id: made.id,
            code: made.code,
            life: Duration::from_secs(GRANT_SECS),
        })
    }

    /// The paired devices, newest first, for the page in Home Assistant. Also works when
    /// every place is taken. Never waits for the disk.
    #[allow(dead_code, reason = "that page is not in the engine yet")]
    pub(crate) fn devices(&self) -> Result<Vec<AccessDevice>, AccessTrouble> {
        let device = |entry: &PairedController, removed| AccessDevice {
            id: entry.controller_id,
            name: entry.name.clone(),
            right: entry.permission,
            paired_at: entry.paired_at_unix_seconds,
            last_used: entry
                .used
                .then(|| last_used(entry.paired_at_unix_seconds, entry.expires_at_unix_seconds)),
            removed,
        };
        let lists = self.with_service(|running| running.service.all_controllers().map_err(refusal));
        let (removed, paired) = lists.map_err(AccessTrouble::from)?;
        let removed = removed.iter().map(|entry| (entry, true));
        let mut all: Vec<_> = removed
            .chain(paired.iter().map(|entry| (entry, false)))
            .collect();
        // Each list is sorted already, but both together are not.
        all.sort_by_key(|(entry, _)| std::cmp::Reverse(entry.number));
        Ok(all
            .iter()
            .map(|(entry, gone)| device(entry, *gone))
            .collect())
    }

    /// Ends the access of one device at once, and then saves that. `user` is as for
    /// `make_access_code`. Repeating it saves again.
    #[allow(dead_code, reason = "that page is not in the engine yet")]
    pub(crate) async fn remove_device(
        &self,
        id: ControllerId,
        user: &str,
    ) -> Result<AccessRemoval, AccessTrouble> {
        let end = Instant::now() + REMOVAL_WAIT;
        let removal = self.with_service(|running| {
            let service = &running.service;
            let named = |entry: &PairedController| entry.controller_id == id;
            let (removed, paired) = service.all_controllers().map_err(refusal)?;
            let reopen = Self::reopen(running);
            if paired.iter().any(named) {
                let removal = service.revoke_controller_saved(id, reopen);
                return removal.map(Some).map_err(refusal);
            }
            if removed.iter().any(named) {
                return service.save_pairings(reopen).map(Some).map_err(refusal);
            }
            Ok(None)
        });
        let Some(removal) = removal.map_err(AccessTrouble::from)? else {
            return Ok(AccessRemoval::Gone);
        };
        if removal.found {
            self.log.removed(id, user);
        }
        Ok(match saved_by(removal, end).await {
            RemovalSave::Saved => AccessRemoval::Saved,
            RemovalSave::StillSaving => AccessRemoval::StillSaving,
            _ => AccessRemoval::NotSaved,
        })
    }

    /// Whether a code could be used now.
    fn may_pair(&self, running: &Running) -> Result<(), Refusal> {
        let service = &running.service;
        if !service.offers_player() {
            return Err(NOT_OFFERED.into());
        }
        if (self.system.now)().is_none_or(|now| now < EARLIEST_CLOCK) {
            return Err("clock_not_set".into());
        }
        // Devices would refuse such a certificate. It is made again within minutes.
        let from = service.certificate_validity().0;
        let now = (self.system.now)().and_then(|now| i64::try_from(now).ok());
        if now.is_some_and(|now| now < from) {
            return Err("certificate_renewing".into());
        }
        // The same check as when a device uses the code: it would be refused.
        if service.pairing_health().map_err(refusal)?.clock_behind {
            return Err("clock_behind".into());
        }
        if let Some(why) = self.no_home(running) {
            return Err(why.into());
        }
        if service.handoff_origin().is_none() {
            return Err(NO_PRIVATE_ADDRESS.into());
        }
        Ok(())
    }

    /// Then only a browser that is paired already can use a code: it takes its own place.
    fn is_full(running: &Running) -> Result<bool, Refusal> {
        let paired = running.service.paired_controllers().map_err(refusal)?;
        Ok(paired.len() >= MAX_PAIRINGS)
    }

    fn has_place(running: &Running) -> Result<(), Refusal> {
        match Self::is_full(running)? {
            true => Err("pairing_no_place".into()),
            false => Ok(()),
        }
    }

    fn issue(&self, running: &Running, right: Permission) -> Result<LanAnswer, Refusal> {
        self.may_pair(running)?;
        Self::has_place(running)?;
        let service = &running.service;
        let new_key = service.last_pairing_number().map_err(refusal)? == 0;
        let handoff = service
            .issue_grant(right, AccessList::for_local_player())
            .map_err(refusal)?;
        let code = Zeroizing::new(URL_SAFE_NO_PAD.encode(&*handoff.envelope));
        let code = PairCode::new(code).ok_or(Refusal::failed(UNAVAILABLE))?;
        *self.latest_code() = Some(handoff.id);
        Ok(LanAnswer::Pair {
            address: handoff.origin,
            code,
            expires_in_seconds: GRANT_SECS,
            new_key,
            clock_warning: false, // A wrong clock gets no code at all.
        })
    }

    pub(crate) async fn paired(&self) -> Response {
        self.list(self.waits_without_saving().await)
    }

    /// Whether something waits for the disk all the time, but no save runs. Then
    /// opening the directory hangs. A single look cannot tell that from work.
    async fn waits_without_saving(&self) -> bool {
        let end = Instant::now() + SETTLE_WAIT;
        loop {
            let waits = self.with_service(|running| {
                let health = running.service.pairing_health().map_err(refusal)?;
                Ok(health.waiting > 0 && health.saving_for.is_none())
            });
            if waits != Ok(true) {
                return false;
            }
            if Instant::now() >= end {
                return true;
            }
            sleep(Duration::from_millis(20)).await;
        }
    }

    fn list(&self, stuck: bool) -> Response {
        let latest = *self.latest_code();
        respond(self.with_service(|running| {
            let controllers = running.service.paired_controllers().map_err(refusal)?;
            let health = running.service.pairing_health().map_err(refusal)?;
            let mut health = health_names(&health, controllers.len(), stuck);
            let moved_with = self.moved_with.load(Ordering::Relaxed);
            if controllers.iter().any(|entry| entry.number <= moved_with) {
                health.push(ADDRESS_CHANGED.to_owned());
            }
            Ok(LanAnswer::Paired {
                health,
                pairings: controllers
                    .iter()
                    .map(|controller| PairingEntry {
                        number: controller.number,
                        right: controller.permission,
                        name: controller.name.clone(),
                        claims: controller.claims,
                        used: controller.used,
                        paired_at: controller.paired_at_unix_seconds,
                        expires_at: controller.expires_at_unix_seconds,
                        latest_code: latest == Some(controller.grant_id),
                    })
                    .collect(),
            })
        }))
    }

    /// The report with the last backup, which needs the disk. Left out if that is
    /// slow, as `status` must always answer.
    pub(crate) async fn full_report(&self) -> Option<LanReport> {
        let mut report = self.report()?;
        if let Some(folder) = self.folder() {
            // One look at a time, or they would pile up on a disk that hangs.
            let look = Arc::clone(&self.looks)
                .try_acquire_owned()
                .ok()
                .map(|permit| {
                    on_a_thread(move || {
                        let found = folder.last_backup();
                        drop(permit);
                        found
                    })
                });
            let found = match look {
                Some(look) => timeout(Duration::from_millis(200), look).await.ok(),
                None => None,
            };
            // Left out if nobody can tell now.
            report.last_backup = match found.and_then(Result::ok) {
                Some(Ok(Some((time, pairings_changed)))) => Some(LastBackup {
                    time: Some(time),
                    pairings_changed,
                }),
                Some(Ok(None)) => Some(LastBackup {
                    time: None,
                    pairings_changed: false,
                }),
                Some(Err(_)) | None => None,
            };
        }
        Some(report)
    }

    /// The backup of that time is safely on a disk.
    pub(crate) async fn backed_up(&self, time: u64) -> Response {
        // Another backup may have been handed over since. That one stays.
        let made = lock(&self.exported).take_if(|made| made.time == time);
        let folder = self.with_service(|running| Ok(Arc::clone(&running.folder)));
        let noted = match (made, folder) {
            (Some(HandedOver { pairings, .. }), Ok(folder)) => {
                on_a_thread(move || {
                    let pairings = pairings.as_ref().map(|bytes| bytes.as_slice());
                    folder.note_backup(time, pairings).is_ok()
                })
                .await
            }
            _ => Ok(false),
        };
        respond(match noted {
            Ok(true) => Ok(LanAnswer::Backup {}),
            _ => Err("backup_not_noted".into()),
        })
    }

    /// Writes everything that a restore needs into the file that the command made.
    pub(crate) async fn backup(&self, file: String) -> Response {
        respond(self.save_and_export(file).await)
    }

    async fn save_and_export(&self, file: String) -> Result<LanAnswer, Refusal> {
        const NOT_MADE: &str = "backup_not_made";
        let end = Instant::now() + REMOVAL_WAIT;
        // Before the save: whatever is removed after this can be in it.
        let time = (self.system.now)().filter(|now| *now >= EARLIEST_CLOCK);
        let time = time.ok_or("clock_not_set")?;
        // A device that was removed must not be in it.
        let (save, folder) = self.with_service(|running| {
            let save = running.service.save_pairings(Self::reopen(running));
            Ok((save.map_err(refusal)?, Arc::clone(&running.folder)))
        })?;
        if !matches!(saved_by(save, end).await, RemovalSave::Saved) {
            return Err("backup_pairings_not_saved".into());
        }
        let (runtime, owner) = (self.runtime.clone(), self.owner);
        let written = on_a_thread(move || -> Result<_, &'static str> {
            let archive = Archive {
                time,
                content: folder.export().map_err(identity::Error::category)?,
            };
            let content = archive.encode()?;
            let mut file = spool::take(&runtime, &file, owner).map_err(|_| NOT_MADE)?;
            // For example, the memory is full. The file is gone with this process and
            // the command, and the command reports nothing.
            file.write_all(&content)
                .map_err(|_| "backup_spool_failed")?;
            Ok(archive.content.pairings)
        });
        let left = end.saturating_duration_since(Instant::now()) + SETTLE_WAIT;
        match timeout(left, written).await {
            Ok(Ok(Ok(pairings))) => {
                *lock(&self.exported) = Some(HandedOver { time, pairings });
                Ok(LanAnswer::Backup {})
            }
            // Network control itself still runs.
            Ok(Ok(Err(category))) => Err(category.into()),
            Ok(Err(_)) | Err(_) => Err(NOT_MADE.into()),
        }
    }

    pub(crate) async fn unpair(&self, pairing: &str) -> Response {
        respond(self.remove_and_wait(pairing).await)
    }

    async fn remove_and_wait(&self, pairing: &str) -> Result<LanAnswer, Refusal> {
        let end = Instant::now() + REMOVAL_WAIT;
        let removal = self.with_service(|running| self.remove(running, pairing))?;
        let (number, mut found) = (removal.number, removal.found);
        let mut saved = match removal.save {
            Some(save) => saved_by(save, end).await,
            None => RemovalSave::RemovedBefore,
        };
        // A pairing gets its number before it is saved, and is listed only
        // after that. So this one may have appeared while we waited behind it.
        if let Some(number) = number.filter(|_| !found) {
            let late = self.with_service(|running| self.remove_listed(running, number))?;
            if let Some(save) = late {
                found = true;
                saved = saved_by(save, end).await;
            }
        }
        Ok(LanAnswer::Unpair {
            number,
            found,
            saved,
        })
    }

    fn remove_listed(
        &self,
        running: &Running,
        number: u32,
    ) -> Result<Option<PairingRevocation>, Refusal> {
        let listed = running.service.paired_controllers().map_err(refusal)?;
        let listed = listed.iter().find(|entry| entry.number == number);
        let revoke = |entry: &PairedController| {
            let reopen = Self::reopen(running);
            running.service.revoke_grant_saved(entry.grant_id, reopen)
        };
        listed.map(revoke).transpose().map_err(refusal)
    }

    /// Opens the directory of the pairings again, to check a save.
    fn reopen(running: &Running) -> impl FnOnce() -> io::Result<OwnedFd> + Send + 'static {
        let folder = Arc::clone(&running.folder);
        move || {
            let found = folder.find_pairings();
            found.map_err(|error| io::Error::other(error.category()))
        }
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
        let reopen = Self::reopen(running);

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

async fn saved_by(save: PairingRevocation, end: Instant) -> RemovalSave {
    let wait = end.saturating_duration_since(Instant::now());
    match on_a_thread(move || save.wait(wait)).await {
        Ok(Ok(RevocationSave::Saved)) => RemovalSave::Saved,
        Ok(Ok(RevocationSave::NotSaved(_))) => RemovalSave::NotSaved,
        Ok(Ok(RevocationSave::DirectoryReplaced)) => RemovalSave::DirectoryReplaced,
        // Also if no thread can wait: the save itself still runs.
        Ok(Err(_)) | Err(_) => RemovalSave::StillSaving,
    }
}

fn refusal(error: PairingError) -> Refusal {
    match error {
        PairingError::Capacity => "pairing_capacity".into(),
        PairingError::InvalidGrant | PairingError::Unavailable => Refusal::failed(UNAVAILABLE),
    }
}

/// Fixed names of what the owner should know, without repetition.
/// `stuck` means that the disk hangs although no save runs.
fn health_names(health: &PairingHealth, paired: usize, stuck: bool) -> Vec<String> {
    // Only the last save tells about the disk now. An old pairing does not.
    let full = health.save_error.is_some_and(|error| error.no_space());
    let slow = stuck || health.saving_for.is_some_and(|time| time >= SLOW_SAVE);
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

fn share(barrier: &File) -> Result<OwnedFd, &'static str> {
    barrier.try_lock_shared().map_err(|_| STATE_NOT_READY)?;
    let copy = barrier.try_clone().map_err(|_| STATE_NOT_READY)?;
    identity::as_lifeline(copy).map_err(|_| STATE_NOT_READY)
}

/// How helpers run in a player without network control: without limits, but with the lock
/// in the runtime folder. So a later player with network control notices one that is left
/// over. Without the lock, the music plays all the same, and this never waits.
pub(crate) fn helpers_without_network_control(runtime: &Path) -> Helpers {
    let helpers = Helpers::default();
    let barrier = identity::open_barrier(runtime).ok();
    if let Some(lifeline) = barrier.and_then(|barrier| share(&barrier).ok()) {
        lock(&helpers.lifelines).push(lifeline);
    }
    helpers
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The player always claims the state folder first.
#[cfg(not(test))]
fn unclaimed(_: &Path, _: u32) -> Result<Arc<Folder>, &'static str> {
    Err(UNAVAILABLE)
}

/// Most tests look inside, and start the service without a player around it.
#[cfg(test)]
fn unclaimed(state: &Path, owner: u32) -> Result<Arc<Folder>, &'static str> {
    let folder =
        Folder::open(state, owner, Access::Open, || true).and_then(identity::Unsettled::settle);
    folder.map(Arc::new).map_err(identity::Error::category)
}

/// Opens the key and the store, and starts the service. Blocks on the disk,
/// without a limit.
#[allow(
    clippy::too_many_arguments,
    reason = "each has its own type and meaning"
)]
fn open(
    folder: Arc<Folder>,
    address: SocketAddr,
    everywhere: Option<(watch::Receiver<Cards>, Option<IpAddr>, Networks, IpAddr)>,
    now: fn() -> Option<u64>,
    player: &PlayerLink,
    web: Arc<WebName>,
    removals: &Arc<Removals>,
    listener: impl FnOnce(Option<u32>) -> io::Result<TcpListener>,
    log: &Log,
) -> Result<Running, &'static str> {
    let now = now().ok_or(CLOCK_WRONG)?;
    let identity = folder
        .load(address.ip(), now)
        .map_err(identity::Error::category)?;
    if identity.created {
        log.say("identity_key_created");
    }
    if let Some(error) = identity.not_renewed {
        log.say(error.category());
    }
    let pairings = folder.pairings().map_err(identity::Error::category)?;
    let (leaf, key) = (identity.leaf.clone(), identity.key().clone_key());
    let origin = |address| format!("https://{address}");
    let service = match everywhere {
        None => LocalService::start_stored(
            address,
            &origin(address),
            leaf,
            key,
            pairings,
            Some(player),
            web,
            removals,
            listener,
        ),
        Some((cards, own, added, listens)) => {
            let wanted = addresses::wanted(&cards.borrow(), listens, own);
            // The network can change at any moment, also between two looks at it.
            let own = own.filter(|own| wanted.iter().any(|wanted| wanted.address == *own));
            let (leaves, failed) = folder
                .certify_all(&wanted, &Vec::new(), When::Start, now)
                .map_err(identity::Error::category)?;
            if let Some(error) = failed {
                log.say(error.category());
            }
            let everywhere = Everywhere {
                cards,
                certified: address,
                leaves,
                own,
                // At a start without a network, the one from before stays.
                origin: origin(match own {
                    Some(own) => SocketAddr::new(own, address.port()),
                    None => folder.earlier_origin().unwrap_or(address),
                }),
                added,
            };
            let player = Some(player);
            LocalService::start_everywhere(
                everywhere, leaf, key, pairings, player, web, removals, listener,
            )
        }
    };
    let service = service.map_err(|error| start_category(&error))?;
    let again = Arc::clone(&folder);
    service.reopens_with(move || {
        let found = again.find_pairings();
        found.map_err(|error| io::Error::other(error.category()))
    });
    Ok(Running {
        service: Arc::new(service),
        folder,
        announced: None,
    })
}

/// `[::]` also takes IPv4. Without IPv6 in the kernel, that is all there is.
fn bind(address: SocketAddr) -> io::Result<TcpListener> {
    if address.ip() != IpAddr::V6(Ipv6Addr::UNSPECIFIED) {
        return TcpListener::bind(address);
    }
    let Ok(socket) = Socket::new(Domain::IPV6, Type::STREAM, None) else {
        return TcpListener::bind((Ipv4Addr::UNSPECIFIED, address.port()));
    };
    socket.set_only_v6(false)?;
    socket.set_reuse_address(true)?;
    socket.bind(&address.into())?;
    socket.listen(512)?;
    Ok(socket.into())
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

/// Whether this computer has the address now. Asks `/proc`, as the player may
/// not open a network socket. `None` if that does not tell: the installed service
/// has a network of its own, with nothing but loopback in it.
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
            lists_v6(&table, address)
        }
    }
}

/// An own address is a leaf of the tree, followed by its routes:
/// `|-- 192.168.1.20`, then `/32 host LOCAL`.
fn lists_v4(table: &str, address: &str) -> Option<bool> {
    let (mut leaf, mut any) = ("", false);
    for line in table.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix("|-- ") {
            leaf = name;
        } else if line == "/32 host LOCAL" {
            if leaf == address {
                return Some(true);
            }
            any |= !leaf.starts_with("127.");
        }
    }
    any.then_some(false)
}

/// Each line begins with an own address in 32 hexadecimal digits.
fn lists_v6(table: &str, address: Ipv6Addr) -> Option<bool> {
    let digits = |address| format!("{:032x}", u128::from(address));
    let (own, loopback) = (digits(address), digits(Ipv6Addr::LOCALHOST));
    if table.lines().any(|line| line.starts_with(&own)) {
        return Some(true);
    }
    let any = table.lines().any(|line| !line.starts_with(&loopback));
    any.then_some(false)
}

/// Why `on_a_thread` has no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoAnswer {
    NotStarted,
    Panicked,
}

impl NoAnswer {
    fn category(self) -> &'static str {
        match self {
            Self::NotStarted => NO_THREAD,
            Self::Panicked => UNAVAILABLE,
        }
    }
}

/// Not on Tokio's pool: that panics if no thread can start. Whoever gives up
/// waiting leaves the thread behind.
async fn on_a_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, NoAnswer> {
    let (answer, answered) = oneshot::channel();
    thread_builder("local-player-network")
        .spawn(move || drop(answer.send(work())))
        .map_err(|_| NoAnswer::NotStarted)?;
    answered.await.map_err(|_| NoAnswer::Panicked)
}

/// Above all, not even that somebody was seen in an earlier part of a look.
#[test]
fn no_look_that_fails_stays_silent() {
    use identity::Error;
    let (lines, said) = mpsc::sync_channel(LOG_LINES);
    let log = Log(lines);
    let told = || said.try_iter().count();
    let errors = [
        Error::Entered,
        Error::LookTooSlow,
        Error::UnsafeDirectory,
        Error::Unavailable(nix::errno::Errno::EIO),
    ];
    for error in errors {
        let mut known = None;
        assert!(!log.looked(Err(error), &mut known));
        assert_eq!(told(), 1, "{error:?}");
        // Once is enough, until a look finds nobody.
        assert!(!log.looked(Err(error), &mut known));
        assert_eq!(told(), 0);
        assert!(!log.looked(Ok(false), &mut known));
        assert!(!log.looked(Err(error), &mut known));
        assert_eq!(told(), 1);
        assert!(log.looked(Ok(true), &mut known));
    }
    // Another reason is news.
    let mut known = None;
    for error in errors {
        assert!(!log.looked(Err(error), &mut known));
    }
    assert_eq!(told(), errors.len());
}

/// The look has its whole time beside everything else that a start waits for.
#[test]
fn a_start_waits_for_as_long_as_the_look_may_take() {
    let fits = Duration::from_secs(2);
    assert_eq!(TIMING.longer_look + fits, identity::START_LOOK);
}
