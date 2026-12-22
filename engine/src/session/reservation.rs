//! Precommit owner for one configured physical output; no render or egress.
mod first_block;
mod stream;
use super::output::SessionOutput;
use crate::{
    aes67_sdp::{self, Transmit},
    broadcast_clock::BroadcastClock,
    fanout::{Profile, Scope},
    file_source::{self, LocalWave, PreparedWave, PrerolledWave},
    graph::{NodeId, NodeKind, ProcessingControl, ProcessingRender},
    processing::{Binding, Format},
    rtp::{Encoding, PcmFormat},
    Cohort,
};
pub use first_block::{FirstBlock, FirstBlockError, HandoffFence};
use std::sync::atomic::{AtomicBool, Ordering};
pub use stream::{DecodeJob, Decoded, Stream, StreamError, StreamPoll, StreamStart};
pub(crate) use stream::{SeekApply, SeekReady, SeekWork, SwitchGate, SwitchWork};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Busy,
    Cancelled,
    Expired,
    ClockRegressed,
    Target,
    Graph,
    Clock(aes67_sdp::Error),
    Source(file_source::Error),
}

/// A trusted composition must create exactly one owner per physical output
/// (aliases must resolve to the same owner). This is not a route registry.
/// Replace the owner to reconfigure the target, after all borrows retire.
pub struct Owner {
    target: Transmit,
    scope: Scope,
    profile: Profile,
    occupied: AtomicBool,
}

/// Borrow the actual control and visible render halves; no caller-supplied
/// revision number is accepted as proof of graph freshness.
pub struct Graph<'a> {
    pub control: &'a ProcessingControl,
    pub render: &'a ProcessingRender,
    pub source: NodeId,
    pub tap: NodeId,
}

impl Owner {
    #[allow(dead_code)] // Matched to the sender by private output composition.
    pub(crate) fn destination(&self) -> std::net::SocketAddrV4 {
        self.target.description().destination()
    }

    #[cfg(test)]
    pub(crate) fn reserved_in_fixture(&self) -> bool {
        self.occupied.load(Ordering::Acquire)
    }

    pub fn new(target: Transmit, scope: Scope, profile: Profile) -> Result<Self, Error> {
        if PcmFormat::from(target.description().pcm()).encoding() != Encoding::L16
            || profile != Profile::l16(&[0, 1]).map_err(|_| Error::Target)?
        {
            return Err(Error::Target);
        }
        Ok(Self {
            target,
            scope,
            profile,
            occupied: AtomicBool::new(false),
        })
    }

    /// Reserve this target and validate one authorized descriptor for an
    /// existing live output. Trusted callers pass a fresh cancellation flag,
    /// a monotonic deadline and the domain's live clock. No I/O or queueing.
    #[allow(clippy::too_many_arguments)]
    pub fn reserve<'a>(
        &'a self,
        source: &'a LocalWave,
        output: &SessionOutput,
        frame: u64,
        graph: Graph<'_>,
        clock: &mut BroadcastClock,
        now_ns: u64,
        deadline_ns: u64,
        cancel: &'a AtomicBool,
    ) -> Result<Reserved<'a>, Error> {
        let lease = Lease::new(self, now_ns, deadline_ns, cancel)?;
        if source.sample_rate().get() != 48_000 || source.channels() != 2 {
            return Err(Error::Source(file_source::Error::DomainMismatch));
        }
        let [graph_source] = graph.render.current_sources() else {
            return Err(Error::Graph);
        };
        let anchor = graph
            .render
            .effective_anchor(graph_source.binding)
            .ok_or(Error::Graph)?;
        if anchor.programme_frame != output.head() || anchor.content_frame != frame {
            return Err(Error::Graph);
        }
        let basis = lease.validate(output, graph, clock, now_ns)?;
        let wave = source
            .prepare_output(output, output.id(), frame)
            .map_err(Error::Source)?;
        Ok(Reserved { lease, basis, wave })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Basis {
    source: NodeId,
    tap: NodeId,
    binding: Binding,
    programme_frame: u64,
    roster: Cohort,
}

struct Lease<'a> {
    owner: &'a Owner,
    admitted_ns: u64,
    deadline_ns: u64,
    cancel: &'a AtomicBool,
}

impl<'a> Lease<'a> {
    fn new(
        owner: &'a Owner,
        admitted_ns: u64,
        deadline_ns: u64,
        cancel: &'a AtomicBool,
    ) -> Result<Self, Error> {
        owner
            .occupied
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| Error::Busy)?;
        Ok(Self {
            owner,
            admitted_ns,
            deadline_ns,
            cancel,
        })
    }

    fn check_time(&self, now_ns: u64) -> Result<(), Error> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        self.check_deadline(now_ns)
    }

    fn check_deadline(&self, now_ns: u64) -> Result<(), Error> {
        if now_ns < self.admitted_ns {
            return Err(Error::ClockRegressed);
        }
        if now_ns >= self.deadline_ns {
            return Err(Error::Expired);
        }
        Ok(())
    }

    fn validate(
        &self,
        output: &SessionOutput,
        graph: Graph<'_>,
        clock: &mut BroadcastClock,
        now_ns: u64,
    ) -> Result<Basis, Error> {
        self.check_time(now_ns)?;
        let scope = self.owner.scope;
        let roster = output
            .reservation_roster(scope, self.owner.profile)
            .ok_or(Error::Target)?;
        let snapshot = graph.render.current();
        let [source] = graph.render.current_sources() else {
            return Err(Error::Graph);
        };
        if !graph.render.matches_control(graph.control, scope.domain)
            || snapshot.order().len() != 2
            || snapshot.kind(graph.source) != Some(NodeKind::Source)
            || snapshot.kind(graph.tap) != Some(NodeKind::Output)
            || snapshot.inputs(graph.tap) != Some(&[graph.source])
            || source.node != graph.source
            || source.permission != scope.permission
            // A fresh owner starts from the compiled mapping, not a prior
            // owner's live selection. Recheck at final precommit as well.
            || graph.render.effective_anchor(source.binding) != Some(source.anchor)
            || source.format
                != (Format {
                    rate: 48_000.try_into().expect("nonzero"),
                    channels: 2,
                })
        {
            return Err(Error::Graph);
        }
        let programme_frame = output.head();
        self.owner
            .target
            .rtp_start(clock, now_ns, programme_frame, 0, 0)
            .map_err(Error::Clock)?;
        Ok(Basis {
            source: graph.source,
            tap: graph.tap,
            binding: source.binding,
            programme_frame,
            roster,
        })
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.owner.occupied.store(false, Ordering::Release);
    }
}

/// The only in-flight preparation for this owner. Cancellation never recycles
/// the slot before the actual worker (and its loaned buffer) returns.
#[must_use]
pub struct Reserved<'a> {
    lease: Lease<'a>,
    basis: Basis,
    wave: PreparedWave<'a>,
}

impl<'a> Reserved<'a> {
    /// Decode once, outside render and authority locks. The injected monotonic
    /// sampler must use the same trusted timebase as the reservation deadline.
    pub fn preroll<'b>(
        self,
        dst: &'b mut [f32],
        mut now_ns: impl FnMut() -> u64,
    ) -> Result<Ready<'a, 'b>, Error> {
        let before = now_ns();
        self.lease.check_time(before)?;
        let wave = self
            .wave
            .preroll(dst, self.lease.cancel)
            .map_err(Error::Source)?;
        let completion_ns = now_ns();
        if completion_ns < before {
            return Err(Error::ClockRegressed);
        }
        self.lease.check_time(completion_ns)?;
        Ok(Ready {
            lease: self.lease,
            basis: self.basis,
            wave,
            completion_ns,
        })
    }
}

/// Held precommit work, not playback authorization, a receipt, or a render
/// publication. Dropping the token retires the reservation without side effects.
#[must_use]
pub struct Ready<'a, 'b> {
    lease: Lease<'a>,
    basis: Basis,
    wave: PrerolledWave<'a, 'b>,
    completion_ns: u64,
}

impl Ready<'_, '_> {
    /// Validate again just before the future owner handoff. This does not
    /// authorize or commit playback; neither render nor a LAN command calls it.
    pub fn validate(
        &self,
        output: &SessionOutput,
        graph: Graph<'_>,
        clock: &mut BroadcastClock,
        now_ns: u64,
    ) -> Result<(), Error> {
        if now_ns < self.completion_ns {
            return Err(Error::ClockRegressed);
        }
        let fresh = self.lease.validate(output, graph, clock, now_ns)?;
        if fresh.roster != self.basis.roster {
            return Err(Error::Target);
        }
        if fresh != self.basis {
            return Err(Error::Graph);
        }
        self.wave.check_output(output).map_err(Error::Source)?;
        let last = output
            .head()
            .checked_add(self.wave.frames() as u64 - 1)
            .ok_or(Error::Target)?;
        self.lease
            .owner
            .target
            .rtp_start(clock, now_ns, last, 0, 0)
            .map_err(Error::Clock)?;
        Ok(())
    }
}
