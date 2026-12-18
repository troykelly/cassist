# App connection policy

`ConnectionRoutePolicy` is a Java 17, SDK-independent connection owner policy
for one selected engine. No network stack, account, API adapter or UI is added.
The existing Android HTTP candidate remains a separate legacy transport; this
does not change its behavior. WSS integration and device tests remain required.

## Adapter contract

All events and effects are serialized on one owner thread, including the actual
send and publication of replies. Instantiate a policy per selected engine and
authority context. On account/engine switch suspend the old owner, cancel its
work, discard its data and ignore all old callbacks, including authority
updates. Use Android elapsed realtime for the clock. `state()` advances timers;
schedule the returned monotonic wake time (MAX_VALUE means no timer). Compare
lease identity after every event and before every effect. On replacement,
close/cancel old work and purge cached results, cursors, ETags and validators
before starting the next effect. `Lease` has no transferable authority.

| Phase | Single permitted effect |
| --- | --- |
| PROBE (local) | Credential-free, LAN-bound probe of the paired authority; exact provisioned origin, valid TLS SAN and SPKI pin. Discovery is only a hint. |
| CONNECT | Upgrade the verified local transport, or the separately authorized remote WSS transport. Authenticate with its own credential only. |
| SNAPSHOT | Authenticate engine identity/instance and read a fresh authorized snapshot; never reuse previous-route evidence. |
| READY | Permit new route-local reads and eligible writes, independently checked against live ACLs. |
| RETRY / BLOCKED / SUSPENDED | No application requests. |

For local connect, retain the socket verified during probing or repeat all
trust checks before sending credentials. Remote authorization must be current,
paid, explicitly enabled, scoped to this engine and independently verified;
the adapter converts its expiry to the monotonic timebase. Do not derive it
from mere payment status or a failed local request. The policy's authority
update is an input from that trusted owner, not a network callback. Local
credentials, media, provider secrets and application payloads never enter
the policy or the remote transport. Use separate auth and request storage for
each route. Remote does not open unless a bounded local probe establishes
transport absence AND the network is positively classified off-network.
Inconclusive, timeout, untrusted discovery, DNS/identity/protocol failures,
permission denial and ACL rejection must not be treated as absence. Map
authentication, trust and scope rejection to DENIED or REVOKED; terminal local
blocking requires trusted repair, not a timer or network change. Scope-specific
ACL rejection can remain a route-local operation error; never retry via cloud.

An active remote connection is closed/fenced on discovery/network change,
resume, authority update or periodic local reprobe. No concurrent local and
remote application requests, no cloud socket while local is verified. Cloud
revocation/expiry cannot interrupt an established local route or playback.
Do not present cached data as currently authorized when the lease is gone.

## Bounds and writes

Local probe: 3 s. Authenticated upgrade and fresh snapshot: 5 s each, capped
by remote entitlement expiry. Retry backoff: 2–32 s base plus <50% jitter.
Remote reprobe: 20–25 s, capped by entitlement expiry. Adapter deadlines must
bound actual network operations too; policy deadlines reject late callbacks.
Network changes/resume restart immediately. Discovery accelerates a retry;
the adapter should coalesce duplicate discovery notifications. These are
initial policy budgets, not measured network performance or protocol constants.

One pending write at a time, 5 s deadline. `beginWrite` grants a fresh permit;
the owner must send once inline only after independent authorization. A known
result can complete that permit once. No command body, automatic replay,
cross-route idempotency key or transferable receipt exists in the policy.
Timeout, loss, revocation, route switch or unknown write result makes the
outcome uncertain. Require a fresh snapshot on the new lease and explicit
acknowledgement of uncertainty before new user-originated writes. Snapshot
reconciliation does not prove the previous command committed or did not
commit. Never report success based on a stale receipt. Media presentation
requires separate evidence. The owner must not silently discard an uncertain
write on engine/account change or process recreation; durable UI recovery is
outside this process-local policy. Do not persist payloads for resubmission.

The policy retains a fixed number of scalars and identity objects, allocates
one lease per route attempt and one permit per authorized concurrent write,
and performs constant work per transition. It performs no polling loop, media
work, network allocation or storage. Actual WSS byte flow, credentials and
strict protocol integration are separate gates.

Run `android/check-routing` with JDK 17 or newer. This compiles the exact
production policy and runs synthetic JVM behavioral checks without any SDK,
dependency download, private setting or network access. It does not qualify
Android integration, actual TLS/WSS, entitlement, UI, physical devices or
cloud behavior.
