# Customer account and subscription interface

Headless private portal account client; no public handler, session store,
credential issuer, role or entitlement API, deployment or product availability.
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
