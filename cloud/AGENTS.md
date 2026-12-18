# Proprietary control plane

Keep all first-party hosting and backend services on Cloudflare. Only the
[protected asset service](../docs/remote-browse.md) may proxy/cache authorised
engine-derived artwork and minimal paid browse metadata. When video launches,
only paid off-network Android may receive bounded video-source previews, and
only via Cloudflare MoQ Relay. No previews for Cast receivers or web; local Cast
video uses direct LAN MoQ. No public objects, playback, generic proxy,
source secrets, signed source URLs or raw provider payloads. Keep commands
separate. Use opaque references and an allowlist of bounded control
messages. Test rejection, offline fallback and revocation. Isolate tenants and
staff roles. Verify Stripe webhook signatures and replay handling; never trust
client entitlement claims. Keep telemetry separate from registration and billing.
Use local Worker tests and Stripe test mode, never production as a fixture.

Use the [Durable Objects WebSocket Hibernation API](../docs/ws-routing.md)
for remote app connections. Reauthorise on wake and at every operation. Never
depend on in-memory socket state, mirror LAN activity or route playback here.
Use event-driven delivery instead of cloud polling wherever possible. No
periodic wake, idle database refresh or gratuitous heartbeat. SSE is for
appropriate non-app consumers only; never use it to keep a Durable Object awake.
