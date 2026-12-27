# SPDX-License-Identifier: Apache-2.0
"""The comparison as the workflow starts it. Where Git itself notices nothing, the test says so first."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

PROGRAM = Path(__file__).with_name("checkout.py")


class CheckoutTest(unittest.TestCase):
    def setUp(self):
        self.make("sha256")

    def make(self, checksums):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name, "work")
        self.root.mkdir()
        self.git("init", "--quiet", "--initial-branch=main", f"--object-format={checksums}")
        (self.root / "engine/src").mkdir(parents=True)
        (self.root / "engine/src/lib.rs").write_text("one\ntwo\n")
        (self.root / "name with \u00e4 and\nline").write_text("x")
        (self.root / ".gitignore").write_text("target/\n*.log\n")
        (self.root / "run").write_text("#!/bin/sh\n")
        (self.root / "run").chmod(0o755)
        (self.root / "link").symlink_to("engine/src/lib.rs")
        self.commit()

    def git(self, *args, **options):
        return subprocess.run(["git", "-C", str(self.root), "-c", "user.name=Synthetic", "-c", "commit.gpgsign=false",
                               "-c", "user.email=synthetic@example.invalid", *args], check=True, capture_output=True,
                              **options).stdout.decode().strip()

    def commit(self):
        self.git("add", "--all")
        self.git("commit", "--quiet", "--allow-empty", "-m", "synthetic")
        self.head = self.git("rev-parse", "HEAD")

    def compare(self, commit=None):
        done = subprocess.run([sys.executable, "-I", "-S", "-B", "-", str(self.root), commit or self.head],
                              input=PROGRAM.read_bytes(), capture_output=True, cwd="/")
        return done.returncode, (done.stdout + done.stderr).decode()

    def refused(self, path, reason, *, unnoticed=True):
        if unnoticed:
            self.assertEqual(self.git("status", "--porcelain"), "", "Git notices this by itself")
        code, shown = self.compare()
        self.assertEqual(code, 1, shown)
        self.assertIn(f"  {path!r}: {reason}\n", shown)

    def write_out_again(self, path="engine/src/lib.rs"):
        (self.root / path).unlink()
        self.git("checkout", "--", path)

    def test_a_clean_checkout(self):
        for checksums in ("sha256", "sha1"):
            self.make(checksums)
            with self.subTest(checksums=checksums):
                self.assertEqual(self.compare(), (0, "The checkout is exactly the commit: 5 files\n"))

    def test_a_filter_in_the_settings_of_git(self):
        self.git("config", "filter.planted.smudge", "sed s/^/PLANTED/")
        self.git("config", "filter.planted.clean", "sed s/^PLANTED//")
        (self.root / ".git/info").mkdir(exist_ok=True)
        (self.root / ".git/info/attributes").write_text("*.rs filter=planted\n")
        self.write_out_again()
        self.assertTrue((self.root / "engine/src/lib.rs").read_text().startswith("PLANTED"))
        self.refused("engine/src/lib.rs", "other bytes")

    def test_line_endings(self):
        with self.subTest(where="settings"):
            (self.root / ".git/info").mkdir(exist_ok=True)
            (self.root / ".git/info/attributes").write_text("*.rs text eol=crlf\n")
            self.write_out_again()
            self.assertEqual((self.root / "engine/src/lib.rs").read_bytes(), b"one\r\ntwo\r\n")
            self.refused("engine/src/lib.rs", "other bytes")
        with self.subTest(where="commit"):
            self.make("sha256")
            (self.root / ".gitattributes").write_text("*.rs text eol=crlf\n")
            self.commit()
            self.write_out_again()
            self.refused("engine/src/lib.rs", "other bytes")

    def test_attributes_that_change_no_file(self):
        (self.root / ".gitattributes").write_text("graph.json merge=synthetic\n")
        self.commit()
        self.assertEqual(self.compare()[0], 0)

    def test_ignored_files(self):
        (self.root / "engine/build.log").write_text("x")
        self.refused("engine/build.log", "not in the commit")
        (self.root / "target").mkdir()
        (self.root / "target/x").write_text("x")
        self.refused("target", "a folder that the commit does not have")

    def test_folders_that_git_never_shows(self):
        (self.root / "engine/empty").mkdir()
        self.refused("engine/empty", "a folder that the commit does not have")

    def test_a_changed_mode(self):
        self.git("config", "core.fileMode", "false")
        (self.root / "run").chmod(0o644)
        (self.root / "engine/src/lib.rs").chmod(0o755)
        self.refused("run", "another mode")
        self.refused("engine/src/lib.rs", "another mode")

    def test_links(self):
        (self.root / "link").unlink()
        (self.root / "link").symlink_to("/etc/passwd")
        self.refused("link", "other bytes", unnoticed=False)
        # Without links, Git writes the target as text, and finds that right.
        (self.root / "link").unlink()
        self.git("config", "core.symlinks", "false")
        self.git("checkout", "--", "link")
        self.assertFalse((self.root / "link").is_symlink())
        self.refused("link", "another kind of file")
        lib = self.root / "engine/src/lib.rs"
        same = self.root.parent / "same"
        same.write_bytes(lib.read_bytes())
        lib.unlink()
        lib.symlink_to(same)
        self.refused("engine/src/lib.rs", "another kind of file", unnoticed=False)

    def test_a_linked_folder(self):
        (self.root / "engine").rename(self.root.parent / "engine")
        (self.root / "engine").symlink_to(self.root.parent / "engine")
        self.refused("engine", "not in the commit", unnoticed=False)
        self.refused("engine/src/lib.rs", "missing", unnoticed=False)

    def test_a_folder_of_git_inside(self):
        """Only the one at the top is left out."""
        (self.root / "engine/.git").mkdir()
        (self.root / "engine/.git/x").write_text("x")
        self.refused("engine/.git", "a folder that the commit does not have", unnoticed=False)

    def test_replaced_objects(self):
        """`git replace` shows another commit under the same name, and git itself then finds nothing wrong."""
        first = self.head
        (self.root / "engine/src/lib.rs").write_text("other\n")
        self.commit()
        self.git("replace", first, self.head)
        self.git("update-ref", "refs/heads/main", first)
        self.head = first
        self.refused("engine/src/lib.rs", "other bytes")

    def test_a_program_that_is_missing_stops_the_step(self):
        """As GitHub runs a step with `shell: bash`."""
        for options, code in ((("-eo", "pipefail"), 128), (("-e",), 0)):
            done = subprocess.run(["bash", "--noprofile", "--norc", *options, "-c",
                                   'git cat-file blob "$COMMIT:missing" | python3 -I -S -B - "$PWD" "$COMMIT"'],
                                  cwd=self.root, env={**os.environ, "COMMIT": self.head}, capture_output=True)
            with self.subTest(options=options):
                self.assertEqual(done.returncode, code)  # The second shows why pipefail is needed.

    def test_another_repository_inside(self):
        self.git("update-index", "--add", "--cacheinfo", f"160000,{self.head},inside")
        self.git("commit", "--quiet", "-m", "synthetic")
        self.head = self.git("rev-parse", "HEAD")
        self.refused("inside", "another repository", unnoticed=False)
        (self.root / "inside").mkdir()
        self.refused("inside", "another repository")
        (self.root / "inside").rmdir()
        (self.root / "inside").write_text("x")
        self.refused("inside", "another repository", unnoticed=False)

    def test_changed_missing_and_special_files(self):
        lib = self.root / "engine/src/lib.rs"
        self.git("update-index", "--assume-unchanged", "engine/src/lib.rs")
        lib.write_text("one\ntwO\n")
        self.refused("engine/src/lib.rs", "other bytes")
        lib.unlink()
        self.refused("engine/src/lib.rs", "missing")
        os.mkfifo(lib)
        self.refused("engine/src/lib.rs", "another kind of file")

    def test_which_commit(self):
        for commit in ("HEAD", self.head[:12], ""):
            with self.subTest(commit=commit):
                code, shown = self.compare(commit or "x")
                self.assertEqual((code, shown), (1, "Checkout refused: the full commit is needed\n"))
        self.assertEqual(self.compare("0" * 64), (1, "Checkout refused: CalledProcessError\n"))


if __name__ == "__main__":
    unittest.main()
