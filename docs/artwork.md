# Artwork delivery · Audio MVP

**Required, not shipped.** [Issue #85](https://github.com/troykelly/cassist/issues/85)
covers all provider artwork. The [v1 library contract](../api/v1/library.md#engine-only-artwork)
defines a nullable item reference and a thumbnail read. At `6feb1d2` the
[LAN router](../engine/src/lan_service/http.rs) does not serve that read.
The synthetic 1×1 PNG exchange verifies contract shape, not provider fetch,
normalisation, access enforcement or display. One item reference does not
describe galleries, image roles, queue or session bindings, receiver authority
or high-resolution delivery. Specify and review those contracts before handlers.

## One rule for every image

Only the engine may resolve, authenticate and retrieve Emby, Audiobookshelf
or other provider images. Apply the same boundary to embedded and sidecar art
from authorised sources. Include thumbnails, album and book covers, posters,
backdrops, banners, logos, artist, author and cast portraits, series, episode,
chapter, collection and playlist art, stills and other provider image kinds.
Apply it to browse, search, detail, continue listening, programme, queue and
now playing, including notifications and secondary displays. Metadata must not
smuggle images or external loads through HTML, CSS, data URIs or links.

| Client | Delivery requirement |
| --- | --- |
| Android, touchscreen, TV and other paired LAN controllers | Only the visible library item thumbnail has a v1 handoff. Use placeholders for queue, programme and now playing. No image ID, token, URL or bytes in Android MediaSession, notifications, actions or browser navigation. |
| Home Assistant | Placeholder only. Integration pairing does not authorise a viewer. No fetch or handoff of image IDs, URLs, credentials or bytes to entity attributes, history, dashboards or notifications. |
| Cast Web Receiver and secondary displays | Placeholder only. Static hosting grants no media permission. No controller bearer, image ID, image bytes or fetchable URL in Cast metadata or messages. Never relax TLS, origin or browser checks. |
| Paid remote app and web browse | Require the [protected backend proxy and cache](remote-browse.md), not LAN v1. No images or grants on the command channel. Use placeholders until qualified. Support and general fleet views have no artwork authority. Reauthorise separately on LAN. |

When a secure path, rights, capability or image is absent, use a bundled
generic placeholder and accessible text. This is also the failure state for
expired, denied, malformed, oversized or delayed art. Never retry via the
provider from a client. A placeholder is not evidence of working delivery.
No cloud provider fetch, no cloud leg for LAN artwork and no cloud asset use
outside the [explicit exceptions](remote-browse.md). Keep artwork out of logs,
analytics, crash reports, backups and service-worker caches.

## What can bind to what

**v1:** a controller takes a non-null `LibraryItem.artworkId` from an
authorised library read and requests that visible item's current thumbnail
with the same local bearer on the same paired, pinned TLS engine origin. This
opaque `LibraryRef` is neither a URL nor a grant. The binding below lives on
the server, not in new v1 fields. Rotate the ID when the image or authority
changes. Drop old pixels on ID change or disappearance. The PNG alone carries
no revision or revocation information; immediate invalidation of already painted
art needs a client refresh or invalidation signal, not just a GET handler.

`QueueEntry` identifies an entry and source, not an image. Neither session
status nor presentation position identifies artwork. Do not reconstruct a
binding from a title, source ID, queue index, playback offset or a prior browse.
Require separate reviewed, versioned contracts before these handoffs:

- **Gallery:** the engine returns a bounded page of authorised role, stable
  image identity, revision and rendition references per item. Bind cursors to
  viewer, item and gallery revision; restart on change. Never address an image
  by its mutable index. Invalidate replaced roles and outstanding requests.
- **Queue and programme:** resolve the entry against the current session and
  control revision on the engine. Issue a viewer-specific reference for that
  entry, never a shared queue grant. For now playing additionally match active
  entry and content generation. For timed art require current presentation
  evidence in the same generation and the applicable half-open content interval;
  stale or unknown position, seeks and interval exits clear that binding.
  Reconcile with a fresh snapshot after changes; art never establishes progress.
- **Viewer or receiver:** authenticate the individual local viewer or receiver
  directly to the engine. Mint a distinct opaque ID bound to that identity,
  purpose, session, selection, rendition, permission generation and expiry.
  Require that recipient's authenticated local channel for retrieval and
  revocation; invalidate on disconnect, expiry or lost authority. No delegated
  controller credential. Without a proven local-only path, invalidation and
  protection against persistence, retain the placeholder. Never transfer these
  local references or grants to the separate paid remote browse protocol.

## Authority and rendition lifecycle

1. Default deny: no provider artwork fetch or display until an affirmative,
   recorded decision names the provider, permitted use, audience, rights to
   transform and distribute, and applicable conditions. This document clears
   neither Emby nor Audiobookshelf. Recording access grants no artwork rights.
   Do not bundle, mirror or reuse provider art in fixtures. Review decoder
   dependencies and licences under the [release policy](releases.md).
2. Gate on provider-library and artwork availability, then authenticate each
   request. Hints, opaque IDs, queue membership and playback permission are
   not artwork grants. Bind lookups to the engine instance, principal, provider account,
   library, item, image role, content revision and permission generation.
   Check current provider, item and artwork ACLs and rights before fetching
   and again before sending bytes to each recipient.
3. Construct only approved provider image operations against a verified server,
   configured origin and base path over authenticated TLS. Apply destination
   policy at connection time. Reject redirects, path escapes, untrusted embedded
   destinations and arbitrary URL or file inputs. Keep upstream credentials
   scoped to that origin and path; never send the LAN bearer upstream. Return
   no provider links, tokens, headers, raw failures or filesystem paths.
4. For `GET /v1/library/artwork/{artworkId}` preserve the full
   [v1 envelope](../api/v1/library.md#engine-only-artwork): one re-encoded
   static non-interlaced 8-bit RGB/RGBA PNG, 1–256 pixels per axis, at most
   65,536 encoded bytes, no metadata or animation. Require exact length,
   `nosniff` and `no-store`. Validate again on the client. No caller-selected
   size, type, range or redirects. A backdrop source still yields a thumbnail.
   Larger renditions need a separately versioned, reviewed contract with fixed
   profiles, explicit byte, pixel and resource limits and equivalent protections;
   never silently enlarge v1 or pass through originals.
5. On revocation, unpairing, account or permission changes, replacement,
   deletion, route loss or session end, invalidate affected references, cancel
   outstanding work, stop delivery and clear displayed images and buffers.
   Recheck the active binding before painting; discard late results on scroll,
   queue reorder, session generation change or track change. Before headers,
   return the applicable denial below; after starting a body, abort rather
   than finish a stale success. Re-fetch only after fresh authorisation.

## v1 failure policy

Use the [existing responses](../api/v1/openapi.json) and `no-store` throughout.
An image is a separate protected resource. A visible item with a previously
issued ID can yield an artwork `404`: keep the item row and show a placeholder.
An invisible item is concealed on both routes. Never probe to distinguish them.

| Status | Meaning for artwork |
| --- | --- |
| 400 / 413 | Malformed ID / oversized client request body. GET expects no body. Never use 413 for provider or output size. |
| 401 | Missing, invalid or revoked bearer. |
| 404 | Absent, stale, foreign or denied image, including ACL or rights denial. Also conceal permanently unsafe or unrepresentable input: redirects, untrusted destinations, malformed or unsupported formats, bombs and output over budget. No 403. |
| 409 | `capability_unsupported` only, not denial. |
| 429 / 503 | `rate_limited` on busy admission / `unavailable` for transient failures only. Honour `Retry-After`; retry only for a still-visible, authorised binding. |

## Cost and acceptance

Initial engineering limits, **not measurements**:

- Prefer provider thumbnails. Limit encoded input while reading to 1 MiB;
  initially accept only static non-interlaced 8-bit RGB/RGBA PNG. Check each
  axis ≤1,024 and total pixels ≤1,048,576 before allocation. Limit decoded
  pixels to 4 MiB. Other formats including JPEG need separate qualification.
- Keep total modelled engine image allocations below 16 MiB including input,
  decoded pixels, stride, scratch, encoder and output. Reject work without a
  bounded allocation model. The wire cap does not bound decode RAM: one client
  RGBA output alone can reach 262,144 bytes before stride and scratch. An
  initial encoder may cap axes at 120; clients must accept valid 1–256 axes.
- One active job per engine service across all principals, zero queued. Allow
  2 s wall time including network and caller wait; cancel on timeout but hold
  admission until the worker exits. Measure against ≤100 ms CPU per job as a
  qualification target, not a guarantee of preemption. Never take a render lock,
  perform image work on the renderer or wait for images in playback I/O. Require
  zero audio deadline misses attributable to art; shed image work first.
- If coalescing, match the entire authority and revision binding and recheck
  each recipient. Release work after the last consumer. LAN v1 never caches
  results, including concealed failures, across requests or principals.

Acceptance work:

- Use synthetic loopback providers and generated images. Verify every client
  and role, actual destinations, valid output and headers, null/404, unsupported
  engines, spoofed identifiers, wrong pins, redirects, malformed chunks, bombs,
  cancellation, slow reads, overload and permission changes during fetch, decode,
  send and display. Assert no cross-user reuse, external fallback or secret leaks.
- Exercise real paired clients and receiver restrictions in an authorised lab.
  Verify LAN offline operation, placeholders, stale-image removal, no LAN cloud
  fallback and no direct client-to-provider traffic. Test transitions to and
  from paid remote browse without carrying over images or authority.
- Compare no-art, fast scrolling, shared covers and hostile inputs during live
  playback on a 64-bit Zero 2 W and workstation. Measure upstream requests,
  bytes, CPU, allocations, peak and retained memory, queue bounds and cancellation
  latency. Apply the [audio cost and sync gates](architecture.md#reliability-and-cost-gate):
  no playback dependency, missed deadlines or loss of sync from artwork.
