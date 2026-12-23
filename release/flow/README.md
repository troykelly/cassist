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
   `main`, builds, and stops at the first problem. The artifact `prepared-release` then
   has the files, `release-record.json` and `pull-request.md`. The files are in a draft too.
4. **Release PR.** An agent opens a pull request of a branch in this repository. It only
   adds the record as `release/releases/<version>.json`, unchanged. Its text is exactly
   `pull-request.md`.
5. **The owner approves it.** An agent merges it with a merge commit.
6. **Publish.** [Publish release](../../.github/workflows/release-publish.yml) starts by
   itself. It checks the approval, signs the files, checks everything again, publishes the
   draft, and then downloads and checks the public files as a user would.

`main` may move on between 3 and 6. **Only changes under `.github/workflows/` must wait:**
GitHub documents that a workflow's own token cannot create a tag on a commit whose
workflow files differ from those on `main`. Publication then stops with that message.
This limit is documented but untried here.

## Who may do what

| Job | Permission beyond reading | Builds or starts release files |
| --- | --- | --- |
| Build | None | Yes |
| Sign (in both workflows) | Attestations | No |
| Keep the draft, publish | `contents: write` | No |

GitHub shows drafts only to a token that can write. So the job that publishes also
compares the draft.

## When something goes wrong

- **Before publication:** nothing is public. Run the failed jobs of the same run again.
  Finished files are compared and kept, never replaced. If the draft has other content,
  the workflow stops. A new version is the safe way on. Delete the abandoned draft first.
- **After publication:** the same run can be repeated. It changes nothing that is public.
- **Not locked:** if GitHub does not show the release as immutable, the run fails and says
  what to do. The files are public then.
- **A mistake in a public release:** make a new version. Never edit a release.
- **One at a time:** both workflows share one queue. A second draft is refused.

## Two test jobs

Two test jobs must have run on exactly the released commit. **"Did not run" counts as
failed.** Neither is connected yet, so every real run is refused and a rehearsal says so.

| Job name in `release.yml` | Tests | Workflow |
| --- | --- | --- |
| `integration_with_player` | The Home Assistant integration against the real player, once for each listed version of Home Assistant | Not fixed yet |
| `installed_player` | End to end with the installed player. It builds its own player from the commit, and the owner's text says so | `real-player.yml`, not on `main` yet |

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
workflow file to `.github/CODEOWNERS`. Set the minimums after a rehearsal has shown the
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
  --signer-workflow troykelly/cassist/.github/workflows/release-publish.yml \
  --source-ref refs/heads/main --deny-self-hosted-runners
```

| Check | Shows | Does not show |
| --- | --- | --- |
| `SHA256SUMS` | The download is not damaged | Who made it. Someone who can replace the file can replace the sums |
| Attestation | The publishing workflow on this project's `main` signed exactly this file, after it had checked the owner's approval | That the program is free of faults, or that GitHub or the project's account was not taken over |
| `gh release verify-asset <version> FILE --repo troykelly/cassist` | The file is the one in that locked GitHub release | The owner's approval. A release made by hand passes too |

Keep every option. With `--repo` alone, a file signed by any workflow of this repository
passes, also one that was prepared but never approved.

## Limits

- **The texts come from the code on `main`.** If `release/flow` changes the wording between
  preparation and publication, the texts no longer match, and publication stops.
- **The text can be changed for a while.** Publication compares the pull request's text
  with the record. It cannot see a text that was changed before the approval and changed
  back after it. GitHub shows the edits in the pull request.
- **The checks are only as good as their workflow.** The owner need not approve changes to
  `scaffold.yml` or `bin/check`.
- **Licences** are a statement in the text, not a machine check.
- **Settings are read, not set.** The workflow stops if the rules for `main` or the tag are
  weaker than needed. It cannot see beforehand whether releases will be locked.
- The tests use a made-up GitHub. Only real runs show that GitHub behaves as documented.

## Tests

```sh
python3 -B -m unittest -v release.flow.test_flow release.flow.test_record
```

They need Git but no network or account. Each step reads a few dozen small GitHub answers
and holds the release files in memory, at most 256 MiB each. No product code is affected.
