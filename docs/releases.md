# ADR 0002 · One release for every target (accepted)

This policy applies to every deployment and publication, including previews.
It specifies requirements, not capabilities of the scaffold. Building and installing
from a checkout on your own computer or a test machine is neither a deployment nor a
publication.

**One exception, since 26 December 2026.** The owner approved the customer portal's staging
site `staging.cassist.app`, its DNS record and its deployment. The lead agent, not the owner,
decided that this needs no GitHub Release, and set these limits: only the portal's staging
Worker on only that host, only through the workflow
[`portal-staging.yml`](../.github/workflows/portal-staging.yml) from the head of `main` after the
workflow Scaffold passed there, with test data and Stripe test mode only, and with rollback. The
same workflow may take the address away at any time, also when `main` is not green. Every other
deployment, preview, production and publication stays under the rules below.

## Authority and distribution

Merges to `main` build, test and validate the complete candidate. They do not
deploy or publish. Only an authorised GitHub Release publication for a protected,
immutable tag at a green `main` commit starts delivery. Validate the
actor, commit, checks, tag and channel before granting release credentials. Run
trusted automation from protected `main`, never from an untrusted tag or PR.

**One approval publishes.** An agent opens a pull request that adds one file, the
release record. It names the version, the source commit, the targets and the SHA-256
of every file. The owner's approval of that pull request on GitHub is his yes to
publish. Nobody asks him again. He must not be its author, merger or last pusher.
The approval covers the named commit and files. It is not a review of each earlier
pull request in that commit: agents merge those without his review, and can change most
tests.

**The tag names the source commit**, the one that was built and tested, not the merge
commit of the record. Earlier, the tag had to be at the tip of `main`. That would have
stopped every merge from the build until the owner's answer, and any merge in between
would have voided his approval. The source commit must be on `main`, have its own green
checks there, and contain every earlier release. [`release/authority`](../release/authority/README.md)
checks this. [`release/flow`](../release/flow/README.md#three-test-jobs) also demands that three
test jobs with the real player ran on exactly this commit, with no test skipped. A job
that did not run counts as failed.

**The owner approves changes to what decides about a release**, and to the portal's staging
site, and no other daily changes. GitHub enforces that only once the ruleset for `main` demands it. [`release/flow/start.py`](../release/flow/start.py) has the one list of these files, and
`.github/CODEOWNERS` must name the same. A release stops if the lists differ, if a listed
file is missing, if other release code would be loaded, or if a listed file changed between
the source commit and the record's merge. These checks are part of that code. Someone who
could change it without the owner could remove them. Only the ruleset for `main` prevents
that. So GitHub must show the release pull request as blocked before he approves it.

**What GitHub cannot prevent:** GitHub locks only the files and the tag of a public release.
Its title, notes and mark as a preview stay editable. And an account with write access can
publish a release by hand, without this approval. No tag rule stops it reliably, because such an account can
also change what the workflows do. Such a release has no attestation from the publishing
workflow on `main`, so [the check for users](../release/flow/README.md#check-a-download)
refuses it, and the next release stops until someone has looked at it.

| GitHub event | Environment | Google Play |
| --- | --- | --- |
| Published prerelease | Preview | Open testing |
| Published stable release | Production | Immediate 100% rollout, never staged |

Use distinct tags for preview and stable. Never promote by editing a published
release. Isolate preview infrastructure, data, credentials and distribution
channels from production. Do not move stable aliases for previews. Automate all
steps after the approval. A pending store review is not a successful rollout.
Monitor it and continue automatically.

## No operator tasks

The agent owns all work, including account bootstrap, credentials, provider
configuration, verification and recovery. Never hand the operator a checklist,
command, form or console task. Prefer declarative automation and supported APIs.
For unavoidable UI-only changes, request explicit authorisation for the action.
Ask the operator to open a shared browser and authenticate only when necessary.
Then take back control, perform the authorised work and verify the result.
Record non-secret state for safe retries. Never use a console step as a routine
release dependency. Resolve prerequisites before publication.

If a provider requires a non-delegable personal or legal act, stop and report
the blocker. Never impersonate the operator, bypass controls or claim success.

## Identity and completeness

Use one UTC CalVer per release: `YYYY.MM.DD.N` for stable and
`YYYY.MM.DD.N-preview.P` for previews. `N` starts at 1 each UTC day; `P` starts
at 1 for each candidate. For example, `2026.12.17.1-preview.1` precedes
`2026.12.17.1`. Compare numeric fields, not strings. Close a candidate after
stable publication. Serialize reservations across both channels. Reject stale,
reused or conflicting identities; retries retain their original reservation.

Bind the version to one commit and immutable release manifest. Record the channel,
all targets, artifact digests, infrastructure plan, migration checksums and
platform mappings. Use the canonical version everywhere the format permits.
For constrained formats, test deterministic, collision-free mappings that preserve
order. For Android use the CalVer as `versionName` and reserve a strictly increasing
`versionCode` across both tracks. Persist the mapping, check platform limits and
reuse it on retries. Never derive it from a workflow run or retry count.

Maintain a version-controlled inventory. **A release names its targets.** A target that
was never released may stay `planned`, `blocked` or `unsupported`, and the release then
lists it as not included.
Every `ready` target is included. Once released, a target can never be left out again,
even when it did not change. The Linux engine for both processor types, the Home
Assistant integration and the release assets are in every release, always together.
Fail preflight if an included target lacks a delivery path, verification or recovery
plan. The inventory covers:

- Infrastructure as code: accounts' managed resources, DNS, routes, bindings,
  storage, queues, schedules, support services, databases, schemas and migrations.
- Sites, web apps, APIs, Workers and static Cast receiver code. Never route
  playback through the cloud. Verify the [limited asset exceptions](remote-browse.md),
  including private storage, purge and recovery, against the [architecture](architecture.md).
- Signed Android bundles and Play distribution, native binaries and archives,
  multi-architecture container images and manifests, Home Assistant app repository
  metadata, integration ZIPs, update feeds and release assets.
- Checksums, signatures, software bills of materials and provenance for artifacts.
  Verify licences and distribution rights before release.

## Atomicity, retries and recovery

Attach every file to a **draft** release before publication, because an immutable
release accepts no files afterwards. Compare the draft with the approved record directly
before publication, and the public files with it afterwards. If GitHub has not locked
the published release, report a failure.

For all other targets, GitHub publication is the trigger, not proof of delivery. Independent providers
cannot commit simultaneously or recall installed clients. Require atomic changes
within each target and a single atomic release-complete decision across targets.
Design for mixed versions until every consumer can safely upgrade.

1. Lock delivery against overlapping releases. Build once, sign, stage and verify
   all artifacts before rollout. Check permissions, drift, quotas, compatibility,
   backups and recovery readiness. Use short-lived, least-privilege credentials.
2. Reconcile infrastructure declaratively. Apply reversible changes first. Use
   transactional migrations where supported, otherwise shadow copies and atomic
   cutover. Expand schemas before rollout; defer destructive contraction to a
   later release after compatibility and restore checks. Preserve user writes.
3. Activate versioned deployments with atomic switches and health checks. Delay
   irreversible publication until reversible prerequisites pass. Verify actual
   provider state, digests, channels and end-to-end health before advancing the
   channel's current-release pointer and declaring success.
4. Persist an audit trail and durable checkpoints per release and target. On
   retries or ambiguous responses, inspect remote state first. Skip matching
   results, resume incomplete steps and stop on mismatches. Never duplicate
   resources, migrations or uploads, or replace published bytes.
5. On failure, stop dependent steps, alert and automatically restore reversible
   targets where safe. Report partial exposure explicitly. If rollback would
   lose data or break installed clients, retain compatibility and recover forward.
   Changed artifacts require a new authorised CalVer. Never mark partial delivery
   successful or silently skip a provider.

Test duplicate events, concurrent releases, interrupted migrations, failed health
checks, provider delays, partial publication, retries, rollback and restore before
enabling delivery. Add these checks with each target, not after its first release.
