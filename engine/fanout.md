# Bounded shared L16 payloads (issue #12)

The [continuous broadcast ADR](../docs/architecture.md) separates shared media
work from transport state. `fanout::Fanout` handles one continuous authorized
PCM stream from a resolved output bus or session mix. It does not implement
transport, clock recovery, negotiation, a service, or a release target.

## Bindings and media

- The trusted engine creates one fan-out per compatible upstream, synchronization
  domain, authorization generation, fixed input format and playback lifetime.
  At admission it resolves `Scope` from current authority, not from receiver
  input. Bind each subscription to the authenticated adapter on the control
  path. The scope and process-local handles are not network credentials.
- Attach `Producer` to the PCM handoff when the engine selects that upstream.
  Do not relabel incoming work with the current producer on dequeue. A stale
  producer, noncontiguous frame range, or malformed block cannot modify the
  current fan-out. If the engine changes incompatible upstream identity,
  playback position or access generation, cancel the old fan-out and construct
  a new one at the current programme frame; do not use a graph revision alone
  as identity. Submit the renderer's final PCM (including fades), or explicit
  silence on the same timeline. Do not infer elapsed time from block count.
- Within one fan-out the complete packing profile is the ordered channel map.
  The input sample rate and input channel count are fixed and the only encoding
  is [RFC 3551 L16](https://www.rfc-editor.org/rfc/rfc3551#section-4.5.11):
  interleaved two's-complement 16-bit samples, most significant byte first.
  The original standard-library encoder scales by 32,768, rounds ties away
  from zero, saturates to the 16-bit range and encodes NaN as silence. It does
  not resample or dither. The payload view includes the unwrapped programme
  frame range, rate and profile, not a media container or RTP header. Final
  channel-order negotiation, MTU slicing, timestamps, sequence numbers and
  receiver response headers belong to adapters. No source header enters here.

## Backpressure and lifecycle

- Each active profile is packed once per published block, regardless of reader
  count. Reading advances only that subscription's cursor and borrows the
  same immutable payload. No lock, blocking I/O, allocation or sleep occurs
  in publish/read. The caller serializes access; do not hold a borrow across
  I/O, and do not place a render loop behind a transport-held lock. Cross-thread
  adapters need their own bounded nonblocking handoff, not an unbounded copy
  queue. A dequeue is not send, decode or playback evidence.
- Reserve a whole-block ring per supported profile. New subscriptions begin
  at the current head and never replay older payloads. A reader that would lose
  an unread block becomes stalled and no longer triggers packing. Its cursor
  occupies one fixed slot until rejoin or disconnect. Reset the adapter on
  `Resync` and rejoin with the current grant; the new token starts at the then
  live head. Suspend affected presentation accounting on loss. If the adapter
  cannot deliver a previously dequeued block, disconnect and join afresh.
- `drain` fixes an individual reader's cutoff. Live publication may still
  overwrite its history, so drain can end with `Resync` instead of `Drained`.
  `finish` seals the whole fan-out, retaining only already readable blocks.
  The engine must bound drain time and disconnect non-draining readers. Use
  `disconnect` for individual revocation and `cancel` for immediate stream
  cancellation; neither is a graceful drain. Cancel or discard adapter copies
  separately. After readers retire, drop the fan-out off the render path to
  free all allocations. There are no internal tasks, clocks or external payload
  owners to reclaim. Cancellation invalidates access but does not zero memory.

## Cost and verification

Payload capacity is `history_blocks * max_frames * 2 * sum(profile_channels)`;
there are also fixed range, reader and profile arrays. Caps are 64 history
blocks, 1,024 frames per block, eight channels, 32 profiles, 128 readers and
8 MiB of payload per fan-out. The engine must also bound aggregate admission
across fan-outs. Publication scans the configured reader slots once, then packs
only required profiles. Read is constant time and does not copy payload bytes.
There is no dependency, imported media, or proprietary codec. Code uses the
[engine licence](../LICENSE).

`Fanout::preflight` validates the same layout as construction without allocating
or minting a producer identity. It reports logical bytes for profile records,
block ranges and reader slots (excluding inline state and allocator overhead),
retained PCM bytes for the unique profile rings, and the number of reader slots
visited per successful publish, including empty slots. More readers sharing a
profile add metadata and scan work, not another PCM ring. These counts do not
measure CPU time or account for other engine components. Preflight does not
reserve resources, guarantee allocation success, or implement measured aggregate
admission. The per-fan-out caps above are unchanged.

Run `cargo test --locked --offline --test fanout` for wire vectors, isolation,
read and drop behavior, integration with two overlapping announcement fades
and independent presentation evidence, and a 50,000-block synthetic wrap and
reconfiguration soak. For the unpaced release-profile cost comparison use:

```sh
cargo test --locked --offline --release --test fanout_cost -- --ignored --exact measure_fanout_cost --nocapture --test-threads=1
python3 /path/to/arm-lab/lab.py --repo "$PWD" check --test fanout_cost --ignored measure_fanout_cost
```

The probe has 20,000 blocks per mode, 480 frames per block at nominal 48 kHz,
four input channels, 16 configured two-channel maps, eight ring slots, and five
rotated repetitions. It compares one, two and sixteen readers with one profile
against two and sixteen distinct profiles. It verifies pack count, packed bytes,
readable bytes and queue depth. It reports elapsed nanoseconds, not CPU cycles.
The ring reserves 245,760 payload bytes in every mode, and depth reaches one
block with no drops. Shared mode packs 38.4 MB per trial regardless of readers;
16 distinct profiles pack 614.4 MB. Sixteen readers consume views covering
614.4 MB either way. No bytes cross a network.

Observed median ns/block on the native ARM64 LinuxKit development VM (Linux
7.0.14, Rust 1.100.0):

| Readers / active profiles | Workstation VM | Same VM, lab CPU 0 and 512 MiB virtual address limit |
| --- | ---: | ---: |
| 1 / 1 | 590 | 609 |
| 2 / 1 | 608 | 589 |
| 16 / 1 | 716 | 719 |
| 2 / 2 | 1,201 | 1,187 |
| 16 / 16 | 9,433 | 9,452 |

The constrained cost probe process used about 10.9 MiB peak RSS and had 11
voluntary and 79 involuntary context switches across all modes. Those are
whole-process results, not per-mode CPU or wakeup counters. Allocation-free
publish and read follow from the fixed arrays; allocator instrumentation and
cycle counters were not available in this run.

This is not a real-time deadline, paced wakeup/underrun, concurrent transport,
physical loopback, or Zero 2 W qualification. Upstream fade processing remains
outside the probe; the packer sees only the resulting PCM. Profile/track
extensions for other codecs or video require explicit compatibility and lifetime
rules before reuse.
