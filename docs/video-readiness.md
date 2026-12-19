# Decision: one programme, independent audio and video renderers

This extends [continuous local broadcast](architecture.md). The review gate applies
now. Video execution and qualification are **outside the Audio MVP**. Nothing
here claims device support or authorises a new transport, dependency or release.

## Audio MVP review gate

For changes to clocks, playback contracts, routes, processing, fan-out or receiver
progress, answer the applicable questions in the PR with test evidence. Explain
exclusions. Reject changes that break these boundaries; do not require a video
implementation to pass an audio review.

- **Time:** Can a second track map to the same origin without rounding the audio
  head, adopting a source clock or resetting the programme on seek or silence?
- **Types:** Are sample indices, units, channel maps and PCM buffers local to
  explicitly audio contracts? Can a programme identify tracks and their sync
  domain independently of a codec, source, output profile or receiver?
- **Routes:** Can a bus feed another bus? Do pending edits, permission checks,
  cycle rejection, revision ownership and retirement still protect the entire
  candidate? Is the actual activation boundary distinct from acceptance?
- **Isolation:** Can equivalent work share immutable data without sharing queue
  cursors, rights or presentation evidence? Can a slow sink, missing input or
  device loss block a healthy route or advance unplayed content?
- **Cost:** Does audio alone avoid video buffers, workers, GPU probes and codec
  dependencies? Report the [cost and reliability evidence](architecture.md#reliability-and-cost-gate)
  for the affected paths.

Keep [Programme](../engine/src/lib.rs), the [PCM plan](../engine/graph.md) and
[L16 session output](../engine/session-output.md) specialised. Their frame counts
are audio sample frames, not universal timestamps. Do not turn a fixed audio
roster or a borrowed PCM block into the general programme interface. Keep
[transparent AES3](architecture.md#broadcast-input-and-output-boundaries) on its
own typed path. Prefer separate execution plans over a generic per-sample loop.

## Shared time and atomic edits

A programme has a stable identity, a monotonic origin in its sync domain and
independently routable tracks. Audio-only, video-only and paired outputs may
share the same programme. Keep content epochs, programme time, reference-clock
mappings and measured receiver presentation distinct. A seek invalidates old
source work, not the programme origin. Fence stale clock and authority generations.

At a fixed positive rational rate N/D, tick k starts at origin + k × D/N seconds.
Compute each absolute deadline from the index with checked integer arithmetic;
round only at a specified interface, never accumulate rounded intervals. For
aligned tracks at R samples/s, audio boundary k is floor(k × R × D/N) relative
to the audio origin. Use differences of boundaries, not a constant block size.
At 48 kHz and 30000/1001 fps, five video intervals span exactly 8008 samples.
This mapping neither dictates audio buffer sizes nor makes audio wait for video.

Describe each track's kind, time base, sync offset, format and lifetime. Keep
codec initialisation, container headers, decode and presentation timestamps,
duration and random-access dependencies explicit for coded media. Negotiate
transcoding before admission. Qualify the actual receiver's codec profile, level,
sample format and framing. Preserve decode order (DTS) separately from display
order (PTS) when frames reorder. Never forward private source headers to sinks.

Validate typed ports across the complete directed acyclic graph. Require explicit
conversions. Route audio mixes and video composites separately; associate tracks
at outputs, not by mixing unlike buffers. Allow ordered layers, crop, fit, scale,
overlays, cuts and timed transitions. Share source reads across buses where safe.

For a linked edit, prepare all plans and resources off the render path. Commit
one revision and effective programme time before either renderer queues affected
work. For candidate video time t relative to the audio origin, add the signed
sync offset (positive delays audio) before multiplying by R, with checked signed
rational arithmetic throughout. Euclidean floor can place the cut less than 1/R
seconds early. Use ceiling instead when the cut must not precede the adjusted
time. Reject overflow or out-of-range coordinates. Require **each mapped index**
to exceed its track's last irrevocably queued index at commit, not just a future
nominal time. If a rounded sample is already queued, choose a later video tick
and remap all tracks or reject. Split an audio block if necessary. Use
the old revision before each mapped boundary and the new one from that boundary.
If either plan cannot arm in time, defer both or reject before commitment. Never
let independent next-block polls choose the cut. After commitment, use the
fault policy, not a unilateral rollback. Report actual activation per track;
retire old plans only after bounded readers and device work drain.

## The output defines the format

Fix each admitted bus's cadence, dimensions, aspect, scan, pixel format, colour
primaries, transfer, matrix and range. Fix the paired audio format separately.
Only an explicit reconfiguration can change these contracts. For example, a
1920 × 1080 progressive 30000/1001 bus must retain that format through a cut
from 4K60 to portrait 25 fps, a seek, and complete source loss.

For each scheduled tick produce one valid frame with that tick's timestamp.
Select by mapped presentation time from bounded input queues, not arrival order.
Discard obsolete frames, repeat as needed and normalise geometry and colour.
Never wait for input. For a stall, bound the last-good hold in programme time,
then use black or a slate; use the fallback immediately if no valid frame exists.
Never hold revoked content. Missing PCM contributes silence. Resume at the current
tick without a catch-up burst. Fallback preserves time, not proof of source progress.

## Admission and shared work

- Decode once per equivalent source and selection, composite once per equivalent
  bus and encode once per compatible rendition. Include authority, epoch, ordered
  inputs, transforms, sync domain, format, codec configuration, bitrate, keyframe
  policy and compatible state/lifetime where relevant. Share immutable surfaces
  and packets, not transport headers or sender state. Bound leases, queues and
  pools. Share coded data only with compatible configuration, sample format and
  framing. On join, overrun recovery or reconfiguration supply current initialisation
  and a verified closed random-access point that decodes without prior frames.
  For example, AVC could use an IDR with matching SPS/PPS; this is not a codec
  choice. Fence stale queued pictures and codec references across cuts and
  authority epochs. Never stall other sinks or manufacture presentation.
- Prefer one device for decode → composite → encode. First honour hard pins and
  display affinity. Reject incompatible codecs, formats, throughput, surface
  memory, session limits or insufficient headroom. Include transfer costs and
  other admitted work. Rank feasible devices by measured load with stable ties.
  Do not assume unknown capacity is free. Admit split-device or software paths
  only if their copies, latency and resource budgets also pass.
- Reserve before publication. Reject unsustainable routes rather than lower fps,
  resolution or sync guarantees. Monitor sustained load off the renderer with
  hysteresis. Prepare and validate a replacement before a scheduled migration.
  On abrupt failure, use a prequalified fallback if available; otherwise report
  the affected output unavailable. Count missed deadlines even if timestamps
  stay correct. Never reset unrelated programmes or stall audio for GPU work.

## Evidence before video support

Use synthetic fixtures. Define device-specific deadline, skew, drift, resource
and recovery limits before qualification. Publish observed failures as well as
successes; a correct timestamp sequence alone does not prove on-time delivery.

| Exercise | Required evidence |
| --- | --- |
| Fake-clock soak at integer and fractional rates, including 30000/1001 and 60000/1001 | Exact tick counts, absolute timestamps, audio boundaries, wrap and clock-jump handling; no cumulative drift |
| Mixed rates, variable timestamps, resize, signal loss, reconnect, seek and stale work | Stable output format and session; account for every repeat, discard, fallback and missed deadline |
| Linked cuts, fades, layered buses, conflicting edits and cancellation | One effective revision, bounded quantisation error, no stale frames, cycles or leaked leases |
| Signed offsets and a future tick at 1601.6 samples with sample 1601 already queued | Defer or reject the floor cut for both tracks; a no-earlier cut maps to 1602 and still checks both horizons |
| Join or reconfigure with reordered pictures, stale references or mismatched initialisation | Decode independently in DTS order, present in PTS order and exclude prior-authority content |
| One to many sinks, late joins, slow readers and different rights or renditions | Actual decoder/compositor/encoder counts, queue and pool bounds, isolation and keyframe recovery |
| Saturation, allocation failure, GPU loss and migration | Admission decisions, transfer bytes, CPU/GPU load, peak memory, deadline tails, recovery time and uninterrupted unrelated audio |
| Common-clock flash and impulse capture at start, steady state, load and rejoin | Physical A/V and inter-device skew, p50/p95/p99/max, drift and recovery per device and firmware |

Apply the separate [LAN Cast MoQ qualification](architecture.md#future-local-cast-video).
Only [bounded paid Android remote previews](remote-browse.md#future-paid-android-video-source-previews-only)
may use Cloudflare MoQ. Neither previews nor control sockets are playback paths.

## Design references, not dependencies

Conspect at `4d8a41e`: [clock](https://github.com/conspect-studio/conspect/blob/4d8a41e/crates/multiview-engine/src/clock.rs),
[frame selection](https://github.com/conspect-studio/conspect/blob/4d8a41e/crates/multiview-engine/src/drive.rs),
[buses](https://github.com/conspect-studio/conspect/blob/4d8a41e/crates/multiview-engine/src/switcher_bus.rs),
[device admission](https://github.com/conspect-studio/conspect/blob/4d8a41e/crates/multiview-hal/src/select.rs),
[placement](https://github.com/conspect-studio/conspect/blob/4d8a41e/crates/multiview-engine/src/placement.rs)
and [packet sharing](https://github.com/conspect-studio/conspect/blob/4d8a41e/crates/multiview-output/src/fanout.rs).
These are design precedents, not performance evidence. Do not import source or
assets under [Conspect's terms](https://github.com/conspect-studio/conspect/blob/4d8a41e/LICENSE)
into the Apache-2.0 engine. Require separate compatible rights and a
[licence review](../LICENSE) before reuse, including codecs and SDKs.
