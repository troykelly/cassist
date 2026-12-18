# RTP over shared L16 fan-out (issue #17)

Use [`PackedOutput`](src/rtp.rs) for an RTP output attached to a resolved
[fan-out](fanout.md). The fan-out owns quantization and channel mapping; RTP
owns packet boundaries, header, sequence, timestamp and transport errors. The
existing direct `Packetizer` still accepts PCM for paths without a fan-out.
Neither one proves presentation or supplies a media clock, SDP or RTCP.

## Ownership and continuity

- On the trusted control path, join with the scope and exact ordered channel
  map resolved for the authenticated adapter. `PackedOutput::join` acquires its
  own opaque subscription at the live programme head and fixes its producer
  identity. It has no entry point for unbound packed bytes. Each poll validates
  the payload's rate, profile and contiguous frame range before delivery.
  Do not change the bound sink or destination during its lifetime. Provide
  independently random initial wire fields for each new RTP session.
- Poll one block only when the adapter can accept that block's packets. The
  owner serializes fan-out access. The callback is synchronous and cannot hold
  the ring view. Do not perform networking behind a render-held lock. Use a
  bounded handoff if the transport runs on another thread; cancellation must
  also discard that handoff. This module does not integrate `SessionOutput`
  or bypass its evidence/authority rules.
- One frame advances the timestamp once, and each attempted full packet
  advances its own sequence. A send or handoff failure returns the undelivered
  interval of the consumed block, disconnects this cursor, and never retries or
  affects other sinks. On ring overwrite, report the lost cursor position and
  any partial interval, then retire only the affected subscription. Use a fresh
  authorized binding and fresh RTP start at the new live frame. The live engine
  timeline and independent receiver loss policy do not reset.
- `drain` freezes this subscription's cutoff; `abandon` immediately disconnects
  it. The owner must call `abandon` before discarding a live adapter (the adapter
  does not own the shared fan-out). A drain can complete with an exact discarded
  final short interval. Do not pad, emit a variable-duration packet, or count
  the discarded interval as delivered/presented. Scope revocation is immediate
  abandonment, not drain.

## Cost and verification

A whole packet inside one block borrows the original packed ring bytes. A
cross-block packet uses one fixed 1220-byte scratch array per sink. There is no
per-packet allocation, quantization or full-packet concatenation. The UDP
adapter submits the RTP header and payload in one vectored nonblocking send.
The kernel still copies media; a cross-thread handoff may also need a copy.
Connect/rejoin and packet scheduling remain outside the real-time render loop.
Wire cost scales with transport count, not encode count. At 48 kHz stereo
with 240 frames per packet, each sink sends 194,400 B/s including RTP, but
excluding UDP, IP and L2; base
IPv4/UDP or IPv6/UDP increases it to 200,000 B/s or 204,000 B/s respectively.

```sh
cargo test --locked --offline --test rtp_packed
cargo test --locked --offline --release --test rtp_packed -- --ignored --exact measure_packed_fanout_rtp --nocapture --test-threads=1
python3 tools/arm-lab/lab.py --memory-mib 512 check --test rtp_packed --ignored measure_packed_fanout_rtp
```

The matrix alternates order across five 20,000-block repetitions and reports
medians. It compares isolated direct PCM RTP output per sink against fan-out
publish plus packed RTP. Each 480-frame block contains two 240-frame packets;
all sinks process the same number of wire bytes. For distinct maps the isolated
baseline starts with pre-mapped PCM outside timing, so the packed path includes
more work. The probe checks pack counts and wire byte totals; it does not time
networking, random loss, paced scheduling, active fades, or concurrent queues.

Median ns/480-frame block, native ARM64 LinuxKit 7.0.14, Rust 1.100.0. The
lab column is the median of three trial medians with CPU 1 and 512 MiB
address-space limit. Both settings use the same development VM.

| Sinks / profiles | VM isolated / packed | Lab isolated / packed |
| --- | ---: | ---: |
| 1 / 1 | 67.5 / 595.0 | 64.6 / 618.5 |
| 2 / 1 | 140.0 / 600.6 | 133.5 / 616.8 |
| 16 / 1 | 1111.8 / 793.5 | 1038.9 / 803.3 |
| 2 / 2 | 144.2 / 1207.9 | 134.2 / 1218.3 |
| 16 / 2 | 1123.3 / 1406.3 | 1035.1 / 1414.6 |

Reuse wins at 16 equivalent sinks in this probe, not at small fan-outs or
with two maps. The isolated path does not pay ring publication or channel
mapping. The packed path consumes the output of a fan-out already required
for shared subscribers; these results do not justify replacing the direct
path for a standalone sink. Lab RSS was 10.7–10.9 MiB per process including
both modes and runner overhead. The probe did not measure CPU cycles or
allocation counts. TTL-zero multicast also passed three isolated lab runs.

Synthetic Linux tests cover payload identity, map ordering, independent header
state, wraps, short final intervals, revocation, ring overwrite, sink failures
and real IPv4 multicast on the loopback interface with TTL 0. They do not
certify IPv6 delivery, real device compatibility, Pi timing, or physical sync.
