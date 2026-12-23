# GitHub release authority (makes no calls)

This package decides whether the [release policy](../../docs/releases.md) allows a
publication. It is pure: no CLI, network, credentials or release operation.
`release/flow` collects the evidence from GitHub and Git and acts
on the answer.

| Function | Use |
| --- | --- |
| `source_problems` | Before a build: everything that forbids the release of this commit, apart from its approval |
| `verify_approval` | Directly before publication: did the owner approve exactly this? Returns an `ApprovedRelease`. |
| `verify_release` | After publication: checks the approval again, and that the public release and tag are what it covers. Returns a `VerifiedRelease`. |

Everything else raises `Denied`. Missing, unknown or contradictory evidence is a denial.

## The rule

**The tag names the source commit**: the one that was built, tested and attested. The
owner approves one pull request that adds one file, the release record. Its merge
commit is the approval and is not what is released. `main` may move on between the two.

Until this change the tag had to be on the merge commit, and that commit had to be the
tip of `main`. The old rule tied the tag to a reviewed commit by position. The new one
ties it by content, with these checks:

| Check | Denied when |
| --- | --- |
| Record | Its name and version differ, or the merged bytes are not those in the approved head |
| Merge | It is not a two-parent merge of that head on `main`'s first-parent history, or it changes anything but adding that record. The head is compared with its merge base too |
| Pull request | It is not merged into `main` of this repository, or comes from a fork |
| Approval | It is not by a configured approver, or that account is the author, merger or last pusher |
| Final head | The approval names another commit, or is not later than the last push. A push away and back counts |
| Approval taken back | The approval was dismissed, came after the merge, or any reviewer still requests changes |
| Text | The description or the title of the pull request changed after the approval, even if it was changed back |
| Source commit | It is not the one in the record, or not on `main`'s first-parent history |
| Checks | A required check of the source commit is missing, doubled, not successful, or not from the pinned workflow's push run on `main` |
| Order | A public release is newer, has no matching record on `main`, differs from it, or is not contained in the source commit. The version is public for another commit |
| History | An approved version is not public and was not withdrawn. This version was withdrawn |
| Withdrawn version | The withdrawal lacks the same approval as a release, changes another file too, or that version is or was public. A record or withdrawal was ever removed from `main` |
| Rules | The rulesets for `main` or for the tag are not active, can be bypassed, or lack a required rule |
| Workflow | The verifier does not run from `main` at the merge commit |

The approver count is one: any one approver suffices. An approval in the same second as
the last push does not count, because the order is unknown.

## What the approval covers

The approval covers the named commit and the listed files. It is not a review of each
earlier pull request in that commit. GitHub requires a pull request and green checks for
those, but not the owner's approval.

`main`'s ruleset therefore does not need a general approval count. It must require
**code owner review**, and `.github/CODEOWNERS` names the owner for release records and
for everything that decides, signs or publishes.

**Compared with the old rule,** the approval is tied more closely: to exact files, to the final
head and its time, and to a pull request with nothing else. Two things are weaker. The old rule
wanted one approval, by any account, for every merge to `main`. And it pinned the publishing
workflow to one known commit, while now the one on `main` counts. The list of files that need
the owner's approval makes up for the second, but only while GitHub really enforces it.

## Evidence and trust

The inputs are normalized observations, not GitHub API models. Only the trusted
collector may construct them. Never take them from a dispatch input, a pull request, a
cache or an artifact, and never fill a gap with a policy value or a default.

- **Policy** is code: repository ID, approver account IDs, workflow path, validation
  workflow ID and `(check name, GitHub App ID)` pairs. A GitHub Actions App ID is shared
  by all workflows, so the workflow ID is needed too.
- **`RefPolicy`** comes from complete, active [rulesets](https://docs.github.com/en/rest/repos/rules).
  `bypass_actors` is a count, because GitHub tells only administrators who they are.
- **Reviews** are [submitted reviews](https://docs.github.com/en/rest/pulls/reviews) in
  time order. A comment does not withdraw an approval.
- **Pushes** come from the repository's activity list, not from commit dates, which the
  committer chooses.
- **`text_changed_at`** comes from GitHub's own times of the last edit and the last new title.
- **`Withdrawal.public`** is true if GitHub shows any trace: the release, its tag, or its
  release attestation for the checksum file.
- **`Workflow`** comes from the runner's own variables. They are not a signed identity.
  They are enough here because no credential is handed out on their word: a job that
  could fake them already has the same write access.

GitHub offers no consistent snapshot. The collector must read everything again directly
before it acts. A change in the seconds after that is found afterwards, not prevented.

## Limits

- An account with write access can publish by hand without this package. See the
  [release policy](../../docs/releases.md).
- The tests use synthetic evidence. They do not show that GitHub's answers have the
  expected form or that its rules work as documented.

Run `python3 -B -m unittest -v release.authority.test_policy` from the repository root.
Time is linear in the supplied pushes, reviews, checks and releases. Nothing is stored.
