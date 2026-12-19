# Cast Assist requirements

These are targets, not claims of implementation. See [architecture](architecture.md)
for non-negotiable behavior, [development](development.md) for tools and sources,
and [releases](releases.md) for versioning, deployment and publication rules.

## Audio MVP

- **Mandatory [app transport](ws-routing.md): secure WebSockets, local first.**
  Browse, search, thumbnails, control and live updates go directly to the
  verified local engine whenever available, even for paid users. Off-network,
  authorised remote features require Cloudflare Durable Objects with WebSocket
  Hibernation. No cloud race, mirrored reads, REST or polling fallback.
- Standalone Rust server/service on 64-bit Linux and macOS, including Raspberry
  Pi Zero 2 W and Pi 4/5 running 64-bit Linux. Audio first; do not design out video.
- Require both live **input and output** for each of AES67, native RAVENNA,
  SMPTE ST 2110-30 (PCM), SMPTE ST 2110-31 (transparent AES3), AVB/TSN and
  Milan. All twelve [direction gates](broadcast-mvp.md) are Audio MVP blockers.
  Generic multicast, a compatible subset or one working direction cannot pass
  another gate. These requirements do not imply support or certification.
- Synchronised Google Cast and multicast output. Discover, target and manage
  Google Cast Speaker Groups, including status, membership visibility, group
  and individual controls where available. Investigate creation and membership
  changes separately. Record API gaps; never emulate success. Support individual
  left/right assignment and per-device latency compensation.
- Use a custom [Cast Web Receiver](https://developers.google.com/cast/docs/web_receiver)
  on [speakers](https://developers.google.com/cast/docs/audio) and displays.
  Support true backlight-off blanking where hardware permits; report inability
  separately from rendering black. Prove LAN playback and group sync on hardware.
- Accept multicast, files, URLs, Audiobookshelf and Emby. The engine resolves
  and authenticates sources. Require full Emby integration: track feature parity
  against the server API for libraries, search, metadata, collections, playback
  selection, tracks, queues, session reporting, progress, resume and failures.
  Do not call a basic streaming adapter complete.
- Require [engine-generated artwork](artwork.md) for every provider image on
  every client, from library thumbnails and covers to queue and now-playing art.
  Keep LAN delivery local. Only [paid remote browse](remote-browse.md) uses the
  protected cloud artwork proxy and cache. Never send clients to a provider.
- Free Android LAN operation without registration, internet entitlement or
  subscription. Full Emby and Audiobookshelf browsing, item selection, enqueue,
  reorder and removal. For Audiobookshelf test chapter/track offsets, seeks,
  pause, finish, reconnect, conflicting updates and cross-client resume. Attribute
  progress to actual playback, not bytes fetched or the fastest receiver.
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

Use [event-driven cloud updates](ws-routing.md#cloud-idle-cost-gate) instead of
polling wherever applicable. An idle app socket must not trigger periodic wakes,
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

Phase 2: AirPlay. Phase 3 candidate: Sonos, not committed. Future: surround,
video, display fleets. Validate licensing and device support before promises.
