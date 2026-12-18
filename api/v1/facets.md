# LAN browse options and facets · v1

This is an additive [OpenAPI contract](openapi.json), not an implementation or
claim of provider parity. Use the same [paired engine](library.md), controller,
account and ACL scope as library browse. No account in cassist cloud is needed.
Clients can keep using current children, search, continue-listening and queue
operations when `features.libraryFacets` is absent, unsupported or unavailable.

## Operations

| Method and path | Purpose |
| --- | --- |
| `GET /v1/library/items/{itemId}/browse-options?mediaKind=movie` | Read effective options for one visible library root and concrete content kind. |
| `POST /v1/library/facet-values` | Read a page of values for one typed facet and kind in that root. |
| `POST /v1/library/browse` | Read a page of items in that root, with explicit sort and optional filter or title jump. |

Both POSTs are reads: no idempotency receipt, session revision, source binding,
playback, or queue mutation. Put criteria in the UTF-8 JSON body, never in URL
parameters. Do not log raw criteria, values, cursors or identifiers. Redact
path references from access logs. Enforce 4 KiB maximum request body, 64 KiB
maximum response body, and no more than 32 rows per page. Abort cancelled or
superseded reads and apply bounded work, time and concurrency at the engine and
provider boundaries. An exact local index is optional; do not scan a full
provider on behalf of one browse request. Retain no per-client library copies.

`mediaKind` is a concrete content type from library metadata, **not play
eligibility**. The engine verifies the observed type on every candidate, even
if the provider returns success for a type filter. A movie, series, album,
author-related browse scope or other media may be useful to discover even when
selection is unsupported. Use the row's `selection` hint and the existing
resolve flow to determine whether the current audio-first engine can produce a
queueable source. Never route a media or artwork URL to the client. For provider
hierarchy (album songs, series seasons, season or podcast episodes, collection
members), use the existing children operation. Facets do not replace hierarchy
or change progress, search or playback semantics.

## Capability and coverage

Options return `providerId`, `scopeId` (the requested root item), `mediaKind`, a
browse capability, advertised sort directions, and independent `values` and
`apply` capabilities for each facet. A facet's values may be visible without a
supported operation to filter by them. A known value from a partial enumeration
can be applied only when a separate exact apply capability exists. Absent
option means unsupported. `unavailable` means implemented but not usable now;
`available` does not grant authority. `basis:provider` means the engine can
honor the operation against this provider's authorized scope. A derived result
can use that basis only when the provider supplies all necessary exact inputs,
not from a sample page. `basis:complete_local_index` means the engine has a
validated complete ACL-bound index for the requested kind, scope and revision.
Unavailable/unsupported capabilities carry `basis:null`; an available value
list, basic browse or provider-default sort may also carry `basis:null` when
no exact coverage is promised. Effective
capabilities on this controller and provider instance, not a provider brand or
schema, drive what to show. A concrete operation still rechecks everything.

For a successful browse or value page, `coverage` describes the result domain,
not whether this HTTP page is the last:

- `complete`: The exact visible domain can be enumerated for these criteria.
  The result identifies `provider` or `complete_local_index` as its basis. A
  null cursor is terminal, and a null `total` means no provable exact count.
- `partial`: At least some authorized matching results are omitted. The result
  is a bounded sample, with no cursor, basis, total or individual counts.
- `unknown`: Completeness cannot be determined. The same restrictions apply;
  an empty result does not prove that no rows exist.

An inexact browse result is only valid with provider-default sort, no filter
and no jump. For a requested exact sort, filter or jump with insufficient
coverage, fail rather than return a misleading sorted or filtered sample.
Independently available options do not imply their combination is supported;
validate the combination and return `409` or `503` where applicable.

If a continuation cannot preserve its original exact view, return `410
cursor_expired`; never downgrade a continuation to a sample and never invent a
cursor to simulate provider paging. Only complete pages can be continued.
The next cursor is null or advances with at least one row. A continued page is
nonempty. Maintain unique row identities across a view. A complete value page
has exact counts or nulls for this authorized root and kind; counts are never
estimates or inferred from one page. `total` is the exact matching item count
for browse or exact number of distinct values for a facet; it is never just a
page size. Title jump thresholds always have null counts.

## Typed requests

Read `facet-values` with `{providerId, scopeId, mediaKind, facet, after}`. A
visible value has an opaque `id`, plain-text bounded `label`, `kind` (`value`
or `missing`), and nullable `count`. `missing` is an explicit distinct year or
decade bucket only where supported; it is not year zero and never a substitute
for a missing label or row. IDs are bound to provider, controller access scope,
root, content kind, facet kind and the engine instance. Never embed a raw
provider key, sort expression, encoded route, URL or credential. Allocate no
queueable sources or playback state for values. Derive or look up IDs within a
bounded engine-owned scoped index, not per GET or unbounded client snapshots.

Read `browse` with `{providerId, scopeId, mediaKind, sort:{key,direction},
filter, jump, after}`. Send null for the first cursor and for unused selectors.
Use a single optional typed `filter:{kind,valueId}`, only from that facet's
validated values; there is no implicit AND/OR or arbitrary predicate fallback.
`sort` is one of provider default, title, author, publication/production year,
or date added, with a direction allowed by that scope. Use `asc` as the only
spelling for provider default, not an instruction to reverse provider order.
Sort semantics are provider-defined for collation, prefix handling, tie breaks
and placement of missing values; the engine must use stable tie breaks within
the view. Date added is order, not a date interval predicate.

A title jump uses `jump:{valueId}` from `title_initial`, no filter and ascending
title order. It is a lower bound in the proven scope and sort normalization,
not substring search or a general prefix filter. Do not derive initials from a
sample and claim absence or a global A–Z index. Bounded partial observations may
be listed as such but cannot itself establish a jump capability. Do not infer
an exact year from a native decade result. Do not encode literals, labels,
Unicode graphemes or raw upstream rules in value IDs or cursors.

Apply the [cursor and authority rules](library.md#page-and-search) including
five-minute expiry and integrity binding to the exact operation, account, ACL
view, root, media kind, sort/direction, normalized filter or jump identity,
provider/index revision, and sort normalization version. A stale or mismatched
cursor is `410` after base authorization. Unknown, wrong-scope and invisible
resources share `404`; a typed operation known to be unsupported is `409
capability_unsupported`; a valid but temporarily unavailable operation uses
`503 unavailable`. Use `400` for malformed or contradictory criteria, and
`429 rate_limited` with `Retry-After` for request limits. Do not silently drop a
filter, sort or jump after a provider rejects it. For a known matching scoped
filter with no results, use a complete empty page if coverage is established.

## Provider mapping notes: observations, not adapter support

- **Emby:** App-level observations include series→seasons→episodes, album→audio,
  collections, genres, person and artist predicates/indexes, year predicates,
  title prefix/lower-bound and date-added order. A decade can represent a set
  of years only when the covered result is exact. These app-level observations
  do not prove per-user library visibility, complete scoped facet indexes,
  snapshot stability, localized collation or Audiobook type coverage. An
  accepted audiobook type query can return unrelated rows. Verify each kind.
- **Audiobookshelf:** Single native filters include genres, authors, series,
  narrators, languages, publishers, decades and account-bound progress. Do not
  infer multiple-filter conjunction. Tags and podcast support are conditional.
  Do not use provider library-wide facet aggregates that are not item-ACL
  scoped. Suggestions derived from visible rows are inexact unless the engine
  proves coverage; require typed detail where summary fields lack identities.
  Title normalization depends on provider settings. Author first–last, year
  and added date are independent orders; last–first collation is not proven.
  Represent unknown publication year distinctly where supported. Exact year
  and title jumps require independently proven full local coverage unless the
  adapter proves corresponding provider operations. Personalized Continue
  Listening is bounded, and grouped search is capped without a verified page
  or total envelope: do not synthesize one or infer search completion from
  this browse contract.

Neither adapter advertises this facet surface until it implements and checks
these semantics for that exact scope. No server runtime, live provider,
authorization execution or client UI is tested by this schema change.

## Verification and cost

The offline fixtures and checked generated client verify closed bodies, scoped
reply identity, browse versus selection, option availability, cursor rules,
coverage and representative failure states. Validate raw HTTP and the decoded
model; bare generated code is not a conformance boundary. These checks do not
prove provider claims, cross-page snapshots or ACL enforcement by a service.

The wire bounds and cursor rules avoid eager fan-out or index copies. This
change adds no engine or render code; live provider call counts, allocations,
latency and CPU require measurement when a handler and adapter exist.
Measured compact UTF-8 fixture bodies, excluding HTTP and TLS: movie options
539 B, filtered movie browse 222 B request / 393 B response, and partial genre
values 123 B request / 272 B response.
