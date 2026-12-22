# Hibernatable remote browse relay core

Unwired proprietary backend for [#30](https://github.com/troykelly/cassist/issues/30). Not an entry point, credential issuer, production attester, billing adapter or deployable. [Local-first policy](../../../docs/ws-routing.md) and [paid remote browse](../../../docs/remote-browse.md) still apply. Both app and engine connect outbound, with separate credentials, to one registration-bound private Durable Object. Local route selection belongs to the app; an HTTP rejection, timeout or authentication failure must not authorize or trigger remote fallback. This core only dispatches the read-only `engine.capabilities` operation. No catalogue data, writes, assets, playback, proxy URLs or media fallback.

## Required trusted boundary

The class exposes `fetch`, `webSocketMessage`, `webSocketClose`, and `webSocketError` for an adapter on the [Cloudflare Hibernation API](https://developers.cloudflare.com/durable-objects/best-practices/websockets/). Instantiate it with `DurableObjectState` and trusted adapters. It makes no network call itself; do not wire a public endpoint until these contracts are met:

- `verifyUpgrade(request)` must reject before allocating a pair unless the native app upgrade satisfies the reviewed app protocol and current independent off-network eligibility, or the private engine upgrade satisfies separate mutual authentication and attestation. Resolve the DO route from verified registration, never a URL, header or body asserted by a client. Return a server-owned `v`, `leg`, opaque `authority`, `route`, `generation`, `instance`, and absolute `expires`. `authority` resolves the controlling principal consistently across sockets. Instance and route fields are not authority. Private forward, result and upgrade adapters must bind the fresh leg, authentic identity and instance, issuer/audience, scope, generation, deadline and per-engine-leg ticket; no credentials in attachments, logs or app wire. An upgrade rejection is generic.
- `withAuthority(input, release)` is the trusted serialized authority owner. Read fresh, consistent registration, tenant/device/role/session, server entitlement, engine identity/connection, opt-in, generation, permission and operation predicates together. Call the synchronous callback at most once and only while the valid release fence is held; resolve once with its value or deny. Dispatch and result calls include the original monotonic deadline and are denied once it has passed. An `error` call releases only a fixed error code, so it needs current authority but no unexpired deadline. Bound all adapter waits, including upgrades. An eventually consistent replica or `await check(); send()` across an independently revocable authority store is not this interface. Revocation after a release cannot recall bytes. See the private same-owner composition below.
- The included public codec follows the [app WSS read contract](../../../api/app-wire/README.md). The remote view is unchanged: verified engine identity and read permission, known operations not implemented on this route marked unsupported, no target/graph IDs or arbitrary extension values. The private leg uses the closed codec below. `webSocketPair` and `upgradeResponse` must use the Workers runtime APIs and the negotiated protocol from the verified upgrade. `wallClock` uses trusted absolute milliseconds, `monotonicClock` a trusted monotonic millisecond clock.
- The Worker Hibernation handler receives already-delivered messages. The core caps raw UTF-8 bytes before decoding, but cannot prove pre-handler reassembly, framing limits, extension/compression rejection, backpressure or transport-buffer budgets. These, race-free release/revocation, authenticated attestation and real runtime eviction/idle billing measurements are hard integration gates. No Cloudflare configuration, dependency or network test is added.

## Private engine capabilities leg

Use the exclusive WebSocket subprotocol `cassist.engine.capabilities.v1` on the separately authenticated outbound engine connection. No LAN token, app upgrade, service URL, generic dispatch, provider or media work is part of this leg. The trusted installer must provision the approved connection, nonsecret binding and deadline independently at both ends, verify the exact negotiated subprotocol and endpoint, and enforce transport byte/framing/buffer limits before delivery. The library starts no sockets, timers or reconnects.

One frame is one ASCII JSON text message of at most 512 bytes. Use the exact field ordering below, without whitespace, escapes, alternate integer spellings, repeated keys or extensions. All integers are positive decimal numbers. `route`, `generation` and `lease` are bounded ASCII opaque identifiers (16–96 base64url characters); `instance` is 1–64 of those characters. The `lease` is the existing spent nonsecret scoped engine alias, not the opaque upgrade proof, not a bearer and not an independent grant; never publish it to the app. Both frames must match all four values from the current verified socket binding:

- Read: `v`, `type` (`private-read`), `route`, `generation`, `instance`, `lease`, `id`, `op` (`engine.capabilities`), `timeoutMs` (1–5000 remaining monotonic milliseconds).
- Result: `v`, `type` (`private-result`), `route`, `generation`, `instance`, `lease`, `id`, `maxSessions` (1–32), `maxQueueEntries` (1–128). Both use `v: 1` and a nonzero unsigned 32-bit private ticket `id`, never an app request ID.

[Literal vectors](engine-wire.test.mjs) give valid and invalid interoperability examples. The app read gets the same limits and authoritative remote projection as before; this does not infer support or lack of support on LAN. No engine features, target or graph identifiers traverse the private wire. The client handles a single request synchronously through a trusted local owner fence and sends only if the current binding and deadline still hold. The local owner must not invoke the release callback outside that fence. The relay checks its original deadline again under its own release fence, so time in transit cannot extend it. A malformed or misbound result closes its private socket; late, cancelled or uncorrelated well-formed results cannot satisfy another request. Tickets increase per engine socket, and the next ticket is recovered from its runtime attachment after idle; lost pending work is fenced, not replayed. Reconnect requires a new engine alias and uses a new ticket sequence. No reconnect implementation is supplied. A Rust engine peer exists in [`private_engine.rs`](../../../engine/src/private_engine.rs), but nothing enables it: normal engine startup never installs or runs it.

A read whose own deadline passed ends only that read. Either engine peer drops it without a frame, keeps its ticket spent and serves the next ticket on the same leg. Grant expiry, revocation, clock reversal, a malformed or out-of-order frame and an unfinished outgoing frame still end the leg. The Rust peer decides immediately before it queues the reply; after that the frame is completed within its own five-second bound or the leg ends. The relay removes an expired read at the next message of that registration and sends its app one `deadline_exceeded` under current authority. If that authority is gone, or the send fails, it closes that app only. The engine's late, duplicate or missing result then matches nothing, because tickets are never reused.

## Private registration authority

`createAuthorizedBrowseRelay` is a headless same-registration composition for the
capabilities relay, not a public entry point. A single serialized registration
owner controls the SQLite singleton, all authority decisions, and local sends.
Pin the owner to environment, tenant, registration and route from trusted
routing. The owner admits one authenticated engine connection and at most 16
one-connection app grants. The trusted host calls `applyVerified` only with a
complete bounded projection of verified effective state. Negative state is
represented by omission; a missing engine requires an empty app list. Separate
injected verifiers consume private app and attested engine inputs; the trusted
caller selects the verifier, never an HTTP field. App eligibility joins the
exact device/session and positive device, membership, role, server entitlement,
opt-in and read decisions. Engine eligibility joins the exact connection,
registration, generation and attested instance. No credentials, raw billing
events or library data are persisted. Cloud does not infer LAN absence.

The external reducer must serialize verified tenant effects into ordered,
complete per-registration snapshots. Sequence gaps are allowed only because
each snapshot is complete. Old or conflicting snapshots cannot revive grants.
New grants use fresh nonsecret aliases with the snapshot sequence prefix;
unchanged grants retain their alias and spent bit. Engine replacement mandates
new app aliases. Upgrade inventories the leg first, then burns the alias
durably immediately before allocating a pair, all in one synchronous owner
turn. A refusal by the inventory leaves the lease unspent; once the burn
commits nothing refunds it, including cutoff, allocation or hello failure. A
burn that fails or matches no row allocates nothing and faults the live owner.
No socket can exist before the burn, so eviction or a concurrent replay finds
either an unspent lease with no socket or a spent one. Reconnect requires a new
verified lease.
The alias is not a bearer token. Only trusted runtime-owned attachments may
recover already-admitted sockets, after current durable grant checks. Pending
reads are dropped, not replayed. Updates commit before closing affected sockets
and detaching pending work, all synchronously before local acknowledgement.
An update can itself be the first event after eviction: rehydrate existing
runtime attachments against the newly committed projection, deny invalid or
pending sockets, and close revoked peers before returning the acknowledgement.
Clock validation rejects invalid/backward samples within the live owner; a
restart checks last persisted update/admission time, not the time of every hot
decision. Trusted wall time must not roll back across eviction; restored data
requires an external authority fence before reuse.

The private allocation lifecycle calls `provisionRelayAuthority` off-path.
The external allocation authority selects `verified-virgin` only for an
irreversibly fresh owner namespace; it creates the table and bound revision-0
singleton in one transaction. `existing` reprovision validates the one row
without writes. Neither missing singleton nor schema failure can trigger
automatic creation/reset. A repeat virgin call fails without changing state.
An external allocation/restore fence is essential: SQLite alone cannot
distinguish complete storage loss from genuinely virgin storage. Never call
the virgin path on wake or an error; a missing/corrupt owner faults closed.

Synthetic runtime + actual SQLite cost: no constructor work; exactly one
singleton SELECT on a needed first event, no DDL; one conditional write per
new snapshot or spent upgrade. Hot dispatch and result check current owner
authority with zero authority SQL, absolute expiry, and the original monotonic
deadline. The relay verifies exact socket/ticket correlation in the same
synchronous callback. No polling, renewals, timers, background work or quota
changes. Real issuer, private codecs, Cloudflare eviction semantics and quota
integration remain unqualified here.

**Topology:** The original standalone authority is a single-registration
fixture, not a second production path. The [tenant authority ADR](../../../docs/tenant-remote-authority.md)
supersedes its physical topology. The private `tenant.mjs` composition keeps
one paid projection and up to four independent registration slots in the same
SQLite database and DO runtime. Registration snapshots omit `paid` and bind
new app leases to the paid projection generation. That generation is the
revision at the most recent effective change of eligibility or expiry; do not
use the latest ordering revision as a substitute. Trusted callers supply a
fixed verified roster and independently fenced allocation. The supplied
revision must order complete verified entitlement projections, not unordered
provider timestamps. The host must supply a nondecreasing trusted clock even
across eviction; local checks additionally reject observed rollback.

The tenant wrapper takes one keyed parent read and one keyed registration read
when both are first needed. Hot messages add no authority SQL; a distinct
verified paid update advances one row (even if equivalent terms advance the
ordering revision), and exact replay writes none. Tenant revocation rechecks
the bounded active roster synchronously, without cross-DO calls or child row
writes; on cold recovery only registrations with recoverable sockets need
child reads. All counts are local statements/runtime events, not billed rows.
There is no public route, provider integration, or protected quota/cache path.

### Private opaque upgrade qualification

The tenant host can select `upgradeProof: true` instead of both injected
verification ports. The two modes cannot coexist or fall back. Use the native
app's existing `Authorization: Bearer` header and fixed app subprotocol, not a
URL or subprotocol secret. Only trusted ingress may select the tenant owner,
registration and app or engine leg. The bearer cannot locate or select any of
them. No production host or credential source selects this mode yet.

A fixture-only producer draws a fresh 256-bit random value for each lease. The
bounded opaque value includes a format version, lease revision, and absolute
credential cutoff. The stored lease alias is the existing revision prefix plus
the SHA-256 commitment to the full bearer and exact environment, tenant,
registration, route and role. It is not a bearer, routing token, signed claim,
or alternate authentication path. SHA-256 commits to a uniformly random secret;
this is not a password hash, bespoke signature, or protection for low-entropy
inputs. A trusted producer must install the exact commitment in the new ordered,
complete projection before delivery to the bound client. An unchanged grant
retains its alias and spent bit; replacing a credential or recovering a consumed
lease needs a fresh random value and a fresh lease in a later projection. Never
reissue an old alias, extend its cutoff or accept stored aliases at ingress.
The test helper is not a public mint endpoint or a production producer.

An admissible header has one canonical bearer, no greater than 88 bytes. A
cutoff in the past or more than 60 seconds ahead is rejected before hashing.
The cutoff does not extend or shorten the durable grant, session, engine, or
paid generation lifetime. Resolve the digest against the already installed
owner state, then recheck live authority and cutoff before the existing
conditional lease burn and again immediately before native pair allocation.
The burn follows the socket inventory and directly precedes that last check.
The same owner orders revocation and consumption: a revocation that commits
first denies allocation; a burn that commits first cannot be refunded if
cutoff passes or native allocation fails. Once accepted, later dispatch, result
and recovery still recheck current authority, but do not need the bearer.
No raw proof or cutoff is stored in SQLite or socket attachments; the cutoff
is runtime metadata only during the upgrade. Avoid logging authorization at
every layer. Compression, upstream duplicate-header handling, and body and
TLS/transport limits remain responsibilities of the trusted ingress.

One bounded WebCrypto digest per syntactically valid upgrade adds no SQL
statement, extra storage row, cross-owner lookup or work on a frame or idle
socket. It retains the same conditional burn and cold keyed state reads. The
per-registration in-flight upgrade cap is not aggregate ingress admission.
Do not activate without reviewed issuer and custody, independent app approval
and engine attestation, verified routing and aggregate admission before crypto,
ordered authority ingress, credential delivery and restore fencing. This test
does not establish provider CPU, billing or launch budgets.

### Private app ingress ordering

`createPrivateAppAdmission` is a private composition for the qualified native
HTTP/1 upgrade profile, not a Worker entrypoint. It checks observable Request
shape first: the configured canonical HTTPS authority, literal `/v1/app`,
bodyless GET, exact `cassist.app.v1` offer, RFC 6455 version and canonical nonce,
and the existing opaque proof syntax and cutoff rules without hashing. It
rejects visible extension, Origin, cookie and body framing headers. It does
not trust Host or forwarded headers, IP, protocol or proof claims for identity
or routing. Then it requires an independent profile qualification, acquires
aggregate admission, and calls a trusted resolver bound to server context.
Only its dispatch port receives the original Request. It must use the bearer
solely for the private app upgrade, never forward credentials or ambient
identity headers downstream, and still enforce owner proof, authority and
lease consumption. Budget releases on all post-admission outcomes. Resolve and
dispatch must be bounded by the installation; there is no timer, queue, retry,
generic proxy, lookup implementation, mint endpoint or production binding.

This is observable-field validation, **not raw wire validation**. Pinned native
workerd exposed the required HTTP/1 fields and combined duplicate Authorization
headers (rejected). Constructing a `URL` normalized a dot-segment path to
`/v1/app`, but this native `Request.url` retained the dot segment, so the exact
comparison denied it. Do not derive routing from a normalized pathname. Keep
production unavailable until the trusted edge can qualify raw path,
exact headers, TLS, transport and bounds required by the app ADR. This slice
does not classify HTTP/2 extended CONNECT or HTTP/3; do not infer profile from
the client's fields or use the HTTP/1 policy as a fallback for either protocol.
Local native evidence came from a raw loopback socket, not Cloudflare ingress,
TLS or a deployed client. Rejected structural cases call no qualification,
admission, resolver, dispatch or digest; structurally valid forged traffic
still needs a real trusted resolver and aggregate admission. No billed savings
are established.

## Cost and recovery checks

The server uses `ctx.acceptWebSocket` for both legs, no outbound sockets, durable socket records, timers, alarms, heartbeats, polling, or autonomous reconnect/replay. Idle reinitialization rebuilds bounded socket indexes from role tags and socket attachments only on an event. The constructor performs no lookup. Versioned attachments carry routing hints, expiry and replay fences only (app ID high-water, private engine ticket high-water represented by its next value, and an app pending marker); do not store credentials, codec payloads, cursor, or pending request/result correlation. Idle eviction preserves completed sessions without reconnect. Unexpected eviction with lost in-flight work closes the affected app sockets and never reissues a read. Existing unrelated idle sockets can continue only under fresh authority. Engine disconnect fences all app sockets. App in-flight cap is one, further bounded by registration/controller caps. Cancel, timeout and socket loss detach local correlation without replay. No timer is scheduled for late messages; expiry is checked on meaningful events, so clients enforce their own deadline even when no terminal event is possible. An app whose read expired unanswered is told at the registration's next message, which can be its own next request; if the owner is evicted first, that app is closed instead, as for any lost work. Its attachment stays marked until the notice is sent. An asynchronous owner may settle notices late: they never hold up another app, and a newer reply to the same app may overtake one.

An expired read costs two app attachment writes, one engine attachment write, one engine frame, one error frame and two authority checks, with no SQL. An app has one uncancelled read in flight, and one controller at most eight reads including cancelled ones, so repeating 1 ms reads retains nothing beyond those caps. At most four of the 64 unsettled authority calls belong to one connection, and a connection that needs a fifth is closed. An app whose owner settles neither its dispatch nor its notice calls promptly is therefore closed on its third expired read. The cap does not cover reconnects: calls of a closed connection count against the 64 until the owner settles them, so one controller with fresh leases can still fill the shard. Bounded adapter waits and admission limits must cover that. The cap is not shared per controller, because one of its apps could then get another one closed. There is no request rate limit here: such an app can still spend that fixed work, and one of the leg's 2^32 - 1 tickets, on every read it sends. The engine peers answer in order, so a stalled reply can also delay other apps until it completes or its five-second bound ends the leg. Ingress must bound message rates before activation. Engine operations must obey bounded forwarded deadlines and cancellation by detachment; no long-lived background work.

An app attachment additionally pins the exact engine lease alias (at most 96
ASCII bytes, plus 17 bytes of JSON key and framing). Legacy app attachments
without that field fail closed on recovery; no alias is inferred from the
current engine. A late close/error for an old native socket cannot retire its
replacement, even when route, instance and generation match. On a valid
capability dispatch, the checked encoder produces only a bounded canonical
ASCII string; a native send exception is therefore ambiguous transport
delivery, never a client-format error or grounds to retry. A successful
return only submits bytes; if the engine is no longer open immediately after
it, retire without replay or claiming delivery. A non-open native engine at
authorized admission/release also retires that exact leg. Every relay close,
for either leg and any reason, first clears that exact socket's
runtime attachment, then detaches bound pending reads and apps, then closes.
[`getWebSockets`](https://developers.cloudflare.com/durable-objects/api/state/#getwebsockets)
can still return a socket after `close()` while its peer withholds the Close
reply, so listing is not evidence of a live leg. Admission counts a listed
socket only if this owner adopted it, it is open, its attachment is unexpired
and it matches current authority (an app also the exact engine lease); any
other is retired again, not just skipped. Recovery likewise refuses a non-open
app. A retired peer can therefore hold a transport open, but not an engine
place, an app slot or a fresh lease. This owner cannot
force such a transport to end, and sets no bound on how many accumulate: each
needs its own verified, burned lease, but a peer that withholds Close across
many leases adds one listed socket per lease. Every inventory, recovery and
invalidation of that registration and role is linear in them, and all
registrations of a tenant share the platform limit of
[32,768 sockets per Durable Object](https://developers.cloudflare.com/durable-objects/api/state/#acceptwebsocket).
Before activation, the trusted lease issuer or ingress must bound unfinished
closes per registration (by rate-limiting fresh leases or ending the transport
within a fixed time after Close), and the hosted lifetime of an unanswered
Close must be measured. An app has no durable retirement: if both
its attachment clear and its close fail to take effect and the owner is then
evicted, a still-open app with a current grant can be recovered.
An app response send failure is app-local. No new SQL on the successful path;
only ready-state, grant and lease checks, over at most 16 listed live apps at an
app admission. Closing a leg costs one attachment write. While that socket
stays listed, each later pass costs one attachment read when warm, a few on
cold recovery, and one close retry, with no further write unless the clear itself keeps failing. If runtime retirement metadata
cannot be written, or recovery finds multiple valid incumbent sockets, the
same owner persists one typed retirement marker in
the bounded use set for the exact spent engine lease. This is one conditional
row update on failure, never a refund or grant revision. Its 17 encoded bytes
are outside the lease grammar and it survives unchanged engine projections.
A strictly newer engine lease removes it, and stale old callbacks cannot
write it. Storage failure faults the live owner and still closes the leg; if
both independent retirement fences and actual transport closure are lost,
successful durable retirement cannot be inferred after eviction. The listed
failure paths are fault injections, not evidence that supported Cloudflare
runtime state and SQLite jointly fail atomically or that any single native
operation guarantees recovery across their joint loss. Such uncertainty must
remain an activation blocker. No heartbeat can
prove absence or guarantee immediate detection of a silent half-open peer.
The repository release preflight rejects `cloud-backend` while it remains
`planned`; the native fixture is not an installed Worker or a production
restore gate. Before wiring a production caller, require an enforceable
restore/ingress fence (or qualify that at least one checked retirement fence
persists before recovery for the supported runtime failure envelope).

```sh
node --test --test-forbid-only cloud/backend/remote-browse-wss/{relay,authority,tenant}.test.mjs
```

Synthetic counters cover idle no-I/O, simulated evictions and reconnects, per-read authority/dispatch/release, attachment work, no storage, and no duplicate authority or sends for stale replies. Attachment serialization is runtime metadata, not an asserted billed database operation. No dollar savings are claimed without a representative workload and measured pricing inputs.

UTF-8 sizing reuses one bounded 68 KiB scratch buffer per module instance and
clears written bytes synchronously; no per-frame byte buffer is retained or
returned. On local ARM64 Node 26.15.1, an isolated warm microbenchmark (median of
five timed batches after two warmup batches) measured allocating `encode()` vs
scrubbed `encodeInto()` at 297 vs 62 ns for small ASCII, 807 vs 143 ns for small
mixed Unicode, 1,518 vs 706 ns near 8 KiB, and 19,432 vs 3,346 ns at 68 KiB.
This measures sizing only, not the Worker runtime, whole protocol or billing.
