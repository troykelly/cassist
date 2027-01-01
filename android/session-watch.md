# Direct session watch protocol

The [pairing client](pairing.md) is a separately invoked local bootstrap, not an
app data transport or a shortcut for authenticating an expected engine instance.

This is package-private, SDK-independent Java source, not a runnable Android app or a published library. It implements the [session watch extension](../api/app-wire/session-watch.md) on a single pinned direct socket. The caller supplies a socket factory bound to the selected LAN and a validated address and paired authority. The TLS peer must match the paired leaf SPKI and exact DNS/IP SAN before the upgrade sends the bearer. The fixed HTTP upgrade, uncompressed WebSocket framing and strict JSON parser require no extra Java dependency. There is no app data fallback to HTTP.

List and selected detail are independent watches. A caller selects only from the validated list and accepts a detail snapshot before the protocol ACKs it. The socket closes on terminal or transport failure; the caller must also retire the lease and clear protected projections on route, authority or lifecycle change. It must not carry refs between leases. These sources do not implement Android network selection, credentials, lifecycle or rendering. A quiet watch has no app heartbeat, polling or status fetch. The queue uses source identifiers because the projection has no source titles; no side REST requests recover them.

If a selection change drops an unsent edit on a quiet watch, explicit browse can use the freed credit without replaying the edit; the obsolete detail stays fenced until the reader renews it.

`DirectLocalSession` composes those pieces for one selected engine. It accepts
trusted paired inputs separately from an already bound LAN socket factory. The
trusted adapter captures the current `Authority` generation when starting a
pairing handoff. Installing the result or revoking that authority requires the
same generation; revocation returns a new generation without a bearer. Discovery
and network callbacks must never call the pairing entry point. The opaque
handles contain no credential or network state, and are local to this owner.

Selection compares both current authority and previous selection. It retires
the old socket but never opens a new one. Start is an explicit user decision
carrying the exact returned `Selection`, usable once to start; retry requires
a new selection even for the same binding. Pass the same selection to network
loss or lifecycle suspension; a matching loss closes and returns an unbound
generation to use for the next selection. Stale starts, loss, pairing replies
and revocations cannot disturb the replacement. Serialize actual platform
selection decisions; these handles do not identify an Android network themselves.

The separate read-only mode is chosen explicitly with `DirectLocalSession.libraryOnly`.
It accepts only a pinned pairing receipt with a nonnull engine-instance anchor,
and requires the identical `Binding` used to redeem it. Selection still opens
no socket. `connectLibrary` consumes one selection and exposes a typed
`LibraryView` lease through the latest-only library mailbox only after the
paired WSS hello and authenticated capabilities agree and `providerLibrary`
is available. An absent watch capability does not make a library connection a
session; the existing watch mode still requires its own session projection.

The library owner offers no watch or session-command extensions, uses no command
guard, and performs no catalogue request until an explicit action. Only provider,
root, child, back, refresh, pagination and negotiated detail reads are available.
Network loss, revoke or owner close fences the lease and clears its mailbox
projection; a stale view, row or delayed result cannot authorize another read.
After loss, the trusted adapter may explicitly reselect the original `Binding`
only if it is still valid, with a new selection and view. A replacement binding
(even for the same address) requires a new trusted pairing with a fresh one-time
grant; a receipt cannot be transferred to another binding.
There is no discovery, polling, reconnect, or transport fallback. Provider ACLs
and per-operation decisions remain at the engine. The SDK-free TLS transcript
does not qualify live provider integration, Android or device behavior; local
owner revocation is distinct from real engine revocation while upstream is held.

`ForegroundLibrary` is a separate SDK-free composition intended for a trusted
foreground adapter. One serial presentation lane owns a lifetime and opaque
selection. Choosing a validated binding retires any previous projection, but
opens nothing. Explicit pairing copies a bounded already-authenticated envelope
into one physical worker; no queued redemption, even after cancellation, until
that worker actually terminates. PairingClient may perform its bounded recovery
for the **same** redemption nonce; the owner never restarts a redemption or
automatically requests a new grant. Uncertain outcomes require a separate trusted
handoff/reconciliation, not an implicit retry. The owner wipes its envelope copy
(not a JVM heap-erasure guarantee), retains no receipt in presentation state,
and accepts only an anchored `read` receipt (not `control`) from the very same
binding. Expiry remains enforced by the engine's authenticated admission and
lease; the adapter does not reinterpret it using an untrusted wall clock.

Only an explicit connect after pairing can start WSS. The private direct
owner's mailbox must confirm a current live library lease before the foreground
owner exposes an opaque read view. Each deliberate read admits one callback at
a time; completion rechecks the exact view and underlying lease on the lane,
not just the last delivered event. Callback failure or dispatcher refusal
retires the owner; refusal invokes no presentation callback off-lane. An
adapter that loses its presentation dispatcher must independently hide any
previously rendered protected data; internal retirement cannot update that UI.
A callback admitted by the final locked lease check is already in flight and
may finish on the lane even if concurrent off-lane retirement wins before the
observer call returns. Retirement never starts a callback on the worker.
A bounded
four-entry internal signal/continuation queue posts one drain at a time; overflow
fails closed. The lane adapter must enqueue rather than run inline and must
serialize selection, lifecycle and observer deliveries. Observer and result
callbacks must enqueue all intents (including close or loss) rather than
reenter the owner; a reentrant emergency close fences data but does not
deliver another callback. Loss, replacement
and close clear the foreground projection immediately, before physical
retirement; stale completions and callback payloads are discarded. New binding
or reentry requires a fresh selection and independently trusted grant. Close
ends this owner lifetime; a platform creating another one must wait for the
previous pairing worker to retire (`retired()`) rather than queue work. There is no
discovery, credential storage, Android network binding, or Activity integration.

The trusted adapter can opt into `Binding.revocable(...)` once per selected
network generation. It invalidates that exact binding immediately on a matching
platform loss or eligibility change, before posting the presentation-lane loss
intent. Invalidation is sticky: another selection, even at the same address,
needs its own binding. The fence admits one exact raw transport reservation at
a time, including a socket factory call that has not yet returned; a socket
returned after cancellation is closed without connecting. Invalidation wakes
pairing recovery waits and stops any further exchange; an already ambiguous
redemption stays uncertain, never retries on another binding, and does not
expose a receipt. If the queued outcome observes loss first it reports a
discarded valid receipt as `PAIR_UNCERTAIN`, without delivering it. The lane's
earlier `lost()` intent may instead retire the entire outcome as `UNAVAILABLE`;
neither is evidence the grant was unused. Reconcile independently or obtain a
new trusted handoff. The reservation is held until the factory or the owning
transport handle's close completes. Invalidation and that handle share its
close path; protocol timeouts and TLS-layer teardown may also close the raw
socket. A superseded selection needs a fresh binding, never a fast retry on
the closing binding. TCP, protected
writes, direct lease operations and presentation
each recheck validity at admission. Bytes admitted before the fence can race
physical close, and lane callbacks already admitted can finish on-lane. No
socket factory, I/O or presentation callback runs under the binding monitor.
The adapter still issues `lost()` and clears rendered data on its presentation
lane; it must not wait for a peer error or allow old-generation outputs to
restore that projection.

A credential-free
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

An explicit library refresh replaces the current provider roots or child page
chain from its head, including after a cursor expires. It discards prior rows,
detail eligibility and continuation state before sending one request without
`after`. Consumers must clear their displayed page on starting refresh and
drop superseded results. Refresh never runs automatically and is not allowed
without a current scope, on a retired route, or while another read is in flight.

On a live connection, a rejected page discards rows, detail hints and cursors
but keeps the requested provider and ancestor path for explicit refresh or Back.
A rejected detail drops only the selected row's hint. Neither failure triggers
a retry. Reset, close and lease loss still fence late replies.

## Checks

- `android/check-watch` runs the production Java socket and projection code over JVM TLS loopback, testing pin and SAN rejection, negotiation, framing, ACKs, idle traffic, validation and stale versus current loss during a held setup. It runs in `bin/check` with the route policy check.
- `android/check-library-engine` checks the actual Rust LAN service through the same Java socket. The `engine commands` arguments also exercise the composed owner: pin failure and explicit repair, negotiated Emby browsing and detail, independent stopped queue moves/removes, stale views, revocation and fresh reconnection. Both run in standard Linux CI.
- The Linux `android/check-library-engine engine foreground-browse` selector drives the actual v2 child through `ForegroundLibrary`, not a fixture-only direct receipt handoff. `android/check-watch` exercises held and delayed pairing, stale selection, refusal, distinct uncertainty, strict read receipt admission and dispatch failure with the SDK-free TLS peer.
- `android/check-watch-engine` is the separate long idle check against the actual Rust engine, including over 60 seconds of quiet. Run it when changing session watch or socket lifecycle. See the [fixture notes](watch-tests/engine/README.md).

None of these tests qualifies Android `Network`, Conscrypt, permissions, Activity, Keystore, accessibility, render, or playback. Integrating this source into a supported app still requires reviewed platform code and on-device verification; the source must not be described as a replacement for an existing playback control surface.
