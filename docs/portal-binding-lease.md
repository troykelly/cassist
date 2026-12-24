# ADR · Bound customer portal sessions to a browser-binding lease

**Status: not taken up (24 December 2026).** The portal uses only the ordinary
session owner, on one Durable Object. The trial of this lease was removed with its
code, because it had no other user and could not run there. The text stays as a
record of what was considered. It described one future ingress and authority contract.
It adds no runtime, installer, schema migration, keys or activation permission.
The [private recovery candidate](../cloud/customer/README.md#private-ordinary-browser-binding-prerequisite)
is the starting point, not hosted evidence.

## Decision

Use one exclusive raw HTTPS ingress for a leased cohort, disabled by default.
Keep the canonical 43-character random browser binding (`B`). The same primary
SQLite that owns sessions and replay claims owns one immutable lease row keyed
by the existing binary binding digest, pinned to profile and epoch, with an
absolute deadline `L` and purge horizon `P`. Never store raw `B` in that row.
Do not renew or replace a presented binding, infer expiry from missing data, or
silently redirect a failed recovery into a new sign-in. A transaction (`T`) or
session (`S`) for a different binding, mode, profile or epoch never qualifies.
The leased transaction authenticates the exact row identity and `L`; its
request-local, one-use witness carries that correlation to the issuer. Use
versioned leased transactions with no legacy decoder or mode fallback.

| Route or phase | Future contract |
| --- | --- |
| Disabled or wrong ingress | No authority work or cookie effects. Require original exact route, fixed method, HTTPS origin and applicable same-origin/body checks; no effective-edge or legacy fallback. |
| Initial bootstrap | A deliberate, bounded same-origin POST with no leased or legacy B/T/S may allocate one fresh binding through a pre-reserved, finite mint budget and a hard row cap. Emit only B on a clean redirect after definite commit. This creates no session and does not recover detached state. |
| Ordinary start | A deliberate POST with eligible B and no S may stage only T. Require time for the full transaction window before L as specified below; do not shorten T or refresh B. |
| Recovery start | Only a deliberate POST with eligible B and a canonical prior S that the primary proves invalid as that exact pair. Missing or uncertain lease or status does not prove invalidity. Keep original invalid-pair fences and emit only T. |
| Callback and claim | Validate exact B/T and mode, plus prior S in recovery; re-read pinned lease before the replay burn and provider work. The primary burn is conditional on the lease and all original fences. Recheck under the issue lock and at commit and release; only a definite typed issuance receipt can emit S, using its actual stored expiry. No B/T rewrite. |
| Status | With canonical exact B/S, current requires both a timely authoritative lease and a live exact session. Lapsed, missing, foreign or uncertain lease declines; it does not imply signed out. No write or cookie effect. |
| Logout or local revocation | Only affirmative exact pair proof: the conditional same-primary write finds the S digest and matches its stored B digest, profile and epoch. This only removes authority; it does not require a live or present lease row. No S-only case, scope-wide invalidation, cookie writes or claim of successful revocation on absence, uncertainty or an ambiguous commit. |

Use a separate B/T/S cookie namespace for the leased cohort, even after drain.
Recognize and decline conflicting legacy credentials on that ingress without
clearing either namespace. Use `__Host-` cookies with `Path=/`, no `Domain`,
`Secure`, `HttpOnly` and `SameSite=Lax`. For B and S use only absolute `Expires`
(IMF-fixdate, floor to whole seconds; reject unrepresentable dates): L for B,
the committed expiry E for S. Do not add `Max-Age`: it takes precedence and a
delayed delivery starts a new relative age ([RFC 6265 §4.1.2 and §5.3](https://www.rfc-editor.org/rfc/rfc6265)).
Keep T at its original 300-second browser age and sealed absolute lifetime;
late T cannot execute after either server cutoff. Client expiry and clocks are
never authority inputs. Browser clock adjustment, expiry limits, eviction and
response ordering are outside this guarantee.

## Deadlines and bounded retention

All values are integer milliseconds with checked arithmetic. The [transaction
codec](../cloud/customer/portal-transaction.mjs) has `issued = until -
300000` and `retireAt = until + retentionMs`, with `retentionMs ≤ 300000`.
The [replay owner](../cloud/customer/login-replay.mjs) also caps this
delta at 300 seconds; its physical cleanup is not a deadline guarantee. Do not
alter `until`, replay tag computation, `retireAt`, replay-key lifetime or
retirement when adding the independent lease cutoff.

Use the full qualified upper time bound for admission, not a deadline-clipped
value as evidence of a tighter clock interval. The [current owner samples
wall and elapsed clocks](../cloud/customer/portal-session.mjs),
rejects backward samples and checks both request deadlines. In the local model
with pinned skew `s ≤ 1000 ms`, the full half-open integer band is
`[wall - s, wall + s + 1)`. Require primary time in the qualified band and
before each independent deadline. The cookie encoding rounds down, not up.

* Start only if `issueHi + 300000 + M ≤ L`. `issueHi` is the full conservative
  upper bound covering the actual encoded `issued` sample. Observe and check
  that bound including at final stage; an unrelated HTTP sample is not proof.
  `M` is an epoch-pinned safety margin of at least one whole second. Burn and
  issue require the full upper bound strictly before `L - M` and applicable T
  and request cutoffs; verify in conditional SQL and again at commit and release.
* Both ordinary and recovered S have E no later than the trusted profile TTL
  cutoff and `L - M`, enforced by the primary insert. Require at least one
  whole usable second above the qualified upper bound, including at release.
  Retry, ambiguous receipt or late release does not authorize a cookie or a
  compensating write. An S committed without a usable response can still
  occupy its fenced slot until E.
* A conservative initial bound at mint is `P = L + 300000 + 15000 + 300000 + C`:
  exact T lifetime, existing HTTP request ceiling, maximal replay retention,
  and a qualified cross-sample clock allowance `C`. The stage proof gives
  `issued ≤ issueHi ≤ L`; hence `until ≤ L + 300000` and
  `retireAt ≤ L + 600000` on that clock, with the stricter start rule leaving
  more room. The extra 15 seconds bounds request observation, not T validity or
  replay retirement. E is already before L, so do not add another full S TTL
  to P. Any longer pinned quarantine must be included in the retention term
  before minting. Row and replay retention are independent; lease purge never
  changes the replay table or its existing cleanup rules.
* Freeze these bounds per epoch across rotations, including the actual T stamp
  source, skew, timeout, retention and any quarantine. Increasing a bound
  requires a new epoch and drain; never reinterpret live rows. On a single
  verified reference with sample error ≤ `s` at both ends, up to `2s + 1 ms`
  covers cross-sample difference and the half-open integer edge. The existing
  monotonicity checks alone do **not** prove that reference across owners,
  restore or failover. Qualify the actual clock relationships and choose C
  before enabling purge; otherwise defer purge and stop minting at the hard
  cap. Reclaim only through an indexed, capped event after authoritative
  `lo ≥ P`, not an HTTP request. An old wire T fails its time/lease checks and
  a lingering retired replay row is not authority, including after purge.

## Cost and alternatives

| Option | Cost and constraints |
| --- | --- |
| Opaque B plus same-primary lease row (selected) | Schema and rollout work; binding remains 43 characters. One indexed row insert plus a durable allocation debit if not precharged (one to two logical writes on a successful mint), and separately bounded reclaim. Target one added lease PK probe per relevant authority statement in start, status, burn or issue; some requests hit more than one fence. Fold probes into existing authority queries rather than add round trips, and prove plans including refusal paths. The exact-pair revocation exception needs no lease probe. No lease writes on start, burn, callback, status or logout; no idle polling, per-request scavenging or per-T tracking. |
| Typed stateless JOSE lease | No lease row or PK probe; one bounded seal at mint and verify at each authority phase, plus an estimated 200–400 extra cookie bytes on every request to the host (`__Host-` needs `Path=/`). Exact envelope must be measured. Existing current/previous transaction keys are qualified for short T use, not guaranteed to verify a day-scale lease through repeated rotation. A distinct type does not fix that horizon or separate the shared AEAD usage budget. Requires an independently approved lease key purpose/horizon or a change to rotation, and has no per-binding revocation without state. Not selected. |

Cap concurrent retained leases and unauthenticated bootstrap/start work before
storage, crypto or provider work where possible; no retry on uncertain quota
debit. Storage is finite by row cap; quantify the binary 32-byte digest,
bounded scope/pin representation, epoch and time columns, index pages, reclaim
writes, WAL, backup and restore retention per slot. Check the empty and failure
paths and physical metering, not just logical operation counts. Malformed,
disabled and wrong-ingress traffic must not reach the lease table. No hosted
read/write invoice, query plan or retained-byte measurement is established here.

## Residuals and activation gates

This bounds **server-side leased-session validity**, not browser retention or
delivery. The start rule creates a finite authority denial window near L
(300 seconds plus M and the qualified upper-bound allowance); it does not bound
the wait for a browser to stop sending dead B. Slow or wrong client clocks,
concurrent first requests, delayed/dropped/reordered B/T/S, eviction and
restore can strand credentials indefinitely. A valid stored S is not proof of
delivery. A detached S never authorizes reset, logout or fresh sign-in.
Restart with a retained dead B is deferred entirely; any future proposal needs
explicit user intent, affirmative historical expiry on the same primary, no
presented S/T, fresh identity and a justified retention/evidence window. A
missing or purged row is not that evidence. Before and after purge, return the
same clean decline on lapsed/unknown lease paths, with no cookie changes.

Before any activation, require:

1. A single ingress owner with legacy cutoff and a verified drain of prior T
   and the full configured legacy S lifetime plus uncertainty. Leave old S
   uncapped and unchanged until it drains; no migration or forced expiry.
   Define disable, drain and rollback without fallback or renewed old grants.
2. Hosted proof of a single physical primary for lease/pair, conditional replay
   burn, issue, purge and exact revocation; qualify time, pin/epoch, provider
   registration, failover/restore, bounded quotas, query plans and metering.
   Uncertain datastore, clock or provider outcomes never grant authority.
3. Product acceptance of the late-window decline, orphan S and indefinite
   delivery/eviction stranding; otherwise block release pending a separately
   reviewed generation-sensitive delivery/UX decision. Qualify real supported
   browser behavior, ingress redaction and non-tracking use. No provider token,
   raw cookie, digest or query logging. Require separate release approval.

## Validation required for a future implementation

* Exercise every route above: disabled/malformed inputs have no authority work;
  bootstrap is B-only and budgeted; ordinary and recover start are T-only;
  recovery declines live, skew-band and unknown pairs without provider work;
  callbacks deny crossed descriptors and detached or mixed-version cookies.
* Test equality and one-step boundaries at stage, conditional burn, locked
  insert, commit and cookie release; clock jumps, relock, cancellation and
  ambiguous transactions; normal route parity and existing replay retirement.
  Verify E applies to both ordinary and recovered S and from receipt to cookie.
* Status never infers sign-out from unknown/lapsed B. Prove exact revocation
  without a live lease, but no mutation or false acknowledgement for foreign,
  absent or mismatched pairs and uncertain commits. It never emits cookies.
* Prove epoch/rotation bounds and capped purge under contention or exhaustion.
  Exercise old wire T and lingering retired marker after purge; neither admits.
  Compare fixed declines before and after purge and prove no live eviction.
* Test concurrent bootstrap, callback/logout races, dropped and reordered
  responses, clock differences and orphan credentials in supported browsers;
  record safety and delivery separately. Verify legacy coexistence is denied
  on the leased ingress and real cutover does not shorten old S lifetimes.
