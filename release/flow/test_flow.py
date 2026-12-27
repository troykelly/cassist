# SPDX-License-Identifier: Apache-2.0
"""The whole flow against a made-up GitHub and a real, temporary Git repository. No network."""

from contextlib import redirect_stderr, redirect_stdout
import copy
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, patch
import urllib.error
import urllib.parse
import urllib.request
import zipfile

from release.authority.policy import Denied, VerifiedRelease
from release.flow import github, record as records, run
from release.inventory import preflight as gate
from release.inventory.preflight import Invalid
from release.versions import Version, platform_versions

ROOT = Path(__file__).resolve().parents[2]
WS, CLIENT = "engine/src/lan_service/ws.rs", "custom_components/cassist/client.py"
STORAGE = "custom_components/cassist/storage.py"
SCAFFOLD = ".github/workflows/scaffold.yml"
VERSION = "2026.12.24.1-preview.1"
REAL_RUN = subprocess.run
OWNER, AGENT = 4564803, 216457062
RULES = {
    "branch": [{"type": "deletion"}, {"type": "non_fast_forward"},
               {"type": "pull_request", "parameters": {"require_code_owner_review": True,
                                                       "dismiss_stale_reviews_on_push": True}},
               {"type": "required_status_checks", "parameters": {"required_status_checks": [
                   {"context": name, "integration_id": 15368} for name in ("check", "receiver", "macos")]}}],
    "tag": [{"type": "deletion"}, {"type": "update"}],
}


def notes(version=VERSION, lowest=VERSION, reason="Synthetic reason."):
    return {"schema": 1, "version": version,
            "never_below": {"decided_for": version, "version": lowest, "reason": reason}, **{part: [f"Synthetic {part}."] for part in records.NOTES}}


HA = ("_2026_10_4", "_2026_12_2")
FORMATS = {"pairings": 3, "web": 1, "router": 1, "book-places": 1, "sendspin": 1}
EXPECTED = {"installed_player": {"": {"name": "Debian 13", "minimum": 10}},
            "going_back": {suffix: {"name": f"Debian 13{suffix}".replace("_", " "), "minimum": 10}
                           for suffix in ("_amd64", "_arm64")},
            "integration_with_player": {suffix: {"name": f"Home Assistant {suffix[1:].replace('_', '.')}", "minimum": 10}
                                        for suffix in HA}}


def store(number):
    return f"const FILE: &str = \"x\";\npub const VERSION: u64 = {number};\n"


def expected_file(jobs=EXPECTED):
    return json.dumps({"schema": 1, "jobs": jobs})


def hosted(commit):
    """What GitHub's `needs` holds. Outputs are always text."""
    return {"build": {"result": "success", "outputs": {}}, **{job: {"result": "success", "outputs": {
        "commit": commit, **{f"tests_run{suffix}": "12" for suffix in runs},
        **{f"tests_skipped{suffix}": "0" for suffix in runs}}} for job, runs in EXPECTED.items()}}


def engine(version, commit, target, *, network_control=True, installer=b"synthetic installer", change=None, extra=None,
           body=None):
    arch, rust = records.ENGINES[target]
    folder, files = f"cassist-engine-{version}-linux-{arch}", {"cassist-engine": (body or f"synthetic {commit}").encode() + arch.encode()}
    if installer is not None:
        files["install"] = installer
    about = {"schema": 1, "version": version, "commit": commit, "target": rust,
             "sha256": records.sha256(files["cassist-engine"]), "network_control": network_control,
             "installer_sha256": installer and records.sha256(installer)}
    files["release.json"] = json.dumps({**about, **(change or {})}).encode()
    output = io.BytesIO()
    with tarfile.open(fileobj=output, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        member = tarfile.TarInfo(folder)
        member.type = tarfile.DIRTYPE
        archive.addfile(member)
        for name, data in {**files, **(extra or {})}.items():
            member = tarfile.TarInfo(f"{folder}/{name}")
            member.size = len(data)
            archive.addfile(member, io.BytesIO(data))
    return output.getvalue()


def package(version):
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w") as archive:
        # A fixed date. With the present time, two builds of the same input differ now and then.
        archive.writestr(zipfile.ZipInfo("manifest.json", (1980, 1, 1, 0, 0, 0)), json.dumps({"domain": "cassist",
                                                      "version": platform_versions(Version.parse(version)).semver}))
    return output.getvalue()


def with_build(jobs, version, files):
    """What the build job itself measured, as its outputs."""
    names = records.file_names(version, gate.ALWAYS)
    jobs["build"]["outputs"] = {
        "sha256_linux_amd64": records.sha256(files[names["engine-linux-amd64"]]),
        "sha256_linux_arm64": records.sha256(files[names["engine-linux-arm64"]]),
        "sha256_home_assistant": records.sha256(files[records.INTEGRATION])}
    return jobs


def built(version, commit, **options):
    names = records.file_names(version, gate.ALWAYS)
    # Like the real one, the made-up engine is another for each commit.
    files = {names[target]: engine(version, commit, target, **options) for target in records.ENGINES}
    return {**files, records.INTEGRATION: package(version)}


class GitHub(github.Api):
    """Answers like GitHub's documented API, from plain data that tests change."""

    def __init__(self, git):
        super().__init__(records.REPOSITORY, "synthetic-token")
        self.git, self.writes, self.after_send, self.locks = git, [], None, True
        self.repo = {"id": 1499923936, "default_branch": "main"}
        self.rulesets = {number: {"id": number, "target": target, "enforcement": "active", "rules": RULES[target],
                                  "conditions": {"ref_name": {"include": ["~ALL"], "exclude": []}}}
                         for number, target in ((1, "branch"), (2, "tag"))}
        self.rulesets = copy.deepcopy(self.rulesets)
        self.bypass = {1: 0, 2: 0}
        self.releases, self.blobs, self.tags, self.runs, self.jobs = {}, {}, {}, [], {}
        self.pulls, self.reviews, self.activity = {}, {}, {}
        self.next = 100

    def number(self):
        self.next += 1
        return self.next

    def green(self, commit, **change):
        number = self.number()
        self.runs.append({"id": number, "head_sha": commit, "event": "push", "head_branch": "main", "status": "completed",
                          "workflow_id": github.SCAFFOLD, "repository": {"id": 1499923936}, **change})
        self.jobs[number] = [{"id": self.number(), "head_sha": commit, "name": name, "app": {"id": 15368},
                              "status": "completed", "conclusion": "success"} for name in ("check", "receiver", "macos")]

    def _open(self, method, url, body=None, *, missing=False, limit=0, **_):
        parts = urllib.parse.urlsplit(url)
        query = dict(urllib.parse.parse_qsl(parts.query))
        if parts.netloc == "uploads.github.com":
            return self.add_file(int(parts.path.split("/")[-2]), query["name"], body)
        if parts.path == "/graphql":
            return json.dumps({"data": {"repository": {"rulesets": {"pageInfo": {"hasNextPage": False}, "nodes": [
                {"databaseId": number, "bypassActors": {"totalCount": count}}
                for number, count in self.bypass.items()]}}}}).encode()
        path = parts.path.removeprefix(f"/repos/{records.REPOSITORY}")
        if match := re.fullmatch(r"/releases/assets/(\d+)", path):
            if method == "DELETE":
                self.writes.append((method, path))
                for row in self.releases.values():
                    row["assets"] = [asset for asset in row["assets"] if asset["id"] != int(match[1])]
                return b""
            return self.blobs[int(match[1])]
        answer = self.answer(method, path, query, body and json.loads(body))
        if answer is None:
            if missing:
                return None
            raise Invalid(f"GitHub answered 404 to {method} {path}")
        if isinstance(answer, (list, dict)) and "page" in query:
            start = (int(query["page"]) - 1) * int(query["per_page"])
            if isinstance(answer, list):
                answer = answer[start:start + int(query["per_page"])]
        return json.dumps(answer).encode()

    def answer(self, method, path, query, body):
        if method == "POST" and path == "/releases":
            return self.write(method, path, body)
        if method == "PATCH":
            return self.write(method, path, body)
        if path == "":
            return self.repo
        if path == "/releases":
            return list(self.releases.values())
        if match := re.fullmatch(r"/releases/(\d+)", path):
            return self.releases.get(int(match[1]))
        if path == "/rulesets":
            return list(self.rulesets.values())
        if match := re.fullmatch(r"/rulesets/(\d+)", path):
            return self.rulesets.get(int(match[1]))
        if match := re.fullmatch(r"/git/ref/tags/(.+)", path):
            target = self.tags.get(match[1])
            return target and {"ref": f"refs/tags/{match[1]}", "object": {"type": target[0], "sha": target[1]}}
        if path == f"/actions/workflows/{github.SCAFFOLD}/runs":
            rows = [row for row in self.runs if row["head_sha"] == query["head_sha"]]
            return {"total_count": len(rows), "workflow_runs": rows}
        if match := re.fullmatch(r"/actions/runs/(\d+)/jobs", path):
            rows = self.jobs[int(match[1])]
            return {"total_count": len(rows), "jobs": rows}
        if match := re.fullmatch(r"/commits/(\w+)/check-runs", path):
            rows = [job for jobs in self.jobs.values() for job in jobs if job["head_sha"] == match[1]]
            return {"total_count": len(rows), "check_runs": rows}
        if match := re.fullmatch(r"/commits/(\w+)/pulls", path):
            return [row for row in self.pulls.values() if row["merge_commit_sha"] == match[1]]
        if match := re.fullmatch(r"/pulls/(\d+)", path):
            return self.pulls[int(match[1])]
        if match := re.fullmatch(r"/pulls/(\d+)/reviews", path):
            return self.reviews[int(match[1])]
        if path == "/activity":
            return self.activity[query["ref"]]
        raise AssertionError(f"unexpected request {method} {path}")

    def write(self, method, path, body):
        self.writes.append((method, path))
        if method == "POST":
            number = self.number()
            self.releases[number] = {**body, "id": number, "immutable": False, "published_at": None, "assets": [],
                                     "upload_url": f"https://uploads.github.com/repos/x/y/releases/{number}/assets{{?name}}"}
            row = self.releases[number]
        else:
            row = self.releases[int(path.split("/")[-1])]
            row.update({key: value for key, value in body.items() if key != "make_latest"})
            if row["draft"] is False:
                row.update(published_at="2026-12-24T12:00:00Z", immutable=self.locks)
                self.tags.setdefault(row["tag_name"], ("commit", row["target_commitish"]))
        if self.after_send:
            self.after_send(row)
        return row

    def add_file(self, release, name, data, state="uploaded"):
        self.writes.append(("UPLOAD", name))
        asset = {"id": self.number(), "name": name, "label": "", "state": state, "size": len(data),
                 "digest": f"sha256:{records.sha256(data)}",
                 "browser_download_url": f"https://github.com/{records.REPOSITORY}/releases/download/x/{name}"}
        self.blobs[asset["id"]] = data
        self.releases[release]["assets"].append(asset)
        return json.dumps(asset).encode()

    def download(self, asset, *, public=False):
        return self.blobs[asset["id"]]


STATE = run.STATE


def setUpModule():
    """The other tests here are about an open flow."""
    opened = patch.object(run, "STATE", run.OPEN)
    opened.start()
    unittest.addModuleCleanup(opened.stop)


class ClosedTest(unittest.TestCase):
    """While the flow still belongs to the old player, no step may write anything at GitHub."""

    def step(self, name):
        """How a step ends, what it says, and everything that it asked of GitHub or Git."""
        environment = {"GITHUB_SHA": "a" * 64, "GITHUB_REPOSITORY": records.REPOSITORY, "GITHUB_REF": github.MAIN,
                       "GITHUB_STEP_SUMMARY": "", "VERSION": VERSION, "SOURCE": "a" * 64, "REHEARSAL": "false"}
        asked, shown = Mock(), io.StringIO()
        with patch.dict(os.environ, environment), patch.object(run, "wait_for_checks"), \
                patch.object(run, "datetime") as clock, patch.object(github, "Api", lambda *args: asked.api), \
                patch.object(github, "Git", lambda *args: asked.git), redirect_stderr(shown), redirect_stdout(shown), \
                self.assertRaises(SystemExit) as end:
            day = Version.parse(VERSION)
            clock.now.return_value.timetuple.return_value = (day.year, day.month, day.day)
            run.main([name])
        return end.exception.code, shown.getvalue(), asked.mock_calls

    def test_the_flow_is_closed(self):
        self.assertNotEqual(STATE, run.OPEN)
        self.assertIn("old player", run.CLOSED)

    def test_every_step_refuses_before_it_asks_or_writes_anything(self):
        # `plan` and `assemble` prepare, `approved` stands before the signing job, `draft` keeps, `publish` publishes.
        for state in ("closed", None, "", "open", True, 1, " " + run.OPEN):
            with patch.object(run, "STATE", state):
                for name in ("plan", "assemble", "draft", "approved", "publish"):
                    with self.subTest(state=state, step=name):
                        code, text, asked = self.step(name)
                        self.assertEqual((code, asked), (1, []), text)
                        self.assertIn(run.CLOSED, text)

    def test_a_missing_state_means_closed(self):
        with patch.object(run, "STATE", run.OPEN):
            del run.STATE
            with self.assertRaisesRegex(Invalid, "releases are closed"):
                run.require_open()
            run.STATE = run.OPEN  # For the end of the patch.


class FlowCase(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name) / "work"
        self.root.mkdir()
        self.do("init", "--quiet", "--initial-branch=main", "--object-format=sha256")
        self.do("remote", "add", "origin", str(self.root))
        inventory = json.loads((ROOT / "release/inventory/targets.json").read_bytes())
        for name in gate.ALWAYS:
            inventory["targets"][name].update(status="ready", **dict.fromkeys(gate.STEPS, ["step.py"]))
        self.source = self.commit({
            "step.py": "pass\n", "release/notes.json": json.dumps(notes()),
            records.EXPECTED_TESTS: expected_file(),
            "release/inventory/targets.json": json.dumps(inventory), SCAFFOLD: "on: push\n",
            WS: (ROOT / WS).read_text(), CLIENT: (ROOT / CLIENT).read_text(), STORAGE: "_VERSION = 1\n",
            **{records.STORES[name]: store(number) for name, number in FORMATS.items()}})
        self.git = github.Git(self.root)
        waiting = patch.object(run.time, "sleep")
        waiting.start()
        self.addCleanup(waiting.stop)
        self.api = GitHub(self.git)
        self.api.green(self.source)

    def do(self, *args):
        return subprocess.run(["git", "-C", str(self.root), "-c", "user.name=Synthetic", "-c", "commit.gpgsign=false",
                               "-c", "user.email=synthetic@example.invalid", *args],
                              check=True, capture_output=True).stdout.decode().strip()

    def commit(self, changes):
        for name, text in changes.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        self.do("add", "--all")
        self.do("commit", "--quiet", "--allow-empty", "-m", "synthetic")
        return self.do("rev-parse", "HEAD")

    def prepare(self, version=VERSION, *, rehearsal=False, jobs=None, **options):
        blockers = run.Blockers(rehearsal)
        parsed = Version.parse(version)
        state = run.source_state(self.api, self.git, parsed, self.source, blockers)
        files = built(version, self.source, **options)
        files[records.SUMS] = records.sums(files)
        jobs = with_build(hosted(self.source), version, files) if jobs is None else jobs
        if "build" in jobs and not jobs["build"]["outputs"]:
            with_build(jobs, version, files)
        entry = run.make_record(state, self.git, parsed, self.source, files, 77, jobs, blockers)
        return entry, files, blockers

    def approve(self, entry, extra=None, number=7):
        """main moves on, then the release PR is opened, approved and merged."""
        self.commit({f"later-{number}.txt": "not in the release\n"})
        merge = self.pull({records.path_of(entry["version"]): records.encode(entry).decode(), **(extra or {})}, number)
        self.api.pulls[number].update(title=records.pull_title(entry),
                                      body=records.pull_request(entry).replace("\n", "\r\n"))
        return merge

    def pull(self, changes, number):
        """A pull request that the owner approved and the agent merged."""
        self.do("checkout", "--quiet", "-b", f"release-{number}")
        head = self.commit(changes)
        self.do("checkout", "--quiet", "main")
        self.do("merge", "--quiet", "--no-ff", "-m", "release", head)
        merge = self.do("rev-parse", "HEAD")
        repo = {"id": 1499923936}
        self.api.pulls[number] = {
            "number": number, "merge_commit_sha": merge, "merged": True, "merged_at": "2026-12-24T11:30:00Z",
            "base": {"ref": "main", "repo": repo}, "head": {"ref": f"release-{number}", "sha": head, "repo": repo},
            "title": "x", "body": "x", "user": {"id": AGENT}, "merged_by": {"id": AGENT}}
        self.api.reviews[number] = [{"user": {"id": OWNER}, "commit_id": head, "state": "APPROVED",
                                     "submitted_at": "2026-12-24T11:20:00Z"}]
        self.api.activity[f"refs/heads/release-{number}"] = [
            {"activity_type": "branch_creation", "actor": {"id": AGENT}, "after": head, "timestamp": "2026-12-24T11:00:00Z"}]
        return merge

    def ready(self):
        """An approved release with its draft."""
        entry, files, _ = self.prepare()
        run.make_draft(self.api, entry, files)
        merge = self.approve(entry)
        self.api.writes.clear()
        return entry, files, merge

    def environment(self, merge):
        return {"GITHUB_WORKFLOW_REF": f"{records.REPOSITORY}/{records.PUBLISH}@refs/heads/main",
                "GITHUB_REPOSITORY_ID": "1499923936", "GITHUB_WORKFLOW_SHA": merge}

    def publish(self, merge):
        with patch.dict(os.environ, self.environment(merge)):
            return run.publish(self.api, self.git, merge, lambda *args: github.evidence(*args, os.environ))

    def refuse(self, merge, reason):
        with self.assertRaisesRegex((Invalid, Denied), reason):
            self.publish(merge)
        self.assertEqual([row["draft"] for row in self.api.releases.values()], [True] * len(self.api.releases))
        self.assertNotIn("PATCH", [method for method, _ in self.api.writes])

    def draft_row(self):
        row, = self.api.releases.values()
        return row


class PublishTest(FlowCase):
    def test_approved_release_is_published_once_with_the_tag_on_the_source_commit(self):
        entry, _, merge = self.ready()
        row, verified = self.publish(merge)
        self.assertEqual(verified, VerifiedRelease(1499923936, row["id"], OWNER, Version.parse(VERSION), self.source))
        self.assertEqual(self.api.tags, {VERSION: ("commit", self.source)})
        self.assertNotEqual(self.source, merge)
        self.assertEqual([method for method, _ in self.api.writes], ["PATCH"])
        # The same run again changes nothing.
        self.assertEqual(self.publish(merge)[1], verified)
        self.assertEqual([method for method, _ in self.api.writes], ["PATCH"])
        self.assertTrue(row["prerelease"])

    def test_public_files_are_downloaded_and_checked_again(self):
        entry, files, merge = self.ready()
        self.publish(merge)
        seen = []
        folder = self.root.parent / "public"

        def check():
            with patch.dict(os.environ, self.environment(merge)):
                return run.check_public(self.api, self.git, merge, folder,
                                        lambda path, *options: seen.append((path.name, options)))
        self.assertEqual(check().commit, self.source)
        check()
        self.assertEqual(sorted({name for name, _ in seen}), sorted(files))
        self.assertEqual({options for _, options in seen},
                         {("--cert-identity", f"https://github.com/{records.REPOSITORY}/{records.PUBLISH}@refs/heads/main")})
        self.api.blobs[self.draft_row()["assets"][0]["id"]] += b"!"
        with self.assertRaisesRegex(Invalid, "not the file of the release record"):
            check()

    def test_release_that_is_not_immutable_fails_loudly(self):
        _, _, merge = self.ready()
        self.api.locks = False
        with self.assertRaisesRegex(Invalid, "IS PUBLIC, BUT GITHUB HAS NOT LOCKED IT(.|\n)*Do this now"):
            self.publish(merge)
        self.assertEqual([method for method, _ in self.api.writes], ["PATCH"])

    def test_late_lock_is_not_a_false_alarm(self):
        _, _, merge = self.ready()
        self.api.locks = False
        with patch.object(run.time, "sleep", side_effect=lambda _: self.draft_row().update(immutable=True)):
            self.assertEqual(self.publish(merge)[1].commit, self.source)

    # The release pull request

    def test_text_from_which_the_owner_decided(self):
        _, _, merge = self.ready()
        good = self.api.pulls[7]["body"]
        for body in (None, "", good.replace("Synthetic limits.", "No limits."), good + "More."):
            with self.subTest(body=body and body[-20:]):
                self.api.pulls[7]["body"] = body
                self.refuse(merge, "text or title of the release PR")
        self.api.pulls[7].update(body=good, title="Publish something else")
        self.refuse(merge, "text or title of the release PR")

    def test_extra_file_in_the_release_pull_request(self):
        entry, files, _ = self.prepare()
        run.make_draft(self.api, entry, files)
        self.refuse(self.approve(entry, {"README.md": "extra\n"}), "more than its one new record")

    def test_record_changed_after_approval(self):
        # Approved head and merge differ, although the merge has the right parents.
        entry, files, merge = self.ready()
        head = self.api.pulls[7]["head"]["sha"]
        changed = copy.deepcopy(entry)
        changed["notes"]["limits"] = ["Another text."]
        tree_parent = self.do("rev-parse", f"{merge}^1")
        self.do("reset", "--quiet", "--hard", tree_parent)
        self.commit({records.path_of(VERSION): records.encode(changed).decode()})
        tree = self.do("rev-parse", "HEAD^{tree}")
        merge = self.do("commit-tree", tree, "-p", tree_parent, "-p", head, "-m", "changed merge")
        self.do("reset", "--quiet", "--hard", merge)
        self.api.pulls[7]["merge_commit_sha"] = merge
        self.draft_row()["body"] = records.release_notes(changed)
        self.api.pulls[7]["body"] = records.pull_request(changed)
        self.refuse(merge, "merged record is not the approved one")

    def test_commit_pushed_after_the_approval(self):
        _, _, merge = self.ready()
        self.api.reviews[7][0]["commit_id"] = self.source
        self.refuse(merge, "not for the final head")

    def test_approval_before_the_last_push(self):
        _, _, merge = self.ready()
        rows = self.api.activity["refs/heads/release-7"]
        rows.insert(0, {**rows[0], "activity_type": "force_push", "timestamp": "2026-12-24T11:25:00Z"})
        self.refuse(merge, "before the last push")

    def test_approval_withdrawn(self):
        for state, reason in (("DISMISSED", "no approval by the owner"), ("CHANGES_REQUESTED", "requested changes")):
            with self.subTest(state=state):
                if not self.api.releases:
                    _, _, merge = self.ready()
                self.api.reviews[7][0]["state"] = state
                self.refuse(merge, reason)

    def test_approval_by_someone_else_or_by_the_merger(self):
        _, _, merge = self.ready()
        self.api.pulls[7]["merged_by"] = {"id": OWNER}
        self.refuse(merge, "independent of author, merger")
        self.api.pulls[7]["merged_by"] = {"id": AGENT}
        self.api.reviews[7][0]["user"] = {"id": 99}
        self.refuse(merge, "no approval by the owner")
        self.api.reviews[7] = []
        self.refuse(merge, "no approval by the owner")

    def test_pushes_that_do_not_fit_on_one_page(self):
        _, _, merge = self.ready()
        self.api.activity["refs/heads/release-7"] *= github.PAGE
        self.refuse(merge, "too many pushes")

    # The source commit

    def test_main_moves_on_between_preparation_and_publication(self):
        _, _, merge = self.ready()
        self.commit({"even-later.txt": "x\n"})
        self.assertEqual(self.publish(merge)[1].commit, self.source)

    def test_source_commit_that_is_not_on_main(self):
        self.do("checkout", "--quiet", "-b", "side")
        self.source = self.commit({"side.txt": "x\n"})
        self.do("checkout", "--quiet", "main")
        self.api.green(self.source)
        with self.assertRaisesRegex(Invalid, "source commit is not on main"):
            self.prepare()

    def test_failed_or_unfinished_checks_of_the_source_commit(self):
        _, _, merge = self.ready()
        job = next(iter(self.api.jobs.values()))[0]
        for change in ({"conclusion": "failure"}, {"status": "in_progress", "conclusion": None}):
            with self.subTest(change=change), patch.dict(job, change):
                self.refuse(merge, "green checks")
        self.api.green(self.source)
        self.refuse(merge, "exactly one validation run")

    def test_validation_run_from_another_event_branch_or_commit(self):
        _, _, merge = self.ready()
        for change in ({"event": "workflow_dispatch"}, {"head_branch": "other"}, {"head_sha": merge}):
            def answer(path, key=None, change=change, pages=self.api.pages):
                rows = pages(path, key)
                return [{**row, **change} for row in rows] if key == "workflow_runs" else rows
            with self.subTest(change=change), patch.object(self.api, "pages", answer):
                self.refuse(merge, "exactly one validation run")

    def test_pull_request_with_another_merge_commit(self):
        _, _, merge = self.ready()
        pages = self.api.pages

        def answer(path, key=None):
            rows = pages(path, key)
            return [{**row, "merge_commit_sha": self.source} for row in rows] if path.endswith("/pulls") else rows
        with patch.object(self.api, "pages", answer):
            self.refuse(merge, "exactly one pull request")

    def test_only_pushes_before_the_merge_count(self):
        _, _, merge = self.ready()
        rows = self.api.activity["refs/heads/release-7"]
        rows[:0] = [{**rows[0], "activity_type": "branch_deletion", "after": "0" * 64, "timestamp": "2026-12-24T11:25:00Z"},
                    {**rows[0], "activity_type": "force_push", "after": self.source, "timestamp": "2026-12-24T11:40:00Z"}]
        self.assertEqual(self.publish(merge)[1].commit, self.source)

    def test_changed_workflow_files_on_main(self):
        _, _, merge = self.ready()
        self.commit({SCAFFOLD: "on: pull_request\n"})
        self.refuse(merge, "workflow files on main changed")

    # The rules

    def test_missing_or_weaker_rules(self):
        _, _, merge = self.ready()
        good, bypass = copy.deepcopy(self.api.rulesets), dict(self.api.bypass)

        def rule(number, kind):
            return next(row for row in self.api.rulesets[number]["rules"] if row["type"] == kind)

        def drop(number, kind):
            self.api.rulesets[number]["rules"].remove(rule(number, kind))
        cases = {
            "main bypass": lambda: self.api.bypass.update({1: 1}), "tag bypass": lambda: self.api.bypass.update({2: 1}),
            "no main rules": lambda: self.api.rulesets.pop(1), "no tag rules": lambda: self.api.rulesets.pop(2),
            "only watching": lambda: self.api.rulesets[1].update(enforcement="evaluate"),
            "main excluded": lambda: self.api.rulesets[1]["conditions"]["ref_name"].update(exclude=["refs/heads/main"]),
            "other tags": lambda: self.api.rulesets[2]["conditions"]["ref_name"].update(include=["refs/tags/v*"]),
            "no pull request": lambda: drop(1, "pull_request"), "force push": lambda: drop(1, "non_fast_forward"),
            "delete main": lambda: drop(1, "deletion"), "move tag": lambda: drop(2, "update"),
            "delete tag": lambda: drop(2, "deletion"),
            "no code owner": lambda: rule(1, "pull_request")["parameters"].update(require_code_owner_review=False),
            "stale": lambda: rule(1, "pull_request")["parameters"].update(dismiss_stale_reviews_on_push=False),
            "checks": lambda: rule(1, "required_status_checks")["parameters"]["required_status_checks"].pop()}
        for name, change in cases.items():
            with self.subTest(name=name):
                self.api.rulesets, self.api.bypass = copy.deepcopy(good), dict(bypass)
                change()
                self.refuse(merge, "protection is insufficient")
        self.api.rulesets, self.api.bypass = good, bypass
        self.publish(merge)

    def test_workflow_that_does_not_run_from_main(self):
        _, _, merge = self.ready()
        for change in ({"GITHUB_WORKFLOW_SHA": self.source}, {"GITHUB_REPOSITORY_ID": "1"},
                       {"GITHUB_WORKFLOW_REF": f"{records.REPOSITORY}/{records.PUBLISH}@refs/heads/other"},
                       {"GITHUB_WORKFLOW_REF": f"{records.REPOSITORY}/{records.PREPARE}@refs/heads/main"}):
            with self.subTest(change=change), patch.dict(os.environ, {**self.environment(merge), **change}), \
                    self.assertRaisesRegex(Denied, "untrusted workflow"):
                run.publish(self.api, self.git, merge, lambda *args: github.evidence(*args, os.environ))

    # The draft

    def test_no_draft(self):
        _, _, merge = self.ready()
        self.api.releases.clear()
        self.refuse(merge, "no draft")

    def test_draft_file_that_differs_from_the_record(self):
        _, _, merge = self.ready()
        asset = self.draft_row()["assets"][0]
        for change in ({"digest": "sha256:" + "0" * 64}, {"digest": None}, {"size": 1}, {"state": "open"}):
            with self.subTest(change=change), patch.dict(asset, change):
                self.refuse(merge, "changed on GitHub")
        with patch.dict(asset, label="Another name"):
            self.refuse(merge, "GitHub shows another name for it")
        # GitHub's own checksum is not believed alone.
        self.api.blobs[asset["id"]] += b"!"
        self.refuse(merge, "not the file of the release record")

    def test_missing_or_extra_draft_file(self):
        _, _, merge = self.ready()
        row = self.draft_row()
        kept = row["assets"].pop()
        self.refuse(merge, "exactly the files")
        row["assets"].append(kept)
        self.api.add_file(row["id"], "extra.txt", b"x")
        self.refuse(merge, "exactly the files")

    def test_changed_draft_text_version_or_commit(self):
        _, _, merge = self.ready()
        for key, value in (("body", "x"), ("name", "x"), ("prerelease", False), ("target_commitish", merge)):
            with self.subTest(key=key), patch.dict(self.draft_row(), {key: value}):
                self.refuse(merge, f"differs from the record in: {key}")

    def test_draft_text_changed_while_the_approval_is_checked(self):
        _, _, merge = self.ready()

        def rewrite(*args):
            result = github.evidence(*args, os.environ)
            self.draft_row()["body"] = "x"
            return result
        with patch.dict(os.environ, self.environment(merge)), self.assertRaisesRegex(Invalid, "differs from the record"):
            run.publish(self.api, self.git, merge, rewrite)
        self.assertEqual(self.api.writes, [])

    def test_public_text_and_files_are_compared_after_publication(self):
        _, _, merge = self.ready()
        self.publish(merge)
        row = self.draft_row()
        for target, change, reason in ((row, {"body": "x"}, "differs from the record in: body"),
                                       (row["assets"][0], {"digest": "sha256:" + "0" * 64}, "changed on GitHub")):
            with self.subTest(reason=reason), patch.dict(target, change), self.assertRaisesRegex(Invalid, reason):
                self.publish(merge)

    def test_draft_changed_while_the_approval_is_checked(self):
        _, _, merge = self.ready()

        def replace_file(*args):
            result = github.evidence(*args, os.environ)
            self.draft_row()["assets"][0]["id"] = 9999
            return result
        with patch.dict(os.environ, self.environment(merge)), self.assertRaisesRegex(Invalid, "file was replaced"):
            run.publish(self.api, self.git, merge, replace_file)
        self.assertEqual(self.api.writes, [])

    def test_two_releases_with_the_same_version(self):
        _, _, merge = self.ready()
        self.api.releases[999] = {**self.draft_row(), "id": 999}
        self.refuse(merge, "several releases")

    def test_tag_that_already_exists_for_another_commit(self):
        _, _, merge = self.ready()
        self.api.tags[VERSION] = ("commit", merge)
        self.refuse(merge, "tag already exists")

    def test_lost_answer_after_publication(self):
        _, _, merge = self.ready()

        def lose(_):
            raise Invalid("no answer to PATCH")
        self.api.after_send = lose
        with self.assertRaisesRegex(Invalid, "no answer"):
            self.publish(merge)
        self.api.after_send = None
        self.assertEqual(self.publish(merge)[1].commit, self.source)
        self.assertEqual([method for method, _ in self.api.writes], ["PATCH"])

    def test_network_control_and_installer_are_read_from_the_archives(self):
        for options, reason in (({"network_control": False}, "does not offer network control"),
                                ({"installer": None}, "there is no installer")):
            with self.subTest(options=options):
                with self.assertRaisesRegex(Invalid, reason):
                    self.prepare(**options)
                # Even if such files reached a draft with a matching record:
                entry, _, _ = self.prepare()
                files = built(VERSION, self.source, **options)
                files[records.SUMS] = records.sums(files)
                entry["files"] = {name: {"sha256": records.sha256(data), "size": len(data)}
                                  for name, data in files.items()}
                with self.assertRaisesRegex(Invalid, reason):
                    run.check_bytes(entry, files)


    def test_minimums_of_the_record_are_those_of_the_source_commit(self):
        entry, files, _ = self.prepare()
        entry["hosted_tests"]["integration_with_player"]["runs"][HA[0]]["minimum"] = 1
        run.make_draft(self.api, entry, files)
        self.refuse(self.approve(entry), "other test runs or minimums")

    # Answers that do not have the documented form

    def test_unexpected_pull_requests_and_merges(self):
        _, _, merge = self.ready()
        for rows in ({}, {7: self.api.pulls[7], 8: self.api.pulls[7]}):
            with patch.object(self.api, "pulls", rows):
                self.refuse(merge, "exactly one pull request")
        self.refuse(self.commit({"x": "y"}), "not merged with a merge commit")
        self.do("checkout", "--quiet", "-b", "none")
        self.commit({"z": "z"})
        self.do("checkout", "--quiet", "main")
        self.do("merge", "--quiet", "--no-ff", "-m", "other", "none")
        self.refuse(self.do("rev-parse", "HEAD"), "does not add exactly one release record")

    def test_unexpected_repository_tag_or_job(self):
        _, _, merge = self.ready()
        with patch.dict(self.api.repo, default_branch="other"):
            self.refuse(merge, "main is not the default branch")
        with patch.object(self.api, "answer", lambda *args: {"ref": "refs/tags/other"}), \
                self.assertRaisesRegex(Invalid, "another tag"):
            github.tag_target(self.api, VERSION)
        with patch.object(self.api, "pages", lambda path, key=None: [] if key == "check_runs" else
                          GitHub.pages(self.api, path, key)):
            self.refuse(merge, "no check result")
        with patch.dict(self.api.repo, id=1), self.assertRaisesRegex(Invalid, "unexpected repository"):
            self.prepare()

    def test_draft_replaced_as_a_whole(self):
        _, _, merge = self.ready()

        def replace_draft(*args):
            result = github.evidence(*args, os.environ)
            row = self.draft_row()
            self.api.releases = {900: {**row, "id": 900}}
            return result
        with patch.dict(os.environ, self.environment(merge)), self.assertRaisesRegex(Invalid, "draft was replaced"):
            run.publish(self.api, self.git, merge, replace_draft)
        self.assertEqual(self.api.writes, [])

    def test_public_release_that_cannot_be_read_back(self):
        entry, _, merge = self.ready()
        with self.assertRaisesRegex(Invalid, "does not show the release as public"):
            run.confirm(self.api, entry, None)
        self.publish(merge)
        self.api.tags.clear()
        with self.assertRaisesRegex(Invalid, "public release has no tag"):
            run.publication(self.api, self.draft_row())
        with self.assertRaisesRegex(Invalid, "no direct tag"):
            github.published(self.api, self.git, self.source)
        self.api.tags[VERSION] = ("tag", self.source)
        with self.assertRaisesRegex(Invalid, "no direct tag"):
            github.published(self.api, self.git, self.source)


class LaterReleaseTest(FlowCase):
    def setUp(self):
        super().setUp()
        self.first, self.first_files, merge = self.ready()
        self.publish(merge)
        self.old = self.source
        self.source = self.commit({"release/notes.json": json.dumps(notes("2026.12.24.1"))})
        self.api.green(self.source)

    def test_unchanged_protocol(self):
        entry, _, _ = self.prepare("2026.12.24.1")
        self.assertIn(f"Unchanged since {VERSION}.", records.release_notes(entry))
        self.assertTrue(records.release_notes(entry).startswith(
            "**Update the player on the music computer first, then the integration in Home Assistant. "
            "Install the same version of both.** Other combinations are not tested.\n\nThis is version"))

    def test_changed_protocol(self):
        self.source = self.commit({
            WS: (ROOT / WS).read_text().replace("cassist.app.v1", "cassist.app.v2"),
            CLIENT: (ROOT / CLIENT).read_text().replace("cassist.app.v1", "cassist.app.v2")})
        self.api.green(self.source)
        entry, _, _ = self.prepare("2026.12.24.1")
        self.assertIn(f"**Changed since {VERSION}.**", records.release_notes(entry))

    def test_released_target_cannot_be_left_out(self):
        state = run.source_state(self.api, self.git, Version.parse("2026.12.24.1"), self.source, run.Blockers(False))
        self.assertEqual(set(state["targets"]), gate.ALWAYS)
        path = self.root / "release/inventory/targets.json"
        inventory = json.loads(path.read_text())
        inventory["targets"]["engine-linux-arm64"]["status"] = "planned"
        self.source = self.commit({"release/inventory/targets.json": json.dumps(inventory)})
        self.api.green(self.source)
        with self.assertRaisesRegex(Invalid, "engine-linux-arm64.*released before"):
            self.prepare("2026.12.24.1")

    def test_reused_and_older_versions(self):
        self.commit({})
        with self.assertRaisesRegex(Invalid, "already has a release record"):
            self.prepare(VERSION)
        with self.assertRaisesRegex(Invalid, "public release is newer"):
            self.prepare("2026.12.23.1")

    def test_commit_older_than_the_previous_release(self):
        second = self.source
        self.source = self.commit({"release/notes.json": json.dumps(notes("2026.12.24.2"))})
        self.api.green(self.source)
        self.do("checkout", "--quiet", "main")
        entry, files, _ = self.prepare("2026.12.24.2")
        run.make_draft(self.api, entry, files)
        self.publish(self.approve(entry, number=9))
        self.source = second
        with self.assertRaisesRegex(Invalid, "does not contain an earlier release"):
            self.prepare("2026.12.24.3")

    def test_old_record_is_read_by_what_is_needed_from_it(self):
        # Later releases may know other checks, test jobs or fields. Old notes and names may be corrected.
        path = records.path_of(VERSION)
        old = json.loads((self.root / path).read_text())
        old.update(checks=["renamed"], hosted_tests={}, notes={}, extra=1)
        self.commit({path: json.dumps(old)})
        self.draft_row().update(body="Corrected.", name="Corrected")
        entry, _, _ = self.prepare("2026.12.24.1")
        self.assertEqual(entry["previous"]["version"], VERSION)
        del old["targets"]
        self.commit({path: json.dumps(old)})
        with self.assertRaisesRegex(Invalid, "earlier release record: missing targets"):
            self.prepare("2026.12.24.1")

    def test_public_release_on_another_commit_than_its_record(self):
        with patch.dict(self.api.tags, {VERSION: ("commit", self.source)}), \
                self.assertRaisesRegex(Invalid, "no matching record on main"):
            self.prepare("2026.12.24.1")

    def test_the_list_of_public_engines_has_no_gap(self):
        """The build reads the records of its own commit, so each public release must be in it."""
        path = records.path_of(VERSION)
        good = (self.root / path).read_text()
        for change in (None, {"engines": {**self.first["engines"], "engine-linux-arm64": "0" * 64}},
                       {"formats": {**FORMATS, "web": 2}}):
            if change is None:
                (self.root / path).unlink()
            self.source = self.commit({} if change is None else {path: json.dumps({**json.loads(good), **change})})
            self.commit({path: good})
            self.api.green(self.source)
            with self.subTest(change=change), self.assertRaisesRegex(Invalid, "list of public engines would be wrong"):
                self.prepare("2026.12.24.1")

    def test_the_recorded_engine_is_the_one_in_the_archive(self):
        """At home a kept engine is known by this checksum alone."""
        run.check_bytes(self.first, self.first_files)
        wrong = {**self.first, "engines": {**self.first["engines"], "engine-linux-arm64": "0" * 64}}
        with self.assertRaisesRegex(Invalid, "an engine is not the one of the release record"):
            run.check_bytes(wrong, self.first_files)

    def test_a_store_never_disappears_or_goes_back(self):
        for change, reason in (({records.STORES["web"]: store(2)}, None), ({records.STORES["pairings"]: store(2)}, "pairings went back"),
                               ({records.STORES["router"]: "const VERSION: u64 = 1;\n" * 2}, "cannot read the format of the store router")):
            self.source = self.commit(change)
            self.api.green(self.source)
            with self.subTest(change=change):
                if reason is None:
                    self.assertEqual(self.prepare("2026.12.24.1")[0]["formats"], {**FORMATS, "web": 2})
                else:
                    with self.assertRaisesRegex(Invalid, reason):
                        self.prepare("2026.12.24.1")
        self.do("rm", "--quiet", records.STORES["router"])
        self.source = self.commit({records.STORES["pairings"]: store(3)})
        self.api.green(self.source)
        with self.assertRaisesRegex(Invalid, "source of the store router is not where"):
            self.prepare("2026.12.24.1")

    def test_never_below_only_rises_and_names_a_public_release(self):
        def prepare(lowest):
            self.source = self.commit({"release/notes.json": json.dumps(notes("2026.12.24.1", lowest, "Repairs a hole."))})
            self.api.green(self.source)
            return self.prepare("2026.12.24.1")[0]
        for lowest in ("2026.12.23.1", "2026.12.24.1-preview.9"):
            with self.subTest(lowest=lowest), self.assertRaisesRegex(Invalid, "no public release has this version"):
                prepare(lowest)
        for text in (records.release_notes(prepare(VERSION)), records.pull_request(prepare(VERSION))):
            self.assertIn(f"goes back by itself to the version that worked before, if it could keep a copy of it, but never below {VERSION}: Repairs a hole.", text)
        raised = prepare("2026.12.24.1")
        for text in (records.release_notes(raised), records.pull_request(raised)):
            self.assertIn(f"**An update from {VERSION} or an older version cannot go back by itself.**", text)
        first = Version.parse(VERSION)
        with self.assertRaisesRegex(Invalid, "lower than in an earlier release"):
            records.check_never_below(Version.parse("2026.12.24.2"), VERSION, {
                first: self.first, Version.parse("2026.12.24.1"): raised})
        with self.assertRaisesRegex(Invalid, "no public release has this version"):  # Read again before publication.
            run.check_past(self.api, self.git, {**raised, "never_below": "2026.12.23.1"})

    def second(self, number=9):
        """A second public release, which raises the limit to itself."""
        self.source = self.commit({"release/notes.json": json.dumps(notes("2026.12.24.1", "2026.12.24.1"))})
        self.api.green(self.source)
        entry, files, _ = self.prepare("2026.12.24.1")
        run.make_draft(self.api, entry, files)
        self.publish(self.approve(entry, number=number))
        return entry

    def test_a_deleted_release_holds_its_limit(self):
        self.second()
        self.source = self.commit({"release/notes.json": json.dumps(notes("2026.12.24.2", VERSION))})
        self.api.green(self.source)
        with self.assertRaisesRegex(Invalid, "lower than in an earlier release"):
            self.prepare("2026.12.24.2")
        gone = next(number for number, row in self.api.releases.items() if row["tag_name"] == "2026.12.24.1")
        del self.api.releases[gone], self.api.tags["2026.12.24.1"]
        with self.assertRaisesRegex(Invalid, "lower than in the record of 2026.12.24.1"):
            self.prepare("2026.12.24.2")

    def test_two_releases_never_have_the_same_engine(self):
        """A checksum that stands twice on the list takes the way back from everybody."""
        with self.assertRaisesRegex(Invalid, "two releases have the same engine"):
            self.prepare("2026.12.24.1", body=f"synthetic {self.old}")
        gone = next(iter(self.api.releases))  # Also if the older one was deleted.
        del self.api.releases[gone], self.api.tags[VERSION]
        self.source = self.commit({"release/notes.json": json.dumps(notes("2026.12.24.1", "2026.12.24.1"))})
        self.api.green(self.source)
        with self.assertRaisesRegex(Invalid, "two releases have the same engine"):
            self.prepare("2026.12.24.1", body=f"synthetic {self.old}")
        self.prepare("2026.12.24.1")

    def test_a_record_that_was_corrected_after_the_preparation(self):
        entry, _, _ = self.prepare("2026.12.24.1")
        run.check_past(self.api, self.git, entry)
        path = records.path_of(VERSION)
        self.commit({path: json.dumps({**self.first, "formats": {**FORMATS, "web": 2}})})
        self.git.fetch_main()
        with self.assertRaisesRegex(Invalid, "another release came between|list of public engines would be wrong"):
            run.check_past(self.api, self.git, entry)
        self.commit({path: json.dumps({**self.first, "engines": {**self.first["engines"], "engine-linux-arm64": "0" * 64}})})
        self.git.fetch_main()
        with self.assertRaisesRegex(Invalid, "list of public engines would be wrong"):
            run.check_past(self.api, self.git, entry)

    def test_earlier_records_are_checked_before_root_reads_the_list(self):
        path, good = records.path_of(VERSION), self.first
        line = "0" * 64 + "\n" + "1" * 64
        for change, reason in (({"engines": {**good["engines"], "engine-linux-arm64": line}}, "invalid checksum"),
                               ({"engines": {}}, "earlier engines: missing"), ({"formats": {"a b": 1}}, "invalid names of stores"),
                               ({"version": "2026.12.23.1"}, "no matching record on main")):
            self.source = self.commit({path: json.dumps({**good, **change})})
            self.api.green(self.source)
            with self.subTest(change=change), self.assertRaisesRegex(Invalid, reason):
                self.prepare("2026.12.24.1")

    def test_a_bad_record_is_named_also_if_it_was_never_published(self):
        path = "release/releases/2026.12.23.1.json"
        for change, reason in (({"never_below": "x"}, "invalid version"), ({"version": 1}, "invalid version"),
                               ({"engines": {}}, "earlier engines: missing")):
            self.source = self.commit({path: json.dumps({**self.first, "version": "2026.12.23.1", **change})})
            self.api.green(self.source)
            with self.subTest(change=change), self.assertRaisesRegex(Invalid, f"^{re.escape(path)}: .*{reason}"):
                self.prepare("2026.12.24.1")

    def test_a_rehearsal_names_a_bad_record_beside_its_other_reasons(self):
        path = "release/releases/2026.12.23.1.json"
        self.source = self.commit({path: json.dumps({**self.first, "version": "2026.12.23.1", "engines": {}}),
                                   "release/notes.json": "{}"})
        self.api.green(self.source)
        _, _, blockers = self.prepare("2026.12.24.1", rehearsal=True)
        self.assertRegex(run.rehearsal_text(blockers), f"(?s){re.escape(path)}: earlier engines: missing")
        self.assertRegex(run.rehearsal_text(blockers), "release notes: missing")

    def test_target_of_an_earlier_release_is_missing_at_publication(self):
        entry, _, _ = self.prepare("2026.12.24.1")
        run.check_past(self.api, self.git, entry)
        with self.assertRaisesRegex(Invalid, "target of an earlier release is missing"):
            run.check_past(self.api, self.git, {**entry, "targets": sorted(gate.ALWAYS - {"release-assets"})})

    def test_pairing_format(self):
        entry, _, _ = self.prepare("2026.12.24.1")
        self.assertEqual((self.first["pairing_format"], entry["pairing_format"]), (1, 1))
        for text in (records.release_notes(entry), records.pull_request(entry)):
            self.assertIn("Going back to the previous integration keeps the pairing.", text)
        for text in (records.release_notes(self.first), records.pull_request(self.first)):
            self.assertNotIn("previous integration no longer", text)
            self.assertNotIn("Going back", text)
        self.source = self.commit({STORAGE: "_VERSION = 2\n"})
        self.api.green(self.source)
        entry, _, _ = self.prepare("2026.12.24.1")
        for text in (records.release_notes(entry), records.pull_request(entry)):
            self.assertIn("After this update, the previous integration no longer loads. Update again, or restore a backup "
                          "from before the update.", text)

    def test_release_published_by_hand_stops_later_ones(self):
        row = {**self.draft_row(), "id": 500, "tag_name": "2026.12.24.1-preview.2"}
        self.api.releases[500] = row
        self.api.tags[row["tag_name"]] = ("commit", self.old)
        with self.assertRaisesRegex(Invalid, "no matching record on main"):
            self.prepare("2026.12.24.1")
        row["tag_name"] = "v1"
        with self.assertRaisesRegex(Invalid, "unknown kind of version"):
            self.prepare("2026.12.24.1")


class ApprovedOnlyTest(FlowCase):
    """The first record was approved and merged, but never became public."""

    def setUp(self):
        super().setUp()
        self.first, self.files, self.merge = self.ready()
        self.api.releases.clear()  # Someone gave it up and deleted the draft.
        self.source = self.commit({"release/notes.json": json.dumps(notes("2026.12.24.1", "2026.12.24.1"))})
        self.api.green(self.source)

    def test_it_does_not_stop_later_ones_but_its_version_is_used(self):
        with self.assertRaisesRegex(Invalid, "already has a release record"):
            self.prepare(VERSION)
        entry, files, _ = self.prepare("2026.12.24.1")
        self.assertIsNone(entry["previous"])
        run.make_draft(self.api, entry, files)
        self.assertEqual(self.publish(self.approve(entry, number=9))[1].commit, self.source)

    def test_it_can_still_be_published_itself(self):
        run.make_draft(self.api, self.first, self.files)
        self.assertEqual(self.publish(self.merge)[1].commit, self.first["commit"])

    def test_two_records_prepared_before_either_was_public(self):
        second, second_files, _ = self.prepare("2026.12.24.1")  # Says "first release".
        self.source = self.commit({"release/notes.json": json.dumps(notes("2026.12.24.2", "2026.12.24.2"))})
        self.api.green(self.source)
        third, third_files, _ = self.prepare("2026.12.24.2")  # Says so too.
        run.make_draft(self.api, second, second_files)
        self.publish(self.approve(second, number=9))
        run.make_draft(self.api, third, third_files)
        merge = self.approve(third, number=10)
        with self.assertRaisesRegex(Invalid, "another release came between"):
            self.publish(merge)
        self.assertEqual([row["draft"] for row in self.api.releases.values()], [False, True])


class HostedTestsTest(FlowCase):
    """Three test jobs must have run on the released commit. "Did not run" counts as failed."""

    def refuse_each(self, reason, change):
        for name, title in records.HOSTED.items():
            jobs = hosted(self.source)
            change(jobs, name)
            with self.subTest(name=name, reason=reason):
                with self.assertRaisesRegex(Invalid, f"{title}: {reason}"):
                    self.prepare(jobs=jobs)
                _, _, blockers = self.prepare(jobs=jobs, rehearsal=True)
                self.assertRegex(run.rehearsal_text(blockers), f"could not be published(.|\\n)*{title}: {reason}")
        self.assertEqual(self.api.writes, [])

    def refuse_run(self, reason, kind, value):
        """Change one output of one run. The others stay good, and must not hide it."""
        for job, runs in EXPECTED.items():
            for suffix, row in runs.items():
                jobs = hosted(self.source)
                if value is None:
                    del jobs[job]["outputs"][f"tests_{kind}{suffix}"]
                else:
                    jobs[job]["outputs"][f"tests_{kind}{suffix}"] = value
                with self.subTest(job=job, suffix=suffix, kind=kind, value=value), \
                        self.assertRaisesRegex(Invalid, f"{records.HOSTED[job]}, {row['name']}: {reason}"):
                    self.prepare(jobs=jobs)

    def expect(self, jobs):
        self.source = self.commit({records.EXPECTED_TESTS: expected_file(jobs)})
        self.api.green(self.source)

    def test_every_result_reaches_the_record_and_the_owner(self):
        jobs = hosted(self.source)
        jobs["integration_with_player"]["outputs"]["tests_run_2026_12_2"] = "13"
        entry, _, _ = self.prepare(jobs=jobs)
        text = records.pull_request(entry)
        for title, ran in (("End to end with the installed player, Debian 13", 12),
                           ("Home Assistant integration against the real player, Home Assistant 2026.10.4", 12),
                           ("Home Assistant integration against the real player, Home Assistant 2026.12.2", 13)):
            self.assertIn(f"- {title}: {ran} tests ran on this exact commit and passed, 0 were skipped. "
                          "At least 10 had to run.\n", text)
        self.assertEqual({job: result["commit"] for job, result in entry["hosted_tests"].items()},
                         dict.fromkeys(records.HOSTED, self.source))

    def test_missing_job(self):
        self.refuse_each("did not run", lambda jobs, name: jobs.pop(name))

    def test_skipped_job(self):
        self.refuse_each("failed, was cancelled or was skipped", lambda jobs, name: jobs[name].update(result="skipped"))

    def test_cancelled_job(self):
        self.refuse_each("failed, was cancelled or was skipped", lambda jobs, name: jobs[name].update(result="cancelled"))

    def test_failed_job(self):
        self.refuse_each("failed, was cancelled or was skipped", lambda jobs, name: jobs[name].update(result="failure"))

    def test_failed_job_with_good_numbers(self):
        # A red test can still leave outputs that look complete.
        def fail(jobs, name):
            for key in jobs[name]["outputs"]:
                if key.startswith("tests_run"):
                    jobs[name]["outputs"][key] = "10"
            self.assertEqual(jobs[name]["outputs"]["commit"], self.source)
            records.hosted_result(name, jobs[name], EXPECTED[name], self.source)  # Good, but for the result.
            jobs[name]["result"] = "failure"
        self.refuse_each("failed, was cancelled or was skipped", fail)

    def test_job_without_outputs(self):
        self.refuse_each("gave no result", lambda jobs, name: jobs[name].pop("outputs"))

    def test_job_on_another_commit(self):
        for commit in ("1" * 64, "", self.source[:12], None):
            for job, runs in EXPECTED.items():
                answer = hosted(commit)[job]
                with self.assertRaisesRegex(Invalid, "ran on another commit"):
                    records.hosted_result(job, answer, runs, self.source)
            self.refuse_each("ran on another commit", lambda jobs, name, commit=commit:
                             jobs[name]["outputs"].update(commit=commit))

    def test_one_missing_run_is_not_hidden_by_the_other(self):
        jobs = hosted(self.source)
        for kind in ("run", "skipped"):
            del jobs["integration_with_player"]["outputs"][f"tests_{kind}_2026_10_4"]
        with self.assertRaisesRegex(Invalid, "Home Assistant 2026.10.4: tests_run is missing"):
            self.prepare(jobs=jobs)
        self.refuse_run("tests_run is missing", "run", None)
        self.refuse_run("tests_skipped is missing", "skipped", None)

    def test_too_few_tests(self):
        self.refuse_run("only 9 of at least 10 tests ran", "run", "9")
        self.refuse_run("only 0 of at least 10 tests ran", "run", "0")

    def test_uncountable_tests(self):
        for value in ("", "many", "-1", "12.0", "1e3", " 12", "\u0661\u0662", 12):
            self.refuse_run("tests_run is missing or not a number", "run", value)
            self.refuse_run("tests_skipped is missing or not a number", "skipped", value)

    def test_skipped_tests(self):
        self.refuse_run("1 tests were skipped", "skipped", "1")

    def test_run_that_nobody_expects(self):
        self.refuse_each("reports a run without a minimum: tests_run_2027_1_0", lambda jobs, name:
                         jobs[name]["outputs"].update(tests_run_2027_1_0="12"))

    def test_unset_minimum_of_any_run(self):
        for job, runs in EXPECTED.items():
            for suffix, row in runs.items():
                changed = copy.deepcopy(EXPECTED)
                changed[job][suffix]["minimum"] = None
                self.expect(changed)
                reason = f"{records.HOSTED[job]}, {row['name']}: no minimum number of tests is confirmed"
                with self.subTest(job=job, suffix=suffix):
                    with self.assertRaisesRegex(Invalid, reason):
                        self.prepare()
                    with self.assertRaisesRegex(Invalid, reason):
                        records.hosted_result(job, hosted("a" * 64)[job], changed[job], "a" * 64)
                    _, _, blockers = self.prepare(rehearsal=True)
                    self.assertIn(reason, run.rehearsal_text(blockers))

    def test_unusable_list_of_expected_runs(self):
        good = EXPECTED["installed_player"]
        for runs, reason in (({}, "no usable list"), ([], "no usable list"), ({"-x": good[""]}, "no usable list"),
                             ({"": {"name": "x"}}, "missing minimum"), ({"": {"name": "a|b", "minimum": 1}}, "unusable name"),
                             ({"": {"name": "x", "minimum": 0}}, "invalid number"),
                             ({"": {"name": "x", "minimum": "10"}}, "invalid number"),
                             ({"": {"name": "x", "minimum": True}}, "invalid number")):
            with self.subTest(runs=runs), self.assertRaisesRegex(Invalid, reason):
                records.parse_expected_tests(expected_file({**EXPECTED, "installed_player": runs}).encode())
        for jobs in ({}, {"installed_player": good}, {**EXPECTED, "other": good}):
            with self.assertRaisesRegex(Invalid, "expected tests: (missing|unexpected)"):
                records.parse_expected_tests(expected_file(jobs).encode())
        self.source = self.commit({records.EXPECTED_TESTS: "{}"})
        self.api.green(self.source)
        with self.assertRaisesRegex(Invalid, "expected tests"):
            self.prepare()

    def test_this_repository_refuses_until_every_minimum_is_confirmed(self):
        jobs = records.parse_expected_tests((ROOT / records.EXPECTED_TESTS).read_bytes())
        self.assertLessEqual(set(HA), jobs["integration_with_player"].keys())
        unset = [f"{records.HOSTED[job]}, {row['name']}: no minimum" for job, runs in jobs.items()
                 for row in runs.values() if row["minimum"] is None]
        self.expect(jobs)
        _, _, blockers = self.prepare(rehearsal=True, jobs={"build": {"result": "success", "outputs": {}}})
        text = run.rehearsal_text(blockers)
        for reason in unset + [f"{title}: did not run" for title in records.HOSTED.values()]:
            self.assertIn(reason, text)
        with self.assertRaises(Invalid):
            self.prepare(jobs={"build": {"result": "success", "outputs": {}}})


class PrepareTest(FlowCase):
    def test_draft_can_be_completed_and_repeated(self):
        entry, files, _ = self.prepare()
        run.make_draft(self.api, entry, files)
        self.assertEqual(self.draft_row()["target_commitish"], self.source)
        self.api.writes.clear()
        run.make_draft(self.api, entry, files)
        self.assertEqual(self.api.writes, [])
        row = self.draft_row()
        row["assets"][0]["state"] = "open"
        del row["assets"][1]
        run.make_draft(self.api, entry, files)
        self.assertEqual(sorted(method for method, _ in self.api.writes), ["DELETE", "UPLOAD", "UPLOAD"])

    def test_record_that_does_not_read_back(self):
        with patch.object(records, "parse", side_effect=Invalid("does not read back")), \
                self.assertRaisesRegex(Invalid, "does not read back"):
            self.prepare()

    def test_draft_with_other_content_is_never_changed(self):
        entry, files, _ = self.prepare()
        run.make_draft(self.api, entry, files)
        row = self.draft_row()
        self.api.writes.clear()
        for target, change, reason in (
                (row["assets"][0], {"digest": "sha256:" + "0" * 64}, "other bytes"),
                (row["assets"][0], {"name": "other"}, "unexpected file"), (row, {"body": "x"}, "differs"),
                (row, {"draft": False}, "already public"), (row, {"tag_name": "2026.12.23.1"}, "another release")):
            with self.subTest(reason=reason), patch.dict(target, change), self.assertRaisesRegex(Invalid, reason):
                run.make_draft(self.api, entry, files)
        self.assertEqual(self.api.writes, [])

    def test_file_replaced_after_the_build(self):
        # A later job of the run can put another file under the same name.
        good = built(VERSION, self.source)
        for name, output in zip(sorted(good), ("sha256_linux_amd64", "sha256_linux_arm64", "sha256_home_assistant")):
            jobs = with_build(hosted(self.source), VERSION, good)
            other = built(VERSION, self.source, installer=b"another installer")
            if name == records.INTEGRATION:
                jobs["build"]["outputs"][output] = "0" * 64
            else:
                jobs["build"]["outputs"].update({key: records.sha256(other[file]) for key, file in zip(
                    ("sha256_linux_amd64", "sha256_linux_arm64"), sorted(good)) if key != output})
            with self.subTest(name=name), self.assertRaisesRegex(Invalid, "changed after the build"):
                self.prepare(jobs=jobs)
            for value in (None, "", "0" * 63):
                jobs = with_build(hosted(self.source), VERSION, good)
                jobs["build"]["outputs"][output] = value
                with self.subTest(name=name, value=value), \
                        self.assertRaisesRegex(Invalid, f"{name}: the build reported no usable checksum"):
                    self.prepare(jobs=jobs)
        with self.assertRaisesRegex(Invalid, "reported no checksums"):
            records.check_built(good, VERSION, None)

    def test_tag_that_exists_before_preparation(self):
        self.api.tags[VERSION] = ("commit", self.source)
        with self.assertRaisesRegex(Invalid, "already has a tag"):
            self.prepare()

    def test_workflow_files_changed_before_the_draft(self):
        self.commit({SCAFFOLD: "on: pull_request\n"})
        with self.assertRaisesRegex(Invalid, "workflow files on main changed"):
            self.prepare()

    def test_text_that_is_too_long(self):
        self.source = self.commit({"release/notes.json": json.dumps({**notes(), "tested": ["x" * 400] * 40})})
        self.api.green(self.source)
        with patch.object(records, "MAX_TEXT", 10_000), self.assertRaisesRegex(Invalid, "more than 10000"):
            self.prepare()

    def test_draft_needs_the_recorded_bytes(self):
        entry, files, _ = self.prepare()
        files[records.INTEGRATION] += b"!"
        with self.assertRaisesRegex(Invalid, "not the file of the release record"):
            run.make_draft(self.api, entry, files)
        self.assertEqual(self.api.releases, {})

    def test_rehearsal_reports_everything_that_forbids_publication(self):
        self.commit({"release/notes.json": "{}"})
        self.source = self.do("rev-parse", "HEAD")
        self.api.rulesets.clear()
        _, _, blockers = self.prepare(rehearsal=True, network_control=False, installer=None)
        text = run.rehearsal_text(blockers)
        for reason in ("could not be published", "exactly one validation run", "tag update or deletion protection",
                       "main review, check, or ref protection", "green checks", "does not offer network control",
                       "there is no installer", "release notes"):
            self.assertIn(reason, text)
        self.assertEqual(self.api.writes, [])
        self.api.green(self.source)
        with self.assertRaisesRegex(Invalid, "protection is insufficient"):
            self.prepare()

    def test_this_repository_has_its_targets_and_a_text(self):
        git = github.Git(ROOT)
        head = git.text("rev-parse", "HEAD")
        inventory, exists = gate.candidate(head, ROOT)
        self.assertEqual(gate.scope(gate.decode(inventory, "inventory")["targets"], frozenset(), exists), gate.ALWAYS)
        text = gate.decode(git.file(head, "release/notes.json"), "release notes")
        records.check_notes(text, Version.parse(text["version"]))

    def test_commands_only_run_on_main_of_this_repository(self):
        good = {"GITHUB_SHA": self.source, "GITHUB_REPOSITORY": records.REPOSITORY, "GITHUB_REF": "refs/heads/main",
                "REHEARSAL": "true", "VERSION": VERSION}
        for change in ({"GITHUB_REF": "refs/heads/other"}, {"GITHUB_REPOSITORY": "fork/cassist"}):
            for step in ("plan", "draft", "approved", "publish", "check"):
                error = io.StringIO()
                with self.subTest(change=change, step=step), patch.dict(os.environ, {**good, **change}, clear=True), \
                        redirect_stderr(error), redirect_stdout(io.StringIO()), self.assertRaises(SystemExit) as end:
                    run.main([step])
                self.assertEqual(end.exception.code, 1)
                self.assertIn("only on main", error.getvalue())

    def test_draft_that_disappears(self):
        entry, files, _ = self.prepare()
        found = iter([None, None])
        with patch.object(run, "find_release", lambda *args: next(found)), \
                self.assertRaisesRegex(Invalid, "draft disappeared"):
            run.make_draft(self.api, entry, files)

    def test_build_results_must_be_plain_files(self):
        folder = self.root.parent / "built"
        (folder / "a").mkdir(parents=True)
        for name in ("b", "a"):
            (folder / "a" / name).write_bytes(b"1234")
            if name == "b":
                with self.assertRaisesRegex(Invalid, "unexpected build result"):
                    run.read_files(folder)
                (folder / "a" / "b").unlink()
        self.assertEqual(run.read_files(folder), {"a": b"1234"})
        with patch.object(records, "MAX_FILE", 3), self.assertRaisesRegex(Invalid, "too large"):
            run.read_files(folder)
        (folder / "a" / "a").unlink()
        (folder / "a" / "a").symlink_to("/dev/null")
        with self.assertRaisesRegex(Invalid, "unexpected build result"):
            run.read_files(folder)

    def test_files_are_read_from_commits_and_must_be_regular(self):
        (self.root / "link").symlink_to("step.py")
        commit = self.commit({})
        for path in ("link", "missing", "release"):
            with self.subTest(path=path), self.assertRaisesRegex(Invalid, "not a regular file"):
                self.git.file(commit, path)
        with self.assertRaisesRegex(Invalid, "cannot compare"):
            self.git.contains(commit, "0" * 64)

    def test_waiting_for_checks_decides_nothing(self):
        self.api.runs[0]["status"] = "in_progress"
        with patch.object(run.time, "sleep") as sleep:
            run.wait_for_checks(self.api, self.source, tries=3)
            self.assertEqual(sleep.call_count, 3)
            self.api.runs[0]["status"] = "completed"
            run.wait_for_checks(self.api, self.source)
            self.assertEqual(sleep.call_count, 3)


class CommandTest(FlowCase):
    """The commands as the workflows call them, from the build result to the public check."""

    def call(self, step, commit, *options, code=0, **change):
        shown = io.StringIO()
        environment = {**self.environment(commit), "GITHUB_SHA": commit, "GITHUB_REPOSITORY": records.REPOSITORY,
                       "GITHUB_REF": "refs/heads/main", "GITHUB_RUN_ID": "77", "JOBS": json.dumps(with_build(hosted(commit), VERSION, built(VERSION, self.source))), "VERSION": VERSION, "REHEARSAL": "false", "SOURCE": commit,
                       "GITHUB_STEP_SUMMARY": str(self.root.parent / "summary.md"), **change}
        ended = 0
        self.outputs = self.root.parent / "outputs"
        environment.update(GITHUB_OUTPUT=str(self.outputs), RECORD_SHA256=change.get("RECORD_SHA256", self.output_value("record")))
        with patch.dict(os.environ, {**os.environ, **environment}), patch.object(run, "ROOT", self.root), \
                patch.object(run.github, "Api", lambda *args: self.api), \
                patch.object(run.subprocess, "run", self.program), redirect_stdout(shown), redirect_stderr(shown):
            try:
                run.main([step, *map(str, options)])
            except SystemExit as end:
                ended = end.code
        self.assertEqual(ended, code, shown.getvalue())
        return shown.getvalue()

    def output_value(self, name):
        text = self.outputs.read_text() if self.outputs.exists() else ""
        found = re.findall(rf"(?s){name}<<END_OF_VALUE\n(.*?)\nEND_OF_VALUE\n", text)
        return found[-1] if found else ""

    def program(self, command, **options):
        if command[0] != "gh":
            return REAL_RUN(command, **options)
        self.verified.append((Path(command[3]).name, command[command.index("--cert-identity") + 1]))
        return subprocess.CompletedProcess(command, self.attested, b"", b"")

    def setUp(self):
        super().setUp()
        self.verified, self.attested, self.outputs = [], 0, self.root.parent / "outputs"
        self.built, self.output = self.root.parent / "built", self.root.parent / "release"
        for name, data in built(VERSION, self.source).items():
            run.write_files(self.built / name, {name: data})

    def test_whole_release(self):
        self.assertIn("not of today", self.call("plan", self.source, code=1, VERSION="2020.01.01.1"))
        self.call("assemble", self.source, "--files", self.built, "--output", self.output)
        self.assertEqual({path.name for path in self.output.iterdir()},
                         {*records.file_names(VERSION, gate.ALWAYS).values(), run.RECORD, run.TEXT})
        self.assertIn("another commit", self.call("draft", "1" * 64, "--files", self.output, code=1))
        with patch.object(run.records, "check_files", lambda *args: ["there is no installer"]):
            self.assertIn("no installer", self.call("draft", self.source, "--files", self.output, code=1,
                                                    RECORD_SHA256=self.output_value("record")))
        # A workflow file that changed on main while the release was prepared.
        tip = self.do("rev-parse", "HEAD")
        self.commit({SCAFFOLD: "on: pull_request\n"})
        self.assertIn("workflow files on main changed", self.call(
            "draft", self.source, "--files", self.output, code=1, RECORD_SHA256=self.output_value("record")))
        self.do("reset", "--quiet", "--hard", tip)
        self.assertIn("record was replaced", self.call("draft", self.source, "--files", self.output, code=1,
                                                       RECORD_SHA256="0" * 64))
        self.assertEqual(self.api.writes, [])
        self.call("draft", self.source, "--files", self.output)
        self.assertIn(run.BY_WORKFLOW, (self.root.parent / "summary.md").read_text())
        entry = records.parse((self.output / run.RECORD).read_bytes())
        merge = self.approve(entry)
        self.assertEqual(self.api.pulls[7]["body"].replace("\r\n", "\n"), (self.output / run.TEXT).read_text())
        with patch.object(run, "read_expected_tests", lambda *args: {}):
            self.assertIn("other test runs or minimums", self.call("approved", merge, code=1))
        with patch.dict(self.api.pulls[7], body="Something else."):
            self.assertIn("text or title of the release PR", self.call("approved", merge, code=1))
        with patch.object(run.github, "past", lambda *args: ({**entry, "version": "x"}, frozenset())):
            self.assertIn("another release came between", self.call("approved", merge, code=1))
        # Nothing may be signed without the owner's approval.
        with patch.dict(self.api.reviews, {7: []}):
            self.assertIn("no approval by the owner", self.call("approved", merge, code=1))
        # A record that the preparing workflow did not sign is refused.
        self.attested = 1
        self.assertIn("no valid attestation", self.call("approved", merge, code=1))
        self.assertEqual(self.output_value("subjects"), "")
        self.attested = 0
        self.call("approved", merge)
        self.assertEqual(self.verified[-1], (run.RECORD, f"https://github.com/{records.REPOSITORY}/{records.PREPARE}@refs/heads/main"))
        self.assertEqual(self.output_value("subjects"),
                         "\n".join(f"{row['sha256']}  {name}" for name, row in sorted(entry["files"].items())))
        self.call("publish", merge)
        self.assertEqual(self.api.tags, {VERSION: ("commit", self.source)})
        self.attested = 1
        self.assertIn("no valid attestation", self.call("check", merge, "--output", self.root.parent / "p", code=1))
        self.attested = 0
        self.call("check", merge, "--output", self.root.parent / "p")

    def test_main_moved_on_before_the_run_started(self):
        later = self.commit({"later.txt": "x"})
        for step in ("plan", "assemble"):
            for rehearsal in ("true", "false"):
                for source in (self.source, later[:12], ""):
                    with self.subTest(step=step, rehearsal=rehearsal, source=source):
                        self.assertIn("main has moved on", self.call(step, later, "--files", self.built, "--output",
                                                                     self.output, code=1, SOURCE=source,
                                                                     REHEARSAL=rehearsal))
        self.assertFalse(self.output.exists())

    def test_rehearsal_writes_only_its_own_output(self):
        self.api.bypass[1] = 1
        shown = self.call("assemble", self.source, "--files", self.built, "--output", self.output, REHEARSAL="true")
        self.assertIn("Would forbid publication: main review", shown)
        self.assertIn("This version could not be published", (self.output / run.TEXT).read_text())
        self.assertEqual((self.api.writes, self.verified), ([], []))
        with patch.object(run, "STATE", "closed"):
            closed = self.root.parent / "closed"
            shown = self.call("assemble", self.source, "--files", self.built, "--output", closed, REHEARSAL="true")
            self.assertIn(f"Would forbid publication: {run.CLOSED}", shown)
            self.assertIn(run.CLOSED, (closed / run.TEXT).read_text())
            self.assertEqual((self.api.writes, self.verified), ([], []))
            self.assertEqual(self.output_value("record"), "")
        # Anything but an exact "false" is a rehearsal.
        self.assertIn("Would forbid", self.call("plan", self.source, REHEARSAL=""))


class FixtureTest(unittest.TestCase):
    def test_made_up_builds_do_not_depend_on_the_time(self):
        first = built(VERSION, "a" * 64)
        with patch("time.time", return_value=2_000_000_000), patch("time.localtime", return_value=(2033, 5, 18, 3, 33, 20)):
            self.assertEqual(built(VERSION, "a" * 64), first)


class ApiTest(unittest.TestCase):
    def test_lists_must_be_complete(self):
        class Short(github.Api):
            def get(self, path, *, missing=False):
                return {"total_count": 3, "rows": [1, 2]}

        class Endless(github.Api):
            def get(self, path, *, missing=False):
                return [0] * github.PAGE
        with self.assertRaisesRegex(Invalid, "incomplete"):
            Short("x/y", None).pages("/x", "rows")
        with self.assertRaisesRegex(Invalid, "too long"):
            Endless("x/y", None).pages("/x")

    def test_answers_of_another_form(self):
        def api(answer):
            made = github.Api("x/y", None)
            made._open = lambda *args, **options: json.dumps(answer).encode()
            return made
        with self.assertRaisesRegex(Invalid, "not a list"):
            api({"a": 1}).pages("/x")
        with self.assertRaisesRegex(Invalid, "did not say who may bypass"):
            api({"errors": [], "data": {"repository": {"rulesets": {"pageInfo": {"hasNextPage": False}, "nodes": []}}}}
                ).bypass_counts()
        with self.assertRaisesRegex(Invalid, "too many rulesets"):
            api({"data": {"repository": {"rulesets": {"pageInfo": {"hasNextPage": True}, "nodes": []}}}}).bypass_counts()
        with self.assertRaisesRegex(Invalid, "unexpected download address"):
            api({}).download({"browser_download_url": "https://example.invalid/x"}, public=True)
        with self.assertRaisesRegex(Invalid, "unexpected upload address"):
            api({}).upload({"upload_url": "https://example.invalid/x{?name}"}, "x", b"")

    def test_answers_are_limited_in_size(self):
        with patch.object(urllib.request, "urlopen", lambda *args, **options: io.BytesIO(b"12345")), \
                self.assertRaisesRegex(Invalid, "too large"):
            github.Api("x/y", None)._open("GET", "https://example.invalid/x", limit=4)

    def test_token_stays_out_of_redirects_and_errors(self):
        seen = []

        def fail(request, timeout):
            seen.append(request)
            raise urllib.error.HTTPError(request.full_url, 500, "x", {}, None)
        with patch.object(urllib.request, "urlopen", fail), self.assertRaises(Invalid) as error:
            github.Api("x/y", "synthetic-token").get("/x?secret=1")
        self.assertEqual(str(error.exception), "GitHub answered 500 to GET /repos/x/y/x")
        self.assertNotIn("Authorization", seen[0].headers)
        self.assertEqual(seen[0].unredirected_hdrs["Authorization"], "Bearer synthetic-token")

    def test_missing_is_only_accepted_for_404(self):
        def answer(code):
            def fail(request, timeout):
                raise urllib.error.HTTPError(request.full_url, code, "x", {}, None)
            return patch.object(urllib.request, "urlopen", fail)
        with answer(404):
            self.assertIsNone(github.Api("x/y", None).get("/x", missing=True))
        with answer(403), self.assertRaises(Invalid):
            github.Api("x/y", None).get("/x", missing=True)


if __name__ == "__main__":
    unittest.main()
