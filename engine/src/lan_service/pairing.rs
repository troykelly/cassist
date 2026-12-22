//! Keeps the player controllers of one service in a `PairingStore`.

use super::{Identity, LocalService, State};
use crate::lan::{ClockSample, PairingError, PairingStore, StoreError};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::{
    fmt, io,
    net::{SocketAddr, TcpListener},
    os::fd::OwnedFd,
    sync::Arc,
};
use tokio_rustls::TlsAcceptor;
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

pub(super) struct Pairings {
    store: PairingStore,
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
    state.pairings = Some(Pairings { store });
    Ok(Arc::new(state))
}
