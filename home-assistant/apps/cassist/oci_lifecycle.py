#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Opt-in, build-free ARM64 OCI test. Not an app installer."""

import argparse
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import tarfile
import tempfile
import uuid


HEX = r"[0-9a-f]{64}"
LABEL = "app.cassist.oci-fixture"
TEST = "foreground::oci_supervisor_lifecycle"


def inspect_one(result):
    [item] = json.loads(result.stdout)
    return item


def passed(output):
    return (f"test {TEST} ... ok" in output.splitlines()
            and bool(re.search(r"^test result: ok\. 1 passed; 0 failed; 0 ignored;", output, re.M)))


def archive_binaries(archive, paths, prefix):
    with tarfile.open(fileobj=archive, mode="w") as tar:
        for source, name in zip(paths, ("test", "engine"), strict=True):
            with os.fdopen(os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as binary:
                info = os.fstat(binary.fileno())
                if not stat.S_ISREG(info.st_mode) or not info.st_mode & 0o111 or not info.st_size:
                    raise ValueError("both inputs must be nonempty regular executables")
                member = tarfile.TarInfo(f"{prefix}-{name}")
                member.size = info.st_size
                member.mode = 0o555
                tar.addfile(member, binary)
    archive.seek(0)


def run(args, scratch):
    token = uuid.uuid4().hex
    name = f"cassist-oci-{token}"
    cidfile = scratch / "cid"
    endpoint = f"unix://{args.socket}"

    def docker(*words, timeout=10, stdin=None):
        return subprocess.run(
            ["docker", "--config", str(scratch), "--host", endpoint, *words],
            env={"PATH": os.defpath}, stdin=stdin if stdin is not None else subprocess.DEVNULL,
            capture_output=True, timeout=timeout, check=True,
        )

    host = docker("info", "--format", "{{.OSType}} {{.Architecture}}").stdout.strip()
    if host not in (b"linux aarch64", b"linux arm64"):
        raise ValueError("the local Docker daemon must run Linux ARM64")
    image = inspect_one(docker("image", "inspect", args.image))
    if (image["Id"] != args.image or image["Os"] != "linux" or image["Architecture"] != "arm64"
            or image["Config"].get("Volumes")):
        raise ValueError("expected the exact local Linux ARM64 image without volumes")

    def owned(reference):
        item = inspect_one(docker("container", "inspect", reference))
        if (not re.fullmatch(HEX, item["Id"]) or item["Name"] != f"/{name}"
                or item["Config"]["Labels"].get(LABEL) != token):
            raise ValueError("container ownership mismatch")
        return item

    with tempfile.TemporaryFile(dir=scratch) as archive:
        archive_binaries(archive, (args.test_binary, args.engine), name)
        cid = None
        try:
            docker(
                "create", "--name", name, "--label", f"{LABEL}={token}", "--cidfile", str(cidfile),
                "--pull=never", "--platform=linux/arm64", "--network=none", "--user=65532:65532",
                "--cap-drop=ALL", "--security-opt=no-new-privileges", "--no-healthcheck",
                "--workdir=/tmp", "--env=TMPDIR=/tmp", f"--env=CASSIST_OCI_TEST_ENGINE=/{name}-engine",
                "--entrypoint", f"/{name}-test", args.image, TEST, "--ignored", "--exact", "--nocapture",
            )
            cid = cidfile.read_text(encoding="ascii").strip()
            if not re.fullmatch(HEX, cid):
                raise ValueError("invalid container ID")
            item = owned(cid)
            config, settings = item["Config"], item["HostConfig"]
            if (item["Id"] != cid or item["Image"] != args.image or item["Mounts"]
                    or config["User"] != "65532:65532" or settings["NetworkMode"] != "none"
                    or settings["CapDrop"] != ["ALL"] or settings.get("CapAdd") or settings["Privileged"]
                    or not any(option in ("no-new-privileges", "no-new-privileges:true")
                               for option in settings.get("SecurityOpt", []))):
                raise ValueError("created container does not match the isolation contract")
            docker("cp", "-", f"{cid}:/", timeout=30, stdin=archive)
            docker("start", "--attach", cid, timeout=60)
            state = owned(cid)["State"]
            # An attached client can return no stdout even on a clean exit.
            result = docker("logs", "--tail", "20", cid)
            if state["Status"] != "exited" or state["ExitCode"] != 0 or not passed(result.stdout.decode()):
                raise ValueError("expected exactly one passing OCI lifecycle test")
        finally:
            # The unique label and name protect even recovery after a failed create.
            signal.signal(signal.SIGTERM, signal.SIG_IGN)
            signal.signal(signal.SIGINT, signal.SIG_IGN)
            try:
                item = owned(name)
                docker("rm", "--force", item["Id"])
            except (subprocess.SubprocessError, ValueError, KeyError) as error:
                raise RuntimeError(f"cannot confirm cleanup of {name} (known ID: {cid})") from error


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket", type=Path, required=True, help="local Docker daemon Unix socket")
    parser.add_argument("--image", required=True, help="full local sha256 image ID")
    parser.add_argument("--test-binary", type=Path, required=True, help="native lan_service test executable")
    parser.add_argument("--engine", type=Path, required=True, help="matching native cassist-engine executable")
    args = parser.parse_args()
    if not re.fullmatch(f"sha256:{HEX}", args.image):
        parser.error("--image must be a full lowercase sha256 image ID")
    if not args.socket.is_absolute() or not args.socket.is_socket():
        parser.error("--socket must name an absolute local Unix socket")
    if os.uname().sysname != "Linux" or os.uname().machine != "aarch64":
        parser.error("run on native Linux ARM64")

    def stop(signum, _frame):
        raise RuntimeError(f"interrupted by signal {signum}")

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    with tempfile.TemporaryDirectory(prefix="cassist-oci-") as scratch:
        try:
            run(args, Path(scratch))
        except (OSError, subprocess.SubprocessError, ValueError, KeyError, RuntimeError) as error:
            parser.exit(1, f"OCI lifecycle fixture failed: {error}\n")
    print("OCI lifecycle fixture: one test passed")


if __name__ == "__main__":
    main()
