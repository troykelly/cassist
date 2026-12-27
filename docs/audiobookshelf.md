# Audiobookshelf engine adapter

The engine can enumerate libraries, fetch one page of items, list podcast
episodes, and resolve a typed queued book/episode into validated track/chapter
coordinates, an authenticated direct file grant and a progress reconciler.
This is an engine API, not a LAN UI or a deployment. `Client::originals` lists the files of
a target without its position, for the player's [copy command](local-player.md#audiobookshelf). Use one `Client` per trusted
provider account/configuration; a queue owner must retain that scope with each
`Target`, and resolve it again before playback. Retire all selections and revoke
or drop all outstanding media grants when discarding or replacing the account.

## Transport and formats

- Provision an API key or access token, exact HTTPS origin, vetted IP pin,
  explicit TLS roots and optional literal mount prefix in trusted engine config.
  `Client::authorize_plain_http` is the one exception to HTTPS: only after the
  owner agreed to it for this server, and only for a private or loopback address.
  No HTTP downgrade, redirects, proxies, runtime DNS, credential query fields,
  auto-login, or retry. Bearer credentials are only request headers. The parser
  ignores server paths, enclosures and `contentUrl` rather than forwarding them.
- `GET /api/libraries` accepts at most 256 library models, in provider order.
  The decoder rejects an extra row before decoding it, even if that row would
  not be visible to the operator. The existing LAN allowlist and opaque-ID
  ordering still apply after successful discovery. Like item pages, discovery
  still receives the complete framed response up to the transport budget.
- `GET /api/libraries/:id/items` with `minified=1`, `limit`
  1–100 and zero-based `page`. Item pages carry a total and next index; offset
  pagination is not a snapshot across provider edits. Bad/inconsistent pages
  are errors, not empty results. The ordinary item-page decoder constructs at
  most the requested number of summary models (1–100), using the trusted
  request bound rather than a returned limit or array size hint. Detecting an
  extra element fails as malformed before decoding that element. Valid-sized
  responses still require complete JSON and matching scope, count and page
  metadata; the 2 MiB transport budget applies even to malformed responses.
  This bounds model count, not total process memory: the body, owned labels
  and IDs, model/vector storage and subsequent projection still coexist.
  `GET /api/items/:id?expanded=1` yields podcast
  episodes. Expanded selection and progress reads also send `include=progress`
  and, for a podcast, `episode=:episodeId`. The item identity, selected episode
  and returned progress scope must match. Accept only explicit nullable
  `userMediaProgress` as evidence of an absent row, never an HTTP 404.
- Track file byte ingest uses only `GET /api/items/:id/file/:ino` through a
  non-redirecting engine URL grant. A logical seek resolves to item, track and
  chapter frame coordinates; the caller supplies decoded frames. No range
  requests, codecs, HLS/transcoding, session statistics, local HTTP API/queue
  integration or token rotation are supplied here. No media goes to cassist
  cloud or its receivers as provider URLs.
- One in-flight control operation and one active progress publisher per client;
  conflicts aren't queued. The whole TLS/HTTP body request is bounded by a
  configured deadline (at most 30 seconds), 32 KiB HTTP parser buffer, 64
  headers and 2 MiB of uncompressed, explicitly framed JSON. Models retain
  selected fields only, at most 256 libraries and 4,096 entries per expanded
  list. Body/model memory scales with these maxima; long podcasts or unsupported
  server projections can hit the limits. There is no persistent connection,
  spawned network worker, shared general proxy or render-path work.

## Progress rule

Use the [presentation-derived progress core](audiobookshelf-progress.md), not
track bytes fetched or rendered frames. Flush on a caller-controlled cadence
and pause/finish boundaries, not from the renderer. The preflight and read-back
use the same authenticated expanded item as selection to disambiguate deleted
media, verify the episode, and detect a changed track/chapter layout as well as
an absent progress row. This costs one expanded GET on idle flush, or two
expanded GETs and one typed `PATCH /api/me/progress/:item[/:episode]` on a
normal dirty flush. A transport failure never becomes an absent row or a retry
of the pending PATCH; after a cancelled or failed attempt, read back first.
Even matching read-back cannot prove an uncertain write has stopped executing.
The client permanently fences new progress publication after a failed or
cancelled PATCH (including successful read-back); browsing remains possible.
If progress changed, the observed remote row wins. If the layout changed, or
if the media disappeared, stop publishing and select again explicitly. A
read-back matching the requested projection does not prove write attribution.
ABS provides no conditional-write primitive here: another client can still
write between preflight and the PATCH. The caller must not construct a
replacement client while a timed-out server write could still be outstanding.
Offline
write durability and same-ID/same-layout media replacement detection are not
implemented.

## Compatibility and rights

Static interface check against the [unmaintained public API reference](https://api.audiobookshelf.org/)
and upstream public source at v2.39.0: [library paging](https://github.com/advplyr/audiobookshelf/blob/v2.39.0/server/controllers/LibraryController.js),
[item expansion, progress inclusion and file route](https://github.com/advplyr/audiobookshelf/blob/v2.39.0/server/controllers/LibraryItemController.js),
[book track offsets](https://github.com/advplyr/audiobookshelf/blob/v2.39.0/server/models/Book.js),
[episode tracks](https://github.com/advplyr/audiobookshelf/blob/v2.39.0/server/models/PodcastEpisode.js),
and [progress writes](https://github.com/advplyr/audiobookshelf/blob/v2.39.0/server/controllers/MeController.js).
The progress core also references v2.31.0. These are reviewed interfaces, not
version support claims. The independently written adapter uses only the HTTP
interface; no GPL-3.0 upstream implementation, client SDK, artwork, captured
payloads or media are included. Serde/Serde JSON use MIT or Apache-2.0; the
locked additional float formatting dependency `zmij` uses the same alternatives.

## Synthetic verification

The `audiobookshelf` integration suite uses generated TLS material, `.invalid`
HTTPS hosts pinned to loopback and synthetic payloads only. It checks authenticated
methods/paths, pagination, chapter overlap across track boundaries, bounded
media streaming, redirect refusal, expiry/deletion/bad metadata, presentation
pause/finish, cross-client resume, conflicts and cancellation/read-back. No
live provider, real credentials, media decoder, WAN traffic, playback UI or
physical receiver sync was tested.

The constrained ARM lab ran the six loopback fixtures on native Linux AArch64
(7.0.14-linuxkit, Rust 1.100.0, CPU 3, 512 MiB address space). The ignored
paired probe compares the pinned HTTPS byte path to parsed selection, using
the same two-track response, TLS configuration and 100 new connections/cell,
three alternating pairs/process, repeated three times. At source commit
`4d7e89e42d04b9ca0debee0be56917e13aece6dd32087782b811bfefaa77ddfb`, the
three process medians (raw → parsed, ms/request) were 2.324 → 2.360,
2.355 → 2.353 and 2.375 → 2.326. Whole-process peak RSS was 11,032–11,244 KiB
(including the lab's pre-exec high-water floor). TLS and the local synthetic
server dominate this comparison; mode overhead is not separately resolved.
This is elapsed time, not cycles, allocation counts, wire-byte measurements
or a Pi hardware budget. The actual network request count and response bound
above apply independently of the benchmark.
