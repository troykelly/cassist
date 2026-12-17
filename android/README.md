# Cast Assist for Android · LAN controller

This debug candidate connects to the local v1 control API. It has no hosted endpoint,
registration, telemetry, provider credentials, artwork fetches, or media access.
Its UI uses Android framework views. The only production dependency is OkHttp
4.12.0 and its transitive Okio/Kotlin libraries (Apache-2.0). Tests use JUnit 4
(EPL-1.0), JSON-java (public domain), OkHttp TLS/mock web server tooling and AndroidX
Test runner 1.7.0 (Apache-2.0).
The Gradle wrapper distribution and wrapper JAR match Gradle's published SHA-256
checksums. No SDK, proprietary Cast library, media or signing material is bundled.

## Local trust and state

- Browse `_cassist._tcp.` through Android NSD for five seconds. A resolved private
  address is an untrusted hint; browse and direct entry use the same form. The
  canonical v1 JSON envelope comes from independently authorised local
  administration. The editable field must match the imported origin exactly.
  No network response can provision trust. The app neither reads the clipboard
  automatically nor accepts an incoming intent or untrusted scan as an envelope.
- Use a Wi-Fi or Ethernet Android `Network` for sockets and DNS; reject public,
  loopback, cellular/VPN and ambiguous literal addresses. Support IPv4 private
  and link-local ranges and IPv6 ULA. Link-local IPv6 without a zone is not usable.
  TLS uses a new context per request, TLS 1.2/1.3 with AEAD, a valid pinned leaf and
  OkHttp DNS/IP SAN verification. No redirects, HTTP proxy, silent POST retries,
  or trust override. HTTP metadata is bounded to 64 KiB per response. No playback
  action is automatically resent. A pairing transport retry only reuses the
  same nonce and redemption, once, within the v1 recovery window.
- Persist one engine credential encrypted with Android Keystore AES-GCM; disable
  Android backup and screenshots. The grant and nonce are not persisted. Forget
  clears the local credential only. If deleting the credential preference fails,
  invalidate its encryption key instead. Keystore may use hardware where available;
  mandatory StrongBox would exclude supported devices. Per-use user authentication
  would interrupt foreground polling and is not the app's local authority boundary.
  If redemption is interrupted, a bounded in-process digest ledger refuses the old
  grant through its lifetime. After process loss, require trusted administration to
  revoke the uncertain grant/controller and issue a fresh envelope; the engine's
  one-use rule must still deny a previously consumed grant.
- Refresh an atomic session snapshot on change invalidation, cursor expiry, or
  reconnect. A visible list is not a global snapshot. Multiple visible sessions
  require explicit selection. Queue is read-only; bounded authenticated catalogue
  pages resolve titles when possible. An absent `controlAllowed` hint denies
  controls. The server still reauthorises commands independently.
- Send one conditional Play/Pause command, with a new UUIDv4. A receipt indicates
  committed intent only. It does **not** prove audible pause/play. Refresh
  independently after acceptance/rejection. Only display non-extrapolated position
  from a matching generation and revision, within two seconds from combined
  engine age and client monotonic request start. Foreground reads use at most
  one change and one evidence poll per second per selected session. Link failure
  triggers bounded jittered backoff; revocation/trust failure stops auto-retry.
- Landscape places session and controls in two columns when they fit. A scrolling
  single column preserves large font and keyboard order elsewhere; the pair button
  sits above the IME. No duration is present in v1, so the UI shows
  elapsed position as text instead of inventing a progress fraction. No target
  group status, browse, editing, seek, sync, or production capability is claimed.

## Verification and release readiness

Run `./gradlew lint test connectedCheck` from this directory with an authorised
Android SDK/device environment. The host without SDK platform/build-tools,
accepted SDK terms, or a device cannot complete that gate. A source-backed JVM
raster is not an installed APK or proof of TalkBack, local-network permission,
NSD, real certificate or engine behavior. Physical portrait/landscape, compact
layout and actual TalkBack/keyboard runs are pre-merge evidence requirements.

**Release is blocked**, not a debug-APK distribution path. The common release
coordinator must bind the Android target to the reviewed SHA and one CalVer,
reserve durable monotonic Play version codes, sign and verify an immutable AAB,
and reconcile an idempotent Play edit and actual store state on the authorised
preview/stable tracks. Required prerequisites include package ownership, Play
App Signing and least-privilege release credentials, isolated preview settings,
store monitoring, and durable receipts. Provider failure must keep the shared
release pointer unchanged and report partial exposure. Installed builds cannot
be recalled; retain backwards compatibility and recover forward with a new
approved CalVer. No Play or GitHub release action is included in this slice.

Engine-side v1 HTTPS, local administration/grant revocation, NSD publication,
per-session control hints and verified device integration must exist before a
real end-to-end shipment. No runtime endpoint is made up for these dependencies.

The [Android LAN permission guide](https://developer.android.com/privacy-and-security/local-network-permission)
requires `ACCESS_LOCAL_NETWORK` declaration/request only when targeting API 37+.
This candidate targets API 36, so it uses legacy `INTERNET` local access; it handles
NSD denial without requiring location or Wi-Fi scanning privileges. A future
37 target bump must add the manifest permission and test runtime denial and recovery.
Synthetic loopback TLS tests exercise the OkHttp connection layer only, without
relaxing the production Android Network and private-address restrictions.
