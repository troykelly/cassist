# Paid remote browse and protected assets · owner decision

**Required, not implemented.** This decision supersedes the blanket cloud
artwork ban for paid off-network app and web browse. Require a Cloudflare
backend proxy **and server-side cache**, not just a browser cache. Permit a
second, distinct class of remote video-source previews in the paid Android app
only when video launches, using Cloudflare MoQ Relay for their proxy/cache media
path. No cloud previews for web or Cast receivers. Neither video path is in the
Audio MVP; [local Cast video](architecture.md#future-local-cast-video) is separate.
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

## Future paid Android video-source previews only

**Mandatory transport, future only.** Use Cloudflare's Media over QUIC (MoQ)
Relay service for off-network paid Android preview proxy/cache, not ordinary HTTP video
delivery, Stream, a generic CDN cache, WebRTC, a tunnel or an alternate relay.
This narrows the owner exception, not the current static artwork path. Until
qualified, display a placeholder (or independently authorised still artwork);
never switch video preview transport. No cloud playback, even on failure. The
Android app is the only recipient; no web client, Cast receiver, casting or
forwarding preview payloads to another client or device.

### Provider contract and gaps

Public documentation reviewed 2026-12-18, not an account or device test:

- [Cloudflare MoQ overview](https://developers.cloudflare.com/moq/) describes
  isolated relays under Media > Realtime, currently beta and free during beta.
  It recommends [MoQT draft-18](https://datatracker.ietf.org/doc/html/draft-ietf-moq-transport-18)
  for new deployments; client and relay must use matching drafts. Pin a tested
  protocol/client combination. No stable protocol, SLA, future price or
  account availability is established by this documentation.
- The [feature matrix](https://developers.cloudflare.com/moq/feature-matrix/)
  documents named track publish/subscribe, namespace operations and draft-18
  `FETCH` forwarding to a publisher that supports it and retains the objects.
  It does not establish a durable relay-side cache, retention guarantee or
  customer-controlled per-object purge. Do not equate relay fan-out or an
  experimental FETCH success with the required warm backend cache.
- The [management API](https://developers.cloudflare.com/moq/use-the-api/)
  uses account-scoped MoQ permissions, separate from Realtime or Stream
  permissions and from relay connection tokens. Relay tokens carry operations
  in a relay scope, with URL-path secrets, expiry and a current limit of ten
  tokens per relay including the default pair. No documented relay token
  claim here enforces our item, track, role or entitlement policy. Token
  defaults (including one-year expiration) are not our access policy.
- [Token revocation](https://developers.cloudflare.com/api/realtime/moq/relays/tokens/methods/delete/)
  propagates within seconds, and established connections are **not closed**.
  Expiring or deleting a provider token is necessary lifecycle work, not an
  immediate application revocation mechanism.

### Object and transport boundary

Only when video launches, specify a separate versioned request, engine
rendition, MoQT object envelope and display contract. Permit at most one fixed,
silent engine-produced preview per authorised item revision, not a clip chosen
by the viewer. Require explicit hard ceilings for format, duration, dimensions,
decoded frames and pixels, encoded bytes, object count, retention, request and
repeat frequency, concurrent work and aggregate tenant/service bytes. Review the
limits with rights and performance evidence before enabling; until then deny
all video preview requests. No selectable offsets, frame extraction, range
requests on source content, manifests, source segments, audio passthrough,
continuous publication or sequence that can reconstruct playback. No original
files, full video, audio streams, recordings, live programme, arbitrary proxy
URLs or generic byte transport in either asset exception.

Separate control from media. The backend authenticates a bounded preview
request over TLS, checks current paid entitlement and every trust condition
above, then binds an opaque preview ID, recipient and authority generation to a
live engine challenge. The engine alone reads providers, rechecks the scope and
rights and produces the finite rendition outside the renderer. Only that
validated, complete object may enter the preview MoQ path. No provider URLs or
originals in relay publications, no arbitrary client publish, subscribe,
namespace discovery, track selection or range FETCH exposed by our contract.
The MoQ client may implement the necessary protocol internally for an exact
authorised object, never a viewer-controlled playback range. Require a qualified
paid Android app instance as the explicit recipient, bound to that device and
live session. Neither the Android device nor its entitlement grants access to
any Cast receiver or web client.

Cold engine publication and cold/warm recipient delivery must all traverse the
Cloudflare MoQ Relay data plane.
Require a controlled Cloudflare-hosted preview cache/publisher able to retain
complete encrypted objects and serve the exact bounded authorised object over
MoQ (including compatible FETCH if needed). This is a design requirement, not a
claim that the service already offers that publisher or storage integration.
Qualify a publish/subscribe and retained-object lifecycle with no parallel HTTP
asset delivery or general upstream relay. On a warm hit confirm current rights,
visibility, revision and engine generation live before each release; demonstrate
real server-side retention and reuse with no re-upload by the engine. Apply the
existing private-cache storage, encryption, admission and retention conditions
above or stricter preview-specific limits. No cache permission by residence,
cross-recipient reuse, public links, client persistence or fallback cache.

### Live authority and revocation

Use independent account/environment and application recipient isolation;
do not rely on namespace names or obscurity as ACLs. Design relay scopes around
the actual bounded authority of their clients, with least-operation tokens,
minimal token expiry, separate credentials per client and no shared bearer
shortcut at quota exhaustion. Keep management authority in the trusted backend
only. Redact URL-path tokens at all controllable log, exception, tracing,
analytics and client surfaces; establish acceptable provider logging, access
and retention terms before any use. Never put a token into ordinary media URLs,
navigation, Cast metadata, persistent storage or a forwarded provider request.

An application must retain control of every object admission and release, not
hand continuing authority to a relay token. Require authenticated object
encryption with recipient, revision, rendition and permission-generation
binding; a separately authorised short-lived decryption/display grant must be
fenced by live engine and backend checks, independent of relay connectivity.
Serialize revocation against cache fills, publisher release and grants; cease
publication and renewal, cancel in-flight transfers where controllable, invalidate references and
keys, revoke tokens, retire affected sessions/scopes and verify purge. Clear
client buffers and pixels on invalidation, logout, disconnect or lease expiry.
Bytes already delivered or irrevocably in flight cannot be recalled; measure
and bound that residual exposure separately. Independently prove that denial
blocks every further object or key release, including FETCH and existing
subscriptions, despite delayed token revocation, retained-object replay and
simultaneous fills. Prove no continuing authorised display beyond the existing
invalidation/lease contract. If residual relay
retention, delivery, key leases or purge cannot satisfy those guarantees, keep
previews disabled; do not weaken existing rights or revocation policy to fit
the provider.

### Qualification before availability

All work starts with synthetic, rights-cleared objects and isolated adapters;
neither this decision nor a successful test authorises private traffic or
provisioning live infrastructure. Before a separate release decision:

- Establish written rights for generating the particular preview, cloud
  processing, retention, transformation, proxy, audience and device display.
  Assess Cloudflare terms, logging, storage locality, retention/deletion and
  any format/client licensing. Uncertain rights deny rather than substitute.
- Verify service availability, quotas, a matching MoQT draft, compatible secure
  QUIC/WebTransport on the chosen Android implementation and server-side retained
  publisher capability. Qualify the actual Android app, supported OS/device
  combinations and any embedded runtime it uses against object authentication,
  decode limits, cancellation, lifecycle, display clearing and blocked UDP/QUIC,
  protocol mismatch and relay loss. Placeholder only, no other transport.
  Reject Cast receiver and web access even if their client APIs support MoQ.
- Exercise cold fill, warm replay, expired revisions, stale sessions, token
  replay/expiry/deletion with outstanding connections, malicious subscriptions,
  cross-tenant/account/device attempts, forged object metadata, corrupted
  ciphertext/keys, cancellation, purge and quota failure. Record packet and
  byte destinations showing no original or playback flow. Prove local playback
  remains independent of every cloud failure.
- Bound aggregate relay/token allocation, management API calls, cache size,
  publishers/subscribers, connection lifetimes, retransmits and tenant spend;
  never reuse authority to fit a provider quota. Measure cold/warm latency,
  bytes uploaded/served/saved, decode/encode CPU and allocations, memory,
  wakeups, retention and purge lag, management calls and egress. Compare to
  no-preview baseline on the smallest supported engine under playback load.
  Price expected and worst-case service use under reviewed non-beta terms;
  free beta is not a cost budget. Throttle or deny before overspend.
- Require release inventory and reproducible verification of relay scopes,
  permissions, publisher/cache, secret rotation, preview disable switch and
  deletion receipts. Recovery must fence old generations before retrying,
  reconcile provider state without resurrecting objects or tokens, resume
  under fresh authorisation only, and tolerate incomplete purge or relay
  outage by remaining disabled. Do not restore previews or credentials from
  backups. No deployment or activation in this architecture decision.

## Verification before availability

Use synthetic data and isolated test adapters. Trace both legs on cold misses
and warm hits: prove actual backend storage and reuse, no second asset upload,
no cross-tenant hits and no cloud contact with providers. Exercise forged and
expired bindings, revoked devices, stale billing, library and image ACL changes,
provider deletion, compromised cache entries, concurrent purge/fill, restore,
quota exhaustion and interrupted responses. Verify no bytes after denial,
no cache resurrection, safe placeholders and local continuity during outages.
For still artwork, test paid app and web clients off-network, account switching,
LAN transitions, rejection of playback and preview requests, and no render
deadline regressions. The future Android-only preview has separate gates above.
Require [release inventory, verification and recovery](releases.md) for all
new services, keys, lifecycle jobs and storage before publication.
