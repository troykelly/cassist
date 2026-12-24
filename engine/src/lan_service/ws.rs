//! Native app WebSocket over the already authenticated LAN TLS listener.
use super::{
    http::{self, Problem},
    library::{self, Browse, LibraryReply, Locator},
    player::{
        flight::{self, Control, Done, Flight, Job, Outcome, Place, Refusal, Stage},
        orders::{Controllers, Denied, Slot},
        pages::Pages,
        watch::{Event, Place as WatchPlace, Shown, Tags, Watch, Watches},
        Entry as PlayerEntry, Identifier, Identifiers, Linked, Named,
    },
    sessions::watch::{self, ReleaseFence, Subscription, WatchScope},
    ws_library, State,
};
use crate::lan::{ClockSample, ControllerId, Operation, PairingError, Secret};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf},
    sync::Notify,
    time::{self, Instant},
};
use tokio_tungstenite::{
    tungstenite::{
        self,
        protocol::{frame::coding::CloseCode, CloseFrame, Role, WebSocketConfig},
        Message,
    },
    WebSocketStream,
};

#[cfg(test)]
mod player_tests;

const _: () = assert!(matches!(log::STATIC_MAX_LEVEL, log::LevelFilter::Off));
const SUBPROTOCOL: &str = "cassist.app.v1";
const MAX_INPUT: usize = 8 * 1024;
const MAX_OUTPUT: usize = 68 * 1024;
const MAX_RESULT_BODY: usize = 64 * 1024;
const FRAME_TIME: Duration = Duration::from_secs(5);
const IDLE: Duration = Duration::from_secs(60);
const SEND_TIME: Duration = Duration::from_secs(2);
/// One for each device that can be paired, as each has at most one, and one more that a
/// watch never holds. So nobody who is paired is refused for want of a place.
pub(super) const MAX_SOCKETS: usize = 33;
#[cfg(target_os = "linux")]
const _: () = assert!(MAX_SOCKETS > crate::lan::MAX_PAIRINGS);
const ACK_TIME: Duration = Duration::from_secs(10);
/// How long a player client may take to show that it is still there, once its
/// controller has asked for another connection.
const PROBE_TIME: Duration = Duration::from_secs(3);
/// Between two such questions. Clients take at most eight pings in a minute.
const PROBE_PAUSE: Duration = Duration::from_secs(10);
/// Messages in one second, more of which end the connection.
const MAX_MESSAGES: u32 = 32;
/// Browse requests among them that a player connection may make. More are refused,
/// so that a client that loads many folders a little too fast is told so before it
/// loses its connection. The refused ones count as messages too. A whole folder has
/// 16 pages.
const MAX_BROWSES: u32 = 24;

fn detail_deadline(request: Instant, now: Instant) -> Instant {
    request.min(now + library::PROVIDER_DEADLINE)
}

fn release_deadline(request: Instant, now: Instant) -> Instant {
    request.min(now + SEND_TIME)
}

// Used by both the write and the flush poll through write_authority.
fn release_live(deadline: Option<Instant>, at: Instant) -> bool {
    deadline.is_none_or(|due| at < due)
}

#[test]
fn app_detail_deadline_is_not_restarted_for_write_or_flush() {
    let start = Instant::now();
    let request = start + Duration::from_secs(5);
    let deadline = detail_deadline(request, start);
    assert_eq!(deadline, start + Duration::from_secs(3));
    let locator = start + Duration::from_millis(750);
    assert_eq!(detail_deadline(request.min(locator), start), locator);
    let write = start + Duration::from_millis(2900);
    let send = release_deadline(deadline, write);
    assert_eq!(send, deadline);
    assert!(release_live(Some(send), write));
    // Simulate a Pending write or flush resuming at and after expiry. Both
    // Timed polls check this same fence before invoking the underlying sink.
    assert!(!release_live(Some(send), deadline));
    assert!(!release_live(
        Some(send),
        deadline + Duration::from_millis(1)
    ));
    assert!(!release_live(
        Some(release_deadline(deadline, deadline)),
        deadline
    ));
    assert_eq!(
        release_deadline(request, start),
        start + Duration::from_secs(2)
    );
}

pub(super) struct Handshake(
    [u8; 24],
    pub(super) bool,
    pub(super) bool,
    pub(super) bool,
    bool,
    bool,
    bool,
    bool,
    bool,
    bool,
);
impl Handshake {
    const HEADERS: [&'static str; 14] = [
        "Connection",
        "Upgrade",
        "Sec-WebSocket-Key",
        "Sec-WebSocket-Version",
        "Sec-WebSocket-Protocol",
        "Cassist-Session-Watch",
        "Cassist-Session-Commands",
        "Cassist-Library-Audio-Detail",
        "Cassist-Local-Wave",
        "Cassist-Local-Player",
        "Cassist-Player-Volume",
        "Cassist-Player-Tags",
        "Cassist-Player-Preparing",
        "Cassist-Player-Modes",
    ];
    pub(super) fn is_upgrade_header(name: &str) -> bool {
        Self::HEADERS
            .iter()
            .any(|key| name.eq_ignore_ascii_case(key))
    }
    pub(super) fn local_wave_offered(&self) -> bool {
        self.4
    }
    /// Exactly one header with exactly this value.
    pub(super) fn local_player_offered(&self) -> bool {
        self.5
    }
    /// The same. It means something only with the one above.
    pub(super) fn volume_offered(&self) -> bool {
        self.6
    }
    pub(super) fn tags_offered(&self) -> bool {
        self.7
    }
    pub(super) fn preparing_offered(&self) -> bool {
        self.8
    }
    pub(super) fn modes_offered(&self) -> bool {
        self.9
    }
    pub(super) fn parse(headers: &[httparse::Header<'_>]) -> Result<Self, Problem> {
        let mut values = [None; 14];
        let mut duplicate_detail = false;
        let mut duplicate_local_wave = false;
        let mut duplicate_local_player = false;
        let mut duplicate_volume = false;
        let mut duplicate_tags = false;
        let mut duplicate_preparing = false;
        let mut duplicate_modes = false;
        for field in headers {
            if let Some(index) = Self::HEADERS
                .iter()
                .position(|name| field.name.eq_ignore_ascii_case(name))
            {
                if values[index].replace(field.value).is_some() {
                    if index == 7 {
                        duplicate_detail = true;
                        continue;
                    }
                    if index == 8 {
                        duplicate_local_wave = true;
                        continue;
                    }
                    if index == 9 {
                        duplicate_local_player = true;
                        continue;
                    }
                    if index == 10 {
                        duplicate_volume = true;
                        continue;
                    }
                    if index == 11 {
                        duplicate_tags = true;
                        continue;
                    }
                    if index == 12 {
                        duplicate_preparing = true;
                        continue;
                    }
                    if index == 13 {
                        duplicate_modes = true;
                        continue;
                    }
                    return Err(Problem::Invalid);
                }
            } else if field
                .name
                .to_ascii_lowercase()
                .starts_with("sec-websocket-")
            {
                return Err(Problem::Invalid);
            }
        }
        let [Some(connection), Some(upgrade), Some(key), Some(b"13"), Some(protocol), watch, commands, detail, local_wave, local_player, volume, tags, preparing, modes] =
            values
        else {
            return Err(Problem::Invalid);
        };
        if !connection.eq_ignore_ascii_case(b"upgrade")
            || !upgrade.eq_ignore_ascii_case(b"websocket")
            || protocol != SUBPROTOCOL.as_bytes()
        {
            return Err(Problem::Invalid);
        }
        let key: [u8; 24] = key.try_into().map_err(|_| Problem::Invalid)?;
        // A canonical padded nonce is exactly 24 octets with 16 decoded bytes.
        let mut nonce = [0; 18];
        if STANDARD.decode_slice(key, &mut nonce).ok() != Some(16) {
            return Err(Problem::Invalid);
        }
        Ok(Self(
            key,
            watch == Some(b"1"),
            commands == Some(b"1"),
            !duplicate_detail && detail == Some(b"1"),
            !duplicate_local_wave && local_wave == Some(b"1"),
            !duplicate_local_player && local_player == Some(b"1"),
            !duplicate_volume && volume == Some(b"1"),
            !duplicate_tags && tags == Some(b"1"),
            !duplicate_preparing && preparing == Some(b"1"),
            !duplicate_modes && modes == Some(b"1"),
        ))
    }
    /// `local_player` is whether that extension is echoed.
    pub(super) async fn accept(
        self,
        stream: &mut (impl AsyncWrite + Unpin),
        admission: &Admission<'_>,
        local_player: bool,
    ) -> io::Result<()> {
        let mut input = [0; 60];
        input[..24].copy_from_slice(&self.0);
        input[24..].copy_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        // RFC 6455 mandatory challenge response; TLS authenticates the peer.
        let hash = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &input);
        let value = STANDARD.encode(hash.as_ref());
        let watch = if admission.watch {
            "Cassist-Session-Watch: 1\r\n"
        } else {
            ""
        };
        let commands = if admission.commands {
            "Cassist-Session-Commands: 1\r\n"
        } else {
            ""
        };
        let detail = if admission.detail {
            "Cassist-Library-Audio-Detail: 1\r\n"
        } else {
            ""
        };
        // An exact offer echoes syntax support, never access or availability.
        let local_wave = if self.local_wave_offered() {
            "Cassist-Local-Wave: 1\r\n"
        } else {
            ""
        };
        // The same for every controller, and whether or not there is a player.
        let local_player = if local_player {
            "Cassist-Local-Player: 1\r\n"
        } else {
            ""
        };
        let volume = if admission.volume {
            "Cassist-Player-Volume: 1\r\n"
        } else {
            ""
        };
        let tags = if admission.tags {
            "Cassist-Player-Tags: 1\r\n"
        } else {
            ""
        };
        let preparing = if admission.preparing {
            "Cassist-Player-Preparing: 1\r\n"
        } else {
            ""
        };
        let modes = if admission.modes {
            "Cassist-Player-Modes: 1\r\n"
        } else {
            ""
        };
        let reply = format!("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {value}\r\nSec-WebSocket-Protocol: {SUBPROTOCOL}\r\n{watch}{commands}{detail}{local_wave}{local_player}{volume}{tags}{preparing}{modes}\r\n");
        stream.write_all(reply.as_bytes()).await?;
        stream.flush().await
    }
}

#[derive(Default)]
pub(super) struct Registry(
    Mutex<Entries>,
    Identifiers<PlayerEntry>,
    std::sync::Arc<Controllers>,
    std::sync::Arc<Watches>,
    Mutex<super::places::Places>,
    #[cfg(test)] std::sync::atomic::AtomicUsize,
);
struct Entries([Option<Entry>; MAX_SOCKETS]);

impl Default for Entries {
    fn default() -> Self {
        Self([const { None }; MAX_SOCKETS])
    }
}

impl std::ops::Deref for Entries {
    type Target = [Option<Entry>];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Entries {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

struct Entry {
    controller: ControllerId,
    revision: u64,
    wake: std::sync::Arc<Revocation>,
}
#[derive(Default)]
struct Revocation {
    invalid: AtomicBool,
    notify: Notify,
    /// The same controller wants another connection. Only the player loop listens.
    wanted: Notify,
}
impl Registry {
    #[cfg(test)]
    pub(super) fn invalidation_passes(&self) -> usize {
        self.5.load(Ordering::Relaxed)
    }

    /// The identifiers of player controllers. They outlive a connection, but
    /// not the binding.
    pub(super) fn identifiers(&self) -> &Identifiers<PlayerEntry> {
        &self.1
    }

    /// What player controllers have open. A command that the player already has
    /// outlives the connection, the binding and this service.
    pub(super) fn controllers(&self) -> &Controllers {
        &self.2
    }

    /// The connections with a watch of either kind.
    pub(super) fn watches(&self) -> &std::sync::Arc<Watches> {
        &self.3
    }

    /// Connections that have proved nothing yet, and the addresses of paired devices.
    pub(super) fn places(&self) -> std::sync::MutexGuard<'_, super::places::Places> {
        self.4
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Every connection that has not been told to close.
    pub(super) fn each_open(&self, mut open: impl FnMut(ControllerId, u64)) {
        let Ok(entries) = self.0.lock() else { return };
        for entry in entries.iter().flatten() {
            if !entry.wake.invalid.load(Ordering::Acquire) {
                open(entry.controller, entry.revision);
            }
        }
    }

    /// Closes the affected sockets and forgets the affected identifiers. Call
    /// `identifiers().sweep()` once the authority is no longer locked.
    pub(super) fn invalidate(&self, mut affected: impl FnMut(ControllerId, u64) -> bool) -> bool {
        self.1.retain(|id, revision| !affected(id, revision));
        self.3.end(&mut affected);
        self.places().forget(&mut affected);
        let Ok(entries) = self.0.lock() else {
            return false;
        };
        #[cfg(test)]
        self.5.fetch_add(1, Ordering::Relaxed);
        for entry in entries
            .iter()
            .flatten()
            .filter(|entry| affected(entry.controller, entry.revision))
        {
            entry.wake.invalid.store(true, Ordering::Release);
            entry.wake.notify.notify_one();
        }
        true
    }
}

pub(super) struct Admission<'a> {
    registry: &'a Registry,
    slot: usize,
    controller: ControllerId,
    revision: u64,
    bearer: Secret,
    deadline: Instant,
    wake: std::sync::Arc<Revocation>,
    connection_id: [u8; 16],
    pub(super) watch: bool,
    pub(super) commands: bool,
    pub(super) detail: bool,
    local_wave: bool,
    /// The client offered the player extension and the kernel probes this
    /// connection. `Extension::negotiated` then decides.
    pub(super) local_player: bool,
    /// Its snapshots show the volume, and it may set it.
    pub(super) volume: bool,
    /// Its snapshots show what the file says about itself.
    pub(super) tags: bool,
    /// Its snapshots have one more field.
    pub(super) preparing: bool,
    /// Its snapshots show repeat and shuffle, and it may set them.
    pub(super) modes: bool,
    /// Fixed for this binding revision, like every right.
    only_player: bool,
}
impl<'a> Admission<'a> {
    #[cfg(test)]
    pub(super) fn is_invalidated(&self) -> bool {
        self.wake.invalid.load(Ordering::Acquire)
    }

    pub(super) fn new(
        state: &'a State,
        bearer: Secret,
        watch: bool,
        commands: bool,
        detail: bool,
    ) -> Result<Self, Problem> {
        let mut authority = state.authority()?;
        let now = ClockSample::now()?;
        if !state.identity.valid_at(now.unix_seconds) {
            return Err(Problem::Unavailable);
        }
        let user = authority.authenticate(now, &bearer)?;
        let controller = super::app_client(&user)?.controller_id;
        let only_player = super::only_player(&user);
        let revision = user.binding_revision();
        let deadline = user.deadline().into();
        let detail = detail
            && state
                .library
                .as_ref()
                .is_some_and(|library| library.detail_available(&user));
        let mut entries = state.app.0.lock().map_err(|_| Problem::Unavailable)?;
        if let Some(entry) = entries
            .iter()
            .flatten()
            .find(|entry| entry.controller == controller)
        {
            // Never taken over: two clients with one credential would end each other
            // for ever. But if nobody is there any more, the next attempt gets in.
            entry.wake.wanted.notify_one();
            return Err(Problem::RateLimited);
        }
        let slot = entries
            .iter()
            .position(Option::is_none)
            .ok_or(Problem::RateLimited)?;
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| Problem::Unavailable)?;
        let wake = std::sync::Arc::new(Revocation::default());
        entries[slot] = Some(Entry {
            controller,
            revision,
            wake: wake.clone(),
        });
        if only_player {
            state.app.identifiers().connect(controller);
        }
        Ok(Self {
            registry: &state.app,
            slot,
            controller,
            revision,
            bearer,
            deadline,
            wake,
            connection_id: nonce,
            // An echo would tell a player controller that sessions exist.
            watch: watch && !only_player,
            commands: commands && !only_player,
            detail,
            local_wave: false,
            local_player: false,
            volume: false,
            tags: false,
            preparing: false,
            modes: false,
            only_player,
        })
    }

    pub(super) fn with_local_wave(mut self, offered: bool) -> Self {
        self.local_wave = offered;
        self
    }
    pub(super) fn with_volume(mut self, offered: bool) -> Self {
        self.volume = offered;
        self
    }
    pub(super) fn with_tags(mut self, offered: bool) -> Self {
        self.tags = offered;
        self
    }
    pub(super) fn with_preparing(mut self, offered: bool) -> Self {
        self.preparing = offered;
        self
    }
    pub(super) fn with_modes(mut self, offered: bool) -> Self {
        self.modes = offered;
        self
    }
    pub(super) fn with_local_player(mut self, ready: bool) -> Self {
        self.local_player = ready;
        self
    }
    pub(super) fn controller_id(&self) -> ControllerId {
        self.controller
    }
    fn check(&self, state: &State) -> Result<(), Problem> {
        self.authorized(state, |_| Ok(()))
    }
    fn authorized<T>(
        &self,
        state: &State,
        work: impl FnOnce(&crate::lan::Authenticated<'_>) -> Result<T, Problem>,
    ) -> Result<T, Problem> {
        self.authorized_at(state, |user, _| work(user))
    }
    pub(super) fn authorized_at<T>(
        &self,
        state: &State,
        work: impl FnOnce(&crate::lan::Authenticated<'_>, ClockSample) -> Result<T, Problem>,
    ) -> Result<T, Problem> {
        self.authorized_with(state, false, ClockSample::now, work)
    }

    // An active packet owner may reject an optional seek, never wait for
    // another controller's authority work on the paced path.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn try_authorized_at<T>(
        &self,
        state: &State,
        #[cfg(test)] sample: impl FnOnce() -> Result<ClockSample, PairingError>,
        work: impl FnOnce(&crate::lan::Authenticated<'_>, ClockSample) -> Result<T, Problem>,
    ) -> Result<T, Problem> {
        #[cfg(not(test))]
        let sample = ClockSample::now;
        self.authorized_with(state, true, sample, work)
    }

    fn authorized_with<T>(
        &self,
        state: &State,
        nonblocking: bool,
        sample: impl FnOnce() -> Result<ClockSample, PairingError>,
        work: impl FnOnce(&crate::lan::Authenticated<'_>, ClockSample) -> Result<T, Problem>,
    ) -> Result<T, Problem> {
        if !std::ptr::eq(self.registry, &state.app) {
            return Err(Problem::Unauthenticated);
        }
        if self.wake.invalid.load(Ordering::Acquire) || Instant::now() >= self.deadline {
            return Err(Problem::Unauthenticated);
        }
        let mut authority = if nonblocking {
            state.authority.try_lock().map_err(|error| match error {
                std::sync::TryLockError::WouldBlock => Problem::RateLimited,
                std::sync::TryLockError::Poisoned(poison) => {
                    poison.into_inner().close_outputs();
                    Problem::Unavailable
                }
            })?
        } else {
            state.authority()?
        };
        let now = sample().inspect_err(|_| {
            if nonblocking {
                authority.close_outputs();
            }
        })?;
        let inactive =
            self.wake.invalid.load(Ordering::Acquire) || now.monotonic >= self.deadline.into_std();
        // Preserve ordinary request error precedence, while a paced seek
        // must close outputs on observed service identity failure.
        if !nonblocking && inactive {
            return Err(Problem::Unauthenticated);
        }
        if !state.identity.valid_at(now.unix_seconds) {
            if nonblocking {
                authority.close_outputs();
            }
            return Err(Problem::Unavailable);
        }
        if inactive || (nonblocking && self.wake.invalid.load(Ordering::Acquire)) {
            return Err(Problem::Unauthenticated);
        }
        let user = authority.authenticate(now, &self.bearer)?;
        if user.binding_revision() != self.revision
            || super::app_client(&user)?.controller_id != self.controller
        {
            return Err(Problem::Unauthenticated);
        }
        work(&user, now)
    }

    #[allow(dead_code)] // Private output composition; no inbound play dispatcher.
    pub(super) fn connection_id(&self) -> [u8; 16] {
        self.connection_id
    }
    async fn invalidated(&self) {
        if !self.wake.invalid.load(Ordering::Acquire) {
            tokio::select! { _ = self.wake.notify.notified() => {}, _ = time::sleep_until(self.deadline) => {} }
        }
    }
}

/// Whether the client of a player connection is still there. A network can keep TCP
/// alive for a device that has gone, so only an answer from the client counts.
#[derive(Default)]
struct Life {
    asked: Option<Instant>,
    /// Until when anything has to arrive.
    due: Option<Instant>,
}
impl Life {
    async fn wanted(asked: Option<Instant>, admission: &Admission<'_>) {
        if let Some(asked) = asked {
            time::sleep_until(asked + PROBE_PAUSE).await;
        }
        admission.wake.wanted.notified().await;
    }
}

struct ActiveWatch {
    id: [u8; 16],
    subscription: Subscription,
    sequence: u32,
    digest: [u8; 32],
    due: Option<Instant>,
    last_release: Instant,
    place: WatchPlace,
}
impl ActiveWatch {
    fn encode_id(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.id)
    }
    fn end(&self, code: &'static str) -> String {
        json!({"type":"watchEnd","watchId":self.encode_id(),"code":code}).to_string()
    }
    fn register(
        state: &State,
        admission: &Admission<'_>,
        scope: WatchScope,
    ) -> Result<(Self, Value), Problem> {
        let mut id = [0; 16];
        getrandom::fill(&mut id).map_err(|_| Problem::Unavailable)?;
        let watches = state.app.watches();
        let place = watches
            .open(admission.controller, admission.revision)
            .ok_or(Problem::RateLimited)?;
        let (subscription, snapshot) = admission.authorized(state, |user| {
            watch::register(state, user, admission.controller, scope)
        })?;
        Ok((
            Self {
                id,
                subscription,
                sequence: 0,
                digest: snapshot_digest(&snapshot),
                due: None,
                last_release: Instant::now(),
                place,
            },
            snapshot,
        ))
    }
}

fn snapshot_digest(snapshot: &Value) -> [u8; 32] {
    // Store just a digest, not a retained replacement payload.
    struct HashWriter(Sha256);
    impl io::Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut writer = HashWriter(Sha256::new());
    serde_json::to_writer(&mut writer, snapshot).expect("fixed projection serializes");
    writer.0.finalize().into()
}

async fn when_due(due: Option<Instant>) {
    match due {
        Some(at) => time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

struct IdleLimit {
    limit: Duration,
    deadline: Instant,
    watching: bool,
}
impl IdleLimit {
    fn new(now: Instant, limit: Duration) -> Self {
        Self {
            limit,
            deadline: now + limit,
            watching: false,
        }
    }

    fn activity(&mut self, now: Instant) {
        self.deadline = now + self.limit;
    }

    fn deadline(&mut self, watching: bool, now: Instant) -> Option<Instant> {
        if self.watching && !watching {
            self.activity(now);
        }
        self.watching = watching;
        (!watching).then_some(self.deadline)
    }
}

#[cfg(test)]
#[test]
fn app_watch_disarms_idle_until_last_subscription_ends() {
    let start = Instant::now();
    let mut idle = IdleLimit::new(start, IDLE);
    let later = start + IDLE * 2;
    assert_eq!(idle.deadline(false, start), Some(start + IDLE));
    assert_eq!(idle.deadline(true, start), None);
    assert_eq!(idle.deadline(true, later), None);
    assert_eq!(idle.deadline(false, later), Some(later + IDLE));
    assert_eq!(idle.deadline(false, later + IDLE), Some(later + IDLE));
}

async fn watch_changed(watches: &[Option<ActiveWatch>; 2]) -> usize {
    async fn wait(watch: &Option<ActiveWatch>) {
        match watch {
            Some(watch) => {
                watch.subscription.changed(watch.due.is_none()).await;
                if !watch.subscription.revoked() {
                    tokio::select! {
                        _ = watch.subscription.removal() => {},
                        _ = time::sleep_until(watch.last_release + Duration::from_secs(1)) => {},
                    }
                }
            }
            None => std::future::pending().await,
        }
    }
    tokio::select! { _ = wait(&watches[0]) => 0, _ = wait(&watches[1]) => 1 }
}
impl Drop for Admission<'_> {
    fn drop(&mut self) {
        // First, so that never more controllers count as connected than there are
        // connections.
        if self.only_player {
            self.registry.identifiers().disconnect(self.controller);
        }
        if let Ok(mut entries) = self.registry.0.lock() {
            entries[self.slot] = None;
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Hello<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    version: u8,
    engine_instance: &'a str,
    connection_id: &'a str,
    binding: &'static str,
    max_in_flight: u8,
}
use serde_json::value::RawValue;

// Validate JSON before interpreting IDs, with bounded depth and aggregate
// node count. String keys are compared after unescaping, not as raw tokens.
struct Validate<'a> {
    depth: u8,
    nodes: &'a mut usize,
}
impl<'de> serde::de::DeserializeSeed<'de> for Validate<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        *self.nodes += 1;
        if self.depth > 32 || *self.nodes > 2048 {
            return Err(serde::de::Error::custom("JSON limit"));
        }
        d.deserialize_any(self)
    }
}
impl<'de> serde::de::Visitor<'de> for Validate<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("bounded JSON")
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq
            .next_element_seed(Validate {
                depth: self.depth + 1,
                nodes: self.nodes,
            })?
            .is_some()
        {}
        Ok(())
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut keys = std::collections::BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key) {
                return Err(serde::de::Error::custom("duplicate JSON key"));
            }
            map.next_value_seed(Validate {
                depth: self.depth + 1,
                nodes: self.nodes,
            })?;
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Reply<T> {
    Result {
        id: u32,
        body: T,
    },
    Error {
        id: u32,
        code: &'static str,
        #[serde(rename = "retryAfterMs", skip_serializing_if = "Option::is_none")]
        retry: Option<u32>,
    },
}
fn error(id: u32, code: &'static str) -> String {
    serde_json::to_string(&Reply::<()>::Error {
        id,
        code,
        retry: matches!(code, "rate_limited" | "unavailable").then_some(1000),
    })
    .expect("fixed error")
}

fn command_rejection(id: u32, problem: Problem) -> String {
    let code = match problem {
        Problem::StaleRevision => "stale_revision",
        Problem::InvalidState | Problem::QueueLimit => "invalid_state",
        Problem::IdempotencyConflict => "idempotency_conflict",
        Problem::Invalid | Problem::Precondition => return error(id, "invalid_request"),
        Problem::NotFound => return error(id, "not_found"),
        Problem::Forbidden => return error(id, "forbidden"),
        Problem::CapabilityUnsupported => return error(id, "capability_unsupported"),
        Problem::RateLimited | Problem::ReplayCapacity => return error(id, "rate_limited"),
        _ => return error(id, "unavailable"),
    };
    serde_json::to_string(&Reply::Result {
        id,
        body: json!({"outcome":"rejected","code":code}),
    })
    .expect("bounded rejection")
}

enum AppOperation {
    Capabilities,
    LocalWave,
    Library(Browse),
    Detail(String),
    Watch(WatchScope),
    Command(super::sessions::AppCommand),
    /// Only if the player extension is negotiated.
    Player(flight::Operation),
}

struct Request {
    id: u32,
    deadline: Instant,
    operation: Result<AppOperation, &'static str>,
}

// One future, polled in the socket task. Dropping it ends the provider request
// and releases the shared no-wait browse permit without a detached worker.
enum Ready {
    Reply(String),
    LocalWave(super::LocalWaveMetadata),
    Library(String, Vec<Locator>, usize),
    Watch(WatchScope),
    Command(super::sessions::AppCommand),
}
type ReadWork<'a> = Pin<Box<dyn Future<Output = Option<Ready>> + Send + 'a>>;
struct Pending<'a> {
    id: u32,
    deadline: Instant,
    work: ReadWork<'a>,
}

async fn execute(
    state: &State,
    admission: &Admission<'_>,
    request: Request,
    locator: Option<(Locator, Instant)>,
) -> Option<Ready> {
    if admission.check(state).is_err() {
        return None;
    }
    let id = request.id;
    let binding = (
        admission.controller,
        admission.revision,
        admission.connection_id,
    );
    if Instant::now() >= request.deadline {
        return Some(Ready::Reply(error(id, "deadline_exceeded")));
    }
    let problem = match request.operation {
        // One gate for all, also for those that check no right of their own.
        Ok(ref operation)
            if admission.only_player && !matches!(operation, AppOperation::Capabilities) =>
        {
            Problem::NotFound
        }
        Err(code) => return Some(Ready::Reply(error(id, code))),
        // Has its own loop, and never comes here.
        Ok(AppOperation::Player(_)) => Problem::CapabilityUnsupported,
        Ok(AppOperation::Watch(scope)) => return Some(Ready::Watch(scope)),
        Ok(AppOperation::Command(body)) => return Some(Ready::Command(body)),
        Ok(AppOperation::LocalWave) => {
            match admission.authorized(state, |user| local_wave(state, user)) {
                Ok(metadata) => return Some(Ready::LocalWave(metadata)),
                Err(problem) => problem,
            }
        }
        Ok(AppOperation::Capabilities) => match http::capabilities(state, &admission.bearer) {
            Ok(body) => {
                let mut body = serde_json::to_value(body).expect("bounded capabilities");
                if admission.watch && !admission.only_player {
                    body["features"]["sessionWatch"] = json!("available");
                }
                if admission.commands && !admission.only_player {
                    body["features"]["sessionCommands"] = body["features"]["queueEditing"].clone();
                }
                if admission.detail {
                    body["features"]["libraryAudioDetail"] = json!("available");
                }
                return Some(Ready::Reply(
                    serde_json::to_string(&Reply::Result { id, body })
                        .expect("bounded capabilities"),
                ));
            }
            Err(problem) => problem,
        },
        Ok(AppOperation::Library(op)) => match ws_library::dispatch(
            state,
            &admission.bearer,
            binding,
            op,
            request.deadline,
            admission.detail,
            locator,
        )
        .await
        {
            Ok(reply) => return Some(library_reply(id, reply)),
            Err(problem) => problem,
        },
        Ok(AppOperation::Detail(_)) => match locator {
            None => Problem::NotFound,
            Some((locator, expires)) => {
                match library::detail(
                    state,
                    &admission.bearer,
                    binding,
                    locator,
                    request.deadline.min(expires),
                )
                .await
                {
                    Ok(reply) => return Some(library_reply(id, reply)),
                    Err(problem) => problem,
                }
            }
        },
    };
    if matches!(problem, Problem::Unauthenticated) {
        return None;
    }
    Some(Ready::Reply(error(id, problem_code(problem))))
}

fn problem_code(problem: Problem) -> &'static str {
    match problem {
        Problem::Invalid => "invalid_request",
        Problem::NotFound => "not_found",
        Problem::Forbidden => "forbidden",
        Problem::CursorExpired => "cursor_expired",
        Problem::RateLimited => "rate_limited",
        Problem::CapabilityUnsupported => "capability_unsupported",
        _ => "unavailable",
    }
}

fn local_wave(
    state: &State,
    user: &crate::lan::Authenticated<'_>,
) -> Result<super::LocalWaveMetadata, Problem> {
    state
        .local_wave
        .filter(|(instance, _)| user.local_wave(*instance))
        .map(|(_, metadata)| metadata)
        .ok_or(Problem::NotFound)
}

#[test]
fn local_wave_offer_and_request_are_opt_in() {
    let mut headers = vec![
        httparse::Header {
            name: "Connection",
            value: b"upgrade",
        },
        httparse::Header {
            name: "Upgrade",
            value: b"websocket",
        },
        httparse::Header {
            name: "Sec-WebSocket-Key",
            value: b"AAECAwQFBgcICQoLDA0ODw==",
        },
        httparse::Header {
            name: "Sec-WebSocket-Version",
            value: b"13",
        },
        httparse::Header {
            name: "Sec-WebSocket-Protocol",
            value: SUBPROTOCOL.as_bytes(),
        },
    ];
    let offered =
        |headers: &[httparse::Header<'_>]| Handshake::parse(headers).unwrap().local_wave_offered();
    assert!(!offered(&headers));
    headers.push(httparse::Header {
        name: "cassist-local-wave",
        value: b"01",
    });
    assert!(!offered(&headers));
    headers.last_mut().unwrap().value = b"1";
    assert!(offered(&headers));
    headers.push(httparse::Header {
        name: "Cassist-Local-Wave",
        value: b"1",
    });
    assert!(!offered(&headers));

    let decode = |body, local_wave| {
        let text = format!(
            r#"{{"type":"request","id":1,"timeoutMs":500,"op":"localwave.metadata.v1","body":{body}}}"#
        );
        match request(
            &text,
            Instant::now(),
            &mut 0,
            Extensions {
                watch: false,
                commands: false,
                detail: false,
                local_wave,
                player: false,
            },
        )
        .unwrap()
        {
            Frame::Request(request) => request.operation,
            _ => panic!("expected request"),
        }
    };
    assert!(matches!(decode("{}", true), Ok(AppOperation::LocalWave)));
    assert!(matches!(decode("{}", false), Err("capability_unsupported")));
    assert!(matches!(
        decode(r#"{"alias":"test"}"#, true),
        Err("invalid_request")
    ));
}

#[test]
fn a_local_player_offer_is_one_exact_header_and_never_an_error() {
    let parse = |offers: &[(&'static str, &'static [u8])]| {
        let base: [(&str, &[u8]); 5] = [
            ("Connection", b"upgrade"),
            ("Upgrade", b"websocket"),
            ("Sec-WebSocket-Key", b"AAECAwQFBgcICQoLDA0ODw=="),
            ("Sec-WebSocket-Version", b"13"),
            ("Sec-WebSocket-Protocol", SUBPROTOCOL.as_bytes()),
        ];
        let headers: Vec<_> = base
            .iter()
            .chain(offers)
            .map(|&(name, value)| httparse::Header { name, value })
            .collect();
        Handshake::parse(&headers).unwrap()
    };
    const NAME: &str = "Cassist-Local-Player";
    assert!(!parse(&[]).local_player_offered());
    assert!(parse(&[(NAME, b"1")]).local_player_offered());
    assert!(parse(&[("cassist-LOCAL-player", b"1")]).local_player_offered());
    for value in [&b""[..], b"0", b"01", b"2", b"1,1", b"1;", b"true", b"\xff"] {
        assert!(!parse(&[(NAME, value)]).local_player_offered());
    }
    let pairs: [(&[u8], &[u8]); 3] = [(b"1", b"1"), (b"1", b"0"), (b"0", b"1")];
    for (first, second) in pairs {
        let twice = parse(&[(NAME, first), ("cassist-local-player", second)]);
        assert!(!twice.local_player_offered());
    }
    let thrice = parse(&[(NAME, b"1"), (NAME, b"1"), (NAME, b"1")]);
    assert!(!thrice.local_player_offered());

    // Independent of the other offers, in both directions.
    let other = parse(&[
        ("Cassist-Local-Wave", b"1"),
        ("Cassist-Session-Watch", b"1"),
    ]);
    assert!(other.local_wave_offered() && other.1 && !other.local_player_offered());
    let only = parse(&[(NAME, b"1")]);
    assert!(!(only.1 || only.2 || only.3 || only.local_wave_offered()));
}

#[test]
fn local_wave_revoke_between_projection_and_transport_denies_release() {
    use crate::{
        lan::Secret,
        lan_service::{identity::Identity, LocalService, LocalWaveMetadata},
    };
    use rustls::pki_types::PrivatePkcs8KeyDer;
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("https://{address}");
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let key = PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into();
    let (identity, tls) = Identity::configure(address, &origin, cert.cert.into(), &key).unwrap();
    // Hand over the bound listener. Rebinding its port could fail while a
    // process that another test is starting still holds a copy.
    let metadata = LocalWaveMetadata::new(2, 48_000, 2).unwrap();
    let service =
        LocalService::start_configured(listener, identity, tls, None, None, Some(metadata))
            .unwrap();
    let handoff = service.issue_local_wave_read().unwrap();
    let envelope: Value = serde_json::from_slice(&handoff.envelope).unwrap();
    let grant = Secret::parse(envelope["grant"].as_str().unwrap()).unwrap();
    let nonce = Secret::parse(&URL_SAFE_NO_PAD.encode([77; 32])).unwrap();
    let pair = service
        .state
        .authority()
        .unwrap()
        .redeem(ClockSample::now().unwrap(), &grant, &nonce)
        .unwrap();
    let state = &service.state;
    let admission = Admission::new(state, pair.access_token, false, false, false)
        .unwrap()
        .with_local_wave(true);
    let projected = admission
        .authorized(state, |user| local_wave(state, user))
        .unwrap();
    assert_eq!(
        serde_json::to_value(projected).unwrap(),
        json!({"channels":2,"sampleRateHz":48000,"frameCount":2})
    );
    let deadline = Some(Instant::now() + Duration::from_secs(1));
    let wave = Some(Resource::LocalWave);
    // Same actual authority function is called on every transport poll_write
    // (including vectored) and poll_flush. Before revocation it permits release.
    drop(write_authority(state, &admission, deadline, None, None, None, wave).unwrap());
    assert!(service.revoke_grant(handoff.id).unwrap());
    assert!(write_authority(state, &admission, deadline, None, None, None, wave).is_err());
}

fn library_reply(id: u32, reply: LibraryReply) -> Ready {
    let text = serde_json::to_string(&Reply::Result {
        id,
        body: reply.body,
    })
    .expect("bounded library response");
    if text.len() > MAX_RESULT_BODY {
        return Ready::Reply(error(id, "unavailable"));
    }
    match reply.fence {
        Some(account) => Ready::Library(text, reply.locators, account),
        None => Ready::Reply(text),
    }
}
enum Frame {
    Request(Request),
    Cancel(u32),
    Ack([u8; 16], u32),
    Close([u8; 16]),
}
/// What this connection negotiated.
#[derive(Clone, Copy)]
struct Extensions {
    watch: bool,
    commands: bool,
    detail: bool,
    local_wave: bool,
    player: bool,
}
impl Extensions {
    fn of(admission: &Admission<'_>, player: bool) -> Self {
        Self {
            watch: admission.watch,
            commands: admission.commands,
            detail: admission.detail,
            local_wave: admission.local_wave,
            player,
        }
    }
}
fn request(
    text: &str,
    first: Instant,
    last: &mut u32,
    Extensions {
        watch,
        commands,
        detail,
        local_wave,
        player,
    }: Extensions,
) -> Result<Frame, CloseCode> {
    use serde::de::DeserializeSeed;
    if !text.trim_ascii_start().starts_with('{') {
        return Err(CloseCode::Protocol);
    }
    let mut json = serde_json::Deserializer::from_str(text);
    Validate {
        depth: 1,
        nodes: &mut 0,
    }
    .deserialize(&mut json)
    .and_then(|()| json.end())
    .map_err(|_| CloseCode::Invalid)?;
    let fields: std::collections::BTreeMap<String, &RawValue> =
        serde_json::from_str(text).map_err(|_| CloseCode::Protocol)?;
    let kind: String = serde_json::from_str(fields.get("type").ok_or(CloseCode::Protocol)?.get())
        .map_err(|_| CloseCode::Protocol)?;
    if matches!(kind.as_str(), "watchAck" | "watchClose") {
        // Either extension has watches.
        if !(watch || player) {
            return Err(CloseCode::Protocol);
        }
        let field = |name| fields.get(name).map(|r| r.get()).ok_or(CloseCode::Protocol);
        let id: String =
            serde_json::from_str(field("watchId")?).map_err(|_| CloseCode::Protocol)?;
        let mut bytes = [0u8; 16];
        if id.len() != 22 || URL_SAFE_NO_PAD.decode_slice(id, &mut bytes).ok() != Some(16) {
            return Err(CloseCode::Protocol);
        }
        return match kind.as_str() {
            "watchAck" if fields.len() == 3 => Ok(Frame::Ack(
                bytes,
                serde_json::from_str(field("sequence")?).map_err(|_| CloseCode::Protocol)?,
            )),
            "watchClose" if fields.len() == 2 => Ok(Frame::Close(bytes)),
            _ => Err(CloseCode::Protocol),
        };
    }
    let id: u32 = serde_json::from_str(fields.get("id").ok_or(CloseCode::Protocol)?.get())
        .map_err(|_| CloseCode::Protocol)?;
    match kind.as_str() {
        "cancel" if id != 0 && fields.len() == 2 => Ok(Frame::Cancel(id)),
        "request" => {
            if id <= *last {
                return Err(CloseCode::Protocol);
            }
            *last = id;
            let timeout_ms = fields
                .get("timeoutMs")
                .and_then(|r| serde_json::from_str::<u16>(r.get()).ok())
                .unwrap_or(0);
            let op = fields
                .get("op")
                .and_then(|r| serde_json::from_str::<String>(r.get()).ok())
                .unwrap_or_default();
            let value = fields.get("body").map_or("", |r| r.get());
            let operation = if fields.len() != 5
                || !(1..=5000).contains(&timeout_ms)
                || value.len() > 4096
                || !value.starts_with('{')
                || op.is_empty()
                || op.len() > 64
                || !op.as_bytes()[0].is_ascii_lowercase()
                || !op
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.')
            {
                Err("invalid_request")
            } else if op == "engine.capabilities" {
                serde_json::from_str::<Empty>(value)
                    .map(|_| AppOperation::Capabilities)
                    .map_err(|_| "invalid_request")
            } else if op == "localwave.metadata.v1" {
                if local_wave {
                    serde_json::from_str::<Empty>(value)
                        .map(|_| AppOperation::LocalWave)
                        .map_err(|_| "invalid_request")
                } else {
                    Err("capability_unsupported")
                }
            } else if matches!(
                op.as_str(),
                "localplayer.watch" | "localplayer.browse" | "localplayer.command"
            ) {
                if player {
                    flight::Operation::parse(&op, value)
                        .map(AppOperation::Player)
                        .ok_or("invalid_request")
                } else {
                    // Before the body and the right, so it is the same answer for
                    // every controller.
                    Err("capability_unsupported")
                }
            } else if op == "session.watch" {
                if watch {
                    serde_json::from_str::<WatchScope>(value)
                        .ok()
                        .filter(WatchScope::valid)
                        .map(AppOperation::Watch)
                        .ok_or("invalid_request")
                } else {
                    Err("capability_unsupported")
                }
            } else if op == "session.command" {
                if commands {
                    serde_json::from_str(value)
                        .map(AppOperation::Command)
                        .map_err(|_| "invalid_request")
                } else {
                    Err("capability_unsupported")
                }
            } else {
                if op == "library.detail" && detail {
                    ws_library::parse_detail(value).map(AppOperation::Detail)
                } else {
                    ws_library::parse(op.as_str(), value).map(AppOperation::Library)
                }
            };
            Ok(Frame::Request(Request {
                id,
                deadline: first + Duration::from_millis(u64::from(timeout_ms.clamp(1, 5000))),
                operation,
            }))
        }
        _ => Err(CloseCode::Protocol),
    }
}

// Tungstenite owns frame decoding, fragmentation, masking, UTF-8 and controls.
// Track when a message starts while keeping read-ahead out of the codec: each
// successful bounded read below gives it exactly one decrypted byte. The
// transport itself buffers TLS records; this adds no extra syscall per byte.
struct Timed<'a, S> {
    inner: S,
    started: Option<Instant>,
    frame_timer: Option<Pin<Box<time::Sleep>>>,
    byte_budget: usize,
    control_started: bool,
    state: &'a State,
    admission: &'a Admission<'a>,
    write_deadline: Option<Instant>,
    watch_fence: Option<ReleaseFence>,
    command_fence: Option<super::sessions::CommandFence>,
    library_fence: Option<usize>,
    resource_fence: Option<Resource>,
}
/// What a message is about, if its right must hold until it is written.
#[derive(Clone, Copy)]
enum Resource {
    LocalWave,
    Player,
}
impl<S: AsyncRead + Unpin> AsyncRead for Timed<'_, S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        use std::future::Future;
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if self
            .frame_timer
            .as_mut()
            .is_some_and(|timer| timer.as_mut().poll(cx).is_ready())
            || self.byte_budget == 0
        {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "app framing budget",
            )));
        }
        let mut byte = [0];
        let mut one = ReadBuf::new(&mut byte);
        match Pin::new(&mut self.inner).poll_read(cx, &mut one) {
            Poll::Ready(Ok(())) if !one.filled().is_empty() => {
                if self.started.is_none() {
                    let start = Instant::now();
                    self.started = Some(start);
                    self.control_started = one.filled()[0] & 0x08 != 0;
                    self.frame_timer = Some(Box::pin(time::sleep_until(start + FRAME_TIME)));
                }
                self.byte_budget -= 1;
                buf.put_slice(one.filled());
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}
impl<S: AsyncWrite + Unpin> AsyncWrite for Timed<'_, S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let _authority = write_authority(
            this.state,
            this.admission,
            this.write_deadline,
            this.watch_fence.as_ref(),
            this.command_fence.as_ref(),
            this.library_fence,
            this.resource_fence,
        )?;
        Pin::new(&mut this.inner).poll_write(cx, buf)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let _authority = write_authority(
            this.state,
            this.admission,
            this.write_deadline,
            this.watch_fence.as_ref(),
            this.command_fence.as_ref(),
            this.library_fence,
            this.resource_fence,
        )?;
        Pin::new(&mut this.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
// Linearize a nonblocking transport poll with trusted authority changes.
// The control-plane guard is never kept across Pending or across an await.
fn write_authority<'a>(
    state: &'a State,
    admission: &Admission<'_>,
    deadline: Option<Instant>,
    watch: Option<&ReleaseFence>,
    command: Option<&super::sessions::CommandFence>,
    library_account: Option<usize>,
    resource: Option<Resource>,
) -> io::Result<std::sync::MutexGuard<'a, crate::lan::LanAuthority>> {
    let denied = || io::Error::new(io::ErrorKind::PermissionDenied, "app authority ended");
    let mut authority = state.authority().map_err(|_| denied())?;
    let now = ClockSample::now().map_err(|_| denied())?;
    let at = Instant::from_std(now.monotonic);
    if admission.wake.invalid.load(Ordering::Acquire)
        || at >= admission.deadline
        || !release_live(deadline, at)
        || watch.is_some_and(|fence| !fence.current())
        || !state.identity.valid_at(now.unix_seconds)
    {
        return Err(denied());
    }
    if command.is_some() || library_account.is_some() || resource.is_some() {
        let user = authority
            .authenticate(now, &admission.bearer)
            .map_err(|_| denied())?;
        if user.binding_revision() != admission.revision
            || super::app_client(&user)
                .map_err(|_| denied())?
                .controller_id
                != admission.controller
        {
            return Err(denied());
        }
        if let Some(command) = command {
            command.check(state, &user).map_err(|_| denied())?;
        }
        if let Some(account) = library_account {
            library::check_account(state, &user, account).map_err(|_| denied())?;
        }
        match resource {
            None => {}
            Some(Resource::LocalWave) => {
                local_wave(state, &user).map_err(|_| denied())?;
            }
            Some(Resource::Player) => {
                user.authorize(Operation::ReadLocalPlayer)
                    .map_err(|_| denied())?;
            }
        }
    } else {
        authority.maintain(now).map_err(|_| denied())?;
        if !authority.has_binding(admission.controller, admission.revision) {
            return Err(denied());
        }
    }
    Ok(authority)
}
impl<S> Timed<'_, S> {
    fn finish(&mut self) -> Instant {
        self.frame_timer = None;
        self.byte_budget = MAX_INPUT * 2;
        self.control_started = false;
        self.started.take().unwrap_or_else(Instant::now)
    }
}

pub(super) async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    state: &State,
    admission: Admission<'_>,
) {
    let extension = state.local_player.extension();
    serve_with(stream, state, admission, extension).await;
}

/// Whether this engine negotiates the player extension with those who offer it,
/// and its player. `State` has the only one.
pub(super) enum LocalPlayer {
    /// The player cannot run on this system, so nothing is echoed.
    #[cfg(any(test, not(target_os = "linux")))]
    Off,
    /// `None` if the engine has no player. The client cannot tell.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    On(Option<Linked>),
}

impl LocalPlayer {
    /// For a service that gets no player.
    #[cfg(target_os = "linux")]
    pub(super) fn none() -> Self {
        Self::On(None)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn none() -> Self {
        Self::Off
    }

    /// An empty registry, but with what the controllers still have open.
    pub(super) fn registry(&self) -> Registry {
        let mut registry = Registry::default();
        if let Self::On(Some(linked)) = self {
            registry.2 = std::sync::Arc::clone(linked.controllers());
        }
        registry
    }

    /// Whether the reply to this upgrade echoes the offer.
    pub(super) fn echoes(&self, admission: &Admission<'_>) -> bool {
        self.extension().negotiated(admission).is_some()
    }

    /// Whether a paired device can use a player here.
    #[cfg(target_os = "linux")]
    pub(super) fn has_player(&self) -> bool {
        matches!(self, Self::On(Some(_)))
    }

    fn extension(&self) -> Extension<'_> {
        match self {
            #[cfg(any(test, not(target_os = "linux")))]
            Self::Off => Extension::Off,
            Self::On(linked) => Extension::On(linked.as_ref().map(Linked::player)),
        }
    }
}

/// The same for one connection.
pub(super) enum Extension<'a> {
    #[cfg(any(test, not(target_os = "linux")))]
    Off,
    On(Option<&'a dyn flight::Player>),
}

impl<'a> Extension<'a> {
    /// `None` if this connection has the base protocol only. The echo asks this
    /// too, so it always agrees with the loop.
    fn negotiated(self, admission: &Admission<'_>) -> Option<Option<&'a dyn flight::Player>> {
        match self {
            Self::On(player) if admission.local_player => Some(player),
            _ => None,
        }
    }
}

/// A connection that negotiated the extension has up to four requests at once,
/// whatever its rights. Every other one has one, as before.
pub(super) async fn serve_with<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    state: &State,
    admission: Admission<'_>,
    extension: Extension<'_>,
) {
    let player = extension.negotiated(&admission);
    let config = WebSocketConfig::default()
        .read_buffer_size(512)
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_OUTPUT + 256)
        .max_message_size(Some(MAX_INPUT))
        .max_frame_size(Some(MAX_INPUT));
    let mut ws = WebSocketStream::from_raw_socket(
        Timed {
            inner: stream,
            started: None,
            frame_timer: None,
            byte_budget: MAX_INPUT * 2,
            control_started: false,
            state,
            admission: &admission,
            write_deadline: None,
            watch_fence: None,
            command_fence: None,
            library_fence: None,
            resource_fence: None,
        },
        Role::Server,
        Some(config),
    )
    .await;
    let hello = serde_json::to_string(&Hello {
        kind: "hello",
        version: 1,
        engine_instance: &state.instance,
        connection_id: &URL_SAFE_NO_PAD.encode(admission.connection_id),
        binding: "direct_tls",
        max_in_flight: if player.is_some() { 4 } else { 1 },
    })
    .expect("fixed hello");
    if !send(
        &mut ws,
        state,
        &admission,
        hello,
        Instant::now() + SEND_TIME,
    )
    .await
    {
        return;
    }
    if let Some(player) = player {
        let orders = state.app.controllers().get(admission.controller);
        let flight = Flight::new(orders);
        // Boxed, so that other connections do not carry its size.
        Box::pin(serve_player(ws, state, &admission, player, flight, IDLE)).await;
        return;
    }
    let mut last = 0;
    let mut pending: Option<Pending<'_>> = None;
    let mut base = Base::new(state, &admission, IDLE);
    let mut per_second = 0;
    let mut second = Instant::now();
    loop {
        let idle_deadline = base.idle_deadline(false);
        let watch_deadline = base.watch_deadline();
        let request_deadline = pending.as_ref().map(|job| job.deadline);
        tokio::select! {
            biased;
            _=admission.invalidated()=>break,
            _=when_due(idle_deadline)=>break,
            _=when_due(watch_deadline)=>{
                if !base.end_late_watches(&mut ws).await {break;}
            }
            _=when_due(request_deadline)=>{
                let id=pending.take().expect("pending read").id;
                if !send(&mut ws,state,&admission,error(id,"deadline_exceeded"),Instant::now()+SEND_TIME).await {break;}
            }
            message=ws.next()=>{
                let now=Instant::now();
                if now-second>=Duration::from_secs(1) {second=now;per_second=0;}
                per_second+=1;
                if per_second>MAX_MESSAGES || admission.check(state).is_err() {break;}
                let code=match message {
                    Some(Ok(Message::Text(text)))=>{
                        let first=ws.get_mut().finish(); base.idle.activity(now);
                        match request(text.as_str(),first,&mut last,Extensions::of(&admission,false)) {
                            Err(code)=>code,
                            Ok(Frame::Cancel(id))=>{
                                if pending.as_ref().is_some_and(|r|r.id==id) {
                                    pending=None;
                                    if !send(&mut ws,state,&admission,error(id,"cancelled"),now+SEND_TIME).await {break;}
                                }
                                continue;
                            }
                            Ok(Frame::Request(new))=>{
                                if pending.is_some() {
                                    if !send(&mut ws,state,&admission,error(new.id,"rate_limited"),now+SEND_TIME).await {break;}
                                } else {
                                    pending=Some(base.start(new, now));
                                }
                                continue;
                            }
                            Ok(Frame::Ack(id, sequence))=>{
                                if !base.acknowledge(&mut ws, id, sequence, now).await {break;}
                                continue;
                            }
                            Ok(Frame::Close(id))=>{
                                base.close_watch(id);
                                continue;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_)))=>{
                        if ws.get_ref().control_started {ws.get_mut().finish();}
                        let deadline = ws.get_ref().started.map_or(now+SEND_TIME, |first| (first+FRAME_TIME).min(now+SEND_TIME));
                        if !flush_now(&mut ws, deadline).await {break;}
                        continue;
                    }
                    Some(Ok(Message::Close(_)))=>{let _=time::timeout(SEND_TIME,ws.flush()).await; break;}
                    Some(Ok(_))=>CloseCode::Protocol,
                    Some(Err(tungstenite::Error::Capacity(_)))=>CloseCode::Size,
                    Some(Err(tungstenite::Error::Utf8(_)))=>CloseCode::Invalid,
                    Some(Err(tungstenite::Error::Protocol(_)))=>CloseCode::Protocol,
                    _=>break,
                };
                let _=time::timeout(SEND_TIME,ws.send(Message::Close(Some(CloseFrame{code,reason:"".into()})))).await;
                break;
            }
            ready=async {
                let Some(job)=pending.as_mut() else {return std::future::pending().await};
                job.work.as_mut().await
            }=>{
                let request=pending.take().expect("pending read");
                if !base.finish(&mut ws, request.id, request.deadline, ready).await {break;}
            }
            index=watch_changed(&base.watches)=>{
                if !base.watch_event(&mut ws, index).await {break;}
            }
        }
    }
}

/// The base operations of one connection, and what they keep. Both loops use it.
/// `false` ends the connection.
struct Base<'a> {
    state: &'a State,
    admission: &'a Admission<'a>,
    locators: ws_library::Locators,
    watches: [Option<ActiveWatch>; 2],
    idle: IdleLimit,
}

impl<'a> Base<'a> {
    fn new(state: &'a State, admission: &'a Admission<'a>, idle: Duration) -> Self {
        Self {
            state,
            admission,
            locators: ws_library::Locators::default(),
            watches: [None, None],
            idle: IdleLimit::new(Instant::now(), idle),
        }
    }

    /// A watch of either kind may be quiet for as long as nothing changes.
    fn idle_deadline(&mut self, player_watch: bool) -> Option<Instant> {
        let watching = player_watch || self.watches.iter().any(Option::is_some);
        self.idle.deadline(watching, Instant::now())
    }

    fn watch_deadline(&self) -> Option<Instant> {
        self.watches.iter().flatten().filter_map(|w| w.due).min()
    }

    async fn end_late_watches<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        ws: &mut WebSocketStream<Timed<'_, S>>,
    ) -> bool {
        let now = Instant::now();
        for slot in &mut self.watches {
            let late = |watch: &mut ActiveWatch| watch.due.is_some_and(|due| due <= now);
            if let Some(watch) = slot.take_if(late) {
                let message = watch.end("resync_required");
                if !send(ws, self.state, self.admission, message, now + SEND_TIME).await {
                    return false;
                }
            }
        }
        true
    }

    fn start(&mut self, new: Request, now: Instant) -> Pending<'a> {
        let (state, admission) = (self.state, self.admission);
        let locator = match &new.operation {
            Ok(AppOperation::Detail(id) | AppOperation::Library(Browse::Children(id, _))) => {
                self.locators.get(id, now)
            }
            _ => None,
        };
        let mut new = new;
        if let Some((_, expires)) = &locator {
            new.deadline = new.deadline.min(*expires);
        }
        // The provider proof and successful write/flush share
        // this absolute deadline; dispatch cannot restart it.
        if matches!(&new.operation, Ok(AppOperation::Detail(_)))
            || (matches!(
                &new.operation,
                Ok(AppOperation::Library(Browse::Children(_, _)))
            ) && locator.as_ref().is_some_and(|(loc, _)| loc.is_podcast()))
        {
            new.deadline = detail_deadline(new.deadline, now);
        }
        Pending {
            id: new.id,
            deadline: new.deadline,
            work: Box::pin(execute(state, admission, new, locator)),
        }
    }

    async fn acknowledge<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        ws: &mut WebSocketStream<Timed<'_, S>>,
        id: [u8; 16],
        sequence: u32,
        now: Instant,
    ) -> bool {
        let named = |slot: &&mut Option<ActiveWatch>| slot.as_ref().is_some_and(|w| w.id == id);
        let Some(slot) = self.watches.iter_mut().find(named) else {
            return true;
        };
        let watch = slot.as_mut().expect("matched live watch");
        if sequence > watch.sequence {
            let message = watch.end("resync_required");
            *slot = None;
            return send(ws, self.state, self.admission, message, now + SEND_TIME).await;
        }
        if sequence == watch.sequence {
            watch.due = None;
        }
        true
    }

    fn close_watch(&mut self, id: [u8; 16]) {
        for slot in &mut self.watches {
            drop(slot.take_if(|watch| watch.id == id));
        }
    }

    /// `ready` is what `execute` gave for this request.
    async fn finish<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        ws: &mut WebSocketStream<Timed<'_, S>>,
        id: u32,
        deadline: Instant,
        ready: Option<Ready>,
    ) -> bool {
        let (state, admission) = (self.state, self.admission);
        if admission.check(state).is_err() {
            return false;
        }
        let now = Instant::now();
        let mut registered = None;
        let result = if now >= deadline {
            error(id, "deadline_exceeded")
        } else {
            match ready {
                None => return false,
                Some(Ready::Reply(reply)) => reply,
                Some(Ready::LocalWave(metadata)) => {
                    let body = serde_json::to_value(metadata).expect("fixed WAV metadata");
                    let reply = serde_json::to_string(&Reply::Result { id, body })
                        .expect("bounded WAV metadata");
                    ws.get_mut().resource_fence = Some(Resource::LocalWave);
                    if !send(
                        ws,
                        state,
                        admission,
                        reply,
                        release_deadline(deadline, Instant::now()),
                    )
                    .await
                    {
                        return false;
                    }
                    ws.get_mut().resource_fence = None;
                    return true;
                }
                Some(Ready::Library(reply, staged, account)) => {
                    // Staged locators are not searchable while the result is
                    // flushing. A failed release closes the connection.
                    ws.get_mut().library_fence = Some(account);
                    if !send(
                        ws,
                        state,
                        admission,
                        reply,
                        release_deadline(deadline, Instant::now()),
                    )
                    .await
                    {
                        return false;
                    }
                    ws.get_mut().library_fence = None;
                    if admission
                        .authorized(state, |user| library::check_account(state, user, account))
                        .is_err()
                    {
                        return false;
                    }
                    self.locators.publish(staged, Instant::now());
                    return true;
                }
                Some(Ready::Command(body)) => {
                    match admission.authorized(state, |user| {
                        super::sessions::app_command(
                            state,
                            user,
                            admission.controller,
                            admission.connection_id,
                            deadline.into_std(),
                            body,
                        )
                    }) {
                        Ok(receipt) => {
                            let result = serde_json::to_string(&Reply::Result {
                                id,
                                body: receipt.body,
                            })
                            .expect("bounded receipt");
                            ws.get_mut().command_fence = Some(receipt.fence);
                            // Commit already won. Never emit a timeout or rejection now.
                            if !send(
                                ws,
                                state,
                                admission,
                                result,
                                deadline.min(Instant::now() + SEND_TIME),
                            )
                            .await
                            {
                                return false;
                            }
                            ws.get_mut().command_fence = None;
                            return true;
                        }
                        Err(Problem::Unauthenticated) => return false,
                        Err(problem) => command_rejection(id, problem),
                    }
                }
                Some(Ready::Watch(scope)) => {
                    let index = scope.slot();
                    if self.watches[index].is_some() {
                        error(id, "rate_limited")
                    } else {
                        match ActiveWatch::register(state, admission, scope) {
                            Ok((watch, snapshot)) => {
                                let body = json!({"watchId":watch.encode_id(),"sequence":0,"snapshot":snapshot});
                                registered = Some((index, watch));
                                serde_json::to_string(&Reply::Result { id, body })
                                    .expect("bounded snapshot")
                            }
                            Err(Problem::NotFound) => error(id, "not_found"),
                            Err(Problem::RateLimited) => error(id, "rate_limited"),
                            Err(Problem::Unavailable) => error(id, "unavailable"),
                            Err(Problem::CapabilityUnsupported) => {
                                error(id, "capability_unsupported")
                            }
                            Err(_) => return false,
                        }
                    }
                }
            }
        };
        let now = Instant::now();
        if now >= deadline {
            if !send(
                ws,
                state,
                admission,
                error(id, "deadline_exceeded"),
                now + SEND_TIME,
            )
            .await
            {
                return false;
            }
        } else if let Some((index, mut watch)) = registered {
            ws.get_mut().watch_fence = Some(watch.subscription.release_fence());
            if !send(ws, state, admission, result, deadline.min(now + SEND_TIME)).await {
                return false;
            }
            ws.get_mut().watch_fence = None;
            watch.place.start();
            watch.last_release = Instant::now();
            watch.due = Some(watch.last_release + ACK_TIME);
            self.watches[index] = Some(watch);
        } else if !send(ws, state, admission, result, deadline.min(now + SEND_TIME)).await {
            return false;
        }
        true
    }

    async fn watch_event<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        ws: &mut WebSocketStream<Timed<'_, S>>,
        index: usize,
    ) -> bool {
        let (state, admission) = (self.state, self.admission);
        let watch = self.watches[index].as_mut().expect("changed watch");
        let snapshot = admission.authorized(state, |user| {
            watch
                .subscription
                .capture(state, user, admission.controller)
        });
        let snapshot = match snapshot {
            Ok(snapshot) => snapshot,
            Err(Problem::NotFound) => {
                let message = watch.end("not_found");
                self.watches[index] = None;
                if !send(ws, state, admission, message, Instant::now() + SEND_TIME).await {
                    return false;
                }
                return true;
            }
            Err(_) => return false,
        };
        let digest = snapshot_digest(&snapshot);
        if digest == watch.digest {
            return true;
        }
        let Some(sequence) = watch.sequence.checked_add(1) else {
            let message = watch.end("resync_required");
            self.watches[index] = None;
            if !send(ws, state, admission, message, Instant::now() + SEND_TIME).await {
                return false;
            }
            return true;
        };
        let message=json!({"type":"watchEvent","watchId":watch.encode_id(),"sequence":sequence,"snapshot":snapshot}).to_string();
        ws.get_mut().watch_fence = Some(watch.subscription.release_fence());
        if !send(ws, state, admission, message, Instant::now() + SEND_TIME).await {
            return false;
        }
        ws.get_mut().watch_fence = None;
        watch.sequence = sequence;
        watch.digest = digest;
        watch.last_release = Instant::now();
        watch.due = Some(watch.last_release + ACK_TIME);
        true
    }
}

/// How a player connection ends.
enum End {
    /// The authority, the peer or the transport is gone.
    Silent,
    /// The peer closed. The codec has its answer ready.
    Answer,
    Close(CloseCode),
}

/// `Err` ends the connection.
type Open = Result<(), End>;
type PlayerJob<'a> = Job<'a, Option<Ready>>;
type PlayerFlight<'a> = Flight<'a, Option<Ready>>;

/// What the player may be given.
enum Command {
    Control(Control),
    Play(Box<dyn flight::Prepared>),
}

enum HandedOver {
    Taken(flight::Answer),
    /// An earlier `stop` has no answer yet.
    Waits,
    Failed(&'static str),
    Ended,
}

async fn serve_player<'a, S: AsyncRead + AsyncWrite + Unpin>(
    mut ws: WebSocketStream<Timed<'a, S>>,
    state: &'a State,
    admission: &'a Admission<'a>,
    player: Option<&'a dyn flight::Player>,
    flight: PlayerFlight<'a>,
    idle: Duration,
) {
    // Drops every request before the last write, which may wait.
    let end = PlayerSocket {
        ws: &mut ws,
        state,
        admission,
        player,
        flight,
        base: Base::new(state, admission, idle),
        pages: None,
        watch: None,
        browses: (Instant::now(), 0),
        life: Life::default(),
    }
    .run()
    .await;
    let _ = match end {
        End::Silent => return,
        End::Answer => time::timeout(SEND_TIME, ws.flush()).await,
        End::Close(code) => {
            let reason = "".into();
            let close = Message::Close(Some(CloseFrame { code, reason }));
            time::timeout(SEND_TIME, ws.send(close)).await
        }
    };
}

/// The loop of a connection with the player extension. It starts no task: a call
/// that outlives it belongs to the player, and keeps only the controller's
/// `Orders` and its own memory.
struct PlayerSocket<'s, 'a, S> {
    ws: &'s mut WebSocketStream<Timed<'a, S>>,
    state: &'a State,
    admission: &'a Admission<'a>,
    player: Option<&'a dyn flight::Player>,
    flight: PlayerFlight<'a>,
    base: Base<'a>,
    /// The list whose pages the client can still ask for.
    pages: Option<Pages>,
    watch: Option<Watch>,
    /// How many browse requests came since this second began.
    browses: (Instant, u32),
    life: Life,
}

impl<'a, S: AsyncRead + AsyncWrite + Unpin> PlayerSocket<'_, 'a, S> {
    async fn run(mut self) -> End {
        let orders = std::sync::Arc::clone(self.flight.orders());
        let mut last = 0;
        let mut per_second = 0;
        let mut second = Instant::now();
        loop {
            let idle = self.base.idle_deadline(self.watch.is_some());
            let watch_due = self.base.watch_deadline();
            let player_watch_due = self.watch.as_ref().and_then(|watch| watch.due);
            let due = self.flight.due();
            let pages_end = self.pages.as_ref().map(Pages::until);
            let stop_waits = self.flight.stop_waits();
            let (asked, life_due) = (self.life.asked, self.life.due);
            let open = tokio::select! {
                biased;
                () = self.admission.invalidated() => Err(End::Silent),
                () = when_due(idle) => Err(End::Silent),
                () = when_due(watch_due) => {
                    or_end(self.base.end_late_watches(self.ws).await)
                }
                () = when_due(player_watch_due) => self.end_watch("resync_required").await,
                () = when_due(due) => self.expire().await,
                () = when_due(pages_end) => {
                    self.pages = None;
                    Ok(())
                }
                () = orders.stop_answered(), if stop_waits => self.hand_over_stops().await,
                message = self.ws.next() => {
                    let now = Instant::now();
                    if now - second >= Duration::from_secs(1) {
                        second = now;
                        per_second = 0;
                    }
                    per_second += 1;
                    if per_second > MAX_MESSAGES || self.admission.check(self.state).is_err() {
                        return End::Silent;
                    }
                    if matches!(message, Some(Ok(_))) {
                        self.life.due = None;
                    }
                    self.message(message, &mut last, now).await
                }
                // After the messages, so that an answer that is there counts.
                () = when_due(life_due) => Err(End::Silent),
                () = Life::wanted(asked, self.admission) => self.ask_for_life().await,
                (job, done) = self.flight.done() => self.finish(job, done).await,
                index = watch_changed(&self.base.watches) => {
                    or_end(self.base.watch_event(self.ws, index).await)
                }
                () = player_changed(&mut self.watch) => self.player_event().await,
            };
            if let Err(end) = open {
                return end;
            }
        }
    }

    /// Something about the player. Its right is checked again with every write.
    async fn reply(&mut self, message: String) -> Open {
        self.reply_by(message, Instant::now() + SEND_TIME).await
    }

    async fn reply_by(&mut self, message: String, limit: Instant) -> Open {
        self.ws.get_mut().resource_fence = Some(Resource::Player);
        or_end(send(self.ws, self.state, self.admission, message, limit).await)?;
        self.ws.get_mut().resource_fence = None;
        Ok(())
    }

    /// Something that tells nothing about the player, also without its right.
    ///
    /// Like every write it never waits for the peer: a message that cannot be
    /// written at once ends the connection.
    async fn tell(&mut self, message: String) -> Open {
        let limit = Instant::now() + SEND_TIME;
        or_end(send(self.ws, self.state, self.admission, message, limit).await)
    }

    async fn fail(&mut self, id: u32, code: &'static str) -> Open {
        self.tell(error(id, code)).await
    }

    async fn ask_for_life(&mut self) -> Open {
        let now = Instant::now();
        self.life.asked = Some(now);
        self.life.due = Some(now + PROBE_TIME);
        let ping = Message::Ping(Vec::new().into());
        or_end(write_now(self.ws, ping, now + SEND_TIME).await)
    }

    async fn message(
        &mut self,
        message: Option<tungstenite::Result<Message>>,
        last: &mut u32,
        now: Instant,
    ) -> Open {
        let text = match message {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {
                if self.ws.get_ref().control_started {
                    self.ws.get_mut().finish();
                }
                let limit = now + SEND_TIME;
                let started = self.ws.get_ref().started;
                let limit = started.map_or(limit, |first| limit.min(first + FRAME_TIME));
                return or_end(flush_now(self.ws, limit).await);
            }
            Some(Ok(Message::Close(_))) => return Err(End::Answer),
            Some(Ok(_)) | Some(Err(tungstenite::Error::Protocol(_))) => {
                return Err(End::Close(CloseCode::Protocol))
            }
            Some(Err(tungstenite::Error::Capacity(_))) => return Err(End::Close(CloseCode::Size)),
            Some(Err(tungstenite::Error::Utf8(_))) => return Err(End::Close(CloseCode::Invalid)),
            _ => return Err(End::Silent),
        };
        let first = self.ws.get_mut().finish();
        self.base.idle.activity(now);
        let extensions = Extensions::of(self.admission, true);
        match request(text.as_str(), first, last, extensions).map_err(End::Close)? {
            Frame::Cancel(id) => {
                // Without effect once the player has the command.
                if self.flight.cancel(id) {
                    self.fail(id, "cancelled").await?;
                }
                Ok(())
            }
            Frame::Request(Request {
                id,
                deadline,
                operation: Ok(AppOperation::Player(operation)),
            }) => self.admit(id, deadline, operation).await,
            Frame::Request(Request {
                id,
                operation: Err(code),
                ..
            }) => self.fail(id, code).await,
            Frame::Request(request) => self.admit_base(request, now).await,
            Frame::Ack(id, sequence) if self.watch.as_ref().is_some_and(|w| w.id == id) => {
                self.acknowledge(sequence).await
            }
            Frame::Close(id) if self.watch.as_ref().is_some_and(|w| w.id == id) => {
                self.watch = None;
                Ok(())
            }
            Frame::Ack(id, sequence) => {
                or_end(self.base.acknowledge(self.ws, id, sequence, now).await)
            }
            Frame::Close(id) => {
                self.base.close_watch(id);
                Ok(())
            }
        }
    }

    /// An operation of the base protocol checks its own rights.
    async fn admit_base(&mut self, request: Request, now: Instant) -> Open {
        let Some(memory) = self.flight.admit_base(self.admission.only_player) else {
            return self.fail(request.id, "rate_limited").await;
        };
        let Pending { id, deadline, work } = self.base.start(request, now);
        let job = Job {
            id,
            deadline,
            number: 0,
            stage: Stage::Base(work),
            _memory: Some(memory),
        };
        self.flight.put(Place::Other, job);
        Ok(())
    }

    /// The body is valid. Then come the right, the permission and the limits.
    async fn admit(&mut self, id: u32, deadline: Instant, operation: flight::Operation) -> Open {
        use flight::Operation as Asked;
        let known = match operation {
            Asked::Control(Control::Volume(_)) => self.admission.volume,
            Asked::Control(Control::CancelPreparing) => self.admission.preparing,
            Asked::Control(Control::Repeat(_) | Control::Shuffle(_)) => self.admission.modes,
            _ => true,
        };
        if !known {
            // As if this version did not know it, so before any right.
            return self.fail(id, "invalid_request").await;
        }
        let needed = match operation {
            Asked::Play(_) | Asked::Control(_) => Operation::ControlLocalPlayer,
            Asked::Watch | Asked::Browse(_) | Asked::Page(..) => Operation::ReadLocalPlayer,
        };
        let allowed = self.admission.authorized(self.state, |user| {
            user.authorize(needed).map_err(Problem::from)
        });
        if matches!(allowed, Err(Problem::Unauthenticated)) {
            return Err(End::Silent);
        }
        // The same answer as without the right, whatever the permission.
        let Some(player) = self.player else {
            return self.fail(id, "not_found").await;
        };
        if let Err(problem) = allowed {
            return self.fail(id, problem_code(problem)).await;
        }
        if matches!(operation, Asked::Browse(_) | Asked::Page(..)) && self.browses_too_often() {
            // Before anything ends the held list, so its cursors stay valid.
            return self.fail(id, "rate_limited").await;
        }
        match operation {
            // It never waits, so it needs no place.
            Asked::Watch => self.admit_watch(id, deadline, player).await,
            Asked::Browse(folder) => self.admit_browse(id, deadline, player, folder).await,
            Asked::Page(folder, cursor) => self.next_page(id, deadline, folder, cursor).await,
            Asked::Play(entry) => self.admit_play(id, deadline, player, entry).await,
            Asked::Control(Control::Stop) => self.admit_stop(id, deadline).await,
            Asked::Control(control) => self.admit_control(id, deadline, control).await,
        }
    }

    fn browses_too_often(&mut self) -> bool {
        let now = Instant::now();
        let (since, count) = &mut self.browses;
        if now - *since >= Duration::from_secs(1) {
            (*since, *count) = (now, 0);
        }
        *count += 1;
        *count > MAX_BROWSES
    }

    /// A snapshot that is young enough to send, with its right checked in the same
    /// step. `None` if it is not `wanted`.
    fn look(
        &self,
        player: &dyn flight::Player,
        wanted: impl Fn(&Event, bool) -> bool,
    ) -> Result<Option<(Shown, Value)>, Problem> {
        // One is enough, unless this process was stopped just in between.
        for _ in 0..3 {
            let (mut snapshot, control) = self.admission.authorized(self.state, |user| {
                user.authorize(Operation::ReadLocalPlayer)?;
                let control = user.authorize(Operation::ControlLocalPlayer).is_ok();
                let mut snapshot = player.snapshot().ok_or(Problem::Unavailable)?;
                // So that a change of them is no event either.
                if !self.admission.volume {
                    snapshot.event.volume = None;
                }
                if !self.admission.tags {
                    snapshot.event.tags = None;
                }
                if !self.admission.modes {
                    snapshot.event.modes = None;
                }
                if !self.admission.preparing {
                    snapshot.event.preparing = None;
                }
                Ok((snapshot, control))
            })?;
            if !wanted(&snapshot.event, control) {
                return Ok(None);
            }
            if let Some(mut json) = snapshot.json(control, std::time::Instant::now()) {
                if self.admission.tags {
                    json["tags"] = snapshot.event.tags.as_ref().map(Tags::json).into();
                }
                if self.admission.preparing {
                    json["preparing"] = self.show_preparing(&snapshot.event)?;
                    if json["preparing"].is_null() {
                        // So that it is shown as soon as there is room for it.
                        snapshot.event.preparing = None;
                    }
                }
                return Ok(Some(((snapshot.event, control), json)));
            }
        }
        Err(Problem::Unavailable)
    }

    /// With an identifier that this controller can use for a play.
    fn show_preparing(&self, event: &Event) -> Result<Value, Problem> {
        let Some(preparing) = &event.preparing else {
            return Ok(Value::Null);
        };
        let mut entry = Some(preparing.entry.again());
        // What the table gives back is dropped after unlocking.
        let (ids, _discarded) = self.admission.authorized(self.state, |user| {
            user.authorize(Operation::ReadLocalPlayer)?;
            let entries = entry.take().into_iter().collect();
            let identifiers = self.state.app.identifiers();
            Ok(identifiers.issue(self.admission.controller, self.admission.revision, entries))
        })?;
        // Without room for an identifier, the rest of the snapshot is still true.
        let Some(id) = ids.ok().and_then(|ids| ids.first().copied()) else {
            return Ok(Value::Null);
        };
        Ok(json!({
            "id": id,
            "title": preparing.entry.title().unwrap_or_default(),
            "state": preparing.state,
            "percent": preparing.percent,
            "error": preparing.error,
        }))
    }

    async fn admit_watch(
        &mut self,
        id: u32,
        deadline: Instant,
        player: &dyn flight::Player,
    ) -> Open {
        if self.watch.is_some() {
            return self.fail(id, "rate_limited").await;
        }
        let Admission {
            controller,
            revision,
            ..
        } = *self.admission;
        let Some(place) = self.state.app.watches().open(controller, revision) else {
            return self.fail(id, "rate_limited").await;
        };
        let mut watch_id = [0; 16];
        if getrandom::fill(&mut watch_id).is_err() {
            return self.fail(id, "unavailable").await;
        }
        // Before the snapshot, so that no change falls between them.
        let Some(changes) = player.changes() else {
            return self.fail(id, "unavailable").await;
        };
        let (shown, snapshot) = match self.look(player, |_, _| true) {
            Ok(Some(seen)) => seen,
            Err(Problem::Unauthenticated) => return Err(End::Silent),
            Err(problem) => return self.fail(id, problem_code(problem)).await,
            Ok(None) => return self.fail(id, "unavailable").await,
        };
        let mut watch = Watch::new(watch_id, changes, shown, place);
        let body = json!({"watchId":watch.wire_id(),"sequence":0,"snapshot":snapshot});
        let reply = serde_json::to_string(&Reply::Result { id, body }).expect("bounded snapshot");
        let now = Instant::now();
        if now >= deadline {
            return self.fail(id, "deadline_exceeded").await;
        }
        self.reply_by(reply, release_deadline(deadline, now))
            .await?;
        watch.release(ACK_TIME);
        self.watch = Some(watch);
        Ok(())
    }

    /// The player has changed or gone, and the client may be told now.
    async fn player_event(&mut self) -> Open {
        let (Some(player), Some(mut watch)) = (self.player, self.watch.take()) else {
            return Ok(());
        };
        watch.look();
        let code = if watch.gone {
            "unavailable"
        } else {
            match self.look(player, |event, control| {
                (event, control) != (&watch.shown.0, watch.shown.1)
            }) {
                Ok(None) => {
                    self.watch = Some(watch);
                    return Ok(());
                }
                Ok(Some((shown, snapshot))) => {
                    if let Some(sequence) = watch.sequence.checked_add(1) {
                        let event = json!({
                            "type": "watchEvent",
                            "watchId": watch.wire_id(),
                            "sequence": sequence,
                            "snapshot": snapshot,
                        });
                        self.reply(event.to_string()).await?;
                        watch.sequence = sequence;
                        watch.shown = shown;
                        watch.release(ACK_TIME);
                        self.watch = Some(watch);
                        return Ok(());
                    }
                    "resync_required"
                }
                Err(Problem::Unauthenticated) => return Err(End::Silent),
                Err(Problem::NotFound) => "not_found",
                Err(_) => "unavailable",
            }
        };
        self.tell(watch.end(code)).await
    }

    /// The caller has found the watch that this is for.
    async fn acknowledge(&mut self, sequence: u32) -> Open {
        let Some(watch) = &mut self.watch else {
            return Ok(());
        };
        if sequence > watch.sequence {
            return self.end_watch("resync_required").await;
        }
        // An older one gives no permission to send more.
        if sequence == watch.sequence {
            watch.due = None;
        }
        Ok(())
    }

    async fn end_watch(&mut self, code: &'static str) -> Open {
        match self.watch.take() {
            Some(watch) => self.tell(watch.end(code)).await,
            None => Ok(()),
        }
    }

    fn resolve(&self, id: Identifier) -> Option<std::sync::Arc<PlayerEntry>> {
        let Admission {
            controller,
            revision,
            ..
        } = *self.admission;
        let identifiers = self.state.app.identifiers();
        identifiers.resolve(controller, revision, id)
    }

    async fn admit_browse(
        &mut self,
        id: u32,
        deadline: Instant,
        player: &dyn flight::Player,
        folder: Option<Identifier>,
    ) -> Open {
        if self.flight.browse_waits() {
            return self.fail(id, "rate_limited").await;
        }
        // Admitted, so the old cursors end now, also if this fails. The new list
        // needs the memory of the old one.
        self.pages = None;
        if Instant::now() >= deadline {
            return self.fail(id, "deadline_exceeded").await;
        }
        let number = self.flight.orders().number();
        let root;
        let known;
        let entry = match folder {
            None => {
                root = player.root();
                &root
            }
            Some(folder) => match self.resolve(folder) {
                Some(entry) => {
                    known = entry;
                    &*known
                }
                None => return self.fail(id, "not_found").await,
            },
        };
        let Some((call, memory)) = self.flight.call_storage(Slot::Browse, number) else {
            return self.fail(id, "rate_limited").await;
        };
        let job = Job {
            id,
            deadline,
            number,
            stage: Stage::Browsing(player.browse(entry, call)),
            _memory: Some(memory),
        };
        self.flight.put(Place::Browse, job);
        Ok(())
    }

    /// Needs neither storage nor more memory, so it is answered at once.
    async fn next_page(
        &mut self,
        id: u32,
        deadline: Instant,
        folder: Identifier,
        cursor: Identifier,
    ) -> Open {
        if !self.flight.is_free(Place::Browse) {
            return self.fail(id, "rate_limited").await;
        }
        let now = Instant::now();
        if now >= deadline {
            return self.fail(id, "deadline_exceeded").await;
        }
        let first = self
            .pages
            .as_ref()
            .and_then(|pages| pages.find(folder, cursor, now));
        match first {
            Some(first) => self.page(id, deadline, first).await,
            None => self.fail(id, "cursor_expired").await,
        }
    }

    /// Sends one page of the held list.
    async fn page(&mut self, id: u32, deadline: Instant, first: usize) -> Open {
        let (state, admission) = (self.state, self.admission);
        let Some(pages) = &mut self.pages else {
            return self.fail(id, "cursor_expired").await;
        };
        let mut entries = Some(pages.entries(first));
        // Nothing is issued after a revocation. What the table gives back, and
        // entries that were not issued, are dropped after unlocking.
        let issued = admission.authorized(state, |user| {
            user.authorize(Operation::ReadLocalPlayer)?;
            let entries = entries.take().expect("issued once");
            let identifiers = state.app.identifiers();
            Ok(identifiers.issue(admission.controller, admission.revision, entries))
        });
        let result = match issued {
            Ok((ids, _discarded)) => ids.ok().and_then(|ids| pages.result(id, first, &ids)),
            Err(Problem::Unauthenticated) => return Err(End::Silent),
            Err(problem) => return self.fail(id, problem_code(problem)).await,
        };
        if pages.is_only_one() {
            self.pages = None;
        }
        if Instant::now() >= deadline {
            return self.fail(id, "deadline_exceeded").await;
        }
        match result.filter(|result| result.len() <= MAX_RESULT_BODY) {
            Some(result) => self.reply(result).await,
            None => self.fail(id, "unavailable").await,
        }
    }

    async fn admit_stop(&mut self, id: u32, deadline: Instant) -> Open {
        // First, and not undone if the `stop` itself then fails.
        let number = self.flight.orders().stop();
        let dropped = self.flight.drop_play();
        let failure = if Instant::now() + flight::HANDOVER_TIME > deadline {
            Some("deadline_exceeded")
        } else if let Some(place) = self.flight.place_for_stop() {
            let job = Job {
                id,
                deadline,
                number,
                stage: Stage::Waiting,
                _memory: None,
            };
            self.flight.put(place, job);
            self.hand_over_stops().await?;
            None
        } else {
            Some("rate_limited")
        };
        // Only now, so that a peer that does not read cannot keep the `stop` back.
        if let Some(play) = dropped {
            self.fail(play, "cancelled").await?;
        }
        match failure {
            Some(code) => self.fail(id, code).await,
            None => Ok(()),
        }
    }

    /// Why a command other than `stop` cannot be admitted now.
    fn refuse_command(&self, deadline: Instant) -> Option<&'static str> {
        if Instant::now() + flight::HANDOVER_TIME > deadline {
            Some("deadline_exceeded")
        } else if self.flight.command_waits() {
            Some("rate_limited")
        } else {
            None
        }
    }

    async fn admit_control(&mut self, id: u32, deadline: Instant, control: Control) -> Open {
        if let Some(code) = self.refuse_command(deadline) {
            return self.fail(id, code).await;
        }
        let Some(memory) = self.flight.reserve_command() else {
            return self.fail(id, "rate_limited").await;
        };
        let number = self.flight.orders().number();
        let job = Job {
            id,
            deadline,
            number,
            stage: Stage::Waiting,
            _memory: Some(memory),
        };
        self.hand_over_command(job, Command::Control(control)).await
    }

    async fn admit_play(
        &mut self,
        id: u32,
        deadline: Instant,
        player: &dyn flight::Player,
        entry: Identifier,
    ) -> Open {
        if let Some(code) = self.refuse_command(deadline) {
            return self.fail(id, code).await;
        }
        let Some(entry) = self.resolve(entry) else {
            return self.outcome(id, Outcome::Rejected("not_found")).await;
        };
        let number = self.flight.orders().number();
        let Some((call, memory)) = self.flight.call_storage(Slot::Play, number) else {
            return self.fail(id, "rate_limited").await;
        };
        let job = Job {
            id,
            deadline,
            number,
            stage: Stage::Preparing(player.prepare(&entry, call, self.admission.preparing)),
            _memory: Some(memory),
        };
        self.flight.put(Place::Command, job);
        Ok(())
    }

    /// The last check and the handover are one step under the authority lock, so
    /// nothing reaches the player after a revocation or a newer `stop`. Whatever
    /// is refused comes back out and is dropped without a lock.
    fn hand_over(
        &self,
        slot: Slot,
        number: u64,
        deadline: Instant,
        command: Command,
    ) -> HandedOver {
        enum Step {
            Given(flight::Handover, Option<flight::Call>),
            Late,
            Denied(Denied),
        }
        let Some(player) = self.player else {
            return HandedOver::Failed("not_found");
        };
        let mut command = Some(command);
        let step = self.admission.authorized_at(self.state, |user, now| {
            user.authorize(Operation::ControlLocalPlayer)?;
            if now.monotonic + flight::HANDOVER_TIME > deadline.into_std() {
                return Ok(Step::Late);
            }
            let call = match self.flight.orders().open(slot, number) {
                Ok(held) => held.into(),
                Err(denied) => return Ok(Step::Denied(denied)),
            };
            let (given, kept) = match command.take().expect("handed over once") {
                Command::Control(control) => (player.hand_over(control, call), None),
                Command::Play(prepared) => prepared.play(call),
            };
            Ok(Step::Given(given, kept))
        });
        match step {
            Ok(Step::Given(Ok(answer), _kept)) => HandedOver::Taken(answer),
            Ok(Step::Given(Err((reason, _call)), _kept)) => HandedOver::Failed(reason.code()),
            Ok(Step::Denied(Denied::Busy)) if slot == Slot::Stop => HandedOver::Waits,
            Ok(Step::Denied(Denied::Busy)) => HandedOver::Failed("rate_limited"),
            Ok(Step::Denied(Denied::Stopped)) => HandedOver::Failed("cancelled"),
            Ok(Step::Late) => HandedOver::Failed("deadline_exceeded"),
            Err(Problem::Unauthenticated) => HandedOver::Ended,
            Err(problem) => HandedOver::Failed(problem_code(problem)),
        }
    }

    async fn hand_over_command(&mut self, mut job: PlayerJob<'a>, command: Command) -> Open {
        match self.hand_over(Slot::Command, job.number, job.deadline, command) {
            HandedOver::Taken(answer) => {
                job.stage = Stage::Handed(answer);
                self.flight.put(Place::Command, job);
                Ok(())
            }
            HandedOver::Failed(code) => self.fail(job.id, code).await,
            HandedOver::Waits | HandedOver::Ended => Err(End::Silent),
        }
    }

    /// In the order in which they came. At most one is with the player, so this
    /// ends after two steps.
    async fn hand_over_stops(&mut self) -> Open {
        while let Some((place, mut job)) = self.flight.take_stop() {
            let stop = Command::Control(Control::Stop);
            match self.hand_over(Slot::Stop, job.number, job.deadline, stop) {
                HandedOver::Taken(answer) => {
                    job.stage = Stage::Handed(answer);
                    self.flight.put(place, job);
                }
                HandedOver::Waits => {
                    self.flight.put(place, job);
                    break;
                }
                HandedOver::Failed(code) => self.fail(job.id, code).await?,
                HandedOver::Ended => return Err(End::Silent),
            }
        }
        Ok(())
    }

    async fn expire(&mut self) -> Open {
        match self.flight.expire(Instant::now()).await {
            Some((id, Some(outcome))) => self.outcome(id, outcome).await,
            Some((id, None)) => self.fail(id, "deadline_exceeded").await,
            None => Ok(()),
        }
    }

    async fn finish(&mut self, job: PlayerJob<'a>, done: Done<Option<Ready>>) -> Open {
        match done {
            Done::Base(ready) => {
                or_end(self.base.finish(self.ws, job.id, job.deadline, ready).await)
            }
            Done::Listed(result) => {
                let now = Instant::now();
                if now >= job.deadline {
                    return self.fail(job.id, "deadline_exceeded").await;
                }
                match result {
                    Ok(list) => {
                        self.pages = Pages::new(list, job._memory, now);
                        if self.pages.is_none() {
                            return self.fail(job.id, "unavailable").await;
                        }
                        self.page(job.id, job.deadline, 0).await
                    }
                    Err(code) => self.fail(job.id, code).await,
                }
            }
            Done::Prepared(Err(Refusal::Error(code))) => self.fail(job.id, code).await,
            Done::Prepared(Err(Refusal::Rejected(reason))) => {
                self.outcome(job.id, Outcome::Rejected(reason)).await
            }
            Done::Prepared(Ok(prepared)) => {
                self.hand_over_command(job, Command::Play(prepared)).await
            }
            Done::Answered(outcome) => self.outcome(job.id, outcome).await,
        }
    }

    /// Also after the deadline, because every command gets one final reply.
    async fn outcome(&mut self, id: u32, outcome: Outcome) -> Open {
        let body = match outcome {
            Outcome::Accepted => json!({"outcome":"accepted"}),
            Outcome::Rejected(reason) => json!({"outcome":"rejected","reason":reason}),
            Outcome::Unknown => json!({"outcome":"unknown"}),
        };
        let reply = serde_json::to_string(&Reply::Result { id, body }).expect("fixed outcome");
        self.reply(reply).await
    }
}

async fn player_changed(watch: &mut Option<Watch>) {
    match watch {
        Some(watch) => watch.ready().await,
        None => std::future::pending().await,
    }
}

fn or_end(open: bool) -> Open {
    if open {
        Ok(())
    } else {
        Err(End::Silent)
    }
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<Timed<'_, S>>,
    state: &State,
    admission: &Admission<'_>,
    message: String,
    deadline: Instant,
) -> bool {
    if message.len() > MAX_OUTPUT || Instant::now() >= deadline || admission.check(state).is_err() {
        return false;
    }
    write_now(ws, Message::Text(message.into()), deadline).await
}

async fn write_now<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<Timed<'_, S>>,
    message: Message,
    deadline: Instant,
) -> bool {
    // Recheck before releasing a payload. Once bytes have entered the transport
    // they cannot be recalled; revocation aborts any still-pending write.
    ws.get_mut().write_deadline = Some(deadline);
    // Never retain a protected reply behind transport backpressure. A ready
    // write is ordered after the biased receive branch; if it would block,
    // close instead of letting a queued result race a subsequently read cancel.
    let mut write = std::pin::pin!(ws.send(message));
    let sent = std::future::poll_fn(|cx| {
        use std::future::Future;
        Poll::Ready(matches!(write.as_mut().poll(cx), Poll::Ready(Ok(()))))
    })
    .await;
    ws.get_mut().write_deadline = None;
    sent
}

async fn flush_now<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<Timed<'_, S>>,
    deadline: Instant,
) -> bool {
    ws.get_mut().write_deadline = Some(deadline);
    let mut flush = std::pin::pin!(ws.flush());
    let sent = std::future::poll_fn(|cx| {
        Poll::Ready(matches!(flush.as_mut().poll(cx), Poll::Ready(Ok(()))))
    })
    .await;
    ws.get_mut().write_deadline = None;
    sent
}
