# Direct session watch protocol

This is package-private, SDK-independent Java source, not a runnable Android app or a published library. It implements the [session watch extension](../api/app-wire/session-watch.md) on a single pinned direct socket. The caller supplies a socket factory bound to the selected LAN and a validated address and paired authority. The TLS peer must match the paired leaf SPKI and exact DNS/IP SAN before the upgrade sends the bearer. The fixed HTTP upgrade, uncompressed WebSocket framing and strict JSON parser require no extra Java dependency. There is no app data fallback to HTTP.

List and selected detail are independent watches. A caller selects only from the validated list and accepts a detail snapshot before the protocol ACKs it. The socket closes on terminal or transport failure; the caller must also retire the lease and clear protected projections on route, authority or lifecycle change. It must not carry refs between leases. These sources do not implement Android network selection, credentials, lifecycle or rendering. A quiet watch has no app heartbeat, polling or status fetch. The queue uses source identifiers because the projection has no source titles; no side REST requests recover them.

`DirectLocalSession` composes those pieces for one selected engine. It accepts
an already bound LAN socket factory and trusted paired inputs. A credential-free
TLS verification and authenticated upgrade use the same socket. It exposes a
view only after the instance and watch snapshot are validated; the caller must
read `view()` for the current state and drop previously displayed data on
suspend, revoke or replacement. Each command requires that exact current view
and a canonical queue entry. Provider item references cannot edit the queue.
Only explicit connection attempts are supported; no idle polling, remote
transport, route race, REST fallback, automatic reconnect or write replay.
An engine selection or expected instance change requires a new owner; repair
can replace a pin only for the same paired origin and instance, and cannot
carry unresolved write uncertainty to a different pin.

## Checks

- `android/check-watch` runs the production Java socket and projection code over JVM TLS loopback, testing pin and SAN rejection, negotiation, framing, ACKs, idle traffic and validation. It runs in `bin/check` with the route policy check.
- `android/check-library-engine` checks the actual Rust LAN service through the same Java socket. The `engine commands` arguments also exercise the composed owner: pin failure and explicit repair, negotiated Emby browsing and detail, independent stopped queue moves/removes, stale views, revocation and fresh reconnection. Both run in standard Linux CI.
- `android/check-watch-engine` is the separate long idle check against the actual Rust engine, including over 60 seconds of quiet. Run it when changing session watch or socket lifecycle. See the [fixture notes](watch-tests/engine/README.md).

None of these tests qualifies Android `Network`, Conscrypt, permissions, Activity, Keystore, accessibility, render, or playback. Integrating this source into a supported app still requires reviewed platform code and on-device verification; the source must not be described as a replacement for an existing playback control surface.
