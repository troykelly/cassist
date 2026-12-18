# Remote browse / 1 · contract and cache decision core

[Paid remote browse](../../../docs/remote-browse.md) is not available. This
increment implements the canonical request, catalogue and confirmation parsers,
keyed index and single-request authorisation state machine. It cannot fetch,
store, decrypt or release any content. No production source or artwork rights
are assumed. Do not connect real providers. The [command policy](../remote-control/README.md)
and paired LAN API are separate and accept none of these messages.

## Internal operation mapping

The app must use [local-first WSS](../../../docs/ws-routing.md). Require
Cloudflare Durable Object WebSocket Hibernation for remote app operations.
No public POST, REST fallback or image URL. These HTTP-shaped operations and
status codes are internal contracts only. A trusted adapter maps typed app
operations to `POST /remote/1/browse` for `list`, `search` and `detail`, or
`POST /remote/1/asset` for `thumbnail`. Pass the exact frozen `parseRoute`
result to `openLookup`; only a successful route check in this isolate carries
that identity. Raw canonical bytes still undergo validation; never use the
raw-byte entry point to bypass route checks. No query string, ranges, content encoding,
redirects or arbitrary forwarding. Request and response JSON is canonical
UTF-8: `JSON.stringify` in the exact shape and order below, no BOM or extra
fields. Limit while reading, before buffering or parsing. IDs are the indicated
kind plus `_` and 32 lowercase hex digits, minted randomly within the authorised
scope, never provider or LAN identifiers. `?` means required but nullable.

| Request (≤4,096 bytes) | Meaning |
| --- | --- |
| `{v:1,op:"list",library,item?,cursor?}` | Root of one enabled library or the item's children |
| `{v:1,op:"search",library,query,cursor?}` | Search only that library; nonblank plain text ≤128 UTF-16 units |
| `{v:1,op:"detail",library,item}` | One selected row |
| `{v:1,op:"thumbnail",library,item,art}` | One visible item's fixed rendition |

`library`, `item`, `cursor` and `art` name their respective ID kinds. A trusted
session bootstrap must supply the authorised library handles. Bind each cursor
to authority, revision and operation including parent and keyed search digest;
never persist search text. A changed revision requires a fresh first page.

- `200 application/json`: `{v:1,rows,next?}`, ≤65,536 bytes and 32 unique
  entries. Each row is `{item,kind,title,subtitle?,art?}`. `next` is a cursor;
  no continuation for empty or detail pages. Kinds and string limits are in
  [protocol.mjs](protocol.mjs). Display labels as inert text, never auto-link.
  Structural validation cannot establish that a string is safe provider data:
  require explicit engine-side field selection and rejection of private data,
  links and markup. Do not expose an art ID without image visibility.
- `200 image/png`: exactly one [normalised thumbnail](../../../docs/artwork.md#authority-and-rendition-lifecycle),
  ≤65,536 bytes, exact length, `nosniff`. No alternative MIME type, playback,
  arbitrary size, preview, range or offset. Require [PNG validation](png.mjs)
  on each newly owned body. Revalidate independently on the client.
- All responses: `Cache-Control: private, no-store`. Empty error body: 400
  malformed, 401 unauthenticated, 404 denied or missing, 413 oversized request,
  429 throttled, 503 authority or service unavailable. Respect `Retry-After`
  seconds on 429/503. Show a placeholder for unavailable images; never erase an
  otherwise visible row or redirect. No caller-controlled diagnostics or logs.

## Dedicated engine protocol and cache decisions

Run [gate.mjs](gate.mjs) only behind authenticated, rate-limited adapters.
The backend resolves the exact request against trusted records. Pass ephemeral
state to `openLookup` and each transition, **not** claims from the client.
Match operation, library, item, art, cursor and query (absent values become
null). Require all `required` decisions true and `canViewImage` for thumbnails.
`visible` covers the exact resource and every page member; `cleared` includes
rights to proxy, cache and display. `paid` comes from verified billing. Require
fresh tenant/device/role checks, independent opt-in, quota reservations and the
current authenticated engine connection. No staff bypass. Offline or uncertain
means no affirmative snapshot. `validUntil` is the earliest expiry, Unix ms.

`fields` is the ordered scope schema: each value is a same-kind ID, including
fresh generations for every regrant, reconnect, replacement and key rotation.
`revision` covers the exact result including ordered row identities, visibility,
art associations and rendition version. Supply a non-extractable tenant index
key (HMAC-SHA-256, ≥256 bits). The index is lowercase hex HMAC of canonical
`["remote-browse/1",scope,request]`. Do not log the input. This separates
queries without storing them. The index alone grants no access.

1. After authenticating and reserving quota, look up only an authenticated
   private descriptor `{index,digest,createdAt,expiresAt,tag}` or pass exactly
   `null` on confirmed absence to `await start(record,live,at,descriptorKey)`.
   Provision an independent non-extractable tenant HMAC-SHA-256 key of ≥256
   bits for descriptors, never reused or derived from the index key. The gate
   signs canonical `["descriptor/1",scope,index,digest,createdAt,expiresAt]`
   on publish and verifies its lowercase hex tag with Web Crypto before a
   decrypt challenge. Never trust bucket fields or use this MAC instead of
   authenticated encryption. Use Unix ms for both times.
   Absolute TTL ≤900,000 ms and no later than rights expiry. A mismatched,
   expired or unauthenticated record is not a miss: fence and evict separately.
2. Over a dedicated mutually authenticated engine-initiated connection send
   `challenge` as `{v:1,nonce,connection,index,phase,digest,expiresAt,scope,request}`
   (≤8 KiB). Only one outstanding per gate. Nonce is a fresh `nonce_` plus
   hyphen-free random UUID. Deadline ≤5 s from start, clipped to authority and
   object expiry. The engine must bind the connection and recipient, resolve
   the exact request anew and check permissions, rights and every row against
   the requested revision on **each** challenge. No unsolicited uploads.
3. Positive reply only: `{v:1,nonce,connection,index,phase,digest,expiresAt,allowed:true}`
   canonical JSON ≤1,024 bytes on the same authenticated channel. Echo all
   challenge values except the initial null digest. `digest` is lowercase
   SHA-256 hex over the exact response body. A cold `fill` alone carries one
   additional bounded body frame in the same transaction. Correlate by nonce;
   never multiplex unbound data. Denial or failure cancels the exchange.
4. `await accept(reply,channel,read,body,decide)` consumes the challenge. On
   **miss**, provide the body at `fill` only. The gate copies ≤65,536 bytes,
   validates catalogue shape, hashes the copy and matches the engine digest.
   Only the gate can access the unchanged copy until `release`. `publish`
   receives a separate clone. Reuse the validated shape and hash only within
   this gate; `publish` and `release` still require independent current engine
   confirmations matching that hash and fresh authority. Never reuse validation
   across aliasing, mutation, storage or decryption. On **hit**, `decrypt` requires the
   engine to confirm the authenticated descriptor digest; supply decrypted
   bytes at `release` only. The gate copies and hashes those exact bytes and
   compares with both descriptor and engine. No digest argument, omitted steps,
   replay or parallel challenges. Only a matching SHA-256 reaches PNG checks.
   Validate once at cold fill or decrypted hit release, not again on the same
   private bytes at publish or cold release. Call `gate.cancel()` on disconnect,
   timeout or invalidation to fence remaining work and abort active inflation.
5. After async checks, `read()` returns fresh `{snapshot,when}` synchronously.
   Under the same revocation fence `decide(phase,bytes,snapshot,descriptor)`
   must synchronously perform the single immediate transition and return true.
   Bytes are null except at publish and release; the signed descriptor is
   supplied only at publish. Throwing, returning a promise or denial consumes
   the attempt. Never treat the result as a permit for later dispatch.
   Fence async completions by generation, cancel on disconnect and abort partial
   sends. Regrant must not resurrect a descriptor, writer or display lease.

## PNG limits and platform qualification

Accept only the PNG signature, one 13-byte IHDR (1–256 per axis, 8-bit RGB or
RGBA, standard compression and filtering, no interlace), consecutive IDAT data
and a final empty IEND. Check each length and CRC-32 before inflation. Reject
ancillary data, palettes, animation and trailing bytes. Coalesce IDAT into at
most 65,479 bytes of scratch. Feed at most 256 compressed bytes per pull
with no source prefetch unless every block is provably stored (uncompressed).
For that one-write shortcut require a dictionary-free zlib header, byte-aligned
stored blocks with exact LEN/NLEN complements, exact aggregate output, and a
final block ending immediately before Adler-32. Never infer this from the first
block or compression level. Still run the same decoder, checksum and filter
checks. Enforce exact `(1 + width × channels) × height` bytes
(≤262,400 including filters), checking each row's filter 0–4 across buffers.
Discard output as consumed. Cancel on excess or invalid data. Require clean
stream completion, not just enough rows. No pixel array, image re-encoding or
content provenance claim. The engine must still generate a fresh rendition.

The standard `DecompressionStream('deflate')` must enforce a single zlib
stream, Adler-32 and no trailing data. Node tests are **not** Worker evidence.
Before enabling delivery, qualify the pinned Worker runtime against malformed
and split streams, cancellation, backpressure, memory and CPU budgets. Input
slicing limits work per write, not the platform's native buffers or peak RSS;
the output cap is an acceptance limit, not a native allocation guarantee.
Disable delivery if strict end-of-stream checks or resource bounds cannot be
demonstrated. No fallback to unvalidated images.

## Remaining gates

No Worker entry point, authority store, transport, engine implementation,
credential bootstrap, persistent replay fence, quotas, encryption, eviction,
purge, client invalidation or deployment is supplied. Require reviewed adapters
for those responsibilities, including cross-isolate serialization, ciphertext
integrity and key lifecycle, before exposing routes. Fail closed on missing
adapters. The Web Crypto and standard JS modules use no Node runtime APIs.

Run `node --test --test-forbid-only cloud/backend/remote-browse/protocol.test.mjs`
from the root. Synthetic tests exercise parsers and decisions, not production
access control or storage. One gate retains one request, scope, digest, one
pending challenge and at most one 64 KiB body plus a temporary publish copy.
Parsing and hashing are bounded by the wire caps;
no render work, persistent cache or live network cost is measured here. Apply
[storage, cost and release checks](../../../docs/remote-browse.md#storage-and-cost-gates)
including real Worker compatibility tests before any availability claim.

## Synthetic decision benchmark

Run `node cloud/backend/remote-browse/benchmark.mjs` offline. For comparison,
copy the script and its Node-only fixture generator beside the two runtime
modules from `9081915` in an isolated directory and run the same benchmark.
Node 26.15.1, one warm-up batch then median of seven batches of 100 sequential
decisions each. Values are process CPU / elapsed microseconds per decision.

| Synthetic body | Baseline cold | Current cold | Baseline hit | Current hit |
| --- | ---: | ---: | ---: | ---: |
| 32 rows, 20,668 B | 3213 / 3209 | 3750 / 3756 | 3154 / 3188 | 3722 / 3755 |
| 256×256 RGBA, 334 B | 178 / 211 | 1058 / 1174 | 158 / 196 | 904 / 1114 |
| 255×64 RGBA, 65,412 B | 589 / 621 | 1110 / 1194 | 579 / 611 | 1026 / 1116 |

Both versions parse one request and check one body digest. The baseline lacks
PNG validation. With fixed 256-byte slicing (`b604909`), the largest fixture
required 256 writes and measured 7826 / 11246 cold and 7737 / 11211 on hits.
Proving its stored blocks reduces this to one write. Mixed or compressed
streams still trade CPU for smaller bursts. The unchanged catalogue path
also varied between runs, so do not treat timings as isolated codec costs.
No I/O, engine computation, storage, billing or Cloudflare runtime is simulated.
