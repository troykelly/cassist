# Remote browse / 1 · contract and cache decision core

[Paid remote browse](../../../docs/remote-browse.md) is not available. This
increment implements the canonical request, catalogue and confirmation parsers,
keyed index and single-request authorisation state machine. It cannot fetch,
store, decrypt or release any content. No production source or artwork rights
are assumed. Do not connect real providers. The [command policy](../remote-control/README.md)
and paired LAN API are separate and accept none of these messages.

## Client protocol

Require authenticated HTTPS POST to `/remote/1/browse` for `list`, `search`
and `detail`, or `/remote/1/asset` for `thumbnail`. Require `parseRoute` on
the exact target before lookup. No query string, ranges, content encoding,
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
  arbitrary size, preview, range or offset. **No PNG validator in this core**;
  prohibit delivery until strict structural, checksum and bounded decompression
  checks on admission and consumption are independently verified.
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
   private descriptor `{index,digest,createdAt,expiresAt}` or pass exactly
   `null` on confirmed absence to `start`. Bind timestamps (Unix ms), digest
   and full index to authenticated storage metadata; never trust bucket fields.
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
4. `accept` compares a fresh snapshot, trusted channel, reply and independently
   checked digest. On **miss** use `fill` (validate the entire engine body and
   hash it), `publish` (commit the encrypted object), `release` (hand off the
   checked response). On **hit** use `decrypt` (match the authenticated stored
   digest before decryption), then `release` (verify decrypted bytes, recompute
   digest and revalidate). No upload or image decode by the engine on hits.
   No omitted steps, replay or parallel challenges. Discard a failed gate.
5. Each boolean is a decision for that immediate step only. Sample trusted
   time and state after contention. Serialize `accept` and the corresponding
   action with revocation; never save a positive result for later dispatch.
   Fence async completions by generation, cancel on disconnect and abort partial
   sends. Regrant must not resurrect a descriptor, writer or display lease.

## Remaining gates

No Worker entry point, authority store, transport, engine implementation,
credential bootstrap, persistent replay fence, quotas, encryption, eviction,
purge, client invalidation or deployment is supplied. Require reviewed adapters
for those responsibilities, including cross-isolate serialization, ciphertext
integrity and key lifecycle, before exposing routes. Fail closed on missing
adapters. The Web Crypto and standard JS modules use no Node runtime APIs.

Run `node --test --test-forbid-only cloud/backend/remote-browse/protocol.test.mjs`
from the root. Synthetic tests exercise parsers and decisions, not production
access control or storage. One gate retains one request, scope, digest and at
most one pending challenge. Parsing and hashing are bounded by the wire caps;
no render work, persistent cache or live network cost is measured here. Apply
[storage, cost and release checks](../../../docs/remote-browse.md#storage-and-cost-gates)
including real Worker compatibility tests before any availability claim.
