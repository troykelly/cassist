# SPDX-License-Identifier: Apache-2.0
"""The first step of every release job. It uses nothing from the repository before it has checked it.

A wrong module has already run once it is imported. So this file has only the standard library, and
takes the few modules that decide straight from the commit, by a fixed list. No file of the checkout
is ever executed, and no compiled file is ever read. The workflows start it from the commit too:

    git cat-file blob "$GITHUB_SHA:release/flow/start.py" | python3 -I -S -B - STEP
"""

import importlib.util
import json
import os
import re
import subprocess
import sys

MODULES = {  # Everything from the repository that may be imported. None: a folder without code.
    "release": "release/__init__.py", "release.versions": "release/versions.py",
    "release.authority": "release/authority/__init__.py", "release.authority.policy": "release/authority/policy.py",
    "release.inventory": None, "release.inventory.preflight": "release/inventory/preflight.py",
    "release.flow": "release/flow/__init__.py", "release.flow.github": "release/flow/github.py",
    "release.flow.record": "release/flow/record.py", "release.flow.run": "release/flow/run.py",
}
PACKAGES = {"release", "release.authority", "release.inventory", "release.flow"}
# The one list of what decides about a release: the code above, this file, the data that it goes by, the
# three workflows, and the records. The owner approves every change to these paths and to nothing else.
# .github/CODEOWNERS must name exactly them. Both are compared at every start.
OWNER = "@troykelly"
# What release-build.yml runs or reads from release/. A path with "/" at its end is a whole folder.
BUILD = {"release/engine_archive.py", "release/engine_build.py", "release/engine_trial.py",
         "release/ha_integration.py", "release/rights/__init__.py", "release/rights/engine.py",
         "release/rights/selections.json", "release/rights/upstream/"}
OWNED = BUILD | {path for path in MODULES.values() if path} | {
    "hacs.json", "release/flow/start.py", "release/flow/hosted-tests.json", "release/inventory/targets.json", "release/releases/",
    ".github/CODEOWNERS", ".github/workflows/release.yml", ".github/workflows/release-build.yml",
    ".github/workflows/release-publish.yml", ".github/workflows/ha-real-player.yml",
    ".github/workflows/real-player.yml"}
# The owner approves these too. They decide about the portal's staging site, not about a release.
STAGING = {".github/workflows/portal-staging.yml", "cloud/customer/staging/"}
FOLDERS = {  # Exactly these files, and no others.
    "release/authority/": {"README.md", "__init__.py", "policy.py", "test_policy.py"},
    "release/inventory/": {"README.md", "preflight.py", "staged.py", "targets.json", "test_preflight.py",
                           "test_staged.py"},
    "release/flow/": {"README.md", "__init__.py", "github.py", "hosted-tests.json", "record.py", "run.py", "start.py",
                      "test_flow.py", "test_record.py", "test_start.py"},
}
TOP = {"release/__init__.py", "release/versions.py"}
NAMES = {"__init__", "versions", "authority", "inventory", "flow"}
NEVER = re.compile(r"(.*/)?(__pycache__/.*|(sitecustomize|usercustomize|conftest)\.py|[^/]*\.(pyc|pyo|so|pth))")
# At the top of the repository, tools take these by their name alone: cargo and rustup, wherever they are started there.
TOOLS = {".cargo", "rust-toolchain"}
AFTER_APPROVAL = {"approved", "publish", "check"}
COMMIT = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")


class Refused(Exception):
    pass


def require(good, reason):
    if not good:
        raise Refused(reason)


def git(root, *args):
    done = subprocess.run(["git", "--no-replace-objects", "-C", root, *args], capture_output=True, timeout=120)
    require(done.returncode == 0, f"git {args[0]} failed")
    return done.stdout


def tree(root, commit):
    """{path: object} of release/ in the commit. Everything there must be a plain file."""
    found = {}
    for entry in git(root, "ls-tree", "-r", "-z", commit, "--", "release/").decode().split("\0")[:-1]:
        info, path = entry.split("\t", 1)
        mode, kind, oid = info.split()
        require(kind == "blob" and mode in ("100644", "100755"), f"{path}: not a plain file")
        found[path] = oid
    return found


def check_files(paths):
    expected = TOP | {folder + name for folder, names in FOLDERS.items() for name in names}
    missing = sorted(expected - set(paths))
    require(not missing, f"missing: {', '.join(missing)}")
    for path in sorted(paths):
        require(not NEVER.fullmatch(path), f"{path}: Python could load this by itself")
        # `versions/`, `versions.so` and the like would stand in for a module of the list.
        name = path.split("/")[1].split(".")[0]
        require(name not in NAMES or path in expected, f"{path}: not on the list of release/flow/start.py")
        # The same beside a file that the build runs, at any depth.
        beside = [owned for owned in OWNED if owned.endswith(".py") and path != owned
                  and path.startswith((owned[:-3] + "/", owned[:-3] + "."))]
        require(not beside, f"{path}: Python would load it instead of {''.join(beside)}")


def check_top(root, commit):
    """Nothing at the top may bear a name by which Python, cargo or rustup would load it. The build starts there.

    The build shuts these ways itself: Python runs isolated, and the compiler is named. This is the second lock.
    """
    names = git(root, "ls-tree", "-z", "--name-only", commit).decode().split("\0")[:-1]
    wrong = sorted(name for name in names if name.split(".")[0] in sys.stdlib_module_names
                   or name in TOOLS or name.removesuffix(".toml") in TOOLS)
    require(not wrong, f"at the top of the repository, a tool could load this by its name: {', '.join(wrong)}")
    # Git would write other bytes into the checkout than the commit has, and call it unchanged. The build runs from there.
    everything = git(root, "ls-tree", "-r", "-z", "--name-only", commit).decode().split("\0")[:-1]
    attributes = [path for path in everything if path.split("/")[-1] == ".gitattributes"]
    require(not attributes, f"{', '.join(attributes)}: with such a file, Git can write other bytes into the checkout than "
                            "the commit has, and the release is built from the checkout. Take it out of the commit. If you "
                            "need its lines on your own computer, put them into .git/info/attributes, which is never committed")


def check_list(root, commit):
    """Every listed file is there, and nothing that belongs on the list is missing from it."""
    found = set(git(root, "ls-tree", "-r", "-z", "--name-only", commit, "--", *sorted(OWNED),
                    ".github/actions").decode().split("\0")[:-1])
    missing = sorted(owned for owned in OWNED - found
                     if not owned.endswith("/") or not any(path.startswith(owned) for path in found))
    require(not missing, f"missing: {', '.join(missing)}")
    unlisted = sorted(path for path in found - OWNED if path.startswith(".github/actions/"))
    require(not unlisted, f"decides about a release, but is not on the list of release/flow/start.py: {', '.join(unlisted)}")


def check_owners(text):
    lines = [line.split() for line in text.splitlines() if line.strip() and not line.startswith("#")]
    named = [line[0].removeprefix("/") for line in lines]
    wrong = sorted(set(named) ^ (OWNED | STAGING)) or [line[0] for line in lines if line != ["/" + line[0][1:], OWNER]]
    require(not wrong and len(named) == len(OWNED | STAGING),
            f".github/CODEOWNERS and the list of release/flow/start.py differ: {', '.join(wrong) or 'a path is named twice'}")


def approved_source(root, merge):
    """The source commit in the one record that this merge adds. The full checks follow later."""
    added = [path for path in git(root, "diff", "--name-only", "--no-renames", "--diff-filter=A", "-z", f"{merge}^1",
                                  merge, "--", "release/releases/").decode().split("\0") if path.endswith(".json")]
    require(len(added) == 1, "the merge does not add exactly one release record")
    try:
        source = json.loads(git(root, "cat-file", "blob", f"{merge}:{added[0]}"))["commit"]
    except (ValueError, KeyError, TypeError):
        raise Refused("the release record is not readable") from None
    require(isinstance(source, str) and COMMIT.fullmatch(source) is not None, "the release record names no commit")
    return source


def check_unchanged(root, merge):
    """What decides must be the same at the source commit, which prepared, and at the merge, which publishes."""
    changed = git(root, "diff", "--name-only", "--no-renames", "-z", approved_source(root, merge), merge, "--",
                  *sorted(OWNED - {"release/releases/"})).decode().split("\0")[:-1]
    require(not changed, f"changed since the approved source commit: {', '.join(changed)}. Prepare a new version")


class Loader:
    """Serves only checked modules, from memory."""

    def __init__(self, root, sources):
        self.root, self.sources = root, sources

    def find_spec(self, name, path=None, target=None):
        if name.split(".")[0] != "release":
            return None
        if name not in self.sources:
            raise ImportError(f"{name} is not on the list of release/flow/start.py")
        return importlib.util.spec_from_loader(name, self, is_package=name in PACKAGES)

    def create_module(self, spec):
        return None

    def exec_module(self, module):
        name = module.__name__
        module.__file__ = os.path.join(self.root, MODULES[name] or "release/inventory/__init__.py")
        exec(compile(self.sources[name], module.__file__, "exec", dont_inherit=True), module.__dict__)


def prepare(root, commit, step):
    require(COMMIT.fullmatch(commit) is not None, "the full commit is needed")
    require(git(root, "cat-file", "-t", commit).strip() == b"commit", "not a commit")
    found = tree(root, commit)
    check_files(found)
    check_top(root, commit)
    check_list(root, commit)
    check_owners(git(root, "cat-file", "blob", f"{commit}:.github/CODEOWNERS").decode())
    if step in AFTER_APPROVAL:
        check_unchanged(root, commit)
    return {name: git(root, "cat-file", "blob", found[path]) if path else b"" for name, path in MODULES.items()}


def main():
    root = os.getcwd()
    try:
        require(len(sys.argv) > 1, "which step?")
        require(sys.flags.isolated and sys.flags.no_site and sys.flags.dont_write_bytecode, "start it with -I -S -B")
        sources = prepare(root, os.environ.get("GITHUB_SHA", ""), sys.argv[1])
    except (Refused, OSError, subprocess.SubprocessError) as error:
        reason = str(error) if isinstance(error, Refused) else type(error).__name__
        sys.exit(f"Release {''.join(sys.argv[1:2])} refused before any release code ran: {reason}")
    sys.meta_path.insert(0, Loader(root, sources))
    from release.flow import run
    run.main(sys.argv[1:])


if __name__ == "__main__":
    main()
