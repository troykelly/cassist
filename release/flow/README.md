# Release workflow

Prepares, publishes and checks one release under the [release policy](../../docs/releases.md).
Nothing can be published today: the four first targets are still `planned` in the
[inventory](../inventory/targets.json), [two test jobs](#two-test-jobs) are not connected yet,
and the repository settings are missing.

## One release

1. **Text.** A normal pull request sets `release/notes.json` for the version. Keys:
   `schema` (`1`), `version`, and lists of plain sentences in `summary`, `audience`,
   `tested`, `not_tested`, `limits` and `licences`. A text for another version is refused.
2. **Rehearsal.** Start [Prepare release](../../.github/workflows/release.yml) on `main`
   with the version and the full commit at the tip of `main`. If `main` has moved on before
   the run starts, it is refused, because GitHub would build another commit. It builds and checks everything, signs nothing, keeps no draft, and
   lists in its summary everything that forbids publication.
3. **Prepare.** Start it again with `rehearsal` off. It waits for the commit's checks on
   `main`, builds, and stops at the first problem. It signs only the record. The artifact
   `prepared-release` then has the files, `release-record.json` and `pull-request.md`. The
   files are in a draft too.
4. **Release PR.** An agent opens a pull request of a branch in this repository. It only
   adds the record as `release/releases/<version>.json`, unchanged. Its title is
   `Publish Cassist <version>` and its text exactly `pull-request.md`. Do not edit either
   after the owner's approval. Before the merge, he can approve again. **After the merge there
   is no repair:** it takes a withdrawal and a new version. Never edit them after publication
   either, because repeating the run would then fail.
5. **The owner approves it.** An agent merges it with a merge commit.
6. **Publish.** [Publish release](../../.github/workflows/release-publish.yml) starts by
   itself. It checks the approval, signs the files, checks everything again, publishes the
   draft, and then downloads and checks the public files as a user would.

`main` may move on from the start of step 3 to the end of step 6. **Two kinds of changes must
wait in that time:** everything under `.github/workflows/`, and the files on the list below.

- GitHub documents that a workflow's own token cannot create a release or a tag on a commit
  whose workflow files differ from those on `main`. Untried here.
- Preparation runs the code of the source commit, and publication that of the record's merge
  commit. The owner's approval counts for both only if they are the same.

In both cases the workflow stops and names the reason. Prepare a new version then.

## What decides, and who approves it

[`start.py`](start.py) has **the one list** of files that decide about a release. The owner
approves every change to them, and `.github/CODEOWNERS` must name exactly the same files.

- Each job takes `start.py` from the commit and starts it before anything else. It checks the
  list, the owners and the files **before** any other release code runs.
- Python then gets only the listed modules, from the commit and not from the checkout. A file
  that Python would load instead, such as `release/versions/__init__.py`, stops the release.
  So does a new import of an unlisted file.
- Any file under `.github/actions/` stops a release until it is on the list. So do the other files of
  the engine build and both test workflows, once they are there.
- Data files on the list, such as `release/rights/selections.json`, are compared in the same way:
  they must be there and must not change between the two commits. **What the first step cannot
  notice** is a new data file outside the list that a program of the build starts to read. Whoever
  makes such a change must add the file, and the owner sees the change to that program.
- To add a file, change the list, `CODEOWNERS`, and the folder's list in `start.py` together.

**Limits.** These checks are part of the code that they guard. Only the ruleset, which demands
the owner's approval, protects them. **Do not release until a real pull request has shown that
GitHub blocks an unapproved change to a listed file.**

**Still open: the build does not use this loader.** It starts its programs from the checkout with
ordinary Python, which looks in the top folder first. A file there with the name of a standard
module could change what is built, and so what the owner is asked to approve. It cannot publish or
sign, because the build can only read. This must be closed before the first release.

The build also runs the whole engine source of the approved commit, which is not on this list.

## Who may do what

| Job | Permission beyond reading | Builds or starts release files |
| --- | --- | --- |
| Build | None | Yes |
| Sign (in both workflows) | Attestations. Takes only checksums, no file and no code of this repository | No |
| Keep the draft, publish | `contents: write` | No |

The build reports the SHA-256 of each file as a job output, before anything else can run.
Another job of the same run can probably replace an artifact, but not that output. Every
later step compares with it or with the signed record.

GitHub shows drafts only to a token that can write. So the job that publishes also
compares the draft.

## When something goes wrong

- **Before publication:** nothing is public. Run the failed jobs of the same run again.
  GitHub allows that for 30 days and 50 times.
  Finished files are compared and kept, never replaced. If the draft has other content,
  the workflow stops. A new version is the safe way on. Delete the abandoned draft first.
- **After publication:** the same run can be repeated. It changes nothing that is public.
- **Not locked:** if GitHub does not show the release as immutable, the run fails and says
  what to do. The files are public then.
- **A mistake in a public release:** make a new version. Never edit a release.
- **One at a time:** both workflows share one queue. A second draft is refused.

## Withdraw a version

A version that was approved but never published stops all later ones. If it cannot be
published any more, open a pull request that adds only
`release/releases/<version>.withdrawn.json`:

```json
{"schema": 1, "version": "2026.12.24.1", "reason": "One plain sentence."}
```

The owner approves it under the same rules as a release. It never publishes anything. The
record stays, the version is never used again, and its draft must be deleted. A mistake in the
file can be corrected by a further approved pull request, but never delete it.

**This does not work for a version that was ever public:** its tag or GitHub's own signature
shows that. It also does not work once a record or withdrawal was removed from `main`. If a public
release was deleted, no later release is possible until the owner approves a change of these rules.

## Two test jobs

Two test jobs must have run on exactly the released commit. **"Did not run" counts as
failed.** Neither is connected yet, so every real run is refused and a rehearsal says so.

| Job name in `release.yml` | Tests | Workflow |
| --- | --- | --- |
| `integration_with_player` | The Home Assistant integration against the real player, once for each listed version of Home Assistant | Not fixed yet |
| `installed_player` | End to end with the installed player | `real-player.yml`, not on `main` yet |

Both build their own player from the commit, so they do not test the released files. The
owner's text says so.

[`hosted-tests.json`](hosted-tests.json) lists the expected runs of each job. The key of a
run is the ending of its outputs, `minimum` is the least number of tests that must run.
`null` means that nobody has confirmed a number yet, and forbids publication.

Each job is a workflow of this repository with `workflow_call`. Its outputs are text:

- `commit`: the full commit that was tested.
- `tests_run<ending>` and `tests_skipped<ending>` for each run, counted by the test
  program, for example `tests_run_2026_12_2`. Every run needs its own outputs, because the
  legs of a matrix overwrite outputs of the same name.

It must fail if a test fails. Its numbers alone are not believed, because they can look good
after a failure. **To connect one,** once its workflow is on `main` (GitHub refuses a call to
a missing file), in one pull request that the owner
approves: add the job to `release.yml` under the name above, with `needs: build` and
`permissions: contents: read`, without inputs; add its name to `needs` of the job `record`; add its
workflow file to the list in `start.py` and to `.github/CODEOWNERS`. Set the minimums after a rehearsal has shown the
real numbers. Tests in `bin/check` find a half-connected job.

Refused are a missing, skipped, cancelled or failed job, another commit, a missing or
unexpected run, too few or uncountable tests, and any skipped test. Runs are never added
up. The record and the owner's text state the numbers of each run.

## Later releases

The record names the protocol between player and integration, read from the source of
both. If it is unchanged since the previous release, preparation needs a build artifact
`cross-version.json`: the new integration with the previous player and the reverse, both
passed, with the checksums of the files that were tried. Nothing makes that file yet, so
**a second release with the same protocol is refused** until the check exists.

## Check a download

Is the file complete? In a folder with the download and `SHA256SUMS`:

```sh
sha256sum --check --ignore-missing SHA256SUMS
```

Is it from an approved release of this project? This needs [GitHub CLI](https://cli.github.com),
signed in to any GitHub account:

```sh
gh attestation verify FILE --repo troykelly/cassist \
  --cert-identity https://github.com/troykelly/cassist/.github/workflows/release-publish.yml@refs/heads/main \
  --source-ref refs/heads/main --deny-self-hosted-runners
```

| Check | Shows | Does not show |
| --- | --- | --- |
| `SHA256SUMS` | The download is not damaged | Who made it. Someone who can replace the file can replace the sums |
| Attestation | The publishing workflow on this project's `main` signed exactly this file, after it had checked the owner's approval | That the program is free of faults, or that GitHub or the project's account was not taken over |
| `gh release verify-asset <version> FILE --repo troykelly/cassist` | The file is the one in that locked GitHub release | The owner's approval. A release made by hand passes too |

Keep every option. With `--repo` alone, a file signed by any workflow of this repository
passes. Do not use `--signer-workflow` instead: older versions of GitHub CLI then accept another
branch whose name begins with `main`.

## Limits

- **The texts come from the code on `main`.** If `release/flow` changes the wording between
  preparation and publication, the texts no longer match, and publication stops.
- **The checks are only as good as their tests.** Agents can change `scaffold.yml`, `bin/check` and
  the programs of the test jobs without the owner. If a check was repeated, only the last result
  counts. The owner's text says both.
- **Licences** are a statement in the text, not a machine check.
- **Settings are read, not set.** The workflow stops if the rules for `main` or the tag are
  weaker than needed. It cannot see beforehand whether releases will be locked.
- The tests use a made-up GitHub. Only real runs show that GitHub behaves as documented.

## Tests

```sh
python3 -B -m unittest -v release.flow.test_start release.flow.test_flow release.flow.test_record
```

They need Git but no network or account. Each step reads a few dozen small GitHub answers
and holds the release files in memory, at most 256 MiB each. No product code is affected.
