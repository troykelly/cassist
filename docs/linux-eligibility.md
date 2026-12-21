# ADR · Private Linux executable eligibility

**Status:** Proposed manager boundary. This increment does not install a
service, execute a target, issue a grant, or advance a release checkpoint.

## Decision

Keep ordinary publication and native stage verification at `0400`. After
admission and private selection, a trusted manager may ask the private
eligibility boundary to verify and set `0500` on that exact staged inode.
Never execute a `0400` file indirectly or widen receiver verification. Leave
the original build artifact unchanged. The staged inode contains the same
verified bytes, but is not the build artifact's inode.

Hold the existing delivery lease and anchored native root lock through the
synchronous descriptor handoff. Check the current selection, manifest, stage
observation, and exact coordinator phase. A running release needs due,
undispatched, conflict-free activation intent. A rollback needs the exact
retained published baseline and due, undispatched, conflict-free restore
intent for the failed release. An idle baseline needs the exact current
completed release. These checks do not issue a coordinator permit.
Handoff verifies only the current selected bytes. Unlike selection inspect
or change, it does not reverify the retained alternate or prove that it is
ready for a later restore.

Require an independent, trusted in-process verifier. Bind its decision to
the exact authority, root, channel, target, selection and its generation,
coordinator generation and phase, operation key, delivery lease, stage key,
digest, inode snapshot and short-lived fresh challenge. The verifier must
authenticate the request, have independent policy authority, and maintain
the admission fence and quiescence through handoff. No provider is supplied.
A claim or digest from the requestor is not proof. Recheck permission before
mutation and before each handoff. A verifier must not retain or reuse the
challenge as authorization outside that call.

Record the exact verified inode in one small, fixed-format intent per
promoted slot. Publish it without replacement and sync the intent and root
before changing the held inode. Verify and sync the resulting inode before
handoff. No file with `0500` is recognized without its matching intent. The
intent, including an interrupted intent with `0400`, is never authorization.
Handoff uses a borrowed read-only, close-on-exec descriptor that the trusted
consumer must use synchronously and may not retain, duplicate, or close.

## Interruption and trust

Before intent publication, a retry starts from the unchanged `0400` slot.
After publication, a retry must match the exact inode and record; `0400` may
be promoted with fresh approval, and `0500` may be reverified and re-synced
with fresh approval. If verification or sync fails, do not hand off. Never
clear an intent by guess, change the mode back, or remove a retained slot.
Private selection and rollback may reverify a matching retained `0500` inode
as data, never as stage `MATCH` or as permission to execute. Deselection
retains the intent and mode; it removes the slot from private handoff.
Retention policy must eventually remove a slot and its intent together;
this change does not add retirement or a bulk scan.

A stopped release can close as restored without dispatching a restore if
the exact activation has a positive no-effect observation. Its native
target remains staged. If the private selection still points at that
release, a private repair may compare and swap to the exact retained prior
slot, but only while that slot is the completed published baseline and the
coordinator is idle. A first installation without a recorded prior selection
cannot use this repair. Do not infer a prior from the channel alone.

The exact last activation intent and its no-effect observation identify the
failed operation, even across delivery leases. Repair still needs independent
approval for the current selection and coordinator generations, the exact
failed activation and observation, and a fresh live lease. The caller must
maintain the service admission fence through the write. Neither publication
nor the observation proves that the prior service is live. This repair does
not alter release state, slot bytes, permissions, or health. A later selection
or handoff requires its ordinary fresh authority.

`0500` still permits kernel execution by the owner after the release lease
ends. This is policy exclusion, not kernel revocation. The caller must
protect the tree, executable bytes, loader and libraries, and exclude other
writers, permission changes, writable aliases, and unapproved same-owner
execution. A read-only descriptor does not enforce these prerequisites.
No claim is made about image rollback, power loss, arbitrary on-host
tampering, or a systemd, init, credential, or pairing policy.

## Alternatives and follow-on witness

The same-inode transition adds a bounded record and a metadata sync; it does
not write another payload. A durable image copy adds up to 128 MiB per slot,
read and write traffic, and a second retirement lifecycle. A sealed volatile
image adds up to 128 MiB of volatile storage per live image, another copy, and
an executable-memfd kernel and policy requirement. Neither is needed unless a
supported host cannot qualify this inode contract.

Separately approve an opt-in same-job Linux post-link witness, owned with the
engine evidence harness. Pin and preserve the original Cargo binary, stage
those exact bytes through the native adapter, select under synthetic authority,
and use the handoff descriptor to start the legacy supervisor by exact FD.
Require supported descriptor exec, procfs, an exec-enabled mount, and the
protected loader environment. No path fallback, automatic execution in the
normal suite, or new dependencies. The existing supervisor starts the child
through `/proc/self/exe`. Verify supervisor and child inode continuity, the
synthetic CASL and one-shot key path, loopback TLS, no grant, bounded stop and
exact reaping, a drained process group, and unchanged Cargo snapshot and
staged content. Reject invalid scopes before consuming the key. Retain no
artifact. This would witness one synthetic host, not install, rights clearance,
real manager authority, Pi behavior, or durable restoration.
