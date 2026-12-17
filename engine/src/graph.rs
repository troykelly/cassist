//! Bounded graph topology and block-boundary publication for one render domain.
//!
//! One control owner serializes transactions against the latest accepted revision,
//! including unpublished edits. One render owner borrows an immutable snapshot
//! for a complete block. Intermediate pending revisions may be coalesced, never
//! partially published. No graph processing, media or I/O takes place here.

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

#[derive(Default)]
struct Exchange {
    pending: Option<Arc<Snapshot>>,
    retired: Option<Arc<Snapshot>>,
}

/// Single writer; callers that handle concurrent edits must serialize their
/// calls here. Revision comparison happens after serialization, not before.
pub struct Control {
    latest: Arc<Snapshot>,
    exchange: Arc<Mutex<Exchange>>,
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
        if expected != self.revision() {
            return Err(GraphError::Stale {
                expected,
                actual: self.revision(),
            });
        }
        if changes.len() > MAX_CHANGES {
            return Err(GraphError::ChangeLimit);
        }
        let revision = expected
            .checked_add(1)
            .ok_or(GraphError::RevisionExhausted)?;
        let mut candidate = self.latest.candidate(revision);
        for &change in changes {
            candidate.apply(change)?;
        }
        candidate.validate()?;
        let candidate = Arc::new(candidate);
        // Keep allocation, validation and destruction outside the exchange lock.
        let (superseded, retired) = {
            let mut exchange = self.exchange.try_lock().map_err(lock_error)?;
            (
                exchange.pending.replace(Arc::clone(&candidate)),
                exchange.retired.take(),
            )
        };
        self.latest = candidate;
        drop((superseded, retired));
        Ok(revision)
    }

    /// Call from the control loop, even when there are no more edits. It takes
    /// retired snapshots only after the render owner has finished their block.
    pub fn collect_retired(&mut self) -> Result<(), GraphError> {
        let retired = self.exchange.try_lock().map_err(lock_error)?.retired.take();
        drop(retired);
        Ok(())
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
    exchange: Arc<Mutex<Exchange>>,
}

impl Render {
    pub fn current(&self) -> &Snapshot {
        &self.current
    }

    /// Attempt one publication at a block boundary. If the exchange is busy or
    /// poisoned, continue the previous complete plan. No allocation, graph
    /// destruction, waiting, reference-count increments or retry loops here.
    pub fn begin_block(&mut self) -> &Snapshot {
        if let Ok(mut exchange) = self.exchange.try_lock() {
            let exchange = &mut *exchange;
            if let (None, Some(_)) = (&exchange.retired, &exchange.pending) {
                exchange.retired = exchange
                    .pending
                    .take()
                    .map(|candidate| std::mem::replace(&mut self.current, candidate));
            }
        }
        &self.current
    }
}

/// Create one graph domain (revision zero, the empty plan).
pub fn graph() -> (Control, Render) {
    let current = Arc::new(Snapshot::empty());
    let exchange = Arc::new(Mutex::new(Exchange::default()));
    (
        Control {
            latest: Arc::clone(&current),
            exchange: Arc::clone(&exchange),
        },
        Render { current, exchange },
    )
}

#[cfg(test)]
mod tests;
