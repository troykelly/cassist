# Offline native Durable Object qualification

Developer/CI fixtures only. No public Worker or production entrypoint, no
user credentials, account, Stripe, remote bindings, Cloudflare API, deployment,
terms acceptance, installed wrapper or telemetry. The synthetic proof tokens
and the allocation/revocation test endpoints do not implement real identity.

The mandatory Linux x64 `Scaffold/check` step acquires two exact public npm
archives over HTTPS, validates SHA-512 integrity before reading any member, and
extracts only the native `bin/workerd` and official `workerd.capnp` schema.
`pin.mjs` records the shared version `1.20261201.1` and the reviewed archive
integrities for both Linux architectures. No package manager, postinstall,
registry/proxy fallback, version negotiation or cached host executable. The
runner uses a private temporary directory and a scrubbed environment; the
fixture listens on a random loopback port and directs all global outbound calls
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
