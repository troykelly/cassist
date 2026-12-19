# Private portal replay claim

An offline-qualified storage adapter for the sealed portal transaction's
private `claim({tag, expiresAt, retireAt})` port. This is not a Worker binding,
route, provider call, migration runner, or production admission policy. Do not
expose `claim` to requests or use it with unchecked markers. The sealed
transaction authenticates and fixes the epoch, tag and expiry/retirement tuple;
key/profile rollover must never derive a second tuple for an existing seal.
No request, cookie, browser ID, upstream code, or token enters storage.

Install the private schema on a virgin database under an independently fenced
epoch, not on first request. The two prepared statements reclaim at most four
due rows by the retirement-first primary key and attempt one conditional write.
There is no read-back of an existing marker and no retry. The ordered range
select and tuple-key delete avoid a secondary index and the SQLite optional
`DELETE LIMIT` build flag. The insert returns the constant `1` only for a new
marker. At least one write per winner and one later delete are expected in
steady state; four deletes and one insert are the statement-level maximum per
batch, including batches whose insert loses. Idle databases do not purge.

Use one private request-local binding per validated callback. The installer
must supply an independently trusted, environment-bound epoch with current
wall and elapsed milliseconds, and a synchronous irreversible aggregate
reservation before any batch. The reservation charges an attempt, the two
statements' worst-case verified row meters and checked storage headroom even on
ambiguity. It must enforce the backend-wide rate, outstanding work and storage
caps across workers, including backlog and expired-but-still-stored rows. The
adapter's result metadata checks are **after** a possible commit and are not a
cap by themselves. Do not refund unknown work or treat database size changes
as physical erasure. There is no automatic reservation fallback or live owner
implementation here.

Both SQL statements check the primary's actual clock against the qualified
arrival window; insertion also requires strictly before the sealed expiry.
Reclamation only covers already due retirement times. At receipt release,
check the same external epoch, expiry, elapsed bound and agreement of wall and
elapsed progression. The elapsed clock must include suspension; wall/primary
time must advance continuously with a bounded error and never roll back across
suspension, failover or reinitialization. Sampling can reject observed drift or
rollback; it cannot prove that both clocks did not pause or move together.
The primary time window is an admission check, not a hard upper bound on
execution, commit, or response. Require independently established bounds on
clock error, delayed admission/settling and partition recovery before enabling
reclamation. An application timeout is not a D1 cancellation or guaranteed
settling bound. If those assumptions cannot be qualified, leave this port
inactive. Retention policy must conservatively cover all remaining acceptance
windows, including old envelopes and configuration transitions.

For a new winner, require the exact two successful primary results, explicit
single-attempt metadata, a one-row constant insert marker, expected per-step
changes and bounded metering, and still-current authority at acknowledgment.
An exception, timeout, malformed or missing metadata, duplicate, reported
implicit retry or moved epoch denies release. A write may have committed when
release is denied. Never compensate, exchange, or authorize a retry on that
basis; start a fresh browser login. Hosted result-shape and retry evidence are
activation prerequisites, not inferred from the offline fixture.

Restore, database replacement, clock uncertainty or identity epoch change
must disable issuance, claims and exchange; fence and drain old deployments
and their outstanding work. Advance the epoch outside restored data and reject
all older seals before reopening. A database bookmark or version in restored
data is not that fence. Final token/session release needs its own current
authority check; this marker is neither a session nor a tenant grant.

Ordinary scaffold checks use the existing Node SQLite runtime. The fixture
executes the actual statements, tests boundary and failure results, and
examines the SQLite query plan on synthetic rows. Local row metadata is
simulated, not a measurement. Before activation, verify D1 primary routing,
atomic batch/RETURNING/clock support, result evidence, bounded examined rows,
physical storage and cost at empty, expiry-heavy and capacity conditions, and
rehearse restore fencing. See [D1 batches and routing](https://developers.cloudflare.com/d1/worker-api/d1-database/),
[D1 result metadata](https://developers.cloudflare.com/d1/worker-api/return-object/)
and [D1 write ambiguity](https://developers.cloudflare.com/d1/best-practices/retry-queries/).
This does not change the separate [tenant authority](../../docs/tenant-remote-authority.md).
