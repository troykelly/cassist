//! Keeps the player controllers of one service in a `PairingStore`.

use super::{
    http::{PairingRequest, Problem},
    Identity, LocalService, State,
};
use crate::lan::{
    ClockSample, ControllerId, GrantId, LanAuthority, PairedController, PairingError, PairingStore,
    RedeemError, Revocation, StoreError,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::{
    fmt, io,
    net::{SocketAddr, TcpListener},
    os::fd::OwnedFd,
    sync::{
        mpsc::{self, RecvTimeoutError},
        Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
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

/// Revocations that may wait for the disk at once. Kept apart, so that waiting
/// redemptions cannot stop one from being saved.
const REVOKE_SLOTS: usize = 2;

/// How often to look for a removal or a time that is not saved yet.
const KEEP_INTERVAL: Duration = Duration::from_secs(60);
/// How long a shutdown waits for the last save and for the directory to be
/// free. Well inside the ten seconds that the player has to shut down.
const STOP_WAIT: Duration = Duration::from_secs(3);

/// The thread that retries unsaved removals and makes the last save. It is the
/// only one to do either, so at most one such save waits for the disk.
/// Dropping this ends the thread without a save.
pub(super) struct Keeper {
    stop: mpsc::Sender<()>,
    /// Never locked. A bare receiver would keep `LocalService` from being
    /// shared between threads.
    stopped: Mutex<mpsc::Receiver<Result<(), StoreError>>>,
}

impl Keeper {
    fn start(state: &Arc<State>, interval: Duration) -> io::Result<Self> {
        let state = Arc::clone(state);
        let (stop, stopping) = mpsc::channel();
        let (result, stopped) = mpsc::channel();
        thread::Builder::new()
            .name("cassist-pairing-keeper".into())
            .spawn(move || {
                let Some(pairings) = &state.pairings else {
                    return;
                };
                let store = &pairings.store;
                loop {
                    match stopping.recv_timeout(interval) {
                        // A failure stays due, and the next pass tries again.
                        Err(RecvTimeoutError::Timeout) => {
                            let _ = store.maintain(&state.authority, ClockSample::now);
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                        Ok(()) => break,
                    }
                }
                let _ = result.send(store.stop(&state.authority, ClockSample::now));
            })?;
        Ok(Self {
            stop,
            stopped: Mutex::new(stopped),
        })
    }

    /// Makes the last save, and waits until nothing else uses the directory.
    /// `state` must be the only other use that remains, and end after this.
    pub(super) fn stop(self, state: &Arc<State>) -> io::Result<()> {
        let end = Instant::now() + STOP_WAIT;
        let timed_out = || {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "the last save of the pairings is not confirmed",
            )
        };
        let _ = self.stop.send(());
        let stopped = self.stopped.into_inner();
        let stopped = stopped.unwrap_or_else(PoisonError::into_inner);
        let saved = match stopped.recv_timeout(STOP_WAIT) {
            Ok(saved) => saved.map_err(io::Error::other),
            Err(RecvTimeoutError::Timeout) => return Err(timed_out()),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("the pairing thread failed"));
            }
        };
        // Threads that still redeem, revoke or end keep the directory locked.
        while Arc::strong_count(state) > 1 {
            if Instant::now() >= end {
                return saved.and(Err(timed_out()));
            }
            thread::sleep(Duration::from_millis(5));
        }
        saved
    }
}

pub(super) struct Pairings {
    store: PairingStore,
    redeems: Arc<Semaphore>,
    revokes: Arc<Semaphore>,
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

/// Whether a revocation will survive a restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevocationSave {
    Saved,
    /// A restart may bring the controller back. It is saved again later, and
    /// repeating the revocation does so at once. `None` means that no save was
    /// tried, because too many revocations already wait for the disk.
    NotSaved(Option<StoreError>),
    /// Saved, but the path does not lead to the directory that holds the save,
    /// or that could not be checked. A restart may bring the controller back.
    DirectoryReplaced,
}

/// A revocation that is in effect: the token is refused and its sockets are
/// closed. Only the save may still be running.
#[must_use]
#[derive(Debug)]
pub struct PairingRevocation {
    /// Whether there was a grant or controller to revoke.
    pub found: bool,
    save: mpsc::Receiver<RevocationSave>,
}

impl PairingRevocation {
    /// Blocks for at most `limit`. Gives itself back if the save still runs.
    /// Until it has ended, tell the owner that it is revoked, but not saved.
    pub fn wait(self, limit: Duration) -> Result<RevocationSave, Self> {
        match self.save.recv_timeout(limit) {
            Ok(save) => Ok(save),
            // The save never started, or its thread failed.
            Err(RecvTimeoutError::Disconnected) => Ok(RevocationSave::NotSaved(None)),
            Err(RecvTimeoutError::Timeout) => Err(self),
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
    /// wait, and do not call it again while an earlier call still runs. End the
    /// service with `shutdown`, or a restart may find the directory in use.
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

    /// The stored controllers, newest first, without any secret. Never waits
    /// for the disk. A pairing that is still being saved is not in it yet.
    pub fn paired_controllers(&self) -> Result<Vec<PairedController>, PairingError> {
        Ok(self.state.authority()?.paired_controllers())
    }

    /// Trusted process owner only. Revokes a grant, and the controller from it,
    /// at once, and then saves that. It never waits for the disk itself.
    ///
    /// `reopen` opens the path of the pairing directory again. It runs after
    /// the save, to check that a restart will find it. An error here means that
    /// nothing was revoked, as pairings are not stored or the service failed.
    pub fn revoke_grant_saved(
        &self,
        id: GrantId,
        reopen: impl FnOnce() -> io::Result<OwnedFd> + Send + 'static,
    ) -> Result<PairingRevocation, PairingError> {
        let pairings = self.pairings()?;
        let found = self.revoke_grant(id)?;
        Ok(
            self.save_revocation(pairings, found, reopen, move |state, store| {
                store.revoke_grant(&state.authority, ClockSample::now, id, |authority| {
                    close_sockets(state, authority);
                })
            }),
        )
    }

    /// Like `revoke_grant_saved`, for one controller.
    pub fn revoke_controller_saved(
        &self,
        id: ControllerId,
        reopen: impl FnOnce() -> io::Result<OwnedFd> + Send + 'static,
    ) -> Result<PairingRevocation, PairingError> {
        let pairings = self.pairings()?;
        let found = self.revoke_controller(id)?;
        Ok(
            self.save_revocation(pairings, found, reopen, move |state, store| {
                store.revoke_controller(&state.authority, ClockSample::now, id, |authority| {
                    close_sockets(state, authority);
                })
            }),
        )
    }

    fn pairings(&self) -> Result<&Pairings, PairingError> {
        self.state
            .pairings
            .as_ref()
            .ok_or(PairingError::Unavailable)
    }

    /// Repeats the revocation through the store, which always saves in full.
    fn save_revocation<R>(
        &self,
        pairings: &Pairings,
        found: bool,
        reopen: impl FnOnce() -> io::Result<OwnedFd> + Send + 'static,
        revoke: R,
    ) -> PairingRevocation
    where
        R: FnOnce(&State, &PairingStore) -> Result<Revocation, StoreError> + Send + 'static,
    {
        let (result, save) = mpsc::channel();
        // If this does not start, it drops `result`, and `wait` reports that.
        let _ = run(&self.state, &pairings.revokes, move |state, pairings| {
            let saved = revoke(state, &pairings.store).and_then(|revocation| revocation.saved);
            let _ = result.send(match saved {
                Err(error) => RevocationSave::NotSaved(Some(error)),
                Ok(()) => match reopen() {
                    Ok(directory) if pairings.store.is_directory(&directory) == Ok(true) => {
                        RevocationSave::Saved
                    }
                    _ => RevocationSave::DirectoryReplaced,
                },
            });
        });
        PairingRevocation { found, save }
    }

    fn listen_with_pairings(
        listener: TcpListener,
        state: Arc<State>,
        tls: TlsAcceptor,
    ) -> Result<Self, PairingStartError> {
        let address = listener.local_addr()?;
        let mut service = Self::listen(listener, address, Arc::clone(&state), tls)?;
        service.pairing_keeper = Some(Keeper::start(&state, KEEP_INTERVAL)?);
        Ok(service)
    }
}

fn close_sockets(state: &State, authority: &LanAuthority) {
    state
        .app
        .invalidate(|id, revision| !authority.has_binding(id, revision));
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
        revokes: Arc::new(Semaphore::new(REVOKE_SLOTS)),
    });
    Ok(Arc::new(state))
}
