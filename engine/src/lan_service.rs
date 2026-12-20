//! Explicit, TLS-only v1 local control listener. It owns no playback state.
//!
//! The process owner supplies a dedicated listening socket, a provisioned TLS
//! keypair, and the canonical origin. Only the caller receives the administration
//! handle. Authenticate the operator and out-of-band handoff before calling it.

mod http;
mod identity;
mod library;
mod sessions;
mod ws;
mod ws_library;

use self::{http::Problem, identity::Identity};
use crate::lan::{
    AccessList, ClockSample, ControllerId, GrantId, LanAuthority, PairingError, Permission,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
pub use library::{LibraryAccount, LibraryAdapter, LibraryCatalog};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::Serialize;
pub use sessions::SessionCatalog;
pub(crate) use sessions::SourceRef;
use std::{
    collections::VecDeque,
    io,
    net::{SocketAddr, TcpListener},
    sync::{Arc, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{
    sync::{oneshot, Notify},
    task::JoinSet,
    time::{self, Instant},
};
use tokio_rustls::TlsAcceptor;
use zeroize::Zeroizing;

const MAX_CONNECTIONS: usize = 8;
const ADMISSIONS_PER_SECOND: usize = 32;
const CONNECTION_DEADLINE: Duration = Duration::from_secs(5);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(1);

// v1 interoperates with classical TLS implementations. Ring already serves the
// URL input policy; do not pull in a second crypto backend for the listener.
#[allow(deprecated, reason = "classical TLS 1.2 and 1.3 per the v1 contract")]
fn tls_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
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
}

struct State {
    identity: Identity,
    instance: String,
    authority: Mutex<LanAuthority>,
    output_wake: Arc<Notify>,
    sessions: Option<Mutex<sessions::Sessions>>,
    app: ws::Registry,
    library: Option<library::Library>,
}

impl State {
    fn authority(&self) -> Result<MutexGuard<'_, LanAuthority>, PairingError> {
        self.authority.lock().map_err(|poison| {
            poison.into_inner().close_outputs();
            PairingError::Unavailable
        })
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
        self.maintain_locked(&mut authority, output_alarm, ClockSample::now())
    }

    fn maintain_locked(
        &self,
        authority: &mut LanAuthority,
        output_alarm: bool,
        sample: Result<ClockSample, PairingError>,
    ) -> bool {
        match sample {
            Ok(now)
                if !self.authority.is_poisoned() && self.identity.valid_at(now.unix_seconds) =>
            {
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
    /// duplicate the descriptor or configure port sharing. The actual port and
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
        Self::start_configured(
            listener,
            identity,
            tls,
            catalog,
            library,
            #[cfg(test)]
            None,
        )
    }

    /// Start the base service on a dedicated address provided by a trusted
    /// process owner. Validate identity and LAN scope before opening a socket.
    pub fn bind(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        Self::bind_configured(address, origin, leaf, key, None)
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
        Self::bind_configured(address, origin, leaf, key, Some(library))
    }

    fn bind_configured(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        library: Option<LibraryCatalog>,
    ) -> io::Result<Self> {
        let key = Zeroizing::new(key);
        let (identity, tls) = Identity::configure(address, origin, leaf, &key)?;
        let listener = TcpListener::bind(address)?;
        Self::start_configured(
            listener,
            identity,
            tls,
            None,
            library,
            #[cfg(test)]
            None,
        )
    }

    fn start_configured(
        listener: TcpListener,
        identity: Identity,
        tls: TlsAcceptor,
        catalog: Option<SessionCatalog>,
        library: Option<LibraryCatalog>,
        #[cfg(test)] listener_closed: Option<oneshot::Sender<()>>,
    ) -> io::Result<Self> {
        let address = listener.local_addr()?;
        let mut instance = [0; 16];
        getrandom::fill(&mut instance)
            .map_err(|_| io::Error::other("local entropy unavailable"))?;
        let output_wake = Arc::new(Notify::new());
        let mut authority = ClockSample::now()
            .and_then(LanAuthority::start)
            .map_err(|_| io::Error::other("local authority initialization failed"))?;
        authority.set_output_notify(Arc::clone(&output_wake));
        let state = Arc::new(State {
            identity,
            instance: URL_SAFE_NO_PAD.encode(instance),
            sessions: catalog
                .map(|catalog| sessions::Sessions::new(catalog, instance).map(Mutex::new))
                .transpose()?,
            library: library.map(LibraryCatalog::into_inner),
            authority: Mutex::new(authority),
            output_wake,
            app: ws::Registry::default(),
        });
        listener.set_nonblocking(true)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        let listener = {
            let _entered = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (stop, signal) = oneshot::channel();
        let worker_state = Arc::clone(&state);
        let worker = thread::Builder::new()
            .name("cassist-lan-control".into())
            .spawn(move || {
                runtime.block_on(run(
                    listener,
                    tls,
                    worker_state,
                    signal,
                    #[cfg(test)]
                    listener_closed,
                ))
            })?;
        Ok(Self {
            address,
            state,
            stop: Some(stop),
            worker: Some(worker),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }

    /// Trusted process owner only. The caller must authenticate the envelope as
    /// a unit with a handoff independent of this TCP listener and discovery.
    pub fn issue_grant(
        &self,
        permission: Permission,
        acl: AccessList,
    ) -> Result<PairingHandoff, PairingError> {
        let mut authority = self.state.authority()?;
        let now = ClockSample::now()?;
        if self.worker.as_ref().is_none_or(JoinHandle::is_finished)
            || !self.state.identity.valid_at(now.unix_seconds)
        {
            return Err(PairingError::Unavailable);
        }
        let grant = authority.issue(now, permission, acl)?;
        let envelope = Envelope {
            version: 1,
            origin: &self.state.identity.origin,
            spki_sha256: &self.state.identity.pin,
            grant: grant.secret.expose(),
        };
        // Maximum origin: 8 + 253 + 6 bytes. This closed schema never exceeds 1 KiB.
        let mut bytes = Zeroizing::new(Vec::with_capacity(1024));
        serde_json::to_writer(&mut *bytes, &envelope).expect("fixed envelope into Vec");
        Ok(PairingHandoff {
            id: grant.id,
            envelope: bytes,
        })
    }

    /// Trusted process owner only. Also revokes a controller whose reply was lost.
    pub fn revoke_grant(&self, id: GrantId) -> Result<bool, PairingError> {
        let mut authority = self.state.authority()?;
        let revoked = authority.revoke_grant_immediately(id);
        self.state
            .app
            .invalidate(|id, revision| !authority.has_binding(id, revision));
        Ok(revoked)
    }

    /// Trusted process owner only. Does not stop playback.
    pub fn revoke_controller(&self, id: ControllerId) -> Result<bool, PairingError> {
        let mut authority = self.state.authority()?;
        let revoked = authority.revoke_controller_immediately(id);
        self.state
            .app
            .invalidate(|id, revision| !authority.has_binding(id, revision));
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
        let now = ClockSample::now().map_err(|_| crate::lan::AccessError::Unavailable)?;
        let result = authority.replace_binding(now, id, permission, acl);
        self.state
            .app
            .invalidate(|id, revision| !authority.has_binding(id, revision));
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
    pub fn shutdown(mut self) -> io::Result<()> {
        self.join()
    }

    fn join(&mut self) -> io::Result<()> {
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

#[cfg(test)]
struct ListenerClosed(Option<oneshot::Sender<()>>);

#[cfg(test)]
impl Drop for ListenerClosed {
    fn drop(&mut self) {
        if let Some(closed) = self.0.take() {
            let _ = closed.send(());
        }
    }
}

#[cfg(test)]
struct ObservedListener {
    // Rust drops fields in declaration order. Observe the original listener's
    // destruction, without cloning it or probing a potentially reused port.
    socket: tokio::net::TcpListener,
    _closed: ListenerClosed,
}

#[cfg(test)]
impl std::ops::Deref for ObservedListener {
    type Target = tokio::net::TcpListener;

    fn deref(&self) -> &Self::Target {
        &self.socket
    }
}

async fn run(
    listener: tokio::net::TcpListener,
    tls: TlsAcceptor,
    state: Arc<State>,
    mut stop: oneshot::Receiver<()>,
    #[cfg(test)] listener_closed: Option<oneshot::Sender<()>>,
) -> io::Result<()> {
    #[cfg(test)]
    let listener = ObservedListener {
        socket: listener,
        _closed: ListenerClosed(listener_closed),
    };
    struct Close(Arc<State>);
    impl Drop for Close {
        fn drop(&mut self) {
            self.0.close_outputs();
        }
    }
    let _close = Close(Arc::clone(&state));
    let mut tasks = JoinSet::new();
    let mut admissions = VecDeque::with_capacity(ADMISSIONS_PER_SECOND);
    let mut maintenance = time::interval(MAINTENANCE_INTERVAL);
    maintenance.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut expiry = state.output_deadline();
    loop {
        let now = Instant::now();
        while admissions
            .front()
            .is_some_and(|start| now - *start >= Duration::from_secs(1))
        {
            admissions.pop_front();
        }
        let rate_limited = admissions.len() >= ADMISSIONS_PER_SECOND;
        let next_admission = admissions
            .front()
            .map_or(now, |t| *t + Duration::from_secs(1));
        tokio::select! {
            biased;
            _ = &mut stop => break,
            _ = maintenance.tick() => {
                if state.maintain_authority(false) {
                    expiry = state.output_deadline();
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
            Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                result.map_err(|_| io::Error::other("local connection task failed"))?;
            }
            _ = time::sleep_until(next_admission), if rate_limited => {},
            incoming = listener.accept(), if !rate_limited && tasks.len() < MAX_CONNECTIONS => {
                let (socket, _) = incoming?;
                let accepted = Instant::now();
                admissions.push_back(accepted);
                // The TLS/HTTP response consists of small records; do not make
                // an interactive control request wait for delayed TCP ACKs.
                if socket.set_nodelay(true).is_err() {
                    continue;
                }
                let tls = tls.clone();
                let state = Arc::clone(&state);
                tasks.spawn(async move {
                    let result = time::timeout_at(accepted + CONNECTION_DEADLINE, async {
                        let Ok(mut stream) = tls.accept(socket).await else { return None };
                        if state.identity.accepts_sni(stream.get_ref().1.server_name()) {
                            if let Ok(Some(admission)) = http::serve(&mut stream, &state).await {
                                return Some((stream, admission));
                            }
                        }
                        None
                    }).await;
                    if let Ok(Some((stream, admission))) = result {
                        ws::serve(stream, &state, admission).await;
                    }
                });
            }
        }
    }
    drop(listener);
    tasks.shutdown().await;
    Ok(())
}

#[cfg(test)]
#[test]
fn shutdown_drops_owned_listener_before_join_returns() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("https://{address}");
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let key = Zeroizing::new(PrivateKeyDer::try_from(signing_key.serialize_der()).unwrap());
    let (identity, tls) = Identity::configure(address, &origin, cert.der().clone(), &key).unwrap();
    let (closed, mut observed) = oneshot::channel();
    let service =
        LocalService::start_configured(listener, identity, tls, None, None, Some(closed)).unwrap();
    assert_eq!(
        observed.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    );
    service.shutdown().unwrap();
    assert_eq!(observed.try_recv(), Ok(()));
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
