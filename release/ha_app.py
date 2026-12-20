# SPDX-License-Identifier: Apache-2.0
"""Export a private Home Assistant app metadata candidate, not an app release."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess

from release.inventory.staged import open_stage
from release.versions import Version, platform_versions

COMMIT = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW


def require(ok):
    if not ok:
        raise ValueError("invalid Home Assistant metadata candidate")


def document(data):
    # JSON is supported for both HA metadata files and needs no YAML parser.
    return (json.dumps(data, indent=2, sort_keys=True, ensure_ascii=True) + "\n").encode("ascii")


def candidate(version, commit):
    require(isinstance(version, Version) and isinstance(commit, str) and COMMIT.fullmatch(commit))
    mapped = platform_versions(version).oci_tag
    files = {
        "repository.json": document({"name": "Cassist private metadata candidate"}),
        "cassist/config.json": document({
            "name": "Cassist private metadata candidate",
            "slug": "cassist",
            "description": "Metadata only. No engine image or runtime. Do not install.",
            "version": mapped,
            "arch": ["amd64", "aarch64"],
            "boot": "manual",
        }),
    }
    manifest = document({
        "schema": 1,
        "scope": "private-ha-app-metadata-candidate",
        "release_rights": "blocked",
        "installable": False,
        "commit": commit,
        "calver": str(version),
        "app_version": mapped,
        "channel": version.channel,
        "platforms": {"aarch64": "linux/arm64", "amd64": "linux/amd64"},
        "sha256": {name: hashlib.sha256(data).hexdigest() for name, data in files.items()},
    })
    return files, manifest


def create(fd, name, data):
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
    with os.fdopen(os.open(name, flags, 0o600, dir_fd=fd), "wb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())


def export(output, checkout, version, commit):
    files, manifest = candidate(version, commit)
    output, checkout = Path(output), Path(checkout)
    require(output.is_absolute() and ".." not in output.parts and bool(output.name)
            and not output.is_relative_to(checkout) and output.parent.resolve(strict=True) == output.parent)
    # A caller-owned, exclusive parent is required; never target a shared scratch
    # root directly. Descriptor-relative opens reject symlink components.
    with open_stage(output.parent) as parent:
        meta = os.fstat(parent)
        require(meta.st_uid == os.getuid() and stat.S_IMODE(meta.st_mode) == 0o700)
        os.mkdir(output.name, 0o700, dir_fd=parent)
        root = os.open(output.name, DIRECTORY, dir_fd=parent)
        try:
            create(root, "repository.json", files["repository.json"])
            os.mkdir("cassist", 0o700, dir_fd=root)
            app = os.open("cassist", DIRECTORY, dir_fd=root)
            try:
                create(app, "config.json", files["cassist/config.json"])
                os.fsync(app)
            finally:
                os.close(app)
            # A hard failure may leave a private partial tree. This receipt is
            # written last; never consume a tree without validating its hashes.
            create(root, "candidate.json", manifest)
            os.fsync(root)
            os.fsync(parent)
        finally:
            os.close(root)


def checkout_identity(checkout, commit):
    # This binds a trusted, exclusively owned checkout to its reported HEAD.
    # It is not an attestation of the running Python code or of the host.
    def git(*args):
        return subprocess.check_output(["git", "--no-optional-locks", "-c", "core.fsmonitor=false",
                                        "-C", str(checkout), *args],
                                       stderr=subprocess.DEVNULL, timeout=15).strip()
    require(COMMIT.fullmatch(commit) and git("rev-parse", "--show-toplevel") == os.fsencode(checkout)
            and git("rev-parse", "HEAD") == commit.encode("ascii")
            and not git("status", "--porcelain", "--untracked-files=all"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--output", type=Path, required=True, help="new absolute path under an exclusive mode-0700 parent")
    args = parser.parse_args()
    os.umask(0o077)
    try:
        checkout = Path(__file__).resolve().parents[1]
        version = Version.parse(args.version)
        checkout_identity(checkout, args.commit)
        export(args.output, checkout, version, args.commit)
    except (OSError, ValueError, subprocess.SubprocessError):
        parser.exit(1, "Home Assistant metadata candidate refused; no release action\n")
    print("Private Home Assistant metadata candidate exported; not installable; release rights blocked")


if __name__ == "__main__":
    main()
