# Bounded shared PCM processing

This is the PCM planning and execution slice of [ADR 0001](../docs/architecture.md)
and [issue #12](https://github.com/troykelly/cassist/issues/12). It accepts
caller-owned decoded `f32` PCM. It runs gain/channel selection and ordered mixes;
output taps merely borrow the resulting samples. It is not a source, decoder,
encoder, transport, sink queue or clock.

## Plan and ownership

- Compile one immutable schedule from a [validated graph snapshot](graph.md) and
  one descriptor per node, off the render thread. Source slots are unique per
  plan, even if independently selected sources have the same format and position.
  Plan compilation identity also prevents stale source bindings after recompiles,
  separate graphs, or a removed and reused node ID. No scratch, state or cached
  output survives from another plan. This is conservative: the caller rebinds
  sources even on an unrelated edit.
- Before scheduling, walk backwards from every output, including buses that feed
  other outputs. Only gains and mixes reaching a tap get kernels and PCM scratch.
  Removing the last tap leaves the upstream topology editable, with no scheduled
  arithmetic. All descriptors, edges and source inputs still validate in their
  original order. A dormant branch cannot turn a larger graph into a direct-only
  route. The reverse pass uses one flag per node on the control thread, with at
  most 128 nodes and 512 input edges; render does no reachability checks.
- Within one plan and domain, compare the kernel, exact gain bits, output format,
  channel map, ordered upstream edge identities, permission class and reuse policy.
  A source edge names its bound input slot; a processing edge names its canonical
  kernel result, so equivalence can be transitive through shared processing.
  An output edge additionally names its bus within this plan. A direct source
  edge and an edge through a bus, or edges through two different buses, are distinct
  even if they borrow the same PCM. Multiple reads from one bus need no copy;
  compatible downstream work on that same bus can still share. Input order and
  multiplicity are preserved even when edges resolve to the same PCM slot.
  `Isolated` always schedules separate work; compatible
  `Continuity` labels can share the current stateless arithmetic, but do not
  implement state transfer or history-bearing kernels.
- Permission labels are assigned by the trusted engine, including revocation
  generations. All edges, including taps, must preserve the class exactly. No
  cross-class mixing is supported. Accessing a tap requires its matching label;
  labels are not credentials, and external callers must not choose them. Source
  lookup, authorization, relabeling and revocation enforcement remain control-side.
- In one render call, validate the domain, block interval and all input bindings,
  PCM lengths, content epochs and source positions against their anchors. Fail
  before running any kernel on mismatched input. The caller owns the timeline,
  source stall/gap and seek policy. All sources have the same rate; resampling,
  clipping and format/codec negotiation are outside this module.
- Render uses exclusive preallocated scratch and runs each scheduled kernel once
  per call in dependency order. A block borrow exposes immutable PCM until the
  next render call; it owns no allocation and cannot pin old output. Scratch is
  overwritten, not reused as a result across blocks. Consumer handoff outside
  this borrow requires independently bounded storage and sink backpressure.
- Scratch writes and reads use the same current `frames × channels` prefix of
  an earlier, non-overlapping slot reserved for `max_frames × channels`. Source
  slices are validated to that same current-length rule before execution. Mix
  requires identical formats; gain maps validate all input channel indices and
  both chunks iterators cover exactly `frames` frames, even with different channel
  counts. No stale scratch suffix is read or exposed. The chained gain/mix test
  checks every output sample for 4, 1 and 3 frames in that order with channel
  expansion and contraction, changing PCM and both direct scratch and bus inputs.
- **Integration:** `graph::processing_graph` compiles from the private validated
  candidate and publishes topology and plan together, retiring the old pair
  off the render thread. The [publication contract](graph.md) requires source
  bindings from the active block handle and rejects a transaction if either
  topology or descriptors are invalid. The standalone plan API is not a graph
  attachment mechanism; numeric revisions alone do not prove graph identity.

## Bounds and evidence

`Plan::block_work(frames)` counts the compiled schedule once per explicit
control-side query, not per render. For each distinct kernel let `S` be the
requested frame count times its output channels. A gain performs `S` scalar
multiplications. A mix with `N` inputs copies `S` samples and performs
`(N - 1) × S` additions. Aliased taps add no kernels. Reserved PCM scratch
is reported in bytes at the compiled maximum block length even for short blocks.
The scan takes linear time in unique kernels and constant auxiliary space.
These are logical operations, not measured cycles, memory traffic or an admission
decision. They exclude input checks, caller buffers, metadata, tap delivery,
codecs and transport.

Topology limits are 128 nodes and 512 edges. A plan caps blocks at 1,024 frames
and channels at 8. At most 127 kernels can consume scratch (at least one node must
be a source in a nonempty DAG), each with at most 32 KiB, for at most 3.969 MiB of
PCM scratch per plan. This does not include the caller's inputs or allocator
overhead. Metadata is bounded by node and edge counts; there is no network, heap
allocation, synchronization or destruction of owning storage in `render`. Control
interning uses an exact linear scan over previously scheduled work; candidate
search is bounded by node count and each comparison by input arity. The 63-tap
limit test checks 32,768 versus 2,064,384 scratch bytes for one versus 63 kernels,
and confirms stable addresses over repeated full-size blocks. It is not an RSS
or allocator-instrumented soak.

The optimized elapsed-time probe compares the same 48 kHz, 256-frame stereo
PCM gain/swap and tap lookups, with equivalent sharing enabled versus isolated
work. Three runs of 10,000 blocks per cell on the ARM64 Linux development host,
Rust 1.100.0 (elapsed ns/block, min–max):

| Taps | Isolated | Shared | PCM scratch isolated/shared |
| ---: | ---: | ---: | ---: |
| 1 | 195.2–213.0 | 195.8–212.5 | 2,048 / 2,048 B |
| 2 | 386.7–421.1 | 197.4–218.2 | 4,096 / 2,048 B |
| 32 | 6,220.8–6,305.1 | 328.6–350.4 | 65,536 / 2,048 B |

Run `cargo test --release --locked --test processing processing_cost_probe -- --ignored --nocapture --test-threads=1`.
These are unpaced microbenchmarks with synthetic PCM fixtures, not a release
budget. Pi Zero 2 W, physical or software loopback, drift, stateful fades, decoder
and encoder reuse, allocation instrumentation, wakeups, cycles, RSS, wire bytes,
sink queues, underruns and deadlines are unverified by this slice.
