# Paid remote browse and protected assets · owner decision

**Required, not implemented.** This decision supersedes the blanket cloud
artwork ban for paid off-network app and web browse. Require a Cloudflare
backend proxy **and server-side cache**, not just a browser cache. Permit a
second, distinct class of preview assets only with future Cast video support.
This is not rights clearance, authorisation to upload private data or a release.
Track [artwork](https://github.com/troykelly/cassist/issues/85),
[remote control](https://github.com/troykelly/cassist/issues/30) and
[future previews](https://github.com/troykelly/cassist/issues/38) separately.

The [current command policy](../cloud/backend/remote-control/README.md) is
admission logic, not a connector, paid browse API, billing backend or cache.
Keep its 256-byte allowlist unchanged. Specify and test separate versioned
browse, asset and engine contracts before handlers. LAN v1 stays paired,
pinned, local and `no-store`; no forwarding LAN requests, grants or responses.
Free local operation, playback and telemetry opt-out are independent of billing.

Apply [mandatory app WSS routing](ws-routing.md) before cache admission, even
on a warm hit. No remote browse when verified local is available. Use the
hibernating remote app channel for off-network browse and a distinct bounded
still-image binding, not an HTTP fetch or the command channel.

## Trust and data limits

- Default off. Require explicit registration and per-library remote browse
  enablement, disclosing cloud storage, processing and retention. Require a
  recorded affirmative decision per provider, asset class, audience and use
  covering metadata, transformation, proxy, caching and display. Absent or
  uncertain rights deny that use. A subscription alone grants no content rights.
- Serve only authenticated paid viewers on approved devices from their own
  engines. Require current server-verified entitlement, tenant membership,
  role, device and session, registered engine identity and connection generation,
  library opt-in, provider account, item visibility, separate image ACL and rights
  as applicable. No staff bypass. Do not trust client claims or cache presence.
- Use authenticated TLS on both legs: app/web ↔ Cloudflare service ↔ engine.
  Only the engine initiates the mutually authenticated outbound browse connection.
  No inbound internet listener, port mapping, direct client reachability or
  arbitrary tunnel. This works around peer NAT constraints but still requires
  engine connectivity and live authority. Cloudflare processes authorised
  display data, so this is not end-to-end secrecy from the service.
- Allow only bounded read-only library listing, child pages, scoped search,
  item display and thumbnail lookup by opaque scoped references. Return only
  type, bounded plain-text title and optional subtitle, opaque navigation IDs,
  revision, continuation and optional image reference needed for the view.
  No raw catalogue export, provider IDs, HTML, links, credentials, headers,
  paths, histories or source payloads. Never persist search terms. Bind cursors
  to scope, revision and keyed query digest. Reject other fields and methods.
- Only the engine contacts approved provider origins. Use the [artwork
  safeguards](artwork.md#authority-and-rendition-lifecycle) for fetching and
  normalising, but generate a distinct remote rendition under remote authority.
  Initial format: the same static PNG limits as v1, not the LAN route or ID.
  Check the schema, actual byte count, PNG structure and decompressed bounds
  before cache admission and again on consumption. No provider originals.

## Cold proxy, warm cache and revocation

1. Authenticate and rate-limit before lookup. Resolve opaque references inside
   the authorised scope. Bind every engine challenge and response to the
   connection, principal, operation, scope, revision, single-use nonce and short
   deadline. Reject unsolicited uploads, replay, substitution and late replies.
2. **Cold miss:** request only the visible page or selected thumbnail over the
   dedicated outbound connection. The engine rechecks current permissions and
   rights, produces the bounded result and confirms its revision. Validate before
   proxying; commit only complete authorised objects to the private cache. No
   preloading entire libraries, partial objects or caching errors.
3. **Warm hit:** require fresh backend checks and live engine confirmation of
   visibility, rights and unchanged revision for every object, including every
   page member, before decryption and delivery. Batch validation within one
   request, never across viewers. No repeat image upload or decode at the engine
   on a valid hit. An expired or changed revision invalidates the old entry;
   resolve afresh under current authority. TTL is not permission. No stale reads
   when the engine, provider authority, billing or revocation store is unavailable.
4. On both paths revalidate before cache publication and each response release.
   Serialize permission-generation changes with admission and release; fence
   stale writers and cancel in-flight work. Revocation, logout, device loss,
   provider removal, replacement, library withdrawal, rights change or loss of
   entitlement must immediately block affected reads, invalidate references and
   keys, and trigger verified purge. Never revive a generation after regrant or
   restore. Abort partial responses. Clear affected client pixels and metadata
   on invalidation, disconnect or expired session; bytes already seen cannot be
   recalled. Require live invalidation and short display leases, not offline use.
5. Conceal absent and invisible objects alike; artwork denial leaves an otherwise
   visible row with a placeholder. Show unavailable on loss of live authority,
   not an empty library. Never fall back to a provider or a public image service.
   Use `private, no-store` downstream, no redirects, public buckets, shared CDN
   responses, signed bearer links, service-worker caches or client persistence.
   Keep content, IDs, query text and credentials out of logs and telemetry.

## Storage and cost gates

Use private service bindings only. Encrypt catalogue pages and assets with
application-level authenticated encryption under tenant-scoped keys, distinct
from storage credentials. Bind opaque keyed cache indices and authenticated
data to tenant, viewer, device, engine and registration generation, provider
account, library, item or page scope, role, rendition, revision, permission
and rights generations. Separate environments. Reject mismatched tags and
cross-scope reuse; no global content deduplication. Rotate keys, fence reads
before deletion and retry purge to verified completion. Do not replicate these
objects into backups or diagnostics.

Initial ceilings, not benchmarks: 4 KiB request, 32 rows and 64 KiB JSON per
page, 65,536 bytes and 256 pixels per axis per thumbnail. Per tenant allow
at most 64 MiB and 1,024 cached objects including overhead, 15 minutes absolute
TTL or earlier rights expiry, two concurrent fills, 120 requests and 8 MiB
response payload per minute. Bound aggregate service admission and spend before
release; throttle before excess, evict within tenant and never bypass security
on quota failure. Keep the stricter [engine job limits](artwork.md#cost-and-acceptance).
Measure cold and warm latency, upstream bytes saved, validation round trips,
crypto and storage operations, eviction, purge lag, egress and cost per tenant.

## Future Cast video previews only

Only when Cast video is added, enable a separately versioned and reviewed
asset type with its own rights, recipient binding, format, duration, dimension,
byte, retention and frequency limits. Deny until those limits and equivalent
cache, revocation and abuse tests exist. Permit a fixed engine-produced preview
per authorised item revision, never selectable offsets, frame extraction,
range requests, manifests, source segments, audio passthrough or a sequence
that can reconstruct playback. No original files, full video, audio streams,
recordings, live programme, arbitrary proxy URLs or generic byte transport in
either exception, even on failure. Local playback must never depend on this path.

## Verification before availability

Use synthetic data and isolated test adapters. Trace both legs on cold misses
and warm hits: prove actual backend storage and reuse, no second asset upload,
no cross-tenant hits and no cloud contact with providers. Exercise forged and
expired bindings, revoked devices, stale billing, library and image ACL changes,
provider deletion, compromised cache entries, concurrent purge/fill, restore,
quota exhaustion and interrupted responses. Verify no bytes after denial,
no cache resurrection, safe placeholders and local continuity during outages.
Test paid app and web clients off-network, account switching, LAN transitions,
rejection of playback and preview requests, and no render deadline regressions.
Require [release inventory, verification and recovery](releases.md) for all
new services, keys, lifecycle jobs and storage before publication.
