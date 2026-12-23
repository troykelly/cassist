# SPDX-License-Identifier: Apache-2.0
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

from release import ha_integration
from release.ha_integration import ASSET, Refused, files_at, package, write_new
from release.versions import Version

ROOT = Path(__file__).resolve().parents[1]
STABLE = Version.parse("2026.01.09.2")
PREVIEW = Version.parse("2026.01.09.2-preview.10")
MANIFEST = json.dumps({"domain": "cassist", "version": "0.0.0"})
FILES = {
    "LICENSES/Apache-2.0.txt": "synthetic licence\n",
    "custom_components/cassist/__init__.py": "",
    "custom_components/cassist/config_flow.py": "",
    "custom_components/cassist/manifest.json": MANIFEST,
    "custom_components/cassist/translations/en.json": "{}",
    "custom_components/cassist/tests/test_synthetic.py": "",
    "custom_components/cassist/AGENTS.md": "",
    "custom_components/cassist/brand/icon@2x.png": "synthetic image",
}


class PackageTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        # In a commit hook, Git names the real repository in these. Never commit there.
        clean = {name: value for name, value in os.environ.items() if not name.startswith("GIT_")}
        environment = patch.dict(os.environ, clean, clear=True)
        environment.start()
        self.addCleanup(environment.stop)

    def git(self, *args):
        return subprocess.check_output(["git", "-C", str(self.root), *args], stderr=subprocess.DEVNULL)

    def commit(self, changes=None, remove=()):
        if not (self.root / ".git").exists():
            self.git("init", "--quiet", "--object-format=sha256")
        for name, text in {**FILES, **(changes or {})}.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        for name in remove:
            (self.root / name).unlink()
        self.git("add", "--all")
        self.git("-c", "user.name=Synthetic", "-c", "user.email=synthetic@example.invalid",
                 "-c", "commit.gpgsign=false", "commit", "--quiet", "--allow-empty", "-m", "synthetic")
        return self.git("rev-parse", "HEAD").decode().strip()

    def test_this_repository(self):
        head = subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "HEAD"]).decode().strip()
        files = files_at(ROOT, head)
        data = package(files, STABLE)
        self.assertEqual(data, package(dict(reversed(files.items())), STABLE))
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            self.assertIsNone(archive.testzip())
            names = archive.namelist()
            self.assertEqual(names, sorted(files))
            self.assertEqual({(m.date_time, m.external_attr, m.compress_type) for m in archive.infolist()},
                             {((1980, 1, 1, 0, 0, 0), 0o100644 << 16, zipfile.ZIP_STORED)})
            shipped = json.loads(archive.read("manifest.json"))
            self.assertEqual(archive.read("LICENSE"), (ROOT / "LICENSES/Apache-2.0.txt").read_bytes())
        self.assertFalse([name for name in names if name.startswith("tests/") or name.endswith((".md", ".txt"))])
        self.assertIn("media_player.py", names)
        self.assertEqual({**shipped, "version": "0.0.0"}, json.loads(files["manifest.json"]))
        self.assertEqual(shipped["version"], "2026.109.2")

    def test_marketplace_file_names_this_package(self):
        # Without zip_release, HACS would install the unreleased main branch.
        marketplace = json.loads((ROOT / "hacs.json").read_text())
        self.assertEqual(marketplace["filename"], ASSET)
        self.assertIs(marketplace["zip_release"], True)
        self.assertIs(marketplace["hide_default_branch"], True)
        self.assertEqual(marketplace["homeassistant"], "2026.10.4")  # the oldest version tested

    def test_preview_version(self):
        with zipfile.ZipFile(io.BytesIO(package(files_at(self.root, self.commit()), PREVIEW))) as archive:
            self.assertEqual(json.loads(archive.read("manifest.json"))["version"], "2026.109.2-preview.10")

    def test_commit_decides_not_the_working_copy(self):
        commit = self.commit()
        expected = files_at(self.root, commit)
        (self.root / "custom_components/cassist/__init__.py").write_text("changed")
        (self.root / "custom_components/cassist/new.bin").write_text("untracked")
        self.assertEqual(files_at(self.root, commit), expected)
        self.assertEqual(set(expected), {"LICENSE", "__init__.py", "config_flow.py", "manifest.json",
                                         "translations/en.json", "brand/icon@2x.png"})

    def test_ignores_replaced_objects(self):
        commit = self.commit()
        expected = files_at(self.root, commit)
        other = self.commit({"custom_components/cassist/__init__.py": "replaced"})
        self.git("replace", commit, other)
        self.assertEqual(files_at(self.root, commit), expected)

    def test_refuses_undecided_missing_and_linked_files(self):
        base = "custom_components/cassist/"
        for name in ("notes.md", "extra/module.py", "key.json", "Upper.py"):
            with self.subTest(name=name), self.assertRaisesRegex(Refused, "undecided file"):
                files_at(self.root, self.commit({base + name: "x"}))
            (self.root / base / name).unlink()
        with self.assertRaisesRegex(Refused, "missing"):
            files_at(self.root, self.commit(remove=["LICENSES/Apache-2.0.txt"]))
        with self.assertRaisesRegex(Refused, "missing"):
            files_at(self.root, self.commit(remove=["custom_components/cassist/config_flow.py"]))
        with patch.object(ha_integration, "MAX_BYTES", 10), self.assertRaisesRegex(Refused, "too large"):
            files_at(self.root, self.commit())
        self.commit()
        (self.root / base / "link.py").symlink_to("__init__.py")
        with self.assertRaisesRegex(Refused, "not a regular file"):
            files_at(self.root, self.commit())

    def test_refuses_other_names_for_a_commit(self):
        commit = self.commit()
        tree = self.git("rev-parse", "HEAD^{tree}").decode().strip()
        for name in ("HEAD", commit[:12], commit.upper(), commit + "\n"):
            with self.subTest(name=name), self.assertRaises(Refused):
                files_at(self.root, name)
        for name in (tree, "0" * 64):
            with self.subTest(name=name), self.assertRaisesRegex(Refused, "no such commit"):
                files_at(self.root, name)

    def test_refuses_a_manifest_that_already_has_a_version(self):
        for manifest in ({"domain": "cassist", "version": "2026.1.1"}, {"domain": "cassist"},
                         {"domain": "other", "version": "0.0.0"}):
            with self.subTest(manifest=manifest), self.assertRaises(Refused):
                package({"manifest.json": json.dumps(manifest).encode()}, STABLE)

    def test_never_replaces_a_file(self):
        path = self.root / ASSET
        write_new(path, b"first")
        with self.assertRaisesRegex(Refused, "exists already"):
            write_new(path, b"second")
        self.assertEqual(path.read_bytes(), b"first")

    def test_failed_write_leaves_no_file(self):
        path = self.root / ASSET
        with patch.object(ha_integration.os, "fsync", side_effect=OSError), self.assertRaises(OSError):
            write_new(path, b"first")
        self.assertFalse(path.exists())
        write_new(path, b"second")

    def test_command_line(self):
        head = subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "HEAD"]).decode().strip()

        def run(version, commit):
            return subprocess.run([sys.executable, "-B", "-m", "release.ha_integration", "--version", version,
                                   "--commit", commit, "--output", str(self.root)],
                                  cwd=ROOT, capture_output=True, text=True)

        for version, commit, reason in (("2026.1.9.2", head, "the version must be"),
                                        (str(STABLE), "0" * len(head), "no such commit")):
            with self.subTest(reason=reason):
                result = run(version, commit)
                self.assertEqual((result.returncode, result.stdout), (1, ""))
                self.assertIn(reason, result.stderr)
        self.assertFalse((self.root / ASSET).exists())
        result = run(str(STABLE), head)
        self.assertEqual((result.returncode, result.stderr), (0, ""))
        self.assertEqual(json.loads(result.stdout)["integration_version"], "2026.109.2")
        self.assertEqual((self.root / ASSET).read_bytes(), package(files_at(ROOT, head), STABLE))
        self.assertEqual(run(str(STABLE), head).returncode, 1)


if __name__ == "__main__":
    unittest.main()
