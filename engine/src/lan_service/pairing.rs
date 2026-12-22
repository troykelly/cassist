//! Keeps the player controllers of one service in a `PairingStore`.

use super::{
    http::{PairingRequest, Problem},
    Identity, LocalService, State,
};
use crate::lan::{ClockSample, PairingError, PairingStore, RedeemError, StoreError};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::{
    fmt, io,
    net::{SocketAddr, TcpListener},
    os::fd::OwnedFd,
    sync::Arc,
    thread,
    time::Duration,
};
use tokio::{
    sync::{oneshot, Semaphore},
    time::timeout,
};
use tokio_rustls::TlsAcceptor;
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

/// Redemptions that may wait for the disk at once. A disk that hangs keeps this
/// many threads, and the connections stay free for everything else.
const REDEEM_SLOTS: usize = 2;
/// How long a client waits for its pairing to be saved. Shorter than the
/// connection deadline, so that it still gets an answer. The save goes on.
const REDEEM_WAIT: Duration = Duration::from_secs(3);

pub(super) struct Pairings {
    store: PairingStore,
    redeems: Arc<Semaphore>,
}

/// Runs `work` on its own thread. Not on the runtime: that waits for its
/// blocking tasks when it ends, so a disk that hangs would stop the shutdown.
/// The slot is free again only when the work has really ended.
fn run(
    state: &Arc<State>,
    slots: &Arc<Semaphore>,
    work: impl FnOnce(&State, &Pairings) + Send + 'static,
) -> Result<(), Problem> {
    let slot = Arc::clone(slots)
        .try_acquire_owned()
        .map_err(|_| Problem::RateLimited)?;
    let state = Arc::clone(state);
    thread::Builder::new()
        .name("cassist-pairing".into())
        .spawn(move || {
            if let Some(pairings) = &state.pairings {
                work(&state, pairings);
            }
            // First the state, which may be the last to hold the directory.
            drop(state);
            drop(slot);
        })
        .map_err(|_| Problem::Unavailable)?;
    Ok(())
}

/// Saves and creates the controller for a valid grant. After `Ok`, the
/// authority can replay the receipt. After the wait has ended with an error,
/// the pairing may still complete: a retry with the same nonce then gets it.
pub(super) async fn redeem(
    state: &Arc<State>,
    request: &Arc<PairingRequest>,
) -> Result<(), Problem> {
    let slots = match &state.pairings {
        Some(pairings) => &pairings.redeems,
        None => return Err(Problem::Unavailable),
    };
    let request = Arc::clone(request);
    let (answer, answered) = oneshot::channel();
    run(state, slots, move |state, pairings| {
        let redeemed = pairings.store.redeem(
            &state.authority,
            ClockSample::now,
            &request.grant,
            &request.retry_nonce,
        );
        let _ = answer.send(redeemed.map(drop));
    })?;
    match timeout(REDEEM_WAIT, answered).await {
        Ok(Ok(redeemed)) => redeemed.map_err(Problem::from),
        _ => Err(Problem::Unavailable),
    }
}

impl From<RedeemError> for Problem {
    fn from(error: RedeemError) -> Self {
        match error {
            RedeemError::Pairing(error) => error.into(),
            // Never 401 or 403: the grant is still good.
            RedeemError::NotSaved(_) | RedeemError::ClockBehind => Self::Unavailable,
        }
    }
}

/// Why a service that stores its pairings did not start.
#[derive(Debug)]
pub enum PairingStartError {
    /// The identity, the clock, the address or the listener.
    Listener(io::Error),
    /// Show its category to the owner. Never react to it with a reset.
    Store(StoreError),
}

impl fmt::Display for PairingStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Listener(error) => error.fmt(f),
            Self::Store(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for PairingStartError {}

impl From<io::Error> for PairingStartError {
    fn from(error: io::Error) -> Self {
        Self::Listener(error)
    }
}

impl From<StoreError> for PairingStartError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<PairingError> for PairingStartError {
    fn from(_: PairingError) -> Self {
        Self::Listener(io::Error::other("local clock unavailable"))
    }
}

impl LocalService {
    /// Like `bind`, but player controllers survive a restart. They are stored
    /// in `directory`, an open private directory (0700) whose own entry the
    /// caller has made durable. It belongs to this origin and TLS key: with
    /// another one, the store refuses to open.
    ///
    /// This blocks on the disk, without a limit. Call it on a thread that may
    /// wait, and do not call it again while an earlier call still runs.
    pub fn bind_with_pairings(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        directory: OwnedFd,
    ) -> Result<Self, PairingStartError> {
        let key = Zeroizing::new(key);
        let (identity, tls) = Identity::configure(address, origin, leaf, &key)?;
        let state = open(identity, directory)?;
        let listener = TcpListener::bind(address)?;
        Self::listen_with_pairings(listener, state, tls)
    }

    fn listen_with_pairings(
        listener: TcpListener,
        state: Arc<State>,
        tls: TlsAcceptor,
    ) -> Result<Self, PairingStartError> {
        let address = listener.local_addr()?;
        Ok(Self::listen(listener, address, state, tls)?)
    }
}

fn open(identity: Identity, directory: OwnedFd) -> Result<Arc<State>, PairingStartError> {
    let mut pin = [0; 32];
    let decoded = URL_SAFE_NO_PAD.decode_slice(&identity.pin, &mut pin);
    if decoded.ok() != Some(pin.len()) {
        return Err(io::Error::other("invalid local identity pin").into());
    }
    let now = ClockSample::now()?;
    let (authority, store) = PairingStore::open(directory, &identity.origin, pin, now)?;
    // One instance for the store, sessions and clients alike.
    let instance = store.instance();
    let mut state = State::with_authority(identity, instance, authority, None, None, None)?;
    state.pairings = Some(Pairings {
        store,
        redeems: Arc::new(Semaphore::new(REDEEM_SLOTS)),
    });
    Ok(Arc::new(state))
}
