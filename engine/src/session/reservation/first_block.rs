//! Exactly one unpaced first-block handoff, not a playback or socket owner.
use super::{Error, Graph, Lease, Ready};
use crate::{
    aes67_sdp,
    broadcast_clock::BroadcastClock,
    graph::{NodeId, ProcessingControl, ProcessingRender},
    processing,
    rtp::{
        session::{self as rtp_session, SessionRtp},
        Datagram, PackedPoll,
    },
    session::{
        output::{self, SessionOutput},
        SessionId,
    },
    Input,
};
use std::{
    cell::RefCell,
    io,
    sync::atomic::{AtomicU8, Ordering},
};

pub(super) const FRAMES: usize = 48;
const SENDING: u8 = 1;
const REVOKED: u8 = 2;
const ARMED: u8 = 4;

/// One linearizable permit for immediate, nonblocking transport admission.
/// Use one fresh fence per commit. Revocation never reopens a fence.
#[derive(Default)]
pub struct HandoffFence(AtomicU8, tokio::sync::Notify);

impl HandoffFence {
    pub(crate) fn revoked(&self) -> bool {
        self.0.load(Ordering::Acquire) & REVOKED != 0
    }

    /// Returns true if no admitted sender is still in flight. False means at
    /// most one already admitted send may complete; nothing new may enter.
    pub fn revoke(&self) -> bool {
        let before = self.0.fetch_or(REVOKED, Ordering::AcqRel);
        if before & (REVOKED | SENDING) == 0 {
            self.1.notify_one();
        }
        before & SENDING == 0
    }

    /// One owning waiter; cancellation-safe. Await only outside owner locks.
    #[allow(dead_code)] // private worker is not attached to a live service yet
    pub(crate) async fn drained(&self) {
        loop {
            if self.is_drained() {
                return;
            }
            self.1.notified().await;
        }
    }

    #[cfg(test)]
    pub(crate) fn send_in_fixture<T>(
        &self,
        emit: impl FnOnce() -> T,
    ) -> Result<T, FirstBlockError> {
        self.arm()?.send(emit)
    }

    pub(crate) fn is_drained(&self) -> bool {
        self.0.load(Ordering::Acquire) & (REVOKED | SENDING) == REVOKED
    }

    pub(super) fn arm(&self) -> Result<ArmedFence<'_>, FirstBlockError> {
        self.0
            .compare_exchange(0, ARMED, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| FirstBlockError::Revoked)?;
        Ok(ArmedFence(self))
    }
}

pub(super) struct ArmedFence<'a>(&'a HandoffFence);

impl ArmedFence<'_> {
    fn admit(&self) -> Result<Permit<'_>, FirstBlockError> {
        self.0
             .0
            .compare_exchange(ARMED, SENDING, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| FirstBlockError::Revoked)?;
        Ok(Permit(self.0))
    }

    pub(super) fn live(&self) -> bool {
        self.0 .0.load(Ordering::Acquire) == ARMED
    }

    pub(super) fn revoke(&self) {
        self.0.revoke();
    }

    pub(super) fn send<T>(&self, emit: impl FnOnce() -> T) -> Result<T, FirstBlockError> {
        self.0
             .0
            .compare_exchange(ARMED, SENDING, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| FirstBlockError::Revoked)?;
        struct Complete<'a>(&'a HandoffFence);
        impl Drop for Complete<'_> {
            fn drop(&mut self) {
                // If revoked while Sending, retain the terminal bit.
                if self
                    .0
                     .0
                    .compare_exchange(SENDING, ARMED, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    self.0 .0.store(REVOKED, Ordering::Release);
                    self.0 .1.notify_one();
                }
            }
        }
        let _complete = Complete(self.0);
        Ok(emit())
    }
}

impl Drop for ArmedFence<'_> {
    fn drop(&mut self) {
        self.0.revoke();
    }
}

struct Permit<'a>(&'a HandoffFence);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        // This is one-shot even when transport rejects the packet or unwinds.
        self.0 .0.store(REVOKED, Ordering::Release);
        self.0 .1.notify_one();
    }
}

#[derive(Debug)]
pub enum FirstBlockError {
    Reservation(Error),
    Revoked,
    Block,
    Graph(processing::RenderError),
    Output(output::Error),
    Rtp(rtp_session::Error),
    Clock(aes67_sdp::Error),
    Transport(io::Error),
}

/// A private RTP claim plus the original physical lease and sealed first
/// payload. No other code can advance or reset this output before handoff.
#[must_use]
pub struct FirstBlock<'a, 'o> {
    adapter: SessionRtp,
    output: &'o mut SessionOutput,
    _graph: &'o ProcessingControl,
    _render: &'o mut ProcessingRender,
    fence: ArmedFence<'a>,
    lease: Lease<'a>,
    owner: SessionId,
    start: u64,
    committed_ns: u64,
}

impl<'a> Ready<'a, '_> {
    /// Trusted engine commit; caller must already serialize authority. Does
    /// not perform a LAN CAS or emit a packet. Fixed direct graph, no active
    /// overlay/timer, fresh roster and exactly one 48-frame stereo packet.
    /// After commit, cancellation is through `fence.revoke()`, not the
    /// worker's precommit cancellation flag.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_first<'o>(
        self,
        output: &'o mut SessionOutput,
        control: &'o ProcessingControl,
        render: &'o mut ProcessingRender,
        nodes: (NodeId, NodeId),
        clock: &mut BroadcastClock,
        now_ns: u64,
        fence: &'a HandoffFence,
        ssrc: u32,
        sequence: u16,
    ) -> Result<FirstBlock<'a, 'o>, FirstBlockError> {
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
        .map_err(FirstBlockError::Reservation)?;
        if self.wave.frames() != FRAMES
            || control.max_frames() < FRAMES
            || !output.direct_first_block()
        {
            return Err(FirstBlockError::Block);
        }
        let start = self.basis.programme_frame;
        start
            .checked_add(FRAMES as u64)
            .ok_or(FirstBlockError::Block)?;
        let owner = output.id();
        let route = self.lease.owner;
        let fence = fence.arm()?;
        let adapter = SessionRtp::bind(
            output,
            owner,
            rtp_session::Binding {
                endpoint: output.endpoint(0).ok_or(FirstBlockError::Block)?,
                scope: route.scope,
                profile: route.profile,
                route: route.target,
                ssrc,
                sequence,
            },
            clock,
            now_ns,
        )
        .map_err(FirstBlockError::Rtp)?;
        let active = FirstBlock {
            adapter,
            output,
            _graph: control,
            _render: render,
            fence,
            lease: self.lease,
            owner,
            start,
            committed_ns: now_ns,
        };
        let (_, first) = self
            .wave
            .commit(active.output)
            .map_err(|err| FirstBlockError::Reservation(Error::Source(err)))?;
        render_direct(
            active._render,
            active.output,
            self.basis,
            route.scope,
            start,
            first,
        )?;
        Ok(active)
    }
}

pub(super) fn render_direct(
    render: &mut ProcessingRender,
    output: &mut SessionOutput,
    basis: super::Basis,
    scope: crate::fanout::Scope,
    start: u64,
    first: Input<'_>,
) -> Result<(), FirstBlockError> {
    let end = start
        .checked_add(FRAMES as u64)
        .ok_or(FirstBlockError::Block)?;
    let [source] = render.current_sources() else {
        return Err(FirstBlockError::Block);
    };
    let input = [processing::Input {
        binding: source.binding,
        epoch: render
            .effective_anchor(source.binding)
            .ok_or(FirstBlockError::Block)?
            .epoch,
        start_frame: first.start_frame,
        samples: first.samples,
    }];
    let block = render.begin_block();
    if block.sources().first().map(|source| source.binding) != Some(basis.binding) {
        return Err(FirstBlockError::Block);
    }
    let rendered = block
        .render(start, FRAMES, &input)
        .map_err(FirstBlockError::Graph)?;
    let samples = rendered
        .output(scope.permission, basis.tap)
        .ok_or(FirstBlockError::Block)?;
    let mut pcm = [0.; 2 * FRAMES];
    let result = output
        .render(
            output.id(),
            start,
            Some(Input { samples, ..first }),
            [None; 2],
            &mut pcm,
        )
        .map_err(FirstBlockError::Output)?;
    if result.rendered.frames != (start..end) || result.published.dropped_subscribers != 0 {
        return Err(FirstBlockError::Block);
    }
    Ok(())
}

impl FirstBlock<'_, '_> {
    /// Consume the committed block with at most one synchronous transport
    /// call. No sleeping, queuing, retries or pacing. The injected emitter
    /// must not defer this send and must be nonblocking. `now_ns` must sample
    /// the live owner's monotonic source. No presentation is inferred.
    pub fn handoff(
        mut self,
        clock: &mut BroadcastClock,
        now_ns: impl FnMut() -> u64,
        emit: impl FnOnce(Datagram<'_>) -> io::Result<()>,
    ) -> Result<(), FirstBlockError> {
        let now_ns = RefCell::new(now_ns);
        let mut emit = Some(emit);
        let mut result = Ok(());
        let polled = self.adapter.poll_fenced(
            self.output,
            clock,
            || now_ns.borrow_mut()(),
            |data, clock| {
                result = (|| {
                    let emit = emit.take().ok_or(FirstBlockError::Block)?;
                    let now = now_ns.borrow_mut()();
                    if now < self.committed_ns {
                        return Err(FirstBlockError::Reservation(Error::ClockRegressed));
                    }
                    self.lease
                        .check_deadline(now)
                        .map_err(FirstBlockError::Reservation)?;
                    let route = &self.lease.owner.target;
                    for frame in [self.start, self.start + FRAMES as u64 - 1] {
                        route
                            .rtp_start(clock, now, frame, 0, 0)
                            .map_err(FirstBlockError::Clock)?;
                    }
                    let _permit = self.fence.admit()?;
                    emit(data).map_err(FirstBlockError::Transport)
                })();
                if result.is_ok() {
                    Ok(())
                } else {
                    Err(io::ErrorKind::Interrupted.into())
                }
            },
        );
        result?;
        if polled.map_err(FirstBlockError::Rtp)? != (PackedPoll::Block { packets: 1 }) {
            return Err(FirstBlockError::Block);
        }
        Ok(())
    }
}

impl Drop for FirstBlock<'_, '_> {
    fn drop(&mut self) {
        self.fence.0.revoke();
        // Applies before the physical lease is dropped, even on unwind. No
        // packet or cursor survives for a replacement roster to replay.
        let _ = self.adapter.abandon(self.output);
        debug_assert_eq!(self.owner, self.output.id());
    }
}
