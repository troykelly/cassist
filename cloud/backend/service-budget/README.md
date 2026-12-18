# Static private service budget (#40)

This is a headless, one-time allocation and debit primitive. It is neither a
Worker nor an account spending limit. There is no public route, live provider
meter, deployment, signing/custody implementation or authorisation bypass.
[Local operation](../../../docs/architecture.md#trust-boundary) remains independent.

## Contract

A trusted commissioning process first checks the complete allocation inventory
against the [offline PAYG model](../../cost/README.md), including other account
usage, fixed charges, unsupported products, setup, rejected ingress, physical
storage and cleanup. Authenticate and pin the **same immutable manifest** in every
owner, not merely matching epochs. That external trust and single-owner routing
are prerequisites, not supplied here. Each `allocationFor` call validates the
entire bounded roster (1–1,024 unique owners), fixed environment and epoch,
finite window (at most 31 days), and vector conservation. Each meter's sum of
customer and cleanup allocations must fit the independently approved service
ceiling. Identifiers are private 64-hex references; no secrets or payloads.
Neither the manifest parser nor a supplied `clock` authenticates anything.

`provisionBudget` is a single **verified virgin** owner transaction before the
window; no install on request, top-up, rollover, grant reuse or migration. An
existing table denies provisioning. `openBudget` attaches to that owner's
existing ledger without touching storage. A missing or mismatched ledger denies
work when first needed. Use a single trusted composition per actual SQLite DO
storage (not multiple aliases/independent processes); a replacement instance
burns old tranches and cannot revive them. Do not restore any spent grant from a
backup: externally fence all affected epochs and reauthorise a new isolated
allocation. Neither the local schema nor a WeakMap proves provider exclusivity,
virginity or non-rollback. There is no automatic successor grant.

Debit exact nonnegative safe-integer vectors, with every supported meter present
and no other fields. `work` and `cleanup` take a trusted worst-case vector and a
synchronous start callback. The callback is invoked only after durable debit,
or against a previously durably precharged local tranche. It must initiate its
one bounded operation synchronously inside the caller's independent authority
fence. No reusable permit, refund, credit transfer, delayed callback or retry of
ambiguous effects. For asynchronous downstream work, reserve its complete
worst-case vector before initiation, bound the operation, and re-enter separate
live authority and budget checks at any subsequent release or additional work.
A thrown callback burns remaining local tranches and propagates the exception;
there is no claim of atomicity between SQL and external side effects. Do not
replay an intent based on this return value. The library does not replace
[tenant rolling request and payload quotas](../browse-quota/README.md), replay
fences, encryption/authority, or actual send/drop semantics.

The step vector caps optional unused local credit per dimension: only a needed
meter is topped up, to at least the immediate charge and at most the configured
tranche target (unless the immediate charge is larger). A refill is one singleton
SELECT and conditional UPDATE in a synchronous transaction. No per-frame
central DO; no SQL while local credit suffices, no persisted idempotency event
rows, no idle wakes, refreshes or timers. Destroying a process discards unused
credit forever. Exhausted observed durable upper bounds prevent pointless
reads in that instance. Cost is bounded to fixed vectors and a single ledger
row per owner, not proportional to request history. No hidden refunds, even on
crash, ambiguous commit or failed provider work. Reserve metering overhead too;
for example allow worst-case local row reads/writes including refill and disable
work in each operation's budget. Denied ingress and failed initial reads may
already cost money; budget or contain them independently before owner dispatch.

`disableWork` durably zeroes the customer lane and discards its local balance;
cleanup remains separate and can never borrow customer allocation or vice versa.
Duplicate disable does no mutation. A failed durable disable faults the local
instance; the trusted host must close admission independently and prove disable
before reopening any instance, or remain disabled. Stop new work and release
on expiry, missing scope, clock/storage fault or exhaustion; security fencing
and emergency route disable remain independent. Both lanes have a finite common
window: stop customer admission sufficiently early to drain bounded work inside
it; allocate cleanup capacity and a qualified outer retention/cleanup policy
before enabling. Expired or exhausted cleanup does not imply deletion or permit
an optimistic refund. Cleanup cannot magically outlive a finite service budget.
Clock is a trusted nondecreasing owner time, not client wall time; rollback is
detected in-memory and against the latest durable debit sample on refill.
Rollback between unpersisted samples across restart cannot be detected locally;
qualify trusted cross-restart time or deny recovery externally. Do not claim a
provider-backed budget clock from these synthetic tests.

## Model units and limits

The fixed vector names deliberately match the selected inputs to
[`cloud/cost/model.py`](../../cost/model.py). CPU and DO active time are integer
milliseconds, incoming WSS application messages are raw counts (the model
converts them to request equivalents), R2 A/B and SQL rows are counts. Use actual
provider row metering when qualified, not assumed SQL statement counts. Peak byte
meters are **cumulative reserved upper bounds** in this primitive: never recycle
them on delete; use this cap as a conservative upper bound for *each* daily peak,
carry retained objects across cycles, include actual allocated DB pages and
backups, and allow for simultaneous retention before proven purge. This is not
an allowance to retain any protected content beyond its separately enforced TTL.
No other products or charge dimensions silently have zero cost: exclude their
activation until separately budgeted, including observability, email, D1,
MoQ, bucket counts and deployment infrastructure. The model uses account-level
shared inclusion and exact unit rounding. Free daily limits do not roll over;
use one UTC-day grant or a proved daily envelope, and independently budget R2's
monthly paid-overage exposure even on Workers Free.

Actual [Workers and Durable Objects spend limits](https://developers.cloudflare.com/billing/manage/spend-management/)
are separate account backstops, delayed and not a maximum invoice guarantee.
Worker requests, hostile/rejected ingress and active duration may be charged
before an owner can deny them; stored data can remain billable after pause.
Account tiers, retained bytes, telemetry, costs from other workloads and failed
cleanup must be understood before any release. A hard product-work budget is
not a hard provider invoice limit and cannot claim a penny saved on a live bill.

## Verification

Run `node --test --test-forbid-only cloud/backend/service-budget/budget.test.mjs`
and the [cost model tests](../../cost/README.md#run-offline). Synthetic SQLite
fixtures exercise conservation across owners/lanes, default deny, refill and
restart burn, exact SQL operation counts, permanent disable, time bounds,
transaction faults and corrupt ledgers. Production signed allocation inventory,
trusted time, rollback exclusion, complete charging/cleanup bounds, provider
account protection and release automation remain activation prerequisites.
