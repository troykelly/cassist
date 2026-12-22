//! Serialized continuous owner with one loaned 48-frame decode slot.
#[cfg(all(test, target_os = "linux"))]
mod pacing;
#[cfg(all(test, target_os = "linux"))]
mod seek_successor;
use super::{
    first_block::{render_direct, ArmedFence, FRAMES},
    Basis, FirstBlockError, Graph, HandoffFence, Lease, Ready,
};
#[cfg(any(target_os = "linux", test))]
use crate::Programme;
use crate::{
    broadcast_clock::{
        ptp::window::{self, Budget},
        BroadcastClock,
    },
    file_source::{self, RetainedUrlWave, SeekPreroll, UrlSwitchPreroll, WaveSelection},
    graph::{LiveAnchorBasis, NodeId, ProcessingControl, ProcessingRender},
    processing::Anchor,
    rtp::{
        session::{self as rtp_session, SessionRtp},
        Datagram, PackedPoll,
    },
    session::output::SessionOutput,
    ContentEpoch, Input,
};
use std::{
    cell::RefCell,
    io,
    num::NonZeroU64,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc,
    },
    time::Instant,
};

const SAMPLES: usize = FRAMES * 2;
pub(crate) type SeekApply<'a> = dyn FnMut(Instant, &dyn Fn() -> Instant) -> bool + 'a;
// 48 frames at 48 kHz, rounded down at the maximum clock rate accepted by
// BroadcastClock (nominal * 1.001): the least media period.
#[cfg(any(target_os = "linux", test))] // same gate as its only user, least_ns
const LEAST_PERIOD_NS: u64 = 999_000;
// Scheduled due times step by this, about 5% faster than the media at every
// accepted rate. A late first send therefore regains its stall margin at about
// 50 us per packet instead of keeping it or bursting. The opening edge of the
// packet window supplies the exact rate once the schedule meets it.
const SCHEDULE_STEP_NS: u64 = 950_000;
// Catch-up spacing. The floor caps catch-up at four packets per millisecond.
// The ceiling leaves almost half of every period to recover lateness: a gap
// near the period loses ordinary wake latency until the window is missed.
const MIN_GAP_NS: u64 = 250_000;
const MAX_GAP_NS: u64 = 500_000;

/// Configured off the hot path by an authorized route owner.
///
/// `min_gap_ns` is the least time between consecutive send admissions, reached
/// only while late packets catch up; on-time packets follow the media period.
/// `start_stream` refuses values outside 250,000..=500,000 ns. It is an
/// admission policy, not a claim about physical wire spacing.
pub struct StreamStart<'a> {
    pub fence: &'a HandoffFence,
    pub budget: Budget,
    pub min_gap_ns: NonZeroU64,
    pub ssrc: u32,
    pub sequence: u16,
}

#[derive(Debug)]
pub enum StreamError {
    Commit(FirstBlockError),
    Timing(window::Error),
    InvalidCadence,
    MissedCadence,
    DecodeLate,
    Decode(file_source::Error),
    MonotonicLost,
    ForeignCompletion,
    Closed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StreamPoll {
    /// Wake earlier on capture update, cancellation or decoder completion.
    WaitUntil(u64),
    /// No currently safe time; wait for replacement capture/loss notification.
    /// The integration must also drive `poll` at observation expiry.
    NeedsRefresh,
    Sent,
    Finished {
        discarded_tail_frames: usize,
    },
}

struct Run<'a> {
    _lease: Lease<'a>,
    fence: &'a HandoffFence,
    cancelled: AtomicBool,
}

/// Consume on a bounded worker, never on the render or LAN control path.
/// Dropping work instead of returning it causes the owner to fail on deadline.
#[must_use]
pub struct DecodeJob<'a> {
    run: Arc<Run<'a>>,
    selection: WaveSelection<'a>,
    frame: u64,
    scratch: [f32; SAMPLES],
}

/// Exact completion of the loaned buffer; not a public PCM constructor.
#[must_use]
pub struct Decoded<'a> {
    run: Arc<Run<'a>>,
    frame: u64,
    epoch: ContentEpoch,
    frames: Result<usize, file_source::Error>,
    scratch: [f32; SAMPLES],
}

impl<'a> DecodeJob<'a> {
    pub fn decode(mut self) -> Decoded<'a> {
        let frames = if self.run.fence.revoked() {
            Err(file_source::Error::Cancelled)
        } else {
            self.selection
                .read_cancellable(self.frame, &mut self.scratch, &self.run.cancelled)
                .and_then(|input| {
                    if self.run.fence.revoked() {
                        Err(file_source::Error::Cancelled)
                    } else {
                        Ok(input.map_or(0, |v| v.samples.len() / 2))
                    }
                })
        };
        Decoded {
            run: self.run,
            frame: self.frame,
            epoch: self.selection.epoch(),
            frames,
            scratch: self.scratch,
        }
    }
}

pub(crate) struct SeekWork<'a> {
    run: Arc<Run<'a>>,
    selection: WaveSelection<'a>,
    programme: u64,
    frame: u64,
    epoch: ContentEpoch,
}

pub(crate) struct SeekReady<'a> {
    run: Arc<Run<'a>>,
    programme: u64,
    epoch: ContentEpoch,
    preroll: Staged<'a>,
}

enum Staged<'a> {
    Seek(SeekPreroll<'a>),
    Url {
        wave: UrlSwitchPreroll<'a>,
        gate: Arc<SwitchGate>,
    },
}

impl<'a> Staged<'a> {
    fn matches(&self, old: &WaveSelection<'_>) -> bool {
        match self {
            Self::Seek(wave) => wave.matches(old),
            Self::Url { wave, gate } => gate.pending() && wave.matches_old(old),
        }
    }

    fn frame(&self) -> u64 {
        match self {
            Self::Seek(wave) => wave.frame(),
            Self::Url { wave, .. } => wave.frame(),
        }
    }

    // Called only inside the physical fence, after every fallible check.
    fn claim(self, epoch: ContentEpoch) -> Option<(WaveSelection<'a>, [[f32; SAMPLES]; 2])> {
        match self {
            Self::Seek(wave) => Some(wave.into_parts(epoch)),
            Self::Url { wave, gate } if gate.claim() => Some(wave.into_parts(epoch)),
            Self::Url { .. } => None,
        }
    }
}

/// The optional URL replacement has a cancellation lifetime independent of the
/// live owner's physical egress fence. Only the final cutover may claim it.
#[derive(Default)]
pub(crate) struct SwitchGate {
    state: AtomicU8,
    wake: tokio::sync::Notify,
}

impl SwitchGate {
    const PENDING: u8 = 0;
    const CANCELLED: u8 = 1;
    const INSTALLED: u8 = 2;

    pub(crate) fn pending(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::PENDING
    }

    pub(crate) fn installed(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::INSTALLED
    }

    pub(crate) fn cancel(&self) -> bool {
        if !self.transition(Self::CANCELLED) {
            return false;
        }
        self.wake.notify_one();
        true
    }

    /// One helper may wait. `notify_one` retains the permit if cancellation
    /// wins between checking the flag and polling this future.
    pub(crate) async fn cancelled(&self) {
        while self.state.load(Ordering::Acquire) != Self::CANCELLED {
            self.wake.notified().await;
        }
    }

    fn claim(&self) -> bool {
        self.transition(Self::INSTALLED)
    }

    #[cfg(test)]
    pub(crate) fn claim_in_fixture(&self) -> bool {
        self.claim()
    }

    fn transition(&self, next: u8) -> bool {
        self.state
            .compare_exchange(Self::PENDING, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

pub(crate) struct SwitchWork<'a> {
    work: SeekWork<'a>,
    gate: Arc<SwitchGate>,
}

impl<'a> SwitchWork<'a> {
    /// Off-owner only. The caller retains an independent exact body keeper
    /// until stream teardown and all decode loans have returned.
    pub(crate) fn stage(
        self,
        candidate: Arc<RetainedUrlWave>,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<SeekReady<'a>, file_source::Error> {
        let Self { work, gate } = self;
        let wave = work
            .selection
            .stage_url_switch(candidate, work.frame, cancel, || {
                gate.pending() && !work.run.fence.revoked() && Instant::now() < deadline
            })?;
        Ok(SeekReady {
            run: work.run,
            programme: work.programme,
            epoch: work.epoch,
            preroll: Staged::Url { wave, gate },
        })
    }
}

#[cfg(test)]
#[test]
fn switch_cancel_is_persistent_and_only_wins_while_pending() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Waker},
    };

    let cancelled = SwitchGate::default();
    assert!(cancelled.pending());
    let mut future = pin!(cancelled.cancelled());
    let mut context = Context::from_waker(Waker::noop());
    assert!(future.as_mut().poll(&mut context).is_pending());
    assert!(cancelled.cancel());
    assert!(!cancelled.claim());
    assert!(!cancelled.cancel());
    assert!(future.as_mut().poll(&mut context).is_ready());
    assert!(pin!(cancelled.cancelled()).poll(&mut context).is_ready());

    let installed = SwitchGate::default();
    assert!(installed.claim());
    assert!(!installed.pending());
    assert!(!installed.cancel());
    assert!(!installed.claim());
}

impl<'a> SeekWork<'a> {
    pub(crate) fn stage(
        self,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<SeekReady<'a>, file_source::Error> {
        let preroll = self.selection.stage_seek_while(self.frame, cancel, || {
            !self.run.fence.revoked() && Instant::now() < deadline
        })?;
        Ok(SeekReady {
            run: self.run,
            programme: self.programme,
            epoch: self.epoch,
            preroll: Staged::Seek(preroll),
        })
    }
}

enum Slot {
    Free([f32; SAMPLES]),
    Loaned(u64),
    Ready {
        frame: u64,
        frames: usize,
        scratch: [f32; SAMPLES],
    },
}

/// One fixed stream generation. The sink is bound once, accepts only one
/// complete datagram synchronously and must be nonblocking. It must not retain
/// or defer sends. No socket activation, hardware proof or LAN interface.
#[must_use]
pub struct Stream<'a, 'o, 'p, Sink> {
    state: Option<Active<'a, 'o, 'p, Sink>>,
}

struct Active<'a, 'o, 'p, Sink> {
    installed_anchor: Option<Anchor>,
    adapter: SessionRtp,
    output: &'o mut SessionOutput,
    _control: &'o ProcessingControl,
    render: &'o mut ProcessingRender,
    basis: Basis,
    fence: ArmedFence<'a>,
    sink: Sink,
    budget: Budget,
    min_gap_ns: NonZeroU64,
    selection: WaveSelection<'a>,
    first: Option<Input<'p>>,
    epoch: crate::ContentEpoch,
    programme: u64,
    content: u64,
    last_admitted: Option<u64>,
    // Least time for the next packet, stepped from the previous due time and
    // not from the actual send, so wake latency cannot accumulate.
    due: Option<u64>,
    slot: Slot,
    // Keep the target through sink teardown as well as adapter abandonment.
    run: Arc<Run<'a>>,
}

impl<'a, 'p> Ready<'a, 'p> {
    /// Commit off the render path under trusted engine authority. The original
    /// preparation deadline ends at this commit; active revocation uses fence.
    /// Preflight and bind one real roster before rotating the content epoch.
    #[allow(clippy::too_many_arguments)]
    pub fn start_stream<'o, Sink: FnMut(Datagram<'_>) -> io::Result<()>>(
        self,
        output: &'o mut SessionOutput,
        control: &'o ProcessingControl,
        render: &'o mut ProcessingRender,
        nodes: (NodeId, NodeId),
        clock: &mut BroadcastClock,
        now_ns: u64,
        config: StreamStart<'a>,
        sink: Sink,
    ) -> Result<Stream<'a, 'o, 'p, Sink>, StreamError> {
        let commit = StreamError::Commit;
        if !(MIN_GAP_NS..=MAX_GAP_NS).contains(&config.min_gap_ns.get()) {
            return Err(StreamError::InvalidCadence);
        }
        self.validate(
            output,
            Graph {
                control,
                render,
                source: nodes.0,
                tap: nodes.1,
            },
            clock,
            now_ns,
        )
        .map_err(|err| commit(FirstBlockError::Reservation(err)))?;
        if self.wave.frames() != FRAMES
            || control.max_frames() < FRAMES
            || !output.direct_first_block()
        {
            return Err(commit(FirstBlockError::Block));
        }
        let route = self.lease.owner;
        let programme = self.basis.programme_frame;
        match window::packet_window(
            clock,
            route.target.epoch(),
            now_ns,
            programme,
            config.budget,
        ) {
            Ok(_) | Err(window::Error::NeedsRefresh) => (),
            Err(err) => return Err(StreamError::Timing(err)),
        }
        let fence = config.fence.arm().map_err(commit)?;
        let run = Arc::new(Run {
            _lease: self.lease,
            fence: config.fence,
            cancelled: AtomicBool::new(false),
        });
        let adapter = SessionRtp::bind(
            output,
            output.id(),
            rtp_session::Binding {
                endpoint: output
                    .endpoint(0)
                    .ok_or_else(|| commit(FirstBlockError::Block))?,
                scope: route.scope,
                profile: route.profile,
                route: route.target,
                ssrc: config.ssrc,
                sequence: config.sequence,
            },
            clock,
            now_ns,
        )
        .map_err(|err| commit(FirstBlockError::Rtp(err)))?;
        let (selection, first) = match self.wave.commit(output) {
            Ok(v) => v,
            Err(err) => {
                let mut adapter = adapter;
                let _ = adapter.abandon(output);
                return Err(commit(FirstBlockError::Reservation(super::Error::Source(
                    err,
                ))));
            }
        };
        let epoch = first.epoch;
        let content = first.start_frame;
        Ok(Stream {
            state: Some(Active {
                installed_anchor: None,
                adapter,
                output,
                _control: control,
                render,
                basis: self.basis,
                fence,
                run,
                sink,
                budget: config.budget,
                min_gap_ns: config.min_gap_ns,
                selection,
                first: Some(first),
                epoch,
                programme,
                content,
                last_admitted: None,
                due: None,
                slot: Slot::Free([0.; SAMPLES]),
            }),
        })
    }
}

impl<'a, Sink: FnMut(Datagram<'_>) -> io::Result<()>> Stream<'a, '_, '_, Sink> {
    /// Called on the serialized isolated owner immediately before publication.
    /// Must not be interleaved with owner clock/route edits or a render poll.
    pub(crate) fn can_publish(&self, clock: &mut BroadcastClock, now: u64) -> bool {
        self.state.as_ref().is_some_and(|s| {
            s.first.is_some()
                && s.fence.live()
                && window::packet_window(
                    clock,
                    s.run._lease.owner.target.epoch(),
                    now,
                    s.programme,
                    s.budget,
                )
                .is_ok()
        })
    }

    /// Prepare only coordinates and an epoch; the worker performs positional reads.
    #[cfg(any(target_os = "linux", test))] // same gate as the only composed caller
    pub(crate) fn seek_work(&self, programme: u64, frame: u64) -> Option<SeekWork<'a>> {
        let state = self.state.as_ref()?;
        state.selection.check_seek(frame).ok()?;
        self.mapping_work(programme, frame)
    }

    /// Only a sealed local source may be replaced. Refuse before the caller can
    /// start a helper, open a socket or consume the one-shot policy. Also
    /// returns the least time to the boundary, a lower bound and not a forecast.
    #[cfg(any(target_os = "linux", test))] // same gate as the only composed caller
    pub(crate) fn switch_work(
        &self,
        programme: u64,
        frame: u64,
        gate: Arc<SwitchGate>,
    ) -> Option<(SwitchWork<'a>, std::time::Duration)> {
        let state = self.state.as_ref()?;
        if !gate.pending() || !state.selection.is_sealed_local() {
            return None;
        }
        frame.checked_add(2 * FRAMES as u64)?;
        let work = self.mapping_work(programme, frame)?;
        // `state.programme` is unsent, so this many whole gaps must follow it.
        let packets = programme.checked_sub(state.programme)? / FRAMES as u64;
        let least = least_ns(packets, state.min_gap_ns.get(), state.budget.max_lead_ns)?;
        Some((
            SwitchWork { work, gate },
            std::time::Duration::from_nanos(least),
        ))
    }

    #[cfg(any(target_os = "linux", test))]
    fn mapping_work(&self, programme: u64, frame: u64) -> Option<SeekWork<'a>> {
        let state = self.state.as_ref()?;
        let delta = programme.checked_sub(state.programme)?;
        if delta < FRAMES as u64
            || delta % FRAMES as u64 != 0
            || !state.fence.live()
            || state.installed_anchor.is_some()
        {
            return None;
        }
        programme.checked_add(2 * FRAMES as u64)?;
        let anchor = state.render.effective_anchor(state.basis.binding)?;
        let mut epoch = Programme::reserve_epoch().ok()?;
        if epoch.0 == anchor.epoch {
            epoch = Programme::reserve_epoch().ok()?;
        }
        Some(SeekWork {
            run: Arc::clone(&state.run),
            selection: state.selection.bound_clone(),
            programme,
            frame,
            epoch,
        })
    }
    /// Loan one slot for the exact next descriptor block. No allocation or IO.
    pub fn request_decode(&mut self) -> Result<Option<DecodeJob<'a>>, StreamError> {
        let state = self.state.as_mut().ok_or(StreamError::Closed)?;
        if !state.fence.live() {
            return Err(StreamError::Commit(FirstBlockError::Revoked));
        }
        let Slot::Free(_) = state.slot else {
            return Ok(None);
        };
        let frame = state
            .content
            .checked_add(if state.first.is_some() {
                FRAMES as u64
            } else {
                0
            })
            .ok_or(StreamError::Commit(FirstBlockError::Block))?;
        let Slot::Free(scratch) = std::mem::replace(&mut state.slot, Slot::Loaned(frame)) else {
            unreachable!()
        };
        Ok(Some(DecodeJob {
            run: Arc::clone(&state.run),
            selection: state.selection.bound_clone(),
            frame,
            scratch,
        }))
    }

    pub fn receive(&mut self, completed: Decoded<'a>) -> Result<(), StreamError> {
        let state = self.state.as_mut().ok_or(StreamError::Closed)?;
        if !Arc::ptr_eq(&state.run, &completed.run)
            || !matches!(state.slot, Slot::Loaned(f) if decode_position_matches(state.epoch, f, completed.epoch, completed.frame))
        {
            return Err(StreamError::ForeignCompletion);
        }
        match completed.frames {
            Ok(frames) => {
                state.slot = Slot::Ready {
                    frame: completed.frame,
                    frames,
                    scratch: completed.scratch,
                }
            }
            Err(err) => {
                self.state.take();
                return Err(StreamError::Decode(err));
            }
        }
        Ok(())
    }

    /// Exactly one decision per call. Never reread, skip or queue a datagram.
    /// A late packet is sent at once if its window is still open; those after
    /// it catch up in order, no closer than the configured minimum gap.
    /// The caller samples the same trusted CLOCK_MONOTONIC domain used by #125.
    pub fn poll(
        &mut self,
        clock: &mut BroadcastClock,
        mut now_ns: impl FnMut() -> u64,
    ) -> Result<StreamPoll, StreamError> {
        self.poll_checked(clock, || Some(now_ns()))
    }

    pub(crate) fn poll_checked(
        &mut self,
        clock: &mut BroadcastClock,
        now_ns: impl FnMut() -> Option<u64>,
    ) -> Result<StreamPoll, StreamError> {
        self.poll_owner(clock, now_ns, |_| {
            None::<(SeekReady<'a>, fn(&mut SeekApply<'_>))>
        })
    }

    /// `seek_at` is called only with the old packet ready at its legal window.
    /// `commit` may call its single-use application callback only while holding
    /// the already validated canonical transaction for this physical owner.
    pub(crate) fn poll_owner<C>(
        &mut self,
        clock: &mut BroadcastClock,
        now_ns: impl FnMut() -> Option<u64>,
        seek_at: impl FnOnce(u64) -> Option<(SeekReady<'a>, C)>,
    ) -> Result<StreamPoll, StreamError>
    where
        C: FnOnce(&mut SeekApply<'_>),
    {
        let mut state = self.state.take().ok_or(StreamError::Closed)?;
        let result = state.poll(clock, now_ns, seek_at);
        if matches!(
            result,
            Ok(StreamPoll::WaitUntil(_) | StreamPoll::NeedsRefresh | StreamPoll::Sent)
        ) {
            self.state = Some(state);
        }
        result
    }

    /// Stop and abandon the cursor immediately, but keep the target reserved
    /// until any loaned job/completion actually drops.
    pub fn stop(&mut self) {
        self.state.take();
    }
}

/// Least time from now, with a packet still unsent, to the send `packets` later.
/// Every packet between them takes the minimum gap. Separately, now is no later
/// than the unsent packet's window close, and the later send no earlier than its
/// own window opening. Those openings are at least `LEAST_PERIOD_NS` apart per
/// packet, and a window is shorter than `max_lead_ns` by more than the clock can
/// drift over one observation age. If now is past the close, the stream ends and
/// never reaches the later packet.
#[cfg(any(target_os = "linux", test))] // same gate as its only caller
fn least_ns(packets: u64, min_gap_ns: u64, max_lead_ns: u64) -> Option<u64> {
    let paced = packets
        .checked_mul(LEAST_PERIOD_NS)?
        .saturating_sub(max_lead_ns);
    Some(packets.checked_mul(min_gap_ns)?.max(paced))
}

fn decode_position_matches(
    epoch: ContentEpoch,
    frame: u64,
    received: ContentEpoch,
    at: u64,
) -> bool {
    epoch == received && frame == at
}

#[cfg(test)]
#[test]
fn repeated_frame_is_not_a_replacement_epoch_completion() {
    let old = Programme::reserve_epoch().unwrap();
    let current = Programme::reserve_epoch().unwrap();
    assert!(!decode_position_matches(current, 48, old, 48));
    assert!(decode_position_matches(current, 48, current, 48));
}

impl<'a, Sink: FnMut(Datagram<'_>) -> io::Result<()>> Active<'a, '_, '_, Sink> {
    fn poll<C>(
        &mut self,
        clock: &mut BroadcastClock,
        mut now_ns: impl FnMut() -> Option<u64>,
        seek_at: impl FnOnce(u64) -> Option<(SeekReady<'a>, C)>,
    ) -> Result<StreamPoll, StreamError>
    where
        C: FnOnce(&mut SeekApply<'_>),
    {
        let commit = StreamError::Commit;
        if !self.fence.live() {
            return Err(commit(FirstBlockError::Revoked));
        }
        let route = self.run._lease.owner;
        let epoch = route.target.epoch();
        let now = now_ns().ok_or(StreamError::MonotonicLost)?;
        if self.first.is_none() {
            if let Slot::Ready { frame, frames, .. } = &self.slot {
                if *frame != self.content {
                    return Err(StreamError::ForeignCompletion);
                }
                if *frames < FRAMES {
                    return Ok(StreamPoll::Finished {
                        discarded_tail_frames: *frames,
                    });
                }
            }
        }
        let window = match window::packet_window(clock, epoch, now, self.programme, self.budget) {
            Ok(window) => window,
            Err(window::Error::NeedsRefresh) => return Ok(StreamPoll::NeedsRefresh),
            Err(err) => return Err(StreamError::Timing(err)),
        };
        let earliest = self
            .last_admitted
            .map(|last| {
                last.checked_add(self.min_gap_ns.get())
                    .ok_or(StreamError::MissedCadence)
            })
            .transpose()?
            .unwrap_or(now)
            .max(self.due.unwrap_or(now))
            .max(window.earliest_ns());
        if earliest > window.latest_ns() {
            return Err(StreamError::MissedCadence);
        }
        if earliest > now {
            return Ok(StreamPoll::WaitUntil(earliest));
        }
        let mut seek_first = None;
        let mut seek_window = None;
        let mut checked_at = now;
        if self.first.is_none()
            && self.last_admitted.is_some()
            && matches!(self.slot, Slot::Ready { .. })
        {
            if let Some((ready, publish)) = seek_at(self.programme) {
                let mut candidate = Some(ready);
                let programme = self.programme;
                let budget = self.budget;
                {
                    let refresh = &mut || {
                        let decision = match now_ns().filter(|&fresh| fresh >= now) {
                            None => Err(StreamError::MonotonicLost),
                            Some(fresh) => {
                                checked_at = fresh;
                                match window::packet_window(clock, epoch, fresh, programme, budget)
                                {
                                    Ok(w) if w.earliest_ns().max(earliest) > fresh => Ok(Some(
                                        StreamPoll::WaitUntil(w.earliest_ns().max(earliest)),
                                    )),
                                    Ok(_) => Ok(None),
                                    Err(window::Error::NeedsRefresh) => {
                                        Ok(Some(StreamPoll::NeedsRefresh))
                                    }
                                    Err(e) => Err(StreamError::Timing(e)),
                                }
                            }
                        };
                        let safe = matches!(decision, Ok(None));
                        seek_window = Some(decision);
                        safe
                    };
                    publish(&mut |deadline, authority_now| {
                        let Some(ready) = candidate.take() else {
                            return false;
                        };
                        seek_first =
                            self.install_seek(ready, deadline, authority_now, &mut *refresh);
                        seek_first.is_some()
                    });
                }
                if !self.fence.live() {
                    return Err(commit(FirstBlockError::Revoked));
                }
                // A denied authorization may have consumed the rest of the
                // old packet window without ever calling the apply callback.
                if seek_first.is_none() && seek_window.is_none() {
                    checked_at = now_ns()
                        .filter(|&fresh| fresh >= now)
                        .ok_or(StreamError::MonotonicLost)?;
                    match window::packet_window(clock, epoch, checked_at, programme, budget) {
                        Ok(w) if w.earliest_ns().max(earliest) > checked_at => {
                            return Ok(StreamPoll::WaitUntil(w.earliest_ns().max(earliest)));
                        }
                        Ok(_) => (),
                        Err(window::Error::NeedsRefresh) => return Ok(StreamPoll::NeedsRefresh),
                        Err(e) => return Err(StreamError::Timing(e)),
                    }
                }
            }
        }
        if let Some(decision) = seek_window {
            if let Some(wait) = decision? {
                return Ok(wait);
            }
        }
        let first = self.first.take().or_else(|| {
            seek_first.as_ref().map(|samples| Input {
                epoch: self.epoch,
                start_frame: self.content,
                samples,
            })
        });
        let consuming_preroll = first.is_some();
        let input = match first {
            Some(first) => first,
            None => match &self.slot {
                Slot::Ready { frame, scratch, .. } => Input {
                    epoch: self.epoch,
                    start_frame: *frame,
                    samples: scratch,
                },
                _ if now < window.latest_ns() => {
                    return Ok(StreamPoll::WaitUntil(window.latest_ns()))
                }
                _ => return Err(StreamError::DecodeLate),
            },
        };
        render_direct(
            self.render,
            self.output,
            self.basis,
            route.scope,
            self.programme,
            input,
        )
        .map_err(commit)?;
        if !consuming_preroll {
            let Slot::Ready { scratch, .. } =
                std::mem::replace(&mut self.slot, Slot::Loaned(self.content))
            else {
                unreachable!()
            };
            self.slot = Slot::Free(scratch);
        }
        let sampler = RefCell::new(|| now_ns().filter(|&current| current >= checked_at));
        let mut sent = None;
        let mut failure = None;
        let r = self.adapter.poll_fenced_checked(
            self.output,
            clock,
            || sampler.borrow_mut()(),
            |data, clock| {
                let result = (|| {
                    let now = sampler.borrow_mut()().ok_or(StreamError::MonotonicLost)?;
                    let fresh =
                        window::packet_window(clock, epoch, now, self.programme, self.budget)
                            .map_err(StreamError::Timing)?;
                    if fresh.earliest_ns() != now || now < earliest {
                        return Err(StreamError::MissedCadence);
                    }
                    self.fence
                        .send(|| (self.sink)(data))
                        .map_err(commit)?
                        .map_err(|err| commit(FirstBlockError::Transport(err)))?;
                    sent = Some(now);
                    Ok(())
                })();
                if let Err(err) = result {
                    failure = Some(err);
                    Err(io::ErrorKind::Interrupted.into())
                } else {
                    Ok(())
                }
            },
        );
        if let Some(err) = failure {
            return Err(err);
        }
        if r.map_err(|err| commit(FirstBlockError::Rtp(err)))? != (PackedPoll::Block { packets: 1 })
        {
            return Err(commit(FirstBlockError::Block));
        }
        let due = self.due.or(sent).ok_or(StreamError::MissedCadence)?;
        self.due = Some(
            due.checked_add(SCHEDULE_STEP_NS)
                .ok_or(StreamError::MissedCadence)?,
        );
        self.last_admitted = sent;
        self.programme = self
            .programme
            .checked_add(FRAMES as u64)
            .ok_or_else(|| commit(FirstBlockError::Block))?;
        self.content = self
            .content
            .checked_add(FRAMES as u64)
            .ok_or_else(|| commit(FirstBlockError::Block))?;
        Ok(StreamPoll::Sent)
    }

    fn install_seek(
        &mut self,
        ready: SeekReady<'a>,
        deadline: Instant,
        authority_now: &dyn Fn() -> Instant,
        checked_window: impl FnOnce() -> bool,
    ) -> Option<[f32; SAMPLES]> {
        let scope = self.run._lease.owner.scope;
        if !Arc::ptr_eq(&ready.run, &self.run)
            || self.installed_anchor.is_some()
            || ready.programme != self.programme
            || self.output.head() != self.programme
            || !self.output.direct_live()
            || self
                .output
                .reservation_roster(scope, self.run._lease.owner.profile)
                != Some(self.basis.roster)
            || self.output.selection_basis(self.output.id()).ok()?.1 != Some(self.epoch)
            || !ready.preroll.matches(&self.selection)
        {
            return None;
        }
        let frame = ready.preroll.frame();
        let successor = frame.checked_add(FRAMES as u64)?;
        let live = LiveAnchorBasis {
            revision: self._control.revision(),
            domain: scope.domain,
            source: self.basis.source,
            tap: self.basis.tap,
            permission: scope.permission,
            binding: self.basis.binding,
            anchor: self.render.effective_anchor(self.basis.binding)?,
        };
        let next = Anchor {
            epoch: ready.epoch.0,
            programme_frame: self.programme,
            content_frame: frame,
        };
        let reanchor = self
            .render
            .prepare_live_reanchor(self._control, live, next)?;
        // This uses the *reusable* admission CAS. It neither sends nor changes
        // cadence/last_admitted; a concurrent revoke still prevents later send.
        self.fence
            .send(|| {
                if !checked_window() || authority_now() >= deadline {
                    return None;
                }
                let (selection, [first, second]) = ready.preroll.claim(ready.epoch)?;
                reanchor.apply();
                self.installed_anchor = Some(next);
                self.output.install_seek(frame, ready.epoch);
                self.selection = selection;
                self.epoch = ready.epoch;
                self.content = frame;
                self.slot = Slot::Ready {
                    frame: successor,
                    frames: FRAMES,
                    scratch: second,
                };
                Some(first)
            })
            .ok()
            .flatten()
    }
}

impl<Sink> Drop for Active<'_, '_, '_, Sink> {
    fn drop(&mut self) {
        self.fence.revoke();
        self.run.cancelled.store(true, Ordering::Release);
        let _ = self.adapter.abandon(self.output);
        if let Some(installed) = self.installed_anchor {
            self.render
                .clear_live_reanchor(self.basis.binding, installed);
        }
    }
}
