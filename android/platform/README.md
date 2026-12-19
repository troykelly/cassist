# Android selected LAN binding (API 36)

This source is not activated by either APK probe or the simulation Activity.
It connects a trusted, explicit `Network` plus numeric endpoint choice to the
existing `ForegroundLibrary` owner. It does not discover an engine, authenticate
a pairing handoff, prompt for permissions, select a default network or persist
anything. The future live application must supply the exact selected network and
authenticated envelope and separately qualify framework permissions and device
lifecycle. This slice does not change a manifest or grant LAN access.

Use the same foreground `Handler` for `ForegroundLibrary` dispatch, callback
delivery and application intents. `select` installs one passive callback and
returns a cancellation ticket, not an owner selection. The caller must supply a
fresh, current Android `Network` from its trusted explicit selection; a stored
numeric network ID is not evidence of current identity. The exact callback ticket
and Android `Network` equality fence replacement, even at the same IP. Only
once availability, eligible capabilities, link properties and explicit unblocked
status have arrived does `Ready` expose the exact owner selection. Pairing,
connecting and browsing remain separate explicit intents. Observers must enqueue
new intents, not reenter. No `Network` operation resolves a name or acquires a
different network. Only the selected network's zero-argument socket factory
operation is used, through one sticky revocable binding per ticket.

Initial scope requires exactly one of Wi-Fi and Ethernet, none of the other
named public API 36 transports, and `NOT_VPN`, `TRUSTED` and `NOT_RESTRICTED`.
The public SDK exposes named predicates, not exhaustive enumeration for
`NetworkCapabilities`; this does not exclude private or future transport
types that are not checked. The route check requires a sole
primary RFC1918 IPv4 source and peer on the same connected subnet (not own,
network or broadcast address; `/31` and `/32` excluded). The unique longest
matching route in the app-visible table must be that subnet's nondefault,
gateway-free unicast route on the primary interface. Visible NAT64 and ambiguity
refuse. The public SDK does not expose complete stacked link or routing policy
topology; this is a conservative admission check on visible properties, not a
kernel route proof. The network-bound socket is the no-fallback boundary. This
does not require Internet validation and does not admit mobile or VPN transport.

Once the platform callback is delivered, matching loss, blocking or an invalid
or changed egress retires the ticket on that Handler invocation without a second
post, invalidating the binding before forwarding exact owner loss. Registration
is not a wait for an initially invalid link to become valid: any matching invalid
snapshot or blocking event permanently retires even a pending ticket. Registration
and cancellation keep a single slot until unregister finishes; a registration
that completes after disposal is removed once. Unexpected unregister failure
closes admission rather than accumulating registrations; a failed removal may
retain one inert framework callback until process teardown. `close` on the lane
also attempts ordinary owner loss; `dispose` works without Handler progress,
fences the binding and unregisters without calling the foreground observer. A
readiness callback already admitted under the monitor can finish on the lane
while disposal wins; its exact binding is invalidated independently.
The platform lifecycle must call it if the lane is unusable and independently
hide any displayed protected data. This is not a claim to detect network loss
before Android delivers it, recall admitted work, or redact views off-lane.

`android/platform/check` compiles the real adapter and owner against test-only
framework doubles and exercises ticket ordering, route refusals, disposal and
explicit bound-factory use without a network. These doubles are not Android API
or runtime evidence. The separate compile-only check uses the provisioned API
36 SDK without test doubles. Neither check installs an app or qualifies device
routing, Android LAN restrictions, Wi-Fi/Ethernet behavior, or UI redaction.
