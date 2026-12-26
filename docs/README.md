# Cassist requirements

## Binding scope

> Cassist is a router. We create "inputs" (or route established inputs like AES67
> etc) - and then they can be routed to ouputs, or nowhere. The idea is that the
> API / MCP is used by things like home assistant, our Cassit app, or AI Agents to
> manage audio (and later video).

> API and MCP are not the only way in - we have an incredible easy to use Web
> Interface as well.

> Everything in Cassist is a bus, so we only ever transcode, reencode etc etc once
> and only when/if needed. Cassist is meant to be a bulletproof, robust router. The
> outputs are always monotonic and never faulter.

> busses can be mixed to create a new bus, cross faded, etc etc

The owner, 24 December 2026, word for word. In our words:

- **Inputs, outputs and routes are separate things.** Each is made, changed and
  removed on its own.
- **An input exists whether or not it is routed.** Routed to nowhere is a normal
  state, not a fault. No input needs a default output.
- We create an input, for example a player for files, Audiobookshelf or a URL, or
  an announcement; or it is an established stream from outside, such as AES67,
  VBAN or a cast to us.
- **One input can go to many outputs at once,** of different kinds, **in perfect
  sync across disparate devices.** That is the purpose of Cassist.
- **Everything is a bus.** Decode, convert, mix and encode at most once, only when
  somebody needs it, and share the result. Mixing or cross-fading buses makes a new
  bus, which can be routed, mixed and faded again. Never a loop.
- **An output's time only goes forward, and an output never falters.** A change of
  source, a seek, a lost or restarted input, an edit of the routes or a fault
  elsewhere never makes it jump back, stop or glitch.
- It casts to speakers and sends multicast. The sound card of its own computer is
  not an output.

The items below are the owner's list of 24 December 2026, word for word, in his
two groups. On what to build, it wins over every other text in this repository.
Do not move an MVP item to a later version.

**In addition to Google Cast *both in and out*** we must support:

**MVP (Now)**

- AES67
- SMPTE ST 2110-30
- SMPTE ST 2110-31
- IEEE AVB / TSN
- Milan
- AMWA NMOS (IS-04 / IS-05)
- JACK / NetJACK2
- WebRTC
- RTP / RTSP (RFC 3550)
- RAVENNA
- VBAN
- Open Sound Control (OSC)

**Next Version**

- NDI
- Snapcast
- SlimProto (Lyrion / Logitech Media Server)
- UPnP / DLNA
- Icecast
- Shoutcast
- Apple AirPlay 1 & 2 (via open-source reverse-engineered implementations like RAOP / Shairport Sync)

Also the owner's, in our words: many different casts run at once, bound only by
resources and never by a fixed number. Sonos and video come later.

**Added by the owner later that day, word for word:**

> A feature that's required for MVP that I completely forgot - mDNS broadcasts
>
> Follow RFC's where there are any, best practices where RFC's don't exist, and then
> make up the rest as a new best practice where no existing best practice exists.
>
> We need the Cassist App to auto discover local cassist servers (network topology
> permitting).
>
> We need the Cassist Home Assistant device(s) to automatically discover Cassist
> servers as well.
>
> Where possible we should follow RFC/Best Practice to advertise all our "outputs" and
> "inputs" to make sure they are discoverable by VLC and others for example.
>
> Where we are publishing things like HLS - the user needs to be able to configure and
> manage the M3U point and accopmanying EPG etc.
>
> We will (in the future) be adding linear broadcasting to Cassist - so automatic radio
> stations, automatic "TV" stations - using sourced content from local/emby/etc

In our words:

- **Discovery is an MVP item** with [proof of its own](broadcast-mvp.md#discovery):
  the app, Home Assistant and VLC each find Cassist or its streams by themselves.
- **HLS, M3U and EPG: scope being clarified.** HLS is in neither list above. Until the
  owner has answered, no text calls it MVP and nobody builds it. What is certain:
  where Cassist publishes such a thing, the user configures and manages its M3U
  address and its programme guide.
- **Linear broadcasting is for later**
  ([#376](https://github.com/troykelly/cassist/issues/376)). Do not build it now. Nothing may design it out:
  a bus that runs without end, sources that follow each other by a plan, and a
  programme guide must stay possible.

**Added by the owner on 26 December 2026,** about [Sendspin](https://github.com/Sendspin/spec),
in and out, word for word:

> It is an absolute requirement for full support in the MVP

In our words: Sendspin is an MVP item like those of the list above, in both directions,
with [gates of its own](broadcast-mvp.md#independent-acceptance-gates). Full support
means every role that its specification demands, not only sound to a speaker. The name
belongs to the Open Home Foundation. By its
[trademark rules](https://github.com/Sendspin/spec/blob/main/TRADEMARKS.md) we may say in
plain words that Cassist implements the protocol, once that is true. The logo, and the
name on something that is sold or in its marketing, need the foundation's permission.

How we read it: Google Cast belongs to the MVP too, and every item of the list is an
input **and** an output. An output can exist without an input, too. Several inputs
on one output are mixed. An item is done only when each direction works against an
independent implementation, with [evidence](broadcast-mvp.md). The [start
page](../README.md) says what works today.

Everything on this page is a target, not a claim of implementation. See
[architecture](architecture.md) for non-negotiable behavior,
[development](development.md) for tools and sources, and [releases](releases.md)
for versioning, deployment and publication rules.

### Efficiency

> **EFFICIENCY** every CPU cycle, byte, etc is worth saving if we can be more
> efficient. No gain is really too small - it all adds up.

The owner, 24 December 2026, word for word. In our words, and in this order:

1. **Correct, never faltering and in sync.** A saving that risks this is none.
2. **Efficient:** processor, wake-ups, memory, network, disk, battery and cloud
   cost, in every part of Cassist. "Too small to matter" is no reason to refuse a
   saving. "Makes the code hard to understand or to prove" can be one; write it down.

The cheapest work is the work that is not done: do it once for all who need it, and
nothing when nobody does. Every change [states its
cost](architecture.md#reliability-and-cost-gate).

## Audio MVP

- **Front doors: a web interface, the API, an MCP server, Home Assistant and the
  Android app.** All use the same API, with the same rights for the same
  permission: none has a private way in, and each does only what a person allowed
  it. Whatever one can do with inputs, outputs and routes, the others can.
- **The web interface is very easy to use.** The engine itself serves it on the
  local network, free and without an account. Somebody who has never seen Cassist
  can find the devices, connect an input to an output and hear it, without a guide.
- **HTTPS at home, in the owner's words:** "http upgrade to TLS. Cassist can use a self
  generated TLS for intiial onboarding, but we must fully support ACME, defaulting to
  DNS-01 (preferred). The first DNS provder to support will be Cloudflare - but we
  will add others later." So plain HTTP only sends a browser on to HTTPS.
- **Every rendered screen** passes two design gates, one before it is built and one
  before it is merged: at least two fresh reviewers open the images, and each gives
  8 of 10 or more.
- **Mandatory [app transport](ws-routing.md): secure WebSockets, local first.**
  Browse, search, thumbnails, control and live updates go directly to the
  verified local engine whenever available, even for paid users. Off-network,
  authorised remote features require Cloudflare Durable Objects with WebSocket
  Hibernation. No cloud race, mirrored reads, REST or polling fallback.
- Standalone Rust server/service on 64-bit Linux and macOS, including Raspberry
  Pi Zero 2 W and Pi 4/5 running 64-bit Linux. Audio first; do not design out video.
- Require live **input and output** for Google Cast and every MVP protocol of the
  [list](#binding-scope), and Sendspin. All [direction gates](broadcast-mvp.md) and those of
  [discovery](broadcast-mvp.md#discovery) are Audio MVP blockers. Generic multicast,
  a compatible subset or one working direction cannot pass another gate. These
  requirements do not imply support or certification.
- Run many programmes at once, each to its own mix of devices. Refuse a new one
  only when measured resources do not suffice, name the resource, and let what
  already plays go on. No fixed number of programmes, sources or outputs.
- **Google Cast, the goal in the owner's words:** "we must appear identical to a
  normal Google Cast device when something looks to cast to it. Our Cast management
  must work perfectly, things like creating speaker groups - managing them -
  broadcasting in sync audio - all flawless."
- **Google Cast in, the limit that we know:** ordinary apps of Google and others, and
  a normally started Chrome, are expected to refuse a target without Google's
  certification. We have none, and the owner has decided: "we aren't going to ask for
  one". Never use a key or certificate of a real device. Name only senders
  that were tested. Never write "works with Google Cast" or that people can cast
  from any app.
- **Speaker groups made by Cassist:** create, name, change and remove a group, and
  play to it in sync. It is several outputs on one bus, of different kinds if wanted.
  Groups that are saved in Google Home are another thing:
  [they are changed there](cast-groups.md), and Cassist is to play to them.
- **Diagnostics for every output.** The owner: "when we are casting to other devices
  (speakers, displays, etc) we should be gathering telemetry so we can report issues
  to the user." Say in plain words what is wrong with which device, since when, and
  what helps, in the web interface, the app and Home Assistant. It stays in the
  engine. Nothing goes to the cloud without the separate opt-in.
- **Sync has no exception.** The owner: "I don't care how we do it - but we must always
  have perfect in sync audio". The method is ours to choose, for Google Cast too; the
  result is not.
- **Google Cast out:** synchronised with multicast and the other outputs. The engine
  itself finds the devices and starts the cast, without a browser or phone as
  sender. Discover, target and manage Google Cast Speaker Groups, including
  status, membership visibility, group and individual controls where available.
  Investigate creation and membership changes separately. Record API gaps; never
  emulate success. Support individual left/right assignment and per-device
  latency compensation.
- Use a custom [Cast Web Receiver](https://developers.google.com/cast/docs/web_receiver)
  on [speakers](https://developers.google.com/cast/docs/audio) and displays.
  Support true backlight-off blanking where hardware permits; report inability
  separately from rendering black. Prove LAN playback and group sync on hardware.
- Besides the protocols, accept files, URLs, Audiobookshelf and Emby as sources.
  The engine resolves and authenticates sources. Require full Emby integration:
  track feature parity against the server API for libraries, search, metadata, collections, playback
  selection, tracks, queues, session reporting, progress, resume and failures.
  Do not call a basic streaming adapter complete.
- Require [engine-generated artwork](artwork.md) for every provider image on
  every client, from library thumbnails and covers to queue and now-playing art.
  Keep LAN delivery local. Only [paid remote browse](remote-browse.md) uses the
  protected cloud artwork proxy and cache. Never send clients to a provider.
- **Full screens for touchscreens, and for TVs and other devices with a remote
  control:** browsing Audiobookshelf and Emby, choosing, playing and routing, as on
  a phone. Not only a display of what plays.
- **The Android app also offers "Cast to" a device,** started from the app by a cast
  intent. It is an addition: casting by the engine never needs it.
- Free Android LAN operation without registration, internet entitlement or
  subscription. Full Emby and Audiobookshelf browsing, item selection, enqueue,
  reorder and removal. For Audiobookshelf test chapter/track offsets, seeks,
  pause, finish, reconnect, conflicting updates and cross-client resume. Attribute
  progress to actual playback, not bytes fetched or the fastest receiver.
- **A simulated connection for Google's review of the Android app,** hidden from
  ordinary use; the review instructions say how to open it. It needs no engine,
  network or account, and is always marked as simulated.
- Sleep timers can fade to silence and end a session or crossfade to ambience.
  Plan the full Google Voice Delight sound set, including
  [thunder](https://www.gstatic.com/voice_delight/sounds/long/thunder.mp3).
  Inventory, verify availability and clear rights before use. Never bundle or
  mirror assets by default. The engine fetches sources, not the receiver or cloud.
- Independently installable Home Assistant Marketplace integration and optional
  Supervisor app. Expose devices, entities, actions, chimes and speech. Duck and
  mix into a live bus or start a new session when idle. Restore prior levels on
  interruption, cancellation or failure. Never stop a session owned by another user.
- Document the local API with versioned contracts, examples and an interactive
  local playground. No account required does not mean anonymous network control.

## Hosted scope

**Required,** but nothing on this list comes before the MVP: portal, payments and
remote browse. Local use, the web interface and the Android app at home are free and
need no account. The price below is only for use from outside. The portal is for this
subscription only. There are no licence keys and no business licences.

Never poll. Use [event-driven cloud updates](ws-routing.md#cloud-idle-cost-gate),
and take every safe saving in Cloudflare cost, however small. An idle app socket must not trigger periodic wakes,
database reads or gratuitous heartbeats.

Use [Aperim Identity for cloud account sign-in](architecture.md#cloud-account-authentication).
Local operation remains account-free.

Cloudflare exclusively hosts cassist.app, static Cast code, management, telemetry,
customer and support interfaces and first-party backend. Use Cloudflare Email
Service for [sending](https://developers.cloudflare.com/email-service/api/send-emails/workers-api/)
and [receipt](https://developers.cloudflare.com/email-service/api/route-emails/email-handler/)
at support@cassist.app and payments@cassist.app. Stripe handles payments:
USD 4/month or USD 40/year for remote fleet visibility and control of speakers,
sources, mixes and sessions, later screens. No remote listening or media tunnels.

Paid app and web users must also be able to browse explicitly enabled libraries
off-network with thumbnails. Require server-side proxy and caching of authorised
engine-generated artwork and minimal catalogue display metadata. When video
launches, require [Cloudflare MoQ Relay](remote-browse.md#future-paid-android-video-source-previews-only)
for bounded, authorised remote video-source previews in the paid Android app
only. No web or Cast preview delivery and no fallback transport.

Future [local Cast video playback](architecture.md#future-local-cast-video)
must use direct engine-to-receiver MoQ on the LAN, never Cloudflare or any cloud
media path. Neither video path is in the Audio MVP.

Later, without a version: Sonos, video, [linear broadcasting](#binding-scope). Video
follows the same bus principle, with [frame rate and dimensions that never
falter](video-readiness.md). Possible afterwards: surround and display fleets.
Validate licensing and device support before promises.
