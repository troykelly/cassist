# SPDX-License-Identifier: Apache-2.0
"""Private synthetic selected-image witness; invoked only by the rights collector."""

import ctypes
import errno
import fcntl
import hashlib
import ipaddress
import os
from pathlib import Path
import platform
import signal
import socket
import ssl
import stat
import struct
import sys
import time
from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
from unittest.mock import patch


TARGET = "engine-linux-amd64"
CHANNEL = "stable"
AT_EMPTY_PATH = 0x1000
PR_SET_CHILD_SUBREAPER = 36


def until(condition, deadline, require):
    while True:
        remaining = deadline - time.monotonic()
        require(remaining > 0)
        if value := condition():
            require(time.monotonic() < deadline)
            return value
        time.sleep(min(0.01, max(0, deadline - time.monotonic())))


def children(pid):
    with Path(f"/proc/{pid}/task/{pid}/children").open("rb") as stream:
        body = stream.read(4097)
    if len(body) > 4096:
        raise ValueError("unexpected descendants")
    return [int(value) for value in body.split()]


def image(pid):
    try:
        info = os.stat(f"/proc/{pid}/exe")
    except FileNotFoundError:
        return None
    return info.st_dev, info.st_ino


def stopped(pid):
    with Path(f"/proc/{pid}/status").open("rb") as stream:
        state = [line.split()[1] for line in stream if line.startswith(b"State:")]
    return state == [b"T"]


def retire_adopted(deadline, require):
    """Called after reaping the known outer; only its descendants can be here."""
    def retired():
        for pid in children(os.getpid()):
            # No other thread reaps; a direct child, including a zombie, pins
            # its PID until this process waits for it.
            try:
                # First establish wait ownership; a procfs sampling race is
                # not itself permission to signal a numeric PID.
                done, _ = os.waitpid(pid, os.WNOHANG)
            except ChildProcessError:
                continue
            if not done:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        try:
            pid, _ = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError:
            return True
        require(pid >= 0)
        return False

    until(retired, deadline, require)


def exec_child(execveat, selected, worker, error, argv, env, expires_ns):
    try:
        os.dup2(worker, 0, inheritable=True)
        # Includes the borrowed selection root and delivery lease descriptors.
        # Keep precisely the image and status pipe; both are already CLOEXEC.
        for fd in map(int, os.listdir("/proc/self/fd")):
            if fd > 2 and fd not in (selected, error):
                try:
                    os.close(fd)
                except OSError as exc:
                    if exc.errno != errno.EBADF:  # procfs enumeration's own closed fd
                        raise
        for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGCHLD, signal.SIGPIPE,
                    signal.SIGXFSZ, signal.SIGXCPU):
            signal.signal(sig, signal.SIG_DFL)
        signal.pthread_sigmask(signal.SIG_SETMASK, [])
        if time.monotonic_ns() < expires_ns:
            execveat(selected, b"", argv, env, AT_EMPTY_PATH)
    finally:
        try:
            os.write(error, b"!")  # bounded failure, never errno/input text
        finally:
            os._exit(1)


def seconds_left(deadline, cap, require):
    remaining = deadline - time.monotonic()
    require(remaining > 0)
    return min(cap, remaining)


def tls_identity(manifest, address):
    # Reuse the already reviewed, already prepared HA venv for generation and
    # SPKI only. Nothing secret is written to a file or supplied in argv/env.
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec

    key = ec.generate_private_key(ec.SECP256R1())
    name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, "synthetic loopback")])
    now = datetime.now(timezone.utc)
    cert = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
            .serial_number(x509.random_serial_number()).not_valid_before(now - timedelta(minutes=1))
            .not_valid_after(now + timedelta(minutes=5))
            .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address(address[0]))]), False)
            .sign(key, hashes.SHA256()))
    public = serialization.PublicFormat.SubjectPublicKeyInfo
    der = serialization.Encoding.DER
    pin = hashlib.sha256(key.public_key().public_bytes(der, public)).digest()
    host = f"{address[0]}:{address[1]}".encode("ascii")
    fields = (host, b"https://" + host, cert.public_bytes(der))
    with manifest.open("xb") as stream:
        stream.write(b"CASL\x01" + b"".join(struct.pack(">H", len(field)) + field for field in fields) + pin)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.load_verify_locations(cadata=cert.public_bytes(serialization.Encoding.PEM).decode("ascii"))

    def pinned(deadline, require):
        try:
            raw = socket.create_connection(address, timeout=seconds_left(deadline, 1, require))
        except ConnectionRefusedError:
            return False
        try:
            raw.settimeout(seconds_left(deadline, 1, require))
            peer = context.wrap_socket(raw, server_hostname=address[0])
            spki = x509.load_der_x509_certificate(peer.getpeercert(binary_form=True)).public_key().public_bytes(der, public)
            require(hashlib.sha256(spki).digest() == pin)
            return peer
        except BaseException:
            raw.close()
            if "peer" in locals():
                peer.close()
            raise

    return key.private_bytes(der, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()), pinned


def exercise(fd, identity, private, attempt, *, stop_child, expires_ns, require):
    manifest = private / f"public-{attempt}.casl"
    char_vector = ctypes.POINTER(ctypes.c_char_p)
    libc = ctypes.CDLL(None, use_errno=True)
    execveat = libc.execveat  # no libc/path/proc/fexecve fallback
    execveat.argtypes = (ctypes.c_int, ctypes.c_char_p, char_vector, char_vector, ctypes.c_int)
    execveat.restype = ctypes.c_int
    argv = (ctypes.c_char_p * 4)(b"cassist-engine", b"--supervise", os.fsencode(manifest), None)
    env = (ctypes.c_char_p * 1)(None)
    require(os.getpid() == os.getpgrp() and children(os.getpid()) == [])
    require(len(os.listdir("/proc/self/task")) == 1)
    with ExitStack() as stack:
        reservation = stack.enter_context(socket.socket())
        reservation.bind(("127.0.0.1", 0))
        address = reservation.getsockname()
        secret, pinned = tls_identity(manifest, address)
        provider, worker = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        stack.enter_context(provider)
        stack.enter_context(worker)
        rfd, wfd = os.pipe2(os.O_CLOEXEC | os.O_NONBLOCK)
        with os.fdopen(rfd, "rb", buffering=0) as status_pipe, os.fdopen(wfd, "wb", buffering=0) as failure:
            require(time.monotonic_ns() < expires_ns)
            supervisor = os.fork()
            if supervisor == 0:
                # The temporary trusted pre-exec image inherits address space;
                # only the already-connected socket transmits key bytes to the
                # replacement image after exact exec is observed.
                exec_child(execveat, fd, worker.fileno(), failure.fileno(), argv, env, expires_ns)
            owned = True
            try:
                worker.close()
                failure.close()
                deadline = min(time.monotonic() + 8, expires_ns / 1_000_000_000)

                def ready():
                    require(os.waitid(os.P_PID, supervisor, os.WEXITED | os.WNOHANG | os.WNOWAIT) is None)
                    try:
                        status = status_pipe.read(2)
                    except BlockingIOError:
                        return False
                    require(status in (b"", None))
                    return status == b"" and image(supervisor) == identity

                until(ready, deadline, require)
                require(os.getpgid(supervisor) == os.getpgrp())
                # The legacy entry cannot produce a listener before consuming
                # the key EOF. Minimize the unreserved handoff interval.
                reservation.close()
                provider.settimeout(seconds_left(deadline, 2, require))
                provider.sendall(secret)
                provider.shutdown(socket.SHUT_WR)
                provider.settimeout(seconds_left(deadline, 2, require))
                require(provider.recv(1) == b"")
                del secret

                def actual_child():
                    require(ready())
                    direct = children(supervisor)
                    require(len(direct) <= 1)
                    if not direct:
                        return None
                    child = direct[0]
                    # Exact current parent plus image; do not accept a PID
                    # merely observed once in Linux's synthetic children view.
                    with Path(f"/proc/{child}/status").open("rb") as stream:
                        parent = [int(row.split()[1]) for row in stream if row.startswith(b"PPid:")]
                    require(parent == [supervisor])
                    return child if image(child) == identity else None

                child = until(actual_child, deadline, require)
                child_fd = os.pidfd_open(child)
                stack.callback(os.close, child_fd)
                require(actual_child() == child and os.getpgid(child) == os.getpgrp())
                tls = stack.enter_context(until(lambda: pinned(deadline, require), deadline, require))
                require(actual_child() == child)
                if stop_child:
                    signal.pidfd_send_signal(child_fd, signal.SIGSTOP)
                    until(lambda: stopped(child), deadline, require)
                os.kill(supervisor, signal.SIGKILL if stop_child else signal.SIGTERM)
                until(lambda: os.waitid(os.P_PID, supervisor, os.WEXITED | os.WNOHANG | os.WNOWAIT), deadline, require)
                reaped, status = os.waitpid(supervisor, os.WNOHANG)
                require(reaped == supervisor)
                owned = False
                require(os.waitstatus_to_exitcode(status) == (-signal.SIGKILL if stop_child else 0))
                if stop_child:
                    require(children(os.getpid()) == [child] and stopped(child))
                else:
                    require(children(os.getpid()) == [])
                    tls.settimeout(seconds_left(deadline, 1, require))
                    require(tls.recv(1) == b"")
            finally:
                cleanup = time.monotonic() + 3
                if owned:
                    os.kill(supervisor, signal.SIGKILL)
                    until(lambda: os.waitpid(supervisor, os.WNOHANG)[0] == supervisor, cleanup, require)
                retire_adopted(cleanup, require)
            if stop_child:
                tls.settimeout(1)
                try:
                    require(tls.recv(1) == b"")
                except ConnectionResetError:
                    pass
    with socket.socket() as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind(address)
        listener.listen(1)


def stat_identity(info):
    return (info.st_dev, info.st_ino, info.st_uid, info.st_gid, info.st_nlink,
            info.st_size, info.st_mtime_ns)


def witness(original, exe, original_expected, private):
    from release.android import AndroidLedger
    from release.authority.policy import VerifiedRelease
    from release.inventory import preflight as gate
    from release.inventory.test_preflight import COMMIT, HEX, digest, encoded, fixture
    from release.recovery import eligibility, native, selection, state
    from release.rights.link import executable_snapshot, require
    from release.versions import Version

    source, root, data = (private / name for name in ("source", "slots", "state"))
    for directory in (source, root, data, root / selection._DIR):
        directory.mkdir(mode=0o700)
    binary = original_expected[1]
    payload = source / f"artifacts.{TARGET}.binary"
    image_fd = original.fileno()
    snapshot = hashlib.sha256()
    with os.fdopen(os.open(payload, os.O_WRONLY | os.O_EXCL | os.O_CREAT | os.O_NOFOLLOW, 0o400), "wb") as stage:
        offset = 0
        size = original_expected[0][3]
        while offset < size:
            chunk = os.pread(image_fd, min(1 << 20, size - offset), offset)
            require(bool(chunk))
            snapshot.update(chunk)
            stage.write(chunk)
            offset += len(chunk)
        stage.flush()
        os.fsync(stage.fileno())
    require(snapshot.hexdigest() == binary and executable_snapshot(original, exe) == original_expected)

    inv, manifest, evidence = fixture(CHANNEL)
    version = Version(2026, 12, 17, 1)
    manifest.update(version=str(version), inventory_sha256=digest(encoded(inv)))
    manifest["targets"]["android-play"]["platform_mappings"].update(versionName=str(version), versionCode="1", track="production")
    manifest["targets"][TARGET]["artifacts"]["binary"] = binary
    manifest_pin = digest(encoded(manifest))
    evidence["manifest_sha256"] = manifest_pin
    authority = VerifiedRelease(1, 1, 2, version, COMMIT)
    names = sorted(inv["targets"], key=lambda name: name != TARGET)
    targets = tuple(state.Target(name, name in ("android-play", "release-assets"), HEX) for name in names)
    android = AndroidLedger(data / "android.sqlite3")
    android.initialize()
    store = state.Store(data, repository_id=1, authority_id=HEX, android=android)
    store.initialize()
    slots = native.NativeSlots(root, reserve_bytes=4096, reserve_inodes=2)
    selector = selection._Selection(slots)

    with store.delivery() as turn:
        # Stub external provenance/targets only; use actual native stage,
        # checkpoint/readback, selection and eligibility under this live turn.
        with patch.object(gate, "candidate", return_value=(encoded(inv), lambda _: True)):
            turn.admit(authority, manifest=encoded(manifest), manifest_pin=manifest_pin, evidence=encoded(evidence),
                       targets=targets, has_record=lambda *_: True)
        op = turn.next_operation(version)
        require(op.target.name == TARGET and op.phase == "stage")
        require(turn.dispatch_native_stage(op, source, slots) is state.StageDispatch.SUBMITTED)
        require(turn.dispatch_native_stage(op, source, slots) is state.StageDispatch.NO_DISPATCH)
        payload.unlink()
        path = root / op.key
        staged = path.lstat()
        slot_inode = stat_identity(staged)
        require(stat.S_ISREG(staged.st_mode) and stat.S_IMODE(staged.st_mode) == 0o400 and staged.st_nlink == 1 and
                slot_inode[:2] != original_expected[0][:2])
        while pending := turn.next_operation(version):
            turn._reconcile(pending, lambda step: state.Observation(step, state.Result.MATCH, HEX))
        turn.complete(version, lambda _: encoded(evidence), lambda *_: True)
        with slots._open() as local, store._transaction("ro") as db:
            generation = state._generation(db)
            proof = selection._Proof(local.identity(), TARGET, CHANNEL, 0, generation, selection._lease_pin(turn),
                                     "", str(version), "initial", digest(b"synthetic quiescence"),
                                     digest(b"synthetic compatibility"), int(time.time()) + 60)
        rec = selector.initialize(turn, str(version), TARGET, CHANNEL, proof)
        require(rec.current_key == op.key and op.binding.manifest_sha256 == manifest_pin)
        receipt = native._Request(op, binary).evidence("match")
        authorized = None

        def authorize(scope):
            nonlocal authorized
            now = time.monotonic_ns()
            fields = (scope.root, scope.authority, scope.target, scope.channel, scope.version, scope.generation,
                      scope.coordinator_generation, scope.lease, scope.selection_proof, scope.slot_key,
                      scope.binary_sha256, scope.stage_match, scope.inode, scope.phase, scope.operation_key)
            expected = (proof.root, rec.authority, TARGET, CHANNEL, str(version), 0, generation, proof.lease,
                        proof.pin(), op.key, binary, receipt, slot_inode, "baseline", None)
            require(fields == expected and gate.match(gate.HEX, scope.challenge) and
                    now < scope.expires_ns <= now + 30_000_000_000)
            require(authorized is None or authorized == scope)
            authorized = scope
            return True

        def consume(fd, scope, *, stop_child):
            require(authorized == scope and time.monotonic_ns() < scope.expires_ns and fd > 2 and
                    fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_ACCMODE == os.O_RDONLY and not os.get_inheritable(fd))
            # Do not retain, duplicate, close or move the borrowed descriptor's
            # offset. Snapshot by pread under the selection/lease fences.
            def snapshot_selected():
                info = os.fstat(fd)
                require(stat_identity(info) == slot_inode and stat.S_IMODE(info.st_mode) == 0o500 and
                        info.st_mode == path.lstat().st_mode)
                digest_value = hashlib.sha256()
                offset = 0
                while offset < info.st_size:
                    chunk = os.pread(fd, min(1 << 20, info.st_size - offset), offset)
                    require(bool(chunk))
                    digest_value.update(chunk)
                    offset += len(chunk)
                observed = path.lstat()
                require(digest_value.hexdigest() == binary and stat_identity(observed) == slot_inode and
                        (observed.st_mode, observed.st_ctime_ns) == (info.st_mode, info.st_ctime_ns) and
                        (os.fstat(fd).st_mode, os.fstat(fd).st_ctime_ns) == (info.st_mode, info.st_ctime_ns))
                return info.st_ctime_ns

            checked = snapshot_selected()
            exercise(fd, slot_inode[:2], private, 2 if stop_child else 1, stop_child=stop_child,
                     expires_ns=scope.expires_ns, require=require)
            require(snapshot_selected() == checked and time.monotonic_ns() < scope.expires_ns)
            return True

        require(eligibility._with_eligible(selector, turn, authorize=authorize,
                                           consume=lambda fd, scope: consume(fd, scope, stop_child=False)) is True)
        first = authorized
        authorized = None
        require(eligibility._with_eligible(selector, turn, authorize=authorize,
                                           consume=lambda fd, scope: consume(fd, scope, stop_child=True)) is True)
        require(first.challenge != authorized.challenge)
    require(executable_snapshot(original, exe) == original_expected)


def main():
    # Never start a competing session/process group. The parent collector
    # owns this exact group leader before exercising its emergency deadline.
    if len(sys.argv) != 5 or not sys.flags.isolated or sys.platform != "linux" or platform.machine() != "x86_64":
        raise ValueError("private Linux x64 invocation required")
    checkout, fd_text, image_path, expected_sha = sys.argv[1:]
    checkout = Path(checkout).resolve(strict=True)
    if Path(__file__).resolve() != checkout / "release/rights/eligible_exec.py":
        raise ValueError("private checkout required")
    sys.path.insert(0, str(checkout))
    from release.rights.link import executable_snapshot, require

    private = Path.cwd()
    exe = Path(image_path)
    require(private.name == "eligible-exec" and private.parent.name == "runtime" and
            exe == private.parent.parent / "x86_64-unknown-linux-gnu/release/cassist-engine" and
            os.getpid() == os.getpgrp() == os.getsid(0) and children(os.getpid()) == [])
    os.umask(0o077)
    libc = ctypes.CDLL(None, use_errno=True)
    libc.prctl.argtypes = (ctypes.c_int, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong)
    libc.prctl.restype = ctypes.c_int
    require(libc.prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) == 0)
    fd = int(fd_text)
    require(fd > 2 and fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_ACCMODE == os.O_RDONLY)
    os.set_inheritable(fd, False)
    with os.fdopen(fd, "rb") as original:
        expected = executable_snapshot(original, exe)
        require(expected[1] == expected_sha)
        witness(original, exe, expected, private)
    require(children(os.getpid()) == [])
    print("CASSIST_POST_LINK_ELIGIBLE_EXEC_OK", flush=True)


if __name__ == "__main__":
    try:
        main()
    except BaseException:
        # No private paths, exception context, peer bytes or key diagnostics.
        raise SystemExit(1) from None
