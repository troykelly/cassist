//! Bounded graph topology and block-boundary publication for one render domain.
//!
//! One control owner serializes transactions against the latest accepted revision,
//! including unpublished edits. One render owner borrows a complete publication
//! for a block. Intermediate pending revisions may be coalesced, never partially
//! published. Use [`processing_graph`] to publish topology and PCM work together.

use crate::processing::{
    Anchor, Binding, Block, CompileError, Domain, Input, Permission, Plan, RenderError,
    SourceInput, Spec, Stats,
};
use std::sync::{Arc, Mutex, TryLockError};

pub const MAX_NODES: usize = 128;
pub const MAX_EDGES: usize = 512;
pub const MAX_CHANGES: usize = 1024;

/// Identity scoped to a graph. A removed ID can be reused in a later revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct NodeId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Source,
    Transform,
    Mix,
    /// A tap or bus. Its output can feed other nodes as well as subscribers.
    Output,
}

/// Changes apply in listed order to a private candidate, not the visible graph.
/// Node removal also removes all incident edges. Input order is connection order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Add(NodeId, NodeKind),
    Remove(NodeId),
    Connect(NodeId, NodeId),
    Disconnect(NodeId, NodeId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphError {
    SelfLink(NodeId),
    Cycle,
    Stale {
        expected: u64,
        actual: u64,
    },
    RevisionExhausted,
    MissingNode(NodeId),
    DuplicateNode(NodeId),
    InvalidInputs(NodeId),
    DuplicateEdge(NodeId, NodeId),
    MissingEdge(NodeId, NodeId),
    NodeLimit,
    EdgeLimit,
    ChangeLimit,
    /// Retry against the latest revision; no edit was accepted.
    Busy,
    Poisoned,
}

#[derive(Clone)]
struct Node {
    id: NodeId,
    kind: NodeKind,
    created_revision: u64,
    inputs: Vec<NodeId>,
}

/// Immutable, validated DAG. Node identities and input ordering are stable
/// within a snapshot. No owning reference to a snapshot escapes this module.
pub struct Snapshot {
    revision: u64,
    // Sorted by ID for bounded, allocation-free binary-search lookup.
    nodes: Vec<Node>,
    order: Vec<NodeId>,
    edges: usize,
}

impl Snapshot {
    fn empty() -> Self {
        Self {
            revision: 0,
            nodes: Vec::new(),
            order: Vec::new(),
            edges: 0,
        }
    }

    fn candidate(&self, revision: u64) -> Self {
        Self {
            revision,
            nodes: self.nodes.clone(),
            order: Vec::with_capacity(self.nodes.len()),
            edges: self.edges,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// All nodes in dependency order, once each, including disconnected sources.
    pub fn order(&self) -> &[NodeId] {
        &self.order
    }

    pub fn inputs(&self, id: NodeId) -> Option<&[NodeId]> {
        self.index(id).ok().map(|i| self.nodes[i].inputs.as_slice())
    }

    pub fn kind(&self, id: NodeId) -> Option<NodeKind> {
        self.index(id).ok().map(|i| self.nodes[i].kind)
    }

    /// Distinguishes new node lifetimes after an ID has been removed and reused.
    /// This is necessary but not sufficient to establish processing-state reuse.
    pub fn created_revision(&self, id: NodeId) -> Option<u64> {
        self.index(id).ok().map(|i| self.nodes[i].created_revision)
    }

    fn index(&self, id: NodeId) -> Result<usize, usize> {
        self.nodes.binary_search_by_key(&id, |node| node.id)
    }

    fn require(&self, id: NodeId) -> Result<usize, GraphError> {
        self.index(id).map_err(|_| GraphError::MissingNode(id))
    }

    fn apply(&mut self, change: Change) -> Result<(), GraphError> {
        match change {
            Change::Add(id, kind) => {
                let i = match self.index(id) {
                    Ok(_) => return Err(GraphError::DuplicateNode(id)),
                    Err(i) => i,
                };
                if self.nodes.len() == MAX_NODES {
                    return Err(GraphError::NodeLimit);
                }
                self.nodes.insert(
                    i,
                    Node {
                        id,
                        kind,
                        created_revision: self.revision,
                        inputs: Vec::new(),
                    },
                );
            }
            Change::Remove(id) => {
                let i = self.require(id)?;
                self.edges -= self.nodes.remove(i).inputs.len();
                for node in &mut self.nodes {
                    if let Some(i) = node.inputs.iter().position(|&input| input == id) {
                        node.inputs.remove(i);
                        self.edges -= 1;
                    }
                }
            }
            Change::Connect(from, to) => {
                self.require(from)?;
                let i = self.require(to)?;
                if from == to {
                    return Err(GraphError::SelfLink(from));
                }
                if self.nodes[i].inputs.contains(&from) {
                    return Err(GraphError::DuplicateEdge(from, to));
                }
                if self.edges == MAX_EDGES {
                    return Err(GraphError::EdgeLimit);
                }
                self.nodes[i].inputs.push(from);
                self.edges += 1;
            }
            Change::Disconnect(from, to) => {
                self.require(from)?;
                let i = self.require(to)?;
                let inputs = &mut self.nodes[i].inputs;
                let j = inputs
                    .iter()
                    .position(|&input| input == from)
                    .ok_or(GraphError::MissingEdge(from, to))?;
                inputs.remove(j);
                self.edges -= 1;
            }
        }
        Ok(())
    }

    fn validate(&mut self) -> Result<(), GraphError> {
        // Kahn's algorithm. Adjacency scratch is control-side only; the render
        // thread sees the precomputed plan, never performs a topology sort.
        let count = self.nodes.len();
        let mut outgoing = vec![Vec::new(); count];
        let mut indegree = [0usize; MAX_NODES];
        let mut ready = [0usize; MAX_NODES];
        let mut len = 0;
        for (i, node) in self.nodes.iter().enumerate() {
            let n = node.inputs.len();
            if !match node.kind {
                NodeKind::Source => n == 0,
                NodeKind::Transform | NodeKind::Output => n == 1,
                NodeKind::Mix => n > 0,
            } {
                return Err(GraphError::InvalidInputs(node.id));
            }
            indegree[i] = n;
            if n == 0 {
                ready[len] = i;
                len += 1;
            }
            for &input in &node.inputs {
                outgoing[self.require(input)?].push(i);
            }
        }
        self.order.clear();
        let mut head = 0;
        while head < len {
            let i = ready[head];
            head += 1;
            self.order.push(self.nodes[i].id);
            for &next in &outgoing[i] {
                indegree[next] -= 1;
                if indegree[next] == 0 {
                    ready[len] = next;
                    len += 1;
                }
            }
        }
        if self.order.len() != count {
            return Err(GraphError::Cycle);
        }
        Ok(())
    }
}

struct Exchange<T> {
    pending: Option<T>,
    retired: Option<T>,
}

impl<T> Exchange<T> {
    fn shared() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            pending: None,
            retired: None,
        }))
    }

    fn publish(exchange: &Mutex<Self>, candidate: T) -> Result<(), GraphError> {
        // Keep allocation, validation and destruction outside the lock. On
        // any lock error the unpublished candidate is dropped by the writer.
        let (superseded, retired) = {
            let mut exchange = exchange.try_lock().map_err(lock_error)?;
            (exchange.pending.replace(candidate), exchange.retired.take())
        };
        drop((superseded, retired));
        Ok(())
    }

    fn collect(exchange: &Mutex<Self>) -> Result<(), GraphError> {
        let retired = exchange.try_lock().map_err(lock_error)?.retired.take();
        drop(retired);
        Ok(())
    }

    fn activate(exchange: &Mutex<Self>, current: &mut T) {
        if let Ok(mut exchange) = exchange.try_lock() {
            if exchange.retired.is_none() {
                if let Some(candidate) = exchange.pending.take() {
                    exchange.retired = Some(std::mem::replace(current, candidate));
                }
            }
        }
    }
}

fn prepare(latest: &Snapshot, expected: u64, changes: &[Change]) -> Result<Snapshot, GraphError> {
    if expected != latest.revision() {
        return Err(GraphError::Stale {
            expected,
            actual: latest.revision(),
        });
    }
    if changes.len() > MAX_CHANGES {
        return Err(GraphError::ChangeLimit);
    }
    let revision = expected
        .checked_add(1)
        .ok_or(GraphError::RevisionExhausted)?;
    let mut candidate = latest.candidate(revision);
    for &change in changes {
        candidate.apply(change)?;
    }
    candidate.validate()?;
    Ok(candidate)
}

/// Single writer; callers that handle concurrent edits must serialize their
/// calls here. Revision comparison happens after serialization, not before.
pub struct Control {
    latest: Arc<Snapshot>,
    exchange: Arc<Mutex<Exchange<Arc<Snapshot>>>>,
}

impl Control {
    /// Latest accepted revision, which may be ahead of the visible revision.
    pub fn revision(&self) -> u64 {
        self.latest.revision()
    }

    pub fn latest(&self) -> &Snapshot {
        &self.latest
    }

    /// Commit one transaction or reject it without changing accepted state.
    /// A transaction can refer to pending nodes, not only rendered nodes.
    pub fn submit(&mut self, expected: u64, changes: &[Change]) -> Result<u64, GraphError> {
        let candidate = Arc::new(prepare(&self.latest, expected, changes)?);
        Exchange::publish(&self.exchange, Arc::clone(&candidate))?;
        self.latest = candidate;
        Ok(self.revision())
    }

    /// Call from the control loop, even when there are no more edits. It takes
    /// retired snapshots only after the render owner has finished their block.
    pub fn collect_retired(&mut self) -> Result<(), GraphError> {
        Exchange::collect(&self.exchange)
    }
}

fn lock_error<T>(error: TryLockError<T>) -> GraphError {
    match error {
        TryLockError::WouldBlock => GraphError::Busy,
        TryLockError::Poisoned(_) => GraphError::Poisoned,
    }
}

/// Single render owner. The borrowed snapshot cannot survive a later mutable
/// boundary call. Drop this owner only after the render thread has quiesced.
pub struct Render {
    current: Arc<Snapshot>,
    exchange: Arc<Mutex<Exchange<Arc<Snapshot>>>>,
}

impl Render {
    pub fn current(&self) -> &Snapshot {
        &self.current
    }

    /// Attempt one publication at a block boundary. If the exchange is busy or
    /// poisoned, continue the previous complete plan. No allocation, graph
    /// destruction, waiting, reference-count increments or retry loops here.
    pub fn begin_block(&mut self) -> &Snapshot {
        Exchange::activate(&self.exchange, &mut self.current);
        &self.current
    }
}

/// Create one graph domain (revision zero, the empty plan).
pub fn graph() -> (Control, Render) {
    let current = Arc::new(Snapshot::empty());
    let exchange = Exchange::shared();
    (
        Control {
            latest: Arc::clone(&current),
            exchange: Arc::clone(&exchange),
        },
        Render { current, exchange },
    )
}

/// An entire processing transaction failed. Neither error accepts a revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessingSubmitError {
    Graph(GraphError),
    Compile(CompileError),
}

struct Prepared {
    snapshot: Arc<Snapshot>,
    plan: Plan,
}

/// Single writer for a graph with mandatory PCM plans. Serialize writers here
/// and call [`Self::collect_retired`] periodically even without edits.
pub struct ProcessingControl {
    latest: Arc<Snapshot>,
    exchange: Arc<Mutex<Exchange<Box<Prepared>>>>,
    domain: Domain,
    max_frames: usize,
}

impl ProcessingControl {
    pub(crate) fn max_frames(&self) -> usize {
        self.max_frames
    }

    pub fn latest(&self) -> &Snapshot {
        &self.latest
    }

    /// Latest accepted revision, which may be ahead of the visible revision.
    pub fn revision(&self) -> u64 {
        self.latest.revision()
    }

    /// Apply changes and compile the complete descriptor set for the resulting
    /// topology before accepting either. An empty change list updates only the
    /// descriptors but still advances the revision and replaces source bindings.
    /// No detached plan or caller-asserted snapshot identity is accepted.
    pub fn submit(
        &mut self,
        expected: u64,
        changes: &[Change],
        specs: &[Spec<'_>],
    ) -> Result<u64, ProcessingSubmitError> {
        let snapshot = Arc::new(
            prepare(&self.latest, expected, changes).map_err(ProcessingSubmitError::Graph)?,
        );
        let plan = Plan::compile(&snapshot, self.domain, self.max_frames, specs)
            .map_err(ProcessingSubmitError::Compile)?;
        let candidate = Box::new(Prepared {
            snapshot: Arc::clone(&snapshot),
            plan,
        });
        Exchange::publish(&self.exchange, candidate).map_err(ProcessingSubmitError::Graph)?;
        self.latest = snapshot;
        Ok(self.revision())
    }

    /// Release both the retired topology and processing storage on control.
    pub fn collect_retired(&mut self) -> Result<(), GraphError> {
        Exchange::collect(&self.exchange)
    }
}

/// Single render owner. Stop render work and drop off the real-time path.
pub struct ProcessingRender {
    current: Box<Prepared>,
    exchange: Arc<Mutex<Exchange<Box<Prepared>>>>,
    domain: Domain,
}

/// Exact visible direct route expected by the private active source owner.
#[derive(Clone, Copy)]
pub(crate) struct LiveAnchorBasis {
    pub(crate) revision: u64,
    pub(crate) domain: Domain,
    pub(crate) source: NodeId,
    pub(crate) tap: NodeId,
    pub(crate) permission: Permission,
    pub(crate) binding: Binding,
    pub(crate) anchor: Anchor,
}

/// A checked exclusive borrow; dropping it does not alter render state.
pub(crate) struct LiveReanchor<'a> {
    slot: &'a mut Option<Anchor>,
    next: Anchor,
}

impl LiveReanchor<'_> {
    pub(crate) fn apply(self) {
        *self.slot = Some(self.next);
    }
}

impl ProcessingRender {
    /// Inspect the visible topology without attempting publication.
    pub fn current(&self) -> &Snapshot {
        &self.current.snapshot
    }

    pub(crate) fn current_sources(&self) -> &[SourceInput] {
        self.current.plan.sources()
    }

    pub(crate) fn matches_control(&self, control: &ProcessingControl, domain: Domain) -> bool {
        self.domain == domain && Arc::ptr_eq(&self.current.snapshot, &control.latest)
    }

    pub(crate) fn effective_anchor(&self, binding: Binding) -> Option<Anchor> {
        self.current.plan.effective_anchor(binding)
    }

    /// Retire only this owner's exact overlay. A replacement publication or
    /// another cutover must not be changed by stale teardown.
    pub(crate) fn clear_live_reanchor(&mut self, binding: Binding, installed: Anchor) -> bool {
        if self.effective_anchor(binding) != Some(installed) {
            return false;
        }
        let slot = self.current.plan.live_anchor_slot();
        if *slot != Some(installed) {
            return false;
        }
        *slot = None;
        true
    }

    /// Validate against the exact accepted and visible plan, not merely a
    /// revision number. The borrowed control excludes a new submit until the
    /// checked token is consumed, and borrowing render excludes activation.
    pub(crate) fn prepare_live_reanchor<'a>(
        &'a mut self,
        control: &'a ProcessingControl,
        basis: LiveAnchorBasis,
        next: Anchor,
    ) -> Option<LiveReanchor<'a>> {
        let [source] = self.current_sources() else {
            return None;
        };
        // A pending newer publication is necessarily a different snapshot,
        // including a descriptor-only submit using the same topology.
        if !Arc::ptr_eq(&self.exchange, &control.exchange)
            || !self.matches_control(control, basis.domain)
            || self.current.snapshot.revision() != basis.revision
            || self.current.plan.revision() != basis.revision
            // Unscheduled branches are still part of the authorized topology.
            || self.current.snapshot.order().len() != 2
            || !self.current.plan.is_direct_route(
                basis.source,
                basis.tap,
                basis.permission,
                basis.binding,
            )
            || self.effective_anchor(basis.binding) != Some(basis.anchor)
            || next.epoch == 0
            || next.epoch == basis.anchor.epoch
            // Startup proves the active mapping equals the nominal anchor;
            // no installed overlay may be indistinguishable from it.
            || next.epoch == source.anchor.epoch
            || next.programme_frame < basis.anchor.programme_frame
        {
            return None;
        }
        Some(LiveReanchor {
            slot: self.current.plan.live_anchor_slot(),
            next,
        })
    }

    /// Once per output block, attempt one nonblocking activation. On contention,
    /// poison, or occupied retirement, keep using the previous complete pair.
    pub fn begin_block(&mut self) -> ProcessingBlock<'_> {
        Exchange::activate(&self.exchange, &mut self.current);
        ProcessingBlock {
            prepared: &mut self.current,
            domain: self.domain,
        }
    }
}

/// One boundary's matched topology and processing plan. Consumes the handle to
/// render once. Neither it nor the PCM borrow can survive a later boundary.
///
/// ```compile_fail
/// use cassist_engine::{graph::processing_graph, processing::Domain};
/// let (_, mut render) = processing_graph(Domain(1), 1).unwrap();
/// let pcm = render.begin_block().render(0, 1, &[]).unwrap();
/// render.begin_block(); // Cannot retire scratch while PCM is borrowed.
/// drop(pcm);
/// ```
pub struct ProcessingBlock<'a> {
    prepared: &'a mut Prepared,
    domain: Domain,
}

impl<'a> ProcessingBlock<'a> {
    pub fn snapshot(&self) -> &Snapshot {
        &self.prepared.snapshot
    }

    /// Supply verified input PCM in this order, with these exact tokens.
    pub fn sources(&self) -> &[SourceInput] {
        self.prepared.plan.sources()
    }

    pub fn stats(&self) -> Stats {
        self.prepared.plan.stats()
    }

    /// Render at the caller's programme coordinate. No clock is advanced here.
    pub fn render(
        self,
        start_frame: u64,
        frames: usize,
        inputs: &'a [Input<'a>],
    ) -> Result<Block<'a>, RenderError> {
        self.prepared
            .plan
            .render(self.domain, start_frame, frames, inputs)
    }
}

/// Create a PCM-processing graph with fixed domain and block capacity. Revision
/// zero is a matched empty topology and empty plan, with no taps.
pub fn processing_graph(
    domain: Domain,
    max_frames: usize,
) -> Result<(ProcessingControl, ProcessingRender), CompileError> {
    let latest = Arc::new(Snapshot::empty());
    let plan = Plan::compile(&latest, domain, max_frames, &[])?;
    let exchange = Exchange::shared();
    Ok((
        ProcessingControl {
            latest: Arc::clone(&latest),
            exchange: Arc::clone(&exchange),
            domain,
            max_frames,
        },
        ProcessingRender {
            current: Box::new(Prepared {
                snapshot: latest,
                plan,
            }),
            exchange,
            domain,
        },
    ))
}

#[cfg(test)]
mod tests;

#[test]
fn live_reanchor_is_bound_to_the_visible_plan_and_keeps_its_descriptor() {
    use crate::processing::{Format, Operation};

    let domain = Domain(7);
    let permission = Permission(9);
    let source = NodeId(1);
    let tap = NodeId(2);
    let anchor = Anchor {
        epoch: 11,
        programme_frame: 480,
        content_frame: 96,
    };
    let next = Anchor {
        epoch: 12,
        programme_frame: 528,
        content_frame: 240,
    };
    let specs = [
        Spec {
            node: source,
            permission,
            operation: Operation::Source {
                format: Format {
                    rate: 48_000.try_into().unwrap(),
                    channels: 2,
                },
                anchor,
            },
        },
        Spec {
            node: tap,
            permission,
            operation: Operation::Output,
        },
    ];
    let (mut control, mut render) = processing_graph(domain, 48).unwrap();
    control
        .submit(
            0,
            &[
                Change::Add(source, NodeKind::Source),
                Change::Add(tap, NodeKind::Output),
                Change::Connect(source, tap),
            ],
            &specs,
        )
        .unwrap();
    let binding = render.begin_block().sources()[0].binding;
    let basis = LiveAnchorBasis {
        revision: 1,
        domain,
        source,
        tap,
        permission,
        binding,
        anchor,
    };
    assert!(render
        .prepare_live_reanchor(
            &control,
            LiveAnchorBasis {
                permission: Permission(99),
                ..basis
            },
            next,
        )
        .is_none());
    assert!(render
        .prepare_live_reanchor(&control, basis, next)
        .is_some());
    assert_eq!(render.effective_anchor(binding), Some(anchor));
    render
        .prepare_live_reanchor(&control, basis, next)
        .unwrap()
        .apply();
    assert_eq!(render.current_sources()[0].anchor, anchor);
    assert_eq!(render.effective_anchor(binding), Some(next));
    assert!(render
        .prepare_live_reanchor(&control, basis, next)
        .is_none());

    let pcm = [0.25; 96];
    let stale = [Input {
        binding,
        epoch: anchor.epoch,
        start_frame: anchor.content_frame + 48,
        samples: &pcm,
    }];
    assert!(matches!(
        render
            .begin_block()
            .render(next.programme_frame, 48, &stale),
        Err(RenderError::SourcePosition(node)) if node == source
    ));
    let fresh = [Input {
        epoch: next.epoch,
        start_frame: next.content_frame,
        ..stale[0]
    }];
    let block = render
        .begin_block()
        .render(next.programme_frame, 48, &fresh)
        .unwrap();
    assert_eq!(block.output(permission, tap), Some(pcm.as_slice()));

    assert!(!render.clear_live_reanchor(binding, anchor));
    assert_eq!(render.effective_anchor(binding), Some(next));
    assert!(render.clear_live_reanchor(binding, next));
    assert!(!render.clear_live_reanchor(binding, next));
    assert!(!render.clear_live_reanchor(binding, anchor));
    assert_eq!(render.effective_anchor(binding), Some(anchor));
    render
        .prepare_live_reanchor(&control, basis, next)
        .unwrap()
        .apply();

    control.collect_retired().unwrap();
    control.submit(1, &[], &specs).unwrap();
    assert!(render
        .prepare_live_reanchor(
            &control,
            LiveAnchorBasis {
                anchor: next,
                ..basis
            },
            Anchor { epoch: 13, ..next },
        )
        .is_none());
    let replacement = render.begin_block().sources()[0].binding;
    assert_ne!(replacement, binding);
    assert!(!render.clear_live_reanchor(binding, next));
    assert_eq!(render.effective_anchor(binding), None);
    assert_eq!(render.effective_anchor(replacement), Some(anchor));

    // A dormant gain has no scheduled work but this is not a direct-only graph.
    let gain = NodeId(3);
    control
        .submit(
            2,
            &[
                Change::Add(gain, NodeKind::Transform),
                Change::Connect(source, gain),
            ],
            &[
                specs[0],
                specs[1],
                Spec {
                    node: gain,
                    permission,
                    operation: Operation::Gain {
                        gain: 1.0,
                        map: &[0],
                        reuse: crate::processing::Reuse::Stateless,
                    },
                },
            ],
        )
        .unwrap();
    let block = render.begin_block();
    assert_eq!(block.stats().kernels, 0);
    let binding = block.sources()[0].binding;
    assert!(render
        .prepare_live_reanchor(
            &control,
            LiveAnchorBasis {
                revision: 3,
                binding,
                ..basis
            },
            next
        )
        .is_none());
}
