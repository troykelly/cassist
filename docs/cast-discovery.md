# Cast discovery: bounded local presence

**Decision for [#18](https://github.com/troykelly/cassist/issues/18), first slice.**
The engine owns a local cache of resolved Cast service presence, not a Cast
sender. This slice does not open a socket, contact a device, accept SDK terms,
launch an application or exercise playback controls. See the separate
[group capability and terms decision](cast-groups.md).

## Input boundary

Google describes `_googlecast._tcp.local` in its [discovery troubleshooting
reference](https://developers.google.com/cast/docs/discovery). Use the fully
qualified `_googlecast._tcp.local.` service only. The cache's input adapter is a
borrowed `Event` with a complete resolver snapshot or effective withdrawal;
it can accept production resolver callbacks without retaining raw DNS packets,
TXT data, hostnames or other services. The platform integration must:

- Use a local, interface-scoped DNS-SD resolver implementing
  [RFC 6762](https://www.rfc-editor.org/rfc/rfc6762) and
  [RFC 6763](https://www.rfc-editor.org/rfc/rfc6763). Browse only the selected
  service on approved LAN interfaces; do not send to public DNS or the cloud.
- Open a new interface token per browse generation and close it on interface
  loss, resolver restart or event loss. A recycled OS index is not the old
  generation. Serialize callbacks in source order and assign a positive,
  strictly increasing sequence per token, before handing them to the cache.
- Supply the decoded instance label (not its presentation escaping or full
  service name), SRV port, and the complete currently usable A/AAAA set on that
  interface. Use the minimum remaining lifetime of the contributing PTR, SRV
  and address records (and any record supplying metadata). Emit a withdrawal
  after the resolver has applied RFC 6762 goodbye/cache-flush semantics, not
  simply on receipt of a zero-TTL packet. Refresh before the lease expires.
- Timestamp at source observation on the same monotonic clock used to query the
  cache. Query on each read to prune expired paths. Never renew a lease from
  delivery time. On source overflow, rebuild the affected browse generation;
  do not silently drop an unbounded backlog. If an adapter cannot supply source
  order, scoped addresses or remaining TTL, it cannot fulfill this input contract.

The cache does not implement a complete resolver. For a raw-codec integration,
`RecordDiscovery` owns the cache and converts typed, bounded observations into
its existing events; it has no production ingress today. An independently
qualified resolver that already produces compliant snapshots can use `Event`
directly. A live Linux/macOS binding, wire decoder, approved interface selection,
query/refresh lifecycle, dependency and licence review, and hardware validation
are separate work. No fallback to undocumented Cast protocols.

## Typed record lifetime synthesis

The future decoder must validate DNS framing, class and exact service suffix
before projecting IN PTR, SRV and A/AAAA records. It provides complete batches in
contiguous source order on each open interface epoch; receipt time is local,
monotonic provenance, not authority derived from a DNS field. The public typed
adapter uses one exact stamp for both receipt and application. Application
cannot move time behind a prior read or observation. The owner closes the epoch on
detected loss. The adapter also closes it on missing sequence, capacity loss,
invalid batch or publication failure rather than offering a partial path.
It does not claim to detect all multicast packet loss.
Reject malformed wire input before assigning a typed sequence; that is not
local observation loss. Once the owner admits a typed observation it consumes
its sequence even if its records do not match current interest.

Lifetimes follow [RFC 6762 §10.1–2](https://www.rfc-editor.org/rfc/rfc6762.html#section-10.1):
a positive observation sets an expiry from its receipt stamp, capped at 4,500
seconds. A goodbye only shortens the exact existing record to at most one second;
a matching positive refresh can rescue it. Unique cache-flush records shorten
omitted siblings more than one second old to at most one second. Positive
siblings in the same batch and records heard at most one second earlier are
protected. Shared PTR does not flush its siblings. Unrepresentable positive
deadlines invalidate the epoch; grace never extends a representable expiry.
No query scheduling or refresh traffic is implemented.

A staged socket-free wire projection is compiled **only in engine unit tests**
with `domain` 0.13.1, default features disabled, as a development dependency.
It consumes complete multicast response payloads (the future ingress must
establish transport scope and reject local truncation), caps input at 9,000
bytes and 64 total questions/records, and exhausts all candidate-response
sections. Only Answer and Additional IN PTR/SRV/A/AAAA can feed the typed
cache. The parser checks framing and exact selected RDATA boundaries, preserves
decoded labels and raw TTL/flush; unknown/unselected RDATA is opaque, not cache
evidence. Queries and nonstandard responses are ignored. Multicast ID, AA and
TC are not admission flags. Malformed or conflicting projected observations
are discarded before mutation; empty projection consumes no sequence or time.
Valid nonempty projections consume one owner-admitted sequence even if typed
interest subsequently drops every record. Capacity loss or stale admitted
chronology is a separate epoch failure. This is not a production dependency,
receiver, live resolver or authorization mechanism. Production promotion needs
separate dependency-rights and ingress qualification.

The staged receiver timing seam accepts a trusted receipt interval and a
separate monotonic application time. The owner must serialize receipts in
source order on the exact interface epoch; nondecreasing lower bounds are a
consistency check, not proof of order between overlapping intervals. Bounds
must be ordered, no later than application, and less than one second old at
application even at the earliest bound. Trusted timing failure closes only
that epoch, independent of packet contents. Malformed bytes with valid metadata
advance neither the apply watermark nor the typed receipt frontier.

Positive lifetimes start at the earliest receipt bound, not delivery. Goodbye
and flush grace start at the latest bound and never extend a record's original
expiry. An omitted sibling is eligible for flush only when the new earliest
bound is strictly more than one second after its previous latest bound. If
uncertainty overlaps that threshold, a retained sibling can survive until its
original expiry. These are non-authoritative hints. A live receiver must
qualify timestamp provenance, clock continuity and ordering, and a consumer
needing stronger freshness must not act on an uncertain hint. The apply
watermark prunes expired parents before admitting delayed children; there is
no historical replay. No clock sampling, timers or I/O are added by this seam.

Record interest is scoped to the same interface. Retain SRV only for an instance
with live Cast PTR evidence; retain usable A/AAAA only for a host referenced by
a live local, nonzero-port SRV of such an instance. A single batch can establish
all three kinds of interest in any wire order. Orphan observations are discarded
and do not act as withdrawals. On expiry, prune dependents after the last live
reference ends, before admitting new parents at that stamp: a refreshed parent
can rescue children during grace, but its reappearance at the deadline cannot
resurrect them. Shared targets keep their addresses across expiry of one
reference while another qualifies. This intentionally does not cache SRV or
addresses before their parents; a later ingress must obtain missing answers.

Publication joins PTR, a single usable SRV, and all usable distinct A/AAAA for its
local target on the **same interface**. Conflicting SRV, a root or non-local
target, a zero port, or more than eight usable addresses withhold the path rather
than pick a subset. The absolute deadline is the earliest contributing expiry;
read-time reconciliation may replace the set but never renew a record. At the
advertised deadline the existing cache expires the old presence first, so a
surviving complete subset has a **new** presence token. This conservative reset
does not prove the device disconnected. A read after a gap cannot revive the old
token. No records confer routing authority, group classification or device identity.

The adapter caps input at 64 typed records per batch, 256 retained record slots
per link and 1,024 retained slots globally, including spare capacity. It keeps
compact instance labels and one canonical bounded hostname per host-bearing
record, never a packet, TXT, or a second retained path cache. It groups typed
records in per-link sorted storage, using group lookups instead of repeated
cross-product scans. Reconciliation scans raw records only for the dirty or
due links; idle reads check deadlines and the existing cache without scheduling
work. Bounded reusable scratch keeps only the current batch and reconciliation;
interest selection uses at most 320 temporary borrowed host keys plus selection
flags, not copied hostnames or another retained index.
Publishing a change still uses the existing cache's bounded linear path scan
per event (at most 256 paths); this is separate from the grouped join cost.

## Identity, bounds and capabilities

An instance name is a link-scoped DNS identity, not a device ID. Deduplicate
ASCII case variants on the same interface and canonicalize duplicate addresses.
Keep interfaces independent even if their names and addresses coincide; do not
merge across links by an unverified name or address. An address change replaces
that interface's previous address set. IPv6 link-local socket hints include the
OS scope index; all other hints still require explicit interface selection and
local routing checks. Loss, withdrawal or expiry invalidates a presence token;
rejoin issues a new process-local token. Reject old source sequences and closed
generations even after expiry; no unbounded tombstone store is needed.

`Kind` separates receiver, speaker group and unknown. DNS-SD alone provides no
public classification contract here. Only a supported source with affirmative
classification evidence may supply `Receiver` or `SpeakerGroup` (e.g. the
public Android Cast SDK exposes `CAPABILITY_MULTIZONE_GROUP`, subject to terms
and integration review). Otherwise use `Unknown`. Do not infer identity or
classification from TXT keys, display names, ports or the absence of a group
hint. Discovery provides no authenticated peer identity, group membership,
playability, clock evidence or permission. Treat discovered data as untrusted;
never connect based solely on an advertised address. A consumer must validate
reachability/routing, authorization and current capability again before use.
Unknown membership is not an empty roster. No group/member double-targeting or
synchronization claim follows from this module.

The fixed ceilings are 16 interfaces, 256 paths, 8 address inputs per path,
63 UTF-8 bytes per label and 4,500 seconds maximum lease (a local ceiling, not
an asserted Google TTL). Invalid input does not replace a live path; expiry
still advances. Excess new paths return a capacity error without evicting a
live path; valid capacity-rejected input still advances the source watermark.
Valid withdrawals and replacements work at capacity. Storage grows lazily;
vectors retain their bounded capacity after expiry, while label allocations
are released. Lookup, prune and interface removal scan bounded metadata, off
the render path; an ordinary refresh needs no new allocation. No internal
threads, timers, network traffic or queues.

## Verification

Tests use reserved documentation addresses and a fake monotonic clock. They
cover identity, deduplication, replacement, TTL, delayed events, time order,
withdrawal and rejoin, interface loss, classification, invalid inputs and
capacity. Run `cargo test --locked --offline -p cassist-engine --test cast_discovery`.
Typed lifetime tests are unit tests under `cast_discovery::records::tests`; they
cover batch admission, exact grace and contributor deadlines, conflicting data,
per-link scope and capacity, and representation sizes. Size/operation bounds and
synthetic tests do not qualify latency, packet decode cost or constrained ARM64.
The ignored `discovery_cost_probe` checks a synthetic full-cache refresh and
expiry workload, not a physical network or receiver. No test demonstrates
hardware sync, actual browse latency, supported group discovery or playback.
