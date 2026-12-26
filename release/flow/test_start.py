# SPDX-License-Identifier: Apache-2.0
"""The first step, run as the workflows run it, against a temporary repository with planted files."""

import ast
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from release.flow import start

ROOT = Path(__file__).resolve().parents[2]
RECORD = "release/releases/2026.12.24.1.json"
PLANTED = "raise SystemExit('PLANTED CODE RAN')\n"


class StartTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.do("init", "--quiet", "--initial-branch=main", "--object-format=sha256")
        code = (ROOT / ".github/CODEOWNERS").read_text()
        files = start.TOP | {folder + name for folder, names in start.FOLDERS.items() for name in names}
        # Synthetic content is enough for everything that the first step only compares.
        others = {path + "synthetic.txt" * path.endswith("/"): "x\n" for path in start.OWNED}
        self.source = self.commit(others | {path: (ROOT / path).read_text() for path in files} | {".github/CODEOWNERS": code})

    def do(self, *args):
        return subprocess.run(["git", "-C", str(self.root), "-c", "user.name=Synthetic", "-c", "commit.gpgsign=false",
                               "-c", "user.email=synthetic@example.invalid", *args],
                              check=True, capture_output=True).stdout.decode().strip()

    def commit(self, changes):
        for name, text in changes.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        self.do("add", "--all", "--force")
        self.do("commit", "--quiet", "--allow-empty", "-m", "synthetic")
        return self.do("rev-parse", "HEAD")

    def merge(self, changes, source=None):
        """A merge that adds the record, with other changes on main before it."""
        self.commit(changes)
        self.do("checkout", "--quiet", "-b", "release")
        self.commit({RECORD: json.dumps({"commit": source or self.source})})
        self.do("checkout", "--quiet", "main")
        self.do("merge", "--quiet", "--no-ff", "-m", "release", "release")
        return self.do("rev-parse", "HEAD")

    def start(self, commit, step="plan", options=("-I", "-S", "-B")):
        code = subprocess.run(["git", "-C", str(self.root), "cat-file", "blob", f"{commit}:release/flow/start.py"],
                              check=True, capture_output=True).stdout
        environment = {"PATH": os.environ["PATH"], "GITHUB_SHA": commit, "GITHUB_REPOSITORY": "synthetic/other",
                       "GITHUB_REF": "refs/heads/main", "PYTHONPATH": str(self.root)}
        done = subprocess.run([sys.executable, *options, "-", step], input=code, cwd=self.root, env=environment,
                              capture_output=True, timeout=60)
        shown = (done.stdout + done.stderr).decode()
        self.assertEqual(done.returncode, 1, shown)
        self.assertNotIn("PLANTED", shown)
        return shown

    def refused_before(self, commit, reason, step="plan"):
        shown = self.start(commit, step)
        self.assertIn("refused before any release code ran", shown)
        self.assertRegex(shown, reason)

    def reached(self, commit, step="plan"):
        """The checked code ran, and refused because this is not the real repository."""
        self.assertIn(f"Release {step} refused: this runs only on main of the original repository", self.start(commit, step))

    def test_checked_code_runs(self):
        for step in ("plan", "assemble", "draft"):
            self.reached(self.source, step)

    def test_files_that_would_stand_in_for_release_code(self):
        cases = {
            "release/versions/__init__.py": "not on the list", "release/authority.py": "not on the list",
            "release/authority/policy/__init__.py": "not on the list", "release/flow/helper.py": "not on the list",
            "release/inventory/__init__.py": "not on the list", "release/flow/data.json": "not on the list",
            "release/ha_integration/__init__.py": "instead of release/ha_integration.py",
            "release/ha_integration.abi3.py": "instead of release/ha_integration.py",
            "release/versions.cpython-313-x86_64-linux-gnu.so": "load this by itself",
            "release/__pycache__/versions.cpython-313.pyc": "load this by itself",
            "release/rights/__pycache__/x.pyc": "load this by itself", "release/flow.pth": "load this by itself",
            "release/sitecustomize.py": "load this by itself", "release/usercustomize.py": "load this by itself",
            "release/conftest.py": "load this by itself", "release/rights/conftest.py": "load this by itself"}
        for path, reason in cases.items():
            with self.subTest(path=path):
                commit = self.commit({path: PLANTED})
                self.refused_before(commit, f"{path}: .*{reason}")
                self.do("reset", "--quiet", "--hard", "HEAD^")

    def test_files_outside_release_are_never_loaded(self):
        names = ("sitecustomize.py", "usercustomize.py", "conftest.py", "release.py", "x.pth", "docs/json.py")
        self.reached(self.commit(dict.fromkeys(names, PLANTED)))

    def test_names_that_a_tool_would_load(self):
        for path, named in (("zipfile.py", "zipfile.py"), ("json.py", "json.py"), ("textwrap/__init__.py", "textwrap"),
                            ("hashlib.cpython-313-x86_64-linux-gnu.so", "hashlib.cpython-313-x86_64-linux-gnu.so"),
                            ("zlib.so", "zlib.so"), ("argparse", "argparse"),
                            *((folder + name, folder + name) for folder in ("", "engine/", "engine/src/x/")
                              for name in ("rust-toolchain", "rust-toolchain.toml", ".cargo/config.toml", ".cargo/config"))):
            with self.subTest(path=path):
                self.refused_before(self.commit({path: PLANTED}), f"a tool could load this by its name: {named}$")
                self.do("reset", "--quiet", "--hard", "HEAD^")

    def test_attributes_may_be_committed(self):
        """The build compares its checkout with the commit, so they cannot change anything unnoticed."""
        self.reached(self.commit({".gitattributes": "graph.json merge=synthetic\n"}))

    def test_working_copy_is_never_loaded(self):
        for path in ("release/versions.py", "release/flow/run.py", "release/flow/start.py", "release/versions/__init__.py"):
            (self.root / path).parent.mkdir(exist_ok=True)
            (self.root / path).write_text(PLANTED)
        self.reached(self.source)

    def test_missing_linked_or_replaced_folder(self):
        (self.root / "release/versions.py").unlink()
        self.refused_before(self.commit({}), "missing: release/versions.py")
        (self.root / "release/versions.py").symlink_to("ha_integration.py")
        self.refused_before(self.commit({}), "release/versions.py: not a plain file")

    def test_module_outside_the_list_cannot_be_imported(self):
        path = "release/flow/run.py"
        commit = self.commit({path: "import release.ha_integration\n" + (ROOT / path).read_text()})
        self.assertIn("release.ha_integration is not on the list", self.start(commit))

    def test_new_import_in_a_release_file(self):
        outside = "import planted\n"
        path = "release/authority/policy.py"
        commit = self.commit({"planted.py": PLANTED, path: outside + (ROOT / path).read_text()})
        self.assertIn("No module named 'planted'", self.start(commit))

    def test_imports_of_the_listed_files(self):
        for name, path in start.MODULES.items():
            for node in ast.walk(ast.parse((ROOT / path).read_text() if path else "")):
                names = ([alias.name for alias in node.names] if isinstance(node, ast.Import) else
                         [node.module] + [f"{node.module}.{alias.name}" for alias in node.names
                                          if f"{node.module}.{alias.name}" in start.MODULES or node.module in start.PACKAGES
                                          and node.module != "release.flow.run"]
                         if isinstance(node, ast.ImportFrom) else [])
                for used in names:
                    self.assertTrue(used in start.MODULES or used.split(".")[0] in sys.stdlib_module_names, (name, used))

    # One list: what decides, and what the owner approves

    def test_owners_and_list_are_the_same_in_this_repository(self):
        self.assertFalse(start.OWNED & start.STAGING)
        start.check_owners((ROOT / ".github/CODEOWNERS").read_text())
        for path in start.OWNED | start.STAGING:
            self.assertTrue((ROOT / path).exists() or path == ".github/workflows/release-build.yml", path)
        self.assertLessEqual({path for path in start.MODULES.values() if path}, start.OWNED)

    def test_this_repository_passes_the_first_step(self):
        head = subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "HEAD"], text=True).strip()
        if not (ROOT / ".github/workflows/release-build.yml").exists():  # Comes with another pull request.
            with self.assertRaisesRegex(start.Refused, "missing: .github/workflows/release-build.yml$"):
                start.prepare(str(ROOT), head, "plan")
        else:  # Then a file that belongs on the list, but is not on it, fails here.
            self.assertEqual(start.prepare(str(ROOT), head, "plan").keys(), start.MODULES.keys())

    def test_owner_line_removed_changed_or_overruled(self):
        good = (ROOT / ".github/CODEOWNERS").read_text()
        line = f"/release/versions.py {start.OWNER}\n"
        self.assertIn(line, good)
        for text in (good.replace(line, ""), good.replace(line, "/release/versions.py\n"), good + "/release/flow/\n",
                     good.replace(line, "/release/versions.py @someone\n"), good + line, good + f"* {start.OWNER}\n",
                     good.replace(line, line.replace("/release", "release", 1)),
                     good.replace(line, line.replace("\n", " @someone\n")), ""):
            with self.subTest(text=text[-60:]):
                self.refused_before(self.commit({".github/CODEOWNERS": text}), "CODEOWNERS and the list .* differ")

    def test_file_that_belongs_on_the_list(self):
        for path in (".github/actions/x/action.yml", ".github/actions/y.sh"):
            with self.subTest(path=path):
                self.assertNotIn(path, start.OWNED)
                self.refused_before(self.commit({path: "x"}), f"decides about a release, but is not on the list .*: {path}")
                self.do("reset", "--quiet", "--hard", "HEAD^")

    def test_missing_file_that_nobody_loads(self):
        for path in ("release/flow/README.md", "release/inventory/staged.py"):
            self.assertNotIn(path, start.OWNED)
            (self.root / path).unlink()
            self.refused_before(self.commit({}), f"missing: {path}")
            self.do("reset", "--quiet", "--hard", "HEAD^")

    def test_no_step(self):
        done = subprocess.run([sys.executable, "-I", "-S", "-B", str(ROOT / "release/flow/start.py")], cwd=self.root,
                              capture_output=True)
        self.assertEqual((done.returncode, done.stderr.decode().strip()),
                         (1, "Release  refused before any release code ran: which step?"))

    def test_data_files_are_compared_too(self):
        # Not only modules: the build reads these.
        for path in ("release/rights/selections.json", "release/rights/upstream/", "release/inventory/targets.json"):
            self.assertIn(path, start.OWNED)

    def test_failed_git_call(self):
        with self.assertRaisesRegex(start.Refused, "git cat-file failed"):
            start.prepare(str(self.root), "1" * 64, "plan")

    def test_listed_file_that_is_missing(self):
        for owned in sorted(start.OWNED - {"release/flow/start.py"}):
            path = owned + "synthetic.txt" * owned.endswith("/")
            with self.subTest(path=path):
                text = (self.root / path).read_text()
                (self.root / path).unlink()
                self.refused_before(self.commit({}), f"missing: {owned}")
                self.commit({path: text})

    def test_file_on_the_list_without_an_owner(self):
        path = "release/flow/start.py"
        text = (ROOT / path).read_text().replace('"release.flow": "release/flow/__init__.py",',
                                                 '"release.flow": "release/flow/__init__.py", '
                                                 '"release.new": "release/new.py",')
        self.refused_before(self.commit({path: text, "release/new.py": ""}), "differ: release/new.py")

    def test_deciding_code_must_not_change_between_source_and_merge(self):
        for path in sorted(start.OWNED - {"release/releases/", ".github/CODEOWNERS"}):
            path += "synthetic.txt" * path.endswith("/")
            with self.subTest(path=path):
                text = (self.root / path).read_text()
                commit = self.merge({path: text + "\n"})
                for step in sorted(start.AFTER_APPROVAL):
                    self.refused_before(commit, f"changed since the approved source commit: {path}", step)
                self.do("reset", "--quiet", "--hard", self.source)
                self.do("branch", "--quiet", "-D", "release")

    def test_new_file_in_a_listed_folder_counts_as_a_change(self):
        commit = self.merge({"release/rights/upstream/new": "x"})
        self.refused_before(commit, "changed since the approved source commit: release/rights/upstream/new", "publish")

    def test_other_changes_may_come_between(self):
        commit = self.merge({"engine.txt": "x", "release/new.py": "x", "release/notes.json": "x",
                             "release/flow/README.md": "x"})
        for step in sorted(start.AFTER_APPROVAL):
            self.reached(commit, step)

    def test_unreadable_record_or_commit(self):
        self.refused_before(self.merge({}, source="HEAD"), "names no commit", "approved")
        self.refused_before(self.merge_text("{}"), "not readable", "approved")
        self.refused_before(self.commit({"x": "y"}), "exactly one release record", "publish")
        for commit in ("", "HEAD", self.source[:12]):
            with self.subTest(commit=commit), self.assertRaisesRegex(start.Refused, "full commit"):
                start.prepare(str(self.root), commit, "plan")
        with self.assertRaisesRegex(start.Refused, "not a commit"):
            start.prepare(str(self.root), self.do("rev-parse", "HEAD^{tree}"), "plan")

    def merge_text(self, text):
        self.do("checkout", "--quiet", "-b", "other")
        self.commit({"release/releases/2026.12.24.2.json": text})
        self.do("checkout", "--quiet", "main")
        self.do("merge", "--quiet", "--no-ff", "-m", "release", "other")
        return self.do("rev-parse", "HEAD")

    def test_must_be_started_isolated(self):
        for options in (("-S", "-B"), ("-I", "-B"), ("-I", "-S")):
            with self.subTest(options=options):
                self.assertIn("start it with -I -S -B", self.start(self.source, options=options))

    def test_missing_first_step_fails_the_job(self):
        done = subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c",
                               'git cat-file blob "$GITHUB_SHA:missing" | python3 -I -S -B - plan'],
                              cwd=self.root, env={**os.environ, "GITHUB_SHA": self.source}, capture_output=True)
        self.assertNotEqual(done.returncode, 0)

    def test_list_matches_this_repository(self):
        found = start.tree(str(ROOT), subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "HEAD"],
                                                              text=True).strip())
        for folder, names in start.FOLDERS.items():
            on_disk = {path.name for path in (ROOT / folder).iterdir() if path.name != "__pycache__"}
            self.assertEqual(on_disk, names, folder)
        self.assertEqual(set(start.MODULES), start.PACKAGES | {name for name in start.MODULES if start.MODULES[name]})
        self.assertTrue(found)


if __name__ == "__main__":
    unittest.main()
