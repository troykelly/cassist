# SPDX-License-Identifier: Apache-2.0
"""Select and follow the exact integration artifact from one Cargo invocation."""

import hashlib
import json
import os
from pathlib import Path
import stat
import sys


def require(condition):
    if not condition:
        raise ValueError("invalid fixture identity")


def select(receipt, engine, target_root):
    package = f"path+{engine.as_uri()}#cassist-engine@0.0.0"
    record, finished = None, False
    for line in receipt:
        require(not finished)
        event = json.loads(line)
        if event.get("reason") == "build-finished":
            require(event.get("success") is True)
            finished = True
        if (event.get("reason") == "compiler-artifact" and event.get("target", {}).get("name") == "lan_service"
                and event.get("executable")):
            require(record is None)
            record = event
    require(finished and record is not None)
    target = record["target"]
    require(record["package_id"] == package and record["manifest_path"] == str(engine / "Cargo.toml")
            and target["kind"] == ["test"] and target["crate_types"] == ["bin"]
            and target["src_path"] == str(engine / "tests/lan_service.rs") and record["profile"]["test"] is True)
    path = Path(record["executable"])
    require(path.is_absolute() and path.is_relative_to(target_root) and str(path) in record["filenames"])
    return path


def fingerprint(info):
    require(stat.S_ISREG(info.st_mode) and info.st_mode & 0o111 and info.st_size > 0)
    return [info.st_dev, info.st_ino, info.st_mode, info.st_nlink, info.st_size, info.st_mtime_ns, info.st_ctime_ns]


def inspect(path, *, digest=False):
    require(path.resolve(strict=True) == path)
    initial = fingerprint(path.lstat())
    if not digest:
        return initial, None
    # Compare the open file, before/after hashing, against the path as well.
    # This detects replacement or mutation, not a hostile concurrent writer
    # between verification and launch. The runner must exclusively own its target.
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
        require(fingerprint(os.fstat(stream.fileno())) == initial)
        sha = hashlib.file_digest(stream, "sha256").hexdigest()
        require(fingerprint(os.fstat(stream.fileno())) == initial)
    require(path.resolve(strict=True) == path and fingerprint(path.lstat()) == initial)
    return initial, sha


def main(args):
    action, state_name, *rest = args
    state = Path(state_name)
    if action == "select":
        receipt, engine_name = rest
        engine = Path(engine_name)
        require(engine.resolve(strict=True) == engine)
        # Honor the usual caller-owned target directory override. With no
        # override, this crate belongs to the checkout's workspace target.
        target_root = Path(os.environ.get("CARGO_TARGET_DIR") or os.environ.get("CARGO_BUILD_TARGET_DIR")
                           or engine.parent / "target").resolve(strict=True)
        with open(receipt, encoding="utf-8") as stream:
            path = select(stream, engine, target_root)
        identity, sha = inspect(path, digest=True)
        with state.open("x", encoding="utf-8") as stream:
            json.dump({"path": str(path), "identity": identity, "sha256": sha}, stream)
        print(path)
    else:
        require(action in ("check", "finish") and len(rest) == 1)
        record = json.loads(state.read_text(encoding="utf-8"))
        require(record["path"] == rest[0])
        identity, sha = inspect(Path(rest[0]), digest=action == "finish")
        require(identity == record["identity"] and (action != "finish" or sha == record["sha256"]))


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except (OSError, ValueError, TypeError, KeyError, AttributeError):
        sys.exit("Synthetic engine fixture identity refused")
