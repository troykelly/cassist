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
import time
import uuid


HEX = r"[0-9a-f]{64}"
LABEL = "app.cassist.oci-fixture"
TEST = "foreground::oci_supervisor_lifecycle"
PYTHON = "/usr/bin/python3"
STOP_BOUND = 6


def inspect_one(result):
    [item] = json.loads(result.stdout)
    return item


def passed(output):
    return (f"test {TEST} ... ok" in output.splitlines()
            and bool(re.search(r"^test result: ok\. 1 passed; 0 failed; 0 ignored;", output, re.M)))


def archive_binaries(archive, files, prefix):
    with tarfile.open(fileobj=archive, mode="w") as tar:
        for name, source in files.items():
            with os.fdopen(os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as binary:
                info = os.fstat(binary.fileno())
                if (not stat.S_ISREG(info.st_mode) or not info.st_size
                        or name != "stop.py" and not info.st_mode & 0o111):
                    raise ValueError("invalid fixture input")
                member = tarfile.TarInfo(f"{prefix}-{name}")
                member.size = info.st_size
                member.mode = 0o555
                tar.addfile(member, binary)
    archive.seek(0)


def check_pid1_stop(docker, owned, cid, helper, engine, *, restart=False, previous=None):
    docker("start", cid)
    mode = "probe" if not restart else ("probe-second" if previous else "probe-first")
    try:
        probe = docker("exec", cid, PYTHON, "-IB", helper, mode, engine, timeout=12)
    except subprocess.CalledProcessError:
        # PID 1 may have exited before exec. Never relay arbitrary image logs.
        try:
            if owned(cid)["State"]["Status"] == "exited":
                logs = docker("logs", "--tail", "1", cid, timeout=2)
                if b"cassist-oci: synthetic identity unavailable\n" in (logs.stdout, logs.stderr):
                    raise ValueError("PID 1 fixture needs working Python cryptography or /usr/bin/openssl in the pinned image") from None
        except (OSError, subprocess.SubprocessError):
            pass  # Log retrieval is optional; preserve the probe failure.
        raise
    receipt = probe.stdout
    if restart and (not re.fullmatch(rb"engine PID 1 ready [0-9a-f]{64}\n", receipt) or receipt == previous):
        raise ValueError("missing or repeated PID 1 readiness receipt")
    if (not restart and receipt != b"engine PID 1 ready\n") or not owned(cid)["State"]["Running"]:
        raise ValueError("engine PID 1 did not report readiness")
    # Unlike stop on an already exited container, sending an explicit signal
    # requires a running target. Do not let a runtime SIGKILL count as success.
    deadline = time.monotonic() + STOP_BOUND
    docker("kill", "--signal=SIGTERM", cid, timeout=STOP_BOUND)

    def remaining():
        left = deadline - time.monotonic()
        if left <= 0:
            raise ValueError("engine PID 1 stop deadline expired")
        return left

    result = docker("wait", cid, timeout=remaining())
    state = owned(cid, timeout=remaining())["State"]
    remaining()
    if result.stdout.strip() != b"0" or state["Status"] != "exited" or state["ExitCode"] != 0:
        raise ValueError("engine PID 1 did not stop cleanly after SIGTERM")
    return receipt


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

    def owned(reference, timeout=10):
        item = inspect_one(docker("container", "inspect", reference, timeout=timeout))
        if (not re.fullmatch(HEX, item["Id"]) or (reference != name and item["Id"] != reference)
                or item["Name"] != f"/{name}"
                or item["Config"]["Labels"].get(LABEL) != token):
            raise ValueError("container ownership mismatch")
        return item

    with tempfile.TemporaryFile(dir=scratch) as archive:
        engine, helper = f"/{name}-engine", f"/{name}-stop.py"
        files = {"engine": args.engine}
        restart = getattr(args, "pid1_restart", False)
        pid1 = args.pid1_stop or restart
        if pid1:
            files["stop.py"] = Path(__file__).with_name("oci_stop_fixture.py")
            entrypoint, command = PYTHON, ("-IB", helper, "launch-twice" if restart else "launch", engine)
            flags = ("--init=false", "--restart=no")
        else:
            files["test"] = args.test_binary
            entrypoint, command = f"/{name}-test", (TEST, "--ignored", "--exact", "--nocapture")
            flags = (f"--env=CASSIST_OCI_TEST_ENGINE={engine}",)
        archive_binaries(archive, files, name)
        cid = None
        try:
            docker(
                "create", "--name", name, "--label", f"{LABEL}={token}", "--cidfile", str(cidfile),
                "--pull=never", "--platform=linux/arm64", "--network=none", "--user=65532:65532",
                "--cap-drop=ALL", "--security-opt=no-new-privileges", "--no-healthcheck",
                "--workdir=/tmp", "--env=TMPDIR=/tmp", *flags,
                "--entrypoint", entrypoint, args.image, *command,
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
            if pid1 and (settings.get("Init") is not False or settings["PidMode"] not in ("", "private")
                         or settings["RestartPolicy"]["Name"] != "no"
                         or config["Entrypoint"] != [entrypoint] or config["Cmd"] != list(command)):
                raise ValueError("created container does not match the PID 1 contract")
            docker("cp", "-", f"{cid}:/", timeout=30, stdin=archive)
            if pid1:
                first = check_pid1_stop(docker, owned, cid, helper, engine, restart=restart)
                if restart:
                    check_pid1_stop(docker, owned, cid, helper, engine, restart=True, previous=first)
                return
            docker("start", "--attach", cid, timeout=60)
            state = owned(cid)["State"]
            # An attached client can return no stdout even on a clean exit.
            result = docker("logs", "--tail", "20", cid)
            if state["Status"] != "exited" or state["ExitCode"] != 0 or not passed(result.stdout.decode()):
                raise ValueError("expected exactly one passing OCI lifecycle test")
        finally:
            # The unique label and name protect even recovery after a failed create.
            term = signal.signal(signal.SIGTERM, signal.SIG_IGN)
            interrupt = signal.signal(signal.SIGINT, signal.SIG_IGN)
            try:
                item = owned(name)
                docker("rm", "--force", item["Id"])
            except (subprocess.SubprocessError, ValueError, KeyError) as error:
                raise RuntimeError(f"cannot confirm cleanup of {name} (known ID: {cid})") from error
            finally:
                signal.signal(signal.SIGINT, interrupt)
                signal.signal(signal.SIGTERM, term)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket", type=Path, required=True, help="local Docker daemon Unix socket")
    parser.add_argument("--image", required=True, help="full local sha256 image ID")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--test-binary", type=Path, help="native lan_service test executable")
    mode.add_argument("--pid1-stop", action="store_true", help="test external SIGTERM with the engine as PID 1")
    mode.add_argument("--pid1-restart", action="store_true", help="check two clean PID 1 cycles in the same container")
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
    if args.pid1_restart:
        print("OCI lifecycle fixture: two clean PID 1 cycles passed in the same container")
    else:
        print("OCI lifecycle fixture: one test passed")


if __name__ == "__main__":
    main()
