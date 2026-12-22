# SPDX-License-Identifier: Apache-2.0
from contextlib import redirect_stderr, redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import signal
import struct
import subprocess
import sys
import tarfile
import tempfile
import traceback
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from release.rights import _arm64_archive as arm_archive
from release.rights import ha_client
from release.rights import link
from release.rights.link import (ACTIVATION_WITNESS, CORE, RING, SOURCE, ActivationReceiptRefused, CleanupUnconfirmed,
                                 Refused, activation_harness, archive, cleanup_activation, collect_activation,
                                 eligible_exec_pass, executable_snapshot, gnu_build_id, native, native_inputs, open_executable, outputs,
                                 player_pass, player_stopped, private_build_directory, read_arm64_executable, run_runtime, runtime_pass)

GNU = "aarch64-unknown-linux-gnu"
DARWIN = "x86_64-apple-darwin"


def elf(machine=183, kind=1):
    header = bytearray(64)
    header[:7] = b"\x7fELF\x02\x01\x01"
    struct.pack_into("<HHI", header, 16, kind, machine, 1)
    return bytes(header)


def macho(cpu=0x01000007, kind=1, commands=b"", count=0):
    return struct.pack("<8I", 0xFEEDFACF, cpu, 0, kind, count, len(commands), 0, 0) + commands


def ar_entry(name, data):
    header = name.ljust(16) + b"0".ljust(12) + b"0".ljust(6) + b"0".ljust(6)
    header += b"644".ljust(8) + str(len(data)).encode().ljust(10) + b"`\n"
    return header + data + (b"\n" if len(data) % 2 else b"")


def bsd_entry(name, data):
    aligned = name + b"\0" * ((-len(name)) % 4)
    return ar_entry(f"#1/{len(aligned)}".encode(), aligned + data)


class ArchiveTests(unittest.TestCase):
    def test_gnu_short_and_long_members(self):
        one, two = elf(), elf() + b"extra"
        blob = (b"!<arch>\n" + ar_entry(b"/", b"symbol-index") +
                ar_entry(b"//", b"long-object-filename.o/\n") +
                ar_entry(b"a.o/", one) + ar_entry(b"/0", two))
        expected = hashlib.sha256(hashlib.sha256(one).digest() + hashlib.sha256(two).digest()).hexdigest()
        self.assertEqual(archive(blob, GNU), (2, expected))

    def test_bsd_extended_members(self):
        obj = macho()
        blob = b"!<arch>\n" + bsd_entry(b"__.SYMDEF SORTED", b"index") + bsd_entry(b"really-long-object.o", obj)
        self.assertEqual(archive(blob, DARWIN), (1, hashlib.sha256(hashlib.sha256(obj).digest()).hexdigest()))

    def test_reject_bad_archive_metadata_and_members(self):
        magic = b"!<arch>\n"
        symbol = ar_entry(b"/", b"index")
        obj = ar_entry(b"a.o/", elf())
        good = magic + symbol + obj
        for invalid in (b"!<thin>\n" + good[8:], good[:-1], good + b"junk", magic + obj,
                        magic + symbol, magic + symbol + symbol + obj, good + obj,
                        magic + symbol + ar_entry(b"../a.o/", elf()),
                        magic + symbol + bsd_entry(b"/tmp/a.o", elf()),
                        magic + symbol + ar_entry(b"/99", elf()),
                        magic + symbol + ar_entry(b"//", b"../bad.o/\n") + ar_entry(b"/0", elf()),
                        magic + symbol + ar_entry(b"//", b"good.o/\n") + ar_entry(b"/1", elf()),
                        magic + symbol + ar_entry(b"//", b"good.o/\n") + ar_entry(b"//", b"b.o/\n") + obj,
                        magic + symbol + ar_entry(b"a.o/", elf(machine=62)),
                        magic + symbol + ar_entry(b"a.o/", elf(kind=2)),
                        magic + symbol + ar_entry(b"a.o/", b"not native"),
                        magic + symbol + ar_entry(b"a.o/", elf() + b"x")[:-1] + b"X",
                        magic + symbol + obj[:48] + b"9999999999" + obj[58:]):
            with self.subTest(blob=invalid[:32]), self.assertRaises(Refused):
                archive(invalid, GNU)


class PrivateArm64ArchiveTests(unittest.TestCase):
    def encoded(self, payload):
        out = io.BytesIO()
        arm_archive.write_archive(io.BytesIO(payload), out, len(payload), hashlib.sha256(payload).hexdigest())
        return out.getvalue()

    def test_canonical_wire_bytes_and_independent_tar_interop(self):
        payload = b"exact binary bytes"
        expected = self.encoded(payload)
        self.assertEqual(self.encoded(payload), expected)
        self.assertEqual(len(expected), 2048)
        self.assertEqual(expected[:14], b"cassist-engine")
        self.assertEqual(expected[512:512 + len(payload)], payload)
        self.assertEqual(expected[512 + len(payload):], bytes(1536 - len(payload)))
        with tarfile.open(fileobj=io.BytesIO(expected), mode="r:") as tar:
            self.assertEqual(tar.getnames(), ["cassist-engine"])
            member = tar.getmembers()[0]
            self.assertTrue(member.isfile())
            self.assertEqual((member.size, member.mode, member.uid, member.gid, member.mtime,
                              member.uname, member.gname, member.linkname),
                             (len(payload), 0o755, 0, 0, 0, "", "", ""))
        self.assertEqual(arm_archive.readback(io.BytesIO(expected), len(payload), hashlib.sha256(payload).hexdigest()),
                         (len(expected), hashlib.sha256(expected).hexdigest()))

    def test_readback_rejects_metadata_payload_padding_and_extra_bytes(self):
        payload = b"abc"
        archive_bytes = self.encoded(payload)
        sha = hashlib.sha256(payload).hexdigest()
        for offset in (0, 99, 103, 108, 116, 128, 139, 148, 156, 157, 257, 265, 499, 512, 515, 1024, 2047):
            corrupt = bytearray(archive_bytes)
            corrupt[offset] ^= 1
            with self.subTest(offset=offset), self.assertRaises(arm_archive.Refused):
                arm_archive.readback(io.BytesIO(corrupt), len(payload), sha)
        for invalid in (archive_bytes[:-1], archive_bytes[:514], archive_bytes + b"\0", archive_bytes * 2):
            with self.assertRaises(arm_archive.Refused):
                arm_archive.readback(io.BytesIO(invalid), len(payload), sha)
        reordered = bytearray(archive_bytes)
        reordered[156] = ord("2")  # Link, with a valid recomputed tar checksum.
        checksum = sum(reordered[:148]) + 256 + sum(reordered[156:512])
        reordered[148:156] = f"{checksum:06o}\0 ".encode()
        with self.assertRaises(arm_archive.Refused):
            arm_archive.readback(io.BytesIO(reordered), len(payload), sha)

    def test_bounded_writer_checks_short_extra_digest_and_write_errors(self):
        payload = b"x" * (arm_archive.CHUNK + 17)
        sha = hashlib.sha256(payload).hexdigest()

        class Bounded(io.BytesIO):
            def read(self, size=-1):
                if not 0 < size <= arm_archive.CHUNK:
                    raise AssertionError("unbounded read")
                return super().read(size)

        out = io.BytesIO()
        arm_archive.write_archive(Bounded(payload), out, len(payload), sha)
        self.assertEqual(arm_archive.readback(Bounded(out.getvalue()), len(payload), sha)[0], len(out.getvalue()))
        for source, size, digest in ((payload[:-1], len(payload), sha), (payload + b"x", len(payload), sha),
                                     (payload, len(payload), "0" * 64), (b"", 0, sha),
                                     (b"", arm_archive.MAX_BINARY + 1, sha)):
            with self.assertRaises(arm_archive.Refused):
                arm_archive.write_archive(Bounded(source), io.BytesIO(), size, digest)
        with self.assertRaises(arm_archive.Refused):
            arm_archive.write_archive(Bounded(payload), SimpleNamespace(write=lambda data: len(data) - 1), len(payload), sha)

    def test_held_postlink_input_must_match_path_including_cargo_hardlinks(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            path = root / "cassist-engine"
            path.write_bytes(b"observed")
            path.chmod(0o700)
            with open_executable(path) as source:
                self.assertEqual(read_arm64_executable(source, path)[0], b"observed")
                os.link(path, root / "link")
                self.assertEqual(read_arm64_executable(source, path)[1][5], 2)
                (root / "link").unlink()
                path.rename(root / "original")
                path.write_bytes(b"observed")
                path.chmod(0o700)
                with self.assertRaises(Refused):
                    read_arm64_executable(source, path)

    @unittest.skipUnless(sys.platform == "linux", "Linux anonymous archive")
    def test_anonymous_success_and_interruptions_never_leave_or_replace_files(self):
        payload = b"abc"
        sha = hashlib.sha256(payload).hexdigest()
        result = arm_archive.readback(io.BytesIO(self.encoded(payload)), len(payload), sha)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            foreign = root / "cassist-engine.tar"
            foreign.write_bytes(b"do not overwrite")
            observed_fds = []

            def interrupted_write(source, writer, size, digest):
                observed_fds.append(writer.fileno())
                writer.write(b"partial")
                raise KeyboardInterrupt()

            with patch.object(arm_archive, "write_archive", side_effect=interrupted_write), self.assertRaises(KeyboardInterrupt):
                arm_archive.verify_private_archive(root, io.BytesIO(payload), len(payload), sha)

            def interrupted_read(archive, *args):
                observed_fds.append(archive.fileno())
                self.assertEqual(os.fstat(archive.fileno()).st_nlink, 0)
                archive.read(1)
                raise OSError("injected read error")

            with patch.object(arm_archive, "readback", side_effect=interrupted_read), self.assertRaises(OSError):
                arm_archive.verify_private_archive(root, io.BytesIO(payload), len(payload), sha)
            for fd in observed_fds:
                with self.assertRaises(OSError):
                    os.fstat(fd)
            self.assertEqual(arm_archive.verify_private_archive(root, io.BytesIO(payload), len(payload), sha), result)
            self.assertEqual(list(root.iterdir()), [foreign])
            self.assertEqual(foreign.read_bytes(), b"do not overwrite")


class NativeTests(unittest.TestCase):
    def test_build_id_note_presence_overlap_and_closed_errors(self):
        ident = b"abcde"
        note = struct.pack("<III", 4, len(ident), 3) + b"GNU\0" + ident + b"\0" * 3
        expected = hashlib.sha256(ident).hexdigest()
        self.assertIsNone(gnu_build_id(note, []))
        self.assertEqual(gnu_build_id(note, [(0, len(note))] * 2), expected)
        with self.assertRaises(Refused):
            gnu_build_id(note * 2, [(0, len(note) * 2)])
        with self.assertRaises(Refused):
            gnu_build_id(note[:-1], [(0, len(note) - 1)])

    def test_elf_dynamic_entries_and_truncation(self):
        hdr = bytearray(elf(kind=3))
        struct.pack_into("<Q", hdr, 32, 64)
        struct.pack_into("<HH", hdr, 54, 56, 2)
        interp = b"loader\0"
        dynamic = struct.pack("<qQqQ", 1, 0, 0, 0)
        first = struct.pack("<II6Q", 3, 0, 176, 0, 0, len(interp), 0, 0)
        second = struct.pack("<II6Q", 2, 0, 176+len(interp), 0, 0, len(dynamic), 0, 0)
        blob = bytes(hdr) + first + second + interp + dynamic
        self.assertEqual(native(blob, GNU), (1, None))
        for truncated in (blob[:-1], bytes(hdr), blob.replace(interp, b"loaderX")):
            with self.assertRaises(Refused):
                native(truncated, GNU)

    def test_macho_thin_executable_and_bounds(self):
        cmd = struct.pack("<6I", 0xC, 32, 24, 0, 0, 0) + b"lib\0\0\0\0\0"
        macos = struct.pack("<6I", 0x32, 24, 1, 0, 0, 0)
        blob = macho(kind=2, commands=cmd+macos, count=2)
        self.assertEqual(native(blob, DARWIN), (1, None))
        legacy = struct.pack("<4I", 0x24, 16, 0, 0)
        self.assertEqual(native(macho(kind=2, commands=cmd+legacy, count=2), DARWIN), (1, None))
        identity = bytes(range(16))
        uuid = struct.pack("<II", 0x1B, 24) + identity
        self.assertEqual(native(macho(kind=2, commands=cmd+macos+uuid, count=3), DARWIN),
                         (1, hashlib.sha256(identity).hexdigest()))
        for invalid in (blob[:-1], macho(kind=1), macho(kind=2, commands=cmd+macos, count=1),
                        macho(cpu=0x0100000C, kind=2, commands=cmd+macos, count=2),
                        b"\xca\xfe\xba\xbe" + blob[4:], macho(kind=2, commands=cmd.replace(b"lib\0\0\0\0\0", b"libxxxxx")+macos, count=2),
                        macho(kind=2, commands=cmd, count=1),
                        macho(kind=2, commands=cmd+macos+legacy, count=3),
                        macho(kind=2, commands=cmd+macos+uuid*2, count=4),
                        macho(kind=2, commands=cmd+macos+struct.pack("<II", 0x1B, 8), count=3),
                        macho(kind=2, commands=cmd+struct.pack("<6I", 0x32, 24, 2, 0, 0, 0), count=2),
                        macho(kind=2, commands=cmd+struct.pack("<6I", 0x32, 24, 1, 0, 0, 3), count=2),
                        macho(kind=2, commands=cmd+struct.pack("<4I", 0x25, 16, 0, 0), count=2)):
            with self.assertRaises(Refused):
                native(invalid, DARWIN)


class ReceiptTests(unittest.TestCase):
    def test_exact_output_selection_rejects_stale_duplicate_or_wrong_paths(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            base = root / "private"
            target = base / GNU / "release"
            out = target / "build/ring/0123/out"
            out.mkdir(parents=True)
            exe, ar = target / "cassist-engine", out / f"lib{CORE}.a"
            exe.write_bytes(b"binary")
            ar.write_bytes(b"archive")
            binary = {"reason":"compiler-artifact", "package_id": f"path+{(root/'engine').as_uri()}#cassist-engine@0.0.0",
                      "target":{"name":"cassist-engine","kind":["bin"],"crate_types":["bin"],"src_path":str(root/"engine/src/main.rs")},
                      "fresh":False,"profile":{"test":False,"opt_level":"3"},"executable":str(exe),"filenames":[str(exe)]}
            ring = {"reason":"build-script-executed","package_id":f"{SOURCE}#{RING}","out_dir":str(out),
                    "linked_paths":[f"native={out}"],"linked_libs":[f"static={CORE}",f"static={CORE}_test"]}
            end = {"reason":"build-finished","success":True}
            def encode(*events):
                return b"\n".join(json.dumps(event).encode() for event in events)
            self.assertEqual(outputs(encode(binary, ring, end), root, base, GNU), (exe, ar))
            for events in ((binary, binary, ring, end), (binary, ring, ring, end), (binary, ring),
                           (binary, ring, dict(end, success=False)), (dict(binary, fresh=True), ring, end),
                           (dict(binary, executable=str(root/"cassist-engine")), ring, end),
                           (binary, dict(ring, package_id="untrusted#ring@0.17.14"), end),
                           (binary, dict(ring, out_dir=str(root)), end),
                           (binary, dict(ring, linked_libs=[f"static={CORE}_test"]), end)):
                with self.assertRaises(Refused):
                    outputs(encode(*events), root, base, GNU)
            ar.unlink()
            ar.symlink_to(exe)
            with self.assertRaises(Refused):
                outputs(encode(binary, ring, end), root, base, GNU)

    def test_activation_selects_one_fresh_engine_and_new_exact_harness(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            base = root / "private"
            release = base / GNU / "release"
            unit = "0123456789abcdef"
            harness = release / f"build/cassist-engine/{unit}/out/lan_service-{unit}"
            harness.parent.mkdir(parents=True)
            harness.touch()
            engine = release / "cassist-engine"
            engine.touch()
            package = f"path+{(root / 'engine').as_uri()}#cassist-engine@0.0.0"

            def artifact(kind, name, source, path):
                return {"reason": "compiler-artifact", "package_id": package,
                        "target": {"name": name, "kind": [kind], "crate_types": ["bin"],
                                   "src_path": str(root / source)},
                        "fresh": kind == "bin", "profile": {"test": kind == "test", "opt_level": "3"},
                        "executable": str(path), "filenames": [str(path)]}

            binary = artifact("bin", "cassist-engine", "engine/src/main.rs", engine)
            test = artifact("test", "lan_service", "engine/tests/lan_service.rs", harness)
            passed = {"reason": "build-finished", "success": True}

            def select(*events):
                return activation_harness(b"\n".join(json.dumps(e).encode() for e in events), root, base, GNU, engine)

            self.assertEqual(select(binary, test, passed), harness)
            normal_profile = {"test": True, "opt_level": "3"}
            harness_profile = {"test": False, "opt_level": "3"}
            old_layout = release / f"deps/lan_service-{unit}"
            wrong_unit = release / f"build/cassist-engine/{'0' * 16}/out/lan_service-{unit}"
            wrong_package = release / f"build/unrelated/{unit}/out/lan_service-{unit}"
            for label, records in (
                ("receipt JSON", ("synthetic raw input",)),
                ("build-finished success", (binary, test)),
                ("executable inventory and package", (binary, binary, test, passed)),
                ("executable inventory and package", (binary, test, test, passed)),
                ("executable inventory and package", (binary, dict(test, package_id="unrelated"), passed)),
                ("normal engine role", (dict(binary, profile=normal_profile), test, passed)),
                ("normal engine path and filenames", (dict(binary, executable=str(harness)), test, passed)),
                ("normal engine freshness", (dict(binary, fresh=False), test, passed)),
                ("integration harness role", (binary, dict(test, profile=harness_profile), passed)),
                ("integration harness executable name", (binary, dict(test, executable=str(engine)), passed)),
                ("integration harness executable name", (binary, dict(test, executable=None), passed)),
                ("integration harness executable name", (binary, dict(test, executable=str(harness) + ".exe"), passed)),
                ("integration harness executable name", (binary, dict(test, executable=str(harness)[:-1] + "F"), passed)),
                ("integration harness unit path", (binary, dict(test, executable=str(old_layout)), passed)),
                ("integration harness unit path", (binary, dict(test, executable=str(wrong_unit)), passed)),
                ("integration harness unit path", (binary, dict(test, executable=str(wrong_package)), passed)),
                ("integration harness filenames", (binary, dict(test, filenames=[str(engine)]), passed)),
                ("integration harness filenames", (binary, dict(test, filenames=[str(harness), str(engine)]), passed)),
                ("integration harness freshness", (binary, dict(test, fresh=True), passed)),
            ):
                with self.subTest(label=label), self.assertRaises(ActivationReceiptRefused) as caught:
                    select(*records)
                self.assertEqual(str(caught.exception), f"activation Cargo {label}")
            # The player's harness has the same checks under its own name.
            player = harness.with_name(f"local_player-{unit}")
            player.touch()
            other = artifact("test", "local_player", "engine/tests/local_player.rs", player)

            def select_player(*events):
                return activation_harness(b"\n".join(json.dumps(e).encode() for e in events), root, base, GNU, engine,
                                          "local_player", "player")

            self.assertEqual(select_player(binary, other, passed), player)
            for label, records in (("integration harness role", (binary, test, passed)),
                                   ("integration harness executable name",
                                    (binary, dict(other, executable=str(harness)), passed)),
                                   ("normal engine freshness", (dict(binary, fresh=False), other, passed))):
                with self.subTest(player=label), self.assertRaises(ActivationReceiptRefused) as caught:
                    select_player(*records)
                self.assertEqual(str(caught.exception), f"player Cargo {label}")
            with self.assertRaisesRegex(ActivationReceiptRefused, "^activation Cargo integration harness role$"):
                select(binary, other, passed)
            harness.unlink()
            with self.assertRaisesRegex(ActivationReceiptRefused, "^activation Cargo integration harness canonical file$"):
                select(binary, test, passed)
            harness.symlink_to(engine)
            with self.assertRaisesRegex(ActivationReceiptRefused, "^activation Cargo integration harness canonical file$"):
                select(binary, test, passed)

    def test_activation_snapshot_detects_changed_bytes_and_identical_replacement(self):
        with tempfile.TemporaryDirectory() as temp:
            exe = Path(temp).resolve() / "cassist-engine"
            exe.write_bytes(b"original")
            exe.chmod(0o700)
            with open_executable(exe) as original:
                expected = executable_snapshot(original, exe)
                exe.write_bytes(b"modified")
                self.assertNotEqual(executable_snapshot(original, exe), expected)
                replacement = exe.with_suffix(".new")
                replacement.write_bytes(b"original")
                replacement.chmod(0o700)
                replacement.replace(exe)
                with self.assertRaises(Refused):
                    executable_snapshot(original, exe)

    def test_activation_snapshot_tracks_hardlink_metadata_without_allowing_drift(self):
        with tempfile.TemporaryDirectory() as temp:
            exe = Path(temp).resolve() / "cassist-engine"
            link = exe.with_suffix(".link")
            exe.write_bytes(b"original")
            exe.chmod(0o700)
            with open_executable(exe) as original:
                before = executable_snapshot(original, exe)
                os.link(exe, link)
                after = executable_snapshot(original, exe)
                self.assertEqual(before[1], after[1])
                self.assertEqual(before[0][:5], after[0][:5])
                self.assertEqual(after[0][5], before[0][5] + 1)
                self.assertNotEqual(before, after)

    def test_activation_requires_native_linux_x64_and_expected_pin(self):
        target, pin = "x86_64-unknown-linux-gnu", "a" * 64
        self.assertTrue(native_inputs(target, pin, pin.encode(), "linux", "x86_64"))
        for args in ((GNU, pin, pin.encode(), "linux", "x86_64"), (target, pin, pin.encode(), "linux", "aarch64"),
                     (target, pin, pin.encode(), "darwin", "x86_64"), (target, None, pin.encode(), "linux", "x86_64"),
                     (target, "b" * 64, pin.encode(), "linux", "x86_64")):
            self.assertFalse(native_inputs(*args))

    def test_activation_accepts_only_one_exact_success(self):
        output = (b"\nrunning 1 test\n" + ACTIVATION_WITNESS + b".\ntest result: ok. 1 passed; 0 failed; 0 ignored; "
                  b"0 measured; 47 filtered out; finished in 0.18s\n\n")
        runtime_pass(output)
        for invalid in (output.replace(b"running 1", b"running 0"), output.replace(b"0 ignored", b"1 ignored"),
                        output.replace(b"1 passed", b"2 passed"), output.replace(b"\n.\n", b"\ni\n"),
                        output.replace(ACTIVATION_WITNESS, b""),
                        output.replace(ACTIVATION_WITNESS, ACTIVATION_WITNESS * 2), b"unexpected data\n" + output):
            with self.assertRaises(Refused):
                runtime_pass(invalid)

    def test_requested_ha_witness_is_required_and_bounded(self):
        baseline = (b"\nrunning 1 test\n" + ACTIVATION_WITNESS + b".\ntest result: ok. 1 passed; 0 failed; 0 ignored; "
                    b"0 measured; 47 filtered out; finished in 0.18s\n\n")
        witness = b"CASSIST_POST_LINK_HA_CUSTODY_OK 123\n"
        candidate = baseline.replace(ACTIVATION_WITNESS, witness + ACTIVATION_WITNESS)
        self.assertEqual(runtime_pass(candidate, ha_client=True), 123)
        for invalid in (baseline, candidate.replace(witness, witness * 2),
                        candidate.replace(witness + ACTIVATION_WITNESS, ACTIVATION_WITNESS + witness),
                        candidate.replace(witness, b"CASSIST_POST_LINK_HA_CLIENT_OK 123\n"),
                        candidate.replace(witness, witness + b"unexpected record\n"),
                        candidate.replace(b" 123\n", b" 16001\n"),
                        candidate.replace(b" 123\n", b" secret\n")):
            with self.assertRaises(Refused):
                runtime_pass(invalid, ha_client=True)
        with self.assertRaises(Refused):
            runtime_pass(candidate)

    def test_player_witness_is_required_and_exact(self):
        witness = b"CASSIST_PLAYER_LINK_HA_OK waited=0\n"
        output = (b"\nrunning 1 test\n" + witness + b".\ntest result: ok. 1 passed; 0 failed; 0 ignored; "
                  b"0 measured; 29 filtered out; finished in 80.18s\n\n")
        self.assertEqual(player_pass(output), 0)
        self.assertEqual(player_pass(output.replace(b"waited=0", b"waited=3")), 3)
        for invalid in (b"", output.replace(witness, b""), output.replace(witness, witness * 2),
                        output.replace(b"running 1", b"running 0"), output.replace(b"1 passed", b"0 passed"),
                        output.replace(b"0 ignored", b"1 ignored"), output.replace(b"0 failed", b"1 failed"),
                        output.replace(b"waited=0", b"waited=secret"), output.replace(b"waited=0", b"waited=100"),
                        output.replace(witness, ACTIVATION_WITNESS), output.replace(witness, witness + b"more\n"),
                        b"unexpected data\n" + output, output + witness):
            with self.assertRaises(Refused):
                player_pass(invalid)
        with self.assertRaises(Refused):
            runtime_pass(output)

    def test_a_stopped_player_client_says_where_and_nothing_else(self):
        line = b"CASSIST_PLAYER_LINK_HA_STOPPED after=many-pages failed TimeoutError "
        around = b"\nrunning 1 test\n%bF\nfailures:\n\nleft: [\"synthetic-secret-marker\"]\n"
        for said, expected in (
            (line + b"player_link_driver.py:210 _player_link.py:320\n",
             "client failed after many-pages: TimeoutError player_link_driver.py:210 _player_link.py:320"),
            (line + b"a.py:1 b.py:2 c.py:3 d.py:4 e.py:5 f.py:6 g.py:7\n",
             "client failed after many-pages: TimeoutError b.py:2 c.py:3 d.py:4 e.py:5 f.py:6 g.py:7"),
            (line + b"<frozen importlib._bootstrap>:9 synthetic-secret-marker x.py:7\n",
             "client failed after many-pages: TimeoutError x.py:7"),
            (b"CASSIST_PLAYER_LINK_HA_STOPPED after=none ended\n", "client ended after none"),
            (b"CASSIST_PLAYER_LINK_HA_STOPPED after=Secret-1 ended\n", "no report from the client"),
            (b"", "no report from the client"),
        ):
            with self.subTest(expected=expected):
                output = around % said
                self.assertEqual(player_stopped(output), expected)
                with self.assertRaises(link.PlayerClientRefused) as caught:
                    player_pass(output)
                self.assertEqual(str(caught.exception), expected)

    def test_selected_exec_witness_is_separate_and_exact(self):
        witness = b"CASSIST_POST_LINK_ELIGIBLE_EXEC_OK\n"
        eligible_exec_pass(witness)
        for invalid in (b"", witness * 2, witness.strip(), ACTIVATION_WITNESS,
                        ACTIVATION_WITNESS + witness, witness + ACTIVATION_WITNESS,
                        b"CASSIST_POST_LINK_HA_CUSTODY_OK 123\n"):
            with self.assertRaises(Refused):
                eligible_exec_pass(invalid)
        for client in (False, True):
            ha = b"CASSIST_POST_LINK_HA_CUSTODY_OK 123\n" if client else b""
            ordinary = (b"\nrunning 1 test\n" + ha + ACTIVATION_WITNESS + b".\ntest result: ok. 1 passed; 0 failed; "
                        b"0 ignored; 0 measured; 47 filtered out; finished in 0.18s\n\n")
            runtime_pass(ordinary, ha_client=client)
            for invalid in (witness + ordinary, ordinary + witness, ordinary.replace(ACTIVATION_WITNESS, witness)):
                with self.assertRaises(Refused):
                    runtime_pass(invalid, ha_client=client)


class ActivationCleanupTests(unittest.TestCase):
    def test_failed_runtime_leader_is_not_released_before_cleanup(self):
        proc = SimpleNamespace(pid=123, stdout=SimpleNamespace(close=lambda: None),
                               stderr=SimpleNamespace(close=lambda: None))
        failed = SimpleNamespace(si_code=os.CLD_EXITED, si_status=1)
        with (patch("release.rights.link.subprocess.Popen", return_value=proc),
              patch("release.rights.link.terminal_leader", return_value=failed),
              patch("release.rights.link.reap_activation") as reap,
              patch("release.rights.link.cleanup_activation") as cleanup):
            with self.assertRaises(Refused):
                run_runtime([], None, {}, float("inf"), lambda _: None)
            reap.assert_not_called()
            cleanup.assert_called_once_with(proc, True)

    def test_no_pipe_progress_is_bounded(self):
        out_read, out_write = os.pipe()
        err_read, err_write = os.pipe()
        try:
            with os.fdopen(out_read, "rb") as output, os.fdopen(err_read, "rb") as errors:
                with patch("release.rights.link.time.monotonic", return_value=100):
                    with self.assertRaises(Refused):
                        collect_activation(SimpleNamespace(stdout=output, stderr=errors), 100)
        finally:
            os.close(out_write)
            os.close(err_write)

    def test_owned_terminal_leader_pins_signal_until_reaped(self):
        calls = []
        proc = SimpleNamespace(pid=123, returncode=None)
        with (patch("release.rights.link.terminal_leader", side_effect=lambda pid: calls.append("observe") or True),
              patch("release.rights.link.os.killpg", side_effect=lambda pid, sig: calls.append((pid, sig))),
              patch("release.rights.link.os.waitpid", side_effect=lambda pid, flags: calls.append("reap") or (pid, 9)),
              patch("release.rights.link.process_group_exists", side_effect=lambda pid: calls.append("empty") or False)):
            cleanup_activation(proc, True)
        self.assertEqual(calls, ["observe", (123, signal.SIGKILL), "observe", "reap", "empty"])
        self.assertEqual(proc.returncode, -9)

    def test_post_leader_group_timeout_never_signals_and_retains_directory(self):
        proc = SimpleNamespace(pid=123, returncode=0)
        with tempfile.TemporaryDirectory() as outer:
            with (patch("release.rights.link.CLEANUP_TIMEOUT", 0),
                  patch("release.rights.link.process_group_exists", return_value=True),
                  patch("release.rights.link.os.killpg") as kill):
                with self.assertRaises(CleanupUnconfirmed):
                    with private_build_directory(outer) as scratch:
                        cleanup_activation(proc, False)
                kill.assert_not_called()
                self.assertTrue(Path(scratch).is_dir())

    def test_unknown_leader_ownership_never_signals(self):
        proc = SimpleNamespace(pid=123, returncode=None)
        with (patch("release.rights.link.terminal_leader", side_effect=ChildProcessError),
              patch("release.rights.link.os.killpg") as kill):
            with self.assertRaises(CleanupUnconfirmed):
                cleanup_activation(proc, True)
            kill.assert_not_called()


class ClientPreparationTests(unittest.TestCase):
    TARGET = "x86_64-unknown-linux-gnu"
    PIN = "a" * 64
    STAGE = f"Post-link evidence refused for {TARGET}: private native synthetic client wheels"
    SECRET = "synthetic-secret-marker"
    PAYLOADS = {"alpha": b"first wheel", "beta": b"second wheel"}
    WHEELS = tuple((f"{name}-1.0-py3-none-any.whl", f"aa/bb/{name}", len(data), hashlib.sha256(data).hexdigest())
                   for name, data in PAYLOADS.items())
    LABELS = ("download alpha", "download beta", "create environment", "install wheels", "check wheels")

    @staticmethod
    def label(command):
        if command[0] == "/usr/bin/curl":
            return "download " + Path(command[command.index("--output") + 1]).name.split("-")[0]
        return {"venv": "create environment", "install": "install wheels", "check": "check wheels"}[
            next(word for word in command if word in ("venv", "install", "check"))]

    def refuse(self, fail=None, *, failing=None, payloads=PAYLOADS, executable=sys.executable, version=(3, 13, 5),
               clock=None, cleanup_fails=False, options=(), run_player=lambda *args: (33, 1)):
        """Run the real checker entry with only its build and runtime stages replaced."""
        real_run, self.commands, self.lock = subprocess.run, [], None

        def run(command, **kwargs):
            if command[0] == "cargo":
                return None
            label = self.label(command)
            self.commands.append((label, command, kwargs))
            if label == "install wheels":
                self.lock = Path(command[-1]).read_text()
            if label == failing:
                if fail is None:
                    return real_run(command, **kwargs)
                raise fail(command)
            if label.startswith("download "):
                data = payloads[label.removeprefix("download ")]
                if data is not None:
                    Path(command[command.index("--output") + 1]).write_bytes(data)
            return None

        out, err = io.StringIO(), io.StringIO()
        with tempfile.TemporaryDirectory(prefix=self.SECRET) as temp:
            self.runner_temp = Path(temp).resolve()
            identity = ((1, 2, 3), hashlib.sha256(b"engine").hexdigest())
            argv = ["link", "--target", self.TARGET, "--native-activation", "--native-ha-client", "--commit", self.PIN,
                    *options]
            interpreter = SimpleNamespace(version_info=version, implementation=SimpleNamespace(name="cpython"),
                                          platform="linux", executable=str(executable))
            with (patch.object(sys, "argv", argv), patch.dict(os.environ, RUNNER_TEMP=temp, SYNTHETIC=self.SECRET),
                  patch.multiple(link, native_inputs=lambda *args: True, outputs=lambda *args: (Path("exe"), Path("ar")),
                                 read_bytes=lambda *args: b"engine", open_executable=lambda path: io.BytesIO(),
                                 executable_snapshot=lambda *args: identity, native=lambda *args: (3, "b" * 64),
                                 archive=lambda *args: (2, "c" * 64), ring_symbols=lambda *args: 4,
                                 activation_harness=lambda *args: Path("harness"),
                                 run_activation=lambda *args: (11, 22), run_player=run_player),
                  patch.object(subprocess, "check_output",
                               side_effect=lambda command, **kwargs: self.PIN.encode() if "rev-parse" in command else b""),
                  patch.object(subprocess, "run", side_effect=run),
                  patch.multiple(ha_client, WHEELS=self.WHEELS, sys=interpreter,
                                 platform=SimpleNamespace(machine=lambda: "x86_64"),
                                 sysconfig=SimpleNamespace(get_config_var=lambda name: 0),
                                 time=SimpleNamespace(monotonic=clock or (lambda: 100.0))),
                  redirect_stdout(out), redirect_stderr(err)):
                if cleanup_fails:
                    with patch.object(link.shutil, "rmtree", side_effect=OSError(self.SECRET)):
                        status = self.exit_status()
                else:
                    status = self.exit_status()
                    self.assertEqual(list(Path(temp).iterdir()), [])
        return status, out.getvalue(), err.getvalue()

    @staticmethod
    def exit_status():
        try:
            link.main()
        except SystemExit as exc:
            return exc.code
        return 0

    def assert_refused(self, result, detail):
        # Exact equality also proves no path, URL, output or exception text is added.
        self.assertEqual(result, (1, "", f"{self.STAGE}: {detail}\n"))
        self.assertNotIn(self.SECRET, result[2])

    def test_success_output_commands_and_limits_are_unchanged(self):
        status, out, err = self.refuse()
        self.assertEqual((status, err), (0, ""))
        self.assertEqual(out, json.dumps({
            "binary_sha256": hashlib.sha256(b"engine").hexdigest(), "build_id_or_uuid_sha256": "b" * 64,
            "commit": self.PIN, "declared_dynamic_library_count": 3, "format": "ELF64", "machine": "x86_64",
            "release_rights": "blocked", "ring_archive_sha256": hashlib.sha256(b"engine").hexdigest(),
            "ring_defined_symbol_count": 4, "ring_object_count": 2, "ring_ordered_object_hashes_sha256": "c" * 64,
            "runtime_elapsed_ms": 11, "runtime_exit_code": 0, "runtime_ha_client": "pass",
            "runtime_ha_client_elapsed_ms": 22, "runtime_ha_client_prepare_ms": 0,
            "runtime_ha_client_profile": "linux-read-custody-v1", "runtime_ha_client_python": "3.13.5",
            "runtime_result": "pass", "runtime_test": link.ACTIVATION_TEST,
            "scope": "post-link-observation+synthetic-runtime", "target": self.TARGET}, sort_keys=True) + "\n")
        self.assertEqual(tuple(label for label, _, _ in self.commands), self.LABELS)

        private = self.commands[0][2]["cwd"]
        self.assertRegex(str(private.relative_to(self.runner_temp)), r"^cassist-link-[^/]+/runtime/ha-client$")
        python = str(private / "venv/bin/python")
        pip = [python, "-I", "-B", "-m", "pip", "--isolated", "--disable-pip-version-check", "--no-cache-dir", "--no-input"]
        expected = [["/usr/bin/curl", "-q", "--fail", "--silent", "--show-error", "--proto", "=https",
                     "--max-time", "20", "--max-filesize", str(size), "--output", str(private / "wheels" / filename),
                     f"https://files.pythonhosted.org/packages/{location}/{filename}"]
                    for filename, location, size, _ in self.WHEELS]
        expected += [[sys.executable, "-I", "-B", "-m", "venv", str(private / "venv")],
                     [*pip, "install", "--no-index", "--only-binary=:all:", "--require-hashes",
                      "-r", str(private / "requirements.txt")],
                     [*pip, "check"]]
        self.assertEqual([command for _, command, _ in self.commands], expected)
        env = {"PATH": "/usr/bin:/bin", "HOME": str(private / "home"), "TMPDIR": str(private / "tmp"), "LANG": "C",
               "PIP_CONFIG_FILE": os.devnull}
        for (_, _, kwargs), timeout in zip(self.commands, (21, 21, 20, 30, 10), strict=True):
            self.assertEqual(kwargs, {"cwd": private, "env": env, "timeout": timeout, "check": True,
                                      "stdin": subprocess.DEVNULL, "stdout": subprocess.DEVNULL,
                                      "stderr": subprocess.DEVNULL})
        self.assertEqual(self.lock, "".join(f"{(private / 'wheels' / filename).as_uri()} --hash=sha256:{sha}\n"
                                            for filename, _, _, sha in self.WHEELS))

    def test_the_player_client_is_reported_only_if_it_was_requested(self):
        added = {"runtime_player_client": "pass", "runtime_player_client_profile": "linux-player-link-v1",
                 "runtime_player_client_elapsed_ms": 33, "runtime_player_client_waited": 1}
        _, plain, _ = self.refuse()
        status, out, err = self.refuse(options=("--native-player-client",))
        self.assertEqual((status, err), (0, ""))
        self.assertEqual(json.loads(out), {**json.loads(plain), **added})

    def test_a_refused_player_client_reports_its_step(self):
        detail = "client failed after viewer: ValueError player_link_driver.py:7"
        result = self.refuse(options=("--native-player-client",),
                             run_player=Mock(side_effect=link.PlayerClientRefused(detail)))
        self.assertEqual(result, (1, "", f"Post-link evidence refused for {self.TARGET}: "
                                         f"bounded synthetic player client: {detail}\n"))

    def test_the_player_client_needs_the_prepared_python(self):
        argv = ["link", "--target", self.TARGET, "--native-activation", "--native-player-client", "--commit", self.PIN]
        err = io.StringIO()
        with patch.object(sys, "argv", argv), redirect_stderr(err):
            self.assertEqual(self.exit_status(), 2)
        self.assertIn("--native-player-client requires --native-activation and --native-ha-client", err.getvalue())

    def test_every_command_reports_exit_signal_timeout_and_start_failure(self):
        secret = self.SECRET
        for label in self.LABELS:
            for detail, fail in (
                ("exit status 28", lambda command: subprocess.CalledProcessError(28, command, secret, secret)),
                ("signal 9", lambda command: subprocess.CalledProcessError(-9, command, secret, secret)),
                ("timed out", lambda command: subprocess.TimeoutExpired(command, 1, secret, secret)),
                ("could not start", lambda command: FileNotFoundError(2, secret, command[0])),
            ):
                with self.subTest(label=label, detail=detail):
                    self.assert_refused(self.refuse(fail, failing=label), f"{label}: {detail}")
                    self.assertEqual(self.commands[-1][0], label)  # Nothing runs after, or retries, a failure.
                    self.assertEqual(len(self.commands), self.LABELS.index(label) + 1)

    @unittest.skipUnless(os.name == "posix", "POSIX shell")
    def test_real_process_status_and_signal_never_expose_its_output(self):
        with tempfile.TemporaryDirectory(prefix=self.SECRET) as temp:
            script = Path(temp) / "python"
            for body, detail in (("exit 7", "exit status 7"), ("kill -KILL $$", "signal 9")):
                script.write_text(f"#!/bin/sh\necho {self.SECRET}\necho {self.SECRET} >&2\n{body}\n")
                script.chmod(0o700)
                with self.subTest(detail=detail):
                    self.assert_refused(self.refuse(failing="create environment", executable=script),
                                        f"create environment: {detail}")

    def test_wheel_mismatch_reports_only_the_package(self):
        for data, detail in ((b"second whee", "size mismatch"), (b"second wheel!", "size mismatch"),
                             (b"SECOND wheel", "checksum mismatch"), (None, "file unreadable")):
            with self.subTest(detail=detail):
                self.assert_refused(self.refuse(payloads={**self.PAYLOADS, "beta": data}), f"download beta: {detail}")
                self.assertEqual(len(self.commands), 2)
        # curl itself stops at the pinned size; only its downloads give 63 that meaning.
        for label, detail in (("download beta", "size mismatch"), ("install wheels", "exit status 63")):
            with self.subTest(label=label):
                self.assert_refused(self.refuse(lambda command: subprocess.CalledProcessError(63, command),
                                                failing=label), f"{label}: {detail}")

    def test_total_limit_and_interpreter_have_fixed_labels(self):
        ticks = iter((100.0, 100.0, 190.0))
        self.assert_refused(self.refuse(clock=lambda: next(ticks)), "download beta: total time limit reached")
        self.assertEqual(len(self.commands), 1)
        self.assert_refused(self.refuse(version=(3, 13, 4)), "unsupported interpreter")
        self.assertEqual(self.commands, [])

    def test_timeout_names_whichever_limit_was_shorter(self):
        # Install allows 30 s; the 90 s total started at 100.
        for now, timeout, detail in ((165.0, 25, "total time limit reached"), (160.0, 30, "timed out"),
                                     (155.0, 30, "timed out")):
            ticks = iter((100.0, 100.0, 100.0, 100.0, now))
            with self.subTest(now=now):
                self.assert_refused(self.refuse(lambda command: subprocess.TimeoutExpired(command, timeout, self.SECRET),
                                                failing="install wheels", clock=lambda: next(ticks)),
                                    f"install wheels: {detail}")
                self.assertEqual(self.commands[-1][2]["timeout"], timeout)

    def test_cleanup_failure_after_success_refuses_without_evidence(self):
        result = self.refuse(cleanup_fails=True)
        self.assertEqual(result, (1, "", f"Post-link evidence refused for {self.TARGET}: private build cleanup\n"))
        self.assertEqual(tuple(label for label, _, _ in self.commands), self.LABELS)

    def test_original_failure_survives_cleanup_failure(self):
        self.assert_refused(self.refuse(lambda command: subprocess.CalledProcessError(6, command),
                                        failing="download alpha", cleanup_fails=True), "download alpha: exit status 6")

    def test_refusal_traceback_would_not_render_the_command(self):
        with self.assertRaises(ha_client.ClientPreparationRefused) as caught:
            with ha_client.command_label("install wheels"):
                raise subprocess.CalledProcessError(1, [self.SECRET], self.SECRET)
        self.assertNotIn(self.SECRET, "".join(traceback.format_exception(caught.exception)))

    def test_pinned_package_names_are_the_only_download_labels(self):
        self.assertEqual([ha_client.package_name(row[0]) for row in ha_client.WHEELS],
                         ["asn1crypto", "cryptography", "h11", "idna", "wsproto", "cffi", "pycparser"])
