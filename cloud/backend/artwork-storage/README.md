# Private sealed artwork storage

This is a headless storage slice for the [protected remote-browse design](../../../docs/remote-browse.md#storage-and-cost-gates). It composes the [SQLite owner index](../artwork-index/README.md), WebCrypto and trusted injected ports. Only synthetic ports were exercised. No Cloudflare bindings, bucket, route, credentials, real key custody, entitlement, engine proofs, media validation, remote client output or deployment is supplied. **Do not expose it as a Worker entry point**. The [existing gate](../remote-browse/README.md) is unchanged.

## Contracts

Use a single adapter instance per tenant/environment owner. The private authority binder supplies namespace, key generation, exact keyed index, current cache epoch and deadline. `fence(binding, action)` invokes `action` synchronously with the current owner clock and earliest applicable deadline only while those identities, route and live authority match. A later callback does nothing. Fence decisions are not authorization tokens. The external composition must recheck trusted proof, paid entitlement, quota, engine visibility, registration, rights, route, membership, session and scope, and must stop on invalidation. The adapter also rejects backwards samples within each operation. A headless fixture cannot qualify cross-object fences or recovery from clock rollback across invocations.

- **Typed lookup:** `confirmedAbsent` means the exact `(current generation, keyed index)` row is absent after the owner check; fill still requires an exact reserve CAS. A reserved, retiring, expired, malformed or old-generation request yields `blocked`, not a fill. Storage fault or denied fence is `unavailable`. A missing or invalid object on a hit is also unavailable, never a fallback refill. Legacy index `lookup` remains a hint; do not feed its null directly into the gate.
- **Cold stage:** a trusted gate preparation supplies validated private plaintext and a signed descriptor, and the trusted verifier checks that descriptor against full scope. Copy the source, verify SHA-256, reserve maximum exact ciphertext/body charges under current authority, then encrypt. Invoke at most one conditional-create PUT at an immutable private namespace/epoch/attempt path; no replacement or retry on that key. Only a trusted `committed` acknowledgement plus a fresh synchronous fence can publish the descriptor. The descriptor expiry must not exceed the reservation, 15 minutes from creation, or earliest current cutoff. Denial after committed PUT retires and deletes the exact attempt. An unknown write leaves all charges, including the fill slot. A proved no-write is the only exception to requiring delete acknowledgement before a refund. Local timeout, an empty read, TTL, inactivity and lifecycle cleanup are not confirmation.
- **Warm read:** the caller supplies fresh decrypt-phase authority and the exact hit; descriptor verification occurs before any object call. One exact private GET; no HEAD/LIST. Verify declared and actual ciphertext length, bounded streamed chunks, envelope version, AEAD and plaintext SHA-256 before a synchronous fenced handoff to the gate. Final handoff rechecks exact current descriptor and deadline. Do not send directly from this callback. Full PNG or catalogue validation and release-phase proof remain mandatory in the gate. Absence/error/corruption, mismatched binding or partial body yields no bytes to the callback and no new PUT.
- **Cleanup:** state 1 (published) implies PUT quiescence; retire only expired, revoked or withdrawn attempts selected by the trusted coordinator. State 2 (retired) may retry deletion with no lookup overhead on the data path. Interpret `definitelyAbsent` as an exact acknowledgement only once provider behavior is qualified and write quiescence was proven. Only then refund exact generation and attempt. A restarted state-0 reservation cannot be deleted/refunded by this adapter. Provider-proof-based recovery, no late write across timeout/crash, exact delete semantics, restart/restore fences, key lifecycle and accounting reconciliation are launch requirements. Missing proof may block both fill slots; this is deliberate fail-closed behavior, not operator recovery guidance. No periodic wake, bucket inventory or polling. The future owner coordinator schedules bounded one-shot work from the index.

The object port exposes `putOnce(path, envelope, {ifAbsent:true,signal}) → committed | provablyNoWrite | unknown`, `getExact(path,{signal}) → {kind:'stream',size,body} | absent | unavailable`, and `deleteExact(path,{signal}) → definitelyAbsent | unknown` (outcome objects carry `kind`). Rejected or interrupted writes are ambiguous. It must enforce per-attempt immutability and no overlapping late provider work beyond admitted limits. Work that arrives after a local wait is abandoned cannot publish. Late GET bodies are cancelled. An in-flight operation has a one-shot wait cap of at most five seconds (cleanup has its own bounded wait); no timer is scheduled while idle. Two foreground slots include pre-reservation crypto/verification; one deletion wait, zero application queue. These bound local waiting/working memory, not provider I/O that ignores cancellation.

## Optional headless scheduled lifecycle

`ArtworkIndex(storage, alarm)` opts into an owner-local lifecycle. The trusted
port has `transactionSync(fn)`, `peekPending()` and `replace(absoluteMsOrNull)`; it
**must** durably commit or roll back the SQLite statements and alarm intent
together. The local test uses an actual SQLite alarm row in the same savepoint.
No Worker `setAlarm` binding or claim about atomic provider alarm semantics is
made. `peekPending()` exposes only a durable **unconsumed** wake. Its exact
delivery consumes that wake in the same serialization order as the SQL/port
transaction, before the handler starts. A duplicate or replay cannot clear a
newer wake, even if its timestamp is the same; completion of an older handler
does not clear or rewrite newer pending intent. A callback's timestamp is not
pending intent. A non-atomic adapter, stale independently writable projection or detached
best-effort alarm write would be incorrect and is not supported. The owner
must prove lifecycle delivery/retry after crash and externally fence the
namespace on restore. The trusted provisioning path runs `initializeLifecycle`
once for a verified virgin, empty owner **instead of** `initialize`; never
infer virgin status from missing SQL or switch live owners between modes. The
scheduled schema uses distinct descriptor/budget names and refuses provisioning
over any existing artwork schema, including the earlier separate work-table prototype.
No constructor/wake DDL or automatic repair of lost lifecycle work. Existing
unscheduled fixtures keep their legacy interface; do not mix scheduled and
legacy handles over the same database.

An enabled storage instance requires `expiry.fence(namespace,keyGeneration,
action)` to synchronously check live ownership (including restore/namespace
fencing) and supply trusted absolute time. This is cleanup authorization, not
viewer rights: retired immutable attempts may require cleanup after viewer
revocation. Invalidation takes the current generation and trusted `now`.
The sole owner installs the earliest committed alarm before any PUT can begin;
published earlier expiry shortens it, and generation invalidation advances it
without scanning descriptors. Equal/later additions don't write the alarm.
Foreground warm reads never touch the work queue or alarm. Trusted no-write
proof can atomically abandon a state-0 reservation; known committed denial
retires into the scheduled queue. Unknown writes still consume all capacity.

The private `expire(signal)` handler claims at most 32 work records and starts
at most eight sequential exact deletions within its five-second wait budget.
It processes three bounded indexed heads (stale active generation, current
active expiry, retired retry), comparing effective deadlines. Every selected
committed object is first retired and its next retry deadline durably armed
before awaiting DELETE; the retry delay starts at six seconds (longer than
the local wait) and doubles to a five-minute cap. Expected unknown/failed
deletions don't throw away this deadline or block other candidates. Runtime
delivery consumes its own alarm; an unexpected failure before a reconciled
claim must be retried or recovered by the qualified alarm runtime, never
acknowledged as progress. A retry of that event does not consume another alarm.
Claim reconciliation can keep an existing unconsumed wake when both it and the
next eligible head are already due at the trusted sample. Only relative ordering
among overdue times is relaxed; a consumed wake, empty queue or future deadline
still reconciles exactly. No scan, added alarm read or changed wait limit.
The synthetic test with three distinct deadlines due in one delivery observes
two versus three claim replacements; equal deadlines or an isolated successful
claim save none. This is a workload-dependent **headless-only** port operation
count, not a native or provider saving. Do not implement `peekPending()` using
native `getAlarm()`; the [offline native regression](../native-do/README.md#artwork-lifecycle)
observes a failed delivery's past timestamp between callbacks, and a newer wake
can replace the old retry. Cancellation, early/duplicate delivery and concurrent
owner mutations are not deletion receipts. Only exact definitely-absent
acknowledgement under a fresh owner fence refunds bytes and object count.
No stale-generation receipt operates on a new attempt. State-0 due/stale
work is removed from the schedulable queue without changing any quota or
descriptor; it is a charged quarantine, not a completed purge. A still-running
writer with definitive quiescence evidence may retire that exact row or prove
no write; a restarted writer cannot assume it. No HEAD, LIST, or PUT retry.

Cost statement model (excludes owner authentication, actual provider metadata
charges and the alarm port's own transaction operations): the descriptor holds
the active eligibility bit and nullable retry fields, eliminating the separate
work row. Reservation adds one active partial index entry, one alarm comparison
and a write only if earlier; equal-expiry publish neither reads a work row nor
rewrites the deadline indexes (verified by SQLite EXPLAIN's write opcodes);
shorter publish changes the descriptor's deadline keys. Invalidation adds one
bounded head query + alarm comparison, not a table rewrite. Each delete claim
reads budget, the three indexed heads (one UNION statement), and exact descriptor,
updates retirement and retry in one descriptor mutation, then checks the heads
to reconcile the alarm. Exact refund removes the descriptor and its index entries,
then reads budget and recomputes the heads only if the removed entry could be earliest.
The all-state covering enumeration index stays: existing bounded `cleanupPage`
and `nextExpiry` retain diagnostic semantics including quarantine/retired rows,
not alarm eligibility. Per successful equal-TTL fill and eventual successful
expiry delete the integrated SQLite fixture observes seven descriptor/budget
mutation statements versus ten in the former separate work-table model (three
million fewer per million such fills); active/retry index transitions remain
necessary. No claim of provider billable row savings; no batching in this change.
A final no-work claim can read budget + heads once, but
does not write/re-arm an unchanged alarm. No empty sweep or idle cadence:
when no schedulable rows remain, the alarm is null even if quarantine remains.
Physical cleanup outage may exceed the strict 15-minute serve deadline;
provider quiescence/restore, retry liveness, actual rows read/written, alarm
and storage billing, accrued purge age and correlated owner density must be
qualified before launch. A charged quarantine is an unresolved launch blocker,
not evidence the data expired physically; report aggregate state only on existing
events, not via periodic reporting or exposed identities.

### Unactivated SQL-authoritative index primitive

An explicit `sql-authoritative` index mode has its own virgin-only physical
schema. Do not adopt, reopen in the alternate mode, or migrate existing owners.
It does not use `peekPending`, native `getAlarm`, or any overdue-write skip.
When a mutation can change the eligible head, it derives the wake from bounded
SQLite indexed heads and replaces it once in that same synchronous transaction.
Equal-expiry publication does not affect the head and issues no alarm operation.
Explicit recovery can reconcile the head without changing descriptor state;
it is an admitted recovery operation, not a periodic scan or warm read.

`claimExpiryBatch` accepts at most 32 examined and eight exact deletes. It
durably advances each selected retry deadline before exposing any handle,
retains all unknown-write charges, and reconciles the next wake once. An
unstarted tail remains due for its bounded retry; claiming is not execution.
`confirmDeletionBatch` accepts at most eight trusted exact definitive-absence
receipts. Only matching retired descriptor deletions count toward the grouped
budget update; duplicates, missing attempts and unretired attempts do not pay
back capacity. Unknown outcomes must not be supplied as receipts.

The existing storage wrapper deliberately rejects this mode. Any future
coordinator must use a trusted serialized owner fence, synchronously couple
SQLite/native alarm operations, await settlement and durability outside the
callback before contacting the object provider, and fail closed on ambiguous
settlement. No native adapter, activation, cost saving or provider qualification
is implied by the primitive.

## Envelope, custody and cost

Version 1 is a byte of version, 12 bytes of unique IV, and AES-256-GCM ciphertext with a 16-byte tag. The canonical associated data binds domain/version, opaque tenant/environment namespace, key generation, cache epoch, attempt, exact scope-keyed index, and all signed descriptor fields. Max 65,536 B plaintext, 65,565 B stored, and 66,589 B charged including the 1 KiB descriptor budget. The 64 MiB owner quota permits at most 1,007 such full charges, also subject to the 1,024 object limit and two reserved fills. No TTL refresh, optimistic refund or server-side plaintext cache. Per-operation staged/decoded buffers are bounded; crypto implementation scratch/provider chunk allocations and worst-case runtime still need measurement.

The custody port must return a nonextractable AES-256-GCM key for the exact bound tenant/environment and verified key generation, independent from the index and descriptor HMAC key material. Its `nextIv(namespace,generation,key)` must allocate a unique 96-bit IV per key across processes, retries, restores and all writers; never recycle an IV on failure. This module checks key parameters and copies the IV but cannot verify provenance or global uniqueness. No generated/default production key or random nonce fallback. Confirm custody, key separation, TTL, provider costs, egress/request rate, aggregate admission and privacy/restore policy before composing this path. Keys, blobs, opaque identities and proof/clock internals do not enter index SQL logs or telemetry.

Run `node --test cloud/backend/artwork-storage/storage.test.mjs cloud/backend/artwork-index/index.test.mjs cloud/backend/remote-browse/protocol.test.mjs`. Actual SQLite and WebCrypto are used locally; synthetic object and authority ports evidence one PUT per completed cold operation, one GET per warm operation, bounded failure/cancellation and exact charged cleanup. Warm performs exact descriptor checks before verification, under GET admission and before handoff (each index check uses one owner-row lookup and one indexed row); no SQL writes. One plaintext SHA-256 and one bounded AEAD operation per accepted stage/read. No HEAD/LIST calls exist. No Cloudflare billing, key-provider, object service, wire latency, performance or rollout claims.

Next, integrate an actual gate phase split: one-use publish preparation after authenticated proof and typed payload validation, bounded stage, then a fresh synchronous exact-attempt finalization before ever challenging release. The gate must supply its own descriptor verifier, pin the record and authority, and accept warm decoded bytes only after decrypt proof. Fresh guarded send cannot be modeled as an RPC returning a reusable permit. Keep the current public capabilities unchanged until all live proofs and lifecycle gates are qualified.
