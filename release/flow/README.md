# Release workflow

> **Closed.** Every step that prepares, keeps a draft or publishes refuses, and nothing is signed, unless
> `STATE` in [`run.py`](run.py) says exactly that the flow is open. Only a rehearsal runs, and says so; it
> writes no tag, draft or signature. The flow still builds, tests and describes the old player with a sound
> card, which Cassist will not ship. It opens when each of those release tests has a counterpart for the
> router that fails on a planted fault.

Prepares, publishes and checks one release under the [release policy](../../docs/releases.md).
Nothing is published without the owner's approval, or while the rules for `main` and tags are
missing.

## One release

1. **Text.** A normal pull request sets `release/notes.json` for the version. Keys:
   `schema` (`1`), `version`, and lists of plain sentences in `summary`, `audience`,
   `tested`, `not_tested`, `limits` and `licences`, and `never_below` (see
   [Going back at home](#going-back-at-home)). A text for another version is refused.
2. **Rehearsal.** Start [Prepare release](../../.github/workflows/release.yml) on `main`
   with the version and the full commit at the tip of `main`. If `main` has moved on before
   the run starts, it is refused, because GitHub would build another commit. It builds and checks everything, signs nothing, keeps no draft, and
   lists in its summary everything that forbids publication.
3. **Prepare.** Start it again with `rehearsal` off. It waits for the commit's checks on
   `main`, builds, and stops at the first problem. It signs only the record. The artifact
   `prepared-release` then has the files, `release-record.json` and `pull-request.md`. The
   files are in a draft too. **Do not publish this draft by hand. The workflow publishes it
   after the owner's approval.**
4. **Release PR.** An agent opens a pull request of a branch in this repository. It only
   adds the record as `release/releases/<version>.json`, unchanged. Its title is
   `Publish Cassist <version>` and its text exactly `pull-request.md`. Publication
   compares both with the record.
5. **The owner approves it.** Before merging, the agent checks the repository's
   [immutable release setting](https://docs.github.com/rest/repos/repos#check-if-immutable-releases-are-enabled-for-a-repository)
   with a read-only request:

   ```sh
   gh api --method GET --include /repos/troykelly/cassist/immutable-releases
   ```

   GitHub documents HTTP `200` when the setting is enabled and `404` when it is
   disabled. The agent records the UTC time and HTTP status or error category in
   the release PR, never credentials or raw headers. **Do not merge** on `404`,
   denied access or any other unverified result. Only after owner approval and
   HTTP `200` with `enabled: true` for this repository does the agent merge the PR
   with a merge commit. The workflow still checks that GitHub locked the public release.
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
approves every change to them, and `.github/CODEOWNERS` must name exactly the same files, plus
those of `STAGING` in `start.py`. Those decide about the portal's staging site and not about a
release, so a change to them does not stop a release that is already prepared.

- Each job takes `start.py` from the commit and starts it before anything else. It checks the
  list, the owners and the files **before** any other release code runs.
- Python then gets only the listed modules, from the commit and not from the checkout. A file
  that Python would load instead, such as `release/versions/__init__.py`, stops the release.
  So does a new import of an unlisted file.
- Any file under `.github/actions/` stops a release until it is on the list.
- Data files on the list, such as `release/rights/selections.json`, are compared in the same way:
  they must be there and must not change between the two commits. **What the first step cannot
  notice** is a new data file outside the list that a program of the build starts to read. Whoever
  makes such a change must add the file, and the owner sees the change to that program.
  The installer, `tools/private-install/private_install.py`, is not on the list: like the engine
  and the integration, it is content of a release, which the owner approves by commit and checksum.
- To add a file, change the list, `CODEOWNERS`, and the folder's list in `start.py` together.

**Limits.** These checks are part of the code that they guard. Only the ruleset, which demands
the owner's approval, protects them. Before the owner approves the
release pull request, GitHub must show it as `REVIEW_REQUIRED` and `BLOCKED`.

**The build does not use this loader.** It starts its programs from the checkout, but so that
nothing can stand in for something else:

- First of all, [`release/checkout.py`](../checkout.py), taken from the commit like `start.py`, compares
  the checkout with the commit: the bytes, kind and mode of every file, and that nothing lies
  beside them, ignored files included. It calculates the checksums without Git, because Git
  can write other bytes than the commit has, by an attribute, a filter or its settings, and call
  them unchanged. After the engine's build it compares once more.
- Python runs isolated and without start-up files (`-I -S`), so it looks neither in the working
  folder nor beside the program. Each program loads `release` by its exact file.
- `RUSTUP_TOOLCHAIN` names the compiler, so that no `rust-toolchain` file chooses another one.
  `release/rights/engine.py` refuses every configuration file of cargo, and its environment
  variables but for the linker.
- The first step of a release also refuses a commit with a name that a tool would load by itself: a
  module of Python at the top, `.cargo` or `rust-toolchain` in any folder. `bin/check` asks the same
  of every change.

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

## Approved, but not published

If an approved version cannot be published any more, delete its draft and prepare a new
version. The record stays on `main`, and its version is never used again.

The previous release is the newest public one that has a record. **A public release that was
deleted is therefore forgotten:** the next one may say "first release" and leave out a target.
The owner sees both in the text that he approves.

## Going back at home

An installed Cassist keeps the engine that worked, and goes back to it by itself if an update
fails. The release provides what that needs:

- **`never_below` in `release/notes.json`:** `version`, the lowest one that this release may go
  back to; `reason`, one plain sentence that helps no attacker; and `decided_for`, this
  version, so that nobody copies an old answer. It must be a public release or this one, and it never
  falls, also if a release was deleted or never published. Raise it only for a hole that somebody without a pairing, a foreign file or stream can
  really use, by which a pairing that may only view gains more, or for a protection that the older engine
  would undo. If it lies above the release before, the texts say that this update cannot go back.
- **`formats` in the record:** the number of the format of each store, read from the engine's
  source. No store disappears or goes back to an older number. `pairing_format` is something
  else: the file of the Home Assistant integration. A new store is added to `STORES` in
  [`record.py`](record.py).
- **`engines` in the record:** the SHA-256 of each engine itself, not of its archive.
- **The list of public engines,** which `public_engines` in `record.py` makes from every record in
  `release/releases/` of the release's own commit, previews and deleted releases too. One line for each:
  `<SHA-256> <processor> <version> pairings=4,web=1,router=1,book-places=1`. `0` means that this
  engine does not have the store. A release is refused if a public release is missing in its own commit,
  or stands there with another engine or format, or if two releases have the same engine. **No package has the list yet.**

## Three test jobs

Three test jobs must have run on exactly the released commit. **"Did not run" counts as
failed.** A rehearsal runs those that exist.

| Job name in `release.yml` | Tests | Workflow |
| --- | --- | --- |
| `integration_with_player` | The Home Assistant integration against the real player, once for each listed version of Home Assistant | `ha-real-player.yml` |
| `installed_player` | End to end with the installed player | `real-player.yml` |
| `going_back` | Update from the release before, and going back by itself, on both processors | **Not there yet,** so no release is possible |

The first two build their own player from the commit, so they do not test the released files. The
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

Install the same version of both. Other combinations are not tested. The record names the
protocol between player and integration, read from the source of both, and the public notes
say whether it changed since the previous release.

## Check a download

Both Linux engine archives include the [offline API playground](../../api/v1/README.md)
beside the engine, not in the installed service. To restore a lost page, verify and
extract the same release archive again. Older archives may lack the page; their
original checksums and recovery records still apply.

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
