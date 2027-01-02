# RTP data transport decision (issue 17, first slice)

Use [RFC 3550](https://www.rfc-editor.org/rfc/rfc3550) data packets with
[RFC 3551 L16](https://www.rfc-editor.org/rfc/rfc3551#section-4.5.11) for mono or
stereo PCM over scoped local multicast. L16 needs no codec dependency or media
licence. Use network-order signed samples and left/right interleaving. Use the
assigned 44.1 kHz static payload types or an explicitly agreed dynamic type.
Agree rate, channels and fixed frames per packet out of band. There is no
silence suppression, variable packet duration, resample or format negotiation.

## Timeline and ingress policy

- Create the output tap at the current programme head. Give it consecutive
  render ranges and their samples, including rendered silence. It joins partial
  blocks until one packet is ready. Seed each RTP session with independently
  random initial sequence, timestamp and SSRC from the caller's OS entropy.
  One frame advances the RTP timestamp once, independent of channel count.
  Seeks and source changes do not restart the sequence or timestamp. A dropped
  send consumes its position. The application must pace delivery, keep I/O off
  the renderer, and bound any handoff queue.
- Verify the programme format before ingest. The receiver accepts a single
  SSRC (prefer a configured identity). During preroll it moves its tentative
  anchor back for an earlier packet only if the entire buffered span still
  fits the window. The first anchored pull fixes the start. Thereafter the
  receiver accepts reordered packets within its forward window and rejects old,
  duplicate, foreign and inconsistent packets. Sequence and timestamp wraps do
  not create a new clock origin.
- Pull one interval per local deadline, even after a stall. Feed received PCM to
  `Programme::render` at the next source coordinate; render loss as `None` so
  the local programme continues without credit for missing content. A forward
  packet with the expected timestamp beyond the window returns `ResyncRequired`
  without changing playout. If the condition persists, call
  `MulticastReceiver::rejoin`: it closes the old socket, drops unread datagrams,
  clears the reorder state, and binds a new ingress socket. Continue the local
  render schedule through this operation. The next packet can anchor a new
  ingress mapping; a stray packet never re-anchors on its own. This module
  supplies no timer, drift estimate, restart detector or presentation evidence.

## Network boundary

IPv4 uses administratively scoped 239/8 and TTL 0 or 1. IPv6 uses interface- or
link-local scope and hop limit 0 or 1, with an explicit interface index. The
sender creates a dedicated UDP socket and sets the egress interface, hop limit,
loopback policy, source bind and nonblocking mode before it can send. Do not
substitute an automatically routed sender when preparation fails. The socket
adapter uses `socket2`; its locked dependencies are MIT OR Apache-2.0. The
engine retains `forbid(unsafe_code)`.

The receiver binds the exact multicast group address and port, joins one
explicit interface and accepts only the configured peer address and source port.
It never falls back to a wildcard bind. Linux also disables delivery for other
sockets' memberships (`IP_MULTICAST_ALL`/`IPV6_MULTICAST_ALL`). On Darwin the
adapter uses group-specific bind and explicit join without those Linux-only
options. Darwin delivery and rejection of unicast are not runtime verified.
This is for a trusted local network, not arbitrary remote ingress. The peer
filter is not authentication; multiple memberships per socket are unsupported.
UDP and media never use cassist cloud.

RTCP sender/receiver reports, CNAME/SSRC collision handling, negotiated SDP
and restart/source probation remain open. [RFC 7273](https://www.rfc-editor.org/rfc/rfc7273)
can describe reference and media clocks, but it does not recover a clock or
establish audible synchronisation. This slice uses an arrival-relative anchor
and does not signal a shared clock. Choose and test the clock reference and
offset mapping together with SDP and RTCP support; do not signal PTP or another
traceable clock without measuring and proving it.

### Generic L16 receiver schedule

`rtp::arrival::Arrival` wraps a configured multicast join and its L16 reorder
window. A local monotonic sample on the first accepted datagram starts a bounded
preroll. Later deadlines use a fixed origin and rational frame-to-time mapping,
not the arrival time of each packet. The owner services a due pull before more
ingress and handles silence and skipped intervals as gaps. A late pull returns
only the current interval; it never decodes or sends a burst to catch up. A
stall at least one window long closes ingress and clears all buffered positions.
An explicit rejoin drops queued datagrams and permits a new ingress sequence
mapping without resetting the local deadlines. The first packet accepted after
it waits a full preroll, rounded up to that grid, with silence until then; the
window must therefore be at least two intervals longer than preroll. Clock
errors are reported; the owner must stop serving the failed timing path.

This is an unshared, free-running receive schedule. It adds no audio backend,
sender authorization, discovery, clock recovery, or sync qualification. The
deterministic tests use explicit monotonic samples and no sockets. The separate
ignored Linux multicast test is opt-in on a verified private network namespace
with only `lo`: the caller supplies the parent network namespace identity in
`CASSIST_SYNTHETIC_PARENT_NETNS`. The test refuses missing isolation before
opening sockets and uses IPv4 loopback, an exact group/peer and TTL 0. Its PCM
checks at the receiver are not real-time or physical presentation measurements.

### Generic L16 registry output

On 64-bit Linux, the `rtp` output kind accepts PCM and reports its required
format as stereo at 48 kHz. It sends L16 with dynamic payload type 96 and
240 frames per packet. Settings explicitly select an IPv4 239/8 group and
destination port, local interface address, nonzero source port, TTL (0 or 1),
loopback policy and receiver delay (10–100 ms). There is no fallback route.

The first line sets a provisional packet grid. An earlier replacement may
move its start before the first send or skip commits it. After commitment,
line changes replace unsent PCM at the mapped wire position without restarting
the RTP sequence or timestamp. An even continuation retains its position.
Missing frames become silence. The worker follows small changes in block due
times with bounded corrections on the engine's raw clock; it does not use due
times as RTP timestamps. A late wake may still send useful packets at a
bounded recovery rate. Expired slots advance sequence and timestamp without
transmission, and failed sends are not retried.

The renderer uses a bounded handoff. The worker owns the socket and ends when
the output drops, even if a control handle remains. Running state and counters
describe local readiness and loss only, never listener health or presentation.
The registry output does not enable daemon playback and provides no RTCP, SDP,
RTSP, IPv6, shared-clock or independent receiver qualification. The guarded
socket test requires a private loopback-only namespace; deterministic worker
tests do not establish network or playback performance.

## Bounds and evidence

- Maximum UDP payload: 1232 bytes, including the RTP header and options. This
  fits the IPv6 minimum MTU with base IPv6/UDP headers only; lower path budgets
  or extra headers require a smaller configured packet. One extra byte detects
  truncation rather than accepting a valid-looking prefix. One receive poll
  consumes at most one datagram, even under malformed traffic.
- One partial 1232-byte transmit packet, one 1233-byte receive scratch, and a
  single receive allocation of 1221 bytes per window slot (up to 64 slots),
  plus fixed state and kernel queues. No per-packet heap allocation. Receive
  copies each accepted payload once into its slot; pull decodes directly into
  caller PCM. Socket send and receive cost one syscall per attempt, with no
  internal retries or task wakeups. At 48 kHz stereo and 240 frames/packet,
  200 packets/s carry 960 PCM bytes each, plus 40 bytes of IPv4/UDP/RTP or
  60 bytes of base IPv6/UDP/RTP (about 4.2% or 6.25% on top of PCM, before L2).
- The manual release-profile test `measure_packetization_and_playout` ran three
  alternating pairs of 100,000 unpaced 240-frame stereo packets on the ARM64
  Linux development VM with Rust 1.100.0. The median was 22.7 ns/block for one
  PCM copy and 74.5 ns/block for packetization, parse/insert and decode/pull.
  This is a CPU microbenchmark, not network, fan-out, jitter or real-time evidence.
- The Linux integration test sends real IPv4 multicast with TTL 0 and joins on
  loopback. It observes initial silence, PCM, a stall and rejoin with a queued
  packet. It rejects oversized multicast and excludes valid unicast RTP from
  the exact same peer. IPv6 scope checks pass without traffic. A separate probe
  could bind and join the interface-local IPv6 group, but transmit returned
  `ENETUNREACH` on this host. IPv6 data delivery, multiple interfaces, real
  LAN interoperability, Darwin native links/runtime, Pi Zero 2 W cost/soak
  and physical clock/drift/skew evidence remain unverified.
