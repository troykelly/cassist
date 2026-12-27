//! Private integration with the actual WAV/RTP owner. This does not expose a
//! LAN command/receipt or attest to sink presentation.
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
    url_source::FixedHttpsWave,
};
use std::{
    io,
    sync::{atomic::AtomicBool, Arc},
};

mod composition;
mod transaction;
mod worker;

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
    url: Option<Arc<UrlRegistration>>,
}

/// Catalog lineage and the exact single prospective URL binding for this
/// owner. Distinct registrations cannot lend each other grants, even if they
/// were configured with identical alias strings.
struct UrlRegistration {
    local: SourceRef,
    source: SourceRef,
}

/// One owning policy already resolved by the trusted composition; it is
/// consumed even on denial. No request can supply a URL or create a grant.
#[must_use]
pub(super) struct UrlGrant {
    registration: Arc<UrlRegistration>,
    session: Id,
    policy: FixedHttpsWave,
    valid_through: Instant,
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
            url: None,
        })
    }

    pub(super) fn with_url(
        mut self,
        catalog: &SessionCatalog,
        alias: &str,
    ) -> Result<Self, Problem> {
        let local = catalog.source(self.source_alias).ok_or(Problem::Invalid)?;
        let source = catalog.source(alias).ok_or(Problem::Invalid)?;
        if self.url.is_some()
            || local.same(source)
            || !catalog
                .targets
                .iter()
                .any(|target| target.as_ref() == self.target_alias)
        {
            return Err(Problem::Invalid);
        }
        self.url = Some(Arc::new(UrlRegistration {
            local: local.clone(),
            source: source.clone(),
        }));
        Ok(self)
    }

    pub(super) fn url_grant(
        &self,
        session: &str,
        policy: FixedHttpsWave,
        valid_through: Instant,
    ) -> Result<UrlGrant, Problem> {
        Ok(UrlGrant {
            registration: Arc::clone(self.url.as_ref().ok_or(Problem::InvalidState)?),
            session: Id::new(session)?,
            policy,
            valid_through,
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
        self.authorize_selection(b.source, b.target, sessions, user)
    }

    fn authorize_selection(
        &self,
        source: SourceScope,
        target: usize,
        sessions: &Sessions,
        user: &Authenticated<'_>,
    ) -> Result<(), Problem> {
        if sessions.catalog.source_for_scope(source).map(SourceRef::id) != Some(self.source_alias)
            || sessions.catalog.targets.get(target).map(AsRef::as_ref) != Some(self.target_alias)
            || self.url.as_ref().is_some_and(|url| {
                !sessions
                    .catalog
                    .source_for_scope(source)
                    .is_some_and(|r| r.same(&url.local))
            })
        {
            return Err(Problem::NotFound);
        }
        self.authorize_graph(self.source_alias, user)
    }

    fn authorize_graph(&self, source: &str, user: &Authenticated<'_>) -> Result<(), Problem> {
        user.authorize(Operation::ReadGraph {
            graph: self.graph_alias,
            scope: Scope {
                targets: &[self.target_alias],
                sources: &[source],
                graphs: &[self.graph_alias],
            },
        })?;
        Ok(())
    }

    /// The canonical prospective queue entry must still name the exact
    /// configured source and catalog, not another instance's equal alias.
    fn authorize_url_entry(
        &self,
        registration: &Arc<UrlRegistration>,
        session: &core::Session,
        entry: &str,
        sessions: &Sessions,
        user: &Authenticated<'_>,
    ) -> Result<(), Problem> {
        if !self
            .url
            .as_ref()
            .is_some_and(|r| Arc::ptr_eq(r, registration))
            || sessions
                .catalog
                .targets
                .get(session.target)
                .map(AsRef::as_ref)
                != Some(self.target_alias)
            || !sessions
                .catalog
                .source_for_scope(registration.source.scope())
                .is_some_and(|r| r.same(&registration.source))
            || !session
                .queue
                .iter()
                .any(|e| e.id == entry && e.source.same(&registration.source))
        {
            return Err(Problem::InvalidState);
        }
        self.authorize_graph(registration.source.id(), user)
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
/// active LAN or device output. The owner must close `stream.fence` on route
/// loss. Only the bounded clock/window recheck runs under the LAN locks.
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
        sample: impl Fn() -> Option<(Instant, u64, u64)>,
        monotonic: impl Fn() -> Option<u64>,
        authority_now: impl Fn() -> Instant,
        sink: Sink,
    ) -> Result<Staged<'a, 'o, Sink>, Error> {
        let (now, lower, now_ns) = sample().ok_or(Error::Retired)?;
        let basis = &self.work.lease.basis;
        let remaining = basis
            .deadline
            .checked_duration_since(now)
            .ok_or(Error::Retired)?;
        let budget = u64::try_from(remaining.as_nanos()).map_err(|_| Error::Retired)?;
        let deadline = lower.checked_add(budget).ok_or(Error::Retired)?;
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
                let ns = monotonic();
                if ns.is_none()
                    || authority_now() >= basis.deadline
                    || self.work.lease.token.is_cancelled()
                {
                    retired = true;
                }
                if retired {
                    deadline
                } else {
                    ns.unwrap_or(deadline)
                }
            })
            .map_err(Error::Reservation)?;
        let ns = monotonic().ok_or(Error::Retired)?;
        let now = authority_now();
        if retired || now >= basis.deadline || self.work.lease.token.is_cancelled() {
            return Err(Error::Retired);
        }
        let fence = input.stream.fence;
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
        let ready = self
            .work
            .ready(authority_now())
            .map_err(|_| Error::Retired)?;
        Ok(Staged {
            registry: self.registry,
            ready: Some(ready),
            stream: Some(stream),
            fence,
        })
    }
}

/// No lending, polling, sink access, or egress until canonical commit succeeds.
pub(super) struct Staged<'a, 'o, Sink> {
    registry: &'a Registered<'a>,
    stream: Option<Stream<'a, 'o, 'o, Sink>>,
    ready: Option<Ready<'a>>,
    fence: &'a crate::session::reservation::HandoffFence,
}

pub(super) struct Published<'a, 'o, Sink> {
    // Stream teardown before releasing the intent. The physical owner also
    // retains its own lease while any already loaned decode is outstanding.
    pub(super) stream: Stream<'a, 'o, 'o, Sink>,
    fence: std::sync::Arc<crate::session::reservation::HandoffFence>,
    _lease: Lease<'a>,
    resource_deadline: Instant,
}

#[cfg(test)]
mod tests;
