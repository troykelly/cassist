# Broadcast audio MVP: live inputs and outputs

**Required, not implemented or qualified by this specification.** The
[binding scope](README.md#binding-scope) names the items. The
[engine transport](../engine/src/rtp.rs) has scoped UDP multicast L16
send/receive, [arrival-relative playout](../engine/rtp.md) and a
[packed output tap](../engine/rtp-packed.md). Out-of-band parameters and a
reorder window are not negotiated sessions, reference-clock lock or measured
presentation. No item below has directional interoperability evidence.

## Independent acceptance gates

For every row, test **in** from an independent sender into a selectable live
engine source and **out** from a live engine bus or transparent route into an
independent receiver. Start, inspect, change, stop and reconnect through local
authorised control, offline and without registration. Exercise both directions at
once too. No cloud media path, including during recovery. Each cell must pass its
row's rules and the shared gates that apply to it. A failure blocks Audio MVP.

| Item / tracking | In | Out |
| --- | --- | --- |
| Google Cast ([in](https://github.com/troykelly/cassist/issues/355), [out](https://github.com/troykelly/cassist/issues/18), [receiver](https://github.com/troykelly/cassist/issues/19)) | CAST-RX: be found by an independent sender, accept its session and play it as a source | CAST-TX: find a real device, start the cast from the engine and keep one continuous programme |
| [AES67](https://github.com/troykelly/cassist/issues/75) | A67-RX: ingest SDP, join and render timed PCM | A67-TX: publish usable SDP and pace PCM to peer |
| [RAVENNA](https://github.com/troykelly/cassist/issues/76) | RAV-RX: discover native source, obtain session and play | RAV-TX: advertise native stream, serve description and sustain peer subscription |
| [SMPTE ST 2110-30](https://github.com/troykelly/cassist/issues/77) | S30-RX: activate described PCM essence and align channels | S30-TX: expose and send aligned PCM essence |
| [SMPTE ST 2110-31](https://github.com/troykelly/cassist/issues/77) | S31-RX: recover AES3 pairs and block boundaries intact | S31-TX: packetise intact pairs and verify reconstructed peer AES3 |
| [AVB/TSN](https://github.com/troykelly/cassist/issues/78) | AVB-RX: connect as listener and present reserved stream | AVB-TX: register as talker and deliver reserved stream |
| [Milan](https://github.com/troykelly/cassist/issues/78) | MIL-RX: controlled Milan listener with media-clock recovery | MIL-TX: controlled Milan talker with media-clock distribution |
| [NMOS IS-04 / IS-05](https://github.com/troykelly/cassist/issues/356) | NMOS-RX: an independent controller finds and connects our senders and receivers | NMOS-TX: we find and connect independent senders and receivers |
| [JACK / NetJACK2](https://github.com/troykelly/cassist/issues/357) | JACK-RX: independent JACK clients and a NetJACK2 peer play into the engine | JACK-TX: the engine plays into independent clients and a NetJACK2 peer |
| [WebRTC](https://github.com/troykelly/cassist/issues/358) | WRTC-RX: an independent sender becomes a source | WRTC-TX: an independent receiver plays a programme |
| [RTP / RTSP](https://github.com/troykelly/cassist/issues/17) | RTP-RX: play an independent RTP stream and an RTSP server's session | RTP-TX: send RTP and serve RTSP to an independent player |
| [VBAN](https://github.com/troykelly/cassist/issues/359) | VBAN-RX: play an independent sender's stream | VBAN-TX: send to an independent receiver |
| [Sendspin](https://github.com/troykelly/cassist/issues/383) | SEND-RX: as a server, take in an independent client's `source`; as a player, play what an independent server sends | SEND-TX: as a server, play to independent players in sync; as a `source`, be taken in by an independent server |
| [OSC](https://github.com/troykelly/cassist/issues/360) | OSC-RX: an independent program controls the engine | OSC-TX: the engine reports to and controls an independent program |

## Discovery

**Required, not yet qualified** ([#375](https://github.com/troykelly/cassist/issues/375)).
The Linux local player can opt in to [announcing `_cassist._tcp`](../engine/src/guard/announce.rs)
with `--announce` for tests on a closed network, on one eligible IPv4 interface.
This is off by default and not enabled by the installer. The announcement path
does not establish automatic discovery by the app or Home Assistant, stream
discovery, or IANA registration. A decoder for mDNS answers of Cast devices
exists, used only in tests. The gates below and the stream gates above still apply.

| Gate | Proof with an independent program or device |
| --- | --- |
| DISC-APP | The Android app on a real phone lists each Cassist server in its network without a typed address, and drops one that is gone |
| DISC-HA | A real Home Assistant offers a Cassist server by itself, once, also after a restart and a new address |
| DISC-VLC | VLC lists a stream that Cassist sends, under the name that the user gave it, and plays it. Record version, system and the way it was found |
| DISC-OUT | For each other protocol with a way to be found: an independent program finds our outputs and inputs, and we find those of others |

- **In this order:** RFCs, then common practice, then rules of our own, written down for
  others. [mDNS](https://www.rfc-editor.org/rfc/rfc6762) and
  [DNS-SD](https://www.rfc-editor.org/rfc/rfc6763) for the server and for what has a
  service name; [SAP](https://www.rfc-editor.org/rfc/rfc2974) with SDP for multicast
  streams; and each protocol's own way: NMOS, AVDECC, Google Cast.
- **What VLC can find,** read in its
  [source](https://github.com/videolan/vlc/tree/master/modules/services_discovery) on
  24 December 2026, not tried: multicast streams by SAP, but its Android build leaves
  that out; RTSP servers by `_rtsp._tcp`, but not on a Mac, and one of its two modules
  ignores the path to the stream. On an iPhone it finds neither, as far as we read. So
  a multicast stream is announced by SAP, and our RTSP server also answers usefully
  without a path. VLC finds nothing by a name that only we use. Say for which systems
  the gate is proven, and promise no other.
- **A service name of our own** for the server, `_cassist._tcp`, with a TXT record that
  holds no more than a client needs to find it. It has to be registered with
  [IANA](https://www.iana.org/form/ports-services) before the first publication, which
  can take one to two months.
- **Being found is no permission.** An announcement holds no secret, account, library
  title, or address of a music server or file. The app and Home Assistant still pair
  and check the engine's key; a false announcement leads to a refusal.
- **The server announces itself from the start,** and the user can switch it off. A
  stream is announced only while it exists and its announcement is on. Say goodbye when
  it ends. With mDNS, stay as quiet between questions as the
  [RFC allows](architecture.md#reliability-and-cost-gate). SAP knows no questions: it is
  repeated while the stream exists. VLC ignores the goodbye of SAP, by its source, so it
  can show an ended stream for up to half an hour.
- **Only where the network lets it through:** mDNS stays within one network segment.
  Where it does not arrive, an address can be typed. Test two interfaces, a changed
  address, IPv4 and IPv6, two servers with the same name, and a client that sleeps.

## Profile rules for both directions

Pin editions and implement their mandatory role requirements. Before testing,
record a machine-checkable capability matrix of formats, rates, channel counts
and order, packet times, payload mappings, MTU, clock options and limits. Test
each declared combination and reject incompatible offers before activation.
These minimum product cases do not replace normative requirements:

- **Google Cast:** in both directions name the tested device or sender, with its
  model, firmware or version. In: record how senders authenticate a target, and
  which ones refuse us for lack of Google's certification. A test only with our
  own or a specially started sender is not support for ordinary apps. Out: the
  [group rules](cast-groups.md) and the receiver's measured timing apply.
- **RTP / RTSP:** [RFC 3550](https://www.rfc-editor.org/rfc/rfc3550) with RTCP, on
  IPv4 and IPv6. RTSP as client and as server, in the version that the peer uses:
  [RFC 2326](https://www.rfc-editor.org/rfc/rfc2326) or
  [RFC 7826](https://www.rfc-editor.org/rfc/rfc7826). This also is a part of RAVENNA,
  but does not qualify it.
- **NMOS:** [IS-04](https://specs.amwa.tv/is-04/) with a registry and peer to peer,
  [IS-05](https://specs.amwa.tv/is-05/) staged, immediate and scheduled activation,
  each as node and as controller. It is control and proves no stream.
- **JACK / NetJACK2:** follow the server's rate and block size, survive its
  restart, and test NetJACK2 between two computers with
  [jack2](https://github.com/jackaudio/jack2) on the other one. JACK is an exchange with
  other programs, not a way to make the local sound card an output of Cassist.
- **WebRTC:** [RFC 8825](https://www.rfc-editor.org/rfc/rfc8825), Opus at least,
  media directly between engine and peer. Record how sessions are set up. Test one
  browser and one program that is not a browser per direction.
- **VBAN:** audio streams with their name, rate, channels and format. It has no
  common clock: measure the drift and adapt the rate, or report the output as
  not synchronised.
- **Sendspin:** name the edition of the [specification](https://github.com/Sendspin/spec)
  that is implemented. On 26 December 2026 it is 1.0.0-rc2, not final: follow its changes
  until then. As a server, all roles that it demands: player, source, controller,
  metadata, artwork, visualizer and color; both ways to connect, both cipher suites and
  all three ways to pair. As a client, player and source, one way to connect at a time,
  and at least pairing by PSK. Find clients and be found by mDNS. Test each of these
  roles, as server and as client, with an implementation that shares no code with ours.
  The [conformance tools](https://github.com/Sendspin/conformance) help, but on that day
  they do not cover source, visualizer and color, and their check of clients is for rc1.
  Passing them is no certification. Measure the sync with other kinds of outputs too, not
  only between Sendspin players.
- **OSC:** [OSC 1.0](https://opensoundcontrol.stanford.edu/spec-1_0.html) messages
  and bundles with time tags, and a documented address space. It has no sign-in, so
  it is off until a person turns it on for one interface.
- **AES67:** use the [AES interoperability mode](https://aes.org/publications/standards-store/)
  with IEEE 1588 PTPv2 AES67 media profile. Include 48 kHz L16 and L24,
  stereo, 1 ms, multicast. Import/export [SDP](https://www.rfc-editor.org/rfc/rfc8866)
  and test [SAP](https://www.rfc-editor.org/rfc/rfc2974) announce, update and
  withdrawal as a product discovery path, not a universal AES67 mandate.
- **RAVENNA:** test [native operation](https://www.ravenna-network.com/technology/)
  with DNS-SD/mDNS browse, advertise and expiry, RTSP DESCRIBE and SDP lifecycle,
  profile-compatible PTPv2, unicast and multicast. Include native low-latency
  48 kHz L24 at 125 µs. Test source disappearance and revised descriptions.
  AES67-only compatibility on a RAVENNA device does not count.
- **Both [ST 2110](https://www.smpte.org/standards/st2110) essences:** apply
  [ST 2110-10](https://pub.smpte.org/doc/st2110-10/20220328-pub/st2110-10-2022.pdf)
  timing, ST 2059-2 PTP profile and prescribed RTP clock relationship. Require
  correct SDP per essence and controller-driven discovery, staged activation,
  deactivation and rollback using [NMOS IS-04](https://specs.amwa.tv/is-04/)
  and [IS-05](https://specs.amwa.tv/is-05/). NMOS also has gates of its own above;
  elementary stream compliance does not supply control.
  - **[ST 2110-30](https://pub.smpte.org/pub/st2110-30/st2110-30-2017.pdf):**
    cover Level A including 48 kHz, 1 ms, 1–8 channels; test L16 and L24,
    channel order signalling and sample alignment. Record additional levels
    separately. Passing AES67 tests alone is insufficient.
  - **ST 2110-31:** carry AM824, not decoded L24. Compare synthetic PCM and
    non-PCM AES3 test vectors bit for bit across block and packet boundaries:
    payload, auxiliary bits, validity, user, channel status, parity and encoded
    framing indications. Verify pair order and phase. Reject mixing, gain,
    resampling and incompatible clock routes; never treat non-PCM as sound.
- **[AVB/TSN](https://1.ieee802.org/tsn/):** use IEEE 1722 AVTP audio (include
  AAF), 802.1AS gPTP and 1722.1 AVDECC discovery, enumeration and connection
  management (ADP, AECP, ACMP). Verify stream ID, destination MAC, VLAN, PCP,
  presentation timestamp, Class A reservation (SRP/MSRP) and credit-based
  shaping through every bridge. Reject failed admission and release resources
  on disconnect. Neither IP multicast nor a generic TSN-capable port suffices.
- **[Milan](https://avnu.org/resource/milan-specification/):** additionally
  verify the pinned Milan formats (including 48 kHz AAF), clock reference
  streams (CRF), clock selection, descriptors, channel mapping, controller
  binding, persistence and reconnection with independent Milan endpoints and
  controller. Require 48 kHz media-clock operation for both MIL-RX and MIL-TX.
  Redundancy is optional. For each implemented or advertised redundant mode,
  verify path isolation, failover and restoration. Base AVB success is not Milan.

**AVB/TSN and Milan, for now without hardware:** both are to be built, and tested against
independent software only. That does not pass their gates. They stay open, and every text
says "not proven with real devices", until such devices are there.

## Shared timing, admission and failure gates

1. [Clock qualification](https://github.com/troykelly/cassist/issues/74):
   track profile, interface, domain, grandmaster, epoch, traceability, offset,
   drift, uncertainty and observation age. Validate packet timestamps against
   the selected reference and media rate, including wrap and discontinuities.
   [RFC 7273](https://www.rfc-editor.org/rfc/rfc7273) signalling is not clock
   recovery. Do not equate PTP profiles, gPTP or unrelated media clocks even
   at identical rates. Cross domains only via a measured, bounded PCM rate
   adapter with stated delay or a proven synchronous mapping; otherwise refuse.
2. For IP routes validate SDP clock attributes, payload type, packet spacing,
   RTP sequence, SSRC, timestamp origin, RTCP where applicable and group/source
   filters. Bind explicit interfaces, verify IGMP joins/leaves, snooping and
   querier behaviour. Check per-profile DSCP for clock, media and control at
   both ends and queue mapping under contention. Budget bandwidth including
   headers, replication and control. For AVTP check actual L2 reservations,
   priority queues and gPTP path delay, not DSCP. Never silently fall back.
3. Expose acquiring, locked, degraded, lost and requalifying states per route.
   Predeclare numeric lock, freshness, holdover and recovery bounds. No live
   start before lock and preroll. Bound reordering; count late, missing and
   duplicate packets. Mark PCM gaps as silence without playback credit; mark
   invalid AES3 intervals as invalid and never fabricate transparent data; the
   output goes on, and is suspended only where the standard forbids sending.
   On stale timing, grandmaster change or excessive error invalidate queued
   mappings and withdraw sync status. The output [does not falter](architecture.md#router-inputs-outputs-and-routes):
   it goes on in the engine's own time, marked as not synchronised. Suspend delivery
   only where the profile forbids sending without its clock. Require fresh lock,
   admission and preroll at the current programme head before claiming sync again.
   Never rewind the programme or stall other routes.

## Platform and evidence gates

Automate preflight and teardown. Record native OS, CPU, driver, NIC, firmware,
link speed, timestamp facilities, clock discipline, switch topology, VLAN,
queue and permission requirements per direction. Prove hardware timestamp
coverage and clock mapping, or qualify any permitted alternative to the same
limits. Require an AVB-capable wired path for AVB/Milan. Test absent features,
denied permissions and incompatible switches with explicit unavailable status.

- Exercise Linux x86-64 and ARM64, including 64-bit Pi Zero 2 W, Pi 4 and Pi 5
  separately. Check [Linux timestamping](https://docs.kernel.org/networking/timestamping.html),
  PHC association, scheduling and shaping support. Zero 2 W needs an external
  wired interface; neither USB Ethernet nor onboard Ethernet proves timing.
- Linux AES67 experimental association collection compares advertised
  `TSINFO_GET` capabilities and active `TSCONFIG_GET` configuration for a
  single provisioned physical interface. The latter is upstream Linux 6.14+
  and driver-dependent (Raspberry Pi's 6.12 branch lacks it; 6.18 includes it).
  An unsupported query is not a reason to substitute capabilities for active
  configuration. The test-only acquisition owner creates a fresh generic
  netlink unicast socket and resolves the ethtool family on that socket before
  the two GETs. It checks the actual sender address of every received datagram,
  not the header PID. No host query is exercised in the synthetic fixtures.
  All replies must match the explicit interface selection and one bounded
  transaction; controller discovery does not enumerate devices. A matched PHC
  index is a bounded observation only, not continuity, PHC file identity, clock
  discipline, traceability or a programme frame latch. No broadcast runtime
  consumes it. Any future use needs an authorized route owner, verified PHC
  descriptor identity, loss handling and an independent expiry fence.
- Exercise Intel and Apple silicon macOS natively. Verify actual Ethernet adapter,
  OS AVB facilities, clock visibility, permissions and access to the required
  stream roles. [Apple framework availability](https://developer.apple.com/library/archive/documentation/MacOSX/Conceptual/OSX_Technology_Overview/MediaLayer/MediaLayer.html)
  does not prove Milan, arbitrary PTP profiles or transparent AES3. A cross-build,
  VM or Wi-Fi test cannot qualify the wired path.

For each gate and target, attach to the exact candidate:

- Deterministic synthetic packet, signalling and fake-clock tests, including
  malformed descriptions, wrong domains, drift, wrap, loss, congestion,
  reconfiguration, revocation and leak-free teardown. No site traffic in CI.
- Authorised isolated lab results naming independent peer implementation and
  version, profile edition, controller, topology, workload and duration. Compare
  known input at the engine boundary and output at the remote presentation
  point. Use common-clock impulses for PCM and a timed digital analyser for
  AES3. Include startup, steady soak, overload, link flap, reference loss,
  failover and rejoin. Self-loopback and transmit timestamps are insufficient.
- Predeclare numeric latency, skew, drift, loss and recovery budgets per mode;
  fail missing or exceeded limits. Report end-to-end delay and skew p50/p95/p99/max,
  drift, underruns, lock/relock time and [resource costs](architecture.md#reliability-and-cost-gate).
  Apply the [physical sync gate](https://github.com/troykelly/cassist/issues/20).
  Publish sanitised measurements only, not network captures or identifiers.

Record unsupported combinations and missing evidence as blockers, not waivers.
Public references are starting points, not grants of access or implementation
rights. Verify normative editions, SDK/stack licences, distribution and mark
permissions under the [release policy](releases.md). Do not assume proprietary
access or accept terms on anyone's behalf. Keep interoperability results distinct
from conformance and formal certification; require applicable programme approval
before any certification or logo claim.
