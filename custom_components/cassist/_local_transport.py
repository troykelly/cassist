"""One verified TLS stream per exchange, with no proxy or connection pool."""

from __future__ import annotations

import asyncio
import hashlib
import hmac
import ipaddress
import re
import ssl
from dataclasses import dataclass
from datetime import UTC, datetime

from asn1crypto import parser
from asn1crypto.x509 import Certificate
from cryptography import x509


class IdentityMismatch(Exception):
    """The independently provisioned engine identity could not be verified."""


class DatesOnly(IdentityMismatch):
    """The right key and the right address, but the certificate is not valid now."""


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
        if not (matches and hmac.compare_digest(pin, actual)):
            raise ValueError
    # Parser/backend exceptions may contain certificate data. Cancellation
    # and other BaseException subclasses must still propagate.
    except Exception:  # noqa: BLE001
        raise IdentityMismatch() from None
    if not valid:
        raise DatesOnly() from None


_ALERT_NAMES = {  # alerts whose OpenSSL name does not contain "ALERT"
    "TLSV1_UNSUPPORTED_EXTENSION", "TLSV1_CERTIFICATE_UNOBTAINABLE", "TLSV1_UNRECOGNIZED_NAME",
    "TLSV1_BAD_CERTIFICATE_STATUS_RESPONSE", "TLSV1_BAD_CERTIFICATE_HASH_VALUE",
}


def _peer_gave_up(error: ssl.SSLError) -> bool:
    """Whether the peer ended the handshake, rather than failed a check of ours.

    Our own checks run after the handshake, or fail with another reason, such
    as a bad signature. OpenSSL reports the alert N of a peer as reason 1000 + N,
    and Python shows only that number if the alert has no name. Python before
    3.14 does not even show it: such an alert then stays a wrong identity.

    Any peer can send an alert, also a wrong one, for example because it asks
    for a client certificate. So this never confirms an identity. It only means
    that nothing was sent, as when the peer hangs up.
    """
    if isinstance(error, (ssl.SSLEOFError, ssl.SSLZeroReturnError)):
        return True
    reason = getattr(error, "reason", None)
    if reason is not None:
        return reason in _ALERT_NAMES or re.match(r"(?:SSLV3|TLSV1|TLSV13)_ALERT_", reason) is not None
    number = re.search(r"\(0x([0-9a-f]{1,8})\)", str(error))
    return number is not None and 1000 <= int(number[1], 16) & 0x7FFFFF <= 1255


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
    except ssl.SSLError as error:
        if _peer_gave_up(error):
            # For example because it restarts. That says nothing about its
            # identity, and nothing was sent.
            raise ConnectionResetError() from None
        raise IdentityMismatch() from None
    try:
        _verify_peer(writer.get_extra_info("ssl_object"), origin, pin)
    except BaseException:
        writer.transport.abort()
        raise
    return reader, writer
