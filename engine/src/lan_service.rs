//! Explicit, TLS-only v1 local control listener. It owns no playback state.
//!
//! The process owner supplies a dedicated listening socket, a provisioned TLS
//! keypair, and the canonical origin. Only the caller receives the administration
//! handle. Authenticate the operator and out-of-band handoff before calling it.

mod accept;
#[cfg(target_os = "linux")]
mod browser;
mod home;
#[cfg(all(test, target_os = "linux"))]
mod home_tests;
mod http;
mod identity;
mod keepalive;
mod library;
#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "the operations of the owner's page use the rest")]
pub(crate) mod networks;
#[cfg(target_os = "linux")]
mod pairing;
mod places;
#[cfg(all(test, target_os = "linux"))]
mod places_tests;
mod plain_http;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // The player needs Linux.
mod player;
mod sessions;
mod ws;
mod ws_library;

#[cfg(target_os = "linux")]
use self::home::{By, Refused};
use self::{
    accept::{Accept, Admissions, Failure},
    http::Problem,
    identity::Identity,
};
use crate::lan::{
    AccessError, AccessList, Authenticated, Authorized, ClockSample, ControllerId, GrantId,
    LanAuthority, Operation, PairingError, Permission,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
pub(crate) use identity::is_web_name;
pub use identity::WebName;
pub use library::{LibraryAccount, LibraryAdapter, LibraryCatalog};
#[cfg(target_os = "linux")]
pub(crate) use pairing::Everywhere;
#[cfg(target_os = "linux")]
pub use pairing::{
    PairingHealth, PairingRevocation, PairingShutdownError, PairingStartError, RevocationSave,
    ShutdownSaveError,
};
pub use plain_http::{Challenge, PlainHttp};
#[cfg(target_os = "linux")]
pub use player::remote::PlayerLink;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::Serialize;
pub use sessions::SessionCatalog;
pub(crate) use sessions::SourceRef;
use std::{
    io,
    net::{SocketAddr, TcpListener},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    task::{Context, Poll},
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{oneshot, watch, Notify},
    task::JoinSet,
    time::{self, Instant},
};
use tokio_rustls::TlsAcceptor;
use zeroize::Zeroizing;

/// For the handshake and the first request together, from the turn of this connection on.
/// App sockets can stay for days.
const CONNECTION_DEADLINE: Duration = Duration::from_secs(5);
/// Added to that for the answer to a whole pairing request, however late that came.
const ANSWER_TIME: Duration = Duration::from_secs(5);
/// How long a connection may wait for its turn.
const TURN_WAIT: Duration = Duration::from_secs(5);
/// Every connection that can be in use, and some that were ended and still have to close.
/// So a flood cannot pile those up faster than they go.
const MAX_TASKS: usize = ws::MAX_SOCKETS + places::ALL + 32;
/// How long an open connection may be without its network before it ends.
const AWAY: Duration = Duration::from_secs(30);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(1);
/// How often an open connection counts as a use of its pairing. Requests count by
/// themselves, so this is only for a client that watches and says nothing.
const USE_INTERVAL: Duration = Duration::from_secs(60 * 60);
const _: () = assert!(
    USE_INTERVAL.as_secs() * 24 <= crate::lan::USE_UNSAVED_SECS,
    "an open connection must count on every day"
);

/// Check a staged public listener identity without binding, a wall-clock check,
/// or private-key access. The active service independently validates all live
/// conditions; this does not authenticate a caller or prove key possession.
#[cfg(target_os = "linux")]
pub fn validate_public_identity(
    address: SocketAddr,
    origin: &str,
    leaf: &[u8],
    expected_pin: &str,
) -> io::Result<()> {
    let identity = Identity::public(address, origin, &CertificateDer::from(leaf))?;
    if identity.pin != expected_pin {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

// v1 interoperates with classical TLS implementations. Ring already serves the
// URL input policy; do not pull in a second crypto backend for the listener.
#[allow(deprecated, reason = "classical TLS 1.2 and 1.3 per the v1 contract")]
fn tls_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[cfg(test)]
pub(crate) fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    tls_provider()
}

/// Owns the listener and the process-local authority. Not a cloneable or remotely
/// callable administration capability. Drop closes the listener and joins its
/// control thread, including cancellation of all outstanding connections.
#[must_use]
pub struct LocalService {
    address: SocketAddr,
    state: Arc<State>,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<io::Result<()>>>,
    terminal: watch::Receiver<()>,
    owner_release: Arc<Mutex<bool>>,
    #[cfg(target_os = "linux")]
    pairing_keeper: Option<pairing::Keeper>,
}

// Owners share the service between threads.
const _: () = {
    const fn shared<T: Send + Sync>() {}
    shared::<LocalService>();
};

/// Closed technical projection of one independently verified immutable PCM16
/// WAV. This type validates only the scalar bounds, not descriptor provenance.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalWaveMetadata {
    channels: u16,
    sample_rate_hz: u32,
    frame_count: u64,
}

impl LocalWaveMetadata {
    pub fn new(channels: u16, sample_rate_hz: u32, frame_count: u64) -> Option<Self> {
        if !(1..=2).contains(&channels) || !(1..=192_000).contains(&sample_rate_hz) {
            return None;
        }
        let max_frames = (128 * 1024 * 1024) / (2 * u64::from(channels));
        (1..=max_frames).contains(&frame_count).then_some(Self {
            channels,
            sample_rate_hz,
            frame_count,
        })
    }
}

#[test]
fn local_wave_projection_has_only_bounded_pcm_metadata() {
    let stereo_limit = 128 * 1024 * 1024 / 4;
    let metadata = LocalWaveMetadata::new(2, 192_000, stereo_limit).unwrap();
    assert_eq!(
        serde_json::to_value(metadata).unwrap(),
        serde_json::json!({"channels": 2, "sampleRateHz": 192_000, "frameCount": stereo_limit})
    );
    assert!(LocalWaveMetadata::new(2, 192_000, stereo_limit + 1).is_none());
    assert!(LocalWaveMetadata::new(1, 1, stereo_limit * 2).is_some());
    assert!(LocalWaveMetadata::new(1, 0, 1).is_none());
    assert!(LocalWaveMetadata::new(1, 192_001, 1).is_none());
    assert!(LocalWaveMetadata::new(1, 48_000, 0).is_none());
    assert!(LocalWaveMetadata::new(0, 48_000, 1).is_none());
    assert!(LocalWaveMetadata::new(3, 48_000, 1).is_none());
}

/// Elsewhere, the service listens on one address and lets in everybody who reaches it.
#[cfg(not(target_os = "linux"))]
#[derive(Clone, Copy)]
enum By {
    Itself,
}

#[cfg(not(target_os = "linux"))]
struct Refused;

struct State {
    identity: Identity,
    instance: String,
    authority: Mutex<LanAuthority>,
    output_wake: Arc<Notify>,
    sessions: Option<Mutex<sessions::Sessions>>,
    app: ws::Registry,
    library: Option<library::Library>,
    local_wave: Option<([u8; 16], LocalWaveMetadata)>,
    /// Decides alone whether a connection can negotiate the player extension.
    local_player: ws::LocalPlayer,
    /// Set if player controllers are stored. Otherwise all state is in memory.
    #[cfg(target_os = "linux")]
    pairings: Option<pairing::Pairings>,
    /// Decides who is at home. `None` if the service listens on one private address: then
    /// whoever reaches that is served.
    #[cfg(target_os = "linux")]
    cards: Option<watch::Receiver<crate::cards::Cards>>,
    /// The networks that the owner lets in too.
    #[cfg(target_os = "linux")]
    added: watch::Sender<Vec<home::Network>>,
    #[cfg(target_os = "linux")]
    refused: Mutex<networks::RefusedSenders>,
    /// Every connection that was let in, with the sender and the address that it came to.
    #[cfg(target_os = "linux")]
    open: Mutex<std::collections::HashMap<places::Id, (SocketAddr, SocketAddr)>>,
    /// `USE_INTERVAL`, or less in a test.
    use_interval: Duration,
    /// Tests set this to end the worker with an error.
    #[cfg(test)]
    fails: std::sync::atomic::AtomicBool,
    /// Tests set this to make the next connection panic with the pairings locked.
    #[cfg(test)]
    breaks: std::sync::atomic::AtomicBool,
}

impl State {
    fn new(
        identity: Identity,
        catalog: Option<SessionCatalog>,
        library: Option<LibraryCatalog>,
        local_wave: Option<LocalWaveMetadata>,
    ) -> io::Result<Arc<Self>> {
        let mut instance = [0; 16];
        getrandom::fill(&mut instance)
            .map_err(|_| io::Error::other("local entropy unavailable"))?;
        let authority = identity
            .now()
            .and_then(LanAuthority::start)
            .map_err(|_| io::Error::other("local authority initialization failed"))?;
        // Player controllers need stored pairings, so there is no player here.
        let player = ws::LocalPlayer::none();
        Self::with_authority(
            identity, instance, authority, catalog, library, local_wave, player,
        )
        .map(Arc::new)
    }

    fn with_authority(
        identity: Identity,
        instance: [u8; 16],
        mut authority: LanAuthority,
        catalog: Option<SessionCatalog>,
        library: Option<LibraryCatalog>,
        local_wave: Option<LocalWaveMetadata>,
        local_player: ws::LocalPlayer,
    ) -> io::Result<Self> {
        let output_wake = Arc::new(Notify::new());
        authority.set_output_notify(Arc::clone(&output_wake));
        Ok(Self {
            identity,
            instance: URL_SAFE_NO_PAD.encode(instance),
            sessions: catalog
                .map(|catalog| sessions::Sessions::new(catalog, instance).map(Mutex::new))
                .transpose()?,
            library: library.map(LibraryCatalog::into_inner),
            local_wave: local_wave.map(|metadata| (instance, metadata)),
            app: local_player.registry(),
            local_player,
            authority: Mutex::new(authority),
            output_wake,
            #[cfg(target_os = "linux")]
            pairings: None,
            #[cfg(target_os = "linux")]
            cards: None,
            #[cfg(target_os = "linux")]
            added: watch::Sender::default(),
            #[cfg(target_os = "linux")]
            refused: Mutex::default(),
            #[cfg(target_os = "linux")]
            open: Mutex::default(),
            use_interval: USE_INTERVAL,
            #[cfg(test)]
            fails: false.into(),
            #[cfg(test)]
            breaks: false.into(),
        })
    }

    /// Same authority, identity and sessions, without a listener or its
    /// independent maintenance racing the fixture's scripted packet boundary.
    #[cfg(all(test, target_os = "linux"))]
    fn seek_fixture(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        catalog: SessionCatalog,
    ) -> io::Result<Arc<Self>> {
        let key = Zeroizing::new(key);
        let (identity, _tls) = Identity::configure(address, origin, leaf, &key)?;
        Self::new(identity, Some(catalog), None, None)
    }

    fn places(&self) -> MutexGuard<'_, places::Places> {
        self.app.places()
    }

    /// Whether the sender may begin a handshake.
    #[cfg(target_os = "linux")]
    fn admits(&self, peer: SocketAddr, own: SocketAddr) -> bool {
        self.judge(peer, own).is_ok()
    }

    #[cfg(target_os = "linux")]
    fn judge(&self, peer: SocketAddr, own: SocketAddr) -> Result<By, Refused> {
        self.judge_by(&self.added.borrow(), peer, own)
    }

    #[cfg(target_os = "linux")]
    fn judge_by(
        &self,
        added: &[home::Network],
        peer: SocketAddr,
        own: SocketAddr,
    ) -> Result<By, Refused> {
        let Some(cards) = &self.cards else {
            return Ok(By::Itself);
        };
        home::admit(&cards.borrow(), added, peer, own)
    }

    #[cfg(not(target_os = "linux"))]
    fn judge(&self, _: SocketAddr, _: SocketAddr) -> Result<By, Refused> {
        Ok(By::Itself)
    }

    /// For the owner, who may miss a network.
    #[cfg(target_os = "linux")]
    fn note_refused(&self, peer: SocketAddr, why: Refused) {
        // Not while nobody knows who is at home.
        if why == Refused::Unknown {
            return;
        }
        let Ok(now) = ClockSample::now() else { return };
        let mut refused = self
            .refused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        refused.note(peer.ip(), now.unix_seconds);
    }

    #[cfg(not(target_os = "linux"))]
    fn note_refused(&self, _: SocketAddr, _: Refused) {}

    #[cfg(target_os = "linux")]
    fn open(
        &self,
    ) -> MutexGuard<'_, std::collections::HashMap<places::Id, (SocketAddr, SocketAddr)>> {
        self.open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The senders whose connections would end if the owner had added only these networks.
    #[cfg(target_os = "linux")]
    #[allow(dead_code, reason = "for the operations of the owner's page")]
    fn would_lose(&self, added: &[home::Network]) -> Vec<SocketAddr> {
        let Some(cards) = &self.cards else {
            return Vec::new();
        };
        let cards = cards.borrow().clone();
        let open = self.open();
        let lost = open.values().filter(|(peer, own)| {
            home::admit(&cards, added, *peer, *own).is_err() && self.admits(*peer, *own)
        });
        lost.map(|(peer, _)| *peer).collect()
    }

    /// Returns once the sender has not been at home for as long as `limit`: until then it may
    /// be a short loss of the network. At once if the owner removed its network. `by` is why it
    /// was let in: that network can be gone again before this begins.
    #[cfg(target_os = "linux")]
    async fn stays_away(&self, mut by: By, peer: SocketAddr, own: SocketAddr, limit: Duration) {
        let Some(mut cards) = self.cards.clone() else {
            return std::future::pending().await;
        };
        let mut added = self.added.subscribe();
        let mut ends = None;
        loop {
            // Whatever changes after this is noticed below.
            cards.mark_unchanged();
            // Both answers come from one look at the list, or a change between them would
            // go unnoticed.
            let (found, is_added) = {
                let added = added.borrow_and_update();
                let sender = peer.ip().to_canonical();
                let is_added = added.iter().any(|network| network.contains(sender));
                (self.judge_by(&added, peer, own), is_added)
            };
            match found {
                Ok(now) => (by, ends) = (now, None),
                Err(_) if by == By::Added && !is_added => return,
                Err(_) => ends = ends.or_else(|| Some(Instant::now() + limit)),
            }
            tokio::select! {
                changed = cards.changed() => {
                    if changed.is_err() {
                        // The reader ends only with the engine.
                        return std::future::pending().await;
                    }
                }
                // This state has the sender, so there is no error.
                _ = added.changed() => {}
                () = time::sleep_until(ends.unwrap_or_else(Instant::now)), if ends.is_some() => return,
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    async fn stays_away(&self, _: By, _: SocketAddr, _: SocketAddr, _: Duration) {
        std::future::pending().await
    }

    /// Remembers where a paired device was served, unless it was removed meanwhile.
    fn remember(&self, peer: std::net::IpAddr, controller: ControllerId) {
        // Locked until it is noted. Whoever ends a binding locks this first too, and then
        // forgets its addresses.
        let Ok(authority) = self.authority() else {
            return;
        };
        if let Some(revision) = authority.binding_of(controller) {
            let now = Instant::now();
            self.places().proved(peer, controller, revision, now);
        }
    }

    fn authority(&self) -> Result<MutexGuard<'_, LanAuthority>, PairingError> {
        self.authority.lock().map_err(|poison| {
            poison.into_inner().close_outputs();
            PairingError::Unavailable
        })
    }

    /// The time that decides here. Take it with the authority locked, as the newest one wins.
    fn now(&self) -> Result<ClockSample, PairingError> {
        self.identity.now()
    }

    fn close_outputs(&self) {
        self.authority
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .close_outputs();
    }

    // Return whether the caller should refresh the cached pending-output alarm.
    fn maintain_authority(&self, output_alarm: bool) -> bool {
        let mut authority = self
            .authority
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let refresh = self.maintain_locked(&mut authority, output_alarm, self.now());
        drop(authority);
        #[cfg(target_os = "linux")]
        {
            pairing::check_certificate(self);
            pairing::save_new_date(self);
        }
        // Also frees what a stored revocation has removed since the last time.
        self.app.identifiers().sweep();
        refresh
    }

    fn maintain_locked(
        &self,
        authority: &mut LanAuthority,
        output_alarm: bool,
        sample: Result<ClockSample, PairingError>,
    ) -> bool {
        match sample {
            Ok(now) if !self.authority.is_poisoned() => {
                let expiry = if output_alarm {
                    authority.maintain(now).map(|()| true)
                } else {
                    authority.maintain_idle(now)
                };
                let invalid = expiry.is_err();
                if (invalid || output_alarm || authority.expired_binding())
                    && self
                        .app
                        .invalidate(|id, revision| invalid || !authority.has_binding(id, revision))
                {
                    authority.acknowledge_expired_bindings();
                }
                expiry.unwrap_or(true)
            }
            _ => {
                authority.close_outputs();
                if self.app.invalidate(|_, _| true) {
                    authority.acknowledge_expired_bindings();
                }
                true
            }
        }
    }

    /// The registry is locked after the authority, as everywhere. The clock is read
    /// only once that is locked: a sample from before could be older than one that
    /// the authority has seen meanwhile, and it takes that for a broken clock.
    fn count_open_connections(&self, sample: impl FnOnce() -> Result<ClockSample, PairingError>) {
        let Ok(mut authority) = self.authority() else {
            return;
        };
        let Ok(now) = sample() else { return };
        if authority.maintain(now).is_ok() {
            self.app
                .each_open(|id, revision| authority.use_binding(id, revision));
        }
    }

    fn output_deadline(&self) -> Option<std::time::Instant> {
        self.authority()
            .ok()
            .and_then(|mut a| a.next_output_deadline())
    }

    #[allow(dead_code)] // private resource-owner hook, never a public endpoint
    fn retire_output(
        &self,
        fence: &Arc<crate::session::reservation::HandoffFence>,
    ) -> Result<Option<bool>, PairingError> {
        Ok(self.authority()?.retire_output(fence))
    }
}

#[cfg(test)]
mod active_fence_tests;

/// Local revocation ID and one canonical v1 handoff envelope. The envelope
/// contains the grant secret. Do not log, persist, or send it via this listener.
pub struct PairingHandoff {
    pub id: GrantId,
    /// The address in it.
    pub origin: String,
    pub envelope: Zeroizing<Vec<u8>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Envelope<'a> {
    version: u8,
    origin: &'a str,
    spki_sha256: &'a str,
    grant: &'a str,
}

impl LocalService {
    /// Take exclusive ownership of a pre-bound, dedicated TCP listener. Pass a
    /// concrete private/link-local/loopback address, not a wildcard. Do not
    /// duplicate the descriptor or configure port sharing. Only the owner may
    /// keep a copy, such as systemd or the player for a later start, and nothing
    /// may accept on it or shut it down meanwhile. The actual port and
    /// (for IP origins) address must match `origin`. `leaf` is the complete DER
    /// end-entity certificate, whose key and SAN must match. No plaintext or
    /// fallback listener is created, even on configuration errors.
    pub fn start(
        listener: TcpListener,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        Self::start_with_catalogs(listener, origin, leaf, key, None, None)
    }

    /// Opt in with an immutable catalogue resolved by the engine owner. Only
    /// stopped intent and queue commands are available, never playback.
    pub fn start_with_sessions(
        listener: TcpListener,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        catalog: SessionCatalog,
    ) -> io::Result<Self> {
        Self::start_with_catalogs(listener, origin, leaf, key, Some(catalog), None)
    }

    /// Explicitly enable bounded in-process session and/or library readers.
    /// Library credentials and origins are already provisioned on the adapters;
    /// a listener never accepts provider configuration from the wire.
    pub fn start_with_catalogs(
        listener: TcpListener,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        catalog: Option<SessionCatalog>,
        library: Option<LibraryCatalog>,
    ) -> io::Result<Self> {
        let address = listener.local_addr()?;
        // rustls own session key formats may not wipe on Drop. Protect the
        // caller's moved key copy; the provider owns the loaded signing key.
        let key = Zeroizing::new(key);
        let (identity, tls) = Identity::configure(address, origin, leaf, &key)?;
        Self::start_configured(listener, identity, tls, catalog, library, None)
    }

    /// Start the base service on a dedicated address provided by a trusted
    /// process owner. Validate identity and LAN scope before opening a socket.
    pub fn bind(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        Self::bind_configured(address, origin, leaf, key, None, None)
    }

    /// Trusted owner only. Install a provisioned browse catalogue, with no
    /// session catalogue, after validating local TLS identity before bind.
    pub fn bind_with_library(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        library: LibraryCatalog,
    ) -> io::Result<Self> {
        Self::bind_configured(address, origin, leaf, key, Some(library), None)
    }

    /// Trusted owner only. Install the validated scalar projection; this does
    /// not issue a grant, enable browsing, or retain the WAV descriptor.
    pub fn bind_with_local_wave(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        metadata: LocalWaveMetadata,
    ) -> io::Result<Self> {
        Self::bind_configured(address, origin, leaf, key, None, Some(metadata))
    }

    fn bind_configured(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        library: Option<LibraryCatalog>,
        local_wave: Option<LocalWaveMetadata>,
    ) -> io::Result<Self> {
        let key = Zeroizing::new(key);
        let (identity, tls) = Identity::configure(address, origin, leaf, &key)?;
        let listener = TcpListener::bind(address)?;
        Self::start_configured(listener, identity, tls, None, library, local_wave)
    }

    fn start_configured(
        listener: TcpListener,
        identity: Identity,
        tls: TlsAcceptor,
        catalog: Option<SessionCatalog>,
        library: Option<LibraryCatalog>,
        local_wave: Option<LocalWaveMetadata>,
    ) -> io::Result<Self> {
        let address = listener.local_addr()?;
        let state = State::new(identity, catalog, library, local_wave)?;
        Self::listen(listener, address, state, tls)
    }

    fn listen(
        listener: TcpListener,
        address: SocketAddr,
        state: Arc<State>,
        tls: TlsAcceptor,
    ) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        let listener = {
            let _entered = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        Self::spawn(runtime, listener, address, state, tls)
    }

    fn spawn(
        runtime: tokio::runtime::Runtime,
        listener: impl Accept + Send + 'static,
        address: SocketAddr,
        state: Arc<State>,
        tls: TlsAcceptor,
    ) -> io::Result<Self> {
        let (stop, signal) = oneshot::channel();
        let (terminal, terminated) = watch::channel(());
        let owner_release = Arc::new(Mutex::new(true));
        let worker_release = Arc::clone(&owner_release);
        let worker_state = Arc::clone(&state);
        let worker = thread::Builder::new()
            .name("cassist-lan-control".into())
            .spawn(move || {
                worker_main(
                    runtime,
                    terminal,
                    &worker_release,
                    run(listener, tls, worker_state, signal, &worker_release),
                )
            })?;
        Ok(Self {
            address,
            state,
            stop: Some(stop),
            worker: Some(worker),
            terminal: terminated,
            owner_release,
            #[cfg(target_os = "linux")]
            pairing_keeper: None,
        })
    }

    /// Observe termination, not readiness or a successful shutdown result.
    /// The owner still must consume and join this service, and treat any
    /// termination before an owner-requested stop as a failure.
    #[doc(hidden)]
    pub async fn terminated(&self) {
        // The only sender never sends values. Its drop is persistent, so this
        // also works before the first poll and after cancelled observations.
        let _ = self.terminal.clone().changed().await;
    }

    /// The hash of the public key that TLS shows here, as in a pairing code. Public: every
    /// handshake shows the key.
    pub fn pin(&self) -> &str {
        &self.state.identity.pin
    }

    /// Synchronous counterpart used at command boundaries. A terminal
    /// observation stays terminal, including before the thread is joinable.
    #[doc(hidden)]
    pub fn is_terminated(&self) -> bool {
        self.owner_release.lock().map_or(true, |open| !*open)
    }

    /// Order one private transport poll against worker retirement. Only a
    /// nonblocking owner pipe or socket may be supplied as the writer.
    #[doc(hidden)]
    pub fn poll_owner_write(
        &self,
        output: std::pin::Pin<&mut impl tokio::io::AsyncWrite>,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        self.with_owner_release(|| output.poll_write(cx, bytes))
            .unwrap_or_else(|| std::task::Poll::Ready(Err(io::ErrorKind::InvalidData.into())))
    }

    fn with_owner_release<T>(&self, poll: impl FnOnce() -> T) -> Option<T> {
        let open = self.owner_release.lock().ok()?;
        if !*open {
            return None;
        }
        Some(poll())
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }

    /// Every `Host` that this service answers to now. It can change while it runs.
    pub fn authorities(&self) -> Vec<String> {
        self.state.identity.authorities()
    }

    /// Shows another certificate of the same key from the next handshake on. Open
    /// connections go on, and paired devices notice nothing.
    pub fn renew_certificate(&self, leaf: CertificateDer<'static>) -> io::Result<()> {
        self.state.identity.renew(leaf)
    }

    /// When the certificate for paired devices begins and ends, in Unix seconds.
    pub fn certificate_validity(&self) -> (i64, i64) {
        self.state.identity.validity()
    }

    /// Its SHA-256, as browsers show it.
    pub fn certificate_fingerprint(&self) -> Option<String> {
        self.state.identity.fingerprint()
    }

    /// Whether paired devices get exactly this certificate.
    pub fn shows_certificate(&self, leaf: &CertificateDer<'_>) -> bool {
        self.state.identity.is_shown(leaf)
    }

    /// The present time, if a code can be used now. Call it with the authority locked.
    fn may_issue(&self) -> Result<ClockSample, PairingError> {
        let now = self.state.now()?;
        if self.is_terminated() || self.worker.as_ref().is_none_or(JoinHandle::is_finished) {
            return Err(PairingError::Unavailable);
        }
        Ok(now)
    }

    /// Trusted process owner only. The caller must authenticate the envelope as
    /// a unit with a handoff independent of this TCP listener and discovery.
    pub fn issue_grant(
        &self,
        permission: Permission,
        acl: AccessList,
    ) -> Result<PairingHandoff, PairingError> {
        let mut authority = self.state.authority()?;
        let now = self.may_issue()?;
        let origin = self.state.identity.handoff_origin();
        let origin = origin.ok_or(PairingError::Unavailable)?;
        let grant = authority.issue(now, permission, acl)?;
        let envelope = Envelope {
            version: 1,
            origin: &origin,
            spki_sha256: &self.state.identity.pin,
            grant: grant.secret.expose(),
        };
        // Maximum origin: 8 + 253 + 6 bytes. This closed schema never exceeds 1 KiB.
        let mut bytes = Zeroizing::new(Vec::with_capacity(1024));
        serde_json::to_writer(&mut *bytes, &envelope).expect("fixed envelope into Vec");
        let handoff = self.with_owner_release(|| PairingHandoff {
            id: grant.id,
            origin,
            envelope: bytes,
        });
        if handoff.is_none() {
            authority.revoke_grant_immediately(grant.id);
        }
        handoff.ok_or(PairingError::Unavailable)
    }

    /// Trusted owner only, after independent explicit approval of this exact
    /// local resource and recipient. The standard Read lifecycle still applies.
    pub fn issue_local_wave_read(&self) -> Result<PairingHandoff, PairingError> {
        let (instance, _) = self.state.local_wave.ok_or(PairingError::Unavailable)?;
        self.issue_grant(Permission::Read, AccessList::for_local_wave(instance))
    }

    /// Trusted process owner only. Also revokes a controller whose reply was lost.
    /// If pairings are stored, use `revoke_grant_saved`.
    pub fn revoke_grant(&self, id: GrantId) -> Result<bool, PairingError> {
        let mut authority = self.state.authority()?;
        let revoked = authority.revoke_grant_immediately(id);
        self.state
            .app
            .invalidate(|id, revision| !authority.has_binding(id, revision));
        drop(authority);
        self.state.app.identifiers().sweep();
        Ok(revoked)
    }

    /// Trusted process owner only. Does not stop playback. If pairings are
    /// stored, use `revoke_controller_saved`.
    pub fn revoke_controller(&self, id: ControllerId) -> Result<bool, PairingError> {
        let mut authority = self.state.authority()?;
        let revoked = authority.revoke_controller_immediately(id);
        self.state
            .app
            .invalidate(|id, revision| !authority.has_binding(id, revision));
        drop(authority);
        self.state.app.identifiers().sweep();
        Ok(revoked)
    }

    /// Trusted process owner only. Changes both the current ACL and the
    /// permission. The authority invalidates any previous pairing receipt.
    pub fn replace_binding(
        &self,
        id: ControllerId,
        permission: Permission,
        acl: AccessList,
    ) -> Result<(), crate::lan::AccessError> {
        let mut authority = self
            .state
            .authority()
            .map_err(|_| crate::lan::AccessError::Unavailable)?;
        let now = self
            .state
            .now()
            .map_err(|_| crate::lan::AccessError::Unavailable)?;
        let result = authority.replace_binding(now, id, permission, acl);
        self.state
            .app
            .invalidate(|id, revision| !authority.has_binding(id, revision));
        drop(authority);
        self.state.app.identifiers().sweep();
        result
    }

    /// Trusted engine owner only. Sharing never bypasses current resource ACLs
    /// and never permits a shared controller to write.
    pub fn set_session_read_share(
        &self,
        session_id: &str,
        reader: ControllerId,
        shared: bool,
    ) -> Result<(), crate::lan::AccessError> {
        // Match authenticated dispatch and watch release ordering.
        let _authority = self
            .state
            .authority()
            .map_err(|_| crate::lan::AccessError::Unavailable)?;
        let sessions = self
            .state
            .sessions
            .as_ref()
            .ok_or(crate::lan::AccessError::NotFound)?;
        sessions
            .lock()
            .map_err(|_| crate::lan::AccessError::Unavailable)?
            .set_read_share(session_id, reader, shared)
    }

    /// Stop accepting, cancel partial handshakes/requests and join the worker.
    /// Dropping the service invalidates all grants, receipts and bearer tokens.
    ///
    /// Stored pairings stay valid for the next start. This then also saves them
    /// a last time, and waits a few seconds at most until the directory is free
    /// again. Its error then holds a `PairingShutdownError`, which keeps apart
    /// what failed. Dropping the service instead neither saves nor waits.
    pub fn shutdown(mut self) -> io::Result<()> {
        let ended = self.join();
        #[cfg(target_os = "linux")]
        if let Some(keeper) = self.pairing_keeper.take() {
            return keeper.stop(&self.state, ended);
        }
        ended
    }

    fn join(&mut self) -> io::Result<()> {
        close_owner_release(&self.owner_release);
        self.state.close_outputs();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| io::Error::other("local control thread failed"))??;
        }
        Ok(())
    }
}

impl Drop for LocalService {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

fn close_owner_release(release: &Mutex<bool>) {
    *release
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
}

struct CloseRelease<'a>(&'a Mutex<bool>);

impl Drop for CloseRelease<'_> {
    fn drop(&mut self) {
        close_owner_release(self.0);
    }
}

fn worker_main(
    runtime: tokio::runtime::Runtime,
    terminal: watch::Sender<()>,
    owner_release: &Mutex<bool>,
    work: impl std::future::Future<Output = io::Result<()>>,
) -> io::Result<()> {
    // Sender closure is a sticky terminal notification, even on unwind.
    // Drop the runtime (including any cancelled tasks) before publishing it.
    let _terminal = terminal;
    let worker_runtime = runtime;
    let _release = CloseRelease(owner_release);
    worker_runtime.block_on(work)
}

/// One connection from its first byte to its end. Returns nothing, so that nothing that
/// happens in it can reach the loop.
async fn connection(
    state: &Arc<State>,
    tls: TlsAcceptor,
    socket: tokio::net::TcpStream,
    peer: std::net::IpAddr,
    id: places::Id,
    accepted: Instant,
) {
    let place = Place { state, id, peer };
    let turn = async {
        while let Some(turn) = place.begins() {
            time::sleep_until(turn).await;
        }
    };
    if time::timeout_at(accepted + TURN_WAIT, turn).await.is_err() {
        return;
    }
    #[cfg(test)]
    {
        let panics = state.places().panics;
        assert!(!panics, "synthetic fault");
    }
    let deadline = Instant::now() + CONNECTION_DEADLINE;
    let takes_time = AtomicBool::new(false);
    let first = async {
        let mut stream = tls.accept(socket).await.ok()?;
        if !state.identity.accepts_sni(stream.get_ref().1.server_name()) {
            return None;
        }
        state.places().speaks(id);
        let mut first = FirstByte {
            stream: &mut stream,
            place: &place,
            has_come: false,
            takes_time: &takes_time,
        };
        let admission = http::serve(&mut first, state).await.ok()??;
        Some((stream, admission))
    };
    let admitted = in_time(first, deadline, &takes_time).await;
    if let Some(Some((stream, admission))) = admitted {
        // From here on, it counts among the app sockets.
        drop(place);
        let controller = admission.controller_id();
        ws::serve(stream, state, admission).await;
        // It may have been open for longer than an address is remembered.
        state.remember(peer, controller);
    }
}

/// `None` if it did not end by `deadline`, or `ANSWER_TIME` later if it says by then that
/// its answer takes time.
async fn in_time<T>(
    work: impl std::future::Future<Output = T>,
    deadline: Instant,
    takes_time: &AtomicBool,
) -> Option<T> {
    let mut work = std::pin::pin!(work);
    if let Ok(done) = time::timeout_at(deadline, work.as_mut()).await {
        return Some(done);
    }
    if !takes_time.load(Ordering::Relaxed) {
        return None;
    }
    time::timeout(ANSWER_TIME, work).await.ok()
}

/// One open connection in `State::open`, until this is dropped.
struct Listed<'a> {
    #[cfg(target_os = "linux")]
    state: &'a State,
    #[cfg(target_os = "linux")]
    id: places::Id,
    #[cfg(not(target_os = "linux"))]
    state: std::marker::PhantomData<&'a State>,
}

impl<'a> Listed<'a> {
    #[cfg(target_os = "linux")]
    fn new(state: &'a State, id: places::Id, ends: (SocketAddr, SocketAddr)) -> Self {
        state.open().insert(id, ends);
        Self { state, id }
    }

    #[cfg(not(target_os = "linux"))]
    fn new(_: &'a State, _: places::Id, _: (SocketAddr, SocketAddr)) -> Self {
        let state = std::marker::PhantomData;
        Self { state }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Listed<'_> {
    fn drop(&mut self) {
        self.state.open().remove(&self.id);
    }
}

/// The place of one connection until it ends or proves itself.
struct Place<'a> {
    state: &'a State,
    id: places::Id,
    peer: std::net::IpAddr,
}

impl Place<'_> {
    fn begins(&self) -> Option<Instant> {
        self.state.places().begins(self.id, Instant::now())
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.state.places().leave(self.id);
    }
}

/// Notes the first byte of a request before anybody can use it.
struct FirstByte<'a, S> {
    stream: &'a mut S,
    place: &'a Place<'a>,
    has_come: bool,
    takes_time: &'a AtomicBool,
}

impl<S: AsyncRead + Unpin> AsyncRead for FirstByte<'_, S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        std::task::ready!(Pin::new(&mut *self.stream).poll_read(cx, buffer))?;
        if buffer.filled().len() > before && !self.has_come {
            self.has_come = true;
            if !self.place.state.places().asks(self.place.id) {
                return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for FirstByte<'_, S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.stream).poll_write(cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.stream).poll_shutdown(cx)
    }
}

impl<S: keepalive::Connection> keepalive::Connection for FirstByte<'_, S> {
    fn keep_alive(&self) -> io::Result<()> {
        self.stream.keep_alive()
    }

    fn is_from_here(&self) -> bool {
        self.stream.is_from_here()
    }

    fn sender(&self) -> Option<std::net::IpAddr> {
        self.stream.sender()
    }

    fn proved(&self, controller: ControllerId) {
        self.place.state.remember(self.place.peer, controller);
    }

    fn takes_time(&self) {
        self.takes_time.store(true, Ordering::Relaxed);
    }
}

async fn run(
    listener: impl Accept,
    tls: TlsAcceptor,
    state: Arc<State>,
    mut stop: oneshot::Receiver<()>,
    owner_release: &Mutex<bool>,
) -> io::Result<()> {
    struct Close(Arc<State>);
    impl Drop for Close {
        fn drop(&mut self) {
            self.0.close_outputs();
        }
    }
    let release = CloseRelease(owner_release);
    let _close = Close(Arc::clone(&state));
    let mut tasks = JoinSet::new();
    // On failure/unwind close owner output before the JoinSet or listener
    // are destroyed. Keep the guard armed during setup, then move its drop
    // position in front of the constructed JoinSet and output fence guard.
    let release = release;
    let mut admissions = Admissions::new();
    let mut waiting = std::collections::HashMap::<places::Id, tokio::task::AbortHandle>::new();
    let mut maintenance = time::interval(MAINTENANCE_INTERVAL);
    maintenance.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut next_use = Instant::now();
    let mut expiry = state.output_deadline();
    loop {
        let now = Instant::now();
        // Wait inside the select so a stop, expiry or existing connection is
        // never held up. The timer exists only while an attempt is deferred.
        let deferred = admissions.wait_until(now);
        tokio::select! {
            biased;
            _ = &mut stop => break,
            _ = maintenance.tick() => {
                #[cfg(test)]
                if state.fails.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(io::Error::other("synthetic failure"));
                }
                if state.maintain_authority(false) {
                    expiry = state.output_deadline();
                }
                #[cfg(target_os = "linux")]
                if pairing::needs_a_new_start(&state) {
                    return Err(io::Error::other("local authority failed"));
                }
                // No timer of its own: this one wakes anyway.
                if now >= next_use {
                    next_use = now + state.use_interval;
                    state.count_open_connections(|| state.now());
                }
            },
            _ = async { match expiry {
                Some(at) => time::sleep_until(at.into()).await,
                None => std::future::pending::<()>().await,
            }} => {
                state.maintain_authority(true);
                expiry = state.output_deadline();
            },
            _ = state.output_wake.notified() => expiry = state.output_deadline(),
            // How one connection ended is never a matter for the others, also if it was
            // ended for a newer one, or if its task panicked.
            Some(ended) = tasks.join_next(), if !tasks.is_empty() => {
                match ended {
                    Ok(id) => drop(waiting.remove(&id)),
                    // Ended for a newer one, which is out of the list already, or a fault.
                    Err(_) => waiting.retain(|_, task| !task.is_finished()),
                }
                // But if that left the shared pairings half changed, every answer would be
                // "unavailable" for good. The owner then starts the service again.
                if state.authority.is_poisoned() {
                    return Err(io::Error::other("local authority failed"));
                }
            }
            _ = time::sleep_until(deferred.unwrap_or(now)), if deferred.is_some() => {},
            incoming = listener.next_socket(), if deferred.is_none() && tasks.len() < MAX_TASKS => {
                let accepted = Instant::now();
                let (socket, peer) = match incoming {
                    Ok(accepted) => accepted,
                    // Accept can fail for one connection. Ending the worker
                    // would discard every grant and bearer.
                    Err(error) => match (admissions.record(accepted), Failure::of(&error)).1 {
                        Failure::Connection => continue,
                        Failure::Resources => {
                            admissions.pause(accepted);
                            continue;
                        }
                        Failure::Listener => return Err(error),
                    },
                };
                let Ok(own) = socket.local_addr() else { continue };
                let by = match state.judge(peer, own) {
                    Ok(by) => by,
                    Err(why) => {
                        state.note_refused(peer, why);
                        // Without a word, and without a trace in the kernel.
                        let _ = socket2::SockRef::from(&socket).set_linger(Some(Duration::ZERO));
                        continue;
                    }
                };
                // The TLS/HTTP response consists of small records; do not make
                // an interactive control request wait for delayed TCP ACKs.
                if socket.set_nodelay(true).is_err() {
                    continue;
                }
                // Everybody is accepted at once, so that nobody queues behind a flood.
                let answer = state.places().arrive(peer.ip(), own.ip(), accepted);
                let places::Answer::Take { id, ends } = answer else { continue };
                if let Some(other) = ends.and_then(|ends| waiting.remove(&ends)) {
                    other.abort();
                }
                let tls = state.identity.tls_at(own.ip(), &tls);
                let state = Arc::clone(&state);
                let task = tasks.spawn(async move {
                    #[cfg(test)]
                    if state.breaks.load(std::sync::atomic::Ordering::Relaxed) {
                        let _authority = state.authority.lock();
                        panic!("synthetic panic");
                    }
                    let _listed = Listed::new(&state, id, (peer, own));
                    let away = state.stays_away(by, peer, own, AWAY);
                    let served = connection(&state, tls, socket, peer.ip(), id, accepted);
                    tokio::select! {
                        () = served => {}
                        () = away => {}
                    }
                    id
                });
                waiting.insert(id, task);
            }
        }
    }
    drop(release);
    state.close_outputs();
    drop(listener);
    tasks.shutdown().await;
    Ok(())
}

/// Who may open an app socket and read its own capabilities: a controller that
/// may read the engine, or one with only the `local_player` right. This allows
/// nothing else. Every other operation still checks its own right.
fn app_client(user: &Authenticated<'_>) -> Result<Authorized, AccessError> {
    user.authorize(Operation::ReadEngine).or_else(|refused| {
        user.authorize(Operation::ReadLocalPlayer)
            .map_err(|_| refused)
    })
}

/// Whether the player is all that this controller may use.
fn only_player(user: &Authenticated<'_>) -> bool {
    user.authorize(Operation::ReadLocalPlayer).is_ok()
}

impl From<PairingError> for Problem {
    fn from(error: PairingError) -> Self {
        match error {
            PairingError::InvalidGrant => Self::InvalidGrant,
            // Recovery can be retained for up to 60 s. Signal bounded retry;
            // the client also applies its own 60 s first-send deadline.
            PairingError::Capacity => Self::RateLimited,
            PairingError::Unavailable => Self::Unavailable,
        }
    }
}
