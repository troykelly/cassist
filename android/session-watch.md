# Direct session watch protocol

This is package-private, SDK-independent Java source, not a runnable Android app or a published library. It implements the [session watch extension](../api/app-wire/session-watch.md) on a single pinned direct socket. The caller supplies a socket factory bound to the selected LAN and a validated address and paired authority. The TLS peer must match the paired leaf SPKI and exact DNS/IP SAN before the upgrade sends the bearer. The fixed HTTP upgrade, uncompressed WebSocket framing and strict JSON parser require no extra Java dependency. There is no app data fallback to HTTP.

List and selected detail are independent watches. A caller selects only from the validated list and accepts a detail snapshot before the protocol ACKs it. The socket closes on terminal or transport failure; the caller must also retire the lease and clear protected projections on route, authority or lifecycle change. It must not carry refs between leases. These sources do not implement Android network selection, credentials, lifecycle or rendering. A quiet watch has no app heartbeat, polling or status fetch. The queue uses source identifiers because the projection has no source titles; no side REST requests recover them.

## Checks

- `android/check-watch` runs the production Java socket and projection code over JVM TLS loopback, testing pin and SAN rejection, negotiation, framing, ACKs, idle traffic and validation. It runs in `bin/check` with the route policy check.
- `android/check-library-engine` checks the actual Rust LAN service through the same Java socket. The `engine commands` arguments select stopped queue command coverage. They both run in standard Linux CI.
- `android/check-watch-engine` is the separate long idle check against the actual Rust engine, including over 60 seconds of quiet. Run it when changing session watch or socket lifecycle. See the [fixture notes](watch-tests/engine/README.md).

None of these tests qualifies Android `Network`, Conscrypt, permissions, Activity, Keystore, accessibility, render, or playback. Integrating this source into a supported app still requires reviewed platform code and on-device verification; the source must not be described as a replacement for an existing playback control surface.
