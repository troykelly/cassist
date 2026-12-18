# Cloudflare cost audit and regression model

**No production savings established.** The original audit at `4704cce` and
`571ef45` covered pure policy. At the refreshed base `7707413` (including
#123 and #126), the repository also has headless WSS authority, real local
SQLite caching and tenant-quota composition. No Cloudflare Worker entry point,
binding, deployed service, account resource, or provider billing data is
established. This review does not provision or deploy.

## Inventory and decisions

| Scope | Evidence and cost decision |
| --- | --- |
| Landing, static Cast receiver code | [Landing](../landing/README.md) and [receiver instructions](../../receiver/AGENTS.md); no hosted build or configuration at baseline. Serve immutable public assets directly, not through Worker middleware, SSR or Worker Cache. Public static files are distinct from protected assets. No separate paid CDN or image pipeline just to serve these files. Measure route matches and charged invocations. |
| Customer, management, support, DNS | [Customer](../customer/README.md), [management](../management/README.md), [support](../support/README.md); placeholders, not live backends. Use static shells where possible; keep staff/account actions dynamic and authorised. Do not charge guessed zone plans, domains, seats or subscriptions to the model. |
| Control and connectivity | [Admission policy](../backend/remote-control/README.md) and [headless hibernatable WSS relay with SQLite authority](../backend/remote-browse-wss/README.md); only capabilities are dispatched by that relay. No production connector, Worker entry point, bound DO, alarms or deployed state. Use authenticated outbound WSS, DO hibernation, bounded event-driven handoff and backoff; no idle timers, periodic writes, remote mirror of LAN polling, unfenced replay or catch-up loops. Coalesce only superseded display observations, never commands or security changes. One authoritative transaction for durable admission; preserve a fresh check on dispatch. Service bindings can avoid a public HTTP hop but not CPU, DO or database fees. |
| LAN | [Architecture](../../docs/architecture.md#trust-boundary) keeps local/offline playback and control independent of registration and billing. The landed [Android route policy](../../android/routing.md) preserves healthy remote WSS across unsuccessful local probes; local-only work is not billed Cloudflare traffic. Do not extrapolate it as existing cloud waste. No cloud playback, including on failure. |
| Diagnostics | [Telemetry](../telemetry/README.md) is a pure validator and local opt-in gate; no endpoint, cloud writes or retained data. Keep diagnostics opt-in independent; retain no ingress body, request metadata or raw reports. For future non-sensitive service observability, drop benign invocation logs or sample where permitted, preserve required security/release audit evidence, and do not ship identical events twice. |
| Paid catalogue and artwork | [Protected browse](../../docs/remote-browse.md) is required; [headless composition](../backend/artwork-composition/README.md) implements gate, encrypted storage and tenant metering over real local SQLite and synthetic object/authority ports. No R2 binding or lifecycle job. Admit only visible items, using a bounded private encrypted cache; no preloading, public links, client persistence, or cross-viewer reuse. The composition already uses one exact private GET rather than HEAD+GET on a warm path, and a conditional PUT on successful cold fill. This is observed in synthetic ports, not R2. Preserve fresh authority/engine checks before decryption and release. Cancel or deny on stale authority. Preserve nonce/digest, ownership copies and image validation. Show bounded placeholders on failures, never a relay fallback. |
| State and quotas | [SQLite index](../backend/artwork-index/README.md) and [packed tenant quota](../backend/browse-quota/README.md) have real local statements, query plans and mutation counts; provider row meters and physical retention are not yet measured. Test targeted indexed reads and purge keys at realistic cardinality, including extra index writes; avoid no-op writes and per-request bucket LIST or quota scans. A soft abuse filter cannot replace authoritative hard reservations. Logical expiry and revocation fence reads independently of asynchronous purge; verify purge and retry idempotently. [R2 lifecycle](https://developers.cloudflare.com/r2/buckets/object-lifecycles/) is a backstop, not the minute-scale authority check. No extra backup copies of protected objects. |
| Stripe and email | [Hosted scope](../../docs/README.md#hosted-scope) requires both; no handlers, webhook retries or sending adapter present. Verify signatures against the raw body, dedupe verified event IDs durably, write changed entitlement atomically and reconcile out-of-order events. Do not query Stripe per frame or use stale entitlement. Use Email Routing and Email Sending only for necessary mail, with idempotent send tracking where architecture permits; routing-triggered Worker compute is separate. Stripe prices depend on region/contract and are not Cloudflare costs. |
| Future Android video previews | Required Cloudflare MoQ only when qualified; no deployed relay or retained publisher. [MoQ beta terms](https://developers.cloudflare.com/moq/) do not establish production pricing or usable cache/purge semantics. Exclude from the dollar total, not an assumed zero budget. Local Cast video is direct LAN only. Stream, generic media CDN, Images transformations, external sinks and Containers are not selected in this audit. |
| Release and environments | Only [scaffold CI](../../.github/workflows/scaffold.yml) is tracked; no deployable target here. Preview and production remain isolated. If they share a billing account, pool usage once; if they use separate accounts, model each, including each applicable fixed plan. Do not consolidate authority or bypass [release policy](../../docs/releases.md) to save money. |

**Original measured policy baseline:** At `4704cce` the [control benchmark](../backend/remote-control/policy.bench.mts)
ran 200,000 calls per case after 20,000 warmups, Node 26.15.1 on Linux arm64:
about 958 ns CPU for a 248-byte canonical command, about 3 ns for the 257-byte
reject. The [tests](../backend/remote-control/policy.test.mts) verify invalid
frames do not start storage work and replay does not admit a second command.
These are real local checks of avoidance already present, not Worker CPU billing,
network, persistence or savings from a deployed change. The refresh also ran all
84 cloud Node tests; the actual local SQLite probe and composition accounting are
summarized below. No running idle bill or actual billed query scans were
available to remove.

## Run offline

```sh
python3 -B -m unittest discover -s cloud/cost -v
python3 -B cloud/cost/scenarios.py
```

Use `estimate(plan, primary, other_account_usage, r2_rate="december")` from
[model.py](model.py). Supply one dictionary per UTC day per co-billed workload;
use the same dates and actual cycle length for each series. The model includes
full monthly allowances/fee, no partial-period proration; absent meters are
zero **inputs**, not observations. Include retained bytes from earlier cycles.
Resource inventories belong in one workload only; their maximum simultaneous
reported count is a planning estimate, not provider resource-count proration.
For storage use account-wide daily maxima if known; the sum of separate peaks is
an upper bound when they do not coincide. Daily peak normalization for D1, DO
SQLite and KV is a planning approximation, not a claim about undocumented
sampling. Do not add up storage byte snapshots to ingestion bytes.

## Public PAYG sources and metering, checked 2026-12-18 UTC

- [Workers Standard](https://developers.cloudflare.com/workers/platform/pricing/):
  $5/account-cycle once; 10M charged requests at $0.30/M excess, 30M CPU-ms at
  $0.02/M excess; no duration or general transfer fee. Free has 100k/day and
  10 ms/invocation. [Static Assets](https://developers.cloudflare.com/workers/static-assets/billing-and-limitations/)
  served without invoking dynamic code are free; requests entering Worker Cache
  can still be charged. Count Worker upgrades once, not Worker WS messages.
  A Service Binding adds no Standard request fee; include its CPU. Pages
  Functions join the same meters. Cron/Queue/Email Worker execution is not free
  just because the upstream product does not meter the same event.
- [Durable Objects](https://developers.cloudflare.com/durable-objects/platform/pricing/):
  1M requests and 400k GB-s/cycle; excess rounded up in **million** units at
  $0.15 and $12.50 respectively. One HTTP upgrade/RPC session/alarm is one
  request; incoming metered application messages are 20:1, output and protocol
  pings are not charged requests. Idle eligible for hibernation does not accrue
  duration even before eviction. Supply summed per-object active/nonhibernatable
  milliseconds, union overlapping handlers per object; 128 MB is 0.128 GB per
  billable object. Do not count idle socket wall-time for a hibernation-eligible
  implementation; include timers and pending I/O if they prevent eligibility.
  Free: 100k requests and 13k GB-s/day. SQLite included reads 25B/cycle, writes
  50M, storage 5 GB-month. Rates: $0.001/M rows read, $1/M written, $0.20/GB-month.
  Free: 5M reads and 100k writes/day, 5 GB total. Alarm scheduling and deletes
  can write rows. Legacy KV-backed DO is not a candidate.
- [D1](https://developers.cloudflare.com/d1/platform/pricing/) has its own rows,
  not a second DO bill, same row rates and allowances as DO SQLite; excess
  storage $0.75/GB-month after 5 GB-month and $0.10 per DB above 100k.
  Free: 5M reads, 100k writes/day and 5 GB/10 databases total. Price rows
  scanned/written, not rows returned or SQL statements. Above both row
  allowances an extra index write needs 1,000 fewer row reads to break even
  on row fees alone. Use D1 `meta.rows_read` / `meta.rows_written` and query
  plans before adding speculative indexes.
- [R2](https://developers.cloudflare.com/r2/pricing/): Standard 10 GB-month,
  1M Class A and 10M Class B per account-cycle, independent of Workers plan.
  Next whole GB-month/million over inclusion; $0.015/GB-month on the review
  date, [changes](https://developers.cloudflare.com/changelog/post/2026-12-08-r2-pricing-update/)
  to $0.0185 for new PAYG subscriptions Jan 1, 2027 or existing ones Mar 15.
  Use `r2_rate="new"` for full cycles at that rate; no mixed-cycle assumption.
  $4.50/M Class A (PUT, LIST), $0.36/M Class B (GET, HEAD), ordinary delete
  and egress free. Conditional PUT failures can still be charged. Storage is
  daily peak averaged over a 30-day standard month, not instantaneous TTL
  residency. IA has no inclusion, 30-day minimum and retrieval charges; its
  input `r2_ia_billed_peak_bytes` must already reflect minimum retention.
  Do not use IA for ephemeral artwork. Extra buckets are $0.10 over 100k.
- [Observability](https://developers.cloudflare.com/observability/pricing/),
  effective Dec 1, 2026: aggregated uncompressed ingested body **plus**
  attributes, 50 GB/cycle and $0.25/GB excess; separately 10 GB-month and
  $0.10/GB-month excess, sum daily maximum queryable bytes / 30. At seven days
  and steady rate, storage can cross inclusion at about 43 GB/cycle before
  ingestion crosses 50 GB. Free ingests up to 0.5 GB/UTC day. Paid 5 TB/day
  limit engages provider sampling; estimate only usage up to the documented cap,
  not the unpredictable post-cap sampled cost. Legacy Log Explorer and external
  destinations excluded; Workers Logpush delivered requests have a separate
  meter (10M then $0.05/M). Do not model legacy Workers Logs event fees on top.
- [Email](https://developers.cloudflare.com/email-service/platform/pricing/):
  inbound routing unlimited; paid sends to unverified destinations 3k/cycle
  then $0.35/1k. Accepted hard bounces count; rejected sends do not. Verified
  destinations free on both plans. A routing Worker is charged separately.
- [KV](https://developers.cloudflare.com/workers/platform/pricing/#workers-kv)
  and [Queues](https://developers.cloudflare.com/queues/platform/pricing/) are
  comparison meters, not selected authority or handoff services. KV counts keys
  even for batch calls; don't use eventually consistent KV for revocation.
  Queues count message write/read/delete, 64 kB chunks including metadata, retries
  and DLQ work; one batch is not one operation. Do not add a persistent queue
  just for idle health. Workflows, Hyperdrive and other unselected class-specific
  capacity/limits are outside this model; price separately if selected.

## Synthetic counterfactuals, separate accounts, USD per 30 days

| Workload | Before → after | Delta |
| --- | ---: | ---: |
| LAN only (no Worker, storage or telemetry) | $0.00 → $0.00 | $0.00 |
| 100 idle registered engines, one socket each, pinned DO vs hibernatable DO | $417.50 → $5.00 | $412.50 |
| Small hypothetical HTTP remote, 2k commands/day | $5.00 → $5.00 | $0.00 |
| Growth sensitivity, 2M commands/day, public extra Worker hop vs service binding | $62.70 → $44.70 | $18.00 |
| 100 stable off-network app-engine connections; local reprobes no longer trigger remote reconnects | $5.45 → $5.00 | $0.45 |
| Free burst, 80k real + 40k avoidable requests same UTC day vs 80k alone | exceeds 100k → $0.00 | availability, not USD |
| Hypothetical HTTP artwork traffic, 400k lookups/day, 10% fills, no extra HEAD | $17.54 → $13.22 | $4.32 |
| Independent storage sensitivity: 20 → 12 GB daily peak, same operations | $5.15 → $5.03 | $0.12 |
| 1M queries/day, 2,000 scanned rows vs 1; include extra index writes | $40.00 → $5.00 | $35.00 |
| Non-sensitive logs, 75 GB → 15 GB/cycle, seven-day retention | $12.00 → $5.00 | $7.00 |

The generic architecture [fixture](scenarios.py) exposes the unmeasured assumptions, including CPU,
IO/DO wall time, mutation counts and data size. These are sensitivity cases, not
traffic forecasts or additive savings. Each comparison varies one architecture
choice. In the local reprobe case, 8 hours/day ÷ 22.5 seconds × 30 days gives
38,400 unnecessary reconnects per client if every failed local probe tears down
healthy remote WSS. The scenario charges the Worker and DO upgrades separately,
not as duplicated Worker requests. It excludes any later refresh, reauthentication
work beyond the upgrade and rejected retries, so it isolates the reconnect effect.
The landed route policy already preserves the remote incumbent on negative or inconclusive local probes. This is a regression witness, not an unresolved defect. A negative local probe must not itself touch the cloud. On verified local return,
or when route or authority is actually lost, fence before dispatch and delivery;
never run local and remote app work in parallel or replay an uncertain command. Fleet retry/burst admission and
local continuity still need real adapter tests. R2 lower daily peaks do not
save if marginal fills/GETs cost more; capture both. A warm hit only avoids
engine upload/decode, not live checks, dynamic Worker work or R2 retrieval.
Never infer a dollar benefit from local timings or free egress bytes saved.

The first penny **at exhausted inclusion** takes 33,334 Worker requests,
500,000 Worker CPU-ms, 10M SQL read rows, 10k SQL write rows, 25k Queue
operations, 40 MB Observability ingest or 0.1 GB-month Observability storage.
A rounded DO/R2 meter jumps at a boundary even for one removed input unit, but
can save zero inside the same block. For example, going from 1,000,001 to
1,000,000 R2 Class A operations saves $4.50; from 1,000,002 to 1,000,001 saves
nothing. Compare exact before/after pooled totals; display totals to cents,
not fictitious invoice precision. Free quotas reset at 00:00 UTC, do not roll
over and are not a monthly allowance or automatic plan upgrade.

## Landed operation shapes and conditional dollar projections

At the earlier operation-count baseline the relay's SQLite authority was per
registration, while artwork/tenant quota were tenant-owned. The later tenant
owner retains registration scope inside a shared runtime (see below). Neither
headless composition wires protected catalogue operations onto the relay;
`engine.capabilities` is the only operation it forwards. The later local tenant
owner still needs production wiring, external authority and quota/cache
integration. Do not model a remote RPC as a reusable fence or claim the two
ports are an atomic integration.

Local evidence in the headless suites, on successful paths:

| Path | Local operations | Object-port calls |
| --- | --- | --- |
| Constructor / idle | Zero SQL; no periodic work | None |
| Authority load on needed first event | 1 singleton SELECT | None |
| New authority snapshot or spent upgrade lease | 1 conditional write; no renewal loop | None |
| Hot capabilities dispatch/result authority | 0 authority SQL | None |
| Metered cold browse | 7 SELECT statements, 9 search probes, 6 write operations | 1 conditional PUT |
| Metered warm browse | 5 SELECT statements, 8 search probes, 2 write operations | 1 GET |
| Pre-authority browse denial | 0 SQL | None |

The cold and warm counts exclude owner authority, exceptional cleanup,
initialization and secondary index entries. The added two singleton reads and
writes for admission and debit are required, not optional overhead. The private
composition's JOIN reduces statement invocations, not necessarily rows read.
Pre-authority denial reaches no private work; final denial consumes admission
already committed and does not debit a release. Real failures, deadlines and
cleanup require separate event counts. The 84 Node tests use real local SQLite,
WebCrypto and synthetic ports, not a Cloudflare runtime.

Local index probe (`node cloud/backend/artwork-index/cost.mjs`, SQLite 3.54.1,
1,024 rows including 8 stale, 5,000 loops): on this refresh the earliest expiry
lookup fell from about 191 to 0.47 microseconds; the expiry page fell from 200 to
9.6 microseconds; stale selection fell from 9.5 to 7.4 microseconds. Allocation
was 483,328 → 626,688 bytes. Both variants returned the same 1 next-deadline
row, 16 expiry rows and 8 stale rows. The probe reports result counts, plans,
elapsed time and allocated bytes. It does **not** measure row visits.
`EXPLAIN QUERY PLAN` shows a temporary sort and its replacement by an ordered
covering search; it cannot establish the number of entries inspected. Each
reserve and confirmed delete adds one lifecycle index entry mutation; the
cache-index tests also cover no-op transitions. These measurements are not
provider row or CPU-ms billing measurements.

[browse.py](browse.py) scales the local counts separately from modeled units:

- Hypothetical 1M completed cold fills and 12M warm hits in established WSS
  sessions: 67M SELECT statements, 105M search probes, 30M write operations
  before authority, index-entry and cleanup work. Under the explicit assumed
  one app request plus three/two engine proof reply frames respectively, the
  DO receives 40M metered messages (2M DO request equivalents). No Worker
  request for an established frame; a new upgrade would meter one Worker and
  one DO request. Outgoing messages do not count as DO requests. Each cold
  operation assumes one R2 Class A PUT; each warm one Class B GET. With the stated
  traffic and no other usage, the partial projection is
  exactly $5.87: $5.00 plan + $0.15 for 1M DO request equivalents above the
  1M allowance + $0.72 for 2M Class B GETs above the 10M allowance. The 1M
  Class A PUTs fit their own allowance. CPU, wall duration, rows, storage,
  other fees and retries are not included. This is not an expected total bill.
- If every application write operation meters exactly one row, and the account
  has another 25M DO SQLite writes, the same composition's 30M would incur
  $5 in extra writes. The hypothetical reference excluding 26M mandatory quota
  mutations costs $0 extra. This is $5 of attributed expense, not a saving to
  implement. Do not remove admission/debit. More efficient packing is already
  implemented; qualify actual cursor statistics before changing it.
- The existing quota fixture compares 24 packed SELECT/UPDATE pairs with
  a timestamp-indexed event ledger performing 24 inserts, 16 expired deletes
  and 40 explicit index mutations. Repeating 1,000 independent copies of that
  trace with the write allowance already exhausted and one row billed per
  mutation would reduce $0.080 in writes to $0.024 (conditional $0.056 reduction).
  This does not include bytes, CPU, WAL, or the alternative ledger's missing
  watermark and authority fences. The packed implementation is already landed;
  no observed provider savings follow from this attribution.
- With both DO row allowances exhausted, 1M cleanup lifecycles with one
  earliest-deadline query each and two extra explicit lifecycle index mutations
  have a read/write trade-off. Independently of the probe's output, assume
  the unindexed query reads all 1,016 current-generation entries (1,024 fixture
  rows minus 8 stale), the indexed query reads just its first qualifying entry,
  and each additional index mutation bills one write. Those illustrative
  assumptions give $1.016 of reads before, and $0.001 of reads plus $2 of writes
  after. Net added marginal cost $0.985 before invoice rounding;
  the bounded indexed cleanup remains necessary for reliability and latency.
  This is not a prediction of real index billing or an instruction to remove it.
- 20k genuine reconnect upgrades and 10k new snapshots would contribute 30k
  write operations, or $0.03 if those are each one row and the 50M allowance is
  exhausted. Never skip an effective snapshot or omit a durable lease spend.

These projections are separate account sensitivities, not additive totals or
forecasts. The generic scenarios above remain counterfactual comparisons and
none measures a production before/after bill. No account query was made.

## Scheduled expiry and tenant authority regression update

The later headless implementations add real local lifecycle primitives, not a
hosted service. The [storage lifecycle](../backend/artwork-storage/README.md)
uses exact immutable object attempts and a private atomic alarm-intent port.
The [tenant owner](../backend/remote-browse-wss/README.md) puts one paid
projection and up to four registration projections in a single runtime owner.
The protected quota/cache is not wired to that relay; issuer, key custody,
aggregate budget, restore and native alarm delivery are still launch gates.

The distinct [lifecycle fixture](lifecycle.py) keeps three forms of evidence
separate. It does not quietly populate the tariff engine's missing meters.

### Scheduled descriptor mutation counts

Compare `dbe593f0` (#137, separate work table) and `cb846afd` (#140, sparse descriptor),
for one successful equal-TTL fill through confirmed expiry deletion. The local
[storage regression](../backend/artwork-storage/storage.test.mjs) asserts
7 mutation statements for this path; offline stdin runs of both exact source
fixtures observed 10 → 7. The all-state diagnostic covering
index stays; the active eligibility marker and nullable retry fields replace
the separate mutable scheduling row. Other counters are not provider meters.
For one million clean lifecycles this is 10M → 7M application mutation
statements; a schema-level estimate that includes explicit secondary index
entry operations gives 18M → 15M logical mutations. Its decomposition is:

| Phase | Separate work table | Sparse descriptor |
| --- | ---: | ---: |
| Reserve | 6 | 5 |
| Equal-TTL publish | 2 | 2 |
| First claim | 4 | 3 |
| Exact successful confirmation | 6 | 5 |

These include estimated table/index mutations, not measured SQLite physical
page accesses, actual row-count billing, quota, authority or alarm work. The
same expiry key is not rewritten at equal publish. One PUT and one exact
DELETE are common to both versions, no HEAD or LIST. At 1M PUTs the R2 A
allowance would cover those PUTs in isolation, not necessarily with co-billed
traffic. R2 DELETE is not a Class A charge. Neither design changes external object retention or egress in this
trace. No inference about outage, failed refund or retry workloads.

Assuming each estimated logical mutation meters exactly one DO SQLite written
row and other account traffic has exhausted the 50M allowance, write-only
projection including plan fee: $23 → $20. If the allowance still covers both
workloads, the same projection is $5 → $5. This is not a Cloudflare bill, and
must not replace the separate cache/authority/quota meters with a duplicate
full lifecycle count. Add only non-overlapping incremental counts when
constructing a single account scenario.

### Pending overdue wake

A later alarm optimization preserves a still-unconsumed pending wake when
both it and the next eligible head are overdue at the same trusted sample.
The integrated fixture with three distinct expiries 300, 301, 302 and unknown
delete receipts demonstrates claim replacements 3 → 2, not a reduction in
provider invocation count. One initial foreground arm is common and outside
that measured claim comparison. At now 302, after consuming the initial wake,
the old exact-head reconciliation would arm 301, then 302, then the first retry
(6302). The new path arms 301 then 6302. All three attempts remain charged
and due for retry; no successful delete/refund or null clear occurs. Equal
expiries 300/300/300 produce two claim replacements in either implementation;
an isolated claim produces one in either. The checked-in regression runs the
new path; an offline extension through stdin compared both exact implementations
(`cb846afd` and `cef394e`) across 1–8 items, without editing either fixture.
Run [the offline checker](check_alarm_cohorts.py) with Node 26 and two existing
clean checkouts (paths are examples):

```sh
python3 -B cloud/cost/check_alarm_cohorts.py ../cache-write-reduction ../due-alarm
```

The largest cohort reserves 8 attempts at time 100, same generation, deadlines
300–307 (or all 300), and publishes at time 100 with unchanged deadlines. One
simulated delivery consumes the common initial alarm at the last expiry. Each
exact DELETE returns unknown and advances the fixture clock by 1 ms; no other
events or later retry deliveries run. The checker measures non-null claim
replacements and verifies that all charges survive.

For the deliberately idealized one-turn cohort of 1–8 already-due descriptors
(no unrelated work, no concurrent consumption of the preserved wake, no time
crossing the next retry deadline, unknown deletes), the offline run observed N →
min(N,2) distinct-deadline claim sets or equal min(N,2) sets on both sides.
These are local alarm-port replacements, not an eight-item provider run. The
bounded loop attempts at most eight deletes and examines at most 32 candidates per
wake. More than eight or staggered deadlines, interleaved operations and
unknown retries can have more deliveries; do not multiply a cohort count by
an unrelated total number of fills. Count actual retry/confirmation after this
trace separately from the initial attempt.

[DO pricing](https://developers.cloudflare.com/durable-objects/platform/pricing/)
specifies each `setAlarm()` is billed as one written row, and an alarm
invocation meters a DO request. A synthetic non-null `replace` is an intent,
not an observed API call; null clears are not asserted to be `setAlarm`.
Provider cancellation costs, delivered wake count, active wall time and
retriable delivery must be measured. For 10k copies of the three-distinct
fixture with one invocation and one foreground set each, **if** every non-null
replacement maps to one `setAlarm` and the row allowance is exhausted, partial
projection $5.04 → $5.03. The common 10k native deliveries would remain within
the DO request inclusion absent other requests. This does not model subsequent
retries, deletes, CPU or storage. No-work idle owners have no application
alarm sets, event deliveries or SQL in the headless design. Both baselines
already share that property; no idle saving is ascribed to this change.

### Tenant-scoped paid authority

Synthetic SQLite/runtime fixture of one app plus one engine per registration
on the multi-registration owner, extending the checked-in
[tenant regressions](../backend/remote-browse-wss/tenant.test.mjs) through
stdin in three offline runs (no repository modification):

| Active registrations | Cold SELECTs across reads | Hot SELECTs | Cold paid-revoke SELECTs / UPDATEs | Exact cold replay SELECTs / UPDATEs | Tag lookups on each invalidate | App closes on replay |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 2 | 0 | 2 / 1 | 2 / 0 | 4 | 1 |
| 2 | 3 | 0 | 3 / 1 | 3 / 0 | 8 | 2 |
| 4 | 5 | 0 | 5 / 1 | 5 / 0 | 16 | 4 |

Cold state is reloaded once per needed parent and child; there is no
constructor/idle SQL. Each accepted upgrade still spends a child lease by
conditional write. Replaying the same revision after deliberately losing the
first close operations completes closure of all affected app sockets. Do not
skip this work on cold replay or after partial failure. Distinct verified
revisions with unchanged paid terms still advance the durable revision;
not every semantically equal projection is a no-op. The table is for one
app per registration, not all 16 possible app grants or a production load.
Tag calls, attachment work and closure are native runtime work, not asserted
SQL or billed requests. Zero hot SQL does not imply zero CPU, zero authority
checks or zero active DO wall time.

Comparison reference is a *hypothetical* equivalent fanout of one durable
paid snapshot per registration, not a separately deployed baseline. For 10k
paid changes covering four registrations and row parity with exhausted write
allowance, 40k → 10k writes gives partial projection $5.04 → $5.01. No
conditional dollar saving for redundant tag lookups until actual CPU or
duration data supports it. Same-owner synchronous authority and fresh fencing
must be preserved; cross-owner effects are explicitly outside this model.

These three comparisons are distinct synthetic sensitivities, not an additive
budget or invoices. Compare actual per-event row counters, `setAlarm` calls,
delivered invocations, co-due owner/deadline histograms, retry outcomes, R2
operations and authenticated all-phase workload before claiming one-cent
savings. Local statement and timing data do not establish Worker CPU-ms or DO
wall-clock GB-s. Do not remove required authority, quota, purge or retry work
to meet a synthetic dollar goal.

Before a hosted release, obtain representative, non-sensitive preview counters
for request/upgrade/role and status classes, per-object billed active wall time
and wakes, Worker CPU, row and storage-class operations, daily peaks and
log volume. Use the actual [SQLite cursor `rowsRead` and `rowsWritten`](https://developers.cloudflare.com/durable-objects/api/sqlite-storage-api/)
from completed SQL operations, not statement count or a query-plan proxy. Measure
preview Worker CPU and per-object billed wall time separately; no account access
is needed for the offline regression fixture. Capture new grants, cold loads,
actual changes, expiry and retry events, not periodic telemetry or private keys.
Qualify actual R2 exact acknowledgement, ambiguous PUT quarantine and recovery,
key custody, and the one-shot earliest real expiry/retry alarm with zero empty
sweeps. Implement tenant-wide hard aggregate admission and revocation barriers
before binding or releasing the infrastructure. Explicitly measure idle,
reconnect, revocation, failure/retry,
queue depth and storage contention; prove retention/purge and do not weaken
authority checks to reduce spend. Reconcile metered estimates to authorised
billing evidence including co-tenants, tax, contracted rates and credits. This
audit neither obtains nor asserts that evidence.
