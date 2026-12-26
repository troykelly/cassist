# App transport decision · verified local WSS always wins

**Mandatory for the Audio MVP, not an implementation claim.** Cassist apps
must use secure [WebSockets](https://www.rfc-editor.org/rfc/rfc6455) for
browse, search, pagination, artwork, selection, commands, status and updates.
Use the selected engine directly on LAN and hibernating Cloudflare Durable
Objects for authorised remote use. Never choose cloud because it answered
first, has a warm cache, offers more capabilities or has a paying account.

The [local HTTP contracts](../api/v1/README.md), [library operations](../api/v1/library.md),
[atomic start](../api/v2/README.md) and REST-shaped backend mappings define
resource semantics, independent HTTP integrations and test fixtures. They do
not specify app frames. An HTTP upgrade is not a REST operation. Never replace
WSS with REST, polling, long polling, SSE, a signed image link or plaintext WS.
This decision concerns the app data plane, not static code delivery, independent
identity/billing flows, or the engine's authenticated provider APIs.

## Select exactly one route per app and engine

1. **Verify locally first.** Scope selection to the intended engine's trusted
   identity and app profile. Discovery, SSID, DNS and IP reachability are hints,
   never identity. Use bounded local probes on the intended LAN interface.
   Follow [paired TLS and authority rules](../api/v1/README.md#bootstrap-and-authority):
   validate the exact provisioned host/port (or the address being tried or
   followed under the v1 rule for a new address), SAN, validity and SPKI pin before
   exposing credentials. Require authenticated WSS, negotiated protocol and
   authenticated hello confirming engine identity, runtime instance, current
   authority and capabilities before any operation. No redirects, proxies,
   cookies as implicit authority, 0-RTT, credential-bearing URLs or tokens in
   subprotocol names. Enforce expected authority and allowed Origin; reject
   cross-origin LAN use. A platform unable to verify the pin must not pretend
   the local route is trusted. Specify trusted pairing separately; discovery
   cannot mint credentials. Keep local operation independent of WAN, registration,
   subscription and telemetry.
2. **Local active.** Issue all app data work only on this route. Do not race
   cloud connections, mirror reads, send search terms, prime remote caches,
   duplicate writes or leave remote subscriptions for this engine running.
   A separate engine registration is not a mirror of local activity. Enforce
   current local grants and ACLs for each operation and before each response.
   Show denial, unsupported operation or overload locally. Never send a local
   request to cloud to work around a failure.
3. **Remote eligible only on local absence.** After a bounded local attempt
   establishes transport unavailability, or for an explicitly remote-only
   enrolled engine without a paired local endpoint, require separate remote
   sign-in, paid entitlement, device approval, membership, engine registration,
   feature opt-in and matching engine binding. No inferred identity from a
   matching name. Pin, certificate, identity, protocol, token, revocation,
   permission and policy failures are not absence. Stop on ambiguous security
   failures; never downgrade. Expose the route change before new remote work.
   Never copy LAN grants, queries, item IDs, cursors or pending operations into
   remote requests. Require fresh intent for sensitive reads and writes.
4. **Re-evaluate** on network/interface, account, pairing or selected-engine
   change, app resume, discovery updates and disconnect. Fence affected work
   first; invalidate a socket bound to a lost network. While remote, retry
   local verification with bounded jittered backoff, not replicated data reads.
   On verified local return, immediately fence remote dispatch and delivery,
   cancel subscriptions and outstanding reads, close the affected remote path
   and activate local without waiting on remote acknowledgement. Cancel stale
   remote handshakes too. Do not disrupt other engines or local playback.

For each transition advance a route generation **before** accepting new work.
Bind callbacks to profile, engine, instance, route generation, socket and
request. Drop stale callbacks and queued frames, clear sensitive views, artwork,
cursors and proofs, then negotiate capabilities and read fresh snapshots.
Reconcile subscriptions from revisions; gaps require resynchronisation, not
invented events. Do not assume a close or cancellation rolled back a write.
Mark sent but unconfirmed actions **outcome unknown**; reconcile from the
engine's authoritative state or scoped receipt. Never replay on reconnect,
wake or another route, even with the same idempotency key. If unresolved,
show uncertainty and require a new explicit decision, not an automatic retry.
Only for `localplayer.command` on a connection that negotiated
`Cassist-Local-Player: 1`, an automation whose trigger is independent of that player
counts as such a decision, once the client has a fresh snapshot. Two kinds of
automation must not act before the
[block after an unknown outcome](../api/app-wire/local-player.md#unknown-outcomes)
has ended: one whose trigger is unknown, and one triggered by the reconnection or by a
change in the player's state. The unknown command itself is never sent again.

**One exception, only for `apply`, `transport` and `output` of the
[router API](../api/router/README.md).** A client may send such a request again by itself, if all of
this holds: the same `requestId` and identical content, the same `engineInstance`, the same paired
client, the same route (local stays local, never through the cloud), and at most 10 seconds after
the person's action, or without a person, as in an automation, after the first try. The engine then
acts once at most. Later, the client only asks with
`ask: true` what became of it. A lost or unknown answer is shown as "not sure", and is never a
reason to send again.

## Remote connections must hibernate

Use Cloudflare's [Durable Objects WebSocket Hibernation API](https://developers.cloudflare.com/durable-objects/best-practices/websockets/),
not a resident Worker loop or standard `accept()` plus listeners. Authenticate
upgrades, isolate by tenant and engine, accept inbound sockets with
`ctx.acceptWebSocket`, and handle messages, closure and errors through the
Durable Object WebSocket handlers. The engine initiates its own authenticated
outbound WSS connection to Cloudflare; never dial an inbound engine port.

Hibernation preserves connections, not object memory. On wake reconstruct
bindings with `ctx.getWebSockets()` and bounded, opaque attachment handles.
No tokens, content, queries or grants in attachments. Treat them only as
lookup hints, never durable authority. Restore current state from authoritative
storage, including connection generations, replay watermarks and pending
command outcomes. Missing state, expired sessions or disconnected engines fail
closed. Do not silently attach an old socket to a new registration.

Reauthenticate the binding on wake. Recheck session, device, membership, role,
verified billing, engine lease, opt-in, library permissions, rights and resource
visibility as applicable per operation, at dispatch and before release, including
pushes and cache hits. Serialize with revocation. Fence lost generations,
cancel outstanding work and subscriptions, clear client data and close revoked
sockets. No memory-only timers for expiry; enforce absolute deadlines even on
the first message after idle. Never use keepalive as evidence of entitlement.

## Cloud idle cost gate

Never poll. Across cloud services use change events, webhooks and hibernating
WSS. For independent one-way non-app consumers, SSE can deliver events if it does
not pin a Durable Object in memory. Never use SSE as an app WSS substitute or put
a polling loop behind a push facade. HTTP clients of the local router API wait for
news: the engine holds the request until something changes, or sends events. That
is not polling.

Idle sockets generate no periodic application wakes, database rereads, lease
refresh loops or gratuitous heartbeats. Use event-triggered revocation and
client-side display expiry; fail closed on the next event. Where a hard
deadline requires server action, schedule that specific one-shot action, not a
recurring socket sweep. Local rediscovery must not wake the cloud. Test an
idle interval across hibernation with zero app-driven wake events and storage
reads, then a real change, revocation and reconnect. Account separately for
necessary scheduled work, retries and provider transport overhead.

## Bindings and limits

- Require reviewed versioned subprotocols, closed typed operation allowlists,
  bounded authenticated hello, per-socket non-reused monotonic correlation IDs,
  deadlines, cancellation and scoped result/error messages. Preserve query,
  pagination, revision, conflict, idempotency and atomicity rules. Reject
  unknown versions, arbitrary methods, paths, headers and generic tunnels.
  Validate message size including fragmentation before buffering, prohibit
  compression, bound outstanding requests, response queues, subscriptions,
  wake work and bytes per principal. Apply backpressure or disconnect slow
  clients; never block rendering. Redact bodies, tokens and identifiers.
- Keep the [command allowlist](../cloud/backend/remote-control/README.md)
  independent of [paid browse and cache checks](remote-browse.md). Binary
  messages are denied except a separately negotiated still-art operation.
  Require an outstanding request, exact length, binding to recipient, image,
  revision, authority generation and correlation, one complete validated
  [thumbnail](artwork.md#authority-and-rendition-lifecycle) ≤65,536 bytes and
  ≤256 pixels per axis. Enforce no client persistence; cancel on stale views.
  Never admit unsolicited uploads, mixed binary fragments, ranges or streams.
- No playback, audio, video or preview bytes on these sockets. Future Cast
  video uses local engine-to-receiver MoQ only. Future remote video previews
  are paid Android only via Cloudflare MoQ Relay, never web or Cast. Neither
  is a still-art operation or a WebSocket fallback.

## Evidence required before claiming support

HTTP tests and command admission alone cannot establish app transport. Require
reviewed wire mappings, both authenticated endpoints, client routing, durable
wake/revocation handling, independent security review and these tests:

- Trace synthetic Android touch and TV browse, artwork and control on-device.
  With WAN disabled and with paid cloud faster than LAN, prove direct WSS and
  zero corresponding cloud requests. Test two engines, spoofed discovery,
  wrong SAN/pin, denied ACL, unsupported versions and no HTTP fallback.
- Exercise local loss, Wi-Fi/cellular changes, resume, late remote connect,
  verified LAN return mid-search, in-flight image and ambiguous write. Assert
  single dispatch, stale result rejection, no cross-route IDs or credentials,
  no replay, fresh state and uninterrupted playback.
- Force idle hibernation, wake, object reconstruction and reconnect on isolated
  Cloudflare test infrastructure. Revoke access and expire leases during sleep;
  prove no stale pushes, cache release or duplicate command execution. Test
  replay, cross-tenant mixups, missing attachments, forged frames, queue
  exhaustion and cancellation races. Never use production as a fixture.
- Set numeric probe, retry, deadline and queue budgets before qualification.
  Measure route-switch time, idle/busy CPU, allocations, retained bytes,
  wire traffic, wakes, billable duration and audio deadlines under load.
  Apply [release verification and recovery](releases.md) before activation.
