# SPDX-License-Identifier: Apache-2.0
"""The steps of the release workflows. Only release/flow/start.py starts them."""

import argparse
from datetime import datetime, timezone
import os
from pathlib import Path
import subprocess
import tempfile
import time

from release.authority import policy as authority
from release.flow import github, record as records
from release.inventory import preflight as gate
from release.inventory.preflight import Invalid, require
from release.versions import Version

ROOT = Path(__file__).resolve().parents[2]
RECORD, TEXT = "release-record.json", "pull-request.md"
BY_WORKFLOW = "Do not publish this draft by hand. The workflow publishes it after the owner's approval."
NOT_IMMUTABLE = """THE RELEASE IS PUBLIC, BUT GITHUB HAS NOT LOCKED IT. Its files could still be changed.
Do this now:
1. Tell the owner. Do not edit or delete the release.
2. With his sign-in, turn on immutable releases: PUT /repos/troykelly/cassist/immutable-releases
3. GitHub locks only later releases. So prepare a new version and have the owner approve it.
Until then, users must check each download with the attestation command in the release notes."""


# The flow is open only if this is exactly OPEN. Missing, empty or anything else means closed.
# Change it only when each release test of the old player has a counterpart for the router.
OPEN = "open: the router has its own release tests"
STATE = "closed"
CLOSED = ("releases are closed: this flow builds, tests and describes the old player with a sound card, which "
          "Cassist will not ship. It opens when the router has its own release tests")


def require_open():
    require(globals().get("STATE") == OPEN, CLOSED)


class Blockers(list):
    """A rehearsal collects what would forbid publication. A real run stops at the first."""

    def __init__(self, rehearsal):
        super().__init__()
        self.rehearsal = rehearsal

    def add(self, reason):
        if not self.rehearsal:
            raise Invalid(reason)
        self.append(str(reason))

    def attempt(self, step, *args, **kwargs):
        try:
            return step(*args, **kwargs)
        except (Invalid, authority.Denied) as error:
            self.add(str(error))
            return None


def wait_for_checks(api, commit, tries=80, pause=60):
    """main moves often, so a release usually starts before its commit is checked. Decides nothing."""
    for _ in range(tries):
        runs = api.pages(f"/actions/workflows/{github.SCAFFOLD}/runs?head_sha={commit}&event=push", "workflow_runs")
        if runs and all(run["status"] == "completed" for run in runs):
            return
        time.sleep(pause)


def source_state(api, git, version, commit, blockers):
    """What the source commit offers, and everything that forbids its release. Uses no build result."""
    git.fetch_main()
    require(api.get("")["id"] == github.POLICY.repository_id, "unexpected repository")
    require(git.on_main(commit), "the source commit is not on main")
    if git.file("refs/remotes/origin/main", records.path_of(version), missing=True) is not None:
        blockers.add("this version already has a release record")
    if github.tag_target(api, str(version)) is not None:
        blockers.add("this version already has a tag")
    blockers.attempt(check_workflows, git, commit)
    checks = blockers.attempt(github.checks_of, api, commit)
    public, on_main = blockers.attempt(github.published, api, git, commit) or (None, {})
    for problem in authority.source_problems(github.POLICY, version, authority.Source(commit, True), checks, public,
                                             github.ref_policy(api, f"refs/tags/{version}"),
                                             github.ref_policy(api, github.MAIN)):
        blockers.add(problem)
    previous, released = github.past(on_main, version)
    inventory, exists = gate.candidate(commit, git.root)
    targets = gate.decode(inventory, "inventory")["targets"]
    included = blockers.attempt(gate.scope, targets, released, exists) or gate.ALWAYS | released
    protocol = records.player_protocol(git.file(commit, "engine/src/lan_service/ws.rs").decode(),
                                       git.file(commit, "custom_components/cassist/client.py").decode())
    pairing = records.pairing_format(git.file(commit, "custom_components/cassist/storage.py").decode())
    expected = blockers.attempt(read_expected_tests, git, commit) or {job: {} for job in records.HOSTED}
    for job, runs in expected.items():
        for row in runs.values():
            if row["minimum"] is None:
                blockers.add(f"{records.HOSTED[job]}, {row['name']}: no minimum number of tests is confirmed")
    formats = {name: blockers.attempt(read_format, git, commit, name) for name in records.STORES}
    blockers.attempt(check_list, git, commit, on_main)
    notes = blockers.attempt(read_notes, git, commit, version)
    if notes is None:
        notes = {"schema": 1, "version": str(version), **dict.fromkeys(records.NOTES, ["Text missing."]),
                 "never_below": {"decided_for": str(version), "version": str(version), "reason": "Text missing."}}
    blockers.attempt(check_never_below, git, version, notes["never_below"]["version"], on_main)
    return {"targets": sorted(included), "not_included": sorted(targets.keys() - included), "previous": previous,
            "player_protocol": protocol, "pairing_format": pairing, "formats": formats, "notes": notes,
            "expected_tests": expected}


def check_workflows(git, commit):
    require(not git.text("diff-tree", "-r", commit, git.main(), "--", ".github/workflows"),
            "workflow files on main changed since the source commit, so GitHub does not let this workflow create the "
            "release. Prepare a new version")


def read_format(git, commit, name):
    source = git.file(commit, records.STORES[name], missing=True)
    require(source is not None, f"the source of the store {name} is not where release/flow/record.py says")
    return records.store_format(name, source.decode())


def approved_before(git, version):
    """Every older record on main, also of a release that was deleted, or approved and never published."""
    paths = git.text("ls-tree", "-r", "--name-only", git.main(), "--", "release/releases/").splitlines()
    entries = []
    for path in paths:
        if path.endswith(".json"):
            try:
                entries.append(records.parse_old(git.file(git.main(), path)))
            except Invalid as error:
                raise Invalid(f"{path}: {error}") from error
    return [entry for entry in entries if Version.parse(entry["version"]) < version]


def check_never_below(git, version, lowest, public):
    records.check_never_below(version, lowest, public)
    for entry in approved_before(git, version):
        require(Version.parse(entry["never_below"]) <= Version.parse(lowest),
                f"never_below: lower than in the record of {entry['version']}")


def check_list(git, commit, on_main):
    """The build makes the list of public engines from the records of its own commit. None may be missing there."""
    for version, entry in sorted(on_main.items()):
        data = git.file(commit, records.path_of(version), missing=True)
        require(data is not None and records.public_engines([records.parse_old(data)]) == records.public_engines([entry]),
                f"the source commit does not have the record of {version} as it is on main, so its list of public "
                "engines would be wrong")


def check_past(api, git, entry):
    """What the record says about earlier releases must still be true. Two may have been prepared at once."""
    _, on_main = github.published(api, git, entry["commit"])
    previous, released = github.past(on_main, Version.parse(entry["version"]))
    require(entry["previous"] == records.summary_of(previous), "another release came between. Prepare a new version")
    require(released <= set(entry["targets"]), "a target of an earlier release is missing")
    version = Version.parse(entry["version"])
    earlier = {old: row for old, row in on_main.items() if old < version}
    check_never_below(git, version, entry["never_below"], earlier)
    check_list(git, entry["commit"], earlier)


def read_expected_tests(git, commit):
    return records.parse_expected_tests(git.file(commit, records.EXPECTED_TESTS))


def read_notes(git, commit, version):
    notes = gate.decode(git.file(commit, "release/notes.json"), "release notes")
    records.check_notes(notes, version)
    return notes


def make_record(state, git, version, commit, files, run, jobs, blockers):
    """Check the built files and write the record of exactly these bytes."""
    blockers.attempt(records.check_built, files, version, jobs.get("build", {}).get("outputs"))
    for blocker in records.check_files(files, version, commit, state["targets"]):
        blockers.add(blocker)
    hosted = {job: blockers.attempt(records.hosted_result, job, jobs.get(job), state["expected_tests"][job], commit)
              for job in sorted(records.HOSTED)}
    previous = state["previous"]
    entry = {
        "schema": 1, "version": str(version), "channel": version.channel, "commit": commit,
        "previous": records.summary_of(previous),
        "targets": state["targets"], "not_included": state["not_included"], "player_protocol": state["player_protocol"],
        "pairing_format": state["pairing_format"], "formats": state["formats"],
        "engines": records.engine_sums(files, version, state["targets"]),
        "never_below": state["notes"]["never_below"]["version"],
        "hosted_tests": hosted, "run": run,
        "main_ahead": {"commit": git.main(), "commits": git.ahead(commit)},
        "checks": sorted(name for name, _ in github.CHECKS), "notes": state["notes"],
        "files": {name: {"sha256": records.sha256(data), "size": len(data)} for name, data in files.items()}}
    if None not in entry["formats"].values():  # The next release must be able to list it.
        blockers.attempt(lambda: records.public_engines([*approved_before(git, version), entry]))
    if not blockers:  # Otherwise it only repeats what is known.
        blockers.attempt(records.parse, records.encode(entry))
        blockers.attempt(records.check_texts, entry)
    return entry


def rehearsal_text(blockers):
    reasons = "\n".join(f"- {reason}" for reason in dict.fromkeys(blockers)) or "- Nothing found in this rehearsal."
    return ("# Rehearsal only\n\n**Nothing was published, signed or stored as a draft.** "
            + ("**This version could not be published.** " if blockers else "")
            + f"What forbids it now:\n\n{reasons}\n\n---\n\nThe owner would get the following text.\n\n")


# The draft and the release

def find_release(api, version):
    """The one release with this version, public or draft, or None."""
    rows = [row for row in api.pages("/releases") if row["tag_name"] == str(version)]
    require(len(rows) <= 1, "several releases have this version. Someone must look at them; nothing was changed")
    return api.get(f"/releases/{int(rows[0]['id'])}") if rows else None


def expected_release(entry, repository):
    return {"tag_name": entry["version"], "target_commitish": entry["commit"], "name": records.title(entry),
            "body": records.release_notes(entry, repository), "prerelease": entry["channel"] == "preview"}


def same_release(row, entry, repository):
    expected = expected_release(entry, repository)
    if row["draft"] is False:
        del expected["target_commitish"]  # The tag counts then, and is checked on its own.
    wrong = [key for key, value in expected.items() if row[key] != value]
    require(not wrong, f"the release on GitHub differs from the record in: {', '.join(wrong)}")


def same_assets(row, entry):
    """GitHub's own checksums must be those of the record. Returns {name: asset ID}."""
    assets = {asset["name"]: asset for asset in row["assets"]}
    require(len(assets) == len(row["assets"]) and assets.keys() == entry["files"].keys(),
            "the release on GitHub does not have exactly the files of the record")
    for name, expected in entry["files"].items():
        asset = assets[name]
        require(not asset["label"], f"{name}: GitHub shows another name for it")
        require((asset["state"], asset["size"], asset["digest"])
                == ("uploaded", expected["size"], f"sha256:{expected['sha256']}"), f"{name}: changed on GitHub")
    return {name: asset["id"] for name, asset in assets.items()}


def make_draft(api, entry, files):
    """Create or complete the draft. Never changes a public release or a finished file."""
    records.compare_files(entry, files)
    others = [row["tag_name"] for row in api.pages("/releases") if row["draft"] and row["tag_name"] != entry["version"]]
    require(not others, "another release is still a draft. Finish or delete it first")
    row = find_release(api, entry["version"])
    if row is None:
        row = api.send("POST", "/releases", {**expected_release(entry, api.repository), "draft": True})
    require(row["draft"] is True, "this version is already public")
    same_release(row, entry, api.repository)
    present = {}
    for asset in row["assets"]:
        require(asset["name"] in files, "the draft has an unexpected file")
        if asset["state"] == "uploaded":
            present[asset["name"]] = asset
        else:  # An interrupted upload has no bytes that anyone could have seen.
            api.send("DELETE", f"/releases/assets/{int(asset['id'])}")
    for name, data in sorted(files.items()):
        if name in present:
            require(present[name]["digest"] == f"sha256:{records.sha256(data)}",
                    f"{name}: the draft has other bytes. Use a new version, or delete the draft")
        else:
            api.upload(row, name, data)
    row = find_release(api, entry["version"])
    require(row is not None and row["draft"] is True, "the draft disappeared")
    same_assets(row, entry)
    return row


def check_bytes(entry, files):
    """The recorded bytes, and from the archives themselves that they may be published."""
    records.compare_files(entry, files)
    require(records.engine_sums(files, entry["version"], entry["targets"]) == entry["engines"],
            "an engine is not the one of the release record")
    blockers = records.check_files(files, Version.parse(entry["version"]), entry["commit"], entry["targets"])
    require(not blockers, "; ".join(blockers))


def publication(api, row):
    target = github.tag_target(api, row["tag_name"])
    require(target is not None, "the public release has no tag")
    return authority.Publication(row["id"], row["tag_name"], row["prerelease"], row["draft"], row["published_at"],
                                 row.get("immutable"), f"refs/tags/{row['tag_name']}", *target)


def publish(api, git, merge, collect=github.evidence):
    """Publish the approved draft, or confirm that exactly it is public already."""
    require_open()
    _, entry = github.merged_record(git, merge)
    row = find_release(api, entry["version"])
    require(row is not None, "there is no draft for this record")
    same_release(row, entry, api.repository)
    ids = same_assets(row, entry)
    check_bytes(entry, {asset["name"]: api.download(asset) for asset in row["assets"]})
    records.check_expected_tests(entry, read_expected_tests(git, entry["commit"]))
    # Everything that people can change is read again only now.
    evidence = collect(api, git, merge)
    github.check_text(api, merge, entry)
    check_past(api, git, entry)
    approved = authority.verify_approval(github.POLICY, evidence)
    if row["draft"]:
        source = approved.commit
        check_workflows(git, source)
        target = github.tag_target(api, entry["version"])
        require(target in (None, ("commit", source)), "the tag already exists for another commit")
        latest = find_release(api, entry["version"])
        require(latest is not None and latest["id"] == row["id"], "the draft was replaced")
        same_release(latest, entry, api.repository)
        require(same_assets(latest, entry) == ids, "a draft file was replaced")
        if latest["draft"]:
            api.send("PATCH", f"/releases/{int(row['id'])}", {
                **expected_release(entry, api.repository), "draft": False,
                "make_latest": "true" if entry["channel"] == "stable" else "false"})
    return retry(confirm, api, entry, evidence, tries=4, pause=15)


def confirm(api, entry, evidence):
    """Read the public release back. Every failure here is about files that are already public."""
    row = find_release(api, entry["version"])
    require(row is not None and row["draft"] is False, "GitHub does not show the release as public. Run this job again")
    require(row.get("immutable") is True, NOT_IMMUTABLE)
    same_release(row, entry, api.repository)
    same_assets(row, entry)
    return row, authority.verify_release(github.POLICY, evidence, publication(api, row))


def verify_attestation(path, *options):
    done = subprocess.run(["gh", "attestation", "verify", str(path), "--repo", records.REPOSITORY, "--source-ref",
                           github.MAIN, "--deny-self-hosted-runners", *options], capture_output=True, timeout=120)
    require(done.returncode == 0, f"{Path(path).name}: no valid attestation")


def signer(workflow):
    return "--cert-identity", records.identity(workflow)


def check_public(api, git, merge, folder, verify=verify_attestation, collect=github.evidence):
    """What a user does: download without an account, compare, and check the attestation."""
    _, entry = github.merged_record(git, merge)
    row, verified = confirm(api, entry, collect(api, git, merge))
    files = {asset["name"]: api.download(asset, public=True) for asset in row["assets"]}
    check_bytes(entry, files)
    folder.mkdir(parents=True, exist_ok=True)
    folder = Path(tempfile.mkdtemp(dir=folder))  # A retry starts afresh.
    write_files(folder, files)
    for name in sorted(files):
        verify(folder / name, *signer(records.PUBLISH))
    return verified


def retry(step, *args, tries=6, pause=20):
    """For delays between GitHub's servers. The step only reads."""
    for left in range(tries - 1, -1, -1):
        try:
            return step(*args)
        except (Invalid, authority.Denied):
            if not left:
                raise
            time.sleep(pause)


# Files and commands

def read_files(folder):
    """Each workflow artifact is a folder with one file of the same name."""
    files = {}
    for entry in sorted(Path(folder).iterdir()):
        inner = list(entry.iterdir()) if entry.is_dir() and not entry.is_symlink() else [entry]
        require(len(inner) == 1 and inner[0].name == entry.name and inner[0].is_file() and not inner[0].is_symlink(),
                "unexpected build result")
        require(inner[0].stat().st_size <= records.MAX_FILE, "a release file is too large")
        files[entry.name] = inner[0].read_bytes()
    return files


def write_files(folder, files):
    folder.mkdir(parents=True, exist_ok=True)
    for name, data in files.items():
        with open(folder / name, "xb") as stream:
            stream.write(data)


def set_output(name, value):
    """Outputs, unlike artifacts, cannot be replaced by another job of the run."""
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as stream:
        stream.write(f"{name}<<END_OF_VALUE\n{value}\nEND_OF_VALUE\n")


def summary(text):
    path = os.environ.get("GITHUB_STEP_SUMMARY")
    if path:
        with open(path, "a", encoding="utf-8") as stream:
            stream.write(text)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("step", choices=("plan", "assemble", "draft", "approved", "publish", "check"))
    parser.add_argument("--files", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args(argv)
    environment = os.environ
    commit = environment["GITHUB_SHA"]
    api, git = github.Api(records.REPOSITORY, environment.get("GH_TOKEN")), github.Git(ROOT)
    try:
        require(environment["GITHUB_REPOSITORY"] == records.REPOSITORY and environment["GITHUB_REF"] == github.MAIN,
                "this runs only on main of the original repository")
        if args.step in ("plan", "assemble"):
            blockers = Blockers(environment["REHEARSAL"] != "false")
            blockers.attempt(require_open)
            version = parse_version(environment["VERSION"])
            # Every job of this run, also a called one, uses GITHUB_SHA. It must be the commit that was meant.
            require(environment["SOURCE"] == commit, "main has moved on, or this is not its full commit. This run would "
                                                     f"build and test {commit}. Start again with the commit that you want")
            if args.step == "plan":
                if (version.year, version.month, version.day) != datetime.now(timezone.utc).timetuple()[:3]:
                    blockers.add("the version is not of today (UTC)")
                wait_for_checks(api, commit)
            state = source_state(api, git, version, commit, blockers)
            if args.step == "assemble":
                files = read_files(args.files)
                files[records.SUMS] = records.sums(files)
                entry = make_record(state, git, version, commit, files, int(environment["GITHUB_RUN_ID"]),
                                    gate.decode(environment["JOBS"].encode(), "job results"), blockers)
                text = records.pull_request(entry)
                if blockers.rehearsal:
                    text = rehearsal_text(blockers) + records.pull_request(entry, rehearsal=True)
                write_files(args.output, {**files, RECORD: records.encode(entry), TEXT: text.encode()})
                if not blockers.rehearsal:  # Without a checksum, nothing can be signed.
                    set_output("record", records.sha256(records.encode(entry)))
                summary(text)
            for reason in dict.fromkeys(blockers):
                print(f"Would forbid publication: {reason}")
        elif args.step == "draft":
            require_open()
            files = read_files(args.files)
            files.pop(TEXT)
            data = files.pop(RECORD)
            require(records.sha256(data) == environment["RECORD_SHA256"], "the record was replaced after it was written")
            entry = records.parse(data)
            require(entry["commit"] == commit, "the record is for another commit")
            check_bytes(entry, files)
            git.fetch_main()
            check_workflows(git, commit)
            make_draft(api, entry, files)
            summary(f"**{BY_WORKFLOW}**\n")
        elif args.step == "approved":
            require_open()  # Before anything is signed.
            path, entry = github.merged_record(git, commit)
            authority.verify_approval(github.POLICY, github.evidence(api, git, commit))
            github.check_text(api, commit, entry)
            check_past(api, git, entry)
            records.check_expected_tests(entry, read_expected_tests(git, entry["commit"]))
            with tempfile.TemporaryDirectory() as folder:
                write_files(Path(folder), {RECORD: git.file(commit, path)})
                verify_attestation(Path(folder) / RECORD, *signer(records.PREPARE), "--source-digest", entry["commit"])
            set_output("subjects", "\n".join(f"{row['sha256']}  {name}" for name, row in sorted(entry["files"].items())))
        elif args.step == "publish":
            publish(api, git, commit)
        else:
            retry(check_public, api, git, commit, args.output)
    except (Invalid, authority.Denied, OSError, subprocess.SubprocessError, KeyError, TypeError) as error:
        known = isinstance(error, (Invalid, authority.Denied))
        reason = str(error) if known else f"unexpected answer or file ({type(error).__name__})"
        summary(f"## Refused\n\n{reason}\n")
        parser.exit(1, f"Release {args.step} refused: {reason}\n")
    print(f"Release {args.step}: done")


def parse_version(text):
    try:
        return Version.parse(text)
    except ValueError:
        raise Invalid("the version is not a CalVer") from None
