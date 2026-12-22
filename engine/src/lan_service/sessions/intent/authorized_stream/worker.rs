//! The private, serialized owner loop. No constructor selects a device, route,
//! clock provider or socket. Caller must supply already-authorized resources.
use super::*;
use crate::{
    broadcast_clock::ptp::{Admission, Capture},
    file_source::RetainedUrlWave,
    session::reservation::{
        DecodeJob, Decoded, HandoffFence, SeekApply, SeekReady, SeekWork, StreamPoll, SwitchGate,
        SwitchWork,
    },
    url_source::FixedHttpsWave,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};
#[cfg(test)]
use std::time::Duration;
use tokio::sync::mpsc;

#[cfg(target_os = "linux")]
mod timer;

/// Linux semantic checks read the capture's actual CLOCK_MONOTONIC domain, and
/// packet alarms wait in it. Instant is only an authority-deadline conversion,
/// never a clock input.
///
/// No other platform has a production schedule. Their fixtures use Tokio's
/// timer, whose whole-millisecond rounding cannot pace 1 ms packets.
#[cfg(target_os = "linux")]
pub(super) struct Monotonic {
    // None is sticky loss. Zero is a valid first sample or initial baseline.
    last: std::cell::Cell<Option<u64>>,
    // One descriptor per stream, closed with this owner after the paced loop.
    timer: std::cell::OnceCell<timer::Timer>,
}

/// A local scheduling conversion, not a PHC or programme correlation. Reject
/// excessive preemption rather than silently stretching a packet deadline.
#[cfg(target_os = "linux")]
const MAX_BRACKET_NS: u64 = 50_000;

#[cfg(target_os = "linux")]
fn bracket(
    mut read: impl FnMut() -> Option<u64>,
    instant: impl FnOnce() -> Instant,
) -> Option<(Instant, u64, u64)> {
    let lower = read()?;
    let anchor = instant();
    let upper = read()?;
    (upper.checked_sub(lower)? <= MAX_BRACKET_NS).then_some((anchor, lower, upper))
}

#[cfg(target_os = "linux")]
impl Monotonic {
    pub(super) fn new() -> Self {
        Self {
            last: Some(0).into(),
            timer: std::cell::OnceCell::new(),
        }
    }

    async fn expired(&self, deadline: u64) -> io::Result<()> {
        let timer = self.timer.get().ok_or(io::ErrorKind::NotConnected)?;
        let now = self.now().ok_or(io::ErrorKind::Other)?;
        timer.expired(now, deadline).await
    }

    fn checked(&self, value: Option<u64>) -> Option<u64> {
        let value = value.filter(|now| self.last.get().is_some_and(|last| *now >= last));
        self.last.set(value);
        value
    }
}

// Keep the historical synthetic-clock real-timer cost probe test-only.
#[cfg(test)]
pub(super) struct ProbeSchedule {
    origin: Instant,
    origin_ns: u64,
}

#[cfg(test)]
impl ProbeSchedule {
    pub(super) fn new(origin: Instant, origin_ns: u64) -> Self {
        Self { origin, origin_ns }
    }
}

// Monomorphized: production uses the concrete Linux clock and biased select;
// a fixture can choose event readiness in a synthetic time domain.
pub(super) trait Schedule {
    type Alarm: Copy;
    /// Acquire the alarm inside the worker's runtime, before the first packet.
    /// Failure ends the stream; there is no coarser fallback.
    fn open(&self) -> io::Result<()> {
        Ok(())
    }
    fn now(&self) -> Option<u64>;
    fn sample(&self) -> Option<(Instant, u64, u64)>;
    fn at(&self, value: u64) -> Option<Self::Alarm>;
    fn loaned(&self) {}
    fn completed(&self) {}
    #[cfg(test)]
    fn seek_wait_ready(&self) -> bool {
        false
    }
    #[cfg(test)]
    fn hold_seek_publication(&self) -> bool {
        false
    }
    #[cfg(test)]
    fn before_seek_publish(&self) {}
    #[cfg(test)]
    fn after_seek_publish(&self, _result: &Result<u64, Problem>) {}
    #[cfg(test)]
    fn seek_prepared(&self, _result: Result<(), &Problem>) {}
    #[cfg(test)]
    fn seek_staged(&self, _ready: bool) {}
    #[cfg(test)]
    fn url_stage_observer(&self) -> Option<std::sync::mpsc::Sender<bool>> {
        None
    }
    #[cfg(test)]
    fn url_owner_took_observer(&self) -> Option<std::sync::mpsc::Sender<()>> {
        None
    }
    #[cfg(test)]
    fn before_seek_apply(&self) {}
    #[cfg(test)]
    fn seek_now(&self) -> Instant {
        Instant::now()
    }
    #[cfg(test)]
    fn seek_authority_sample(&self) -> Result<ClockSample, crate::lan::PairingError> {
        ClockSample::now()
    }
    async fn wait<'a>(
        &self,
        fence: &HandoffFence,
        captures: &mut ClockInbox,
        decoded: &mut mpsc::Receiver<Decoded<'a>>,
        alarm: Self::Alarm,
    ) -> Wake<'a>;
}

#[cfg(target_os = "linux")]
impl Schedule for Monotonic {
    /// Absolute CLOCK_MONOTONIC nanoseconds, exactly as the stream asked.
    type Alarm = u64;

    fn open(&self) -> io::Result<()> {
        if self.timer.get().is_none() {
            let _ = self.timer.set(timer::Timer::new()?);
        }
        Ok(())
    }

    fn now(&self) -> Option<u64> {
        self.checked(crate::broadcast_clock::ptp::linux::sample::monotonic_ns().ok())
    }

    fn sample(&self) -> Option<(Instant, u64, u64)> {
        let result = bracket(|| self.now(), Instant::now);
        if result.is_none() {
            self.last.set(None);
        }
        result
    }

    fn at(&self, value: u64) -> Option<Self::Alarm> {
        Some(value)
    }

    async fn wait<'a>(
        &self,
        fence: &HandoffFence,
        captures: &mut ClockInbox,
        decoded: &mut mpsc::Receiver<Decoded<'a>>,
        alarm: Self::Alarm,
    ) -> Wake<'a> {
        wait(fence, captures, decoded, self.expired(alarm)).await
    }
}

#[cfg(test)]
impl Schedule for ProbeSchedule {
    type Alarm = tokio::time::Instant;
    fn now(&self) -> Option<u64> {
        self.origin_ns
            .checked_add(u64::try_from(self.origin.elapsed().as_nanos()).ok()?)
    }

    fn sample(&self) -> Option<(Instant, u64, u64)> {
        let now = self.now()?;
        Some((Instant::now(), now, now))
    }

    fn at(&self, value: u64) -> Option<tokio::time::Instant> {
        Some(
            self.origin
                .checked_add(Duration::from_nanos(value.checked_sub(self.origin_ns)?))?
                .into(),
        )
    }

    async fn wait<'a>(
        &self,
        fence: &HandoffFence,
        captures: &mut ClockInbox,
        decoded: &mut mpsc::Receiver<Decoded<'a>>,
        alarm: Self::Alarm,
    ) -> Wake<'a> {
        wait(fence, captures, decoded, async {
            tokio::time::sleep_until(alarm).await;
            Ok(())
        })
        .await
    }
}

pub(super) struct ClockInput {
    events: mpsc::Sender<Capture>,
    fence: Arc<HandoffFence>,
}

pub(super) struct ClockInbox {
    events: mpsc::Receiver<Capture>,
    fence: Arc<HandoffFence>,
}

impl ClockInput {
    pub(super) fn submit(&self, capture: Capture) -> bool {
        if self.events.try_send(capture).is_err() {
            self.fence.revoke();
            return false;
        }
        true
    }

    #[cfg(test)]
    pub(super) async fn owner_closed(&self) {
        self.events.closed().await;
    }
}

impl Drop for ClockInput {
    fn drop(&mut self) {
        self.fence.revoke();
    }
}

#[derive(Debug)]
pub(super) enum End {
    Finished,
    Retired,
    CollectorLost,
    ClockExpired,
    Stream(StreamError),
    DecoderLost,
    InvalidAlarm,
    MonotonicLost,
}

fn stream_end(error: StreamError) -> End {
    match error {
        StreamError::MonotonicLost => End::MonotonicLost,
        StreamError::Commit(crate::session::reservation::FirstBlockError::Revoked) => End::Retired,
        other => End::Stream(other),
    }
}

fn invalidate(clock: &mut BroadcastClock, admission: &Admission, schedule: &impl Schedule) {
    if let Some(now) = schedule.now() {
        let _ = admission.lost(clock, now);
    } else {
        let _ = clock.monotonic_lost(admission.epoch());
    }
}

#[derive(Default, Debug)]
pub(super) struct Cost {
    pub(super) polls: u64,
    pub(super) captures: u64,
    pub(super) packets: u64,
    pub(super) decode_loans: u64,
    pub(super) timer_wakes: u64,
}

pub(super) struct SeekOnce<'a, Commit> {
    pub(super) programme: u64,
    pub(super) work: MappingWork<'a>,
    pub(super) deadline: Instant,
    pub(super) commit: Commit,
}

pub(super) enum MappingWork<'a> {
    Seek(SeekWork<'a>),
    Url {
        work: SwitchWork<'a>,
        policy: FixedHttpsWave,
        gate: Arc<SwitchGate>,
    },
}

impl<'a> MappingWork<'a> {
    fn gate(&self) -> Option<Arc<SwitchGate>> {
        match self {
            Self::Seek(_) => None,
            Self::Url { gate, .. } => Some(Arc::clone(gate)),
        }
    }

    fn stage(
        self,
        cancel: &AtomicBool,
        fence: &HandoffFence,
        deadline: Instant,
        escrow: &Mutex<Option<Arc<RetainedUrlWave>>>,
        parked: &OnceLock<tokio::runtime::Runtime>,
    ) -> Result<SeekReady<'a>, ()> {
        match self {
            Self::Seek(work) => work.stage(cancel, deadline).map_err(|_| ()),
            Self::Url { work, policy, gate } => {
                let cancelled =
                    || cancel.load(Ordering::Acquire) || fence.revoked() || !gate.pending();
                if cancelled() || Instant::now() >= deadline {
                    return Err(());
                }
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_io()
                    .enable_time()
                    .build()
                    .map_err(|_| ())?;
                // Park before any waker exists, so every later return, error
                // or unwind leaves the driver to the caller's teardown.
                let runtime = parked.get_or_init(|| runtime);
                // The owner signals this separate pending-only gate on
                // retirement. It remains the sole physical fence waiter.
                let body = runtime
                    .block_on(policy.retain(deadline, gate.cancelled()))
                    .map_err(|_| ())?;
                if cancelled() || Instant::now() >= deadline {
                    return Err(());
                }
                let ready = work
                    .stage(Arc::clone(&body), cancel, deadline)
                    .map_err(|_| ())?;
                if cancelled() || Instant::now() >= deadline {
                    return Err(());
                }
                // Keep one reference outside the owner and result slot. A
                // rejected or installed body must never be finally freed in
                // a packet callback, even if the publisher has exited.
                *escrow.lock().map_err(|_| ())? = Some(body);
                Ok(ready)
            }
        }
    }
}

fn take_locked<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

/// Helper thread only, after publishing a staged body. Exactly one side takes
/// the result slot. While the owner has it, `escrow` must outlive every value
/// on the paced stack, so only `settled` permits its release. Cancellation or
/// expiry before that takes the parked result here and frees the body at once.
fn reclaim_staged<T, B>(
    runtime: &tokio::runtime::Runtime,
    gate: &SwitchGate,
    mut settled: tokio::sync::oneshot::Receiver<()>,
    deadline: Instant,
    slot: &Mutex<Option<T>>,
    escrow: &Mutex<Option<B>>,
    #[cfg(test)] owner_took: Option<&std::sync::mpsc::Sender<()>>,
) {
    let retired = runtime.block_on(async {
        tokio::select! {
            biased;
            _ = &mut settled => false,
            _ = gate.cancelled() => true,
            _ = tokio::time::sleep_until(deadline.into()) => true,
        }
    });
    if retired {
        // A no-op if already cancelled, or if the owner has just claimed.
        gate.cancel();
        if let Some(parked) = take_locked(slot) {
            drop(parked);
            drop(take_locked(escrow));
            return;
        }
        // The owner took the candidate. It may be claiming or dropping it now.
        // Tests signal from inside this wait, so no signal exists without it
        // and an escrow released any earlier is visible to the receiver.
        #[cfg(test)]
        let settled = async {
            if let Some(owner_took) = owner_took {
                let _ = owner_took.send(());
            }
            settled.await
        };
        let _ = runtime.block_on(settled);
    }
    if !gate.installed() {
        drop(take_locked(slot));
        drop(take_locked(escrow));
    }
}

fn take_ready<T>(result: &std::sync::Mutex<Option<T>>) -> Option<T> {
    // A channel can spin on a writer that reserved a position but did not
    // finish publishing. A busy slot rejects immediately, including on drop.
    result.try_lock().ok()?.take()
}

#[allow(clippy::large_enum_variant)] // One inline bounded PCM block; never box per decode.
pub(super) enum Wake<'a> {
    Retired,
    Capture(Option<Capture>),
    Alarm,
    AlarmLost,
    Decode(Option<Decoded<'a>>),
}

const _: () = assert!(std::mem::size_of::<Wake<'_>>() <= 448);

async fn wait<'a>(
    fence: &HandoffFence,
    captures: &mut ClockInbox,
    decoded: &mut mpsc::Receiver<Decoded<'a>>,
    alarm: impl std::future::Future<Output = io::Result<()>>,
) -> Wake<'a> {
    tokio::select! {
        biased;
        _ = fence.drained() => Wake::Retired,
        capture = captures.events.recv() => Wake::Capture(capture),
        expiry = alarm => expiry.map_or(Wake::AlarmLost, |()| Wake::Alarm),
        completion = decoded.recv() => Wake::Decode(completion),
    }
}

/// Script only readiness, not stream outcomes. The actual admission, packet
/// window, deadline checks and scoped decoder still run. While a loan is out,
/// this fixture chooses the timely-decode schedule (or an explicit stop), not
/// a real-time performance assertion. A missing event fails on a wall bound.
#[cfg(test)]
pub(super) struct FixtureSchedule {
    now: std::cell::Cell<u64>,
    origin: u64,
    loan: std::cell::Cell<bool>,
    early_alarms: std::cell::Cell<u8>,
    late_wake: std::cell::Cell<u64>,
    event_timeout: Duration,
    seek_ready: bool,
}

#[cfg(test)]
impl FixtureSchedule {
    pub(super) fn new(origin: u64) -> Self {
        Self::with_event_timeout(origin, Duration::from_secs(5))
    }

    pub(super) fn with_event_timeout(origin: u64, event_timeout: Duration) -> Self {
        Self {
            now: origin.into(),
            origin,
            loan: false.into(),
            early_alarms: 0.into(),
            late_wake: 0.into(),
            event_timeout,
            seek_ready: false,
        }
    }

    pub(super) fn with_early_alarms(self, count: u8) -> Self {
        self.early_alarms.set(count);
        self
    }

    /// The first alarm still in the future wakes no earlier than `at`.
    pub(super) fn with_late_wake(self, at: u64) -> Self {
        self.late_wake.set(at);
        self
    }

    pub(super) fn with_seek_ready(mut self) -> Self {
        self.seek_ready = true;
        self
    }
}

#[cfg(test)]
impl Schedule for FixtureSchedule {
    type Alarm = u64;

    fn now(&self) -> Option<u64> {
        Some(self.now.get())
    }

    fn sample(&self) -> Option<(Instant, u64, u64)> {
        let now = self.now.get();
        Some((Instant::now(), now, now))
    }

    fn at(&self, value: u64) -> Option<Self::Alarm> {
        (value >= self.origin).then_some(value)
    }

    fn loaned(&self) {
        assert!(!self.loan.replace(true));
    }

    fn completed(&self) {
        assert!(self.loan.replace(false));
    }

    fn seek_wait_ready(&self) -> bool {
        self.seek_ready
    }

    async fn wait<'a>(
        &self,
        fence: &HandoffFence,
        captures: &mut ClockInbox,
        decoded: &mut mpsc::Receiver<Decoded<'a>>,
        alarm: u64,
    ) -> Wake<'a> {
        tokio::select! {
            biased;
            _ = fence.drained() => Wake::Retired,
            capture = captures.events.recv() => Wake::Capture(capture),
            // An already due alarm retains its priority. With a loan pending,
            // choose completion before advancing to a future logical alarm.
            _ = std::future::ready(()), if alarm <= self.now.get() || !self.loan.get() => {
                let future = alarm > self.now.get();
                if future && self.early_alarms.get() != 0 {
                    self.early_alarms.set(self.early_alarms.get() - 1);
                } else {
                    let late = if future { self.late_wake.replace(0) } else { 0 };
                    self.now.set(self.now.get().max(alarm).max(late));
                }
                Wake::Alarm
            },
            completion = decoded.recv() => Wake::Decode(completion),
            _ = tokio::time::sleep(self.event_timeout) => {
                panic!("synthetic worker missing expected event at {} (alarm {alarm})", self.now.get())
            },
        }
    }
}

/// Clock queue capacity is exactly one. A producer cannot defer loss behind
/// a capture: close the registered fence immediately on any overrun/loss.
pub(super) fn clock_slot(fence: &Arc<HandoffFence>) -> (ClockInput, ClockInbox) {
    let (events, receiver) = mpsc::channel(1);
    (
        ClockInput {
            events,
            fence: Arc::clone(fence),
        },
        ClockInbox {
            events: receiver,
            fence: Arc::clone(fence),
        },
    )
}

/// Holds the committed publication and its exact lease until the scoped job
/// returns. `thread::scope` ensures no decoder or descriptor escapes on unwind.
/// No threads/tasks spawned per block; all queues are one element maximum.
pub(super) fn run<'a, Sink: FnMut(Datagram<'_>) -> io::Result<()>>(
    mut owner: Published<'a, '_, Sink>,
    clock: &mut BroadcastClock,
    admission: &Admission,
    monotonic: &impl Schedule,
    mut captures: ClockInbox,
    runtime: &tokio::runtime::Runtime,
) -> (End, Cost) {
    run_with_decoder(
        &mut owner,
        clock,
        admission,
        monotonic,
        &mut captures,
        runtime,
        DecodeJob::decode,
    )
}

/// Test can stall the decoder at the actual worker seam. Production passes the
/// concrete cancellable descriptor read, never an injected decoder selector.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_with_decoder<'a, Sink: FnMut(Datagram<'_>) -> io::Result<()>>(
    owner: &mut Published<'a, '_, Sink>,
    clock: &mut BroadcastClock,
    admission: &Admission,
    monotonic: &impl Schedule,
    captures: &mut ClockInbox,
    runtime: &tokio::runtime::Runtime,
    decode: impl Fn(DecodeJob<'a>) -> Decoded<'a> + Send,
) -> (End, Cost) {
    run_owner(
        owner,
        clock,
        admission,
        monotonic,
        captures,
        runtime,
        decode,
        None::<SeekOnce<'a, fn(&mut SeekApply<'_>)>>,
    )
}

/// The serialized owner loop, with at most one authorized change.
/// `runtime` must have I/O enabled: the Linux packet alarm is a descriptor.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_owner<'a, Sink, Commit>(
    owner: &mut Published<'a, '_, Sink>,
    clock: &mut BroadcastClock,
    admission: &Admission,
    monotonic: &impl Schedule,
    captures: &mut ClockInbox,
    runtime: &tokio::runtime::Runtime,
    decode: impl Fn(DecodeJob<'a>) -> Decoded<'a> + Send,
    seek: Option<SeekOnce<'a, Commit>>,
) -> (End, Cost)
where
    Sink: FnMut(Datagram<'_>) -> io::Result<()>,
    Commit: FnOnce(&mut SeekApply<'_>),
{
    let mut cost = Cost::default();
    let fence = Arc::clone(&owner.fence);
    if !Arc::ptr_eq(&fence, &captures.fence) {
        fence.revoke();
        owner.stream.stop();
        invalidate(clock, admission, monotonic);
        return (End::CollectorLost, cost);
    }
    let cancel_seek = AtomicBool::new(false);
    let switch_gate = seek.as_ref().and_then(|seek| seek.work.gate());
    // Dropped only after the scoped decoder, result and owner teardown, even
    // during unwind. No access on the paced path.
    let escrow = Mutex::new(None);
    // The gate and settle wakers each own a handle to the helper's runtime.
    // Keep that runtime past the scope, or a wake on the paced thread could
    // drop the last handle and close its descriptors there. Dropped here, on
    // the owner thread, only after `block_on` and both helpers have returned.
    let helper_runtime = OnceLock::new();
    let result = std::thread::scope(|scope| {
        // On unwind the owner must stop before the scoped join: this closes
        // even a loan retained by the decoder and wakes the clock producer.
        struct Close<'f, 'b, 'a, 'o, Sink: FnMut(Datagram<'_>) -> io::Result<()>> {
            fence: &'f HandoffFence,
            cancel_seek: &'f AtomicBool,
            switch_gate: Option<&'f SwitchGate>,
            owner: &'b mut Published<'a, 'o, Sink>,
        }
        impl<Sink: FnMut(Datagram<'_>) -> io::Result<()>> Drop for Close<'_, '_, '_, '_, Sink> {
            fn drop(&mut self) {
                self.fence.revoke();
                self.cancel_seek.store(true, Ordering::Release);
                if let Some(gate) = self.switch_gate {
                    gate.cancel();
                }
                self.owner.stream.stop();
            }
        }
        let close = Close {
            fence: &fence,
            cancel_seek: &cancel_seek,
            switch_gate: switch_gate.as_deref(),
            owner,
        };
        let owner = &mut *close.owner;
        let (jobs, mut work) = mpsc::channel(1);
        let (done, mut decoded) = mpsc::channel(1);
        let spawn = std::thread::Builder::new()
            .name("cassist-wav-decode".into())
            .spawn_scoped(scope, move || {
                while let Some(job) = work.blocking_recv() {
                    if done.blocking_send(decode(job)).is_err() {
                        return;
                    }
                }
            });
        if spawn.is_err() {
            return End::DecoderLost;
        }
        // No helper, extra alarm or select arm without an explicit seek.
        // Never join the helper at the candidate boundary: even on rejection
        // the loan is retained through final scoped teardown.
        #[cfg(test)]
        let mut release_publisher = None;
        // Closing this one-shot after the poll returns tells the URL helper
        // that no rejected staged value remains on the paced stack. A body
        // still parked in the slot does not wait for this signal. On
        // unwind the poll and pending slot handle drop before this sender.
        let mut settled = None;
        let mut pending = seek.and_then(|seek| {
            let result = Arc::new(std::sync::Mutex::new(None));
            let publish = Arc::clone(&result);
            let cancel = &cancel_seek;
            let work = seek.work;
            let deadline = seek.deadline;
            let escrow = &escrow;
            let helper_runtime = &helper_runtime;
            let fence = &*fence;
            let release = switch_gate.as_ref().map(|gate| {
                let (notifier, settled) = tokio::sync::oneshot::channel::<()>();
                (Arc::clone(gate), notifier, settled)
            });
            let (settle, reclaim) = match release {
                Some((gate, notifier, settled)) => (Some(notifier), Some((gate, settled))),
                None => (None, None),
            };
            #[cfg(test)]
            let hold = monotonic.hold_seek_publication();
            #[cfg(test)]
            let observed = monotonic.url_stage_observer();
            #[cfg(test)]
            let owner_took = monotonic.url_owner_took_observer();
            #[cfg(test)]
            let ready = (monotonic.seek_wait_ready() || hold).then(std::sync::mpsc::channel);
            #[cfg(test)]
            let (ready_to_notify, ready_to_wait) = ready.unzip();
            #[cfg(test)]
            let (release, hold_until) = hold.then(std::sync::mpsc::channel::<()>).unzip();
            std::thread::Builder::new()
                .name("cassist-wav-seek".into())
                .spawn_scoped(scope, move || {
                    let staged = work.stage(cancel, fence, deadline, escrow, helper_runtime);
                    let staged_ok = staged.is_ok();
                    let Ok(mut slot) = publish.lock() else { return };
                    #[cfg(test)]
                    if let Some(release) = hold_until {
                        // Signal while this exact slot is held. The production
                        // try_lock must reject even if the writer cannot resume.
                        ready_to_notify.unwrap().send(staged.is_ok()).unwrap();
                        let _ = release.recv_timeout(Duration::from_secs(5));
                        return;
                    }
                    *slot = Some(staged);
                    drop(slot);
                    #[cfg(test)]
                    if let Some(observed) = observed {
                        let _ = observed.send(staged_ok);
                    }
                    #[cfg(test)]
                    if let Some(ready) = ready_to_notify {
                        let _ = ready.send(staged_ok);
                    }
                    let reclaim = reclaim.filter(|_| staged_ok);
                    if let Some(((gate, settled), runtime)) = reclaim.zip(helper_runtime.get()) {
                        reclaim_staged(
                            runtime,
                            &gate,
                            settled,
                            deadline,
                            &publish,
                            escrow,
                            #[cfg(test)]
                            owner_took.as_ref(),
                        );
                    }
                })
                .ok()?;
            settled = settle;
            #[cfg(test)]
            {
                if let Some(ready) = ready_to_wait {
                    let staged = ready
                        .recv_timeout(Duration::from_secs(5))
                        .expect("seek staging fixture");
                    monotonic.seek_staged(staged);
                }
                release_publisher = release;
            }
            Some((seek.programme, result, seek.commit))
        });
        let result = runtime.block_on(async {
            if monotonic.open().is_err() {
                return End::InvalidAlarm;
            }
            let Some(mut now) = monotonic.now() else {
                return End::MonotonicLost;
            };
            let mut packet_alarm = Some(now);
            let mut early_wake = false;
            loop {
                let Some(expiry) = clock.observation_expiry(admission.epoch()) else {
                    break End::ClockExpired;
                };
                if now >= expiry {
                    break End::ClockExpired;
                }
                let at = packet_alarm.map_or(expiry, |p| p.min(expiry));
                match owner.stream.request_decode() {
                    Ok(Some(job)) => {
                        if jobs.try_send(job).is_err() {
                            break End::DecoderLost;
                        }
                        cost.decode_loans += 1;
                        monotonic.loaned();
                    }
                    Ok(None) => (),
                    Err(e) => break stream_end(e),
                }
                let Some(alarm) = monotonic.at(at) else {
                    break End::InvalidAlarm;
                };
                let wake = monotonic.wait(&fence, captures, &mut decoded, alarm).await;
                if matches!(&wake, Wake::Retired) {
                    break End::Retired;
                }
                let Some(woke_at) = monotonic.now() else {
                    break End::MonotonicLost;
                };
                now = woke_at;
                match wake {
                    Wake::Retired => break End::Retired,
                    Wake::AlarmLost => break End::InvalidAlarm,
                    Wake::Capture(event) => match event {
                        Some(sample) => {
                            if admission.submit(clock, now, sample).is_err() {
                                break End::CollectorLost;
                            }
                            cost.captures += 1;
                        }
                        None => break End::CollectorLost,
                    },
                    Wake::Alarm => {
                        cost.timer_wakes += 1;
                        if now < at {
                            if early_wake {
                                break End::InvalidAlarm;
                            }
                            early_wake = true;
                            continue;
                        }
                    }
                    Wake::Decode(completion) => {
                        let Some(completion) = completion else {
                            break End::DecoderLost;
                        };
                        monotonic.completed();
                        if let Err(e) = owner.stream.receive(completion) {
                            break stream_end(e);
                        }
                    }
                }
                early_wake = false;
                if now >= clock.observation_expiry(admission.epoch()).unwrap_or(0) {
                    break End::ClockExpired;
                }
                cost.polls += 1;
                let polled = if pending.is_some() {
                    owner.stream.poll_owner(
                        clock,
                        || monotonic.now(),
                        |programme| {
                            let wanted = pending.as_ref()?.0;
                            if programme < wanted {
                                return None;
                            }
                            let (_, result, commit) = pending.take()?;
                            let staged = take_ready(&result);
                            #[cfg(test)]
                            drop(release_publisher.take());
                            cancel_seek.store(true, Ordering::Release);
                            // A refusal is signalled after this poll, so the
                            // helper is not woken inside A's send window.
                            let candidate: SeekReady<'a> = staged?.ok()?;
                            (programme == wanted).then_some((candidate, commit))
                        },
                    )
                } else {
                    owner.stream.poll_checked(clock, || monotonic.now())
                };
                if pending.is_none() {
                    if let Some(settle) = settled.take() {
                        if let Some(gate) = &switch_gate {
                            gate.cancel();
                        }
                        drop(settle);
                    }
                }
                match polled {
                    Ok(StreamPoll::Sent) => {
                        cost.packets += 1;
                        // Query the next safe window off the previous admission,
                        // not a catch-up loop against a delayed wall timer.
                        packet_alarm = Some(now);
                    }
                    Ok(StreamPoll::WaitUntil(next)) => {
                        // The stream's own later sample is the lower bound for
                        // `next`. Timer conversion is not a semantic clock.
                        debug_assert!(next > now);
                        packet_alarm = Some(next);
                    }
                    Ok(StreamPoll::NeedsRefresh) => packet_alarm = None,
                    Ok(StreamPoll::Finished { .. }) => break End::Finished,
                    Err(e) => break stream_end(e),
                }
            }
        });
        // Close before waiting, wake the decoder, and ensure any loan/completion
        // drops before returning; canonical reconcile follows this owner join.
        fence.revoke();
        #[cfg(test)]
        drop(release_publisher.take());
        cancel_seek.store(true, Ordering::Release);
        if let Some(gate) = &switch_gate {
            gate.cancel();
        }
        owner.stream.stop();
        drop(pending);
        drop(settled);
        captures.events.close();
        invalidate(clock, admission, monotonic);
        drop(jobs);
        drop(decoded);
        result
    });
    (result, cost)
}

#[cfg(test)]
#[test]
fn staged_body_is_reclaimed_unless_the_owner_already_took_it() {
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
    };
    let far = Instant::now() + Duration::from_secs(60);
    // Parked: neither cancellation nor expiry waits for the live settle sender.
    for (cancelled, deadline) in [(true, far), (false, Instant::now())] {
        let gate = SwitchGate::default();
        assert!(!cancelled || gate.cancel());
        let (_settle, settled) = tokio::sync::oneshot::channel();
        let (slot, escrow) = (Mutex::new(Some(())), Mutex::new(Some(())));
        reclaim_staged(&runtime(), &gate, settled, deadline, &slot, &escrow, None);
        assert!(!gate.pending());
        assert!(slot.lock().unwrap().is_none() && escrow.lock().unwrap().is_none());
    }
    // Taken by the owner: retain the escrow until its poll has settled, and
    // past it if that poll installed the body, even when the deadline fires.
    for installed in [false, true] {
        let gate = SwitchGate::default();
        let deadline = if installed {
            assert!(gate.claim_in_fixture());
            Instant::now()
        } else {
            assert!(gate.cancel());
            far
        };
        let (settle, settled) = tokio::sync::oneshot::channel();
        let (slot, escrow) = (Mutex::new(None::<()>), Mutex::new(Some(())));
        let (owner_took, observed) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let helper = scope.spawn(|| {
                let runtime = runtime();
                reclaim_staged(
                    &runtime,
                    &gate,
                    settled,
                    deadline,
                    &slot,
                    &escrow,
                    Some(&owner_took),
                );
            });
            observed
                .recv_timeout(Duration::from_secs(5))
                .expect("helper must wait for the owner to settle");
            assert!(escrow.lock().unwrap().is_some());
            drop(settle);
            helper.join().unwrap();
        });
        assert_eq!(gate.installed(), installed);
        assert_eq!(escrow.lock().unwrap().is_some(), installed);
    }
}

#[cfg(test)]
#[test]
fn paced_seek_result_never_waits_for_an_outstanding_stage() {
    let result = std::sync::Mutex::new(None);
    assert_eq!(take_ready(&result), None);
    let mut publisher = result.lock().unwrap();
    *publisher = Some(7);
    assert_eq!(take_ready(&result), None);
    drop(publisher);
    assert_eq!(take_ready(&result), Some(7));
    assert_eq!(take_ready(&result), None);
}

#[cfg(test)]
#[test]
fn idle_wait_is_pending_with_no_self_wake_until_fence_or_alarm() {
    use std::{
        future::Future,
        task::{Context, Poll, Wake as TaskWake, Waker},
    };
    struct Count(std::sync::atomic::AtomicUsize);
    impl TaskWake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let fence = Arc::new(HandoffFence::default());
        let (_provider, mut captures) = clock_slot(&fence);
        let (_decoder, mut decoded) = mpsc::channel(1);
        let count = Arc::new(Count(0.into()));
        let waker = Waker::from(Arc::clone(&count));
        let mut cx = Context::from_waker(&waker);
        #[cfg(target_os = "linux")]
        let schedule = Monotonic::new();
        #[cfg(not(target_os = "linux"))]
        let schedule = ProbeSchedule::new(Instant::now(), 0);
        schedule.open().unwrap();
        let after = |delay| {
            let absolute = schedule.now().unwrap() + delay;
            (absolute, schedule.at(absolute).unwrap())
        };
        let (_, idle_alarm) = after(3_600_000_000_000);
        let mut idle =
            std::pin::pin!(schedule.wait(&fence, &mut captures, &mut decoded, idle_alarm));
        assert!(idle.as_mut().poll(&mut cx).is_pending());
        tokio::time::sleep(Duration::from_millis(12)).await;
        assert_eq!(count.0.load(Ordering::Relaxed), 0);
        fence.revoke();
        assert_eq!(count.0.load(Ordering::Relaxed), 1);
        assert!(matches!(
            idle.as_mut().poll(&mut cx),
            Poll::Ready(Wake::Retired)
        ));
        // The same schedule re-arms from the abandoned far deadline.
        let fresh = Arc::new(HandoffFence::default());
        let (_provider, mut captures) = clock_slot(&fresh);
        let (_decoder, mut decoded) = mpsc::channel(1);
        let (absolute, expiry) = after(2_000_000);
        assert!(matches!(
            schedule
                .wait(&fresh, &mut captures, &mut decoded, expiry)
                .await,
            Wake::Alarm
        ));
        assert!(schedule.now().unwrap() >= absolute);
        // A stop outranks an alarm that is already due.
        let (_, due) = after(0);
        fresh.revoke();
        assert!(matches!(
            schedule
                .wait(&fresh, &mut captures, &mut decoded, due)
                .await,
            Wake::Retired
        ));
    });
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn missing_alarm_ends_the_wait_instead_of_falling_back() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    rt.block_on(async {
        let fence = Arc::new(HandoffFence::default());
        let (_provider, mut captures) = clock_slot(&fence);
        let (_decoder, mut decoded) = mpsc::channel(1);
        let schedule = Monotonic::new();
        let alarm = schedule.now().unwrap() + 1_000_000;
        assert!(matches!(
            schedule
                .wait(&fence, &mut captures, &mut decoded, alarm)
                .await,
            Wake::AlarmLost
        ));
    });
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn brackets_and_read_regression_fail_closed() {
    let now = Instant::now();
    let check = |reads: [Option<u64>; 2]| {
        let mut reads = reads.into_iter();
        bracket(|| reads.next().flatten(), || now)
    };
    assert_eq!(check([Some(3), Some(3)]), Some((now, 3, 3)));
    assert!(check([Some(3), Some(3 + MAX_BRACKET_NS)]).is_some());
    assert!(check([Some(3), Some(4 + MAX_BRACKET_NS)]).is_none());
    assert!(check([Some(3), Some(2)]).is_none());
    assert!(check([Some(3), None]).is_none());
    assert!(check([None, Some(3)]).is_none());
    let schedule = Monotonic::new();
    assert_eq!(schedule.checked(Some(3)), Some(3));
    assert_eq!(schedule.checked(Some(3)), Some(3));
    assert_eq!(schedule.checked(Some(2)), None);
    assert_eq!(schedule.checked(Some(4)), None);
}
