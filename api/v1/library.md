# LAN provider libraries · v1

This is the [OpenAPI contract](openapi.json), not an engine HTTP implementation
or a claim of provider parity. It applies to authenticated Android, touch and TV
controllers without an account, internet entitlement or cloud dependency. Use
the [paired TLS connection and current bearer authority](README.md#bootstrap-and-authority)
for every call, including artwork. Use only the paired engine origin.
For app clients, map these semantics to [mandatory local WSS](../../docs/ws-routing.md);
HTTP examples are not an alternative app wire, even for thumbnails.

## Browse, detail and continue listening

The optional [browse and facet contract](facets.md) defines typed scope options,
sort, filter, title jump and coverage-aware facet-value pages. It does not change
these routes or their existing response shapes.

Start at `GET /v1/capabilities`; absence of `features.providerLibrary` means
unsupported. On unsupported older engines, keep existing `/v1/sources` and queue
flows available. Do not infer support for any provider, item or action from a
known type alone. `available`, `unavailable` and `unsupported` are hints, not
permission. A provider root advertises browse, search, continue-listening,
artwork and resolve independently. On an item, `children` and `selection`
describe the current options. Apply the same interpretation to nested hints.

| Method and route | Result |
| --- | --- |
| `GET /v1/providers` | All visible roots (at most 16 configured provider accounts); each has a kind and a configured display label. |
| `GET /v1/providers/{providerId}/libraries` | A page of the provider's ACL-visible library roots. Each root is a library item and can be used as a browse/search scope. |
| `GET /v1/library/items/{itemId}/children` | Direct children of a library/folder/album/artist/series/season, collection or playlist members, or episodes of a podcast. This is not a recursive listing. |
| `GET /v1/library/items/{itemId}` | Typed Emby or Audiobookshelf detail. The common item has title, optional content represented by nullable subtitle/duration/artwork ID, kind, and feature hints. Detail adds text description, progress status and provider-specific fields. |
| `GET /v1/providers/{providerId}/continue-listening` | Unfinished, confirmed checkpoints visible to this controller's mapped provider account, newest checkpoint first with stable tie breaks. An empty page means there are none; unavailable evidence or unsupported operation is not an empty success. |
| `GET /v1/library/items/{itemId}/versions` | Emby variants for a playable item (ID, label, nullable duration, selection and track hints). |
| `GET /v1/library/items/{itemId}/versions/{versionId}/tracks` | Audio and subtitle streams of one Emby variant. Track identity includes type and parent variant, not a player stream index. |
| `GET /v1/library/items/{itemId}/chapters` | Chronological chapter markers for a supported Emby or Audiobookshelf item. |
| `GET /v1/library/items/{itemId}/tracks` | Audiobookshelf chronological file-track markers, not alternative audio streams. |

The detail discriminator `kind` is the provider type; `item.kind` is the content
type. Emby detail supplies year, artist credits and series/season/episode context;
Audiobookshelf supplies authors, narrators, series, publication year and episode
number where known. An episode is an independently addressed item, including
when it is a child of a podcast or season. Library/container rows need not be
playable. Treat titles, credits and descriptions as plain text; do not auto-link
or parse them as markup. The engine emits only allowlisted display fields and
redacts provider-generated URLs, paths, credentials, and raw identifiers, also
from forwarded metadata and errors. Unknown response fields never supply
navigation, authority, or start actions.

Timestamps in a library item are whole milliseconds on its content axis, not
programme time. Unknown duration is `null`; never substitute zero. Marker
intervals are `[startMs, endMs)`, nonempty, ordered, and nonoverlapping.
Audiobookshelf file tracks cover the entire item contiguously from zero to its
end; chapters can meet or have gaps and may cross file boundaries. Validate
the entire layout including page boundaries before returning any page. Project
absolute edges to whole milliseconds once; reject an unrepresentable span or
layout rather than guessing, filling gaps or clamping. Each page carries the
layout's nullable `durationMs`; it stays fixed across one cursor chain. If it
is known, every marker ends at or before it. The final file track ends exactly
at that duration, and a nonterminal file-track page ends before it.
Where an Emby item has multiple layouts, expose item-level
markers and confirmed resume only when they map unambiguously to the item's
coordinate axis. Do not transfer positions across variants. Chapters and file
tracks are browse data, not alternative sources or start commands.

### Checkpoint meaning

* `confirmed`: a defensible in-range `positionMs` for the exact item/account and
  current coordinate basis. If a duration is known, position is strictly below it.
* `finished`: completion is confirmed; there is no position to resume.
* `none`: an authoritative view says there is no checkpoint.
* `unconfirmed`: there may be progress, but the engine cannot establish a
  trustworthy checkpoint for the current account and item layout.
* `unavailable`: the engine cannot currently read the required evidence.

Only `confirmed` and `finished` have a `basis`: `provider_checkpoint` means the
engine checked the provider's saved user state, not that Cassist heard playback;
`local_presentation` means the engine derived the checkpoint from
[generation-matched common presentation evidence](README.md#evidence-clocks-and-reconnection).
Never derive it from media bytes, player intent, or the fastest sink. When
conflicting reports cannot be reconciled, use `unconfirmed`, not a best guess.
Do not show an extrapolated position or claim a library checkpoint is current
output. Provider state must not be shared across accounts or broadened by a
read-only session share. See the
[Audiobookshelf reconciliation rules](../../docs/audiobookshelf-progress.md).

## Page and search

Pass `after` only to the exact paged route that returned it. A null `nextCursor`
is terminal; a non-null cursor must advance and accompany at least one row.
Return unique row IDs in stable engine ordering within the scope. A cursor is
opaque, integrity-protected and expires within five minutes; bind it to the
engine instance, controller, ACL view, provider/account, route, parent item or
variant, and catalogue/layout/progress revision as applicable. If the backend
cannot establish consistent continuation, expire it rather than return a page
from a different view. Return `410 cursor_expired` for a stale or mismatched
cursor after confirming the root is visible. Do not
retain per-controller copies of entire libraries. Clients replace invalid pages
from the beginning and discard replies for superseded queries or views. Up to
32 rows per ordinary page; a shorter nonterminal page is permitted. A marker
continuation must be nonempty. Clients validate the full chain against the
last checked page of that exact scope, including cursor, item, nonoverlapping
boundaries (contiguous for file tracks), and distinct IDs. Retain one preceding
boundary or bounded page context; discard it and restart when the cursor or
view changes. Check against the item's current duration when known. A file-track
success never has an empty page; unsupported or unknowable layout is a failure.

The local app WSS can navigate Emby root → physical folder → physical album →
audio tracks with the existing `library.children` operation and row hint. A
folder page in this slice lists physical albums only. Each nested read checks
the current allowed root, exact physical parent chain, and direct row parent.
Audio rows require the physical album as `ParentId`; logical `AlbumId` is
neither necessary nor sufficient for this scope. A complete bounded provider listing is
required before projecting a page. Nested container references are short-lived
and belong to the connection that received them. After expiry or reconnect,
open a fresh path from the root. Nested Audio detail requires the separate
[negotiated app binding](../app-wire/library-audio-detail.md). Neither browse
nor detail grants selection, logical collection access, or new HTTP navigation.

The direct app WSS also supports Audiobookshelf podcast → episode browsing via
`library.children`. Only a podcast with explicit nonmissing and valid status
freshly emitted under an allowed
podcast library gets the child hint and a short-lived socket-local locator.
Each page rechecks the current library and exact podcast, including its library
membership, then projects at most 32 rows from a complete, unique list of no
more than 100 episodes. The reads share one deadline and require at most two
provider GETs. Unknown or expired locators fail without provider access. This
does not enable episode detail, selection, progress, provider media or HTTP.

Use `POST /v1/library/search` with `{q, scopes:[{providerId, scopeId, after?}]}`
for search. It is a read operation: `read` suffices, no idempotency receipt or
instance header, no source or queue allocation. Keep search text in the UTF-8
JSON body (not URL, history, logs or telemetry). `q` has 1–128 decoded Unicode
scalar values (not bytes, UTF-16 units or grapheme clusters), is not entirely
Unicode White_Space characters, and has no ASCII controls or unpaired surrogate
escapes. Send it only to the
explicitly requested providers; prefer local filtering where available. Scope
is a visible searchable library item and confines search to its authorized
subtree or membership. Do not widen a scope to the provider or enumerate a full
catalogue as fallback. No implicit global fan-out. Send one to four distinct
provider/account scopes, at most one scope per provider root. Targets are
engine-typed references, never arbitrary origins or user-supplied upstream
paths. Push scope and pagination to the provider where supported; enforce them
at the engine boundary before returning any results.

`200` returns one outcome per requested scope in request order, even if all
scopes fail. `ok` contains up to 16 rows plus a nullable `nextCursor`, and has
no global rank or total. `not_found` does not distinguish absent, invisible or
wrong-parent scopes. `unsupported` means an unavailable operation by design;
`unavailable` and `rate_limited` have a numeric `retryAfterSeconds`. A scope's
`cursor_expired` outcome requires restarting that scope. Bind each continuation
to the exact decoded `q` as well as its scope bindings (use a keyed digest; never
put search text in the cursor or retain it in logs). Resume or retry only the
relevant scopes using the same query. Distinguish partial failure from zero
matches. Reject duplicate providers, bad input and oversized bodies before any
fan-out. Library JSON response objects, including each search outcome, are
closed: no unknown properties, query echo, provider links or hidden
diagnostics. Check raw HTTP and decoded output before exposing results; bare
generated client models can accept unknown properties and are untrusted.
Recheck authorization before returning data. Abort entirely on bearer
revocation; never return rows no longer visible. Use top-level RFC 9457 errors
for request-wide authentication, validation, rate or service failures. Library
read routes (including artwork and search) allow only `409 capability_unsupported`,
`429 rate_limited` and `503 unavailable` at those statuses. Queue, graph,
unsupported command and write receipt errors do not apply to library reads.

## Resolve, then enqueue

`POST /v1/library/items/{itemId}/resolve` requires `control`, `Engine-Instance`
and `Idempotency-Key`. For Emby select `{kind:"emby", versionId, audioTrackId?,
subtitleTrackId?}`. Omit a track to choose the variant's currently validated
default (or no track when appropriate); `subtitleTrackId:null` explicitly turns
subtitles off. A concrete ID must be of the correct kind and belong to the
selected version of this item. For Audiobookshelf select
`{kind:"audiobookshelf"}` on a playable book or episode; a file-track or chapter
reference cannot replace the item. Never silently substitute another variant,
track, or provider. Resolve defaults once and freeze the effective choices.

The response `{itemId, sourceId}` gives an ID of the **existing v1 queueable
source type**. Reuse an authorized immutable binding with the same account,
source/layout identity and effective choices, or atomically register one such
binding on this POST only. GET and search never allocate queueable sources,
open playback, change queues or write progress. Check live auth, instance,
provider account, item, variant, track, effective source and relevant ACLs before
registration or replay. Return `404` for missing/foreign/invisible resources,
`403` for insufficient control on visible resources, `409 invalid_state` for
stale or incompatible visible selections, `409 capability_unsupported` for an
unsupported operation, and `503 unavailable` for transient provider or engine
failure. Return `409 source_limit` if a new binding cannot be reserved without
eviction of in-use state. Apply the existing
[idempotent write rules](README.md#atomic-ordering-and-bounded-retries) including
reauthorization and the cross-route key namespace. No result asserts playback.

Bound registration to 64 unreferenced bindings per controller and 1,024 total
bindings in this provider slice, in addition to existing replay quotas. Expire
unreferenced bindings after ten minutes without a successful resolution or live
receipt pin; reserve the binding for the receipt window. Queue or active use
pins its identity until retired. Recheck current authority on enqueue and any
future playback; revocation does not silently remap a source or authorize it by
possession of a reference. Preserve existing resource/replay ACLs and playback
ownership. Never reuse an ID for different media, authority or layout. On
instance change refresh browse/selection rather than recovering it across the
fence. Keep identifiers opaque with at least 128 bits of engine-secret keyed
identity or random entropy, not a provider ID, an unkeyed digest, an encoded URL
or a capability token. Bind lookups to namespace, controller's access scope,
instance and parent relations. Keep identity stable within that authorised
scope while it remains valid. No lookup accepts an upstream ID.

To add the source, use the existing session `enqueue` command with its ETag,
key and optional queue entry anchor. `move` and `remove` use queue entry IDs.
Resolve does not reserve queue capacity. A new `play` starts at zero;
chapter/track starts and saved-position resume **are not actions in this v1
slice**. Leave their start controls disabled until an explicit atomic
play-at-position protocol is available. Do not send `play` followed by `seek`,
shift the source origin or imply that a status field is a start grant. Paused
session resume retains its existing meaning.

## Engine-only artwork

Use `GET /v1/library/artwork/{artworkId}` only with the same authenticated
pinned engine origin. An artwork ID is not a URL, playable source or signed
public route. A missing image has `artworkId:null` or returns `404`; a failed
fetch shows a placeholder, never an external fallback. Check item/provider and
artwork ACL before fetch and before sending bytes. Resolve the upstream request
exclusively from trusted provider configuration; reject redirects, forward no
LAN bearer to the provider, and reuse the engine's upstream boundary. Do not
return upstream URLs, headers or errors. Do not allow request-controlled URL,
size, redirect, range or format options.

Return only a single static `image/png`, 8-bit RGB or RGBA, non-interlaced,
1–256 pixels on each axis and at most 65,536 encoded bytes, with exact
`Content-Length`, `X-Content-Type-Options: nosniff` and `Cache-Control: no-store`.
Normalize by a bounded decode and re-encode with only `IHDR`, one or more
consecutive `IDAT` chunks and `IEND`; strip metadata and animation.
Bound encoded upstream input, pixels, wall time and concurrency before work;
reject unsupported images, oversized inputs and decompression over budget.
Clients enforce the encoded and decoded budgets before display and reject
format or header mismatch. No cloud inspection, hosting or fallback; no direct
client-to-provider request. Fetch only artwork for visible rows and cancel stale
work. Requests and responses carry no redirects, provider credentials or links.

## Cost and verification

Metadata reads do not add work on the render thread. A browse page is capped at
32 rows and a search at 64 rows over four scopes and 64 KiB total JSON, with at
most four concurrent scopes per call. Use bounded provider timeouts/work and
avoid per-row requests; no image payload is in a metadata response. Reduce page
size, not ACL accuracy, to meet budgets. Enforce global and per-controller
limits across requests; make cancelled reads release their work. Keep labels,
queries, cursors, IDs and bodies out of default access logs and diagnostics.

The [synthetic exchange suite](tests/exchanges.json) and checked generated Python
client cover HTTP shape, scoped failure, progress status and artwork envelope
checks without live providers. The fixture uses a 1×1 PNG; this does not test a
production image decoder. Contract tests do not establish runtime ACLs, source
registration limits, provider pagination, retries, TLS, or device playback.

Measured fixture body sizes (compact UTF-8 JSON with no ASCII escaping, or PNG
bytes; HTTP/TLS overhead excluded): two provider roots 439 B, one child page
327 B, audiobook detail 543 B, two-scope search 217 B request / 475 B response,
Emby resolve 115 B request / 71 B response, and the PNG 69 B. The existing
one-source fixture is 121 B; it is unchanged. This measures payloads, not
engine allocations, CPU or provider round trips. This change adds no engine or
render-path code; measure those costs when implementing the routes.
