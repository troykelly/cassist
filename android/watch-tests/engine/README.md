# Rust engine ↔ Android JVM watch interoperability

Run `android/check-watch-engine` from a checkout containing both the Java watch client and a watch-enabled Rust LAN service. It can also take an absolute path to an engine crate checkout containing the same synthetic Rust fixture. JDK 17, Rust/Cargo, an offline Cargo cache, Python 3 and GNU `timeout` are required; no Android SDK, private endpoints, accounts or provider settings are used. The capability-only engine is expected to fail; the check cannot silently skip to a mock. The long idle check runs separately from the standard gate; `android/check-library-engine` and `android/check-library-engine engine commands` are the fast real-engine checks in Linux CI.

The runner compiles the production Java socket, JSON decoder and session protocol and starts a real local Rust `LocalService` as a child on IPv4 loopback. The owner creates and edits stopped sessions over the real authenticated HTTP API solely to drive the fixture. The distinct Java reader receives only the ephemeral origin, reader bearer and leaf pin through an anonymous pipe. Raw fixture output is consumed privately; no credentials, session data or payloads are printed. Local process and socket deadlines bound the test.

The check requires an authenticated list and detail with ACKs, over 60 seconds of quiet without reconnect, no emission for a hidden session, detail replacement after a queue edit, a list replacement when a hidden session becomes visible, a fresh registration after closing, and both live and upgrade-time revocation. A test-only wrapper on the already-upgraded Java TLS output stream classifies outgoing application frames; a loopback socket factory counts connections opened by the production Java watch transport. The counters never see the HTTP upgrade credential and exclude fixture-owner traffic. Exactly one capability read and one list/detail registration each are allowed per healthy socket; extra operations (including hypothetical status requests) fail. The test adds no production instrumentation or dependencies.

The separate Linux selector `android/check-library-engine engine foreground-browse`
spawns the foreground executable with its private v2 profile and an entirely
synthetic, pinned TLS Audiobookshelf listener. It does not use the v1 restart
fixture or qualify provider installation. The Java driver receives only a pairing
envelope over the private fixture pipe; a pinned pairing call supplies the read
bearer and instance anchor. The JVM admits a library-only view, sees only the
granted root, rejects a forged sibling row, and reads one 32-item child page.
The synthetic provider counts requests (none during setup or provider summary,
one for roots, and two more for children). The actual engine then revokes the
redeemed grant while a refresh is held upstream. Both the abandoned upstream
transport and the retired Java view are observed; stale actions do not reconnect.
The separate SDK-free TLS transcript in `android/check-watch` witnesses the
absence of unrequested WSS operations, including locally answered provider
summaries that an upstream counter cannot see.

This is JVM↔engine integration, not Android device qualification. It does not run an Android controller, observe Android Network or lifecycle callbacks, prove the absence of requests by other Android components, or qualify playback mutations. See the [session-watch notes](../../session-watch.md) for the platform integration boundary.
