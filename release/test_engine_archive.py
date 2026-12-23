# SPDX-License-Identifier: Apache-2.0
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from release import engine_archive
from release.engine_archive import PLATFORMS, Refused, folder_name, pack, unpack
from release.versions import Version

ROOT = Path(__file__).resolve().parents[1]
VERSION = Version.parse("2026.01.09.2-preview.10")
COMMIT = "ab" * 32
ARM, INTEL = PLATFORMS
FOLDER = "cassist-engine-2026.01.09.2-preview.10-linux-arm64"


def inputs(target=ARM):
    return {"cassist-engine": b"\x7fELF\x02\x01\x01" + bytes(11) + bytes([PLATFORMS[target][1], 0]) + b"synthetic",
            "LICENSE": b"licence\n", "THIRD-PARTY-NOTICES.txt": b"n" * 512,
            "rust-sbom.json": json.dumps({"commit": COMMIT, "target": target}).encode()}


class ArchiveTests(unittest.TestCase):
    def refused(self, data, version=VERSION, commit=COMMIT, target=ARM):
        with self.assertRaises(Refused):
            unpack(data, version, commit, target)

    def test_layout_as_other_programs_see_it(self):
        files = inputs()
        data = pack(files, VERSION, COMMIT, ARM)
        self.assertEqual(data, pack(dict(reversed(files.items())), VERSION, COMMIT, ARM))
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
            members = archive.getmembers()
            shipped = json.load(archive.extractfile(f"{FOLDER}/release.json"))
        self.assertEqual([(m.name, m.mode, m.isdir(), m.isfile()) for m in members],
                         [(FOLDER, 0o755, True, False),
                          (f"{FOLDER}/cassist-engine", 0o755, False, True),
                          (f"{FOLDER}/release.json", 0o644, False, True),
                          (f"{FOLDER}/LICENSE", 0o644, False, True),
                          (f"{FOLDER}/THIRD-PARTY-NOTICES.txt", 0o644, False, True),
                          (f"{FOLDER}/rust-sbom.json", 0o644, False, True)])
        self.assertEqual(folder_name(VERSION, "x86_64-unknown-linux-gnu"), FOLDER.replace("arm64", "amd64"))
        self.assertEqual({(m.uid, m.gid, m.mtime, m.uname, m.gname, m.linkname) for m in members}, {(0, 0, 0, "", "", "")})
        self.assertEqual(shipped, {
            "schema": 1, "version": str(VERSION), "commit": COMMIT, "target": ARM, "network_control": False,
            "installer_sha256": None, "sha256": hashlib.sha256(files["cassist-engine"]).hexdigest()})
        self.assertEqual(unpack(data, VERSION, COMMIT, ARM), files)

    def test_any_changed_byte_is_refused(self):
        data = pack(inputs(), VERSION, COMMIT, ARM)
        # The contents of notices and licence have no second record inside the archive.
        free = [range(at, at + len(text)) for text in (b"licence\n", b"n" * 512) for at in [data.index(text)]]
        for position in range(len(data)):
            if not any(position in part for part in free):
                changed = bytearray(data)
                changed[position] ^= 1
                with self.subTest(position=position):
                    with self.assertRaises(ValueError):
                        unpack(bytes(changed), VERSION, COMMIT, ARM)

    def test_refuses_other_lengths_and_identities(self):
        data = pack(inputs(), VERSION, COMMIT, ARM)
        for changed in (b"", data[:-1], data[:-512], data + bytes(512), data + data):
            self.refused(changed)
        self.refused(data, version=Version.parse("2026.01.09.2"))
        self.refused(data, commit="ba" * 32)
        self.refused(data, target=INTEL)

    def test_refuses_unexpected_input(self):
        good = inputs()
        for change in ({"install": b"x"}, {"release.json": b"{}"}, {"LICENSE": b""}, {"cassist-engine": b"#!/bin/sh"},
                       {"cassist-engine": inputs(INTEL)["cassist-engine"]}, {"rust-sbom.json": b"{}"}):
            with self.subTest(change=change), self.assertRaises(Refused):
                pack({**good, **change}, VERSION, COMMIT, ARM)
        with self.assertRaises(Refused):
            pack({name: data for name, data in good.items() if name != "LICENSE"}, VERSION, COMMIT, ARM)
        with patch.object(engine_archive, "MAX_FILE", 511), self.assertRaisesRegex(Refused, "too large"):
            pack(good, VERSION, COMMIT, ARM)
        for commit in (COMMIT[:40], COMMIT.upper(), COMMIT + "\n"):
            files = {**good, "rust-sbom.json": json.dumps({"commit": commit, "target": ARM}).encode()}
            with self.subTest(commit=commit), self.assertRaises(Refused):
                pack(files, VERSION, commit, ARM)

    def test_command_never_replaces_a_file_or_takes_a_link(self):
        with tempfile.TemporaryDirectory() as scratch:
            source, output = Path(scratch, "in"), Path(scratch, "out")
            source.mkdir()
            output.mkdir()
            for name, data in inputs().items():
                (source / name).write_bytes(data)

            def run(action="pack"):
                return subprocess.run([sys.executable, "-B", "-m", "release.engine_archive", action, "--version",
                                       str(VERSION), "--commit", COMMIT, "--target", ARM, "--input", source,
                                       "--output", output], cwd=ROOT, capture_output=True, text=True)

            first, again, check = run(), run(), run("check")
            self.assertEqual((first.returncode, again.returncode, check.returncode), (0, 1, 0), first.stderr)
            self.assertIn("exists already", again.stderr)
            self.assertEqual(first.stdout, check.stdout)
            path = output / f"{FOLDER}.tar"
            self.assertEqual(json.loads(first.stdout)["sha256"], hashlib.sha256(path.read_bytes()).hexdigest())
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
