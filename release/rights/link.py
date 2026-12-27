# SPDX-License-Identifier: Apache-2.0
"""Run the existing CI release link once and inspect its private output."""

import argparse
from contextlib import ExitStack, contextmanager, suppress
import hashlib
import json
import os
from pathlib import Path
import re
import selectors
import shutil
import signal
import stat
import struct
import subprocess
import sys
import tempfile
import time

from release.rights.engine import RING, SOURCE, TARGETS
from release.rights import _arm64_archive
from release.rights.ha_client import ClientPreparationRefused, prepare

CORE = "ring_core_0_17_14_"
MAX_BINARY = _arm64_archive.MAX_BINARY
MAX_ARCHIVE = 64 * 1024 * 1024
MAX_RECEIPT = 16 * 1024 * 1024
MAX_MEMBERS = 512
MEMBER = re.compile(rb"[A-Za-z0-9_][A-Za-z0-9_.+-]*\.o")
ACTIVATION_TEST = "foreground::supervisor_activation_boots_matching_child_and_restart_discards_authority"
RUNTIME_LIMIT = 8192
RUNTIME_TIMEOUT = 120
CLEANUP_TIMEOUT = 3
ACTIVATION_WITNESS = b"CASSIST_POST_LINK_ACTIVATION_OK\n"
HA_CLIENT_WITNESS = rb"CASSIST_POST_LINK_HA_CUSTODY_OK ([0-9]{1,5})\n"
PLAYER_TEST = "network::home_assistants_client_controls_the_running_player"
# It contains more than a minute of silence on purpose.
PLAYER_TIMEOUT = 200
PLAYER_WITNESS = rb"CASSIST_PLAYER_LINK_HA_OK waited=([0-9]{1,2})\n"
PLAYER_STOPPED = re.compile(rb"CASSIST_PLAYER_LINK_HA_STOPPED after=([a-z-]{1,20}) "
                            rb"(?:ended|failed ([A-Za-z]{1,40})((?: [^ \n]{1,80}){0,40}))\n")
PLAYER_FRAME = re.compile(rb" ([A-Za-z_]{1,40}\.py:[0-9]{1,5})(?= |$)")
ARM64_LINUX = "aarch64-unknown-linux-gnu"


class Refused(ValueError):
    pass


class CleanupUnconfirmed(Refused):
    pass


class ActivationReceiptRefused(Refused):
    pass


class PlayerClientRefused(Refused):
    """Its text has only fixed words, an error type, and names of files with lines."""


@contextmanager
def receipt_stage(label):
    try:
        yield
    except (AttributeError, KeyError, TypeError, ValueError, OSError) as exc:
        raise ActivationReceiptRefused(label) from exc


@contextmanager
def private_build_directory(parent):
    directory = tempfile.mkdtemp(prefix="cassist-link-", dir=parent)
    try:
        yield directory
    except CleanupUnconfirmed:
        raise  # A live process may still use the directory.
    except BaseException:
        # Already refusing: a cleanup error must not replace the original cause.
        with suppress(OSError):
            shutil.rmtree(directory)
        raise
    shutil.rmtree(directory)


def require(ok):
    if not ok:
        raise Refused()


def safe_path(path, base, parts):
    path = Path(path)
    require(path == base.joinpath(*parts) and path.resolve(strict=True) == path)
    return path


def read_bytes(path, maximum):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and 0 < info.st_size <= maximum)
    with path.open("rb") as stream:
        data = stream.read(maximum + 1)
    require(len(data) == info.st_size)
    return data


def outputs(receipt, root, base, target):
    require(0 < len(receipt) <= MAX_RECEIPT)
    engine_id = f"{(root / 'engine').as_uri().replace('file:', 'path+file:', 1)}#cassist-engine@0.0.0"
    target_dir = base / target / "release"
    bins, rings, finished = [], [], []
    for line in receipt.splitlines():
        event = json.loads(line)
        reason = event.get("reason")
        if reason == "build-finished":
            finished.append(event.get("success"))
        if (reason == "compiler-artifact" and event.get("package_id") == engine_id and
                (event.get("executable") is not None or event.get("target", {}).get("kind") == ["bin"])):
            bins.append(event)
        if reason == "build-script-executed" and event.get("package_id") == f"{SOURCE}#{RING}":
            rings.append(event)
    require(finished == [True] and len(bins) == len(rings) == 1)
    binary, ring = bins[0], rings[0]
    spec = binary["target"]
    require(spec["name"] == "cassist-engine" and spec["kind"] == spec["crate_types"] == ["bin"] and
            spec["src_path"] == str(root / "engine/src/main.rs") and binary["fresh"] is False and
            binary["profile"]["test"] is False and binary["profile"]["opt_level"] == "3")
    executable = safe_path(binary["executable"], target_dir, ("cassist-engine",))
    require(binary["filenames"] == [str(executable)])
    out = Path(ring["out_dir"])
    require(re.fullmatch(r"[0-9a-f]+", out.parent.name) is not None)
    safe_path(out, target_dir, ("build", "ring", out.parent.name, "out"))
    require(ring["linked_paths"] == [f"native={out}"] and
            ring["linked_libs"] == [f"static={CORE}", f"static={CORE}_test"])
    return executable, safe_path(out / f"lib{CORE}.a", out, (f"lib{CORE}.a",))


def activation_harness(receipt, root, base, target, engine, name="lan_service", role="activation"):
    engine_id = f"{(root / 'engine').as_uri().replace('file:', 'path+file:', 1)}#cassist-engine@0.0.0"
    with receipt_stage(f"{role} Cargo receipt JSON"):
        require(0 < len(receipt) <= MAX_RECEIPT)
        events = [json.loads(line) for line in receipt.splitlines()]
        require(all(isinstance(event, dict) for event in events))
    with receipt_stage(f"{role} Cargo build-finished success"):
        require([e.get("success") for e in events if e.get("reason") == "build-finished"] == [True])
    with receipt_stage(f"{role} Cargo executable inventory and package"):
        executables = [e for e in events if e.get("reason") == "compiler-artifact" and
                       (e.get("executable") is not None or e.get("package_id") == engine_id and
                        e.get("target", {}).get("kind") in (["bin"], ["test"]))]
        require(len(executables) == 2 and all(e.get("package_id") == engine_id for e in executables))

    def select(kind, source, name):
        matches = [e for e in executables if e["target"]["kind"] == [kind]]
        require(len(matches) == 1)
        event = matches[0]
        spec = event["target"]
        require(spec["crate_types"] == ["bin"] and event["profile"]["opt_level"] == "3" and
                event["profile"]["test"] is (kind == "test") and spec["name"] == name and
                spec["src_path"] == str(root / source))
        return event

    with receipt_stage(f"{role} Cargo normal engine role"):
        binary = select("bin", "engine/src/main.rs", "cassist-engine")
    with receipt_stage(f"{role} Cargo normal engine path and filenames"):
        require(binary["executable"] == str(engine) and binary["filenames"] == [str(engine)])
    with receipt_stage(f"{role} Cargo normal engine freshness"):
        require(binary["fresh"] is True)
    with receipt_stage(f"{role} Cargo integration harness role"):
        test = select("test", f"engine/tests/{name}.rs", name)
    with receipt_stage(f"{role} Cargo integration harness executable name"):
        require(isinstance(test["executable"], str))
        match = re.fullmatch(re.escape(name) + r"-([0-9a-f]{16})", Path(test["executable"]).name)
        require(match is not None)
    # Cargo 1.100 stores tests under the package's hashed compilation unit.
    parts = (target, "release", "build", "cassist-engine", match[1], "out", match[0])
    with receipt_stage(f"{role} Cargo integration harness unit path"):
        require(test["executable"] == str(base.joinpath(*parts)))
    with receipt_stage(f"{role} Cargo integration harness canonical file"):
        harness = safe_path(test["executable"], base, parts)
    with receipt_stage(f"{role} Cargo integration harness filenames"):
        require(test["filenames"] == [str(harness)])
    with receipt_stage(f"{role} Cargo integration harness freshness"):
        require(test["fresh"] is False)
    return harness


def executable_identity(stream, path):
    def identity(info):
        require(stat.S_ISREG(info.st_mode) and bool(info.st_mode & stat.S_IXUSR) and
                0 < info.st_size <= MAX_BINARY)
        return (info.st_dev, info.st_ino, info.st_mode, info.st_size, info.st_mtime_ns, info.st_nlink, info.st_ctime_ns)

    require(path.resolve(strict=True) == path)
    initial = identity(os.fstat(stream.fileno()))
    require(identity(path.lstat()) == initial)
    return initial


def executable_snapshot(stream, path):
    initial = executable_identity(stream, path)
    stream.seek(0)
    data = stream.read(MAX_BINARY + 1)
    require(len(data) == initial[3] and executable_identity(stream, path) == initial)
    return initial, hashlib.sha256(data).hexdigest()


def read_arm64_executable(stream, path):
    initial = executable_identity(stream, path)
    # Cargo may hard-link its profile executable to another output in this
    # private tree. Pin the observed link count rather than assume it is one.
    require(initial[5] > 0 and os.fstat(stream.fileno()).st_uid == os.geteuid())
    stream.seek(0)
    data = bytearray(initial[3])  # The existing ELF inspection needs random access.
    with memoryview(data) as view:
        pos = 0
        while pos < len(view):
            count = stream.readinto(view[pos:pos + _arm64_archive.CHUNK])
            require(count is not None and count > 0)
            pos += count
    require(not stream.read(1) and executable_identity(stream, path) == initial)
    return data, initial


def open_executable(path):
    return os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb")


def runtime_pass(output, ha_client=False):
    match = re.fullmatch(rb"\s*running 1 test\n" + (HA_CLIENT_WITNESS if ha_client else b"") + re.escape(ACTIVATION_WITNESS) +
                         rb"\.\n+test result: ok\. 1 passed; 0 failed; 0 ignored; "
                         rb"0 measured; [0-9]+ filtered out; finished in [0-9]+\.[0-9]+s\s*", output)
    require(match is not None)
    if ha_client:
        elapsed = int(match.group(1))
        require(0 <= elapsed <= 16000)
        return elapsed
    return None


def process_group_exists(pid):
    try:
        os.killpg(pid, 0)
    except ProcessLookupError:
        return False
    return True


def wait_until(condition, deadline):
    while not condition():
        remaining = deadline - time.monotonic()
        require(remaining > 0)
        time.sleep(min(0.01, remaining))


def terminal_leader(pid):
    # Observe terminal state without releasing the PID that pins the PGID.
    return os.waitid(os.P_PID, pid, os.WEXITED | os.WNOHANG | os.WNOWAIT)


def reap_activation(proc):
    # A normal Popen.wait may treat ECHILD as exit 0; that is not evidence.
    pid, status = os.waitpid(proc.pid, os.WNOHANG)
    require(pid == proc.pid)
    proc.returncode = os.waitstatus_to_exitcode(status)
    return proc.returncode


def cleanup_activation(proc, owned):
    deadline = time.monotonic() + CLEANUP_TIMEOUT
    try:
        if owned:
            terminal_leader(proc.pid)  # ECHILD means ownership is unconfirmed; do not signal.
            os.killpg(proc.pid, signal.SIGKILL)
            wait_until(lambda: terminal_leader(proc.pid), deadline)
            reap_activation(proc)  # Only reap a known-dead leader.
        # After release only observe. A zombie descendant or reused PGID
        # may make the result unconfirmed; never signal on that evidence.
        wait_until(lambda: not process_group_exists(proc.pid), deadline)
    except BaseException as exc:
        raise CleanupUnconfirmed() from exc


def collect_activation(proc, deadline, ha_client=False):
    return runtime_pass(collect_runtime(proc, deadline), ha_client)


def collect_runtime(proc, deadline):
    output, errors = bytearray(), bytearray()
    with selectors.DefaultSelector() as selector:
        selector.register(proc.stdout, selectors.EVENT_READ, output)
        selector.register(proc.stderr, selectors.EVENT_READ, errors)
        while selector.get_map():
            remaining = deadline - time.monotonic()
            require(remaining > 0)
            ready = selector.select(remaining)
            require(bool(ready))
            for key, _ in ready:
                data = os.read(key.fd, min(4096, RUNTIME_LIMIT + 1 - len(key.data)))
                if not data:
                    selector.unregister(key.fileobj)
                else:
                    key.data.extend(data)
                    require(len(key.data) <= RUNTIME_LIMIT)
    require(not errors)
    return bytes(output)


def run_activation(harness, private, ha_python=None, checkout=None):
    start = time.monotonic()
    deadline = start + RUNTIME_TIMEOUT
    env = {"PATH": "/usr/bin:/bin", "HOME": str(private), "TMPDIR": str(private), "LANG": "C", "LC_ALL": "C",
           "CASSIST_SYNTHETIC_POST_LINK_TEST": "1"}
    if ha_python is not None:
        env.update(CASSIST_SYNTHETIC_HA_PYTHON=str(ha_python), CASSIST_SYNTHETIC_HA_CHECKOUT=str(checkout))
    command = [str(harness), "--exact", ACTIVATION_TEST, "--test-threads=1", "--format=terse"]
    client_elapsed = run_runtime(command, private, env, deadline,
                                 lambda proc: collect_activation(proc, deadline, ha_python is not None))
    return int((time.monotonic() - start) * 1000), client_elapsed


def player_pass(output):
    match = re.fullmatch(rb"\s*running 1 test\n" + PLAYER_WITNESS +
                         rb"\.\n+test result: ok\. 1 passed; 0 failed; 0 ignored; "
                         rb"0 measured; [0-9]+ filtered out; finished in [0-9]+\.[0-9]+s\s*", output)
    if match is None:
        raise PlayerClientRefused(player_stopped(output))
    return int(match.group(1))


def player_stopped(output):
    """Where the client stopped. Whatever else the output holds is never repeated."""
    match = PLAYER_STOPPED.search(output)
    if match is None:
        return "no report from the client"
    after, error, frames = match.groups()
    if error is None:
        return f"client ended after {after.decode()}"
    lines = [frame.decode() for frame in PLAYER_FRAME.findall(frames)]
    return " ".join([f"client failed after {after.decode()}: {error.decode()}", *lines[-6:]])


def run_player(harness, private, ha_python):
    start = time.monotonic()
    deadline = start + PLAYER_TIMEOUT
    env = {"PATH": "/usr/bin:/bin", "HOME": str(private), "TMPDIR": str(private), "LANG": "C", "LC_ALL": "C",
           "CASSIST_SYNTHETIC_HA_PYTHON": str(ha_python)}
    # Ignored elsewhere, where Cargo reports that. Here it must run.
    command = [str(harness), "--ignored", "--exact", PLAYER_TEST, "--test-threads=1", "--format=terse"]
    waited = run_runtime(command, private, env, deadline, lambda proc: player_pass(collect_runtime(proc, deadline)))
    return int((time.monotonic() - start) * 1000), waited


def eligible_exec_pass(output):
    require(output == b"CASSIST_POST_LINK_ELIGIBLE_EXEC_OK\n")


def run_eligible_exec(original, exe, expected, private, ha_python, checkout):
    start = time.monotonic()
    deadline = start + RUNTIME_TIMEOUT
    env = {"PATH": "/usr/bin:/bin", "HOME": str(private), "TMPDIR": str(private), "LANG": "C", "LC_ALL": "C"}
    command = [str(ha_python), "-I", "-B", str(checkout / "release/rights/eligible_exec.py"),
               str(checkout), str(original.fileno()), str(exe), expected[1]]
    run_runtime(command, private, env, deadline,
                lambda proc: eligible_exec_pass(collect_runtime(proc, deadline)), pass_fds=(original.fileno(),))
    return int((time.monotonic() - start) * 1000)


def run_runtime(command, private, env, deadline, collect, *, pass_fds=()):
    proc = subprocess.Popen(command, cwd=private, env=env, pass_fds=pass_fds,
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            start_new_session=True)
    owned = True
    try:
        result = collect(proc)
        def successful_leader():
            terminal = terminal_leader(proc.pid)
            if terminal is None:
                return False
            # A failed helper may have lost its descendants. Refuse while
            # the unreaped leader still pins the group for emergency cleanup.
            require(terminal.si_code == os.CLD_EXITED and terminal.si_status == 0)
            return True

        wait_until(successful_leader, deadline)
        # Once the reap is attempted, do not signal even if it fails or is interrupted.
        owned = False
        try:
            status = reap_activation(proc)
        except BaseException as exc:
            raise CleanupUnconfirmed() from exc
        require(status == 0 and not process_group_exists(proc.pid))
    except BaseException:
        cleanup_activation(proc, owned)
        raise
    finally:
        proc.stdout.close()
        proc.stderr.close()
    return result


def gnu_build_id(data, notes):
    found = {}
    for offset, size in notes:
        end = offset + size
        require(size <= 65536)
        while offset < end:
            require(offset + 12 <= end)
            name_size, desc_size, kind = struct.unpack_from("<III", data, offset)
            name = offset + 12
            desc = name + ((name_size + 3) & ~3)
            following = desc + ((desc_size + 3) & ~3)
            require(following <= end)
            if kind == 3 and data[name:name + name_size] == b"GNU\0":
                require(0 < desc_size <= 128)
                found[offset] = data[desc:desc + desc_size]
            offset = following
    require(len(found) <= 1)
    return hashlib.sha256(next(iter(found.values()))).hexdigest() if found else None


def native(data, target, *, object_file=False):
    """Check actual native header; count declared dynamic-library entries only."""
    arm = target.startswith("aarch64-")
    if target.endswith("linux-gnu"):
        require(len(data) >= 64 and data[:7] == b"\x7fELF\x02\x01\x01")
        kind, machine, version = struct.unpack_from("<HHI", data, 16)
        require(version == 1 and machine == (183 if arm else 62))
        if object_file:
            require(kind == 1)
            return None
        require(kind in (2, 3))
        start = struct.unpack_from("<Q", data, 32)[0]
        width, count = struct.unpack_from("<HH", data, 54)
        require(start >= 64 and width == 56 and 0 < count <= 128 and start + width * count <= len(data))
        interp = 0
        dynamic, notes = [], []
        for i in range(count):
            cmd, _, offset, _, _, size, _, _ = struct.unpack_from("<II6Q", data, start + i * width)
            require(offset + size <= len(data))
            if cmd == 3:
                require(size > 1 and data[offset + size - 1] == 0)
                interp += 1
            elif cmd == 2:
                dynamic.append((offset, size))
            elif cmd == 4:
                notes.append((offset, size))
        require(interp == 1 and len(dynamic) == 1)
        offset, size = dynamic[0]
        require(size > 0 and size % 16 == 0 and size <= 65536)
        needed = 0
        for tag, _ in struct.iter_unpack("<qQ", data[offset:offset + size]):
            if tag == 0:
                require(needed > 0)
                return needed, gnu_build_id(data, notes)
            needed += tag == 1
        raise Refused()
    require(len(data) >= 32 and data[:4] == b"\xcf\xfa\xed\xfe")
    cpu, _, kind, count, size = struct.unpack_from("<5I", data, 4)
    require(cpu == (0x0100000C if arm else 0x01000007))
    if object_file:
        require(kind == 1)
        return None
    require(kind == 2 and 0 < count <= 512 and 32 + size <= len(data))
    offset, end, needed, platforms, uuid = 32, 32 + size, 0, [], None
    for _ in range(count):
        require(offset + 8 <= end)
        cmd, width = struct.unpack_from("<II", data, offset)
        require(width >= 8 and width % 8 == 0 and offset + width <= end)
        if cmd in (0xC, 0x80000018, 0x8000001F, 0x20, 0x80000023):
            require(width >= 24)
            name = struct.unpack_from("<I", data, offset + 8)[0]
            require(24 <= name < width and data[offset + name] != 0 and
                    data.find(b"\0", offset + name, offset + width) != -1)
            needed += 1
        elif cmd == 0x32:  # LC_BUILD_VERSION
            require(width >= 24)
            platform, _, _, tools = struct.unpack_from("<4I", data, offset + 8)
            require(width == 24 + tools * 8)
            platforms.append(platform)
        elif cmd in (0x24, 0x25, 0x2F, 0x30):  # legacy LC_VERSION_MIN_* commands
            require(width == 16)
            platforms.append(1 if cmd == 0x24 else -1)
        elif cmd == 0x1B:  # LC_UUID
            require(width == 24 and uuid is None)
            uuid = hashlib.sha256(data[offset + 8:offset + 24]).hexdigest()
        offset += width
    require(offset == end and needed > 0 and platforms == [1])
    return needed, uuid


def archive(data, target):
    """Parse regular GNU/BSD ar; hash objects separately, never extract names."""
    require(data.startswith(b"!<arch>\n"))
    pos, symbol_table, long_names = 8, False, None
    seen, hashes = set(), []
    while pos < len(data):
        require(len(seen) < MAX_MEMBERS and pos + 60 <= len(data))
        hdr = data[pos:pos + 60]
        name, width = hdr[:16].rstrip(b" "), hdr[48:58].rstrip(b" ")
        require(hdr[58:] == b"`\n" and re.fullmatch(rb"[0-9]+", width) is not None)
        size = int(width)
        start, end = pos + 60, pos + 60 + size
        require(end + size % 2 <= len(data) and (size % 2 == 0 or data[end:end + 1] == b"\n"))
        pos = end + size % 2
        if name.startswith(b"#1/"):
            require(re.fullmatch(rb"[0-9]+", name[3:]) is not None)
            name_size = int(name[3:])
            require(0 < name_size <= 256 and name_size < size)
            name = data[start:start + name_size].rstrip(b"\0")
            start += name_size
        if name in (b"/", b"/SYM64/", b"__.SYMDEF", b"__.SYMDEF SORTED", b"__.SYMDEF_64", b"__.SYMDEF_64 SORTED"):
            require(not symbol_table and not seen and start < end)
            symbol_table = True
            continue
        if name == b"//":
            require(long_names is None and not seen and start < end)
            long_names = {}
            cursor = start
            while cursor < end:
                stop = data.find(b"/\n", cursor, end)
                if stop == -1:
                    require(data[cursor:end] == b"\n")
                    break
                value = data[cursor:stop]
                require(len(long_names) < MAX_MEMBERS and MEMBER.fullmatch(value) is not None)
                long_names[cursor - start] = value
                cursor = stop + 2
            continue
        if name.startswith(b"/"):
            require(re.fullmatch(rb"[0-9]+", name[1:]) is not None and long_names is not None)
            name = long_names.get(int(name[1:]), b"")
        else:
            name = name.removesuffix(b"/")
        require(MEMBER.fullmatch(name) is not None and name not in seen)
        seen.add(name)
        content = data[start:end]
        native(content, target, object_file=True)
        hashes.append(hashlib.sha256(content).digest())
    require(symbol_table and hashes)
    return len(hashes), hashlib.sha256(b"".join(hashes)).hexdigest()


def ring_symbols(path, target):
    if target.endswith("linux-gnu"):
        cmd = ["nm", "--defined-only", "--format=posix", path]
    else:
        cmd = ["xcrun", "nm", "-U", "-P", path]
    result = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                            check=True, timeout=30, env={**os.environ, "LC_ALL": "C"})
    require(0 < len(result.stdout) <= 16 * 1024 * 1024)
    prefix = (CORE if target.endswith("linux-gnu") else "_" + CORE).encode()
    count = sum(line.startswith(prefix) for line in result.stdout.splitlines())
    require(count > 0)
    return count


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, choices=TARGETS)
    parser.add_argument("--native-activation", action="store_true")
    parser.add_argument("--native-ha-client", action="store_true", help="require the synthetic Python client through Linux Read custody on native CI")
    parser.add_argument("--native-eligible-exec", action="store_true",
                        help="require the separate synthetic selected-FD exec witness on native CI")
    parser.add_argument("--native-player-client", action="store_true",
                        help="require Home Assistant's player client against the running player on native CI")
    parser.add_argument("--commit")
    args = parser.parse_args()
    if args.native_ha_client and not args.native_activation:
        parser.error("--native-ha-client requires --native-activation")
    if args.native_eligible_exec and not args.native_ha_client:
        parser.error("--native-eligible-exec requires --native-activation and --native-ha-client")
    if args.native_player_client and not args.native_ha_client:
        parser.error("--native-player-client requires --native-activation and --native-ha-client")
    target = args.target
    stage = "private build directory"
    try:
        root = Path.cwd().resolve()
        stage = "clean checkout identity"
        git = lambda *args: subprocess.check_output(["git", *args], stderr=subprocess.DEVNULL,
                                                    timeout=15).strip()
        commit = git("rev-parse", "HEAD")
        require(re.fullmatch(rb"[0-9a-f]{40}|[0-9a-f]{64}", commit) is not None and
                not git("status", "--porcelain"))
        if target == ARM64_LINUX and os.environ.get("GITHUB_ACTIONS") == "true":
            require(os.environ.get("GITHUB_SHA") == commit.decode("ascii"))
        if args.native_activation:
            stage = "exact native Linux activation inputs"
            require(native_inputs(target, args.commit, commit, sys.platform, os.uname().machine))
        else:
            require(args.commit is None and not args.native_ha_client)
        stage = "private build directory"
        with private_build_directory(os.environ["RUNNER_TEMP"]) as temp, ExitStack() as held:
            base = Path(temp).resolve()
            cargo_env = {**os.environ, "CARGO_TARGET_DIR": str(base)}
            stage = "locked Cargo release build"
            receipt = base / "cargo.jsonl"
            with receipt.open("xb") as stream:
                subprocess.run(["cargo", "build", "--locked", "--offline", "--workspace", "--release",
                                "--target", target, "--message-format=json"], stdout=stream,
                               stderr=subprocess.DEVNULL, check=True,
                                env=cargo_env)
            stage = "Cargo output selection"
            exe, ar = outputs(read_bytes(receipt, MAX_RECEIPT), root, base, target)
            if args.native_activation:
                stage = "original release executable identity"
                original = held.enter_context(open_executable(exe))
                expected = executable_snapshot(original, exe)
            stage = "native executable header and dependencies"
            if target == ARM64_LINUX:
                original = held.enter_context(open_executable(exe))
                binary, arm64_identity = read_arm64_executable(original, exe)
            else:
                binary = read_bytes(exe, MAX_BINARY)
            needed, identifier = native(binary, target)
            stage = "ring archive and object headers"
            archived = read_bytes(ar, MAX_ARCHIVE)
            members, digest = archive(archived, target)
            stage = "defined ring symbol observations"
            symbols = ring_symbols(exe, target)
            stage = "unchanged checkout identity"
            require(git("rev-parse", "HEAD") == commit and not git("status", "--porcelain"))
            evidence = {"commit": commit.decode("ascii"), "target": target,
                        "scope": "post-link-observation", "release_rights": "blocked",
                        "format": "ELF64" if target.endswith("linux-gnu") else "Mach-O64",
                        "machine": target.split("-")[0], "binary_sha256": hashlib.sha256(binary).hexdigest(),
                        "build_id_or_uuid_sha256": identifier,
                        "ring_archive_sha256": hashlib.sha256(archived).hexdigest(), "ring_object_count": members,
                        "ring_ordered_object_hashes_sha256": digest, "ring_defined_symbol_count": symbols,
                        "declared_dynamic_library_count": needed}
            if target == ARM64_LINUX:
                stage = "private ARM64 archive and independent readback"
                del binary, archived
                require(executable_identity(original, exe) == arm64_identity)
                size, archive_digest = _arm64_archive.verify_private_archive(
                    base, original, arm64_identity[3], evidence["binary_sha256"])
                require(executable_identity(original, exe) == arm64_identity and
                        git("rev-parse", "HEAD") == commit and not git("status", "--porcelain"))
                evidence.update(private_archive_format=_arm64_archive.FORMAT,
                                private_archive_size=size, private_archive_sha256=archive_digest)
            if args.native_activation:
                stage = "original release executable identity"
                require(expected[1] == evidence["binary_sha256"] and executable_snapshot(original, exe) == expected)
                stage = "locked Cargo activation harness compile"
                test_receipt = base / "cargo-test.jsonl"
                with test_receipt.open("xb") as stream:
                    subprocess.run(["cargo", "test", "--locked", "--offline", "--release", "--target", target,
                                    "--test", "lan_service", "--no-run", "--message-format=json"],
                                   stdout=stream, stderr=subprocess.DEVNULL, check=True, env=cargo_env,
                                   stdin=subprocess.DEVNULL)
                stage = "read private activation Cargo receipt"
                harness = activation_harness(read_bytes(test_receipt, MAX_RECEIPT), root, base, target, exe)
                stage = "release executable path and held file after harness compile"
                actual = executable_snapshot(original, exe)
                stage = "release executable bytes after harness compile"
                require(actual[1] == expected[1])
                stage = "release executable metadata after harness compile"
                require(actual[0][:-1] == expected[0][:-1])
                stage = "release executable ctime after harness compile"
                require(actual[0][-1] == expected[0][-1])
                with open_executable(harness) as test:
                    expected_test = executable_snapshot(test, harness)
                    private = base / "runtime"
                    private.mkdir(mode=0o700)
                    ha_python = None
                    if args.native_ha_client:
                        stage = "private native synthetic client wheels"
                        client_dir = private / "ha-client"
                        client_dir.mkdir(mode=0o700)
                        ha_python, prepare_ms = prepare(client_dir)
                    stage = "exact checkout and executable continuity before activation"
                    require(git("rev-parse", "HEAD") == commit and not git("status", "--porcelain"))
                    require(executable_snapshot(original, exe) == expected and
                            executable_snapshot(test, harness) == expected_test)
                    stage = "bounded synthetic activation"
                    elapsed, client_ms = run_activation(harness, private, ha_python, root)
                    stage = "executable and checkout continuity after activation"
                    require(executable_snapshot(original, exe) == expected and
                            executable_snapshot(test, harness) == expected_test and
                            git("rev-parse", "HEAD") == commit and not git("status", "--porcelain"))
                    if args.native_eligible_exec:
                        stage = "bounded synthetic eligible FD execution"
                        eligible_dir = private / "eligible-exec"
                        eligible_dir.mkdir(mode=0o700)
                        eligible_ms = run_eligible_exec(original, exe, expected, eligible_dir, ha_python, root)
                        stage = "executable and checkout continuity after eligible FD execution"
                        require(executable_snapshot(original, exe) == expected and
                                executable_snapshot(test, harness) == expected_test and
                                git("rev-parse", "HEAD") == commit and not git("status", "--porcelain"))
                if args.native_player_client:
                    stage = "locked Cargo player harness compile"
                    player_receipt = base / "cargo-player.jsonl"
                    with player_receipt.open("xb") as stream:
                        subprocess.run(["cargo", "test", "--locked", "--offline", "--release", "--target", target,
                                        "--test", "local_player", "--no-run", "--message-format=json"],
                                       stdout=stream, stderr=subprocess.DEVNULL, check=True, env=cargo_env,
                                       stdin=subprocess.DEVNULL)
                    stage = "read private player Cargo receipt"
                    player = activation_harness(read_bytes(player_receipt, MAX_RECEIPT), root, base, target, exe,
                                                "local_player", "player")
                    with open_executable(player) as test:
                        expected_test = executable_snapshot(test, player)
                        stage = "executable and checkout continuity before the player client"
                        require(executable_snapshot(original, exe) == expected and
                                git("rev-parse", "HEAD") == commit and not git("status", "--porcelain"))
                        # A short name: the player's socket below it has at most 107 bytes for its path.
                        player_dir = base / "p"
                        player_dir.mkdir(mode=0o700)
                        stage = "bounded synthetic player client"
                        player_ms, player_waited = run_player(player, player_dir, ha_python)
                        stage = "executable and checkout continuity after the player client"
                        require(executable_snapshot(original, exe) == expected and
                                executable_snapshot(test, player) == expected_test and
                                git("rev-parse", "HEAD") == commit and not git("status", "--porcelain"))
                evidence.update(scope="post-link-observation+synthetic-runtime", runtime_test=ACTIVATION_TEST,
                                runtime_result="pass", runtime_exit_code=0, runtime_elapsed_ms=elapsed)
                if args.native_ha_client:
                    evidence.update(runtime_ha_client="pass", runtime_ha_client_python="3.13.5",
                                    runtime_ha_client_profile="linux-read-custody-v1",
                                    runtime_ha_client_prepare_ms=prepare_ms, runtime_ha_client_elapsed_ms=client_ms)
                if args.native_eligible_exec:
                    evidence.update(runtime_eligible_exec="pass", runtime_eligible_exec_profile="linux-eligible-execveat-v1",
                                    runtime_eligible_exec_elapsed_ms=eligible_ms)
                if args.native_player_client:
                    evidence.update(runtime_player_client="pass", runtime_player_client_profile="linux-player-link-v1",
                                    runtime_player_client_elapsed_ms=player_ms, runtime_player_client_waited=player_waited)
            stage = "private build cleanup"
        print(json.dumps(evidence, sort_keys=True))
    except CleanupUnconfirmed:
        parser.exit(1, f"Post-link evidence refused for {target}: synthetic activation cleanup unconfirmed; runner disposal required\n")
    except ActivationReceiptRefused as exc:
        parser.exit(1, f"Post-link evidence refused for {target}: {exc}\n")
    except (ClientPreparationRefused, PlayerClientRefused) as exc:
        parser.exit(1, f"Post-link evidence refused for {target}: {stage}: {exc}\n")
    except (AttributeError, KeyError, TypeError, ValueError, OSError, struct.error, subprocess.SubprocessError):
        parser.exit(1, f"Post-link evidence refused for {target}: {stage}\n")


def native_inputs(target, expected, commit, system, machine):
    return (system == "linux" and machine == "x86_64" and target == "x86_64-unknown-linux-gnu" and
            expected is not None and expected == commit.decode("ascii"))


if __name__ == "__main__":
    main()
