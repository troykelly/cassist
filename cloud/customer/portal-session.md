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
to debit rolls back the insert. The clock is sampled again after the write lock,
before each timed write and before the commit. `skewMs` is only the allowed
disagreement between the request clock and the database clock, so it stays small
and is not raised for slow storage. Slow steps are limited by the request deadline
and the sign-in expiry. A late, expired, aborted or backwards sample rolls back.
A lateness that shows only after the commit keeps the slot spent, and no cookie
is sent. Nobody has that session, so the HTTP adapter
then takes its rights away by its own digest, once, independent of the request
deadline. It waits at most one second for a storage that answers later. A storage that
blocks, as SQLite does while another connection holds the lock, is limited only by its
own busy timeout. The slot stays spent. An answer that carries
the cookie is never followed by this, and this never by the cookie.

If that also fails, or if the answer with the cookie is lost on its way, the session
stays live without a browser. The rule of one live session for each browser binding
then refuses further sign-ins from that browser until it ends: at most the session
lifetime, 24 hours. Another browser or a private window is not affected. The portal
cannot tell a lost cookie from one still on its way, so it does not hand out a new
binding by itself.

The recovery claim is one storage batch, so the time cannot be read again inside it.
Its wait is limited by the arrival window of the replay claim, the request deadline and
the expiry. A database clock that runs ahead by up to that window is therefore accepted
there, as in an ordinary claim. The issue that follows accepts `skewMs` only. A database
clock behind by more than `skewMs` is refused in both. Provider denial, invalid token, missing or
uncertain burn, and conditional insert rejection add no session state and do
not spend a slot. A write may have committed when acknowledgment is uncertain;
that session still consumes its slot. Never retry or recover an identifier from
the row. The HTTP composition passes the private witness through `issueSession`
and emits a cookie only after definite commit and fresh clocks. It persists no
provider code, token or raw cookie. It stores the matching opaque subject and
browser digest until exact logout clears them or the clean-up deletes the row.
Each new sign-in deletes up to four sessions that are over and whose sign-in can no
longer be repeated, in its own transaction. **No session row stays longer than a day after
its session has ended**, also if nobody signs in any more: the storage's one alarm
deletes all that are over (`eraseExpired`, `sessionEraser`). It is set by the first
session only, for 20 hours after that one's end, so a second try still comes in time.
When it fires it is set for the next one, if there is any, and otherwise rests. So it does
not poll: it wakes the object once a day at most, only while there are sessions, and costs
one written row each time, and one for the latest time. No sign-in pays for it except the
first. The object's `alarm()` must wait for `fired()`. If deleting fails, the next try comes
in an hour, and so on until it works. If setting the alarm fails, Cloudflare tries a few
times itself. Only if it gives up there, the rows wait for the next sign-in, which sets a
new alarm. An alarm that was set while the clock was ahead is set again. All this is made
for sessions of a day. An object without `alarm()` does not start. Cloudflare's own copies for recovery reach
back 30 days, and these are not deleted by it. The scope tuple is pinned separately; it does not link accounts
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

## On Cloudflare

[`portal-storage.mjs`](portal-storage.mjs) lets this code and [billing](billing.md) use
the SQLite of a Durable Object. The [exercise](portal-storage.exercise.mjs) runs both in
Cloudflare's local runtime: sign-in with the real replay claim, two claims at once,
roll back after a failed write, clean-up, sign-out and paid access. The portal's HTTP
handler must run inside the same object as this storage, so that a session and its
revocation cannot overtake each other. The replay claim's size limit is that of the whole
object, billing included (`objectBytes`), and is checked before anything is written.

A green local run does not prove: how long Cloudflare's storage takes, how its clocks
behave, what happens when the object moves or is removed from memory in the middle of a
request, what is billed, or that a real browser keeps the cookies. The limit of issue
slots, restore and a deployment are still open.

### Which guarantee comes from where

| Guarantee | Comes from |
| --- | --- |
| Nothing else happens inside a transaction; all of it is stored or none | `transactionSync`: it runs without a pause, and the object has the only connection to its database. There is no lock to wait for |
| No cookie leaves for a session that was not stored | Cloudflare holds the answer back until the writes before it are stored |
| A slow answer of Identity is noticed | The Worker's clock moves on when an answer from outside arrives. So the check after it is real |
| Lateness inside the transaction | Not noticed and not needed: nobody waits there, and Identity has been asked before |
| A session ends on time | One clock writes the expiry and judges it: the database's, through `databaseClock` |

The Worker's clock stands still while code runs, and `performance.now()` gives the same
value. So on Cloudflare the repeated samples inside a transaction prove nothing, and the
elapsed clock is no second witness. They keep their use only where the clock runs.

The database is different: in the public source of the runtime, SQLite reads the running
clock of the machine. The statements compare that clock with the Worker's sample and
allow `skewMs`. If more than about 10 ms of work pass after the last answer from
outside, a valid sign-in would be refused again, and a new sample would not help. It
fails safely. So on Cloudflare the owner reads the time from the same database, for
writing and for judging (`databaseClock`). `skewMs` then covers only the moment between
that reading and the statement.

What one clock no longer notices: that it is wrong. If the machine's clock is five
minutes slow, sessions last five minutes longer, and nothing here can tell. Identity's
token carries its own times, which the sign-in checks. A clock that steps back is
noticed: the owner refuses until the clock has caught up, or for 30 seconds if it is far
behind, which is twice the longest request. A request from before the step cannot end in
a session.

What was over stays over. The latest time is kept in a row that each sign-in writes
anyway, so that a new owner knows it, too. When the owner begins again after a step back
it deletes the sessions that were over at that time, and those that would last longer
than any may, in case the clock had been ahead by mistake. It also counts the step. The
count is read back from the table, so a commit whose answer was lost counts twice and
nothing worse. The count is part of the seal of the login cookie (`transactionEpoch`), so a cookie from
before the step is refused, even if its replay marker is gone. Both the ordinary and the
recovery cookie must be sealed with it. Whoever was just signing in starts again, and so
does whoever had signed in just before the step: a new session of full length looks as if
it lasted too long. Two limits: an owner knows only the times that it has seen, and a new
one only that of the last sign-in or clean-up. So a session that ended after that, with no
page view in between, could live again for as long as the step. And if the clock runs
ahead by mistake, sessions made before may end too early.

Billing uses one clock already: it never asks the database for the time.

Staging must show, before `skewMs` is final:

1. whether the database clock moves inside one transaction while the Worker's stands still;
2. the difference between the two directly after an answer from outside, and after work;
3. how long one sign-in transaction takes on the database clock, as the largest of many;
4. whether the database clock ever steps back, above all when Cloudflare moves the object
   to another machine;
5. sign-ins under load with none refused for its time;
6. that the alarm of the deployed object fires and deletes;
7. overlapping requests that see different times, an object removed from memory between
   saving a session and revoking it, and a customer who closes the connection.

## Bounds, costs and launch gates

Reserve at most 1,024 issue slots per virgin synthetic profile. The counter is
not replenished by logout, expiry or deletion. Even without clean-up,
retained session rows cannot exceed that allocation. The successful path costs
one conditional insert and one singleton decrement in one immediate SQLite
transaction; a rejected insert does not mutate the counter. The plan uses
singleton and exact burn lookups plus a covering `(browser,expires_at)` range.
The browser guard needs at most one qualifying entry: the range starts after
expired history, `EXISTS` stops at the first live row, and revoked rows are not
in this partial index. Uniqueness conflicts use keyed lookups rather than a
history scan. The fixture checks the actual insert plan with retained expired
and revoked rows. This bounds candidate examination, not SQLite page reads or
virtual machine steps. The clean-up selects at most four due rows by a covering
`(purge_at,digest)` range, then deletes by key. It keeps a row until both the replay
retirement time and the session expiry have passed. One index less than before: the
one by expiry only served the separate scrub.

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
