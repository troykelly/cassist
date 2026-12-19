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
absolute clock and `put`/`take` transaction store. `put` inserts uniquely and
durably, `take` compares the scope, browser binding, state and expiry and deletes
atomically before returning. Ambiguous results lose the attempt; no retries,
reissue or compensation. A production store must bound live inventory, encrypt
or otherwise ensure private storage, and reclaim expired transactions without
reviving them. The exercise uses a synthetic map, not a durable store. The
installer also controls aggregate initiation/complete limits and enforces
bounded port latency, cancellation, trusted HTTPS and non-rollback time.

The adapter has five-minute transaction validity, 4 KiB callback cap and
single-parameter rules. Discovery is bounded to one 16 KiB fetch per operation;
callback completion can additionally exchange once (24 KiB) and retrieve JWKS
once (16 KiB), all exact approved destinations, three-second library timeout,
no redirects or retry. This intentionally avoids stale metadata or key caches;
one successful flow therefore costs two discovery reads, one token exchange,
one JWKS read, one transaction insert and one atomic consume. No per-frame or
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
then verifies the reviewed 14-file ESM closure and matching notices. No npm
install, dependency resolver, bundler or package hooks run. The separate
loopback workerd fixture denies outbound traffic and checks bounded synthetic
outcomes; CI fails if any qualification is missing. Vendor bytes are disposable
test inputs, not cached, uploaded or bundled into a release.
