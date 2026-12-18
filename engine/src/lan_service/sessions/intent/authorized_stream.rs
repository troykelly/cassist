//! Private integration with the actual WAV/RTP owner. This does not issue a
//! LAN receipt, change commanded state, or implement a positional proof.
use super::*;
use crate::{
    broadcast_clock::BroadcastClock,
    file_source::LocalWave,
    graph::{NodeId, ProcessingControl, ProcessingRender},
    rtp::Datagram,
    session::{
        output::SessionOutput,
        reservation::{self, Graph, Owner, Stream, StreamError, StreamStart},
    },
};
use std::{io, sync::atomic::AtomicBool};

/// Exactly one trusted registration. A request can name a queue entry, not
/// a path, descriptor, physical owner, graph, receiver or socket destination.
/// The running composition must create one registration per physical output.
pub(super) struct Registered<'a> {
    source_alias: &'a str,
    target_alias: &'a str,
    graph_alias: &'a str,
    wave: &'a LocalWave,
    owner: &'a Owner,
    nodes: (NodeId, NodeId),
    generations: Generations,
    intent: Slot,
}

impl<'a> Registered<'a> {
    pub(super) fn new(
        aliases: [&'a str; 3],
        wave: &'a LocalWave,
        owner: &'a Owner,
        nodes: (NodeId, NodeId),
        generations: Generations,
    ) -> Result<Self, Problem> {
        let [source_alias, target_alias, graph_alias] = aliases;
        if !aliases.iter().all(|id| core::valid_id(id)) {
            return Err(Problem::Invalid);
        }
        Ok(Self {
            source_alias,
            target_alias,
            graph_alias,
            wave,
            owner,
            nodes,
            generations,
            intent: Slot::default(),
        })
    }

    /// Read and authorize the actual graph as well as the complete canonical
    /// queue/target ACL. The registry aliases must match the selected row.
    fn authorize(
        &self,
        b: &Basis,
        sessions: &Sessions,
        user: &Authenticated<'_>,
    ) -> Result<(), Problem> {
        if sessions.catalog.sources[b.source].as_ref() != self.source_alias
            || sessions.catalog.targets[b.target].as_ref() != self.target_alias
        {
            return Err(Problem::NotFound);
        }
        user.authorize(Operation::ReadGraph {
            graph: self.graph_alias,
            scope: Scope {
                targets: &[self.target_alias],
                sources: &[self.source_alias],
                graphs: &[self.graph_alias],
            },
        })?;
        Ok(())
    }

    pub(super) fn capture(
        &self,
        sessions: &Sessions,
        user: &Authenticated<'_>,
        mut request: Capture<'_>,
    ) -> Result<(Selected<'_>, Cancel<'_>), Problem> {
        request.generations = self.generations;
        let (work, cancel) = self.intent.admit(sessions, user, request)?;
        self.authorize(&work.lease.basis, sessions, user)?;
        Ok((
            Selected {
                registry: self,
                work,
            },
            cancel,
        ))
    }
}

pub(super) struct Selected<'a> {
    registry: &'a Registered<'a>,
    work: Work<'a>,
}

/// Owned by the bounded runner: these are an isolated output/render, not an
/// active LAN or device output. The mutable graph and clock are not used under
/// the LAN locks. Owner must own and revoke `stream.fence` on route loss.
pub(super) struct Preflight<'a, 'o, 'c> {
    pub(super) output: &'o mut SessionOutput,
    pub(super) control: &'o ProcessingControl,
    pub(super) render: &'o mut ProcessingRender,
    pub(super) clock: &'c mut BroadcastClock,
    pub(super) scratch: &'o mut [f32],
    pub(super) frame: u64,
    pub(super) stream: StreamStart<'a>,
    pub(super) cancelled: &'a AtomicBool,
}

#[derive(Debug)]
pub(super) enum Error {
    Reservation(reservation::Error),
    Stream(StreamError),
    Retired,
}

impl<'a> Selected<'a> {
    /// All fallible preparation, allocation and file I/O happens here, outside
    /// authority/sessions. The sink is not passed to any callable stream yet.
    pub(super) fn stage<'o, Sink: FnMut(Datagram<'_>) -> io::Result<()>>(
        self,
        input: Preflight<'a, 'o, '_>,
        monotonic: impl Fn() -> (Instant, u64),
        sink: Sink,
    ) -> Result<Staged<'a, 'o, Sink>, Error> {
        let (now, now_ns) = monotonic();
        let basis = &self.work.lease.basis;
        let remaining = basis
            .deadline
            .checked_duration_since(now)
            .ok_or(Error::Retired)?;
        let budget = u64::try_from(remaining.as_nanos()).map_err(|_| Error::Retired)?;
        let deadline = now_ns.checked_add(budget).ok_or(Error::Retired)?;
        let mut retired = false;
        let (source, tap) = self.registry.nodes;
        let ready = self
            .registry
            .owner
            .reserve(
                self.registry.wave,
                input.output,
                input.frame,
                Graph {
                    control: input.control,
                    render: input.render,
                    source,
                    tap,
                },
                input.clock,
                now_ns,
                deadline,
                input.cancelled,
            )
            .map_err(Error::Reservation)?;
        let ready = ready
            .preroll(input.scratch, || {
                let (now, ns) = monotonic();
                if now >= basis.deadline || self.work.lease.token.is_cancelled() {
                    retired = true;
                }
                if retired {
                    deadline
                } else {
                    ns
                }
            })
            .map_err(Error::Reservation)?;
        let (now, ns) = monotonic();
        if retired || now >= basis.deadline || self.work.lease.token.is_cancelled() {
            return Err(Error::Retired);
        }
        let stream = ready
            .start_stream(
                input.output,
                input.control,
                input.render,
                (source, tap),
                input.clock,
                ns,
                input.stream,
                sink,
            )
            .map_err(Error::Stream)?;
        let ready = self.work.ready(monotonic().0).map_err(|_| Error::Retired)?;
        Ok(Staged {
            registry: self.registry,
            ready: Some(ready),
            stream: Some(stream),
        })
    }
}

/// No lending, polling, sink access, or egress until `publish` succeeds.
pub(super) struct Staged<'a, 'o, Sink> {
    registry: &'a Registered<'a>,
    stream: Option<Stream<'a, 'o, 'o, Sink>>,
    ready: Option<Ready<'a>>,
}

impl<'a, 'o, Sink> Staged<'a, 'o, Sink> {
    /// Run under existing authority → sessions with the live registered route.
    /// The linear handoff after a successful claim moves only prebuilt values.
    /// This publishes to the *private engine runner*, not to LAN or watch.
    pub(super) fn publish(
        &mut self,
        live: &Registered<'_>,
        sessions: &Sessions,
        user: &Authenticated<'_>,
        binding: Binding,
        now: Instant,
    ) -> Result<Published<'a, 'o, Sink>, Problem> {
        if !std::ptr::eq(self.registry, live) {
            return Err(Problem::InvalidState);
        }
        let ready = self.ready.take().ok_or(Problem::Unavailable)?;
        live.authorize(&ready.lease.basis, sessions, user)?;
        let claim = ready.claim(sessions, user, binding, live.generations, now)?;
        // On rejection the runner drops staged resources after releasing LAN locks.
        Ok(Published {
            stream: self.stream.take().expect("linear staged stream"),
            _lease: claim._lease,
        })
    }
}

pub(super) struct Published<'a, 'o, Sink> {
    // Stream teardown before releasing the intent. The physical owner also
    // retains its own lease while any already loaned decode is outstanding.
    pub(super) stream: Stream<'a, 'o, 'o, Sink>,
    _lease: Lease<'a>,
}

#[cfg(test)]
mod tests;
