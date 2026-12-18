# Cloudflare cost audit and regression model

**No production savings established.** At audit bases `4704cce` and `571ef45`, the tracked cloud
code is pure policy, not deployed traffic. The latter also contains the shared
[app wire contract](../../api/app-wire/README.md) and
[event-driven routing requirements](../../docs/ws-routing.md), not a runtime. This review counts repository behavior,
not account resources, invoices or usage. Nothing here provisions or deploys.

## Inventory and decisions

| Scope | Evidence and cost decision |
| --- | --- |
| Landing, static Cast receiver code | [Landing](../landing/README.md) and [receiver instructions](../../receiver/AGENTS.md); no hosted build or configuration at baseline. Serve immutable public assets directly, not through Worker middleware, SSR or Worker Cache. Public static files are distinct from protected assets. No separate paid CDN or image pipeline just to serve these files. Measure route matches and charged invocations. |
| Customer, management, support, DNS | [Customer](../customer/README.md), [management](../management/README.md), [support](../support/README.md); placeholders, not live backends. Use static shells where possible; keep staff/account actions dynamic and authorised. Do not charge guessed zone plans, domains, seats or subscriptions to the model. |
| Control and connectivity | [Admission policy](../backend/remote-control/README.md) only: no connector, queue, Worker entry point, DO, alarms or deployed state. Use authenticated outbound WSS, DO hibernation, bounded event-driven handoff and backoff; no idle timers, periodic writes, remote mirror of LAN polling, unfenced replay or catch-up loops. Coalesce only superseded display observations, never commands or security changes. One authoritative transaction for durable admission; preserve a fresh check on dispatch. Service bindings can avoid a public HTTP hop but not CPU, DO or database fees. |
| LAN | [Architecture](../../docs/architecture.md#trust-boundary) keeps local/offline playback and control independent of registration and billing. Existing LAN polling on the separate Android workstream is real client work, not billed Cloudflare traffic. Do not extrapolate it as existing cloud waste. No cloud playback, including on failure. |
| Diagnostics | [Telemetry](../telemetry/README.md) is a pure validator and local opt-in gate; no endpoint, cloud writes or retained data. Keep diagnostics opt-in independent; retain no ingress body, request metadata or raw reports. For future non-sensitive service observability, drop benign invocation logs or sample where permitted, preserve required security/release audit evidence, and do not ship identical events twice. |
| Paid catalogue and artwork | [Protected browse](../../docs/remote-browse.md) is required but not implemented at this baseline. No R2 bucket, storage binding, SQL schema, index or lifecycle job. Admit only visible items, using a bounded private encrypted cache; no preloading, public links, client persistence, or cross-viewer reuse. One conditional **design option** is a single private GET rather than HEAD+GET, with fresh authority/engine checks before decryption and release; cold misses can themselves consume a GET. Cancel or deny on stale authority. Preserve nonce/digest, ownership copies and image validation. Show bounded placeholders on failures, never a relay fallback. |
| State and quotas | No actual writes, retained objects, scans or quota operations to remove. Test targeted indexed reads and purge keys at realistic cardinality, including extra index writes; avoid no-op writes and per-request bucket LIST or quota scans. A soft abuse filter cannot replace authoritative hard reservations. Logical expiry and revocation fence reads independently of asynchronous purge; verify purge and retry idempotently. [R2 lifecycle](https://developers.cloudflare.com/r2/buckets/object-lifecycles/) is a backstop, not the minute-scale authority check. No extra backup copies of protected objects. |
| Stripe and email | [Hosted scope](../../docs/README.md#hosted-scope) requires both; no handlers, webhook retries or sending adapter present. Verify signatures against the raw body, dedupe verified event IDs durably, write changed entitlement atomically and reconcile out-of-order events. Do not query Stripe per frame or use stale entitlement. Use Email Routing and Email Sending only for necessary mail, with idempotent send tracking where architecture permits; routing-triggered Worker compute is separate. Stripe prices depend on region/contract and are not Cloudflare costs. |
| Future Android video previews | Required Cloudflare MoQ only when qualified; no deployed relay or retained publisher. [MoQ beta terms](https://developers.cloudflare.com/moq/) do not establish production pricing or usable cache/purge semantics. Exclude from the dollar total, not an assumed zero budget. Local Cast video is direct LAN only. Stream, generic media CDN, Images transformations, external sinks and Containers are not selected in this audit. |
| Release and environments | Only [scaffold CI](../../.github/workflows/scaffold.yml) is tracked; no deployable target here. Preview and production remain isolated. If they share a billing account, pool usage once; if they use separate accounts, model each, including each applicable fixed plan. Do not consolidate authority or bypass [release policy](../../docs/releases.md) to save money. |

**What was measured:** On this baseline the [control benchmark](../backend/remote-control/policy.bench.mts)
ran 200,000 calls per case after 20,000 warmups, Node 26.15.1 on Linux arm64:
about 958 ns CPU for a 248-byte canonical command, about 3 ns for the 257-byte
reject. The [tests](../backend/remote-control/policy.test.mts) verify invalid
frames do not start storage work and replay does not admit a second command.
These are real local checks of avoidance already present, not Worker CPU billing,
network, persistence or savings from a deployed change. No running idle bill,
query scans or request-logging baseline was available to remove. Do not add a
runtime just to turn a projection into a code change.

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
| Small paid remote, 2k commands/day, assumed event-driven both ways | $5.00 → $5.00 | $0.00 |
| Growth sensitivity, 2M commands/day, public extra Worker hop vs service binding | $62.70 → $44.70 | $18.00 |
| 100 stable off-network app-engine connections; local reprobes no longer trigger remote reconnects | $5.45 → $5.00 | $0.45 |
| Free burst, 80k real + 40k avoidable requests same UTC day vs 80k alone | exceeds 100k → $0.00 | availability, not USD |
| High artwork traffic, 400k lookups/day, 10% fills, no extra HEAD | $17.54 → $13.22 | $4.32 |
| Independent storage sensitivity: 20 → 12 GB daily peak, same operations | $5.15 → $5.03 | $0.12 |
| 1M queries/day, 2,000 scanned rows vs 1; include extra index writes | $40.00 → $5.00 | $35.00 |
| Non-sensitive logs, 75 GB → 15 GB/cycle, seven-day retention | $12.00 → $5.00 | $7.00 |

The [fixture](scenarios.py) exposes the unmeasured assumptions, including CPU,
IO/DO wall time, mutation counts and data size. These are sensitivity cases, not
traffic forecasts or additive savings. Each comparison varies one architecture
choice. In the local reprobe case, 8 hours/day ÷ 22.5 seconds × 30 days gives
38,400 unnecessary reconnects per client if every failed local probe tears down
healthy remote WSS. The scenario charges the Worker and DO upgrades separately,
not as duplicated Worker requests. It excludes any later refresh, reauthentication
work beyond the upgrade and rejected retries, so it isolates the reconnect effect.
A negative local probe must not itself touch the cloud. On verified local return,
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

Before a hosted release, obtain representative, non-sensitive preview counters
for request/upgrade/role and status classes, per-object billed active wall time
and wakes, Worker CPU, row and storage-class operations, daily peaks and
log volume. Explicitly measure idle, reconnect, revocation, failure/retry,
queue depth and storage contention; prove retention/purge and do not weaken
authority checks to reduce spend. Reconcile metered estimates to authorised
billing evidence including co-tenants, tax, contracted rates and credits. This
audit neither obtains nor asserts that evidence.
