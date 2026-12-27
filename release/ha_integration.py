# SPDX-License-Identifier: Apache-2.0
"""Build the Home Assistant integration ZIP from one commit. Publishes nothing."""

import argparse
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import zipfile

if __name__ == "__main__":  # Started with -I -S. Only `release` comes from the repository, by its exact file.
    _spec = importlib.util.spec_from_file_location("release", Path(__file__).resolve().with_name("__init__.py"),
                                                   submodule_search_locations=[str(Path(__file__).resolve().parent)])
    sys.modules["release"] = importlib.util.module_from_spec(_spec)
    _spec.loader.exec_module(sys.modules["release"])

from release.versions import Version, platform_versions

ASSET = "cassist-home-assistant.zip"  # also `filename` in hacs.json
SOURCE = "custom_components/cassist/"
LICENCE = "LICENSES/Apache-2.0.txt"
PLACEHOLDER = "0.0.0"
COMMIT = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
SHIPPED = re.compile(r"[a-z_]+\.py|(?:icons|manifest|strings)\.json|translations/[a-zA-Z-]+\.json"
                     r"|brand/[a-z0-9_@]+\.png")
NOT_SHIPPED = re.compile(r"tests/.+|AGENTS\.md|CLIENT-DEPENDENCIES\.md|requirements-client\.txt")
REQUIRED = {"__init__.py", "config_flow.py", "manifest.json", "translations/en.json"}
MAX_BYTES = 8 * 1024**2


class Refused(ValueError):
    pass


def require(ok, reason):
    if not ok:
        raise Refused(reason)


def files_at(checkout, commit):
    """Read the shipped files from the commit itself, never from the working copy."""
    require(COMMIT.fullmatch(commit) is not None, "the full commit is needed")

    def git(*args):
        return subprocess.run(["git", "--no-replace-objects", "-C", str(checkout), *args],
                              check=True, capture_output=True, timeout=30).stdout

    try:
        found = git("rev-parse", "--verify", f"{commit}^{{commit}}").decode().strip()
    except subprocess.CalledProcessError:
        found = None
    require(found == commit, "no such commit here")
    files, total = {}, 0
    for entry in git("ls-tree", "-r", "-l", "-z", commit, "--", SOURCE, LICENCE).decode().split("\0")[:-1]:
        info, path = entry.split("\t", 1)
        mode, kind, oid, size = info.split()
        name = "LICENSE" if path == LICENCE else path.removeprefix(SOURCE)
        if path != LICENCE and NOT_SHIPPED.fullmatch(name):
            continue
        # A new kind of file needs a decision here: ship it, or leave it out.
        require(path == LICENCE or SHIPPED.fullmatch(name) is not None, f"undecided file: {path}")
        require(mode in ("100644", "100755") and kind == "blob", f"not a regular file: {path}")
        total += int(size)
        require(total <= MAX_BYTES, "the package is too large")
        files[name] = git("cat-file", "blob", oid)
    require(REQUIRED | {"LICENSE"} <= files.keys(), "a required file is missing")
    return files


def with_version(manifest, version):
    data = json.loads(manifest)
    require(data.get("domain") == "cassist" and data.get("version") == PLACEHOLDER,
            f"the committed manifest must keep the version {PLACEHOLDER}")
    # Home Assistant refuses "2026.01.09.2-preview.1", and cannot order "2026.01.09.10rc1".
    data["version"] = platform_versions(version).semver
    return (json.dumps(data, indent=2, ensure_ascii=False) + "\n").encode()


def package(files, version):
    """The same input gives the same bytes: fixed order, dates and modes, no compression."""
    files = {**files, "manifest.json": with_version(files["manifest.json"], version)}
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w", zipfile.ZIP_STORED) as archive:
        for name in sorted(files):
            member = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
            member.create_system = 3
            member.external_attr = 0o100644 << 16
            archive.writestr(member, files[name])
    return output.getvalue()


def write_new(path, data):
    """Never replaces a file. A failed write leaves none, so that it can be repeated."""
    try:
        stream = open(path, "xb")
    except FileExistsError:
        raise Refused(f"{path.name} exists already") from None
    try:
        with stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
    except BaseException:
        path.unlink()
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True, help="CalVer of the release")
    parser.add_argument("--commit", required=True)
    parser.add_argument("--output", type=Path, required=True, help=f"existing folder for {ASSET}")
    args = parser.parse_args()
    try:
        try:
            version = Version.parse(args.version)
        except ValueError:
            raise Refused("the version must be YYYY.MM.DD.N or YYYY.MM.DD.N-preview.P") from None
        data = package(files_at(Path(__file__).resolve().parents[1], args.commit), version)
        write_new(args.output / ASSET, data)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        reason = error if isinstance(error, Refused) else type(error).__name__
        parser.exit(1, f"Home Assistant package refused: {reason}\n")
    print(json.dumps({"asset": ASSET, "commit": args.commit, "version": str(version),
                      "integration_version": platform_versions(version).semver,
                      "sha256": hashlib.sha256(data).hexdigest(), "size": len(data)}, sort_keys=True))


if __name__ == "__main__":
    main()
