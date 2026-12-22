# Offline native Durable Object qualification

Developer/CI fixtures only. No public Worker or production entrypoint, no
user credentials, account, Stripe, remote bindings, Cloudflare API, deployment,
terms acceptance, installed wrapper or telemetry. The synthetic proof tokens
and the allocation/revocation test endpoints do not implement real identity.

## Private capabilities socket trace

The existing workerd run opens a real loopback outbound engine socket per test
registration. A Node peer uses the [production private capabilities codec and
client adapter](../remote-browse-wss/engine-wire.mjs) with synthetic binding and
limits. It is not a Rust engine, actual issuer, production ingress, or provider.
The app and the engine use distinct protocols and grants. The test verifies the
unchanged app projection, natural hibernation and wake with the same engine
socket, native revocation, explicit replacement with fresh grants, and refusal of
a stale engine-leg result after replacement.

The run requires no app or engine application frames or observations during the
existing 13-second idle interval. It requires a new runtime instance with exactly
the app and engine handler events for its first round trip, followed by one
explicit observation, with two keyed authority SELECTs and no writes. Warm and
post-rebind reads require no SQL; a fresh pair of upgrades burns two grants. The
trace reports application payload bytes in each direction and the native SQL
counts. It does not count WebSocket/TLS framing, platform heartbeat internals,
attachment persistence billing, or cost in a hosted tenant. The Node peer and
workerd fixture are disposed by the existing child/scratch cleanup.
Handler and SQL counters are instance-local; this is observed peer silence and
first-wake work, not continuous metering across discarded instances.

The mandatory hosted step additionally runs the exact ignored Rust engine test
from the same job's locked `cassist-engine` libtest artifact. The Rust client
does its own TLS and WebSocket handshakes, using a fresh synthetic CA and
leaf and the existing codec. A fixed loopback TLS shim forwards plaintext
WebSocket bytes to a separate synthetic owner in the same workerd process.
The hosted test requires the actual engine limits, read projection, zero hot
SQL, 13 seconds with no app frames or forwarded socket bytes, natural cold
wake on the very same socket (two keyed reads, no writes), and owner revocation
and teardown. The count-only Rust trace reports app payload bytes and both
directions of plaintext WebSocket bytes, not TCP/TLS records or billing.
No test executable or private fixture material crosses jobs or is uploaded.

## Withheld Close replies

Two further synthetic owners each hold a raw loopback engine and app peer that
receive Close 1008 and never answer. After the relay closes them, pinned
workerd still returns both from `getWebSockets()` as `CLOSING` (2), with cleared
attachments. In one owner a verified replacement closes the legs and the fresh
engine and app connect at once. In the other an oversized engine frame closes
them, the owner is naturally evicted with the unanswered sockets still listed
(a changed constructor identity is required), and the replacement upgrade is
the first event. In both, the first use of each fresh lease is admitted beside
the listed old socket, late frames and transport loss on the old sockets leave
the replacement working, and the old sockets then leave the list. The idle runs
inside the existing alarm wait.

This proves listing, attachment clearing, admission and recovery for a withheld
reply on this local runtime. It does not prove how long the hosted platform
keeps such a socket, a peer that also stops reading, or attachment, close or
storage failures; those are injected only in the headless suites.

## Expired reads on a shared leg

Another synthetic owner holds one engine and two apps. The Node engine peer is
paused past a 50 ms read of the first app, so it drops that read. The second
app's next read must succeed on the same engine socket, and that event must
bring the first app exactly one `deadline_exceeded`. This repeats three times
warm with no SQL, then once as the first events after natural hibernation with
the usual two keyed reads. The mandatory hosted step does the same with the
Rust peer: the TLS shim forwards one byte of the read, waits 100 ms, then
forwards the rest, because that peer times a read from its first byte.

## SQL-authoritative settlement trace

The local settlement fixture uses the index's separate virgin schema and
never calls `getAlarm()`. A serialized owner phase starts at most one native
alarm operation inside `transactionSync` and waits for both its promise and
`storage.sync()` outside the callback. Only then can the test invoke an exact
synthetic delete. It does not retain that lane across provider I/O. Definitive
receipts are created internally for claimed handles, rechecked against the
current test owner grant, and grouped into one refund transaction. Request
input cannot supply a handle or receipt.

Independent probes exercise an actual one-shot wake, native synchronous
rollback with no provider dispatch, and an injected ambiguous result after
settlement. The latter is a synthetic lost-result fault, not an actual workerd
commit or disk failure. It poisons the test lane until a different trusted
test grant reconciles the head from SQL. It also checks that a stale completion
cannot refund and a later exact retry can. None of this qualifies production
owner recovery or provider quiescence.

For the matched cost trace each case starts in its own virgin owner, reserves
and publishes the same deterministic expiry offsets, advances only the logical
cleanup clock, and runs the same number of definitive synthetic deletes. For
eight items the same total work is split into eight one-item claim/refund pairs,
or one bounded claim and one grouped refund. Each phase waits for durability,
including equal-expiry publication which needs no alarm write. Excludes schema
setup, actual clock delivery, terminal no-work events, verification probes and
provider operations. Cursor totals come from drained native statements:

| Trace | SQL statements / rows read / rows written | Alarm sets / deletes | Sync waits |
| --- | ---: | ---: | ---: |
| One item, either policy | 17 / 27 / 11 | 2 / 1 | 4 |
| Eight items, one claim and refund per item | 136 / 237 / 88 | 23 / 1 | 32 |
| Eight items, bounded batch | 101 / 160 / 81 | 9 / 1 | 18 |

In the eight-item comparison both foreground traces cost 64 / 80 / 56 and
eight alarm sets. A native authoritative reservation costs 5 / 6 / 5 in these
scenarios, vs 4 / 2 / 5 reported below for the earlier pending-wake probe. The
authoritative reservation always replaces the SQL-derived head, even if it
does not move earlier. A truthful pending-wake port can coalesce ascending
reservations; native `getAlarm()` does not supply that witness. These are not
equivalent comparators, and the earlier phase sum below is not a contiguous
first-success trace. These counts do not estimate billing or deployed wake rates.

The mandatory Linux x64 `Scaffold/check` step acquires the two exact public npm
archives for workerd over HTTPS, validates SHA-512 integrity before reading any
member, and extracts only the native `bin/workerd` and official `workerd.capnp`
schema. The same invocation also stages the three pinned [portal test
archives](../../customer/README.md#dependency-boundary) and reuses that one
verified runtime and schema for the separate, offline portal fixture.
`pin.mjs` records the shared version `1.20261201.1` and the reviewed archive
integrities for both Linux architectures. No package manager, postinstall,
registry/proxy fallback, version negotiation or cached host executable. The
runner uses a private temporary directory and a scrubbed environment; the
fixture listens on two random loopback ports and directs all global outbound calls
to a denying Worker. Only fixture sources and the original explicit Cassist
module closure are copied, not local configuration. CI must fail if any step
or the native evidence is unavailable. Linux ARM64 qualification uses the same
pins, with local evidence recorded separately; this is not a hosted ARM64 job.

## Run

From the repository root with Node 26 on Linux, explicitly acquire the pinned
public tools and execute the native fixture:

```sh
node cloud/backend/native-do/acquire.mjs
```

For an already provenance- and integrity-verified native binary and matching
schema, run the offline phase directly with absolute paths (never a shim, PATH
fallback, or arbitrary system workerd installation):

```sh
node cloud/backend/native-do/run.mjs /absolute/verified/workerd /absolute/verified/workerd.capnp
```

The latter checks exact binary and schema SHA-256 hashes, ELF architecture
and runtime date. Archive verification in the
first command is mandatory in hosted CI. Neither tool or artifact is included
in release payloads or retained for reuse/distribution by this test.

## Provenance and rights

The pinned packages are `workerd` (schema only),
`@cloudflare/workerd-linux-64` and `@cloudflare/workerd-linux-arm64`. Official
[npm wrapper metadata](https://registry.npmjs.org/workerd/1.20261201.1),
[x64 metadata](https://registry.npmjs.org/@cloudflare%2Fworkerd-linux-64/1.20261201.1)
and [ARM64 metadata](https://registry.npmjs.org/@cloudflare%2Fworkerd-linux-arm64/1.20261201.1)
declare Apache-2.0 and upstream source revision
`d37a9a309131fec5c6c3a6ea6db15fe42904cd6a`; see the exact upstream
[LICENSE](https://github.com/cloudflare/workerd/blob/d37a9a309131fec5c6c3a6ea6db15fe42904cd6a/LICENSE).
The wrapper declares a postinstall hook: the test never executes it. A reviewed
metadata pin and a matching archive are not a verified SLSA attestation or a
license audit of every embedded native dependency. This qualification uses
upstream artifacts only as ephemeral developer tools and grants no rights to
redistribute the executable/schema or include them in a product, release,
binary cache, or uploaded fixture artifact.

## Evidence and limits

The fixture exercises real workerd SQL cursors and indexed changes, real alarm
transaction rollback on replace/cancel, and an actual SQLite-backed relay
using two native engine/app socket pairs. Real opaque lease proofs travel only
in the Authorization header. The fixture checks cross-scope and cross-role
denial without a burn, replay denial, one write per engine lease, and native
recovery after the credential cutoff but before the grant expires. It checks
capabilities forwarding/release, zero SQL when warm, exactly the needed
keyed authority reads after natural hibernation, and a native alarm as the
first wake with one parent entitlement update and no child writes. Both app
sockets receive close 1008 and both engine sockets stay open. An exact replay
writes nothing. It fails if the constructor identity does not change after
idle. No forced eviction, `workerd:unsafe`, standard WebSocket `accept`, or
sleep-as-proof. The deliberate 13 s idle and 17 s fixture alarm are test-only;
no periodic wake is added to production. Native `transactionSync` must have a
synchronous callback; await commit settlement outside it. The SQL fixture
proves rollback of both native operations; it does not implement the production
scheduled-expiry pending-mirror adapter or prove arbitrary crash behavior.

Statements, cursor `rowsRead`/`rowsWritten` (including locally observed index
maintenance), native socket events and alarm consumption are local evidence,
not provider invoice measurements. No guarantee of cloud scheduler lag,
retry delivery, platform restore fencing, real issuer/private engine codec,
cloud output-gate reliability, aggregate load, deployment or feature support.

### Paired app ingress and same-owner qualification

One separate HTTP/1 loopback listener installs the existing private app
admission composition with a fixed configured app origin and an explicitly
bound namespace/name. Origin matching is a structural check, not identity or
routing. The owner uses one fixed registration and app role; no request query,
header or proof selects them. The other listener cannot directly upgrade this
registration's app leg. The app listener uses the original native Request for
the bound owner call and substitutes HTTPS only in the structural check because
this local test does not implement TLS. Its four-attempt, two-in-flight isolate
fixture cap is not a production distributed grant. Exhausting it rejects an
otherwise structurally valid request before the owner fetch.

The raw app test client verifies the 101 nonce response, subprotocol and absence
of negotiated extensions. Alias, query, duplicate Authorization and offered
compression cases never dispatch to the owner; wrong scope/role dispatch once
without a lease burn; canonical successful admission dispatches once and burns
once (native cursor reports two rows read, one written). The owner then serves the existing capability round trips on that same
socket through natural hibernation and paid revocation. This connects the
previous isolated admission/visibility and native owner tests without requiring
an additional dispatch DO, dependency, public router or identity issuer. The
second registration and engine legs retain their existing synthetic test
protocol and fixture-installed leases. No real paid/off-network eligibility,
peer attestation, transport-bound admission or production routing is qualified.

### Artwork lifecycle

The local runner exercises the actual `ArtworkIndex` on separate virgin
scheduled and legacy SQLite owners. Fixture time can advance to logical expiry
while the corresponding native wake is still in the real-clock future. The
fixture uses a synthetic exact-deletion receipt, not R2 or production authority.
It injects a synchronous failure after the index's native rearm and verifies
rollback of both retirement and the wake; rejecting a thenable **inside** the
native sync callback also rolls back its preceding SQL write. Pending state is
read before each scheduled mutating phase, never awaited in the callback;
native alarm operations are initiated within the synchronous transaction and
settled, with a native storage sync, before the next phase. Warm lookup uses
no alarm call. These are fixture restrictions, not a shipping adapter.

Pinned local ARM64 observations for one descriptor (statement count, native
cursor rows read, native cursor rows written; excludes provision, native alarm
operations, verification reads and injected failures):

| Phase | Scheduled | Legacy |
| --- | ---: | ---: |
| Reserve | 4 / 2 / 5 | 4 / 2 / 4 |
| Equal-expiry publish | 3 / 4 / 2 | 3 / 4 / 2 |
| Typed warm lookup | 1 / 2 / 0 | 1 / 2 / 0 |
| Claim or page + retire | 5 / 10 / 2 | 4 / 4 / 1 |
| Exact refund | 4 / 7 / 2 | 2 / 3 / 2 |
| First retry claim | 5 / 9 / 2 | — |
| Quarantine | 5 / 10 / 1 | — |
| Shorten publish | 3 / 4 / 4 | — |
| Invalidate | 2 / 5 / 1 | — |

The clean claim/retire comparison excludes retry and warm: **16 / 23 / 11**
scheduled versus **13 / 13 / 9** legacy. The measured scheduled phases also
call four native pending reads, two sets, one delete and three sync waits;
fixture-only verification reads are additional and excluded. Legacy has no
durable wake or retry and would require an external wake coordinator; it is
not an equivalent lifecycle cost alternative.
These are cursor counts, not statement counts mislabeled as rows and not
cloud-billable projections. The runner verifies both covering active searches
and the covering retry head on the current indexes; it does not establish a
density distribution or compare a modified schema.

A separate real alarm test waits until the handler starts, observes consumed
`null`, then sets a newer wake via concurrent ingress while the handler is
held outside the storage phase. The handler sees that wake and its completion
does not clear it. Two more isolated owners compare failure without a rearm
and failure after concurrent ingress re-arms during the active handler. In the
control, an ordinary request between callbacks sees the **old due timestamp**,
but both the original and actual retry handlers see null on entry. In the
combined case, ingress initially sees null; it sets a newer wake, the first
handler observes it and intentionally throws, and the next delivery is labeled
fresh by native alarm metadata, not an automatic retry of the old event. The
local fixture waits for observed states within a bound and checks the delivery
metadata rather than assuming retry time from elapsed wall-clock time.

Do **not** use [native `getAlarm`](https://developers.cloudflare.com/durable-objects/api/alarms/)
as proof of a truly pending, unconsumed wake: an old timestamp can describe a
failed delivery, and replacing it can replace the pending retry rather than
add a second wake. These observations are pinned local workerd evidence only;
they do not qualify the dispatch gap, ambiguous commit, or production behavior.
The fixture does not activate native overdue coalescing, install a cache
binding, or qualify a production owner/restore fence.
