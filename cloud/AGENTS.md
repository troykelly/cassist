# Proprietary control plane

Keep all first-party hosting and backend services on Cloudflare. No media routes,
object storage for media, proxy fallback, source secrets, signed source URLs or
raw provider payloads. Use opaque references and an allowlist of bounded control
messages. Test rejection, offline fallback and revocation. Isolate tenants and
staff roles. Verify Stripe webhook signatures and replay handling; never trust
client entitlement claims. Keep telemetry separate from registration and billing.
Use local Worker tests and Stripe test mode, never production as a fixture.
