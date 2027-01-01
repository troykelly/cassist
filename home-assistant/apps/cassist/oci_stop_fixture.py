# SPDX-License-Identifier: Apache-2.0
"""Internal OCI fixture entrypoint and pinned loopback probe; not a launcher."""

import base64
from datetime import datetime, timedelta, timezone
import errno
import hashlib
import ipaddress
import os
from pathlib import Path
import signal
import socket
import ssl
import subprocess
import sys
import time


HOST = "127.0.0.1"


def python_identity():
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization as wire
    from cryptography.hazmat.primitives.asymmetric import ec

    key = ec.generate_private_key(ec.SECP256R1())
    name = x509.Name([x509.NameAttribute(x509.oid.NameOID.COMMON_NAME, "synthetic OCI loopback")])
    now = datetime.now(timezone.utc)
    cert = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
            .serial_number(x509.random_serial_number()).not_valid_before(now - timedelta(minutes=1))
            .not_valid_after(now + timedelta(minutes=5))
            .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address(HOST))]), False)
            .sign(key, hashes.SHA256()))
    spki = key.public_key().public_bytes(wire.Encoding.DER, wire.PublicFormat.SubjectPublicKeyInfo)
    return (cert.public_bytes(wire.Encoding.DER),
            key.private_bytes(wire.Encoding.DER, wire.PrivateFormat.PKCS8, wire.NoEncryption()),
            spki)


def openssl_identity():
    deadline = time.monotonic() + 3

    def invoke(*args, data=b""):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError
        # Secrets travel only over anonymous pipes, never argv, logs or files.
        result = subprocess.run(["/usr/bin/openssl", *args], input=data, env={}, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, timeout=remaining, check=True)
        if not 0 < len(result.stdout) <= 8192:
            raise ValueError("invalid fixture identity size")
        return result.stdout

    pem = invoke("genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256")
    leaf = invoke("req", "-new", "-x509", "-config", "/dev/null", "-key", "/dev/stdin", "-sha256", "-days", "1",
                  "-subj", "/CN=synthetic OCI loopback", "-addext", f"subjectAltName=IP:{HOST}",
                  "-addext", "basicConstraints=critical,CA:FALSE", "-outform", "DER", data=pem)
    key = invoke("pkcs8", "-topk8", "-nocrypt", "-outform", "DER", data=pem)
    spki = invoke("pkey", "-pubout", "-outform", "DER", data=pem)
    return leaf, key, spki


def identity():
    try:
        leaf, key, spki = python_identity()
    except ModuleNotFoundError as error:
        if error.name != "cryptography":
            raise
        try:
            leaf, key, spki = openssl_identity()
        except (OSError, ValueError, subprocess.SubprocessError):
            sys.exit("cassist-oci: synthetic identity unavailable")
    pin = base64.urlsafe_b64encode(hashlib.sha256(spki).digest()).rstrip(b"=").decode("ascii")
    return leaf, key, pin


def launch(engine, scratch):
    if os.getpid() != 1:
        raise ValueError("fixture entrypoint is not PID 1")
    scratch.mkdir(mode=0o700)
    leaf, key, pin = identity()
    path, profile = scratch / "leaf.der", scratch / "profile.casl"
    path.write_bytes(leaf)
    with socket.socket() as reserve:
        reserve.bind((HOST, 0))
        port = reserve.getsockname()[1]
        address = f"{HOST}:{port}"
        with profile.open("xb") as output:
            subprocess.run([engine, "--prepare-activation", address, f"https://{address}", str(path), pin],
                           stdin=subprocess.DEVNULL, stdout=output, env={}, timeout=3, check=True)
        (scratch / "port").write_text(str(port), encoding="ascii")
    provider, reader = socket.socketpair()
    with provider, reader:
        provider.settimeout(1)
        provider.sendall(key)
        provider.shutdown(socket.SHUT_WR)
        os.dup2(reader.fileno(), 0, inheritable=True)
    del key
    for fd in map(int, os.listdir("/proc/self/fd")):
        if fd > 2:
            try:
                os.close(fd)
            except OSError as error:
                if error.errno != errno.EBADF:  # procfs enumeration's own fd
                    raise
    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGCHLD, signal.SIGPIPE, signal.SIGXFSZ):
        signal.signal(sig, signal.SIG_DFL)
    signal.pthread_sigmask(signal.SIG_SETMASK, [])
    os.execve(engine, [engine, "--supervise", str(profile)], {})


def probe(engine, scratch, *, receipt=False):
    deadline = time.monotonic() + 8

    def remaining():
        left = deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError("engine PID 1 readiness deadline expired")
        return min(1, left)

    while time.monotonic() < deadline:
        try:
            if not os.path.samefile("/proc/1/exe", engine):
                time.sleep(0.05)
                continue
            # These public files were written before exec. Trust only the fresh
            # fixture leaf and do not send HTTP, a token or any application bytes.
            leaf = (scratch / "leaf.der").read_bytes()
            port = int((scratch / "port").read_text(encoding="ascii"))
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            ctx.load_verify_locations(cadata=ssl.DER_cert_to_PEM_cert(leaf))
            with socket.create_connection((HOST, port), timeout=remaining()) as sock:
                sock.settimeout(remaining())
                with ctx.wrap_socket(sock, server_hostname=HOST) as peer:
                    if peer.getpeercert(binary_form=True) != leaf:
                        raise ValueError("unexpected fixture leaf")
            remaining()
            print("engine PID 1 ready" + (" " + hashlib.sha256(leaf).hexdigest() if receipt else ""))
            return
        except ConnectionRefusedError:
            time.sleep(0.05)
    raise TimeoutError("engine PID 1 readiness deadline expired")


def dispatch(mode, engine, scratch):
    # Docker retains the writable layer. Only the two-start fixture can use
    # a second directory. Both mkdir calls remain exclusive. PID 1 exec is
    # the publication boundary: probes cannot read a half-prepared generation.
    second = scratch.with_name(scratch.name + "-second")
    if mode == "launch-twice":
        launch(engine, second if scratch.exists() else scratch)
    elif mode in ("probe-first", "probe-second"):
        probe(engine, second if mode == "probe-second" else scratch, receipt=True)
    else:
        {"launch": launch, "probe": probe}[mode](engine, scratch)


if __name__ == "__main__":
    mode, engine = sys.argv[1:]
    dispatch(mode, engine, Path("/tmp") / (Path(engine).name + "-state"))
