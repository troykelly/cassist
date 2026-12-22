"""One verified TLS stream per exchange, with no proxy or connection pool."""

from __future__ import annotations

import asyncio
import hashlib
import hmac
import ipaddress
import ssl
from dataclasses import dataclass
from datetime import UTC, datetime

from asn1crypto import parser
from asn1crypto.x509 import Certificate
from cryptography import x509


class IdentityMismatch(Exception):
    """The independently provisioned engine identity could not be verified."""


@dataclass(frozen=True, repr=False)
class Origin:
    authority: str
    host: str
    port: int
    ip: ipaddress.IPv4Address | ipaddress.IPv6Address | None


def _der_sequence(value: bytes) -> None:
    cls, method, tag, header, _contents, trailer = parser.parse(value, strict=True)
    if (cls, method, tag) != (0, 1, 16) or header[1] == 0x80 or trailer:
        raise ValueError


def _raw_spki(certificate: bytes) -> bytes:
    """Use the typed, unmodified DER field; do not reserialize a public key."""
    _der_sequence(certificate)
    tbs = Certificate.load(certificate, strict=True)["tbs_certificate"]
    _der_sequence(tbs.dump(force=False))
    result = tbs["subject_public_key_info"].dump(force=False)
    _der_sequence(result)
    return result


def _verify_peer(tls: ssl.SSLObject, origin: Origin, pin: bytes) -> None:
    if (
        tls.version() not in ("TLSv1.2", "TLSv1.3")
        or tls.session_reused
        or tls.selected_alpn_protocol() != "http/1.1"
    ):
        raise IdentityMismatch() from None
    try:
        der = tls.getpeercert(binary_form=True)
        if not der or len(der) > 8192:
            raise ValueError
        leaf = x509.load_der_x509_certificate(der)
        now = datetime.now(UTC)
        # v1 uses the independently authenticated leaf key, not the Web PKI.
        # TLS proves possession; only exact SANs are valid for local engines.
        names = leaf.extensions.get_extension_for_class(x509.SubjectAlternativeName).value
        matches = (
            origin.ip in names.get_values_for_type(x509.IPAddress)
            if origin.ip is not None
            else any(name.lower() == origin.host for name in names.get_values_for_type(x509.DNSName))
        )
        # Validate the usable public key with the X.509 library, but pin the
        # original certificate bytes: two SPKI encodings may yield one key.
        leaf.public_key()
        actual = hashlib.sha256(_raw_spki(der)).digest()
        valid = leaf.not_valid_before_utc <= now <= leaf.not_valid_after_utc
        if not (matches and valid and hmac.compare_digest(pin, actual)):
            raise ValueError
    # Parser/backend exceptions may contain certificate data. Cancellation
    # and other BaseException subclasses must still propagate.
    except Exception:  # noqa: BLE001
        raise IdentityMismatch() from None


async def open_pinned(origin: Origin, pin: bytes) -> tuple[asyncio.StreamReader, asyncio.StreamWriter]:
    # A brand-new context, no session input, no early-data API and no app
    # bytes until the exact stream's full handshake and leaf checks complete.
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    context.set_alpn_protocols(["http/1.1"])
    try:
        reader, writer = await asyncio.open_connection(
            origin.host,
            origin.port,
            ssl=context,
            server_hostname=origin.host,
            limit=8192,
            ssl_handshake_timeout=5,
            ssl_shutdown_timeout=1,
        )
    except (ssl.SSLEOFError, ssl.SSLZeroReturnError):
        # The peer went away, for example because it restarts. That says
        # nothing about its identity, and nothing was sent.
        raise ConnectionResetError() from None
    except ssl.SSLError:
        raise IdentityMismatch() from None
    try:
        _verify_peer(writer.get_extra_info("ssl_object"), origin, pin)
    except BaseException:
        writer.transport.abort()
        raise
    return reader, writer
