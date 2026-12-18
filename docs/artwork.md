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
| Android, touchscreen, TV and other paired LAN controllers | Use only the paired, pinned TLS engine origin and current local bearer. Fetch visible images on demand. Do not hand remote image URLs to system media controls, image loaders or browsers. |
| Home Assistant | The paired integration may read authorised local art. Display only where equivalent viewer authority, local-only delivery and no persistence are enforced. Never publish a reusable image URL, token or bytes in entity state, history, remote dashboards or notifications. |
| Cast Web Receiver and other local displays | Require a reviewed, authenticated direct LAN engine path scoped to the receiver, session and current item. Never delegate a controller bearer, publish fetchable Cast metadata URLs or weaken TLS, origin or browser checks. Static receiver hosting conveys no media permission. |
| Remote controllers, hosted customer, support and fleet views | Use local UI placeholders only. No image or fetch grant through the control channel. A separately paired client back on the LAN must reauthorise locally. |

When a secure path, rights, capability or image is absent, use a bundled
generic placeholder and accessible text. This is also the failure state for
expired, denied, malformed, oversized or delayed art. Never retry via the
provider from a client. A placeholder is not evidence of working delivery.
No cloud fetch, inspection, transformation, relay, upload or cache, even for
thumbnails, encrypted bytes or temporary previews. Keep artwork out of logs,
analytics, crash reports, backups and service-worker caches.

## Authority and rendition lifecycle

1. Verify provider terms and display, transformation and distribution rights
   per use before enabling it. Access to a recording grants no artwork rights.
   Do not bundle, mirror or reuse provider art in fixtures. Review decoder
   dependencies and licences under the [release policy](releases.md).
2. Gate on provider-library and artwork availability, then authenticate each
   request. Hints, opaque IDs, queue membership and playback permission are
   not artwork grants. Bind lookups to the engine, principal, provider account,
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
   queue reorder or track change. Re-fetch only after fresh authorisation.

## Cost and acceptance

Keep fetch, decode and encode off the renderer and independent of playback I/O
and locks. Prefer bounded provider thumbnails when available; still validate
and normalise. Cap input bytes while reading, dimensions and total pixels before
allocation, decompressed bytes, decoder scratch, CPU time, wall time, queue depth
and concurrency globally and per principal. Downsample during decode where safe.
A 256×256 RGBA output alone costs 256 KiB before stride and scratch; the wire
cap does not bound decode RAM. Share only equivalent in-flight work within the
same authority and revision, release it after the last consumer, and never
persist responses. Shed image work before audio deadlines are threatened.

- Use synthetic loopback providers and generated images. Verify every client
  and role, actual destinations, valid output and headers, null/404, unsupported
  engines, spoofed identifiers, wrong pins, redirects, malformed chunks, bombs,
  cancellation, slow reads, overload and permission changes during fetch, decode,
  send and display. Assert no cross-user reuse, external fallback or secret leaks.
- Exercise real paired clients and receiver restrictions in an authorised lab.
  Verify offline operation, placeholders, stale-image removal and no cloud or
  direct client-to-provider traffic, including on failure and remote transitions.
- Compare no-art, fast scrolling, shared covers and hostile inputs during live
  playback on a 64-bit Zero 2 W and workstation. Measure upstream requests,
  bytes, CPU, allocations, peak and retained memory, queue bounds and cancellation
  latency. Apply the [audio cost and sync gates](architecture.md#reliability-and-cost-gate):
  no playback dependency, missed deadlines or loss of sync from artwork.
