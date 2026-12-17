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
  SSRC (prefer a configured identity) and anchors on the first valid packet.
  It accepts out-of-order packets within the forward playout window and rejects
  old, duplicate, foreign and inconsistent packets. Callers may preload before
  the first playout deadline; earlier packets than the first anchor are not
  recovered. The modulo arithmetic treats adjacent sequence and timestamp
  wraps as normal progression, not a new clock origin.
- Pull one interval per local deadline, even after a stall. Feed received PCM to
  `Programme::render` at the next source coordinate; render loss as `None` so
  the local programme continues without credit for missing content. An explicit
  rejoin flushes the receive socket and reorder state and lets the next packet
  anchor a new ingress mapping. A stray jump does not re-anchor. This module
  supplies no timer, drift estimate, restart detector or presentation evidence.

## Network boundary

IPv4 uses administratively scoped 239/8 and TTL 0 or 1. IPv6 uses a non-global
scope with an explicit interface index; constrain the hop limit to at most one.
The sender adapter takes a dedicated, bound UDP socket. The application must set
and verify `IP_MULTICAST_IF` or `IPV6_MULTICAST_IF` and, for IPv6,
`IPV6_MULTICAST_HOPS` before passing the socket. The Rust standard library
cannot set or verify these options; do not start a send if that preparation did
not succeed. The adapter validates address family and source binding, sets the
IPv4 TTL and sets nonblocking mode. A platform socket factory is follow-up work.

The receiver binds a dedicated port, joins one explicit interface and accepts
only the configured peer address and source port. A wildcard bind does not
authenticate the source or prove the destination multicast group; do not reuse
the port across flows. This is for a trusted local network, not arbitrary remote
ingress. Source authentication/filtering at the network boundary, multiple
memberships per port and group-destination verification are not provided here.
UDP and media never use cassist cloud.

RTCP sender/receiver reports, CNAME/SSRC collision handling, negotiated SDP
and restart/source probation remain open. [RFC 7273](https://www.rfc-editor.org/rfc/rfc7273)
can describe reference and media clocks, but it does not recover a clock or
establish audible synchronisation. This slice uses an arrival-relative anchor
and does not signal a shared clock. Choose and test the clock reference and
offset mapping together with SDP and RTCP support; do not signal PTP or another
traceable clock without measuring and proving it.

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
  PCM copy and 77.1 ns/block for packetization, parse/insert and decode/pull.
  This is a CPU microbenchmark, not network, fan-out, jitter or real-time evidence.
- The Linux integration test sends real IPv4 multicast with TTL 0 and joins on
  loopback. It observes initial silence, PCM, a stall and membership rejoin.
  The oversized-datagram check uses unicast only. IPv6 group/scope logic is
  tested without traffic; a separate node-local multicast probe returned
  `ENETUNREACH` on this host. IPv6 data delivery, multiple interfaces, real
  LAN interoperability, Darwin native links/runtime, Pi Zero 2 W cost/soak
  and physical clock/drift/skew evidence remain unverified.
