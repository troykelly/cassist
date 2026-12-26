//! Keeps the player controllers of one service in a `PairingStore`.

use super::{
    home,
    http::{PairingRequest, Problem},
    networks::{Networks, RefusedFrom},
    ws, Identity, LocalService, PlayerLink, State, WebName, ANSWER_TIME,
};
use crate::cards::Cards;
use crate::lan::{
    AccessReason, AccessRefused, AccessState, BrowserCode, ClockSample, CodeFrom, CodeRefused,
    ControllerId, GrantId, LanAuthority, PairedController, PairingError, PairingStore, Permission,
    RedeemError, Removals, Revocation, StoreError,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::{
    fmt, io,
    net::{IpAddr, SocketAddr, TcpListener},
    os::fd::OwnedFd,
    sync::{
        mpsc::{self, RecvTimeoutError},
        Arc, Mutex, PoisonError, Weak,
    },
    thread,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{watch, Notify, OwnedSemaphorePermit, Semaphore},
    time::timeout,
};
use tokio_rustls::TlsAcceptor;
use zeroize::Zeroizing;

#[cfg(test)]
pub(super) mod tests;

/// Redemptions that may wait for the disk at once. A disk that hangs keeps this
/// many threads, and the connections stay free for everything else.
const REDEEM_SLOTS: usize = 2;
/// How long a client waits for its pairing to be saved. Shorter than the time
/// for an answer, so that it still gets one. The save goes on.
const REDEEM_WAIT: Duration = Duration::from_secs(3);
/// How long a client with a right code first waits for one of the slots.
const PLACE_WAIT: Duration = Duration::from_secs(1);
const _: () = assert!(
    REDEEM_WAIT.as_secs() + PLACE_WAIT.as_secs() < ANSWER_TIME.as_secs(),
    "a client must get its 503 before its connection ends"
);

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
                            pairings.confirm_removals(&state);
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
    /// `service` is how the service itself ended.
    pub(super) fn stop(self, state: &Arc<State>, service: io::Result<()>) -> io::Result<()> {
        let end = Instant::now() + STOP_WAIT;
        let _ = self.stop.send(());
        let stopped = self.stopped.into_inner();
        let stopped = stopped.unwrap_or_else(PoisonError::into_inner);
        let save = match stopped.recv_timeout(STOP_WAIT) {
            Ok(saved) => saved.err().map(ShutdownSaveError::Failed),
            Err(_) => Some(ShutdownSaveError::NotConfirmed),
        };
        // Threads that still redeem, revoke or end keep the directory locked.
        let directory_in_use = loop {
            if Arc::strong_count(state) == 1 {
                break false;
            }
            if Instant::now() >= end {
                break true;
            }
            thread::sleep(Duration::from_millis(5));
        };
        let error = PairingShutdownError {
            service: service.err(),
            save,
            directory_in_use,
        };
        if error.service.is_none() && error.save.is_none() && !directory_in_use {
            return Ok(());
        }
        Err(io::Error::new(error.kind(), error))
    }
}

/// Why the last save of a shutdown does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownSaveError {
    Failed(StoreError),
    /// It did not end in time, or its thread failed. It may still succeed.
    NotConfirmed,
}

/// What went wrong in a shutdown with stored pairings. Each part is separate:
/// the save can fail and leave the directory free, or the other way round.
#[derive(Debug)]
pub struct PairingShutdownError {
    /// How the service itself failed.
    pub service: Option<io::Error>,
    /// Only what was not saved before is at risk, such as a revocation.
    pub save: Option<ShutdownSaveError>,
    /// Work that still runs keeps the directory locked, until it or this
    /// process ends. A start before that fails with `pairing_store_in_use`.
    pub directory_in_use: bool,
}

impl PairingShutdownError {
    fn kind(&self) -> io::ErrorKind {
        match (&self.service, self.save) {
            (Some(error), _) => error.kind(),
            (None, Some(ShutdownSaveError::Failed(_))) if !self.directory_in_use => {
                io::ErrorKind::Other
            }
            _ => io::ErrorKind::TimedOut,
        }
    }
}

impl fmt::Display for PairingShutdownError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("local service shutdown incomplete:")?;
        if self.service.is_some() {
            f.write_str(" service failed;")?;
        }
        match self.save {
            Some(ShutdownSaveError::Failed(error)) => write!(f, " {error};")?,
            Some(ShutdownSaveError::NotConfirmed) => f.write_str(" save not confirmed;")?,
            None => {}
        }
        if self.directory_in_use {
            f.write_str(" directory still in use;")?;
        }
        Ok(())
    }
}

impl std::error::Error for PairingShutdownError {}

type Reopen = dyn Fn() -> io::Result<OwnedFd> + Send + Sync;

pub(super) struct Pairings {
    store: PairingStore,
    redeems: Arc<Semaphore>,
    revokes: Arc<Semaphore>,
    /// The pairings that are being saved: at most one for each grant.
    saves: Mutex<Vec<Weak<Save>>>,
    failed_pairing: Mutex<Option<RedeemError>>,
    /// Opens the directory again by its path, to check that a restart finds a save.
    reopen: std::sync::OnceLock<Box<Reopen>>,
    /// Told while the certificate is not valid by the clock.
    unfit: Notify,
    /// The certificate begins later than now, although the clock can be right.
    early: Notify,
    /// Tests set this, as they cannot change the clock.
    #[cfg(test)]
    pretend_unfit: std::sync::atomic::AtomicBool,
    /// How long the thread of a pairing goes on after its result is known.
    #[cfg(test)]
    stays: Mutex<Duration>,
}

/// Whether a thread has failed while it changed the pairings. Nobody gets in then, and only
/// a new start helps, which reads them from the disk again. The owner of the service starts
/// it again if it ends, and `Removals` keeps out who was removed.
pub(super) fn needs_a_new_start(state: &State) -> bool {
    state.pairings.is_some() && state.authority.is_poisoned()
}

/// Called with the regular maintenance. Requests are refused while the
/// certificate is not valid, for example if it was made while the clock was
/// ahead. Only a new start can replace it.
pub(super) fn check_certificate(state: &State) {
    if let Some(pairings) = &state.pairings {
        if !pairings.certificate_fits(state) {
            pairings.unfit.notify_one();
        }
        let from = state.identity.validity().0;
        let is_early = ClockSample::now().is_ok_and(|now| {
            now.unix_seconds >= crate::BUILT
                && i64::try_from(now.unix_seconds).is_ok_and(|now| now < from)
        });
        if is_early {
            pairings.early.notify_one();
        }
    }
}

impl Pairings {
    /// Whether what was just saved is where a restart will look. If so, the removals in it
    /// are done.
    fn place_of(&self, state: &State, directory: io::Result<OwnedFd>) -> RevocationSave {
        let confirm = |directory| self.store.confirm_removals(&state.authority, &directory);
        match directory.map(confirm) {
            Ok(Ok(true)) => RevocationSave::Saved,
            _ => RevocationSave::DirectoryReplaced,
        }
    }

    /// Another save, such as that of a new pairing, can have taken a removal along. Opens
    /// nothing if there is none.
    fn confirm_removals(&self, state: &State) {
        let waits = |state: &State| state.authority().is_ok_and(|a| a.has_saved_removals());
        if let Some(reopen) = self.reopen.get().filter(|_| waits(state)) {
            let _ = self.place_of(state, reopen());
        }
    }

    fn certificate_fits(&self, state: &State) -> bool {
        #[cfg(test)]
        if self
            .pretend_unfit
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return false;
        }
        ClockSample::now().is_ok_and(|now| state.identity.valid_at(now.unix_seconds))
    }

    fn note_pairing(&self, result: Result<(), RedeemError>) {
        // This one is about the request, not about the player.
        if matches!(
            result,
            Err(RedeemError::Pairing(PairingError::InvalidGrant) | RedeemError::WouldShrink)
        ) {
            return;
        }
        *self
            .failed_pairing
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = result.err();
    }
}

/// Runs `work` on its own thread. Not on the runtime: that waits for its
/// blocking tasks when it ends, so a disk that hangs would stop the shutdown.
/// The slot is free again only when the work has really ended.
fn run(
    state: &Arc<State>,
    slot: OwnedSemaphorePermit,
    work: impl FnOnce(&State, &Pairings) + Send + 'static,
) -> Result<(), Problem> {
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

fn free_slot(slots: &Arc<Semaphore>) -> Result<OwnedSemaphorePermit, Problem> {
    let slot = Arc::clone(slots).try_acquire_owned();
    slot.map_err(|_| Problem::RateLimited)
}

/// `None` until the save has ended.
type SaveResult = Option<Result<(), RedeemError>>;

/// One pairing that is being saved. Its thread owns this, so that it is gone
/// when the thread ends, however that happens.
struct Save {
    request: Arc<PairingRequest>,
    result: watch::Sender<SaveResult>,
}

/// Saves and creates the controller for a valid grant. After `Ok`, the
/// authority can replay the receipt. After the wait has ended with an error,
/// the pairing may still complete: a retry with the same nonce then gets it.
pub(super) async fn redeem(
    state: &Arc<State>,
    request: &Arc<PairingRequest>,
) -> Result<(), Problem> {
    let pairings = state.pairings.as_ref().ok_or(Problem::Unavailable)?;
    // 429 promises that the code was not used. An earlier attempt with it may have ended
    // just now, after the caller had looked. Then the caller looks again.
    let is_waiting = || {
        let for_browser = request.browser.is_some();
        let authority = state.authority()?;
        Ok::<_, Problem>(authority.is_waiting(&request.grant, for_browser))
    };
    let mut result = match start_or_join(state, request, None) {
        Err(Problem::RateLimited) if !is_waiting()? => return Ok(()),
        Err(Problem::RateLimited) => {
            // The code is right, and some clients never try again by themselves. So it
            // waits for its turn at the disk: whoever came first gets the next slot, and
            // keeps it.
            let slot = Arc::clone(&pairings.redeems).acquire_owned();
            let slot = timeout(PLACE_WAIT, slot).await;
            let slot = slot.ok().and_then(Result::ok);
            match start_or_join(state, request, slot) {
                Err(Problem::RateLimited) if !is_waiting()? => return Ok(()),
                started => started?,
            }
        }
        started => started?,
    };
    let result = match timeout(REDEEM_WAIT, result.wait_for(Option::is_some)).await {
        Ok(Ok(result)) => *result,
        _ => None,
    };
    result.ok_or(Problem::Unavailable)?.map_err(Problem::from)
}

/// A grant has at most one save. A retry waits for the one that already runs,
/// and so cannot take the place of another client. Whether its nonce is right
/// shows when the receipt is replayed.
///
/// `slot` is one that this request has waited for. Without it, a free one is needed now.
fn start_or_join(
    state: &Arc<State>,
    request: &Arc<PairingRequest>,
    slot: Option<OwnedSemaphorePermit>,
) -> Result<watch::Receiver<SaveResult>, Problem> {
    let pairings = state.pairings.as_ref().ok_or(Problem::Unavailable)?;
    let mut saves = pairings
        .saves
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // One that has ended goes away a moment later. Nobody may join it any more: its result
    // is not that of a new try.
    saves.retain(|save| {
        let save = save.upgrade();
        save.is_some_and(|save| save.result.borrow().is_none())
    });
    let grant = request.grant.expose().as_bytes();
    let same = |save: &Arc<Save>| bool::from(save.request.grant.expose().as_bytes().ct_eq(grant));
    if let Some(save) = saves.iter().filter_map(Weak::upgrade).find(same) {
        return Ok(save.result.subscribe());
    }
    let save = Arc::new(Save {
        request: Arc::clone(request),
        result: watch::Sender::new(None),
    });
    let result = save.result.subscribe();
    let entry = Arc::downgrade(&save);
    let slot = match slot {
        Some(slot) => slot,
        None => free_slot(&pairings.redeems)?,
    };
    run(state, slot, move |state, pairings| {
        let redeemed = pairings.store.redeem(
            &state.authority,
            ClockSample::now,
            &save.request.grant,
            &save.request.retry_nonce,
            &save.request.introduction,
            save.request.browser.as_ref(),
        );
        let browser = save.request.browser.as_ref();
        if redeemed.is_ok() && browser.is_some_and(|browser| browser.replaces.is_some()) {
            if let Ok(authority) = state.authority() {
                close_sockets(state, &authority);
            }
        }
        let redeemed = redeemed.map(drop);
        pairings.note_pairing(redeemed);
        save.result.send_replace(Some(redeemed));
        #[cfg(test)]
        thread::sleep(*pairings.stays.lock().unwrap());
    })?;
    saves.push(entry);
    Ok(result)
}

impl From<RedeemError> for Problem {
    fn from(error: RedeemError) -> Self {
        match error {
            RedeemError::Pairing(error) => error.into(),
            RedeemError::WouldShrink => Self::WouldShrink,
            RedeemError::NoPlace => Self::NoPlace,
            // Never 401 or 403: the grant is still good.
            // Only if nothing has changed. Otherwise nobody knows, and the same code and
            // nonce find out.
            RedeemError::NotSaved(error) if error.left_the_old() => Self::NotSaved,
            RedeemError::NotSaved(_) => Self::Unavailable,
            RedeemError::ClockBehind => Self::Unavailable,
        }
    }
}

/// Ends the pairing of whoever asks, at once, and then saves that. `None` if the save
/// still runs. If the pairing was removed before, this saves again.
pub(super) async fn end_own(
    state: &Arc<State>,
    id: ControllerId,
) -> Result<Option<RevocationSave>, Problem> {
    let pairings = state.pairings.as_ref().ok_or(Problem::Unavailable)?;
    {
        let mut authority = state.authority()?;
        authority.revoke_controller_immediately(id);
        close_sockets(state, &authority);
    }
    let (ended, mut save) = watch::channel(None);
    let slot = free_slot(&pairings.revokes);
    let started = slot.and_then(|slot| {
        run(state, slot, move |state, pairings| {
            let saved = pairings.store.save_now(&state.authority, ClockSample::now);
            let found = match (saved, pairings.reopen.get()) {
                (Err(error), _) => RevocationSave::NotSaved(Some(error)),
                (Ok(()), Some(reopen)) => pairings.place_of(state, reopen()),
                (Ok(()), None) => RevocationSave::DirectoryReplaced,
            };
            ended.send_replace(Some(found));
        })
    });
    if started.is_err() {
        return Ok(Some(RevocationSave::NotSaved(None)));
    }
    let ended = timeout(REDEEM_WAIT, save.wait_for(Option::is_some)).await;
    Ok(match ended {
        Ok(Ok(found)) => *found,
        Ok(Err(_)) => Some(RevocationSave::NotSaved(None)),
        Err(_) => None,
    })
}

/// What the owner should know about the stored pairings. Holds no secret, and
/// nothing about any client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PairingHealth {
    /// A revocation is in effect, but not saved: a restart may bring the
    /// controller back. Also set while its save still runs. After a failed
    /// pairing it can stand for a controller whose token nobody received.
    pub unsaved_removal: bool,
    /// Why the save that ended last failed, until one succeeds. Says nothing
    /// about a save that still runs: see `saving_for`.
    pub save_error: Option<StoreError>,
    /// How long the save that runs now has been running, also one that the
    /// service makes by itself. More than a few seconds mean a hanging disk.
    pub saving_for: Option<Duration>,
    /// A save panicked. Pairings and revocations are no longer saved, and no
    /// retry helps: start the player again.
    pub restart_needed: bool,
    /// Pairings and revocations that wait for the disk now, are being saved, or
    /// check the directory after their save. Does not count what the service
    /// saves by itself. If this stays above zero while `saving_for` is `None`,
    /// opening the directory again hangs, which is a storage fault too.
    pub waiting: usize,
    /// New pairings are refused until the clock is corrected.
    pub clock_behind: bool,
    /// Why the last pairing failed on this side, until one succeeds, for
    /// example a full disk, a wrong clock or no free place.
    pub failed_pairing: Option<RedeemError>,
}

/// Whether a revocation will survive a restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevocationSave {
    Saved,
    /// A restart may bring the controller back. The save is tried again within
    /// a minute, and at once if the revocation is repeated. Neither helps if
    /// `PairingHealth::restart_needed` is set. `None` means that no save was
    /// tried, because too many revocations already wait for the disk, or that
    /// its thread failed.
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
    /// caller has made durable. It belongs to this TLS key: with another one,
    /// the store refuses to open. It follows another origin, but no client does
    /// so by itself: its owner has to enter the new one there.
    ///
    /// This blocks on the disk, without a limit. Call it on a thread that may
    /// wait, and do not call it again while an earlier call still runs. End the
    /// service with `shutdown`, or a restart may find the directory in use.
    ///
    /// Without `player` the service works, and has no player to show. Lend the same
    /// link again if the service is started again in this process.
    pub fn bind_with_pairings(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        directory: OwnedFd,
        player: Option<&PlayerLink>,
    ) -> Result<Self, PairingStartError> {
        Self::start_stored(
            address,
            origin,
            leaf,
            key,
            directory,
            player,
            Arc::default(),
            &Arc::default(),
            |_| TcpListener::bind(address),
        )
    }

    /// Like `bind_with_pairings`, on a listener that is already open, such as
    /// one that systemd passed. `start` says what the listener must be.
    pub fn start_with_pairings(
        listener: TcpListener,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        directory: OwnedFd,
        player: Option<&PlayerLink>,
    ) -> Result<Self, PairingStartError> {
        let address = listener.local_addr()?;
        Self::start_stored(
            address,
            origin,
            leaf,
            key,
            directory,
            player,
            Arc::default(),
            &Arc::default(),
            |_| Ok(listener),
        )
    }

    /// Opens the store, and only then asks for the listener on `address`. So
    /// its owner can use it until the disk has answered. `listener` is told
    /// what `PairingStore::moved_with` says. The new origin is saved by then, so
    /// no later start says it again.
    #[allow(
        clippy::too_many_arguments,
        reason = "each has its own type and meaning"
    )]
    pub(crate) fn start_stored(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        directory: OwnedFd,
        player: Option<&PlayerLink>,
        web: Arc<WebName>,
        removals: &Arc<Removals>,
        listener: impl FnOnce(Option<u32>) -> io::Result<TcpListener>,
    ) -> Result<Self, PairingStartError> {
        let key = Zeroizing::new(key);
        let (identity, tls) = Identity::configure_with(address, origin, leaf, &key, web)?;
        let state = open(identity, directory, given(player), removals)?;
        let pairings = state.pairings.as_ref();
        let moved_with = pairings.and_then(|pairings| pairings.store.moved_with());
        Self::listen_with_pairings(listener(moved_with)?, state, tls)
    }

    /// Like `start_stored`, on every address of this computer. `listener` must be open on
    /// all of them. Only who is at home by `cards` gets in, and `show` says which
    /// addresses answer. `origin` is for the store alone.
    #[allow(
        clippy::too_many_arguments,
        reason = "each has its own type and meaning"
    )]
    pub(crate) fn start_everywhere(
        everywhere: Everywhere,
        leaf: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        directory: OwnedFd,
        player: Option<&PlayerLink>,
        web: Arc<WebName>,
        removals: &Arc<Removals>,
        listener: impl FnOnce(Option<u32>) -> io::Result<TcpListener>,
    ) -> Result<Self, PairingStartError> {
        let key = Zeroizing::new(key);
        let certified = everywhere.certified;
        let origin = format!("https://{certified}");
        let (identity, tls) = Identity::configure_with(certified, &origin, leaf, &key, web)?;
        let identity = identity.everywhere(&tls);
        identity.show(everywhere.leaves, everywhere.own)?;
        let player = given(player);
        let mut state = open_at(identity, &everywhere.origin, directory, player, removals)?;
        state.cards = Some(everywhere.cards);
        state.added.send_replace(everywhere.added.ranges());
        let pairings = state.pairings.as_ref();
        let moved_with = pairings.and_then(|pairings| pairings.store.moved_with());
        Self::listen_with_pairings(listener(moved_with)?, Arc::new(state), tls)
    }

    /// See `Identity::show`. Open connections go on.
    pub(crate) fn show(
        &self,
        leaves: Vec<(IpAddr, CertificateDer<'static>)>,
        own: Option<IpAddr>,
    ) -> io::Result<()> {
        self.state.identity.show(leaves, own)
    }

    /// The addresses that answer now, with their certificates. Empty for a service on one
    /// address.
    pub(crate) fn shown(&self) -> Vec<(IpAddr, CertificateDer<'static>)> {
        self.state.identity.shown()
    }

    /// Where a new device finds this engine now. `None` without a private address.
    pub(crate) fn handoff_origin(&self) -> Option<String> {
        self.state.identity.handoff_origin()
    }

    /// The networks that count as home besides the own ones, from now on. Connections from
    /// one that is gone end at once.
    pub(crate) fn let_in(&self, added: &Networks) {
        self.state.added.send_replace(added.ranges());
    }

    /// Whose connections would end with these networks: the senders.
    #[allow(dead_code, reason = "for the operations of the owner's page")]
    pub(crate) fn would_lose(&self, added: &Networks) -> Vec<SocketAddr> {
        self.state.would_lose(&added.ranges())
    }

    /// From where senders were refused in the last day, the latest first.
    #[allow(dead_code, reason = "for the operations of the owner's page")]
    pub(crate) fn refused_senders(&self) -> Vec<RefusedFrom> {
        let now = ClockSample::now().map_or(0, |now| now.unix_seconds);
        let mut refused = self
            .state
            .refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        refused.list(now)
    }

    /// Whether neighbours with only a public IPv6 address are refused because of the public
    /// IPv4 address of this computer.
    pub(crate) fn shuts_out_neighbours(cards: &Cards) -> bool {
        home::shuts_out_neighbours(cards)
    }

    /// The address in the certificate that `renew_certificate` replaces, and when that
    /// begins and ends.
    pub(crate) fn own_certificate(&self) -> (IpAddr, (i64, i64)) {
        let identity = &self.state.identity;
        (identity.own_address(), identity.own_validity())
    }

    /// Whether the certificate is valid now. If not, every request is refused.
    pub(crate) fn certificate_fits(&self) -> bool {
        let pairings = self.state.pairings.as_ref();
        pairings.is_none_or(|pairings| pairings.certificate_fits(&self.state))
    }

    /// Returns once the certificate is not valid. That can take a second to
    /// notice. Start the service again then, with a new one for the same key.
    pub(crate) async fn certificate_unfit(&self) {
        match &self.state.pairings {
            Some(pairings) => pairings.unfit.notified().await,
            None => std::future::pending().await,
        }
    }

    /// Returns once the certificate begins later than now: it was made while the clock
    /// was ahead, and devices refuse it. That can take a second to notice.
    pub(crate) async fn certificate_early(&self) {
        match &self.state.pairings {
            Some(pairings) => pairings.early.notified().await,
            None => std::future::pending().await,
        }
    }

    #[cfg(test)]
    pub(crate) fn pretend_certificate_unfit(&self) {
        let pairings = self.state.pairings.as_ref().unwrap();
        let unfit = &pairings.pretend_unfit;
        unfit.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether paired devices can use the player. Until then, give nobody a
    /// code: the device would be paired, and could do nothing.
    pub(crate) fn offers_player(&self) -> bool {
        self.state.local_player.has_player()
    }

    /// Trusted process owner only. Makes the short code for one browser, and ends the
    /// browser code before it. With `only_first`, only if there never was a pairing.
    pub(crate) fn issue_browser_code(
        &self,
        permission: Permission,
        only_first: bool,
    ) -> Result<BrowserCode, CodeRefused> {
        let mut authority = self.state.authority()?;
        let now = self.may_issue()?;
        let from = CodeFrom::Engine;
        let code = authority.issue_browser_code(now, permission, from, only_first)?;
        Ok(self.give(&mut authority, code)?)
    }

    /// Hands a new code out, unless the service ends just now.
    fn give(
        &self,
        authority: &mut LanAuthority,
        code: BrowserCode,
    ) -> Result<BrowserCode, PairingError> {
        let id = code.id;
        let given = self.with_owner_release(|| code);
        if given.is_none() {
            authority.revoke_grant_immediately(id);
        }
        given.ok_or(PairingError::Unavailable)
    }

    /// How to open the directory of the pairings again. Only the first call counts.
    /// Without it, no removal by a device itself is called saved.
    pub(crate) fn reopens_with(
        &self,
        reopen: impl Fn() -> io::Result<OwnedFd> + Send + Sync + 'static,
    ) {
        if let Some(pairings) = &self.state.pairings {
            let _ = pairings.reopen.set(Box::new(reopen));
        }
    }

    /// Those that were removed, but may come back at a restart, and then the paired ones.
    /// In one moment, so that nobody is missing in both. Never waits for the disk.
    pub(crate) fn all_controllers(
        &self,
    ) -> Result<(Vec<PairedController>, Vec<PairedController>), PairingError> {
        let authority = self.state.authority()?;
        Ok((
            authority.removed_controllers(),
            authority.paired_controllers(),
        ))
    }

    /// Whether a client was ever paired here, also if it is gone. Never waits for the
    /// disk.
    pub(crate) fn ever_paired(&self) -> Result<bool, PairingError> {
        Ok(self.state.authority()?.ever_paired())
    }

    /// For the page for administrators in Home Assistant. Never waits for the disk.
    pub(crate) fn access(&self) -> Result<AccessState, PairingError> {
        let mut authority = self.state.authority()?;
        let now = self.may_issue()?;
        authority.access(now)
    }

    /// The code that this page shows. The reason is checked in the same step.
    pub(crate) fn issue_access_code(
        &self,
        reason: AccessReason,
    ) -> Result<BrowserCode, AccessRefused> {
        let mut authority = self.state.authority()?;
        let now = self.may_issue()?;
        let code = authority.issue_access_code(now, reason)?;
        Ok(self.give(&mut authority, code)?)
    }

    /// The highest number that a pairing was ever given, or 0. Lower ones that
    /// are not listed are gone, or were never saved. Never waits for the disk.
    pub fn last_pairing_number(&self) -> Result<u32, PairingError> {
        Ok(self.state.authority()?.last_pairing_number())
    }

    /// Until the result is dropped, the disk seems to hang, as for a thread that
    /// waits for it. Keeps no reference to the service itself.
    #[cfg(test)]
    pub(crate) fn hang_disk(&self) -> mpsc::Sender<()> {
        let state = Arc::clone(&self.state);
        let (hangs, is_hanging) = mpsc::channel();
        let (release, released) = mpsc::channel();
        thread::spawn(move || {
            let held = state.pairings.as_ref().unwrap().store.hold_disk();
            hangs.send(()).unwrap();
            let _ = released.recv();
            drop(held);
        });
        is_hanging.recv_timeout(Duration::from_secs(20)).unwrap();
        release
    }

    /// As if the clock had been this far ahead until now.
    #[cfg(test)]
    pub(crate) fn pretend_clock_was_ahead(&self, by: Duration) {
        // Sampled under the lock, or the service might read a later time first.
        let mut authority = self.state.authority().unwrap();
        let mut ahead = ClockSample::now().unwrap();
        ahead.unix_seconds += by.as_secs();
        authority.maintain(ahead).unwrap();
    }

    /// Each save stops once it has begun, until the result is dropped.
    #[cfg(test)]
    pub(crate) fn pause_saves(&self) -> mpsc::Sender<()> {
        self.state.pairings.as_ref().unwrap().store.pause_saves()
    }

    /// Makes the service end by itself, with an error, within about a second.
    #[cfg(test)]
    pub(crate) fn fail_soon(&self) {
        let fails = &self.state.fails;
        fails.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The stored controllers, newest first, without any secret. Never waits
    /// for the disk. A pairing that is still being saved is not in it yet.
    pub fn paired_controllers(&self) -> Result<Vec<PairedController>, PairingError> {
        Ok(self.state.authority()?.paired_controllers())
    }

    /// The state of the stored pairings, for the owner. Never waits for the
    /// disk. An error means that pairings are not stored, that the clock cannot
    /// be read, or that the service failed and must be started again.
    pub fn pairing_health(&self) -> Result<PairingHealth, PairingError> {
        let pairings = self.pairings()?;
        let clock_behind = pairings
            .store
            .clock_behind(&self.state.authority, ClockSample::now)
            .map_err(|_| PairingError::Unavailable)?;
        let failed_pairing = *pairings
            .failed_pairing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let free = pairings.redeems.available_permits() + pairings.revokes.available_permits();
        let restart_needed = pairings.store.is_broken();
        let authority = self.state.authority()?;
        let saving_since = authority.saving_since().filter(|_| !restart_needed);
        Ok(PairingHealth {
            unsaved_removal: authority.removal_unsaved(),
            save_error: authority.save_error(),
            saving_for: saving_since.map(|since| since.elapsed()),
            restart_needed,
            waiting: (REDEEM_SLOTS + REVOKE_SLOTS).saturating_sub(free),
            clock_behind,
            failed_pairing,
        })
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

    /// Saves everything again, and revokes nothing. For an owner who repeats a
    /// removal that was not saved. Offer it only while `paired_controllers` no
    /// longer names that controller: if it does, for example after a restart,
    /// revoke it again instead. `found` is false.
    pub fn save_pairings(
        &self,
        reopen: impl FnOnce() -> io::Result<OwnedFd> + Send + 'static,
    ) -> Result<PairingRevocation, PairingError> {
        let pairings = self.pairings()?;
        Ok(
            self.save_revocation(pairings, false, reopen, move |state, store| {
                Ok(Revocation {
                    found: false,
                    saved: store.save_now(&state.authority, ClockSample::now),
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
        let slot = free_slot(&pairings.revokes);
        let _ = slot.and_then(|slot| {
            run(&self.state, slot, move |state, pairings| {
                let saved = revoke(state, &pairings.store).and_then(|revocation| revocation.saved);
                let _ = result.send(match saved {
                    Err(error) => RevocationSave::NotSaved(Some(error)),
                    Ok(()) => pairings.place_of(state, reopen()),
                });
            })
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

/// What a service on every address needs to know.
pub(crate) struct Everywhere {
    pub(crate) cards: watch::Receiver<Cards>,
    /// The address in the certificate that the service starts with, which need not be here
    /// any more, and the port.
    pub(crate) certified: SocketAddr,
    pub(crate) leaves: Vec<(IpAddr, CertificateDer<'static>)>,
    pub(crate) own: Option<IpAddr>,
    pub(crate) origin: String,
    pub(crate) added: Networks,
}

fn given(player: Option<&PlayerLink>) -> ws::LocalPlayer {
    player.map_or_else(ws::LocalPlayer::none, PlayerLink::lend)
}

fn close_sockets(state: &State, authority: &LanAuthority) {
    state
        .app
        .invalidate(|id, revision| !authority.has_binding(id, revision));
}

fn open(
    identity: Identity,
    directory: OwnedFd,
    player: ws::LocalPlayer,
    removals: &Arc<Removals>,
) -> Result<Arc<State>, PairingStartError> {
    let origin = identity.origin.clone();
    open_at(identity, &origin, directory, player, removals).map(Arc::new)
}

fn open_at(
    identity: Identity,
    origin: &str,
    directory: OwnedFd,
    player: ws::LocalPlayer,
    removals: &Arc<Removals>,
) -> Result<State, PairingStartError> {
    let mut pin = [0; 32];
    let decoded = URL_SAFE_NO_PAD.decode_slice(&identity.pin, &mut pin);
    if decoded.ok() != Some(pin.len()) {
        return Err(io::Error::other("invalid local identity pin").into());
    }
    let now = ClockSample::now()?;
    let (authority, store) = PairingStore::open_after(directory, origin, pin, now, removals)?;
    // One instance for the store, sessions and clients alike.
    let instance = store.instance();
    let mut state = State::with_authority(identity, instance, authority, None, None, None, player)?;
    state.pairings = Some(Pairings {
        store,
        redeems: Arc::new(Semaphore::new(REDEEM_SLOTS)),
        revokes: Arc::new(Semaphore::new(REVOKE_SLOTS)),
        saves: Mutex::default(),
        failed_pairing: Mutex::default(),
        reopen: std::sync::OnceLock::new(),
        unfit: Notify::new(),
        early: Notify::new(),
        #[cfg(test)]
        pretend_unfit: false.into(),
        #[cfg(test)]
        stays: Mutex::default(),
    });
    Ok(state)
}
