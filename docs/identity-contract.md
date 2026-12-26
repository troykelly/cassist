# Aperim Identity account sign-in contract

This specifies cloud account sign-in under the [Cassist trust boundary](architecture.md#cloud-account-authentication).
It does not activate sign-in. Cassist client registration is pending Aperim
Identity issue #72. No client identifier, callback, Cassist account API origin
or route, or client package is specified here.

## Provider and client boundaries

- The exact issuer is `https://api.identity.aperim.com`. Use discovery at
  `https://api.identity.aperim.com/.well-known/openid-configuration`. Require
  HTTPS, an exact discovered issuer match and trusted, approved discovery
  endpoints. Do not discover from user input or token claims. If configuration,
  discovery or required signing keys are missing, inconsistent or unavailable,
  deny sign-in; do not fall back to another issuer or unsigned validation.
- Use OpenID Connect authorisation code flow with PKCE S256, single-use state,
  nonce and exact registered redirect URI. Request `openid` only. Validate the
  ID token signature against the issuer's discovery JWKS and approved algorithms;
  check issuer, time bounds, nonce and audience for the exact client handling the
  transaction. Check authorised-party binding where applicable. Sharing an RP
  does not make tokens interchangeable. No separate resource API audience or
  custom scope has been assigned.
- Use distinct clients and isolated state, sessions and configuration for each
  environment. The Android client is public: use the external system browser and
  an exact verified HTTPS Android App Link, never an embedded webview or a client
  secret. The server web client is confidential; keep client authentication and
  the token exchange server-side. Require verification of every exact callback
  host and approval of the exact callback URIs before registration and use. No
  device authorisation endpoint is available; do not add Cast/TV account sign-in,
  a substitute code flow, or token forwarding from a signed-in controller.

## Account identity and authority

Under Aperim Identity ADR-0003/0004, staff may approve one relying-party (RP)
group for the distinct Android and server web clients after verifying every
callback host. In an approved group, the same account has the same pairwise
subject and consent across the grouped clients. Use the exact issuer and
pairwise `sub` to identify an account within its trusted environment and RP
group. Never infer equality across environments or groups, match by email, or
create a separate account-linking mechanism. Do not activate shared identity
until cross-client behaviour has been verified for the registered group.

**A `sub` is a login, not the customer.** Each customer of the portal has a random
account identifier of Cassist's own. Plans, engines and all else belong to that,
also at Stripe. One login leads to it: a digest of environment, RP group, issuer
and `sub`. The environment label is exactly `production` or `staging`, and the RP
group label exactly `cassist`. They are Cassist's own names, not Identity's, and
never change. A missing part refuses the login.

Identity's answer of 24 December 2026: a `sub` is a random value, stored once for
each relying party and person. Signing out, consent, a new e-mail address, a new
client secret or signing key, and a second client in the same relying party do not
change it. These give a new one: another relying party; a person who deletes the
Aperim account and makes a new one, or uses another one; and a database of
Identity that goes back to before the first sign-in (aperim/identity#1136). So:

- Never register Cassist as another relying party once it has customers.
- Do not move the portal to another domain before Identity has a design for it.
- A plan never ends because its login no longer comes. The way for its owner to come
  back is designed in [the portal's billing](../cloud/customer/billing.md#a-customer-who-comes-back-with-another-login).

Provider tokens are for the sign-in exchange, not Cassist API credentials, LAN
grants or [native WebSocket upgrade leases](../api/app-wire/README.md). Cassist
authorises tenant membership, roles, billing, device and engine registration,
and remote feature opt-in separately. Sign-in does not turn on registration or
telemetry or change account-free LAN operation.

Logout ends the affected Cassist session and stops its account-bound remote
work. No provider end-session endpoint is available; do not promise provider
logout or automatic termination of other clients' sessions. An observed,
verified session revocation is applied through the [tenant authority
owner](tenant-remote-authority.md) before fencing affected grants, sockets and
pending delivery. This does not imply immediate provider notification or revoke
independent LAN grants.

## Verification before activation

Use synthetic offline fixtures for negative protocol and authority cases. After
registration, verify approved callback ownership and cross-client behaviour in
a separately authorised test environment before release. Do not record account
identifiers, tokens, secrets or provider responses in evidence.

| Boundary | Required evidence |
| --- | --- |
| Registration | Missing registration denies before requests or session creation; exact callback host proof and approved URI for each client are recorded privately. Wrong environment, redirect, or unverified Android App Link denies. |
| Transaction | Only `openid`, code flow and S256 are used; missing or wrong state, nonce or verifier, and a replayed callback, cannot create a session. |
| Token validation | Wrong issuer, per-client audience or authorised party, expired token, unapproved algorithm, bad signature and unknown or unavailable required signing key deny. No fallback on discovery failure. |
| RP isolation | With staff-approved grouping, the same test account has the same pairwise subject and consent on Android and portal; each client still rejects the other's token. A different environment or group grants no shared identity even if an identifier coincides. |
| Authority | Successful sign-in alone enables no tenant role, paid feature, device approval or telemetry. Reject provider tokens at Cassist data APIs and both local and remote upgrades. LAN works offline with no account. |
| Lifecycle | Logout stops affected remote work; verified revocation fences affected grants, connected or hibernating sockets and pending delivery. Unrelated authorised sessions and LAN playback are not interrupted. |
