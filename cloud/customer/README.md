# Customer account and subscription interface

Headless private portal account client and local SQLite session proof; no public
handler, hosted session store, credential issuer, role or entitlement API,
deployment or product availability.
See the [commercial licence](../LICENSE) and [Identity contract](../../docs/identity-contract.md).

`createPortalOidc` takes independently approved immutable configuration and
trusted installer ports. Missing registration returns inert denial functions
without reading any port. The installer must bind the real approved issuer and
distinct environment/RP/client, exact callback and endpoint URLs, and agreed
algorithm and confidential client authentication. This implementation supports
only an explicitly configured `client_secret_basic` portal client (not a claim
that Identity has approved that method). No credentials are bundled.

The caller supplies a server-owned cryptographically random browser binding,
absolute clock and `put`/`take` transaction authority. `put` stages a fresh
transaction; `take` compares scope, browser, state and expiry and must confirm
an atomic one-use claim before returning. Malformed responses do not spend;
structurally valid provider denials spend a matching transaction without
discovery or exchange. Ambiguous claims and failed exchanges are terminal for
the attempt; no retry or compensation.

The adapter has five-minute transaction validity, 4 KiB callback cap and
single-parameter rules. Discovery is bounded to one 16 KiB fetch per operation;
callback completion can additionally exchange once (24 KiB) and retrieve JWKS
once (16 KiB), all exact approved destinations, three-second library timeout,
no redirects or retry. This intentionally avoids stale metadata or key caches;
one successful flow therefore costs two discovery reads, one token exchange,
one JWKS read and one atomic consume. No per-frame or
idle authentication calls, timers, or Durable Object integration. Counts are
local call limits, not provider cost or aggregate admission. Ports must honor
abort and response size/transport limits outside JS as well.

The private completion result includes only the environment, group, issuer and
validated subject; it is not a session or grant. Distinct build/environment
configuration, trusted account-session creation, verified provider invalidation,
logout and tenant-role/lease authority remain integration gates. No identity
provider tokens are returned, forwarded, persisted or logged by this adapter.

## Dependency boundary

The exact portal-only [package lock](package-lock.json) records registry URLs
and reviewed tarball SHA-512 integrity for openid-client 6.9.1, jose 6.3.1 and
oauth4webapi 3.8.9. All are MIT with the upstream archive notices preserved in
`licenses/`; retain these notices beside any future private bundle. No package
scripts, Passport entry, open components or other dependencies. The shared
synthetic exercise uses the actual libraries and independent WebCrypto signature
fixtures. The required `Scaffold/check` native step verifies and stages the
three additional pinned public archives alongside the existing workerd pair,
then verifies the reviewed 16-file ESM closure and matching notices. No npm
install, dependency resolver, bundler or package hooks run. The separate
loopback workerd fixture denies outbound traffic and checks bounded synthetic
outcomes; CI fails if any qualification is missing. Vendor bytes are disposable
test inputs, not cached, uploaded or bundled into a release.

## Portable sealed transaction binding

`bindPortalTransaction` provides request-local `put` and `take` functions for
the headless client. Initiation stages one compact authenticated JWE (JOSE
`dir` + `A256GCM`; no compression), with a 2 KiB plaintext and 3 KiB envelope
cap. It does not write a server marker. The caller must deliver the seal with
the redirect in a separate host-only `Secure`, `HttpOnly`, `SameSite=Lax`
cookie, never in the URL, logs, analytics, or cache. No HTTP cookie parser or
route is implemented. Loss or replacement of this cookie denies the old
attempt; a new initiation uses fresh state, nonce and verifier.

The authenticated payload fixes the transaction's deployment epoch, installed
scope, browser binding, issue/expiry times, keyed replay tag and marker
retirement deadline. Only a bounded current key and optional previous key can
be selected, and their issuance periods must not overlap. Key rotation never
extends an existing expiry or recomputes its tag or retirement deadline. Key
material is supplied by the installer; use separate encryption and replay keys
and do not reuse key IDs. This does not implement key rollout coordination. On
restore, replacement or clock uncertainty, fail closed and fence old envelopes
with an externally managed new epoch before service resumes, or drain before
changing the authority. Do not restore marker state while any old envelope
can still be accepted.

After local validation, `take` passes only `{tag, expiresAt, retireAt}` to the
injected `claim` port. The production authority must compare expiry on its own
qualified clock, atomically insert a new immutable marker, acknowledge only a
definite new winner, and retain the marker through every possible acceptance
window. A previous marker or uncertain commit cannot authorize an exchange.
Separately qualify authoritative clock bounds and rollback handling, retention
margin, hard aggregate admission, bounded reclamation, transport and cookie
delivery. The synthetic map demonstrates behavior, not hosted durability,
billing, or physical deletion. No D1 binding, alarm, tenant authority, endpoint,
or production secret is added.

The [private replay claim adapter](login-replay.md) qualifies the prepared
storage statements offline. It is not installed or used by the portal runtime.

The existing synthetic qualification also runs a separate Node 26 composition
fixture against the same verified linked dependencies, not as workerd modules.
Independent initiation and callback bindings hand off only the sealed cookie
and browser binding. The test executes the actual batch statements in an
in-memory SQLite transaction and checks one exchange for concurrent claims,
no spend for malformed, foreign or expired callbacks, and no release after
a committed write loses its acknowledgment. The synthetic issuer checks the
actual PKCE challenge and signs the nonce-bearing token. Discovery remains two
reads per successful flow; there is no route or production policy change.

The trusted Node fixture starts with an empty environment, closed input, and
only the individually staged read paths. Its preflight requires the pinned
Node 26.15 line and default network denial before loading protocol code;
there are no write, network, subprocess, worker or addon grants. This is
defense in depth for audited test code using normal APIs, not a malicious-code
OS sandbox. Diagnostics are count-only. SQLite does not qualify hosted D1,
external clock or restore fencing, real browser cookie behavior, or deployment.

## Private HTTP sign-in boundary

[The adapter](portal-http.mjs) has no deployed origin or route. Its installer
requires the fixed HTTPS portal origin, approved provider authorization URL and
registered callback `GET /_auth/callback` on that origin. The portal can start
sign-in through a top-level same-origin HTML form with no successful controls,
`POST /_auth/login`. A null body or verified zero-byte URL-encoded form is
accepted; nonempty bodies are not parsed. A `fetch()` call is not a top-level
navigation and is not the login mechanism. Neither entry accepts a
caller-supplied redirect. The trusted ingress must supply the original
origin-form request target separately from the Fetch `Request` (which can
normalize URLs). Do not substitute a reconstructed target or use `Host` or
forwarding headers to choose the origin. If ingress cannot preserve this
contract, do not bind the adapter. The original bounded callback query is
passed unchanged to the registered OIDC core, which validates allowed decoded
form parameter names, values and uniqueness. It does not require canonical
percent-escape spelling or ordering and does not interpret a query as a
redirect. Redact callback queries, cookies, identities
and provider responses at every layer; no analytics on these request paths.

Successful initiation sets distinct short-lived browser-binding and sealed
transaction cookies. Both use `__Host-`, `Secure`, `HttpOnly`, `SameSite=Lax`,
`Path=/`, and no `Domain`, so the cross-site top-level GET can return the binding.
The legacy raw and effective-edge fixtures use a five-minute age for both;
the separate ordinary browser-binding policy below extends binding age only
on definite initiation.
Callback responses never set or clear either cookie; they expire naturally.
A presented session cookie blocks both entry points, even after local revocation;
browser recovery is not implemented. Callbacks redirect to one fixed clean portal URL with no-store and
no-referrer. Only definite success from the trusted local session authority
emits a new host-only opaque session cookie. The port receives a validated
account tuple, the browser binding, a fresh proposed session ID, and absolute
expiry, not provider tokens, code, or raw cookies. Its `true` receipt must
mean that exact session is durably current and that competing, superseded or
ambiguous issuance cannot win. No identity assertion confers other permissions.

The installer explicitly supplies a request timeout of at most 15 seconds,
trusted UTC wall time and an independently monotonic elapsed clock including
suspension. The same frozen deadline context (absolute wall and elapsed
deadlines and an abort signal) goes to the request binding and session issuer.
Ports must bound their own I/O, propagate cancellation/deadline to the
underlying authority, and stop starting work when canceled. The caller races
the operation against cancellation and checks both clocks before/after every
awaited phase. A late, ambiguous or regressed-time result emits no cookie and
is never retried; abort is not evidence of rollback, and any unacknowledged
committed session remains the authority's responsibility. The offline tests
do not qualify production cancellation, clock suspension or storage fencing.

The separate [effective-edge admission decision](../../docs/portal-edge-admission.md)
describes an inactive private composition interface for a platform-visible
serialized URL. It never substitutes that URL for the raw-target contract;
no Cloudflare attachment or deployment proof is implemented.

### Private ordinary browser-binding prerequisite

`bindPortalRawBrowserBinding` is a separate opt-in in-process installer for
ordinary sign-in, not an active route. An exact admitted same-origin empty
`POST /_auth/login` without either browser or session cookie emits only a
random 32-byte browser binding with `Max-Age=300` and a clean 303 to `/`.
It calls no OIDC, transaction, replay, or session port. This first action does
not start provider sign-in. A second deliberate POST must present the binding
and no session bearer. Only a definite timely successful ordinary v1 initiation
renews that exact binding value (`Max-Age=86718`) together with a 300-second
sealed transaction. Do not automatically submit the second POST. GETs and
callbacks do not mint or renew the binding; callbacks still emit only a
session cookie after definite commit. A presented session, even if stale,
blocks both paths. Malformed or duplicate recognized cookies never count as
absence. There is no recovery mode or automatic clearing.

This policy trades longer retention of a random host identifier after an
actual sign-in start for common-case coverage of the transaction and resulting
session. The fixed bound in seconds covers the maximum session TTL (86400),
transaction TTL (300), request timeout (15), two qualified one-second skew
margins and one second for rounding. The existing trusted installer must
enforce those bounds and the primary's absolute deadlines. The maximum is
intentionally fixed across profiles: shorter configured session TTLs do not
produce different binding ages, and an already-issued binding does not have
to be interpreted against a later profile's TTL. This retains the binding
longer than necessary in shorter profiles; do not extend the cap or add renewal
outside a deliberate successful start. An unused first
binding expires after five minutes. Use no identifier for tracking, no analytics,
no logging, no background renewal and no idle authority work. Cookie delivery
and retention are not governed by server clocks; Max-Age is not an authenticated
issuance time or proof of continuity.

Two first actions without a binding can still mint distinct values. A delayed
response can overwrite a newer binding, including after successful sign-in.
Same-value renewals avoid changing the current binding but can alter its age;
the transaction cookie can arrive out of order or be lost. If only the renewal
is dropped, an earlier still-present matching binding can complete the valid
transaction, but may expire long before the session. The local owner still
fences one live session per exact binding. Tests model missing/expired cookies,
partial delivery and tab response reversal; they do not prove browser ordering,
retention, latest gesture or protection from compromised same-origin code.

Do not co-serve this policy with the legacy raw or effective-edge sign-in
handler. The trusted raw installer must dispatch the exact original login and
callback targets, and independently qualify and drain outstanding legacy
transactions before any separately approved activation. A v1 transaction and
the presented binding do not reveal which installer issued them or the
binding's remaining browser lifetime. Browser lifecycle closure, stale-session
clearing, hosted authority and provider/tenant lifecycle work remain separate
gates. No changes to the existing raw, effective-edge or pair-action contracts.

The separate `bindPortalRawRecovery` installer is an inactive, synthetic-only
local qualification path, requiring explicit registration, local qualification
and private installation. It replaces, never co-serves with, the ordinary raw
sign-in handler; ordinary requests in it use the binding prerequisite above.
Only the exact original `POST /_auth/recover` with the fixed same HTTPS Origin,
bounded empty form and canonical B and prior S cookies can initiate recovery.
The trusted local authority must observe the exact pair definitely invalid:
absent, cleared, mismatched binding or expired at or before the conservative
clock lower bound. Missing profile, uncertain clocks, skew-band expiry and a
current pair do not qualify. This is not proof that S is globally invalid; a
session owned by a different B remains untouched. A full configured OIDC
authentication is required and can authenticate a different subject; there is
no prior-identity continuity or tenant/entitlement/revocation claim.

Recovery stages a distinct authenticated `cassist-portal-tx-v2` envelope, with
the v1 scope, epoch, real B, state, nonce, verifier, deadlines and replay tag,
plus literal `recover` and the canonical base64url SHA-256 digest of prior S
using the existing `cassist:portal-local:v1:session:` storage domain. Raw prior S
is not stored in the seal or witness. The existing AES and replay HMAC keys,
rotation bounds and library are used; the replay tag domain is the v2 type.
The shared exact callback selects solely by cookie presence: canonical B/T
without S selects v1, with canonical S selects v2. There is no decoder fallback
or caller-chosen mode. The authenticated pair must match before claim. The
authority's one-use witness freezes that verified descriptor and binds the mode,
scope and request context; it cannot cross into ordinary issuance. Only the
fresh session ID and expiry form the recovery issue proposal.

Both replay and session tables must reside in the same authoritative local
SQLite database on the same qualified primary clock and pinned profile. The
inactive composition fixture builds both ports over one physical connection;
swapping an adapter for one with matching profile metadata is not supported.
There is no runtime identity discovery across arbitrary injected ports. Any
later installer must enforce this invariant by construction before activation.
The status observation and subsequent digest/staging are not atomic;
only the conditional burn and issue authorize their respective writes.
The conditional recovery burn repeats the exact-pair invalid fence and intersects
the replay and request clock/deadline bounds before provider exchange. A
miswired ordinary claim rejects the recovery marker and fence before reserving
capacity, even when a wrapper drops its second argument; the recovery claim
likewise cannot accept an ordinary marker and request guard. A
valid authenticated recovery attempt may still perform the existing bounded
indexed replay housekeeping (up to four due markers) even when the burn
predicate refuses; no new marker, session or slot is created on that refusal.
Malformed or unauthenticated seals cannot trigger housekeeping. An unburned
transaction may be deliberately presented again within its lifetime, with every
predicate checked again; the server never retries. An uncertain burn or issue
is terminal for the invocation. No acknowledgement means no session cookie.
The separate recovery INSERT repeats the prior-pair fence and independently
denies any live or skew-band session for B, even a different S, in the same
local write transaction as exact-burn proof and finite slot consumption. No
old session is cleared, rewritten or revoked. No extra status reads, recovery
digests or altered SQL statements are added to ordinary sign-in. This tests
local SQLite semantics only, not D1 transaction behavior or hosted authority.

On definite recovery stage only T receives Max-Age 300; B and S are never
overwritten, renewed or cleared. Same-value B renewal could itself arrive
after generation replacement and restore stale B. On definite fresh issue
only the new S is sent; denied outcomes use the ordinary fixed clean response
with no Set-Cookie. A short-lived legacy/bootstrap B, a near-expiry or lost B,
and evicted, dropped, removed or reordered cookies can strand recovery or a
new S. The recovered session can outlive its binding and then block ordinary
login until S expires. There is no trustworthy remaining-B lifetime to clamp
against. Neither L2 nor browser lifecycle is closed; public activation is
blocked pending a separate lifecycle decision and evidence. No public route,
hosted authority, per-binding start rate limit, activation, cutoff, drain or
deactivation is supplied. The trusted ingress must redact the recovery route,
transaction type, digests, cookies, callback queries and provider data; do not
log or use the binding or digest for tracking. A future disable must not fall
back to ordinary decoding; activation/deactivation and legacy drainage require
separate qualification and approval.

The private local recovery composition uses one raw handler for login, callback,
recovery, status and logout. The trusted recovery installer explicitly enables
`pairActions` and supplies the existing exact-pair authority ports. It does not
co-install `bindPortalRawPairActions` for that origin. Recovery without that
option and the ordinary and effective-edge handlers do not handle pair actions.
The separate private `bindPortalRawPairActions` installer remains available for
its existing non-recovery compositions. It requires explicit registration and
an installer, and shares the same internal action executor. Only exact `POST /_auth/status` and
`POST /_auth/logout` with the configured Origin, an empty bounded form and
canonical browser/session cookies can call their fixed local authority ports.
No login or callback route recognizes these actions. The raw installer must
preserve the original target, with no normalized alias or fallback to the
other action. It must not supply request scope from HTTP input. The browser CSRF
boundary requires exact Origin and the existing SameSite=Lax cookies. It does
not distinguish a top-level navigation from same-origin script or defend
against compromised same-origin code. The installer supplies a bounded
synchronous request-local outcome observer (not a shared last-result store).
The observer receives only action and normalized local outcome, never the pair
or raw request. An accidental promise rejection is discarded without awaiting
it or retrying the action; asynchronous observers are not supported. Rejects invoke no
authority or observer. An admitted action invokes exactly one port; late,
unknown or uncertain results report unavailable, never retry. Outcomes do not
change response status, headers, body or target: every invocation returns the
same clean no-store/no-referrer 303 with no Set-Cookie. Timing is not a
constant-time proof. This is not an externally mounted status or logout API,
an authorization to clear cookies, or a provider or tenant revocation. Public
logout requires independent affected-grant and remote-work fencing.

The offline HTTP composition exercises real OIDC, sealed transactions and
SQLite replay through Fetch requests with a synthetic issuer and the
[private local SQLite session proof](portal-session.md). It verifies same-envelope
duplicates, overlapping callbacks, invalid tokens, denied issuance and a lost
replay acknowledgment. Its exact local status, logout and bounded retirement
are not hosted routes, account lookup, provider-session validity or tenant
revocation. Two concurrent first starts without a stable
binding can create independent intents; no cookie ordering is guaranteed
between those responses. Before release, qualify stable browser intent and
session fencing, ingress, browser cookie behavior, hosted replay and key
custody, and the independently approved exact Identity registration.

## Finite private leased cohort

The ADR in [portal-binding-lease](../../docs/portal-binding-lease.md) has a
local-only qualification slice. `provisionLocalLeasedPortal` constructs one
one-shot owner from a virgin SQLite database. The trusted recovery installer
can consume that owner once; it must not install any other portal handler for
the cohort. No request chooses mode, and there is no persisted-owner attach,
refill, renewal, replacement, migration or activation path. The local owner
and its synthetic OIDC factory are trusted in-process capabilities, not a
sandbox against arbitrary code with database access. Only the existing
`bindPortalRawRecovery` installs the exclusive raw handler.

An exact bounded same-origin `POST /_auth/bootstrap` with no legacy or leased
credentials may mint one digest-keyed immutable binding lease. Login and
recovery require that binding; neither bootstraps. The leased namespace
declines legacy credentials without deleting either namespace. Bootstrap
emits B alone, starts emit T alone, and definite callback issuance emits S
alone. The leased ordinary and recovery envelope types are distinct from
one another and from both legacy formats. No fallback decoder or legacy
replay table exists on the virgin primary. The claim and session issue use
the same database and immutable profile, including the exact authenticated L
and original recovery pair fences.

For this finite synthetic qualification only, L is the admitted primary
mint sample plus 86,720,000ms, session TTL is capped at 86,400,000ms,
M is 1,000ms, the sample allowance is 10ms and the request deadline is
10,000ms. These are fixture parameters, **not** a qualified production
or cross-owner clock relationship. The full half-open sample interval is
not clipped to pretend it fits a cutoff. T remains 300,000ms; release
requires room for the full T and margin at start, and a conditional burn
and issue under the lease, T and request cutoffs. Both S modes commit the
same capped policy, E no later than L−M and the conservative issue TTL
bound. B/S emit absolute floored Expires only, not Max-Age; the whole-second
expiry must remain at least one second beyond the full upper bound. This
does not guarantee delivery, storage or a day of session usability.

This profile has a non-refilling lifetime mint cap ≤1024, a separate finite
session issuance allowance and one non-refilling owner-lifetime attempt
budget ≤4096 for all expensive actions (including refused or lost results).
The owner also stops after twice the fixture binding lifetime on its
elapsed clock. Neither owner expiry nor exhaustion permits reattachment.
The mint requires at most one digest and two logical row mutations in one
immediate transaction. Starts hash B (and prior S for recovery) once and
perform two indexed eligibility reads around the existing OIDC/seal work.
Callback uses one B digest, one prior digest only in recovery, and an atomic
bounded cleanup/conditional burn (up to four due replay rows and one new
row); session issue uses one S digest and at most two logical row mutations.
Status and revocation hash the pair; revoked rows cannot become current.
Status needs a timely lease and exact session proof; absence of a lease is
unavailable. Revocation is conditional on the exact stored pair and pin,
independent of lease presence or expiry. No pair action changes cookies.

Lease storage never purges: at most 1024 lifetime rows with 32-byte digest
and integer expiry (up to 40,960 raw payload bytes, not a SQLite footprint
estimate). Replay retirement remains bounded and separate; even without
cleanup its insert count cannot exceed the finite attempt budget. No extra
SQL counts request attempts, no refill or public admission/abuse policy is
implied. No P or cross-owner C is asserted; no qualified lease reclaim,
backup/restore, provider registration, browser delivery, live cutover,
deactivation, hosted authority or release is established by the tests.

The local composition orders two independently sealed callbacks with explicit
checkpoints after the primary replay burn and after provider verification. A
valid burn does not reserve issuance: each eligible, distinct flow may make
one exchange, but the first issue for a binding wins even when a slot remains.
Replaying those callbacks does not exchange again. The fixture also separates
an invalid prior pair from an unconfirmed logout: a lost commit acknowledgement
does not report revocation, even if a later exact status observes the mutation.
These checkpoints test local ordering, not hosted or browser delivery order.

## Private Stripe event verification

[The verifier](stripe-event.mjs) is an offline boundary, not a webhook route.
Install it only for an independently configured Stripe **own-account snapshot**
destination with exact API version `2026-10-28.endive`. The installer supplies
the destination class, `sandbox` or `live`, its endpoint signing secret (plus
at most one distinct overlap secret during rotation), and a trusted UTC clock
in integer milliseconds. There are no defaults or bundled keys. The destination
and its dedicated secret establish account/sandbox provenance; the signed
`livemode` flag alone distinguishes live from non-live, not one sandbox from
another. Connect, organization context, and thin events are not supported.
The actual destination/version/route configuration is not implied by this code.

The verifier owns a copy of at most 128 KiB of exact UTF-8 body bytes before
awaiting. It accepts one header string up to 1 KiB with one timestamp and up to
four `v1` signatures. Well-formed additional fields are ignored, including
legacy schemes and debug fields; only `v1` can authenticate. It uses WebCrypto HMAC-SHA256 as specified in the [Stripe
signature protocol](https://docs.stripe.com/webhooks?verify=verify-manually#verify-manually),
with a five-minute absolute tolerance before and after verification. Only
authenticated bytes are parsed. Future ingress must enforce bounds while
reading the body, pass the original bytes before middleware parsing, and never
log the signature, identifiers or raw snapshots.

The [classic Event](https://docs.stripe.com/api/events/object?api-version=2026-10-28.endive)
must declare the exact configured API version and mode and omit `account` and
`context`. The only supported kinds are `customer.subscription.created`,
`customer.subscription.updated`, `customer.subscription.deleted`,
`invoice.paid`, and `invoice.payment_failed`. A [subscription snapshot](https://docs.stripe.com/api/subscriptions/object?api-version=2026-10-28.endive)
must contain unexpanded customer and subscription IDs. An [invoice snapshot](https://docs.stripe.com/api/invoices/object?api-version=2026-10-28.endive)
must contain an unexpanded customer ID and `parent.subscription_details.subscription`
under `parent.type = subscription_details`; standalone invoices produce no hint.
There is no fallback to the historical top-level invoice subscription field,
price inference, or account linkage by email.

The frozen internal hint contains only `mode`, `eventId`, `kind`, `customerId`
and `subscriptionId`. A delivery that cannot produce a hint returns `null`;
this is not an HTTP acknowledgement policy. An authentic retry can produce
the same hint: Stripe [does not guarantee delivery order or uniqueness](https://docs.stripe.com/webhooks#event-delivery-behaviors).
A hint proves neither current subscription state nor payment or entitlement;
`invoice.paid` also covers [out-of-band payment](https://docs.stripe.com/api/events/types#event_types-invoice.paid).
Before activation, a separate reconciliation path must durably deduplicate,
resolve the pre-established account/customer/subscription-to-tenant mapping,
check current payment and revocation policy, and commit any effective change
through the tenant authority. It must not grant identity, opt-in or browse
access from a hint. This slice makes no provider, storage, queue, or network
calls and creates no polling, billing routes or deployment configuration.
