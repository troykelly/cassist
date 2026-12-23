# SPDX-License-Identifier: Apache-2.0
"""Fail-closed release inventory and structural evidence gate (no provider calls)."""

import argparse
from contextlib import contextmanager
from functools import cache
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys

from release.versions import Version


DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
LEAF = os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_NOCTTY
MAX_REPORT_BYTES = 64 * 1024**2
CHUNK_BYTES = 1024**2
STEPS = ("delivery", "verification", "recovery")
EVIDENCE_STEPS = ("prerequisites", "rights", "recovery", "delivery", "verification")
MANIFEST_FIELDS = ("artifacts", "infrastructure_plans", "migration_checksums", "platform_mappings")
# Minimum contract from docs/releases.md and docs/README.md. Inventory can add
# targets/items but cannot remove these obligations by editing only its data.
REQUIRED = {
    "cloud-infrastructure": ("", "accounts dns routes bindings storage queues schedules support-services databases schemas", "database-migrations", ""),
    "cloud-landing": ("site", "", "", ""),
    "cloud-customer": ("web-app", "", "", ""),
    "cloud-management": ("web-app", "", "", ""),
    "cloud-support": ("web-app", "", "", ""),
    "cloud-telemetry": ("worker", "", "", ""),
    "cloud-backend": ("api workers", "", "", ""),
    "cloud-email": ("email-worker", "email-routing email-service", "", ""),
    "stripe": ("", "products prices webhooks", "", ""),
    "cast-receiver": ("receiver-code", "receiver-registration", "", ""),
    "android-play": ("signed-aab", "", "", "versionName versionCode track"),
    "engine-linux-amd64": ("binary archive", "", "", ""),
    "engine-linux-arm64": ("binary archive", "", "", ""),
    "engine-macos-amd64": ("binary archive", "", "", ""),
    "engine-macos-arm64": ("binary archive", "", "", ""),
    "engine-container": ("linux-amd64-image linux-arm64-image multiarch-manifest", "", "", ""),
    "home-assistant-app": ("repository-metadata app-metadata linux-amd64-image linux-arm64-image multiarch-manifest", "", "", "app-version"),
    "home-assistant-integration": ("integration-zip marketplace-metadata", "", "", "integration-version"),
    "update-feeds": ("channel-feed", "", "", ""),
    "release-assets": ("release-assets checksums signatures sboms provenance", "", "", ""),
}
# Every release holds at least these, always together. See docs/releases.md.
ALWAYS = frozenset({"engine-linux-amd64", "engine-linux-arm64", "home-assistant-integration", "release-assets"})
HEX = re.compile(r"[0-9a-f]{64}")
COMMIT = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")
IDENTIFIER = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9_-]*")
PATH_SEGMENT = re.compile(r"[a-zA-Z0-9_.-]+")
ENVIRONMENTS = {"preview": "preview", "stable": "production"}
MAX_DOCUMENT_BYTES = 1024 * 1024
MAX_RECORD_BYTES = 16 * 1024


class Invalid(ValueError):
    """An incomplete or malformed release contract."""


def require(condition, context):
    if not condition:
        raise Invalid(context)


def decode(blob, label):
    def pairs(items):
        obj = {}
        for key, value in items:
            require(key not in obj, f"{label}: duplicate JSON key")
            obj[key] = value
        return obj

    def constant(_):
        raise Invalid(f"{label}: invalid JSON constant")

    try:
        return json.loads(blob.decode("utf-8"), object_pairs_hook=pairs, parse_constant=constant)
    except (UnicodeError, json.JSONDecodeError, ValueError, RecursionError) as err:
        if isinstance(err, Invalid):
            raise
        raise Invalid(f"{label}: malformed JSON") from err


def match(pattern, value):
    return isinstance(value, str) and pattern.fullmatch(value) is not None


def sha(blob):
    return hashlib.sha256(blob).hexdigest()


def object_keys(obj, expected, label, *, extra=False):
    require(isinstance(obj, dict), f"{label}: expected object")
    missing = set(expected) - obj.keys()
    require(not missing, f"{label}: missing {', '.join(sorted(missing))}")
    require(extra or set(obj) == set(expected), f"{label}: unexpected keys")


def schema(obj, fields, label):
    object_keys(obj, fields + ("schema",), label)
    require(type(obj["schema"]) is int and obj["schema"] == 1, f"{label}: expected schema 1")


def validate_channel(version, channel, environment):
    require(isinstance(channel, str) and channel in ENVIRONMENTS, "manifest channel invalid")
    require(environment == ENVIRONMENTS[channel], "manifest channel/environment mismatch")
    require(isinstance(version, str), "manifest version invalid")
    try:
        parsed = Version.parse(version)
    except ValueError as err:
        raise Invalid(f"manifest version invalid: {err}") from err
    require(parsed.channel == channel, "manifest version/channel mismatch")


def unique_list(values, predicate, label):
    require(isinstance(values, list) and all(predicate(v) for v in values), f"{label}: invalid list")
    require(len(set(values)) == len(values), f"{label}: duplicate items")


def relative_path(value):
    return isinstance(value, str) and all(
        part not in (".", "..") and match(PATH_SEGMENT, part) for part in value.split("/")
    )


def scope(targets, released, exists):
    """Return the targets of this release: every ready one, and never fewer than before.

    `released` names every target of every earlier release. It must come from the
    records of the public releases, not from the candidate.
    """
    object_keys(targets, REQUIRED, "inventory targets", extra=True)
    require(isinstance(released, (set, frozenset)), "released targets: expected a set")
    included, not_ready = set(), []
    for name, row in sorted(targets.items()):
        require(match(IDENTIFIER, name), "inventory: invalid target identifier")
        object_keys(row, ("status", *STEPS, *MANIFEST_FIELDS), name)
        status = row["status"]
        require(status in ("ready", "planned", "blocked", "unsupported"), f"{name}: unknown status")
        for index, field in enumerate(MANIFEST_FIELDS):
            label = f"{name} {field}"
            unique_list(row[field], lambda key: match(IDENTIFIER, key), label)
            require(set(REQUIRED.get(name, ("", "", "", ""))[index].split()) <= set(row[field]),
                    f"{label}: missing policy obligation")
        for step in STEPS:
            unique_list(row[step], relative_path, f"{name} {step}")
        if status != "ready":
            if name in released:
                not_ready.append(f"{name}: status {status} is not ready, but it was released before")
            elif name in ALWAYS:
                not_ready.append(f"{name}: status {status} is not ready, but every release needs it")
            continue
        for step in STEPS:
            require(row[step], f"{name} {step}: missing path")
            require(all(exists(path) for path in row[step]), f"{name} {step}: missing candidate file")
        included.add(name)
    require(not not_ready, "; ".join(not_ready))
    require(released <= included, "a released target is missing from the inventory")
    return frozenset(included)


def validate(inventory_bytes, manifest_bytes, evidence_bytes, manifest_pin, expected_commit, phase, exists, has_record,
             *, released):
    """Validate exact bytes against trusted pins; `exists` checks candidate files.

    `released` names every target of every earlier release, see `scope`.

    `has_record` checks the content address of each referenced evidence record.
    The records must come from trusted release automation, not a PR or tag.
    Return the validated manifest so a caller can verify its referenced bytes.
    Passing this gate alone must not publish or advance a channel pointer.
    """
    require(phase in ("preflight", "completion"), "unknown gate phase")
    require(match(HEX, manifest_pin) and sha(manifest_bytes) == manifest_pin, "manifest SHA-256 mismatch")
    require(match(COMMIT, expected_commit), "invalid expected commit")
    inv = decode(inventory_bytes, "inventory")
    man = decode(manifest_bytes, "manifest")
    ev = decode(evidence_bytes, "evidence")
    schema(inv, ("targets",), "inventory")
    schema(man, ("version", "channel", "environment", "commit", "inventory_sha256", "targets", "not_included"),
           "manifest")
    schema(ev, ("manifest_sha256", "targets"), "evidence")
    require(man["inventory_sha256"] == sha(inventory_bytes), "inventory SHA-256 mismatch")
    require(man["commit"] == expected_commit, "manifest commit mismatch")
    require(ev["manifest_sha256"] == manifest_pin, "evidence manifest SHA-256 mismatch")
    validate_channel(man["version"], man["channel"], man["environment"])
    targets = inv["targets"]
    included = scope(targets, released, exists)
    object_keys(man["targets"], included, "manifest targets")
    object_keys(ev["targets"], included, "evidence targets")
    require(man["not_included"] == sorted(targets.keys() - included), "manifest must list the targets not included")
    for name in sorted(included):
        row = targets[name]
        m = man["targets"][name]
        object_keys(m, MANIFEST_FIELDS, f"{name} manifest")
        for field in MANIFEST_FIELDS:
            label = f"{name} {field}"
            object_keys(m[field], row[field], label)
            for value in m[field].values():
                valid = (isinstance(value, str) and bool(value.strip()) if field == "platform_mappings"
                         else match(HEX, value))
                require(valid, f"{label}: invalid digest or mapping")
        records = ev["targets"][name]
        required = EVIDENCE_STEPS if phase == "completion" else EVIDENCE_STEPS[:3]
        object_keys(records, required, f"{name} evidence", extra=True)
        require(set(records) <= set(EVIDENCE_STEPS), f"{name} evidence: unknown step")
        for step in EVIDENCE_STEPS:
            if step not in records:
                continue
            label = f"{name} evidence {step}"
            record = records[step]
            object_keys(record, ("result", "sha256"), label)
            require(record["result"] == "pass" and match(HEX, record["sha256"]), f"{label}: not passed or invalid digest")
            require(has_record(record["sha256"], manifest_pin, name, step), f"{label}: missing, corrupt or unbound record")
    return man


def candidate(commit, root=Path(__file__).resolve().parents[2]):
    """Load the committed inventory and set of nonempty regular tracked files."""
    require(match(COMMIT, commit), "invalid expected commit")

    def git(*args):
        return subprocess.check_output(["git", "--no-replace-objects", "-C", str(root), *args], stderr=subprocess.PIPE)

    size = {b"sha1": 40, b"sha256": 64}.get(git("rev-parse", "--show-object-format").strip())
    require(len(commit) == size, "commit must use the repository's full object ID format")
    require(git("cat-file", "-t", commit).strip() == b"commit", "expected commit is not a commit")
    objects = {}
    for entry in git("ls-tree", "-r", "-z", commit).split(b"\0"):
        if entry:
            info, path = entry.split(b"\t", 1)
            mode, kind, oid = info.split()
            if mode in (b"100644", b"100755") and kind == b"blob":
                objects[path] = oid.decode("ascii")

    @cache
    def blob_size(oid):
        return int(git("cat-file", "-s", oid))

    def exists(path):
        oid = objects.get(path.encode())
        return oid is not None and blob_size(oid) > 0

    inventory_path = "release/inventory/targets.json"
    require(exists(inventory_path), "candidate inventory missing")
    require(blob_size(objects[inventory_path.encode()]) <= MAX_DOCUMENT_BYTES, "candidate inventory exceeds size limit")
    return git("show", f"{commit}:{inventory_path}"), exists


@contextmanager
def open_directory(path):
    """Open each component without following symbolic links."""
    path = Path(path)
    require(".." not in path.parts, "invalid directory path")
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
    return (info.st_dev, info.st_ino, info.st_mode, info.st_nlink, info.st_size,
            info.st_mtime_ns, info.st_ctime_ns)


def stream_digest(stream, size, buffer, *, write=None):
    digest = hashlib.sha256()
    while size:
        count = stream.readinto(buffer[:size])
        require(count, "short payload")
        chunk = buffer[:count]
        digest.update(chunk)
        if write is not None:
            write(chunk)
        size -= count
    return digest.hexdigest()


def read_regular(path, limit, *, dir_fd=None):
    """Bound the read and refuse symlinks and special files at the opened leaf."""
    fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_NOCTTY, dir_fd=dir_fd)
    try:
        info = os.fstat(fd)
        require(stat.S_ISREG(info.st_mode), "input must be a regular file")
        require(info.st_size <= limit, "input exceeds size limit")
        with os.fdopen(fd, "rb", closefd=False) as stream:
            blob = stream.read(limit + 1)
        require(len(blob) <= limit, "input exceeds size limit")
        return blob
    finally:
        os.close(fd)


def record_report(blob, digest, manifest_pin, target, step):
    require(sha(blob) == digest, "evidence record digest mismatch")
    record = decode(blob, "evidence record")
    schema(record, ("manifest_sha256", "target", "step", "result", "report_sha256"), "evidence record")
    require(record["manifest_sha256"] == manifest_pin and record["target"] == target and
            record["step"] == step and record["result"] == "pass" and match(HEX, record["report_sha256"]),
            "evidence record binding mismatch")
    return record["report_sha256"]


def verify_report(dir_fd, digest):
    """Verify opaque report bytes through an already opened trusted directory."""
    require(match(HEX, digest), "invalid report digest")
    name = f"report.{digest}"
    info = os.stat(name, dir_fd=dir_fd, follow_symlinks=False)
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "unsafe report file")
    require(0 <= info.st_size <= MAX_REPORT_BYTES, "report exceeds size limit")
    before = fingerprint(info)
    fd = os.open(name, LEAF, dir_fd=dir_fd)
    try:
        require(fingerprint(os.fstat(fd)) == before, "report changed before read")
        with os.fdopen(fd, "rb", buffering=0, closefd=False) as stream:
            buffer = memoryview(bytearray(max(1, min(CHUNK_BYTES, info.st_size))))
            require(stream_digest(stream, info.st_size, buffer) == digest, "report digest mismatch")
            require(not stream.read(1), "report grew during read")
        require(fingerprint(os.fstat(fd)) == before ==
                fingerprint(os.stat(name, dir_fd=dir_fd, follow_symlinks=False)), "report changed during read")
    finally:
        os.close(fd)


def evidence_records(directory, reports=None):
    """Construct the trusted lifecycle callback without changing record schemas.

    Reports use the staged ``report.<sha256>`` name, in the record directory
    by default. Keep both stores quiescent throughout validation.
    """
    def has_record(digest, manifest_pin, target, step):
        if not match(HEX, digest):
            return False
        try:
            with open_directory(directory) as dir_fd:
                blob = read_regular(digest, MAX_RECORD_BYTES, dir_fd=dir_fd)
                report = record_report(blob, digest, manifest_pin, target, step)
                if reports is None:
                    verify_report(dir_fd, report)
                else:
                    with open_directory(reports) as report_fd:
                        verify_report(report_fd, report)
            return True
        except (OSError, Invalid):
            return False

    return has_record


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=("preflight", "completion"))
    parser.add_argument("--commit", required=True, help="trusted candidate commit SHA")
    parser.add_argument("--manifest", required=True, type=Path)
    parser.add_argument("--manifest-sha256", required=True, help="independently persisted manifest SHA-256")
    parser.add_argument("--evidence", required=True, type=Path)
    parser.add_argument("--records", required=True, type=Path, help="trusted directory of content-addressed evidence")
    parser.add_argument("--released", required=True, nargs="*", metavar="TARGET",
                        help="every target of every earlier release; give the option without names for the first")
    parser.add_argument("--reports", type=Path, help="trusted directory of report.<sha256> files (default: --records)")
    args = parser.parse_args(argv)
    try:
        inventory, exists = candidate(args.commit)
        validate(inventory, read_regular(args.manifest, MAX_DOCUMENT_BYTES),
                 read_regular(args.evidence, MAX_DOCUMENT_BYTES), args.manifest_sha256,
                 args.commit, args.phase, exists, evidence_records(args.records, args.reports),
                 released=frozenset(args.released))
    except (Invalid, OSError, subprocess.CalledProcessError) as err:
        print(f"Inventory gate refused: {err}", file=sys.stderr)
        return 1
    print(f"Inventory {args.phase} structure and report bytes verified (not provider verification)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
