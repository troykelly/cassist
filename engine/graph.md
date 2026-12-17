# Broadcast graph topology and publication

This component implements the topology and publication part of [ADR 0001](../docs/architecture.md) and [issue #12](https://github.com/troykelly/cassist/issues/12). It does not produce samples or replace the programme clock.

## Control and render contract

One `Control` owns a graph; a service with multiple writers serializes access to it. `submit` compares the expected revision with the latest **accepted** revision, even if the render thread has not seen it. Each edit list changes a private candidate in order. The final candidate must have legal input arities and a complete topological order. One invalid operation invalidates the entire transaction. Output buses have one input and may themselves feed another node. Mix inputs retain connection order; remove a node to remove all incident edges. Limits are 128 nodes, 512 edges and 1,024 changes per transaction, including intermediate edit states. Edits that rewire a complete graph at its limit must disconnect before connecting.

One `Render` calls `begin_block` exactly once before it processes each output block. The returned borrow covers the whole block; safe Rust prevents another boundary while that borrow is still in use. `current` does not publish. If multiple revisions arrive before a boundary, the latest complete snapshot includes prior accepted edits and supersedes the intermediate snapshots. Acceptance is not an acknowledgement of visibility. A caller that needs visibility must report the actual revision consumed at a block boundary.

The handoff uses a single slot for pending work and one for retirement, with one nonblocking `try_lock` attempt per render boundary. The render thread neither waits nor spins. Contention keeps the previous plan for that block. Control holds the lock only for pointer operations; it sorts, allocates and destroys outside it. `Busy` does not commit an edit. On poison, render keeps the previous plan and the service must report the control error; rebuild only after the old renderer stops. The control loop calls `collect_retired` on its normal cadence even without new edits. Extra reader references cannot accumulate: the public snapshot is borrowed, not reference-counted by callers. At quiescent control points at most three snapshots are reachable by the two owners (current, pending/latest, retired). Stop render work before teardown and drop both owners off the real-time path. This safe bounded handoff favors continued playback over a guaranteed cutover deadline under contention.

## Processing publication

Use `processing_graph(domain, max_frames)` for a graph which actually processes
PCM. Its initial revision is a validated empty topology and empty plan. The
topology-only `graph()` and standalone `Plan::compile` remain available for
topology analysis and isolated processing, but are not an attachment interface.
`ProcessingControl::submit(expected, changes, specs)` validates the private
candidate against the latest accepted topology, compiles its exact complete
descriptor set, then publishes the pair as a single boxed owner. A descriptor-only
edit uses an empty change list and advances the revision. No detached plan can
be supplied, nor can topology-only edits bypass processing validation on these
owners. Failure of either validation or the exchange leaves the accepted and
pending states unchanged. Separate graphs with equal revisions are not identity.

`ProcessingRender::begin_block()` returns one handle to the active topology and
its exclusive plan. Inspect the exact topology, source bindings and processing
stats there, supply the matching source inputs, and consume the handle to render
at the programme coordinate. Inputs from a superseded compilation are rejected.
There is no copying, recompile, reference-count adjustment or reclaim at the
boundary. An immutable PCM borrow prevents activation until its last use. Old
scratch and metadata remain in the same retired owner as the snapshot until
control collects it, and coalesced pairs are discarded only on control. The
timeline and gap policy remain with the caller; it must keep source rates
consistent with its domain, resolve input bindings and advance its clock.

## Next render work

- **Processing and reuse:** the attached [PCM planner](processing.md) implements bounded stateless gain/channel mapping, mixes and taps. Decoder and encoder reuse and history-bearing state remain outstanding. Verified reuse must share immutable data, not sink transport state.
- **Envelopes:** attach state to the processing plan, not topology edits per sample. Evaluate envelopes using the programme's sample coordinate; a topology change must not reset the programme clock. When transferring an envelope, check the node lifetime and processing descriptor explicitly.
- **Backpressure:** render only produces immutable output for a bounded sink queue. Defer I/O and transport state to each sink. Graph snapshots do not implement queue policy or keep sink tasks alive. Processing retirement covers the plan and scratch; retained media outside the block borrow must have its own bounded lifetime.

## Evidence and limits

On the ARM64 Linux development host (CPU model not exposed), Rust 1.100.0, optimized `boundary_cost_probe` compared a borrowed `current` without publication to `begin_block` with no pending edit. Three runs of five million boundaries each measured 0.35–0.36 ns per baseline call and 3.52–3.54 ns per boundary call. Reproduce with `cargo test --release --lib boundary_cost_probe -- --ignored --nocapture --test-threads=1`. These are elapsed loop averages, not deadline or contention-tail measurements. Boundary and commit perform no I/O; boundary performs no heap allocation or snapshot destruction. Validation and precomputation are control-side and bounded by the limits above. The reconfiguration test checks reclamation across 1,000 iterations; it is not an RSS or media soak.

Pi Zero 2 W, physical sinks, equivalent versus distinct processing, active fades, loopback, queue depth, wire bytes, cycles, wakeups, RSS, underruns and deadlines remain outside this change. Darwin target checks do not link or run binaries. Do not close issue #12 with this topology component alone.

The attachment change repeats the same probe with the shared generic handoff:
3.51–3.67 ns/boundary before, 3.18–3.21 ns after, and 3.05–3.17 ns for an
unchanged processing boundary (three runs, five million iterations, same ARM64
Linux development host and Rust 1.100.0). For a one-source, one-frame plan, a
serial compile/publish/activate/collect cycle averaged 141.50–150.65 ns over
100,000 iterations per run. That includes control work and is not an activation
latency or maximum-plan benchmark. Reproduce using the same command, which now
also selects `processing_boundary_cost_probe`. No network is involved. At
quiescent control points the same three-owner upper bound applies to pairs;
control may additionally be preparing one candidate. Worst-case retained PCM
scratch is therefore at most 11.91 MiB (15.875 MiB including one candidate),
excluding metadata, allocator overhead and caller-owned samples. Tests cover
coalescing, busy and poisoned exchange behavior, stale writers, retained plans
over 1,000 replacements, live PCM across a concurrent edit and compile-time
exclusion of the next boundary while PCM is borrowed. These are not allocator
instrumentation, device or long-duration soak measurements.
