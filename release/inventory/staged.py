# SPDX-License-Identifier: Apache-2.0
"""Verify an exact, privately staged release tree without any delivery action."""

import argparse
from contextlib import contextmanager
import hashlib
import os
from pathlib import Path
import stat
import subprocess
import sys

from release.inventory import preflight as gate


DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
LEAF = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_NOCTTY
INPUTS = ("manifest.json", "evidence.json")
MAX_FILES = 2048
MAX_NAME_BYTES = 255
MAX_PAYLOAD_BYTES = 8 * 1024**3
MAX_REPORT_BYTES = 64 * 1024**2
MAX_STAGE_BYTES = 64 * 1024**3
CHUNK_BYTES = 1024**2


@contextmanager
def open_stage(path):
    """Open each path component relative to the previous directory descriptor."""
    path = Path(path)
    gate.require(".." not in path.parts and bool(path.name), "invalid stage path")
    fd = os.open(path.anchor or ".", DIRECTORY)
    try:
        for part in path.parts[int(path.is_absolute()):]:
            child = os.open(part, DIRECTORY, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd
    finally:
        os.close(fd)


def fingerprint(info):
    # atime can change on our own reads. ctime also detects changes to link count.
    return (info.st_dev, info.st_ino, info.st_mode, info.st_nlink, info.st_size,
            info.st_mtime_ns, info.st_ctime_ns)


class Stage:
    def __init__(self, fd):
        self.fd = fd
        self.root = fingerprint(os.fstat(fd))
        self.files = {}
        self.remaining = MAX_STAGE_BYTES

    def stat(self, name):
        return os.stat(name, dir_fd=self.fd, follow_symlinks=False)

    @contextmanager
    def file(self, name, limit):
        gate.require(name not in self.files and len(self.files) < MAX_FILES, "stage file count exceeds limit")
        gate.require(len(name) <= MAX_NAME_BYTES, "stage file name exceeds limit")
        info = self.stat(name)
        gate.require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "unsafe stage file")
        gate.require(0 <= info.st_size <= limit and info.st_size <= self.remaining, "stage byte limit exceeded")
        before = fingerprint(info)
        fd = os.open(name, LEAF, dir_fd=self.fd)
        try:
            gate.require(fingerprint(os.fstat(fd)) == before, "stage file changed before read")
            with os.fdopen(fd, "rb", buffering=0, closefd=False) as stream:
                yield stream, info.st_size
                gate.require(not stream.read(1), "stage file grew during read")
            gate.require(fingerprint(os.fstat(fd)) == before, "stage file changed during read")
        finally:
            os.close(fd)
        self.remaining -= info.st_size
        self.files[name] = before

    def document(self, name, limit):
        with self.file(name, limit) as (stream, size):
            blob = stream.read(size)
            gate.require(len(blob) == size, "short stage document")
            return blob

    @contextmanager
    def payload_reader(self, name, expected, limit):
        """Yield one pinned descriptor; byte consumers must verify before commit."""
        gate.require(gate.match(gate.HEX, expected), "invalid stage payload digest")
        with self.file(name, limit) as source:
            yield source
        gate.require(fingerprint(self.stat(name)) == self.files[name], "stage file replaced during read")

    def payload(self, name, expected, limit, buffer, *, write=None):
        digest = hashlib.sha256()
        with self.payload_reader(name, expected, limit) as (stream, size):
            while size:
                count = stream.readinto(buffer[:size])
                gate.require(count, "short stage payload")
                chunk = buffer[:count]
                digest.update(chunk)
                if write is not None:
                    write(chunk)
                size -= count
        gate.require(digest.hexdigest() == expected, f"stage digest mismatch: {name}")

    def finish(self):
        with os.scandir(self.fd) as entries:
            seen = set()
            for entry in entries:
                gate.require(entry.name in self.files and entry.name not in seen, "unexpected stage entry")
                seen.add(entry.name)
                gate.require(fingerprint(self.stat(entry.name)) == self.files[entry.name],
                             "stage file changed after read")
            gate.require(len(seen) == len(self.files), "stage file disappeared")
        gate.require(fingerprint(os.fstat(self.fd)) == self.root, "stage directory changed")


def verify(stage_dir, inventory, exists, commit, phase, manifest_pin, evidence_pin):
    """Verify a quiescent stage against trusted pins and an exact candidate tree."""
    with open_stage(stage_dir) as fd:
        stage = Stage(fd)
        manifest_bytes = stage.document(INPUTS[0], gate.MAX_DOCUMENT_BYTES)
        evidence_bytes = stage.document(INPUTS[1], gate.MAX_DOCUMENT_BYTES)
        gate.require(gate.match(gate.HEX, evidence_pin) and gate.sha(evidence_bytes) == evidence_pin,
                     "evidence index SHA-256 mismatch")
        reports = set()

        def check_record(digest, pin, target, step):
            blob = stage.document(f"record.{digest}", gate.MAX_RECORD_BYTES)
            reports.add(gate.record_report(blob, digest, pin, target, step))
            return True

        manifest = gate.validate(inventory, manifest_bytes, evidence_bytes, manifest_pin,
                                 commit, phase, exists, check_record)
        buffer = memoryview(bytearray(CHUNK_BYTES))
        for target, row in sorted(manifest["targets"].items()):
            for field in gate.MANIFEST_FIELDS[:-1]:
                for key, digest in sorted(row[field].items()):
                    stage.payload(f"{field}.{target}.{key}", digest, MAX_PAYLOAD_BYTES, buffer)
        for digest in sorted(reports):
            stage.payload(f"report.{digest}", digest, MAX_REPORT_BYTES, buffer)
        stage.finish()
        # Recheck the supplied path, not just the pinned descriptor. This does not
        # replace exclusion of concurrent writers during verification and use.
        with open_stage(stage_dir) as current:
            gate.require(fingerprint(os.fstat(current)) == stage.root, "stage directory replaced")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=("preflight", "completion"))
    parser.add_argument("--stage", required=True, type=Path)
    parser.add_argument("--commit", required=True, help="trusted candidate commit SHA")
    parser.add_argument("--manifest-sha256", required=True, help="independently persisted manifest pin")
    parser.add_argument("--evidence-sha256", required=True, help="trusted pin for this exact evidence index")
    args = parser.parse_args(argv)
    try:
        inventory, exists = gate.candidate(args.commit)
        verify(args.stage, inventory, exists, args.commit, args.phase, args.manifest_sha256, args.evidence_sha256)
    except gate.Invalid as err:
        print(f"Stage refused: {err}", file=sys.stderr)
        return 1
    except (OSError, subprocess.CalledProcessError):
        print("Stage refused: required candidate or stage file unavailable or unsafe", file=sys.stderr)
        return 1
    print(f"Stage {args.phase} bytes verified (not provider verification)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
