# GitHub release authority (non-deploying)

`verify_release(policy, event, evidence)` evaluates the authority step of
[ADR 0002](../../docs/releases.md) and [issue #34](https://github.com/troykelly/cassist/issues/34).
It returns a `VerifiedRelease` with repository, publication, publisher, version
and commit identity, or raises `Denied`. This is an in-process policy decision,
not a signed capability. There is no CLI, network client, workflow, credential
exchange, or release operation. Do not put it behind a job that can already
access deployment credentials; do not authorize delivery based on this result
alone.

## Evidence and trust contract

The inputs are typed **normalized observations**, not serialization formats or
GitHub API models. Only a trusted integration may construct them. Never accept
these objects from a dispatch input, event artifact, PR, tag checkout, cache,
untrusted job output, or a requester. Do not fill missing observations with
policy values or defaults. Authentication, schema validation (including absence
and conflicts), freshness, complete pagination, bounded input, and consistent
read/recheck ordering belong to the trusted integration. An error or unavailable,
contradictory, stale, or ambiguous evidence there must stop admission.

- **Trusted policy.** Supply the repository numeric ID, allowed publishing
  account IDs, source workflow path and full source commit OID, validation
  workflow ID, and nonempty `(check name, GitHub App ID)` requirements from a
  trust root outside the request. The validation workflow definition and its
  dependencies must be audited so an eligible job cannot report success without
  performing validation. Do not infer policy from the event or the checks present.
- **Published event.** Authenticate the original [GitHub webhook body](https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries)
  and establish its event type using the trusted ingress and event schema. Require
  `release: published`, including prereleases. Extract the publisher from `sender.id`,
  not `release.author` (the draft creator is not necessarily the publisher), a
  login, the rerunner, or a caller-supplied actor. Match the canonical CalVer
  channel to the prerelease flag; drafts, edits and promotions are not releases.
- **Release and tag.** Read the [release by ID](https://docs.github.com/en/rest/releases/releases#get-a-release)
  from that repository. Match its ID, tag, publication timestamp, draft and
  prerelease flags to the event, and require the release's own `immutable == true`.
  A repository setting or a rule name alone does not establish that this published
  release is [immutable](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases).
  Fetch the [exact Git ref](https://docs.github.com/en/rest/git/refs#get-a-reference):
  it must point directly to a commit, not use `target_commitish` as evidence. This
  slice deliberately accepts **lightweight tags only**. GitHub release tooling
  supports [annotated tags](https://cli.github.com/manual/gh_release_create), and its
  immutable release guarantee is not stated as limited to lightweight tags. An
  annotated ref points to a [tag object](https://docs.github.com/en/rest/git/tags),
  so support requires authenticated, bounded object peeling and equality checks.
- **Protection.** For the exact tag and `refs/heads/main`, derive `RefPolicy`
  from complete, active, applicable [rulesets](https://docs.github.com/en/rest/repos/rules),
  including parent sources, conditions, enforcement and complete bypass lists.
  The branch rules endpoint alone does not establish that bypass is impossible.
  This slice requires active, no-bypass enforcement of tag update/deletion
  restrictions and of main deletion/non-fast-forward restrictions, PR review
  with stale dismissal and independent last-push approval, and the exact pinned
  App-bound required checks. Do not set these properties from a tag naming
  pattern, a branch `protected` flag, or `evaluate` rules. Unsupported matching
  conditions or omitted bypass visibility cannot produce `RefPolicy` evidence.
- **Reviewed green main.** Read the exact main ref and require its **current tip**
  to equal the tag commit. Do not use ancestry or evidence for another commit.
  Find the [merged PR](https://docs.github.com/en/rest/pulls/pulls) into this
  repository's main whose actual `merge_commit_sha` equals the tag commit. Use
  complete, chronological [submitted reviews](https://docs.github.com/en/rest/pulls/reviews)
  for that PR; normalize states to lowercase. Count distinct effective approvals
  on the final PR head OID, excluding the author and merger. Dismissals and change
  requests are not approvals; a comment is not a withdrawal. Require the full
  configured count, with no outstanding change requests. Rebase or merge-queue
  configurations that cannot establish these bindings are unsupported. Read
  [check runs](https://docs.github.com/en/rest/checks/runs) for the exact merged
  commit and corroborate with [Actions run and job data](https://docs.github.com/en/rest/actions/workflow-runs).
  Bind each selected check to the correct run *and attempt*, the same repository,
  exact commit, pinned validation workflow ID, and `push` to main. A GitHub
  Actions App ID alone is shared across workflows and is not enough. Supply only
  current check observations after resolving reruns and stale attempts. Missing,
  ambiguous, neutral, skipped or non-success required checks deny eligibility.
- **Verifier workflow.** Attest the actual executing verifier's repository, path,
  ref and full source commit from an independent trusted runtime. For future
  Actions use, validate [GitHub OIDC claims](https://docs.github.com/actions/reference/openid-connect-reference)
  (signature, issuer, audience, time, repository, workflow identity and run binding),
  including `job_workflow_ref` and `job_workflow_sha` where reusable jobs are involved.
  Do not equate a release run's [trigger ref and SHA](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#release)
  with protected-main workflow provenance: they are the tag ref and its commit.
  A tag or PR job, caller-supplied metadata, or arbitrary runner environment
  variables cannot attest the verifier. A future trusted dispatcher must start
  the verifier from protected main without executing release-tag code.

The current-tip requirement intentionally denies older releases or retries after
main advances. This slice does not establish historical ruleset state, guarantee
a consistent snapshot across concurrent GitHub changes, authenticate claims or
validate release attestations. A production runtime must define a freshness and
revalidation protocol at credential issuance, verify the actual live protection
and release configuration, and stop if it cannot establish safety. No live
repositories or settings have been used to prove these controls. Replay protection,
concurrent and stale release reservations, candidate staging, provider isolation,
and delivery/recovery remain separate work; the same valid immutable identity may
be returned on a retry but that result does not authorize a rollout.

## Verification and cost

Run `python3 -B -m unittest -v release.authority.test_policy` from the repository
root. Tests use synthetic GitHub evidence, including full 40- and 64-character
OIDs, both channels, and wrong-publisher, cross-repository, mutable-tag,
missing-protection, stale-review, wrong-workflow and wrong-check cases.

The evaluator short-circuits; time is linear in the supplied bounded policy,
review and check collections. It keeps at most one review per reviewer and one
entry per required check name/App pair. It persists nothing and performs no
network or filesystem I/O. GitHub request costs and cross-read races belong to
the future authenticated integration and cannot be measured by these tests.
No playback, UI, device, provider or hot-path performance checks apply.
