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
- Within one plan and domain, compare the kernel, exact gain bits, output format,
  channel map, ordered canonical upstream slots, permission class and reuse policy.
  Canonical input slots incorporate their upstream plan and position constraints;
  equivalence is transitive through aliased work and taps, not a set of graph IDs.
  Input order and multiplicity are preserved even when distinct upstream IDs
  resolve to the same slot. `Isolated` always schedules separate work; compatible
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
- **Integration outstanding:** build the descriptor and plan from a topology
  candidate and publish them together at the graph's boundary, retiring the old
  plan off the render thread. The current public graph API commits topology
  before descriptors can be validated. Do not use a plan's numeric revision as
  proof that it belongs to a given graph or publish topology and plan separately.

## Bounds and evidence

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
| 1 | 195.1–202.5 | 194.0–199.2 | 2,048 / 2,048 B |
| 2 | 371.5–395.3 | 192.3–197.3 | 4,096 / 2,048 B |
| 32 | 6,036.1–6,269.0 | 314.7–326.7 | 65,536 / 2,048 B |

Run `cargo test --release --locked --test processing processing_cost_probe -- --ignored --nocapture --test-threads=1`.
These are unpaced microbenchmarks with synthetic PCM fixtures, not a release
budget. Pi Zero 2 W, physical or software loopback, drift, stateful fades, decoder
and encoder reuse, allocation instrumentation, wakeups, cycles, RSS, wire bytes,
sink queues, underruns and deadlines are unverified by this slice.
