# ADR · Tenant-local remote authority and release

**Accepted topology for implementation; not a deployment or availability
claim.** Supersedes the physical per-registration owner assumption in the
first [capabilities relay](../cloud/backend/remote-browse-wss/README.md), not
its per-registration isolation, replay or revocation requirements.

## Decision

Use one private SQLite-backed Durable Object per independently verified tenant
and environment for remote authority, quota and the actual app/engine socket
accept/send. Within it keep distinct, bounded registration relays: one engine
leg per engine registration, independently approved app grants, binding and
connection generations, tickets and pending work. A tenant is not an engine
identity. A route lookup, tag or attachment never grants access. Separate the
app and attested engine verification ports. The cloud cannot prove LAN absence
using client flags or an IP address; the [local-first route](ws-routing.md)
decision remains mandatory and must not downgrade security failures.

Keep effective paid entitlement once at the tenant owner, with absolute
validity, monotonic ordered updates and non-reused generation on withdrawal,
expiration/regrant or replacement. Grant a fresh app lease bound to that
generation; old unspent or spent grants cannot become usable on regrant.
Registration grants remain bound to the exact app approval, session,
membership, role, opt-in and engine connection/instance. Keep one-time durable
lease burns before socket allocation and replay watermarks across wake.
Entitlement withdrawal alone need not revoke a separately authorised engine
registration; it fences every paid app and pending delivery. The owner is the
sole writer. Verified updates, including billing events, must be ordered and
idempotent; raw or merely signed client claims are not billing or authorization.

Load current authority lazily from durable state on needed wake. All hot
authority checks consult the same live owner state; no per-frame Stripe call,
cross-object authorization RPC, or stale shadow grant. Recheck every operation
at dispatch and local release, after any awaited work. Revocation commits
before invalidating affected runtime sockets and pending operations, including
when it is the first event after hibernation. Duplicate recovery must finish
local fencing before acknowledgement. The guarantee begins at the observed
verified change's owner commit, not at a provider event not yet delivered;
already enqueued bytes cannot be recalled. Deny on authority/storage/clock or
restore uncertainty. Do not persist credentials, provider data, raw events,
queries or bearer authority in transport attachments.

Future protected browse must use the same owner's exact rolling tenant quota
before private work and charge the existing one-shot permit before the actual
synchronous send. Keep separate cache epochs, rights proofs, encrypted asset
storage and physical purge requirements. Do not loosen per-recipient delivery
accounting, retry a possibly executed command, or pool resources across tenants.
Commands, artwork and session watches are separate capability gates.

## Alternatives and tradeoffs

- Per-registration physical owners preserve failure isolation but need a
  coordinated revocation barrier and durable fanout for every tenant update.
  Asynchronous invalidation alone cannot provide immediate tenant revocation.
- A tenant RPC followed by a different object's send leaves a check/send race;
  short JWT lifetimes or eventually consistent replicas do not repair it.
- The tenant-local owner couples tenant capacity and failure. Preserve strict
  registration isolation and independent queues, cap the total active roster,
  sockets, attempts, payload, wake work and duration. Bound noisy-neighbor
  effects before raising limits. Do not silently create an additional physical
  shard that could release independently of current tenant authority.

## Initial slice and qualification

Start with a small fixed, trusted roster of at most four registration scopes,
each retaining the existing 16-app/one-engine cap and bounded relay work. This
is an initial headless qualification limit, not a public subscription promise.
No public issuer, account provisioning, Stripe integration, route, deployment,
runtime credential attester or cache/command/watch integration is authorised by
this decision. Changes to the physical owner namespace require an externally
fenced allocation/migration: quiesce the previous routes, cancel pending work,
never share writable authority or reuse grants, verify recovery before enabling
the new namespace. Restore must never silently reset a high-water mark.

Prove two registrations with isolated generation/tickets and connection limits,
selective and tenant-wide revocation on hot and hibernating sockets, no grant
resurrection, bounded noisy-neighbor behavior, storage failures, expiry and
offline denial. Constructor and idle operation do no SQL, timers, polling or
periodic refresh; count cold reads, writes per verified event/upgrade, hot
authority SQL and actual socket sends. Before activation measure representative
tenant density, real Cloudflare hibernation, close/output-gate behavior, CPU,
row meters and actual quota/cost. No savings are established by a local test.
