"""Shared synthetic TLS material, independent of Cassist and Core imports."""

import base64
import ipaddress
import json
import ssl
import tempfile
from datetime import UTC, datetime, timedelta
from pathlib import Path

from cryptography import x509
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.serialization import (
    Encoding,
    NoEncryption,
    PrivateFormat,
)
from cryptography.x509.oid import NameOID


def b64(raw):
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode("ascii")


TOKEN = b64(b"t" * 32)
INSTANCE = b64(b"i" * 16)
HELLO = {
    "type": "hello", "version": 1, "engineInstance": INSTANCE,
    "connectionId": b64(b"c" * 16), "binding": "direct_tls", "maxInFlight": 1,
}
# The engine's lan_service tests assert these exact bytes against real output.
_REFUSALS = json.loads(
    Path(__file__).with_name("upgrade_denial.json").read_text(encoding="ascii"),
)
UPGRADE_DENIAL = _REFUSALS["response"].encode("ascii")
UPGRADE_RATE_LIMITED = _REFUSALS["rate_limited"].encode("ascii")
UPGRADE_UNAVAILABLE = _REFUSALS["unavailable"].encode("ascii")
_NO_ACCESS = json.loads(
    (Path(__file__).parents[3] / "api/app-wire/no-access-now.example.json").read_text(encoding="utf-8"),
)
NO_ACCESS_LATER = _NO_ACCESS["later"].encode("ascii")  # with a word and a field that nobody knows yet


def no_access(old: str = "", new: str = "") -> bytes:
    """The contract's answer to a device without access for now, or one with another body."""
    head, body = _NO_ACCESS["response"].split("\r\n\r\n")
    changed = body.replace(old, new) if old else body
    assert not old or changed != body
    length = f"Content-Length: {len(body)}\r\n"
    assert length in head + "\r\n"
    head = (head + "\r\n").replace(length, f"Content-Length: {len(changed)}\r\n")
    return (head + "\r\n" + changed).encode("ascii")


def alternative_name(san):
    try:
        return x509.IPAddress(ipaddress.ip_address(san))
    except ValueError:
        return x509.DNSName(san)


def leaf(key, san, days=(-2, 1)):
    """``days``: from when until when it is valid, counted from now."""
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "127.0.0.1")])
    now = datetime.now(UTC)
    return (
        x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now + timedelta(days=days[0]))
        .not_valid_after(now + timedelta(days=days[1]))
        .add_extension(x509.SubjectAlternativeName([alternative_name(san)]), critical=False)
        .sign(key, hashes.SHA256())
    )


def server_context(cert, key):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.set_alpn_protocols(["http/1.1"])
    with tempfile.TemporaryDirectory() as tmp:
        certificate, private = Path(tmp) / "cert.pem", Path(tmp) / "key.pem"
        certificate.write_bytes(cert.public_bytes(Encoding.PEM))
        private.write_bytes(key.private_bytes(Encoding.PEM, PrivateFormat.PKCS8, NoEncryption()))
        context.load_cert_chain(certificate, private)
    return context


def standard_key():
    return ec.generate_private_key(ec.SECP256R1())
