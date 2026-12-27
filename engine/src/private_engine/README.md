# Installed private engine transport

This is a one-shot outbound engine leg for `engine.capabilities`, not an
installer, product enablement, LAN authority, billing path, provider client or
TLS/identity issuer. The session starts only when an explicit trusted caller
consumes a verified installation. Normal engine startup remains unchanged.

## Installation contract

Registration/attestation and endpoint/address approval are outside this module.
A single trusted installer must independently install the matching registration
and one-use scoped lease at the cloud owner, and supply the engine with the same
verified environment, tenant, registration, route, generation, engine instance,
lease alias, proof and expiries. Wire identifiers and the alias grant nothing.
The proof is short-lived and sent only over authenticated TLS to the installed
endpoint. Its upgrade cutoff is distinct from the established socket's grant
expiry. The installer retains the local revocation owner; revoking or dropping
it is permanent. No transport response (even 101) can mint or extend authority.
No redirects, proxy settings, ambient trust, automatic address fallback, or
credentials taken from LAN, control messages, or an environment variable.
The numerical address filter is a conservative sanity check, not proof of
provenance or off-LAN routing; the installer independently validates both.
While idle, one monotonic grant timer remains armed, with no wall-clock
polling. Each later write/flush rechecks the current wall clock under the
revocation fence, so a forward clock change cannot authorize a late send.

## Qualification boundaries

- The Rust engine and the cloud codec must interoperate with independent
  literal #274 vectors (ASCII ≤512 bytes; nonzero increasing u32 tickets;
  bounded remaining deadlines; exactly route, generation, engine instance, and
  current spent lease alias). The reply is sourced only from the actual
  `session_control` hard limits. No command, app protocol, catalogue, media,
  artwork or telemetry work enters this task or the rendering path.
- Verify the TLS endpoint before writing the proof. Check exact negotiated
  HTTP/1.1 and WebSocket subprotocol, no extensions, bounded handshake,
  fragmentation/reassembly, ingress and egress. Every actual write and flush,
  including implicit control work from the WebSocket implementation, is polled
  inside the same revocation/deadline fence. Peer Pings terminate this closed
  private profile without flushing a queued Pong; a peer Close may receive a
  bounded Close reply only while authorised. No lock survives a `Pending` poll.
  Previously enqueued bytes cannot be recalled.
  HTTP head framing and WebSocket byte budgets are independent: read-ahead is
  counted on the WebSocket side at its original read timestamp. A five-second
  assembly bound applies from the first byte read; after decoding, the shorter
  request deadline is measured from that same first-byte time. A read already
  past that deadline is dropped, its ticket stays spent and the leg continues.
  This is decided once, under the revocation fence, directly before the reply
  is queued. A queued frame cannot be recalled from the WebSocket and TLS
  buffers, so it then has its own five-second bound, capped by the grant; if it
  cannot finish, the leg ends and no other frame follows. The relay has
  its own unchanged authoritative end-to-end monotonic deadline.
- Verify a real Rust client through the mandatory existing native workerd lane
  using a scoped fixture executable, explicit loopback address, ephemeral test
  root and loopback-only TLS frontend if needed. Any frontend only passes bytes
  between the Rust client and the pinned fixture; it does not negotiate the
  WebSocket for Rust. Do not add another runtime acquisition or job. Keep a
  distinct offline Rust tests for invalid profile fields, contiguous upgrade
  read-ahead, partial-frame budget, and revocation of queued implicit control
  output. They do not measure actual TLS or kernel buffer behavior on revocation.
- Retain one socket and at most one response, no application work while waiting
  for socket readiness, revocation, or a single absolute expiry. No heartbeat,
  periodic refresh, reconnect or retry. Record actual idle application bytes,
  event and SQL counts in the native fixture; do not infer TCP packet or
  Cloudflare billing silence. Scope does not exercise AV or render paths.

The pinned standard RFC 6455 client implementation performs the upgrade over
normal Rustls server verification. Its protocol SHA-1 is not authentication.
This path does not install a provider, issue or persist proofs, or claim public
Cloudflare ingress, deployment, hardware/AV, or live Identity qualification.
