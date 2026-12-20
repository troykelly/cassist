# SPDX-License-Identifier: Apache-2.0
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from release.ha_app import checkout_identity, export
from release.versions import Version


class HomeAssistantCandidateTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.parent = Path(self.scratch.name).resolve()
        self.checkout = self.parent / "checkout"
        self.checkout.mkdir()
        self.commit = "a" * 64
        self.version = Version.parse("2026.12.20.1-preview.2")

    def export_at(self, path):
        export(path, self.checkout, self.version, self.commit)

    def test_exact_layout_deterministic_version_and_digests(self):
        out, again = self.parent / "first", self.parent / "again"
        self.export_at(out)
        self.export_at(again)
        self.assertEqual(sorted(str(p.relative_to(out)) for p in out.rglob("*")),
                         ["candidate.json", "cassist", "cassist/config.json", "repository.json"])
        manifest = json.loads((out / "candidate.json").read_bytes())
        self.assertEqual(manifest["commit"], self.commit)
        self.assertEqual(manifest["app_version"], str(self.version))
        self.assertEqual(manifest["channel"], "preview")
        self.assertEqual(manifest["release_rights"], "blocked")
        self.assertIs(manifest["installable"], False)
        for name, digest in manifest["sha256"].items():
            data = (out / name).read_bytes()
            self.assertEqual(hashlib.sha256(data).hexdigest(), digest)
            self.assertEqual(data, (again / name).read_bytes())
        self.assertEqual((out / "candidate.json").read_bytes(), (again / "candidate.json").read_bytes())
        app = json.loads((out / "cassist/config.json").read_bytes())
        self.assertEqual(set(app), {"name", "slug", "description", "version", "arch", "boot"})
        self.assertEqual(app["version"], str(self.version))
        self.assertEqual(app["arch"], ["amd64", "aarch64"])
        self.assertEqual(app["slug"], "cassist")
        self.assertEqual(app["boot"], "manual")
        self.assertEqual(out.stat().st_mode & 0o777, 0o700)
        self.assertEqual((out / "candidate.json").stat().st_mode & 0o777, 0o600)

    def test_reject_existing_output_and_unsafe_paths(self):
        out = self.parent / "exists"
        out.mkdir()
        with self.assertRaises(FileExistsError):
            self.export_at(out)
        symlink = self.parent / "alias"
        symlink.symlink_to(out, target_is_directory=True)
        with self.assertRaises(FileExistsError):
            self.export_at(symlink)
        shared = self.parent / "shared"
        shared.mkdir()
        shared.chmod(0o755)
        for bad in (Path("relative"), self.parent / ".." / "escape", self.checkout / "inside",
                    symlink / "through", shared / "not-private"):
            with self.subTest(path=bad), self.assertRaises(ValueError):
                self.export_at(bad)
        self.assertEqual(list(out.iterdir()), [])

    def test_reject_unbound_identity(self):
        for bad in ("a" * 39, "A" * 40, "HEAD", "a" * 40 + "\n"):
            out = self.parent / "not-created"
            with self.subTest(commit=bad), self.assertRaises(ValueError):
                export(out, self.checkout, self.version, bad)
            self.assertFalse(out.exists())

    def test_fsync_failure_leaves_partial_private_output_without_receipt(self):
        out = self.parent / "partial"
        with patch("release.ha_app.os.fsync", side_effect=OSError("synthetic sync failure")):
            with self.assertRaises(OSError):
                self.export_at(out)
        self.assertEqual(out.stat().st_mode & 0o777, 0o700)
        self.assertTrue((out / "repository.json").is_file())
        self.assertFalse((out / "candidate.json").exists())
        prior = (out / "repository.json").read_bytes()
        with self.assertRaises(FileExistsError):
            self.export_at(out)
        self.assertEqual((out / "repository.json").read_bytes(), prior)

    def test_checkout_identity_uses_exact_head_and_explicit_untracked_status(self):
        def git(*args):
            return subprocess.check_output(["git", "-C", str(self.checkout), *args], stderr=subprocess.DEVNULL)
        git("init", "--quiet")
        git("config", "user.name", "Synthetic fixture")
        git("config", "user.email", "synthetic@example.invalid")
        git("config", "commit.gpgsign", "false")
        tracked = self.checkout / "fixture.txt"
        tracked.write_text("synthetic\n")
        git("add", "fixture.txt")
        git("commit", "--quiet", "-m", "synthetic")
        head = git("rev-parse", "HEAD").decode("ascii").strip()
        checkout_identity(self.checkout, head)
        with self.assertRaises(ValueError):
            checkout_identity(self.checkout, self.commit)
        tracked.write_text("changed\n")
        with self.assertRaises(ValueError):
            checkout_identity(self.checkout, head)
        tracked.write_text("synthetic\n")
        git("config", "status.showUntrackedFiles", "no")
        (self.checkout / "untracked").write_text("new\n")
        with self.assertRaises(ValueError):
            checkout_identity(self.checkout, head)
