# SPDX-License-Identifier: Apache-2.0
"""Read the evidence for a release from GitHub and Git. Only `Api.send` can change anything."""

import json
import os
import re
import subprocess
import urllib.error
import urllib.parse
import urllib.request

from release.authority import policy as authority
from release.flow import record as records
from release.inventory import preflight as gate
from release.inventory.preflight import Invalid, require
from release.versions import Version

API = "https://api.github.com"
UPLOADS = "https://uploads.github.com/"
MAIN = "refs/heads/main"
ACTIONS_APP = 15368  # GitHub Actions
SCAFFOLD = 457269249  # .github/workflows/scaffold.yml
CHECKS = frozenset((name, ACTIONS_APP) for name in ("check", "receiver", "macos"))
POLICY = authority.Policy(
    repository_id=1499923936, approvers=frozenset({4564803}),  # troykelly
    workflow_path=records.PUBLISH, required_checks=CHECKS, check_workflow_id=SCAFFOLD)
RECORDS, README = "release/releases/", "release/releases/README.md"
PUSHES = ("push", "force_push", "branch_creation")
PAGE, MAX_PAGES, MAX_ANSWER, TIMEOUT = 100, 20, 32 * 1024**2, 60


class Api:
    """A small client. The token never follows a redirect and never appears in an error."""

    def __init__(self, repository, token):
        self.base, self._token = f"{API}/repos/{repository}", token
        self.repository = repository

    def _open(self, method, url, body=None, *, accept="application/vnd.github+json", kind="application/json",
              limit=MAX_ANSWER, missing=False):
        request = urllib.request.Request(url, data=body, method=method, headers={
            "Accept": accept, "User-Agent": "cassist-release", "X-GitHub-Api-Version": "2022-11-28"})
        if body is not None:
            request.add_header("Content-Type", kind)
        if self._token:
            request.add_unredirected_header("Authorization", f"Bearer {self._token}")
        try:
            with urllib.request.urlopen(request, timeout=TIMEOUT) as answer:
                data = answer.read(limit + 1)
        except urllib.error.HTTPError as error:
            if missing and error.code == 404:
                return None
            raise Invalid(f"GitHub answered {error.code} to {method} {urllib.parse.urlsplit(url).path}") from None
        except OSError as error:
            raise Invalid(f"no answer to {method} {urllib.parse.urlsplit(url).path}: {type(error).__name__}") from None
        require(len(data) <= limit, "GitHub's answer is too large")
        return data

    def get(self, path, *, missing=False):
        data = self._open("GET", self.base + path, missing=missing)
        return None if data is None else gate.decode(data, "GitHub's answer")

    def pages(self, path, key=None):
        """Every page, or a refusal. A short list must never look complete."""
        rows = []
        for page in range(1, MAX_PAGES + 1):
            part = self.get(f"{path}{'&' if '?' in path else '?'}per_page={PAGE}&page={page}")
            total = part["total_count"] if key else None
            part = part[key] if key else part
            require(isinstance(part, list), "GitHub's answer is not a list")
            rows += part
            if len(part) < PAGE:
                require(total is None or total == len(rows), "GitHub's list is incomplete")
                return rows
        raise Invalid("GitHub's list is too long")

    def query(self, text, **variables):
        """A GraphQL question about this repository, for the few things that REST does not tell."""
        owner, name = self.repository.split("/")
        body = json.dumps({"query": text, "variables": {"o": owner, "n": name, **variables}}).encode()
        answer = gate.decode(self._open("POST", f"{API}/graphql", body), "GitHub's answer")
        require("errors" not in answer, "GitHub did not answer a question about the repository")
        return answer["data"]["repository"]

    def bypass_counts(self):
        """GitHub tells who may bypass a ruleset only to administrators, but tells everyone how many."""
        found = self.query("query($o:String!,$n:String!){repository(owner:$o,name:$n){rulesets(first:100,"
                           "includeParents:true){pageInfo{hasNextPage} nodes{databaseId "
                           "bypassActors(first:1){totalCount}}}}}")["rulesets"]
        require(found["pageInfo"]["hasNextPage"] is False, "too many rulesets")
        return {row["databaseId"]: row["bypassActors"]["totalCount"] for row in found["nodes"]}

    def text_changes(self, number):
        """When the description and the title of a pull request last changed. Nothing if they never did."""
        pull = self.query("query($o:String!,$n:String!,$p:Int!){repository(owner:$o,name:$n){pullRequest(number:$p)"
                          "{lastEditedAt timelineItems(last:1,itemTypes:[RENAMED_TITLE_EVENT])"
                          "{nodes{... on RenamedTitleEvent{createdAt}}}}}}", p=number)["pullRequest"]
        renamed = [row["createdAt"] for row in pull["timelineItems"]["nodes"]]
        return tuple(renamed + [pull["lastEditedAt"]] * (pull["lastEditedAt"] is not None))

    def download(self, asset, *, public=False):
        """The bytes of a release file. `public` uses the address that everyone uses, without the token."""
        if not public:
            return self._open("GET", f"{self.base}/releases/assets/{int(asset['id'])}",
                              accept="application/octet-stream", limit=records.MAX_FILE)
        url = asset["browser_download_url"]
        require(url.startswith(f"https://github.com/{self.repository}/releases/download/"), "unexpected download address")
        return Api(self.repository, None)._open("GET", url, accept="*/*", limit=records.MAX_FILE)

    def send(self, method, path, body=None):
        data = self._open(method, self.base + path, None if body is None else json.dumps(body).encode())
        return gate.decode(data, "GitHub's answer") if data else None

    def upload(self, release, name, data):
        url = release["upload_url"].split("{")[0]
        require(url.startswith(UPLOADS), "unexpected upload address")
        answer = self._open("POST", f"{url}?name={urllib.parse.quote(name)}", data, kind="application/octet-stream")
        return gate.decode(answer, "GitHub's answer")


class Git:
    """Reads commits, never the working copy."""

    def __init__(self, root):
        self.root = root

    def __call__(self, *args, check=True):
        return subprocess.run(["git", "--no-replace-objects", "-C", str(self.root), *args],
                              check=check, capture_output=True, timeout=120)

    def text(self, *args):
        return self(*args).stdout.decode().strip()

    def fetch_main(self):
        self("fetch", "--quiet", "--no-tags", "origin", f"+{MAIN}:refs/remotes/origin/main")

    def main(self):
        return self.text("rev-parse", "--verify", "refs/remotes/origin/main^{commit}")

    def on_main(self, commit):
        return commit in self.text("rev-list", "--first-parent", "refs/remotes/origin/main").split()

    def contains(self, commit, earlier):
        code = self("merge-base", "--is-ancestor", earlier, commit, check=False).returncode
        require(code in (0, 1), "cannot compare two commits")
        return code == 0

    def ahead(self, commit):
        return int(self.text("rev-list", "--count", f"{commit}..refs/remotes/origin/main"))

    def changes(self, before, after):
        parts = self("diff-tree", "-r", "-z", "--no-renames", "--name-status", before, after).stdout.decode().split("\0")
        return tuple(zip(parts[:-1:2], parts[1::2], strict=True))

    def file(self, commit, path, *, missing=False):
        """A regular, committed file, or None."""
        entry = self("ls-tree", "-z", commit, "--", path).stdout.decode().rstrip("\0")
        found = re.fullmatch(r"100644 blob ([0-9a-f]+)\t(.*)", entry, re.DOTALL)
        require(missing or (found is not None and found[2] == path), f"{path} is missing or not a regular file")
        return None if found is None else self("cat-file", "blob", found[1]).stdout

    def touched(self, path, *options):
        """The commits on main's first-parent history that touched this path, newest first."""
        return self.text("log", "--first-parent", "-m", "--no-renames", "--format=%H", *options,
                         "refs/remotes/origin/main", "--", path).split()

    def ever(self, kind, folder):
        """Every path that main ever added (A) or removed (D) in this folder, whatever came later."""
        return sorted(set(self.text("log", "--first-parent", "-m", "--no-renames", f"--diff-filter={kind}", "--name-only",
                                    "--format=", "refs/remotes/origin/main", "--", folder).split("\n")) - {""})

    def blob(self, commit, path):
        return self.text("rev-parse", "--verify", f"{commit}:{path}")


def _user(row):
    return row.get("id") if isinstance(row, dict) else None


def _applies(row, ref):
    """Only conditions that surely match count. Anything else gives no protection."""
    names = row["conditions"]["ref_name"]
    known = {"~ALL"} | ({"~DEFAULT_BRANCH", MAIN} if ref == MAIN else set())
    return names["exclude"] == [] and bool(known & set(names["include"]))


def ref_policy(api, ref):
    """Combine every active ruleset that surely applies to this ref."""
    target = "branch" if ref == MAIN else "tag"
    counts, rules, bypass, applied = api.bypass_counts(), {}, 0, False
    for listed in api.pages("/rulesets?includes_parents=true"):
        if listed["target"] != target or listed["enforcement"] != "active":
            continue
        row = api.get(f"/rulesets/{int(listed['id'])}?includes_parents=true")
        if row["enforcement"] != "active" or row["target"] != target or not _applies(row, ref):
            continue
        applied = True
        bypass += counts[row["id"]]
        for rule in row["rules"]:
            rules.setdefault(rule["type"], []).append(rule.get("parameters") or {})
    pulls = rules.get("pull_request", [])
    return authority.RefPolicy(
        ref=ref, enforcement="active" if applied else "none", bypass_actors=bypass,
        update_blocked="update" in rules, deletion_blocked="deletion" in rules,
        force_push_blocked="non_fast_forward" in rules, pull_request_required=bool(pulls),
        code_owner_review=any(rule["require_code_owner_review"] is True for rule in pulls),
        dismiss_stale=any(rule["dismiss_stale_reviews_on_push"] is True for rule in pulls),
        required_checks=frozenset((check["context"], check.get("integration_id"))
                                  for rule in rules.get("required_status_checks", [])
                                  for check in rule["required_status_checks"]))


def checks_of(api, commit):
    """The results of the validation workflow's one push run on main for this commit."""
    runs = [run for run in api.pages(f"/actions/workflows/{SCAFFOLD}/runs?head_sha={commit}&event=push", "workflow_runs")
            if run["head_sha"] == commit and run["event"] == "push" and run["head_branch"] == "main"]
    require(len(runs) == 1, "expected exactly one validation run on main for the source commit")
    run, = runs
    found = {check["id"]: check for check in api.pages(f"/commits/{commit}/check-runs?filter=latest", "check_runs")}
    checks = []
    for job in api.pages(f"/actions/runs/{int(run['id'])}/jobs?filter=latest", "jobs"):
        require(job["id"] in found, "a validation job has no check result")
        check = found[job["id"]]
        checks.append(authority.Check(check["head_sha"], check["name"], check["app"]["id"], check["status"],
                                      check["conclusion"], run["workflow_id"], run["repository"]["id"], run["event"],
                                      f"refs/heads/{run['head_branch']}"))
    return tuple(checks)


def tag_target(api, tag):
    """(type, commit) of a tag, or None."""
    row = api.get(f"/git/ref/tags/{tag}", missing=True)
    if row is None:
        return None
    require(row["ref"] == f"refs/tags/{tag}", "GitHub answered for another tag")
    return row["object"]["type"], row["object"]["sha"]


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


def records_on_main(git):
    """({version: record}, {version: withdrawal}). Whatever main ever had here must still be there."""
    found, withdrawn = {}, {}
    for path in git.ever("A", RECORDS):
        if path == README:
            continue
        name = re.fullmatch(r"release/releases/(.+?)(\.withdrawn)?\.json", path)
        try:
            version = Version.parse(name[1])
        except (TypeError, ValueError):
            raise Invalid(f"{path}: not the name of a release record") from None
        now = git.file("refs/remotes/origin/main", path, missing=True)
        if name[2]:
            require(now is not None, f"{path} was deleted on main. Restore it")
            withdrawn[version] = records.parse_withdrawal(now, version)
            continue
        first = git.touched(path, "--diff-filter=A")[-1]
        require(now is not None and now == git.file(first, path), f"{path} was changed or deleted on main. Restore it")
        found[version] = records.parse(now)
        require(found[version]["version"] == str(version), f"{path} is for another version")
    require(withdrawn.keys() <= found.keys(), "a version without a record was withdrawn")
    return found, withdrawn


def was_public(api, version, entry):
    """Whether GitHub still shows a trace of a publication, also after the release was deleted."""
    if tag_target(api, str(version)) is not None:
        return True  # A draft has no tag.
    digest = entry["files"][records.SUMS]["sha256"]
    found = api.get(f"/attestations/sha256:{digest}?predicate_type=release", missing=True)
    return bool(found and found["attestations"])


def _merge(git, commit):
    parents = tuple(git.text("rev-list", "--parents", "--max-count=1", commit).split()[1:])
    require(len(parents) == 2, "a release file did not reach main with a merge commit")
    return authority.Merge(commit, parents, git.on_main(commit), git.changes(parents[0], commit),
                           git.changes(git.text("merge-base", *parents), parents[1]))


def history(api, git, commit):
    """Everything that was ever released or approved, for the decision about this source commit."""
    entries, withdrawn = records_on_main(git)
    public = []
    for row in api.pages("/releases"):
        if row["draft"] is not False:
            continue
        try:
            version = Version.parse(row["tag_name"])
        except (TypeError, ValueError):
            raise Invalid("a public release has an unknown kind of version") from None
        target = tag_target(api, str(version))
        require(target is not None and target[0] == "commit", "a public release has no direct tag")
        entry, unchanged = entries.get(version), False
        if entry is not None:
            try:
                same_assets(row, entry)
                unchanged = (row["prerelease"] is (version.channel == "preview") and row["name"] == records.title(entry)
                             and records.text_sha256(row["body"]) == entry["public_text_sha256"])
            except Invalid:
                pass
        public.append(authority.Published(str(version), target[1], entry is not None and entry["commit"] == target[1],
                                          git.contains(commit, target[1]), unchanged))
    gone, removed = [], bool(set(git.ever("D", RECORDS)) - {README})
    for version in withdrawn:
        path = records.withdrawal_path(version)
        merge = _merge(git, git.touched(path)[0])
        gone.append(authority.Withdrawal(str(version), path, git.blob(merge.oid, path), git.blob(merge.parents[1], path),
                                         merge, pull_of(api, merge.oid), was_public(api, version, entries[version]),
                                         removed))
    return authority.History(tuple(public), tuple(map(str, entries)), tuple(gone))


def past(git, version):
    """The newest earlier record that was not withdrawn, and every target of all such records."""
    entries, withdrawn = records_on_main(git)
    counted = {other: entry for other, entry in entries.items() if other != version and other not in withdrawn}
    return (counted[max(counted)] if counted else None,
            frozenset(target for entry in counted.values() for target in entry["targets"]))


def _pull(api, merge):
    rows = [row for row in api.pages(f"/commits/{merge}/pulls") if row["merge_commit_sha"] == merge]
    require(len(rows) == 1, "expected exactly one pull request for the merge commit")
    return api.get(f"/pulls/{int(rows[0]['number'])}")


def check_text(api, merge, entry):
    """The owner decides from this text, so it must be the one that the record gives."""
    pull = _pull(api, merge)
    body = (pull["body"] or "").replace("\r\n", "\n").strip()
    require(body == records.pull_request(entry, api.repository).strip() and pull["title"] == records.pull_title(entry),
            "the text or title of the release PR is not the one made from its record")


def pull_of(api, merge):
    """The release PR that this merge commit belongs to, with its reviews and pushes."""
    pull = _pull(api, merge)
    number = int(pull["number"])
    reviews = tuple(sorted((authority.Review(_user(row["user"]), row["commit_id"], str(row["state"]).lower(),
                                             row["submitted_at"])
                            for row in api.pages(f"/pulls/{number}/reviews")), key=lambda review: review.submitted_at))
    # This list has no page numbers. One full page is therefore a refusal.
    branch = urllib.parse.quote(f"refs/heads/{pull['head']['ref']}", safe="")
    activity = api.get(f"/activity?ref={branch}&per_page={PAGE}")
    require(len(activity) < PAGE, "too many pushes to the release PR")
    pushes = [authority.Push(_user(row["actor"]), row["after"], row["timestamp"]) for row in reversed(activity)
              if row["activity_type"] in PUSHES and row["timestamp"] <= pull["merged_at"]]
    return authority.PullRequest(
        repository_id=pull["base"]["repo"]["id"], head_repository_id=_user(pull["head"]["repo"]),
        base_ref=f"refs/heads/{pull['base']['ref']}", merge_oid=pull["merge_commit_sha"], head_oid=pull["head"]["sha"],
        merged=pull["merged"], merged_at=pull["merged_at"], author_id=_user(pull["user"]),
        merger_id=_user(pull["merged_by"]), pushes=tuple(pushes), reviews=reviews,
        text_changed_at=api.text_changes(number))


def merged_record(git, merge):
    """The one record that this merge added, as (path, record)."""
    parents = git.text("rev-list", "--parents", "--max-count=1", merge).split()[1:]
    require(len(parents) == 2, "the release PR was not merged with a merge commit")
    added = [path for status, path in git.changes(parents[0], merge)
             if status == "A" and re.fullmatch(r"release/releases/[^/]+(?<!\.withdrawn)\.json", path)]
    require(len(added) == 1, "the merge does not add exactly one release record")
    entry = records.parse(git.file(merge, added[0]))
    return added[0], entry


def evidence(api, git, merge, environment=os.environ):
    """Read everything now. Call it again directly before publication."""
    git.fetch_main()
    repository = api.get("")
    require(repository["default_branch"] == "main", "main is not the default branch")
    path, entry = merged_record(git, merge)
    merged = _merge(git, merge)
    prefix, _, ref = environment["GITHUB_WORKFLOW_REF"].partition("@")
    return authority.Evidence(
        repository_id=repository["id"], tag_policy=ref_policy(api, f"refs/tags/{entry['version']}"),
        main_policy=ref_policy(api, MAIN),
        record=authority.Record(path, entry["version"], entry["commit"], git.blob(merge, path),
                                git.blob(merged.parents[1], path)),
        merge=merged,
        pull=pull_of(api, merge), source=authority.Source(entry["commit"], git.on_main(entry["commit"])),
        checks=checks_of(api, entry["commit"]), history=history(api, git, entry["commit"]),
        workflow=authority.Workflow(int(environment["GITHUB_REPOSITORY_ID"]), ref,
                                    prefix.removeprefix(f"{api.repository}/"), environment["GITHUB_WORKFLOW_SHA"]))
