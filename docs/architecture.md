# ADR 0001 · Continuous local broadcast (accepted)

The [binding scope](README.md#binding-scope) says what Cassist is for: audio in
perfect sync across disparate devices, through Google Cast, multicast and the
other listed protocols, each as input and output. Local sound-card playback is
not one of its outputs. The [local player](local-player.md) is a development tool.

## Router: inputs, outputs and routes

Cassist is a router. Inputs, outputs and routes are separate, each with its own
identity, lifetime and state.

- An **input** exists whether or not it is routed. We create it (a player for files,
  a library or a URL, an announcement), or it is an established stream from outside.
  Routed to nowhere is a normal state.
- An **output** is a device, a group or a stream that we send. It exists without an
  input too, and is then silent or stopped as its protocol wants.
- A **route** connects one input to one output, with its gain, channels and delay. One
  input can have many routes. Adding or removing one never restarts the input or
  disturbs its other routes. Several inputs on one output are mixed. Outputs that
  belong together share one timeline.

**Not negotiable, in the owner's words:** "Everything in Cassist is a bus, so we only
ever transcode, reencode etc etc once and only when/if needed. Cassist is meant to be a
bulletproof, robust router. The outputs are always monotonic and never faulter." And:
"busses can be mixed to create a new bus, cross faded, etc etc".

- **Buses compose.** An input, a mix, a cross-fade and what an output takes are all
  buses. Mixing or fading makes a new bus with an identity of its own. A graph that
  would feed a bus into itself is refused.
- **Work once, and only on demand.** One decode, conversion, mix or encode per
  equivalent bus, shared by all that need it, and none if nobody does.
- **An output is monotonic.** Its time never goes back and never restarts, whatever
  its input does: change, seek, end, fail, come back.
- **An output never falters.** Missing sound becomes silence or a fade in its own
  time, not a stop. A fault in one input, route or device stays there. Test each of
  these with a recording of the output, not only with states.
- **An output reports how it is,** from its own evidence: reachable or not, in sync or
  by how much not, losses, restarts, and since when. This stays local, for the user.
- **What can still end an output:** a person, the device itself, or a standard that
  forbids sending. Then only that output ends; its bus and the others go on.

Say for each kind of input what happens while it has no route: an outside stream goes
on without us, and a player either goes on or waits, as its owner chose. Do not decode
or encode what nobody hears unless the input must keep its time.

The front doors are the web interface, the API, the MCP server, Home Assistant and the
Cassist app. The engine serves the web interface itself, on the LAN. All use the same
operations under the same authority. An MCP tool is a thin call of
the API, never a second way to change state. Today's session, which ties a queue to its
targets, and the local player, which ties a player to one device, are older forms. New
work follows this model.

### The web interface's certificate

The owner decided on HTTPS, ACME, DNS-01 by default and Cloudflare first. The rest is
our design.

Plain HTTP answers only with the way to HTTPS. At first the engine uses a certificate that
it made itself. For a name of the user's own, it gets one by
[ACME](https://www.rfc-editor.org/rfc/rfc8555), with the DNS-01 challenge by default:
the engine needs no open port to the internet for it. Cloudflare is the first DNS
provider, behind an interface that lets others be added. The token for the DNS
provider stays in the engine and gets the narrowest rights that the provider offers.
With Cloudflare that is editing the DNS of one whole zone, not of one record, so tell
the user. Support a CNAME of `_acme-challenge` to [a separate
zone](https://letsencrypt.org/docs/challenge-types/) too: the engine must follow it and
write there, with a token for that zone only.

A new certificate must not lock out paired devices: they trust the engine's own key from
the pairing, not this certificate. If renewing fails, everything goes on, and the web
interface says so in good time.

## One timeline, shared work

The engine owns a monotonic sample timeline per synchronisation domain. Its
output is a continuous programme, not a playlist of redirects. Changing files,
seeking, mixing or inserting speech changes samples, not the receiver URL,
clock origin or session. Bound buffering and preserve timestamps through gaps
with a defined silence/recovery policy. Distinguish content position from
presentation time and wall clock. Test discontinuities, wrap and clock jumps.

Represent sources, transforms, mixes and output taps as a directed acyclic graph.
Output buses are valid inputs. Validate each proposed graph including pending
edges, reject self-links and indirect cycles, then publish atomically at a render
boundary. Concurrent edits cannot both succeed against a stale snapshot.

```text
live → source ─┬─→ encode(profile A) → full-level subscribers
               └─→ gain(0.5) ─┬─→ monitor + other half-level subscribers
                              └─→ encode(profile A) → dipped subscribers
```

Decode, transform and encode once per equivalent bus. Key reuse on ordered
upstream identities, time domain, format, channel map, parameters and compatible
state/lifetime; never share across unrelated permissions or playback positions.
Share immutable buffers and encoded payloads, not independent transport state.
A fade is a time-varying envelope on one node, not a bus per sample. Reclaim
unused nodes after readers drain. Test fan-out, concurrent fades, late joins,
slow sinks, source stalls, device loss, cancellation and repeated reconfiguration.
Many programmes run at once. Admit each by measured resources, never by a fixed
number of programmes, sources, nodes or outputs; bound every queue and message all
the same. Where the code still has a fixed number, that is a defect to remove.
Keep media descriptors extensible for audio/video tracks, time bases, A/V sync,
codec initialization, keyframes, container headers and negotiated transcoding.
Keep source request headers private and separate from receiver response headers.

Apply the [programme and track decision](video-readiness.md) to audio changes
now. Preserve sample accuracy without making an audio block the clock for every
track. Video execution and device qualification remain outside the Audio MVP.

## Synchronisation is a release requirement

This is the purpose of Cassist, across devices of different kinds and protocols.
Target sample accuracy. Estimate each sink's presentation offset and drift against
the engine clock. Schedule common starts, compensate measured latency plus user
trim and correct drift continuously. Do not infer audible sync from send time.
For generic IP audio use [RTP/RTCP](https://www.rfc-editor.org/rfc/rfc3550), UDP multicast and
[SDP](https://www.rfc-editor.org/rfc/rfc8866) for send and receive. Evaluate
[RFC 7273](https://www.rfc-editor.org/rfc/rfc7273) clock signalling. Test IPv4
and IPv6, interface selection, loss, reordering and multicast scope.

Measure physical outputs with a common capture clock and impulses at startup,
steady state, after rejoin and under load. Publish protocol/device-specific skew
limits, p50/p95/p99/max error, drift and recovery time before claiming support.
Separate group-managed timing from independently controlled sinks. Do not double
address group members. Test channel isolation. Refuse to start a
stereo pair outside tolerance. If a playing pair leaves it, go on, correct it and
show it as not synchronised; never silently degrade. A receiver without a
measurable timing guarantee is not a verified synchronised endpoint.

## Broadcast input and output boundaries

Apply the [broadcast MVP gates](broadcast-mvp.md) in both directions. AES67,
RAVENNA and ST 2110-30/-31 need profile-specific RTP, session control and
PTP timing. AVB/TSN and Milan need Ethernet AVTP, gPTP and admission control,
not UDP encapsulation. Google Cast, WebRTC, VBAN and JACK each bring their own clock
or none: measure it, adapt the rate within bounds, and call an output synchronised
only with evidence of its presentation time. NMOS and OSC carry control, not media,
and pass the same local authority as every other control route.

Keep discovery, clock discipline, network I/O and
reservation off the renderer. Validate capabilities before publishing a route;
bind it to an authorised interface, peer, format and clock generation.

Map reference time to the monotonic programme separately per clock domain.
Invalidate stale mappings and queued work on lock loss. Isolate failed routes;
never reset unrelated timelines. PCM can enter the mix graph. Transparent AES3
needs a typed, timed bypass **inside** the engine: reject PCM processing and
asynchronous rate conversion rather than corrupt non-audio data. Keep graph
validation, bounded buffering, revocation and presentation evidence on both paths.

## App routing decision

Adopt [local-first secure WebSockets](ws-routing.md) for all app browse and
control operations. One verified route per selected engine prevents duplicate
writes and leaking local queries to a paid account. A cloud cache hit cannot
outrank authenticated local WSS. Remote app sockets must use Durable Object
hibernation, so correctness must survive loss of every in-memory session map.
HTTP resource contracts do not authorise an alternate app transport.

The [tenant remote authority ADR](tenant-remote-authority.md) places verified
tenant entitlement and the actual remote socket release in one physical owner,
with independently fenced logical registrations. This does not change the
local-first route or permit a shared engine identity.

## Reliability and cost gate

The owner wants [every saving, however small](README.md#efficiency). So each change
states its cost before and after in its pull request: the rows that it can change,
measured, or "not measured". A change of texts only says "none".

| What | Examples |
| --- | --- |
| Processor | Time per second of sound, per output and per connected client; idle too |
| Wake-ups | Per second when idle, and per playing output |
| Memory | Bytes kept per bus, output and client; allocations and copies per block |
| Network | Bytes and packets per second, messages per change |
| Disk | Writes per day, idle and playing; size on disk |
| Start and size | Time to the first sound; size of program, page and image |
| Cloud | Requests, rows read and written, bytes stored |

- **Once:** decode, mix, resample, encode, encrypt and serialise once for all who need
  the same and may share it. Convert nothing that fits already.
- **Nothing when nothing happens:** no polling, and no timer that only looks. An idle
  engine wakes by itself only for [discovery](broadcast-mvp.md#discovery), for a
  protocol that the user has switched on, or for work that is due at a known time, for
  example renewing a certificate or a new try with growing pauses. An input that nobody
  hears decodes nothing, unless it must keep its time.
- **In the path of the sound:** no allocation, no lock, and no copy that can be avoided.
- **Send only what changed,** once, and nothing to a client that does not show it.
- **Write to disk rarely and together:** memory cards wear out.
- **Build in only what is used:** features of a package, code of a page.

Every review has a section on efficiency: what is wasteful, and what it costs. A clear
waste in a path that runs for each block, packet, message or client is a finding that
must be repaired. Tests hold the important figures by counting allocations, wake-ups,
messages and writes, not by time, so that a busy machine does not make them fail.

For the engine and its outputs, compare identical builds/workloads with one, two and
many sinks, shared vs distinct encodes and active fades on a 64-bit Zero 2 W and a
workstation. Record hardware, versions, input rate, duration and methodology. Track
cycles per output frame, wakeups, allocations, peak RSS, queue depths, wire bytes,
underruns and deadlines. Assert one encode per equivalent profile and bounded memory
over a soak. Establish budgets from baselines; explain every regression.
Backpressure must not let one sink block the graph. Prefer measured simplifications
over speculative caches.

## Trust boundary

`register=no` and `telemetry=no` independently by default. Local control, LAN
Android and Home Assistant work without cassist cloud. Explicit registration
allows authenticated outbound-only connections, never inbound internet ports.
Entitlement gates remote features only. Revocation, cloud loss or payment
failure must not interrupt local playback. Test offline boot and opt-out traffic.

External provider → engine → receiver is the only playback route. No playback
fallback via a Worker, tunnel, CDN or storage, even encrypted or temporary.
The [owner-approved asset exception](remote-browse.md) supersedes the previous
blanket prohibition only for protected proxy and caching of engine-derived
artwork for paid remote browse and future paid Android video-source previews.
The latter must use [Cloudflare MoQ Relay](remote-browse.md#future-paid-android-video-source-previews-only)
when video launches. Never send these previews to a Cast receiver or web client,
and never use a conventional stream or alternate preview path.
Keep minimum authorised catalogue display data separate from source files.
Use bounded typed control events and opaque IDs;
resolve sources locally. Test network destinations and byte flows with synthetic
media, including failures. Treat local pairing, URL/file access, redirect policy,
secret redaction and tenant isolation as design requirements before implementation.

### Cloud account authentication

Aperim Identity (`aperim/identity`) is the sole authority for cassist cloud
account authentication and account-session validity. Signing in does not grant
tenant membership or roles, staff or administrator privileges, device approval,
paid entitlement, or remote feature opt-in. Cassist checks these independently
on the server; billing remains separate. Signing in also does not enable engine
registration or telemetry. Neither local pairing nor local operation depends on
an account.

Never accept an Identity token as a LAN grant or as a [native WebSocket upgrade
credential](../api/app-wire/README.md). Only a separately issued, scoped lease
can admit an authorised app to its [tenant owner](tenant-remote-authority.md).
On logout, the client stops account-bound remote work and closes its remote
connections. Once cassist observes verified session revocation, the tenant
owner commits it before fencing affected grants, sockets and pending delivery.
This is not a guarantee of instantaneous provider event delivery and must not
disturb LAN grants or local playback.

See the [provider contract and activation checks](identity-contract.md).
The protocol is confirmed; cassist client registration and callback approval
are still pending.

The [proposed portal binding lease](portal-binding-lease.md) records the
authority and delivery requirements for a future leased browser cohort. It
does not activate portal recovery or change the provider contract.

## Artwork is media

The [artwork proxy](artwork.md) terminates provider access inside the engine.
It resolves opaque references, checks rights and current authority, and delivers
bounded renditions directly to authenticated local clients or via the separate
paid remote asset service. Neither is a URL forwarder. Separate image workers
and budgets from playback: slow or missing
artwork changes the placeholder, never the programme. If the client cannot
securely receive an authorised image, omit it rather than relaxing transport,
exposing credentials or bypassing authorisation on a cache hit.

## Future local Cast video

Outside the Audio MVP, local Cast video playback must use MoQ directly from the
engine to the video-capable Cast receiver on the LAN. No hosted relay,
Cloudflare, cloud cache, public endpoint or alternate playback transport on
failure. Static receiver code hosting is not a media path. Keep local playback
independent of account, entitlement, preview availability and WAN connectivity
once the receiver app is loaded. Publication of receiver code is a separate
matter from proving device bootstrap behavior.

Qualify the [Custom Web Receiver](https://developers.google.com/cast/docs/web_receiver)
on actual models and firmware. Google's [documented player protocols](https://developers.google.com/cast/docs/web_receiver/streaming_protocols)
do not establish MoQ or secure local WebTransport/QUIC support. Separately
prove a matching MoQT client and endpoint, local authenticated session and
certificate/origin handling, decoder and A/V timing, bounded buffering, and
loss, reconnect and LAN-only media flows under WAN loss. Verify network
destinations and media byte flows with synthetic data. Do not offer local Cast
video on unqualified devices or replace the transport. This qualification is
independent of the Android Cloudflare preview client and relay.
