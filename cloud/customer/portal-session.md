# Private local portal session proof

This qualifies a **local SQLite** session boundary, not a hosted authority,
provider-session check, tenant grant, logout route or deployment. It requires
explicit local qualification and a virgin, separately provisioned schema. The
caller supplies a fixed private environment, approved relying-party group,
issuer, client, exact callback and independently fenced epoch. Do not change
these based on a request, or reopen a used grant on restore or uncertain time.
See the [identity contract](../../docs/identity-contract.md) and the existing
[replay qualification](login-replay.md).

## Proof and ownership

Use the same authoritative SQLite database for replay and sessions. The trusted
installer fixes the verifier factory at authority construction. Only that
installer calls `bindCompletion` with its private request context and staging
ports. The resulting single-use callback takes only a target and browser
binding; neither HTTP request data nor callback results can select or supply
the verifier, replay port or identity. The factory creates the request-local
ports using the same fixed OIDC client and private replay primary. The adapter
wraps the sealed transaction's replay claim and captures the exact
immutable `(retireAt, tag)` only after definite acknowledgment. It must invoke
the trusted OIDC verifier with that exact wrapped claim. A replay burn alone is
not identity proof. Only the verified identity returned by that invocation,
with the approved installer scope, can produce an opaque module-private witness.
The witness is not a serializable receipt; the originating authority alone can
issue from it, with the same context and browser. It is consumed before any
await, even on invalid credentials, expiry or a storage fault. This is a
trusted composition boundary, not isolation from code with installer or direct
SQLite access.

The final transaction checks the pinned profile, finite issuance capacity,
exact replay burn, absolute deadline on the SQLite clock, and absence of a
live session for this browser binding. An immutable unique completion key
prevents a second issuance even with a different bearer or after logout.
Only a definite insert debits a durable slot in the same transaction; failure
to debit rolls back the insert. Provider denial, invalid token, missing or
uncertain burn, and conditional insert rejection add no session state and do
not spend a slot. A write may have committed when acknowledgment is uncertain;
that session still consumes its slot. Never retry or recover an identifier from
the row. The HTTP composition passes the private witness through `issueSession`
and emits a cookie only after definite commit and fresh clocks. It persists no
provider code, token or raw cookie. It stores the matching opaque subject and
browser digest until exact logout or explicit expiry scrub clears them, or an
explicit prune deletes the due row. Expiry only denies use; it does not erase data, and an idle
database can retain expired rows indefinitely. The scope tuple is pinned separately; it does not link accounts
across RP groups, issuers or environments or infer a tenant or role.

An independently random 32-byte bearer and browser binding are checked by
canonical representation; store their purpose-separated SHA-256 digests, not
their raw values. `localStatusOutcome` reports `current`, `invalid` or
`unavailable`. `localLogoutOutcome` reports `revoked`, `invalid` or
`unavailable`. These are private observation outcomes without identifiers or
timestamps. Invalid means a malformed presented pair under a healthy request
clock, a definitively missing or cleared exact pair, or an expiry at or before
the conservative lower clock bound. Clock, profile, storage, deadline or
acknowledgment uncertainty is unavailable; expiry inside the uncertainty band
is not grounds to declare a pair stale. Current requires a fresh conservative
upper-bound check, and does not establish provider liveness, paid status or API
authorization. The original boolean methods are true only for current or
confirmed local revocation, respectively.

Status uses one statement with a pinned singleton gate and exact keyed
observation, no cache, refresh, touch or sliding expiry. Explicit logout makes
the same gated observation under an immediate transaction, then conditionally
updates at most one exact primary-active row. It clears the subject and
browser digest even if conservative status would have denied use near expiry,
but never updates another session by browser binding alone. Missing gate or
ambiguous update evidence is not an invalid pair. The extra keyed observation
on explicit logout separates invalid from unavailable; no extra work is added
to issuance or background paths. The digest and completion witness remain
until safe retirement. Repeated logout mutates nothing. An uncertain or late
commit may still have revoked the row; there is no automatic retry. None of
these outcomes authorize cookie clearing, which has independent response-order
and recovery requirements. Neither operation sets, clears or renews a cookie. Actual browser and
logout integration remain inactive: independent first starts may mint separate
bindings, a stale delivered cookie can overwrite a newer cookie, and the
current five-minute browser binding is shorter than the maximum session TTL.
The browser binding is not authorization. Do not claim cross-response order or
provider logout. Remote logout additionally needs an exact independently
verified link to affected tenant grants and an owner commit/fence barrier.

## Bounds, costs and launch gates

Reserve at most 1,024 issue slots per virgin synthetic profile. The counter is
not replenished by logout, expiry or deletion. Even if pruning never runs,
retained session rows cannot exceed that allocation. The successful path costs
one conditional insert and one singleton decrement in one immediate SQLite
transaction; a rejected insert does not mutate the counter. The plan uses
singleton and exact burn lookups plus a covering `(browser,expires_at)` range.
The browser guard needs at most one qualifying entry: the range starts after
expired history, `EXISTS` stops at the first live row, and revoked rows are not
in this partial index. Uniqueness conflicts use keyed lookups rather than a
history scan. The fixture checks the actual insert plan with retained expired
and revoked rows. This bounds candidate examination, not SQLite page reads or
virtual machine steps. Explicit `scrubExpired` selects at most four active
expired rows through a partial covering `(expires_at,digest)` index and clears
their subject and browser fields; it preserves the completion witness. An
explicit owner prune selects at most four due rows by a covering
`(purge_at,digest)` range, then deletes by key. It retains completed rows until
both the replay retirement time and session expiry have passed. SQL reads and
writes here describe local statement behavior, not hosted billable row meters;
index mutations and physical page retention are separate. Scrub updates at
most four rows and removes their active index entries; repeated scrub does not
mutate already scrubbed rows. A bound on rows is
not a bound on SQLite allocated file bytes. An eventual qualified adapter can
call bounded scrub and prune after an admitted event with separately reserved
capacity; that cannot guarantee erasure in inactivity. No timers, periodic cleanup, idle
queries, tenant RPC, account API or new network calls.

The trusted epoch/clock must not roll back across restore, suspension or
replacement. The SQLite primary time must agree with the external qualified
clock at statement admission. A passed time check is not cancellation or proof
that an uncertain operation did not commit. Keep reserve, retention and
emergency shutdown independent; the local proof is not a production budget.
Before activation, qualify installer capability ownership and ingress, exact
Identity registration, a hosted primary/cancellation/settling and restore
fence, a proven retention deadline and physical erasure policy including idle
storage, SQLite pages and backups, operation reservations, browser behavior,
and provider/tenant revocation. No hosted D1/DO claims are made by this fixture.

Run the fast offline `node --test --test-forbid-only cloud/customer/portal-session.test.mjs`.
The pinned [Node exercise](portal-composition.test.mjs) additionally composes
actual HTTP, OIDC, sealed transaction and SQLite replay/session SQL with
synthetic issuer and no network. The local fixture does not change workerd
modules, third-party dependency closure, software licence or release assets.
