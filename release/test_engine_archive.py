# SPDX-License-Identifier: Apache-2.0
import hashlib
import io
import json
from pathlib import Path
import platform
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from release import engine_archive, engine_trial
from release.engine_archive import CAPABLE, PLATFORMS, Refused, folder_name, network_control, pack, unpack
from release.engine_build import INSTALLER
from release.flow.record import engine_blockers
from release.versions import Version

ROOT = Path(__file__).resolve().parents[1]
VERSION = Version.parse("2026.01.09.2-preview.10")
COMMIT = "ab" * 32
ARM, INTEL = PLATFORMS
FOLDER = "cassist-engine-2026.01.09.2-preview.10-linux-arm64"


def inputs(target=ARM):
    return {"cassist-engine": b"\x7fELF\x02\x01\x01" + bytes(11) + bytes([PLATFORMS[target][1], 0]) + b"synthetic",
            "install": b"#!/usr/bin/env python3\n", "LICENSE": b"licence\n", "THIRD-PARTY-NOTICES.txt": b"n" * 512,
            "rust-sbom.json": json.dumps({"commit": COMMIT, "target": target}).encode(),
            engine_archive.PLAYGROUND: b"test-only playground bytes"}


class ArchiveTests(unittest.TestCase):
    def refused(self, data, version=VERSION, commit=COMMIT, target=ARM):
        with self.assertRaises(Refused):
            unpack(data, version, commit, target)

    def test_layout_as_other_programs_see_it(self):
        files = inputs()
        data = pack(files, VERSION, COMMIT, ARM, True)
        self.assertEqual(data, pack(dict(reversed(files.items())), VERSION, COMMIT, ARM, True))
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
            members = archive.getmembers()
            shipped = json.load(archive.extractfile(f"{FOLDER}/release.json"))
        self.assertEqual([(m.name, m.mode, m.isdir(), m.isfile()) for m in members],
                         [(FOLDER, 0o755, True, False),
                          (f"{FOLDER}/cassist-engine", 0o755, False, True),
                          (f"{FOLDER}/install", 0o755, False, True),
                          (f"{FOLDER}/release.json", 0o644, False, True),
                          (f"{FOLDER}/LICENSE", 0o644, False, True),
                          (f"{FOLDER}/THIRD-PARTY-NOTICES.txt", 0o644, False, True),
                          (f"{FOLDER}/rust-sbom.json", 0o644, False, True),
                          (f"{FOLDER}/{engine_archive.PLAYGROUND}", 0o644, False, True)])
        self.assertEqual(folder_name(VERSION, "x86_64-unknown-linux-gnu"), FOLDER.replace("arm64", "amd64"))
        self.assertEqual({(m.uid, m.gid, m.mtime, m.uname, m.gname, m.linkname) for m in members}, {(0, 0, 0, "", "", "")})
        self.assertEqual(shipped, {
            "schema": 1, "version": str(VERSION), "commit": COMMIT, "target": ARM, "network_control": True,
            "installer_sha256": hashlib.sha256(files["install"]).hexdigest(), "sha256": hashlib.sha256(files["cassist-engine"]).hexdigest()})
        self.assertEqual(unpack(data, VERSION, COMMIT, ARM), files)

    def test_the_release_workflow_accepts_it(self):
        for control, blockers in ((True, 0), (False, 1)):
            data = pack(inputs(), VERSION, COMMIT, ARM, control)
            with self.subTest(control=control):
                self.assertEqual(len(engine_blockers(f"{FOLDER}.tar", data, VERSION, COMMIT, ARM)), blockers)

    def test_historical_record_can_still_read_an_archive_without_the_page(self):
        data = pack(inputs(), VERSION, COMMIT, ARM, True)
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
            offset = archive.getmember(f"{FOLDER}/{engine_archive.PLAYGROUND}").offset
        old = data[:offset] + bytes(1024)
        self.assertEqual(engine_blockers(f"{FOLDER}.tar", old, VERSION, COMMIT, ARM), [])
        self.refused(old)  # A fresh build must include the page.

    def test_network_control_is_only_what_the_engine_says(self):
        with tempfile.TemporaryDirectory() as scratch:
            engine = Path(scratch, "engine")

            def says(text, code=0):
                engine.write_text(f'#!/bin/sh\n[ "$*" = "player capabilities" ] || exit 9\necho \'{text}\'\nexit {code}\n')
                engine.chmod(0o755)
                return network_control(engine)

            good = json.dumps(CAPABLE)
            self.assertIs(says(good), True)
            self.assertIs(says(good, 1), False)
            for text in ("", "[]", good.replace("2", "1"), good.replace("2", "3"), good.replace("2", "2.0"),
                         good.replace("true", "false", 1), good.replace('"output": true', '"output": false'),
                         good.replace("true", "1"), good.replace("{", '{"new": true, ', 1), good.replace('"schema": 2, ', "")):
                with self.subTest(text=text):
                    self.assertIs(says(text), False)
            self.assertIs(network_control(Path(scratch, "missing")), False)

    def test_the_trial_uses_the_real_installer(self):
        target = {"aarch64": ARM, "x86_64": INTEL}[platform.machine()]
        installer = (ROOT / INSTALLER).read_bytes()

        def check(installer=installer, promised=True):
            files = {**inputs(target), "install": installer,
                     "cassist-engine": f"#!/bin/sh\necho '{json.dumps(CAPABLE)}'\n".encode()}
            files["release.json"] = engine_archive.release_json(files, VERSION, COMMIT, target, promised)
            with tempfile.TemporaryDirectory() as scratch, patch("builtins.print"):
                for name, mode in engine_archive.MODES.items():
                    Path(scratch, name).write_bytes(files[name])
                    Path(scratch, name).chmod(mode)
                engine_trial.check_folder(Path(scratch))

        check()
        for change, reason in (({"promised": False}, "release.json says False"),
                               ({"installer": b"#!/bin/sh\nexit 1\n"}, "exit 1"),
                               ({"installer": b"#!/bin/sh\nexit 0\n"}, "did not notice")):
            with self.subTest(reason=reason), self.assertRaisesRegex(engine_trial.Refused, reason):
                check(**change)

    def test_any_changed_byte_is_refused(self):
        data = pack(inputs(), VERSION, COMMIT, ARM, True)
        # Structural unpack has no reference copy for these payloads. The CLI
        # separately checks the playground against the checkout.
        free = [range(at, at + len(text)) for text in (b"licence\n", b"n" * 512, inputs()[engine_archive.PLAYGROUND])
                for at in [data.index(text)]]
        for position in range(len(data)):
            if not any(position in part for part in free):
                changed = bytearray(data)
                changed[position] ^= 1
                with self.subTest(position=position):
                    with self.assertRaises((ValueError, KeyError)):
                        unpack(bytes(changed), VERSION, COMMIT, ARM)

    def test_refuses_other_lengths_and_identities(self):
        data = pack(inputs(), VERSION, COMMIT, ARM, True)
        for changed in (b"", data[:-1], data[:-512], data + bytes(512), data + data):
            self.refused(changed)
        self.refused(data, version=Version.parse("2026.01.09.2"))
        self.refused(data, commit="ba" * 32)
        self.refused(data, target=INTEL)

    def test_refuses_unexpected_input(self):
        good = inputs()
        for change in ({"extra": b"x"}, {"install": b""}, {"release.json": b"{}"}, {"LICENSE": b""}, {"cassist-engine": b"#!/bin/sh"},
                       {"cassist-engine": inputs(INTEL)["cassist-engine"]}, {"rust-sbom.json": b"{}"}):
            with self.subTest(change=change), self.assertRaises(Refused):
                pack({**good, **change}, VERSION, COMMIT, ARM, True)
        for missing in ("LICENSE", engine_archive.PLAYGROUND):
            with self.subTest(missing=missing), self.assertRaises(Refused):
                pack({name: data for name, data in good.items() if name != missing}, VERSION, COMMIT, ARM, True)
        with patch.object(engine_archive, "MAX_FILE", 511), self.assertRaisesRegex(Refused, "too large"):
            pack(good, VERSION, COMMIT, ARM, True)
        for commit in (COMMIT[:40], COMMIT.upper(), COMMIT + "\n"):
            files = {**good, "rust-sbom.json": json.dumps({"commit": commit, "target": ARM}).encode()}
            with self.subTest(commit=commit), self.assertRaises(Refused):
                pack(files, VERSION, commit, ARM, True)

    def test_command_never_replaces_a_file_or_takes_a_link(self):
        with tempfile.TemporaryDirectory() as scratch:
            source, output = Path(scratch, "in"), Path(scratch, "out")
            source.mkdir()
            output.mkdir()
            for name in engine_archive.BUILD_INPUTS:
                (source / name).write_bytes(inputs()[name])

            def run(action="pack"):
                return subprocess.run([sys.executable, "-I", "-S", "-B", ROOT / "release/engine_archive.py", action, "--version",
                                       str(VERSION), "--commit", COMMIT, "--target", ARM, "--input", source,
                                       "--output", output], cwd=ROOT, capture_output=True, text=True)

            first, again, check = run(), run(), run("check")
            self.assertEqual((first.returncode, again.returncode, check.returncode), (0, 1, 0), first.stderr)
            self.assertIn("exists already", again.stderr)
            self.assertEqual(first.stdout, check.stdout)
            path = output / f"{FOLDER}.tar"
            data = path.read_bytes()
            self.assertEqual(json.loads(first.stdout)["sha256"], hashlib.sha256(data).hexdigest())
            with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
                page = archive.extractfile(f"{FOLDER}/{engine_archive.PLAYGROUND}").read()
            self.assertIn(b"connect-src 'none'", page)
            self.assertIn(b"discover capabilities", page)
            path.write_bytes(data.replace(b"Offline playground", b"Changed playground", 1))
            changed = run("check")
            self.assertEqual(changed.returncode, 1)
            self.assertIn("playground does not match the checkout", changed.stderr)
            path.unlink()
            self.assertEqual(run().returncode, 0)
            self.assertEqual(path.read_bytes(), data)
            path.unlink()
            (source / "extra").write_bytes(b"x")
            self.assertEqual(run().returncode, 1)
            (source / "extra").unlink()
            (source / "LICENSE").unlink()
            (source / "LICENSE").symlink_to(source / "rust-sbom.json")
            self.assertEqual(run().returncode, 1)
            self.assertFalse(path.exists())


if __name__ == "__main__":
    unittest.main()
