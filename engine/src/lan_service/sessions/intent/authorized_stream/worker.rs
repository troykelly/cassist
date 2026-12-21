//! The private, serialized owner loop. No constructor selects a device, route,
//! clock provider or socket. Caller must supply already-authorized resources.
use super::*;
use crate::{
    broadcast_clock::ptp::{Admission, Capture},
    session::reservation::{DecodeJob, Decoded, HandoffFence, StreamPoll},
};
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;

/// The collector, packet admission and exact alarms use the same domain. No
/// wall clock conversion, guessed capture age or periodic alarm is admissible.
pub(super) struct Monotonic {
    origin: Instant,
    origin_ns: u64,
}

impl Monotonic {
    pub(super) fn new(origin: Instant, origin_ns: u64) -> Self {
        Self { origin, origin_ns }
    }
}

// Monomorphized: the real owner keeps its original clock, timer and biased
// select. A fixture can choose event readiness in the synthetic time domain.
pub(super) trait Schedule {
    type Alarm: Copy;
    fn now(&self) -> u64;
    fn at(&self, value: u64) -> Option<Self::Alarm>;
    fn elapsed(&self, alarm: Self::Alarm) -> bool;
    fn loaned(&self) {}
    fn completed(&self) {}
    async fn wait<'a>(
        &self,
        fence: &HandoffFence,
        captures: &mut ClockInbox,
        decoded: &mut mpsc::Receiver<Decoded<'a>>,
        alarm: Self::Alarm,
    ) -> Wake<'a>;
}

impl Schedule for Monotonic {
    type Alarm = tokio::time::Instant;
    fn now(&self) -> u64 {
        self.origin_ns
            .saturating_add(u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX))
    }

    fn at(&self, value: u64) -> Option<tokio::time::Instant> {
        Some(
            self.origin
                .checked_add(Duration::from_nanos(value.checked_sub(self.origin_ns)?))?
                .into(),
        )
    }

    fn elapsed(&self, alarm: Self::Alarm) -> bool {
        alarm <= tokio::time::Instant::now()
    }

    async fn wait<'a>(
        &self,
        fence: &HandoffFence,
        captures: &mut ClockInbox,
        decoded: &mut mpsc::Receiver<Decoded<'a>>,
        alarm: Self::Alarm,
    ) -> Wake<'a> {
        wait(fence, captures, decoded, alarm).await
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
}

fn stream_end(error: StreamError) -> End {
    match error {
        StreamError::Commit(crate::session::reservation::FirstBlockError::Revoked) => End::Retired,
        other => End::Stream(other),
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

#[allow(clippy::large_enum_variant)] // One inline bounded PCM block; never box per decode.
pub(super) enum Wake<'a> {
    Retired,
    Capture(Option<Capture>),
    Alarm,
    Decode(Option<Decoded<'a>>),
}

const _: () = assert!(std::mem::size_of::<Wake<'_>>() <= 448);

async fn wait<'a>(
    fence: &HandoffFence,
    captures: &mut ClockInbox,
    decoded: &mut mpsc::Receiver<Decoded<'a>>,
    alarm: tokio::time::Instant,
) -> Wake<'a> {
    tokio::select! {
        biased;
        _ = fence.drained() => Wake::Retired,
        capture = captures.events.recv() => Wake::Capture(capture),
        _ = tokio::time::sleep_until(alarm) => Wake::Alarm,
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
    event_timeout: Duration,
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
            event_timeout,
        }
    }
}

#[cfg(test)]
impl Schedule for FixtureSchedule {
    type Alarm = u64;

    fn now(&self) -> u64 {
        self.now.get()
    }

    fn at(&self, value: u64) -> Option<Self::Alarm> {
        (value >= self.origin).then_some(value)
    }

    fn elapsed(&self, alarm: u64) -> bool {
        alarm <= self.now()
    }

    fn loaned(&self) {
        assert!(!self.loan.replace(true));
    }

    fn completed(&self) {
        assert!(self.loan.replace(false));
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
            _ = std::future::ready(()), if self.elapsed(alarm) || !self.loan.get() => {
                self.now.set(self.now().max(alarm));
                Wake::Alarm
            },
            completion = decoded.recv() => Wake::Decode(completion),
            _ = tokio::time::sleep(self.event_timeout) => {
                panic!("synthetic worker missing expected event at {} (alarm {alarm})", self.now())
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
    let mut cost = Cost::default();
    let fence = Arc::clone(&owner.fence);
    if !Arc::ptr_eq(&fence, &captures.fence) {
        fence.revoke();
        owner.stream.stop();
        let _ = admission.lost(clock, monotonic.now());
        return (End::CollectorLost, cost);
    }
    let result = std::thread::scope(|scope| {
        // On unwind the owner must stop before the scoped join: this closes
        // even a loan retained by the decoder and wakes the clock producer.
        struct Close<'f, 'b, 'a, 'o, Sink: FnMut(Datagram<'_>) -> io::Result<()>> {
            fence: &'f HandoffFence,
            owner: &'b mut Published<'a, 'o, Sink>,
        }
        impl<Sink: FnMut(Datagram<'_>) -> io::Result<()>> Drop for Close<'_, '_, '_, '_, Sink> {
            fn drop(&mut self) {
                self.fence.revoke();
                self.owner.stream.stop();
            }
        }
        let close = Close {
            fence: &fence,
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
        let result = runtime.block_on(async {
            let mut packet_alarm = Some(monotonic.now());
            loop {
                let Some(expiry) = clock.observation_expiry(admission.epoch()) else {
                    break End::ClockExpired;
                };
                if monotonic.now() >= expiry {
                    break End::ClockExpired;
                }
                let at = packet_alarm.map_or(expiry, |p| p.min(expiry));
                let Some(alarm) = monotonic.at(at) else {
                    break End::InvalidAlarm;
                };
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
                match monotonic.wait(&fence, captures, &mut decoded, alarm).await {
                    Wake::Retired => break End::Retired,
                    Wake::Capture(event) => match event {
                        Some(sample) => {
                            if admission.submit(clock, monotonic.now(), sample).is_err() {
                                break End::CollectorLost;
                            }
                            cost.captures += 1;
                        }
                        None => break End::CollectorLost,
                    },
                    Wake::Alarm => cost.timer_wakes += 1,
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
                if monotonic.now() >= clock.observation_expiry(admission.epoch()).unwrap_or(0) {
                    break End::ClockExpired;
                }
                cost.polls += 1;
                match owner.stream.poll(clock, || monotonic.now()) {
                    Ok(StreamPoll::Sent) => {
                        cost.packets += 1;
                        // Query the next safe window off the previous admission,
                        // not a catch-up loop against a delayed wall timer.
                        packet_alarm = Some(monotonic.now());
                    }
                    Ok(StreamPoll::WaitUntil(next)) => {
                        if next <= at && monotonic.elapsed(alarm) && next <= monotonic.now() {
                            break End::InvalidAlarm;
                        }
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
        owner.stream.stop();
        captures.events.close();
        let _ = admission.lost(clock, monotonic.now());
        drop(jobs);
        drop(decoded);
        result
    });
    (result, cost)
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
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(async {
        let fence = Arc::new(HandoffFence::default());
        let (_provider, mut captures) = clock_slot(&fence);
        let (_decoder, mut decoded) = mpsc::channel(1);
        let count = Arc::new(Count(0.into()));
        let waker = Waker::from(Arc::clone(&count));
        let mut cx = Context::from_waker(&waker);
        let mut idle = std::pin::pin!(wait(
            &fence,
            &mut captures,
            &mut decoded,
            tokio::time::Instant::now() + Duration::from_secs(5)
        ));
        assert!(idle.as_mut().poll(&mut cx).is_pending());
        tokio::time::sleep(Duration::from_millis(12)).await;
        assert_eq!(count.0.load(Ordering::Relaxed), 0);
        fence.revoke();
        assert_eq!(count.0.load(Ordering::Relaxed), 1);
        assert!(matches!(
            idle.as_mut().poll(&mut cx),
            Poll::Ready(Wake::Retired)
        ));
        let fresh = Arc::new(HandoffFence::default());
        let (_provider, mut captures) = clock_slot(&fresh);
        let (_decoder, mut decoded) = mpsc::channel(1);
        let expiry = tokio::time::Instant::now() + Duration::from_millis(2);
        assert!(matches!(
            wait(&fresh, &mut captures, &mut decoded, expiry).await,
            Wake::Alarm
        ));
        assert!(tokio::time::Instant::now() >= expiry);
    });
}
