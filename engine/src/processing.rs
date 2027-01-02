//! Control-compiled interleaved PCM work, reused only within one render block.
//!
//! Inputs are already decoded/resampled. This module has no timeline, sink
//! queues or I/O. Compile and drop plans off the render thread.

use crate::graph::{NodeId, NodeKind, Snapshot, MAX_NODES};
use std::num::NonZeroU32;

pub const MAX_CHANNELS: usize = 8;
pub const MAX_BLOCK_FRAMES: usize = 1024;

/// Opaque to the planner; the engine assigns one label per programme timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Domain(pub u64);

/// Engine-assigned equivalence class of access rights, including revocation
/// generation. This is a comparison label, not a credential or policy engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permission(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub rate: NonZeroU32,
    pub channels: u8,
}

/// Map programme frames to the corresponding content selection and frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub epoch: u64,
    pub programme_frame: u64,
    pub content_frame: u64,
}

/// Only the caller knows whether otherwise identical work can share its
/// continuity context. These kernels do not carry history between blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reuse {
    Stateless,
    /// An engine-assigned state/lifetime equivalence class scoped to this plan.
    Continuity(u64),
    /// There is no compatibility proof; always schedule separate work.
    Isolated,
}

#[derive(Clone, Copy, Debug)]
pub enum Operation<'a> {
    Source {
        format: Format,
        anchor: Anchor,
    },
    /// Each output channel names an input channel (zero-based). Repeats are
    /// allowed. Gains and mix sums are floating point, without hard clipping.
    Gain {
        gain: f32,
        map: &'a [u8],
        reuse: Reuse,
    },
    /// Sum in edge connection order; every input must have the same format.
    Mix {
        reuse: Reuse,
    },
    /// Read-only alias of one work result. Carries no subscriber state.
    Output,
}

#[derive(Clone, Copy, Debug)]
pub struct Spec<'a> {
    pub node: NodeId,
    pub permission: Permission,
    pub operation: Operation<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompileError {
    BlockLimit,
    SpecLimit,
    Missing(NodeId),
    Unknown(NodeId),
    Duplicate(NodeId),
    Kind(NodeId),
    Descriptor(NodeId),
    Permission(NodeId),
    Format(NodeId),
    Capacity,
    IdentityExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderError {
    Domain,
    Block,
    SourceCount,
    SourceBinding(NodeId),
    SourcePosition(NodeId),
    SourceLength(NodeId),
}

/// Unique per compilation and source slot, including separate graphs and
/// revisions with reused node IDs. Never infer one from a topology revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    plan: u64,
    slot: usize,
}

pub struct SourceInput {
    pub node: NodeId,
    pub created_revision: u64,
    pub binding: Binding,
    pub permission: Permission,
    pub format: Format,
    pub anchor: Anchor,
}

#[derive(Clone, Copy)]
pub struct Input<'a> {
    pub binding: Binding,
    pub epoch: u64,
    pub start_frame: u64,
    pub samples: &'a [f32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub kernels: usize,
    /// Reserved PCM capacity, excluding caller-owned source samples and metadata.
    pub scratch_bytes: usize,
}

/// Logical work of one valid block after kernel sharing, not CPU instructions or time.
/// Sample counts are scalar `f32` values across all output channels of each kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockWork {
    pub gain_kernels: usize,
    pub mix_kernels: usize,
    /// One multiply per mapped output sample.
    pub gain_multiplies: usize,
    /// The first input of each mix initializes its output.
    pub mix_copied_samples: usize,
    /// One addition per output sample for each remaining input.
    pub mix_additions: usize,
    /// Full plan reservation in bytes, independent of this block's length.
    pub scratch_bytes: usize,
}

// Physical PCM location and format, not necessarily the logical edge identity.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Signal {
    storage: Storage,
    format: Format,
}

// Within one plan bare signals identify unique source slots or canonical
// kernels. An output bus is a separate logical port even if it borrows the
// same samples as another edge. Bus IDs are scoped to this compiled snapshot.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Edge {
    signal: Signal,
    bus: Option<NodeId>,
}

impl Edge {
    fn samples<'a>(&self, frames: usize, scratch: &'a [f32], inputs: &[Input<'a>]) -> &'a [f32] {
        self.signal.samples(frames, scratch, inputs)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Storage {
    Source(usize),
    Scratch(usize),
}

impl Signal {
    fn samples<'a>(&self, frames: usize, scratch: &'a [f32], inputs: &[Input<'a>]) -> &'a [f32] {
        match self.storage {
            Storage::Source(slot) => inputs[slot].samples,
            Storage::Scratch(start) => &scratch[start..start + self.len(frames)],
        }
    }

    fn len(self, frames: usize) -> usize {
        frames * usize::from(self.format.channels)
    }
}

#[derive(PartialEq, Eq)]
enum Kernel {
    Gain {
        input: Edge,
        gain_bits: u32,
        map: [u8; MAX_CHANNELS],
    },
    Mix(Box<[Edge]>),
}

struct Work {
    permission: Permission,
    reuse: Reuse,
    kernel: Kernel,
    result: Signal,
}

#[derive(Clone, Copy)]
struct Port {
    permission: Permission,
    edge: Edge,
}

/// One control-compiled plan and its exclusive render scratch. No buffers
/// escape a block borrow. For atomic graph/plan publication, use
/// [`crate::graph::processing_graph`] rather than pairing detached plans by revision.
pub struct Plan {
    domain: Domain,
    revision: u64,
    max_frames: usize,
    sources: Vec<SourceInput>,
    // The private direct owner may reanchor its sole input without editing the
    // compiled source descriptor. Replacement plans start without an override.
    live_anchor: Option<Anchor>,
    taps: Vec<(NodeId, Port)>,
    work: Vec<Work>,
    scratch: Box<[f32]>,
}

impl Plan {
    /// Validate an exact descriptor set for one graph, in any descriptor order.
    /// All edges must stay within one permission class. All sources use the
    /// domain's fixed sample rate, and only the channel count can be converted.
    pub fn compile(
        snapshot: &Snapshot,
        domain: Domain,
        max_frames: usize,
        specs: &[Spec<'_>],
    ) -> Result<Self, CompileError> {
        if !(1..=MAX_BLOCK_FRAMES).contains(&max_frames) {
            return Err(CompileError::BlockLimit);
        }
        if specs.len() > MAX_NODES {
            return Err(CompileError::SpecLimit);
        }
        let mut specs = specs.to_vec();
        specs.sort_unstable_by_key(|spec| spec.node);
        for (i, spec) in specs.iter().enumerate() {
            if i > 0 && specs[i - 1].node == spec.node {
                return Err(CompileError::Duplicate(spec.node));
            }
            if snapshot.kind(spec.node).is_none() {
                return Err(CompileError::Unknown(spec.node));
            }
        }

        let plan_id = crate::identity().map_err(|_| CompileError::IdentityExhausted)?;
        let mut plan = Self {
            domain,
            revision: snapshot.revision(),
            max_frames,
            sources: Vec::new(),
            live_anchor: None,
            taps: Vec::new(),
            work: Vec::new(),
            scratch: Box::default(),
        };
        // Dormant paths propagate format and permission for validation only.
        // They never acquire a fabricated source or scratch address.
        let mut ports = [None::<(Permission, Format, Option<Edge>)>; MAX_NODES];
        let mut sample_rate = None;
        let mut scratch_len = 0;
        let index = |id| specs.binary_search_by_key(&id, |spec| spec.node);

        // Every output is readable, including a bus feeding another output.
        // Leave missing descriptors to the original forward validation order.
        let mut live = [false; MAX_NODES];
        for &node in snapshot.order().iter().rev() {
            let Ok(i) = index(node) else { continue };
            if live[i] || snapshot.kind(node) == Some(NodeKind::Output) {
                live[i] = true;
                for &input in snapshot.inputs(node).expect("validated topology") {
                    if let Ok(j) = index(input) {
                        live[j] = true;
                    }
                }
            }
        }

        for &node in snapshot.order() {
            let i = index(node).map_err(|_| CompileError::Missing(node))?;
            let Spec {
                permission,
                operation,
                ..
            } = specs[i];
            let inputs = snapshot.inputs(node).expect("validated topology");
            let port = |id| {
                let pos = index(id).expect("upstream descriptor already visited");
                let (scope, format, edge) = ports[pos].expect("upstream port already computed");
                if scope != permission {
                    return Err(CompileError::Permission(node));
                }
                Ok((format, edge))
            };

            let (format, edge) = match (snapshot.kind(node).expect("validated topology"), operation)
            {
                (NodeKind::Source, Operation::Source { format, anchor }) => {
                    if !(1..=MAX_CHANNELS).contains(&usize::from(format.channels)) {
                        return Err(CompileError::Descriptor(node));
                    }
                    if *sample_rate.get_or_insert(format.rate) != format.rate {
                        return Err(CompileError::Format(node));
                    }
                    let slot = plan.sources.len();
                    plan.sources.push(SourceInput {
                        node,
                        created_revision: snapshot
                            .created_revision(node)
                            .expect("validated topology"),
                        binding: Binding {
                            plan: plan_id,
                            slot,
                        },
                        permission,
                        format,
                        anchor,
                    });
                    let signal = Signal {
                        format,
                        storage: Storage::Source(slot),
                    };
                    (format, Some(Edge { signal, bus: None }))
                }
                (NodeKind::Transform, Operation::Gain { gain, map, reuse }) => {
                    let (upstream, input) = port(inputs[0])?;
                    if !gain.is_finite()
                        || !(1..=MAX_CHANNELS).contains(&map.len())
                        || map.iter().any(|&channel| channel >= upstream.channels)
                    {
                        return Err(CompileError::Descriptor(node));
                    }
                    let format = Format {
                        channels: map.len() as u8,
                        ..upstream
                    };
                    let edge = live[i].then(|| {
                        let mut mapping = [0; MAX_CHANNELS];
                        mapping[..map.len()].copy_from_slice(map);
                        let kernel = Kernel::Gain {
                            input: input.expect("live gain has a live input"),
                            gain_bits: gain.to_bits(),
                            map: mapping,
                        };
                        let signal =
                            plan.intern(permission, reuse, format, kernel, &mut scratch_len);
                        Edge { signal, bus: None }
                    });
                    (format, edge)
                }
                (NodeKind::Mix, Operation::Mix { reuse }) => {
                    let format = port(inputs[0])?.0;
                    let mut ordered = live[i].then(|| Vec::with_capacity(inputs.len()));
                    for &id in inputs {
                        let (other, edge) = port(id)?;
                        if other != format {
                            return Err(CompileError::Format(node));
                        }
                        if let Some(edges) = &mut ordered {
                            edges.push(edge.expect("live mix has live inputs"));
                        }
                    }
                    let edge = ordered.map(|edges| {
                        let signal = plan.intern(
                            permission,
                            reuse,
                            format,
                            Kernel::Mix(edges.into_boxed_slice()),
                            &mut scratch_len,
                        );
                        Edge { signal, bus: None }
                    });
                    (format, edge)
                }
                (NodeKind::Output, Operation::Output) => {
                    let (format, input) = port(inputs[0])?;
                    let signal = input.expect("output has a live input").signal;
                    let edge = Edge {
                        signal,
                        bus: Some(node),
                    };
                    plan.taps.push((node, Port { permission, edge }));
                    (format, Some(edge))
                }
                _ => return Err(CompileError::Kind(node)),
            };
            ports[i] = Some((permission, format, edge));
        }

        plan.taps.sort_unstable_by_key(|entry| entry.0);
        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(scratch_len)
            .map_err(|_| CompileError::Capacity)?;
        scratch.resize(scratch_len, 0.0);
        plan.scratch = scratch.into_boxed_slice();
        Ok(plan)
    }

    // Exact comparison, avoiding a hash collision or a render-side lookup.
    // Control-side search is capped by MAX_NODES and graph::MAX_EDGES.
    fn intern(
        &mut self,
        permission: Permission,
        reuse: Reuse,
        format: Format,
        kernel: Kernel,
        end: &mut usize,
    ) -> Signal {
        if reuse != Reuse::Isolated {
            if let Some(found) = self.work.iter().find(|work| {
                work.permission == permission
                    && work.reuse == reuse
                    && work.result.format == format
                    && work.kernel == kernel
            }) {
                return found.result;
            }
        }
        let result = Signal {
            storage: Storage::Scratch(*end),
            format,
        };
        // Each kernel reserves at most 1024 * 8 samples, at most 128 kernels.
        *end += result.len(self.max_frames);
        self.work.push(Work {
            permission,
            reuse,
            kernel,
            result,
        });
        result
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Input blocks must be passed in this order, with these binding tokens.
    pub fn sources(&self) -> &[SourceInput] {
        &self.sources
    }

    pub(crate) fn effective_anchor(&self, binding: Binding) -> Option<Anchor> {
        let source = self.sources.get(binding.slot)?;
        (source.binding == binding).then_some(self.live_anchor.unwrap_or(source.anchor))
    }

    pub(crate) fn is_direct_route(
        &self,
        source_node: NodeId,
        tap_node: NodeId,
        permission: Permission,
        binding: Binding,
    ) -> bool {
        let ([source], [(tap, port)]) = (self.sources.as_slice(), self.taps.as_slice()) else {
            return false;
        };
        self.work.is_empty()
            && source.node == source_node
            && source.binding == binding
            && source.permission == permission
            && *tap == tap_node
            && port.permission == permission
            && port.edge.signal.storage == Storage::Source(0)
            && port.edge.signal.format == source.format
    }

    // Borrowed only after the graph owner validates the exact direct route.
    pub(crate) fn live_anchor_slot(&mut self) -> &mut Option<Anchor> {
        &mut self.live_anchor
    }

    pub fn stats(&self) -> Stats {
        Stats {
            kernels: self.work.len(),
            scratch_bytes: std::mem::size_of_val(&*self.scratch),
        }
    }

    /// Control-side scan of the compiled schedule. Excludes source validation,
    /// tap delivery, codecs and transport. Returns `None` for an invalid block
    /// length or an unrepresentable count. Does not inspect or render PCM.
    pub fn block_work(&self, frames: usize) -> Option<BlockWork> {
        if !(1..=self.max_frames).contains(&frames) {
            return None;
        }
        let mut counts = BlockWork {
            gain_kernels: 0,
            mix_kernels: 0,
            gain_multiplies: 0,
            mix_copied_samples: 0,
            mix_additions: 0,
            scratch_bytes: self.stats().scratch_bytes,
        };
        for work in &self.work {
            let samples = frames.checked_mul(usize::from(work.result.format.channels))?;
            match &work.kernel {
                Kernel::Gain { .. } => {
                    counts.gain_kernels = counts.gain_kernels.checked_add(1)?;
                    counts.gain_multiplies = counts.gain_multiplies.checked_add(samples)?;
                }
                Kernel::Mix(inputs) => {
                    let additions = samples.checked_mul(inputs.len().checked_sub(1)?)?;
                    counts.mix_kernels = counts.mix_kernels.checked_add(1)?;
                    counts.mix_copied_samples = counts.mix_copied_samples.checked_add(samples)?;
                    counts.mix_additions = counts.mix_additions.checked_add(additions)?;
                }
            }
        }
        Some(counts)
    }

    /// Execute all unique work once. Validate the entire input block before
    /// writing scratch. A failure exposes no PCM; the timeline owner decides
    /// how to handle the gap. This method never advances the programme clock.
    pub fn render<'a>(
        &'a mut self,
        domain: Domain,
        start_frame: u64,
        frames: usize,
        inputs: &'a [Input<'a>],
    ) -> Result<Block<'a>, RenderError> {
        if domain != self.domain {
            return Err(RenderError::Domain);
        }
        if !(1..=self.max_frames).contains(&frames)
            || start_frame.checked_add(frames as u64).is_none()
        {
            return Err(RenderError::Block);
        }
        if inputs.len() != self.sources.len() {
            return Err(RenderError::SourceCount);
        }
        for (source, input) in self.sources.iter().zip(inputs) {
            if source.binding != input.binding {
                return Err(RenderError::SourceBinding(source.node));
            }
            // Only a validated single-source plan can have this override.
            let anchor = self.live_anchor.unwrap_or(source.anchor);
            let position = start_frame
                .checked_sub(anchor.programme_frame)
                .and_then(|offset| anchor.content_frame.checked_add(offset));
            if anchor.epoch != input.epoch
                || position != Some(input.start_frame)
                || input.start_frame.checked_add(frames as u64).is_none()
            {
                return Err(RenderError::SourcePosition(source.node));
            }
            if input.samples.len() != frames * usize::from(source.format.channels) {
                return Err(RenderError::SourceLength(source.node));
            }
        }

        // Every scratch input comes from an earlier work item, whose disjoint
        // slot reserves max_frames * channels. Both its writer and reader use
        // the current frames * channels prefix; source lengths were validated
        // above. Equal-format mixes therefore receive exact-length slices, and
        // gain sees exactly `frames` complete input and destination chunks.
        for work in &self.work {
            let Storage::Scratch(start) = work.result.storage else {
                unreachable!("kernel storage")
            };
            let (previous, tail) = self.scratch.split_at_mut(start);
            let out = &mut tail[..work.result.len(frames)];
            match &work.kernel {
                Kernel::Gain {
                    input,
                    gain_bits,
                    map,
                } => {
                    let gain = f32::from_bits(*gain_bits);
                    let samples = input.samples(frames, previous, inputs);
                    let channels = usize::from(work.result.format.channels);
                    for (frame, dest) in samples
                        .chunks_exact(usize::from(input.signal.format.channels))
                        .zip(out.chunks_exact_mut(channels))
                    {
                        for (sample, &channel) in dest.iter_mut().zip(map) {
                            *sample = frame[usize::from(channel)] * gain;
                        }
                    }
                }
                Kernel::Mix(ordered) => {
                    let mut ordered = ordered.iter();
                    let first = ordered.next().expect("validated mix arity");
                    out.copy_from_slice(first.samples(frames, previous, inputs));
                    for signal in ordered {
                        for (sample, input) in
                            out.iter_mut().zip(signal.samples(frames, previous, inputs))
                        {
                            *sample += input;
                        }
                    }
                }
            }
        }
        Ok(Block {
            taps: &self.taps,
            scratch: &self.scratch,
            frames,
            inputs,
        })
    }
}

/// A read-only result which cannot be retained across another `render` call.
pub struct Block<'a> {
    taps: &'a [(NodeId, Port)],
    scratch: &'a [f32],
    frames: usize,
    inputs: &'a [Input<'a>],
}

impl Block<'_> {
    fn signal(&self, permission: Permission, node: NodeId) -> Option<Signal> {
        let i = self
            .taps
            .binary_search_by_key(&node, |entry| entry.0)
            .ok()?;
        let port = self.taps[i].1;
        (port.permission == permission).then_some(port.edge.signal)
    }

    pub fn output(&self, permission: Permission, node: NodeId) -> Option<&[f32]> {
        Some(
            self.signal(permission, node)?
                .samples(self.frames, self.scratch, self.inputs),
        )
    }

    pub fn format(&self, permission: Permission, node: NodeId) -> Option<Format> {
        Some(self.signal(permission, node)?.format)
    }
}
