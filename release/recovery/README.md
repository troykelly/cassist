# Durable release decisions

This standard-library Python slice implements local admission, checkpointing,
recovery decisions and the single atomic completion decision in the
[release policy](../../docs/releases.md). A local receiver quarantine adapter
can dispatch one private stage operation; Linux also has a private native binary
staging adapter. **Neither enables delivery.** The coordinator
has no provider adapters, credentials, networking, webhook, scheduler, live
health checks or publication. The checked-in inventory still fails admission.
It still demands every target, although a [release](../flow/README.md) may now leave
out targets. Releases that hold only downloads do not use this store: a public file
has no installed state here to roll back, and a mistake needs a new version.

## Authority and state

- Run trusted automation from protected `main`. Admit only the `VerifiedRelease`
  returned by the [authority verifier](../authority/policy.py), not an object
  constructed from a webhook. Use the pre-pinned manifest digest and trusted
  content-addressed [evidence](../inventory/README.md). Admission reads the exact
  inventory from the authorized Git commit, checks all required paths and targets,
  and commits the immutable inventory and manifest bytes, publication identity,
  and ordered recovery plan. A duplicate must match the full binding. Do not
  re-verify an old tag against today's `main` as a substitute for preserving its
  authorized identity. Trusted automation must retain authorized inputs.
- Give the coordinator the one shared [Android ledger](../README.md) for both
  tracks. In the Android manifest mappings supply the canonical `versionName`,
  decimal `versionCode`, and logical `track` (`open-testing` or `production`).
  Actual provider track IDs must be verified by the future adapter. Reserve under
  the delivery lease, after recording a durable admission ticket. If the host
  dies before admission commits, `pending_admission()` identifies the CalVer
  to replay with the identical binding. No delivery or new admission proceeds
  until the interruption is reconciled. A reservation is never recycled.
  This is **not** a cross-database transaction. All allocator users must follow
  the same global delivery coordination; do not race out-of-band reservations.
- Provision one `Store` in one protected pre-existing directory on a durable
  local POSIX filesystem, with a trusted repository ID and stable authority ID
  (a 64-digit lowercase hex identifier). Initialize explicitly once. Routine
  operations never create a missing database or lock. Protect the directory,
  database, SQLite journals and lock inode from replacement or deletion. Use
  consistent backups of both stores while quiescent. Missing, stale or rolled
  back authoritative state is not recovered by initializing a new store. An
  authority ID is a configuration check, not proof against a stale disk image.
- `Store.delivery()` takes a non-expiring OS lease across **both** channels.
  Only one unresolved release is admitted across both channels; lease release
  during pending review does not remove that restriction. Never act on a
  permit outside its lease. Do not fork or detach a mutation worker; remote
   work may outlive a process and must be reconciled independently. This is
   single-host coordination, not a distributed lock or remote fencing token.

## Discover restart work

After acquiring `Store.delivery()`, trusted automation can call
`turn.recovery_head()` without supplying a guessed CalVer. One read-only
transaction reports:

- `AdmissionHead`: the canonical parsed version and digest of the interrupted
  admission ticket. It takes precedence over a quiescent, same-channel forward
  predecessor during successor admission. Replay `admit()` with the exact
  original trusted inputs; this digest identifies the ticket, not those inputs
  or authority to reconstruct them.
- `Status`: the sole unresolved release across both channels, with its binding,
  decision, any pending operation and persisted retry deadline. Follow the
  existing transition and reconciliation rules for that decision. A pending
  operation is not a permit, even if the previous worker obtained one.
- `None`: neither an admission ticket nor an unresolved release is present.
  This does not say anything about current remote state.

Discovery refuses inconsistent ticket, unresolved release or pending-operation
state it observes; it is not a database integrity audit of historical releases.
A pending stage requires a `new` target, even when the release is stopped and a
private copy may already exist. The copy is not a checkpoint.
It does not write an intent, clear a retry, issue a permit, observe any provider
or change a channel pointer.
`current(channel)` still reports the last completed release, not restart work.
This API supplies restart discovery to a future executor; it does not add one.

## Private Linux binary staging

`dispatch_native_stage()` is a trusted coordinator call under the same live
delivery lease. It requires the current admitted `stage` operation for
`engine-linux-amd64` or `engine-linux-arm64`. The immutable admitted manifest
provides the exact raw `binary` digest and the existing operation key names
the slot; there is no new version, authorization, or release ledger. Preserve
the pinned source and sink directories across retries. The raw source is the
existing `artifacts.<target>.binary` leaf, not an archive. Upstream artifact,
rights and admission checks are still required; the local ELF64 header check
only rejects wrong machine/class/type, not loader or distro incompatibility.

The trusted executor supplies a pre-existing owner-only `0700` root on a
qualified local Linux filesystem, separate from credentials and application
state, and a protected `0500` or `0700` release source directory. Keep their
ancestors, the executor UID and `/proc` trusted; do not share the sink with
in-place writers. Use a qualified Linux CPython, working `O_TMPFILE` and
`/proc/self/fd`, directory `flock`/`fsync`, and working `posix_fallocate`.
Unsupported operations fail closed. Positive free-space and inode reserve
floors are deployment inputs: the check uses available blocks, rounded
candidate size and inode availability, then preallocates. This protects
against routine low capacity, not other writers consuming a shared filesystem
after the check. The candidate cap is 128 MiB and each pass uses at most one
1 MiB buffer. No archives, subprocesses, downloads or payload execution.

The existing root lock serializes local callers. Staging allocates one unnamed
inode, streams and validates exact bytes, and syncs a private `0400` payload.
It closes the writable descriptor before linking the inode into the slot via
an atomic no-replace link. There are no named pending files to clean up; the
kernel releases an unlinked inode when the last descriptor closes. After
link, the adapter reopens and verifies owner, mode, link count, inode and
digest, and syncs the file and directory. A submit is not a checkpoint:
retry independently verifies retained bytes and the original source. A
foreign or mismatched slot fails closed and is never replaced or removed.
Process-death recovery depends on the pinned lease and roots. Power-loss
durability depends on the qualified filesystem and hardware honoring sync.

This does not switch or roll back the running executable, set an executable
bit, manage retention, modify CASL or credentials, or change target readiness.
Installed-host/Pi qualification, service restart/health, persistent-state
compatibility, selection/rollback policy and eventual safe retention remain
separate work. The tests stage tiny, non-runnable synthetic bytes only.

## Private native selection

[`selection.py`](selection.py) keeps one private row per native root: the
selected slot, the slot it replaced, and the last decision. It launches nothing.
The channel's published release, the one `current(channel)` reports, is the only
baseline. Every change needs a fresh proof for the exact record, coordinator
generation and lease, and is a compare-and-set in one durable SQLite commit.

- **Select** replaces only the published, `complete` release. The one exception
  is a running release that is forward-only, normally a forward successor. It
  may replace any older selected slot: forward-only is never cleared, so it
  cannot roll back to what it replaced.
- **Rollback** goes only to the published, `complete` release, even if the row's
  `previous` names another. Every later release of the channel, other than the
  one rolling back, must be proven not to hold the target.
- **Order on failure:** resolve the activation, roll the selection back, hand
  off and observe the restore, then call
  `finish_rollback(version, selections=...)` with every provisioned selection.
  It refuses while one still names the failed release, when an ordinary
  rollback is still possible. The argument is optional: the coordinator does
  not know which roots exist, so an omitted selection is not detected.
- **`repair_baseline()`** returns a stranded row to the published release: a
  selected release that was restored without a selection rollback, or a row
  older than the published release. It can run while a newer release is open,
  if that release is clear as defined below. Repeating it verifies the row and
  writes nothing. `repair_no_effect()` remains for a caller that holds the exact
  quiescence receipt.

Repair and rollback read the coordinator's audit and target states. A release
later than the published one is clear only in one of these cases:

- It was exposed, its restore was then observed `MATCH`, and it is closed as
  `restored`.
- It was never exposed, and its last activation record is `QUIESCENT`. What was
  decided afterwards does not matter, but a new activation intent does.
- It has no activation observation, and it is not itself in `rollback` or
  `forward`.

Anything else refuses. Resolve the operation and close the release, or, if it is
forward-only, continue it or admit its successor. These are recorded
observations, not a new look at the host.

Rows written before these rules need no migration, and the schema is unchanged:

| Existing row | What happens |
| --- | --- |
| Restored release still selected | `repair_baseline()`, before or after the next admission, while every later release is clear. A running forward-only release may also be selected over it |
| Newer release selected over a restored one, still running | It may complete and become the baseline. If it fails, rollback goes to the published release, not to `previous` |
| Rolled back to a restored release, newer release still in rollback | `repair_baseline()` once its activation is resolved and any restore is undispatched or resolved. The row stays a `rollback` of the same release, so its restore handoff can continue |
| Rolled back to a restored release, newer release then made forward-only | `repair_baseline()` if the newer release was never exposed and its activation is `QUIESCENT`. Otherwise repair refuses, and the newer release (if it continues) or its forward-only successor is selected over the row |
| Any of these, with every later release closed as `restored` | `repair_baseline()` |

No automation calls these methods yet. The audit has no index for the evidence
query, so each rollback or repair scans it once; no steady-state work is added.

## Filesystem identity requirement

Durable records pin directories and slots by device and inode number (`st_dev`,
`st_ino`). This covers the native and receiver sink roots and the stage source
in the release audit, the root in the selection row, and the root and slot in
each `.eligible-*` intent. **Both numbers must stay the same for as long as any
such record is in use, across every process restart, remount and reboot.**

Linux keeps the inode number on a persistent local filesystem but does not
promise the device number. It can change with device discovery order, for
device-mapper and loop devices, and on every mount for filesystems that use
anonymous device numbers, such as Btrfs and overlayfs. Restoring to another
filesystem or copying the directory changes the identity too.

After a change, the unchanged bytes are refused: stage dispatch reports a changed
root, and selection, its repairs and eligibility refuse the binding. Nothing is
overwritten or launched, but **there is no recovery path**. If a release is
unresolved in a stage, it also blocks both channels. Never edit a record or
create a new store to get past this. Do not enable delivery on a host until its
device number is shown to be stable across reboots, or a durable root identity
with an authenticated migration of existing records replaces this one.

## Checkpoint protocol

1. `admit()` requires an exact inventory-sized ordered list of `Target`s with a
   recovery classification and scoped baseline digest for each. Trusted
   automation derives it from proven plans and readiness evidence, including
   the prior remote state and any compatibility/backups necessary to restore it.
   The plan is separately pinned with admission, not chosen again on retries.
2. `next_operation()` persists **intent**, not permission. It stages every
   target before activation. Stage must be isolated, idempotent and incapable
   of serving new bytes or changing any live state. Within a phase, plan order
   carries dependencies; reversible targets activate and pass health checks
   before irreversible publication. Granular migrations, declarative infra
   convergence, provider-level atomic switches and no-loss restore are obligations
   of target implementations, not inferred from the target classification.
3. `reconcile()` calls a trusted inspector **now**, while holding the lease.
   Return a content-addressed observation for the exact operation, environment,
   channel, manifest, target and baseline. `MATCH` means exact desired bytes and
   state, including successful health checks for activation or safe baseline
   restoration for restore. It advances the checkpoint without any write.
   `ABSENT` means it is *proven safe* to issue the operation: inspect scoped
   provider state and exclude an unsafe in-flight or late write, or rely on
  a provider-enforced idempotency or compare-and-set guarantee for that key.
  A 404, timed-out mutation or eventually consistent read alone is not proof.
  Once rollout has stopped, `ABSENT` does not resolve an operation. An exact
  `MATCH` (or observed `UNHEALTHY` activation) records what happened;
  `QUIESCENT` instead requires authoritative proof of no effect, intact prior
  state and no outstanding or late write. An issued activation remains
  uncertain until one of those affirmative observations resolves it.
   `PENDING` persists a future UTC Unix retry deadline and suppresses inspection
   until it arrives; do not keep the lease while waiting. `CONFLICT` stops
   dependent work; a later `ABSENT` cannot clear the conflict into permission
   to overwrite. Reconcile exact observed state or remain blocked.
4. Only a committed `Permit` authorizes one immediate dispatch in that turn,
   using the same operation key and unchanged bytes across retry. A permit
   is a Python value, not a credential or external fencing mechanism. The
   trusted caller must enforce one use and perform a new inspection after
   dispatch, error, restart or uncertain response. The coordinator never calls
   a mutation callback. Hold the lease from inspection through synchronous
   dispatch; only an independently read observation can resolve intent.
5. On known unhealthy exposure or failure, stop the rollout. Reconcile pending
   mutations first. Restore safe reversible activations in reverse order;
   `finish_rollback()` refuses while exposed or uncertain. Isolated staged
   content is not exposure; target implementations own safe staging retention
   and garbage collection. An irreversible activation permit (even if the
   process crashes before sending it), observed irreversible exposure, or
   unsafe-to-restore evidence latches forward-only. `status()` reports known
   and unresolved exposure separately. No rollback permit is issued once
   forward-only is reached. A trusted compatible continuation may resume the
   same bytes; changed bytes require a new authorized, higher CalVer and a
   quiescent same-channel predecessor with compatibility proof. The successor
   inherits forward-only and the predecessor's audit/exposure remains recorded.
6. `complete()` requires every checkpoint to be healthy, no unresolved intent,
   no outstanding failure, and freshly gathered full-inventory delivery and
   verification evidence. The trusted caller must report known completion-check
   failures through `fail()`; a rejected or unavailable evidence index does not
   itself prove exposure or restore safety. SQLite commits the decision, that
   channel's current pointer, and the audit record in one transaction. The
   write transaction rechecks binding, intent, health and durable generation;
   even a state change that was subsequently reversed invalidates the earlier
   verification. Reconciliation likewise rejects a changed generation. A retry
   of an already completed release never rewrites a pointer. A current pointer
   records the last fully verified release, not a guarantee that no later
   partial deployment is exposed. Provider operations cannot commit atomically
   across services, and installed clients cannot be recalled.

The state machine checks bindings and transition rules, not the truth of
remote reports, compatibility proof, backup checks, prepared artifacts or
health checks. A trusted executor, delayed retry scheduling, alerting and each
target's supported integration must be added and tested before enabling
release credentials. No operator action or manual console path is supplied.

## Receiver quarantine

Trusted automation can call `dispatch_receiver_stage(operation, source,
ReceiverQuarantine(root))` only for the current admitted receiver `stage`
intent inside `Store.delivery()`. Generic `reconcile()` refuses that particular
intent; caller-constructed observations cannot satisfy it through that API.
The dispatcher pins both owner-only source and local quarantine directory
filesystem identities in the release audit before mutation. It acquires the quarantine root's advisory lock, independently
inspects exact committed state, persists a permit and consumes it synchronously.
`SUBMITTED` leaves intent open. A later invocation requires the conjunction of
the exact matching receipt, freshly hashed quarantined code, and freshly hashed
source code **and** source registration plan descriptors against the original
admitted manifest. A historical plan digest in a receipt is not sufficient
evidence of current plan availability. Missing or changed source bytes leave
the intent pending without submitting; exact restored bytes under the original
source directory identity allow recovery without rewriting the committed copy.
No new
timer, wake or retry loop is introduced. A stopped release uses a separate
read-only accounting path (`source=None` is permitted): a missing receipt can
prove no local committed effect while the lock excludes a late writer. A
matching receipt and retained code prove only an already-committed private
effect, recorded as `receiver-retained` in the audit. This leaves the target
`new`, not `staged`, and resolves the stopped intent without any payload write
or advancement. If forward continuation is later authorized, the original
source must pass the full running-stage conjunction again.

The source is a privately produced, quiescent stage. Both receiver code and
the registration plan are bounded and hashed against the admitted manifest
using the descriptors actually read. The plan is opaque: only its pinned digest
is retained; its bytes and raw identifiers, secrets and remote registration state
are not copied, interpreted or emitted. The code is copied as an opaque blob,
not unpacked, executed, served or marked distributable. New writes require a
qualified Linux **coordinator host** with the same local filesystem and `/proc`
primitives as native staging above. This does not change receiver or macOS
product targets. Refuse unsupported operations without a named-work fallback.
Under the root lock, require room for the rounded sealed slot plus 1 MiB and
one spare inode, then preallocate. The reserve is not protection from other
writers to the shared filesystem.

The new slot is one `O_TMPFILE` inode containing a version marker, exact
operation-bound receipt, and opaque code. Sync it in mode `0400`, close the
writable descriptor, and link it at the existing key without replacement.
Before a normal submit returns or a later inspection accepts a match, verify
the linked inode, receipt and code, and sync the file and the parent. Pre-link
process death leaves no named work; post-link death requires verified retry.
Existing exact legacy committed directories remain readable under original
authorization and binding. A legacy committed directory beside `.work-<key>`
is ambiguous and stops reconciliation. A legacy work entry alone is inert: a
new sealed attempt may proceed at the same key without reading, changing or
deleting the legacy entry. There is no traversal, sweep or migration of legacy
work. This bounds new interrupted-write residue, not historical or committed
slot retention. Keep the root and ancestors trusted and quiescent except for
the cooperating executor. This does not protect against privileged or
noncooperating same-UID filesystem writers.

This stage neither qualifies the receiver nor checks actual registration, Cast
devices or provider state. No inventory readiness is changed. Admission still
requires the full committed inventory, authority, immutable manifest and all
prerequisite evidence; receiver quarantine cannot satisfy activation, restore,
delivery evidence, the other targets or the atomic completion decision.

## Verification and cost

Run `python3 -B -m unittest -v release.recovery.test_state release.recovery.test_quarantine
release.recovery.test_native release.recovery.test_selection` on one line from the repository
root. The selection tests include a seeded exploration of both channels. It tries
every selection call in each reached state and requires a legal way back to a
published selection. It samples histories; it is not a proof. Most selection
tests skip disk syncs, which no test here can observe; fault tests keep them. Fixtures use no credentials, provider calls or network. They cover lease
contention across processes, process exit before checkpoint, pointer transaction
interruption, skipped matching work, durable delay, conflict, rollback,
mixed channels, forward-only failure, supersession and incomplete inventory.

Admission and final verification scan and hash bounded documents and evidence;
Git candidate inspection is local. Each intent or reconciled transition costs a
short durable SQLite write transaction and bounded per-operation fields. Reads
and provider observation never hold a SQLite write transaction. Targets are
ordered by per-release indexes; phase selection and exposure reads scan at most
that release's target rows. Retention is one manifest and inventory pair and one
row per target per release, plus a fixed-width audit entry per transition or
observation. Audit retention is unbounded by design; do not prune without a
verified archival/restore policy. The coordinator allocates no provider clients,
uses no network and is not on an engine/device/media path. Tests exercise local
SQLite on this host, not power-loss behavior on production media, cross-host
fencing, provider costs, or real rollback/restore.

A local CPython 3.13.5 Linux run of the 14 recovery cases (including setup,
subprocesses and filesystem sync) took 5.04 s wall time and 0.71 s CPU time.
This is a regression-suite cost, not a release latency target or a production
storage benchmark. Generation tracking adds integer updates in the same SQLite
transactions; it does not add commits or per-mutation retained history.

Quarantine reads at most 16 MiB of code and 1 MiB of plan from the source and
re-reads up to 16 MiB from the committed slot per running dispatch, using one
reusable 1 MiB buffer and no network calls. Stopped inspection needs only the
slot. It retains one code copy and small receipt per committed attempt, no
named pending copy. Tests cover process death around the link, ownership and
no-replace behavior, and late sync errors. Power-loss durability still relies
on the qualified local filesystem and storage honoring sync. There is no
production storage benchmark.
