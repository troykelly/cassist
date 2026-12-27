"""Synthetic loopback fixtures; no Home Assistant runtime or live host."""

import asyncio
import base64
import hashlib
import itertools
import json
import ssl
import tempfile
import traceback
import unittest
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import h11
from asn1crypto.keys import PublicKeyAlgorithm
from asn1crypto.x509 import Certificate
from cryptography import x509
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from cryptography.hazmat.primitives.serialization import (
    Encoding,
    NoEncryption,
    PrivateFormat,
    PublicFormat,
)
from wsproto import ConnectionType, WSConnection, events

from custom_components.cassist import client
from custom_components.cassist._local_transport import _raw_spki, _verify_peer
from custom_components.cassist.tests.loopback_fixture import (
    HELLO,
    INSTANCE,
    TOKEN,
    UPGRADE_DENIAL,
    UPGRADE_RATE_LIMITED,
    UPGRADE_UNAVAILABLE,
    b64,
    leaf,
    server_context,
    standard_key,
)

GRANT = b64(b"g" * 32)
PRIVATE_MARKER = "synthetic-sensitive-backend-detail"
EOF, HOLD = object(), object()


class Store:
    def __init__(self):
        self.record = None

    async def save(self, credentials):
        self.record = credentials
        return "opaque-fixture-handle"

    async def load(self, handle):
        if handle == "opaque-fixture-handle":
            return self.record
        return None


class OpaqueBackendFault(Exception):
    """A backend error the client must not expose."""


class LocalClientTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.received = []
        self.jobs = set()
        self.store = Store()
        self.context, self.pin = self.certificate()

    def certificate(self, san="127.0.0.1", days=(-2, 1), alternate=False):
        key = (
            rsa.generate_private_key(public_exponent=65537, key_size=2048)
            if alternate else standard_key()
        )
        cert = leaf(key, san, days)
        standard = key.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)
        if alternate:
            # RSA's NULL key algorithm parameter is present in the normal
            # serialization. Emit the signed omitted-parameter variant.
            modified = Certificate.load(cert.public_bytes(Encoding.DER), strict=True)
            tbs = modified["tbs_certificate"]
            spki = tbs["subject_public_key_info"]
            spki["algorithm"] = PublicKeyAlgorithm.load(
                bytes.fromhex("300b06092a864886f70d010101"), strict=True,
            )
            expected = spki.dump()
            self.assertNotEqual(expected, standard)
            modified["signature_value"] = key.sign(tbs.dump(), padding.PKCS1v15(), hashes.SHA256())
            der = modified.dump()
            cert = x509.load_der_x509_certificate(der)
            self.assertEqual(cert.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo), standard)
            self.assertEqual(_raw_spki(der), expected)
            self.normalized_pin = b64(hashlib.sha256(standard).digest())
            standard = expected
        pin = b64(hashlib.sha256(standard).digest())
        return server_context(cert, key), pin

    async def serve(self, handler):
        async def accepted(reader, writer):
            task = asyncio.current_task()
            self.jobs.add(task)
            try:
                await handler(reader, writer)
            finally:
                writer.transport.abort()

        server = await asyncio.start_server(accepted, "127.0.0.1", 0, ssl=self.context)
        self.addAsyncCleanup(server.wait_closed)
        self.addCleanup(server.close)
        return f"https://127.0.0.1:{server.sockets[0].getsockname()[1]}"

    async def observe_application_bytes(self):
        """Observe TLS plaintext delivery before any reset can mask reads."""
        observations = []
        accepted = asyncio.Event()

        class Observer(asyncio.Protocol):
            def connection_made(self, transport):
                self.transport = transport
                self.seen = bytearray()
                self.closed = asyncio.get_running_loop().create_future()
                observations.append(self)
                accepted.set()

            def data_received(self, data):
                self.seen.extend(data)
                if self.seen.endswith(b"fixture-positive-control"):
                    self.transport.write(b"seen")

            def connection_lost(self, _error):
                self.closed.set_result(None)

        loop = asyncio.get_running_loop()
        server = await loop.create_server(Observer, "127.0.0.1", 0, ssl=self.context)
        self.addAsyncCleanup(server.wait_closed)
        self.addCleanup(server.close)

        actual_connect = asyncio.open_connection

        async def connect_after_both_tls_callbacks(*args, **kwargs):
            reader, writer = await actual_connect(*args, **kwargs)
            # TLS 1.3 client handshake completion can precede the server's
            # application callback. Synchronize before allowing verification
            # (and its possible abort), keeping the real stream unchanged.
            try:
                await asyncio.wait_for(accepted.wait(), 2)
            except BaseException:
                writer.transport.abort()
                raise
            return reader, writer

        async def expect_mismatch(envelope):
            with (
                patch.object(asyncio, "open_connection", side_effect=connect_after_both_tls_callbacks),
                self.assertRaises(client.IdentityMismatch) as failure,
            ):
                await client.pair(envelope, self.store)
            self.assert_redacted(failure.exception)
            self.assertNotIn(GRANT, repr(failure.exception))
            self.assertEqual(len(observations), 1)
            observer = observations[0]
            await asyncio.wait_for(observer.closed, 2)
            self.assertEqual(observer.seen, bytearray())

        async def expect_positive(origin, pin):
            with patch.object(asyncio, "open_connection", side_effect=connect_after_both_tls_callbacks):
                reader, writer = await client.open_pinned(client._origin(origin), client._b64(pin, 32))
            try:
                writer.write(b"fixture-positive-control")
                await writer.drain()
                self.assertEqual(await asyncio.wait_for(reader.readexactly(4), 2), b"seen")
            finally:
                writer.transport.abort()
            self.assertEqual(len(observations), 1)
            observer = observations[0]
            await asyncio.wait_for(observer.closed, 2)
            self.assertEqual(observer.seen, b"fixture-positive-control")

        return f"https://127.0.0.1:{server.sockets[0].getsockname()[1]}", expect_mismatch, expect_positive

    async def asyncTearDown(self):
        if self.jobs:
            _, pending = await asyncio.wait(self.jobs, timeout=2)
            for task in pending:
                task.cancel()
            await asyncio.gather(*self.jobs, return_exceptions=False)
            self.assertFalse(pending)

    def envelope(self, origin, pin=None):
        return client._encode({"version": 1, "origin": origin, "grant": GRANT, "spkiSha256": pin or self.pin})

    def assert_redacted(self, error):
        self.assertIsNone(error.__cause__)
        self.assertTrue(error.__suppress_context__)
        self.assertNotIn(PRIVATE_MARKER, "".join(traceback.format_exception(error)))

    async def exchange(self, reader, writer, status=201, retry_after=1, *, raw_payload=None):
        wire = h11.Connection(h11.SERVER)
        body = bytearray()
        while True:
            event = wire.next_event()
            if event is h11.NEED_DATA:
                wire.receive_data(await reader.read(2048))
            elif isinstance(event, h11.Request):
                self.assertEqual((event.method, event.target), (b"POST", b"/v1/pairing"))
            elif isinstance(event, h11.Data):
                body.extend(event.data)
            elif isinstance(event, h11.EndOfMessage):
                break
            else:
                self.fail("expected complete pairing request")
        self.received.append(json.loads(body))
        if status is None:
            return
        payload = client._encode({
            "controllerId": "fixture", "tokenType": "Bearer", "accessToken": TOKEN,
            "permission": "read", "engineInstance": INSTANCE, "expiresAtUnixSeconds": 4_000_000_000,
        } if status == 201 else {"type": {
            403: "/problems/invalid_pairing_grant", 429: "/problems/rate_limited",
            503: "/problems/unavailable",
        }[status], "status": status, "title": {
            403: "Invalid pairing grant", 429: "Rate limited", 503: "Unavailable",
        }[status]})
        if raw_payload is not None:
            payload = raw_payload
        headers = [
            (b"Connection", b"close"), (b"Content-Length", str(len(payload)).encode("ascii")),
            (b"Content-Type", b"application/json" if status == 201 else b"application/problem+json"),
            (b"Cache-Control", b"no-store"),
        ]
        if status in (429, 503):
            headers.append((b"Retry-After", str(retry_after).encode("ascii")))
        writer.write(wire.send(h11.Response(status_code=status, headers=headers))
                     + wire.send(h11.Data(data=payload)) + wire.send(h11.EndOfMessage()))
        await writer.drain()

    # Ended yesterday, begins tomorrow, and as seen from a clock that is decades away.
    DATES = ((-800, -1), (1, 801), (-20000, -19200), (20000, 20800))

    async def test_presecret_failure_for_wrong_pin_san_and_alpn_with_any_dates(self):
        for mismatch, days in itertools.product(("pin", "san", "alpn"), ((-2, 1), *self.DATES)):
            with self.subTest(mismatch=mismatch, days=days):
                self.context, self.pin = self.certificate(
                    san="127.0.0.2" if mismatch == "san" else "127.0.0.1", days=days,
                )
                if mismatch == "alpn":
                    self.context.set_alpn_protocols(["h2"])
                origin, expect_mismatch, _ = await self.observe_application_bytes()
                pin = b64(b"X" * 32) if mismatch == "pin" else self.pin
                await expect_mismatch(self.envelope(origin, pin))
        self.assertIsNone(self.store.record)

    async def test_with_the_right_key_the_dates_do_not_count(self):
        for days in self.DATES:
            with self.subTest(days=days):
                self.context, self.pin = self.certificate(days=days)
                origin = await self.serve(self.exchange)
                self.assertEqual(await client.pair(self.envelope(origin), self.store), "opaque-fixture-handle")
                # No way around anything else: a redirect, even to the same place, is not followed.
                visits = []

                async def redirect(reader, writer, visits=visits):
                    visits.append(await reader.readuntil(b"\r\n\r\n"))
                    host = writer.get_extra_info("sockname")
                    writer.write(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: https://127.0.0.1:%d/v1/pairing\r\n"
                                 b"Content-Length: 0\r\nConnection: close\r\n\r\n" % host[1])
                    await writer.drain()

                origin = await self.serve(redirect)
                with self.assertRaises(client.PairingUncertain):
                    await client.pair(self.envelope(origin), self.store)
                self.assertEqual(len(visits), 1)

    async def test_a_copied_certificate_without_its_key_gets_nothing(self):
        """Anybody can copy the certificate, because the engine shows it to everybody. Only the key proves it."""
        true_key, other_key = standard_key(), standard_key()
        right, other = (
            key.private_bytes(Encoding.DER, PrivateFormat.TraditionalOpenSSL, NoEncryption()) for key in (true_key, other_key))
        # SEC1: 7 bytes, the 32 secret ones, then the curve and the public half, which alone is compared at loading.
        self.assertEqual((right[:7], len(right)), (bytes.fromhex("30770201010420"), len(other)))
        mixed = right[:7] + other[7:39] + right[39:]
        cert = leaf(true_key, "127.0.0.1")
        self.pin = b64(hashlib.sha256(_raw_spki(cert.public_bytes(Encoding.DER))).digest())
        label = "EC PRIVATE" + " KEY"  # in two parts, or a search for secrets finds one here
        for version, (name, secret) in itertools.product(
            (ssl.TLSVersion.TLSv1_2, ssl.TLSVersion.TLSv1_3), (("its key", right), ("another key", mixed)),
        ):
            with self.subTest(version=version, name=name):
                self.context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
                self.context.set_alpn_protocols(["http/1.1"])
                self.context.minimum_version = self.context.maximum_version = version
                with tempfile.TemporaryDirectory() as folder:
                    both = Path(folder, "both.pem")
                    lines = [f"-----BEGIN {label}-----", base64.b64encode(secret).decode("ascii"), f"-----END {label}-----", ""]
                    both.write_text(ssl.DER_cert_to_PEM_cert(cert.public_bytes(Encoding.DER)) + "\n".join(lines), encoding="ascii")
                    self.context.load_cert_chain(both)
                self.received.clear()
                origin = await self.serve(self.exchange)
                if secret is right:
                    # The same server and certificate work, so nothing but the key makes the difference.
                    self.assertEqual(await client.pair(self.envelope(origin), self.store), "opaque-fixture-handle")
                    continue
                reasons, real = [], asyncio.open_connection

                async def connect(*arguments, real=real, reasons=reasons, **more):
                    try:
                        return await real(*arguments, **more)
                    except ssl.SSLError as error:
                        reasons.append(error.reason)
                        raise

                with patch.object(asyncio, "open_connection", connect), self.assertRaises(client.IdentityMismatch):
                    await client.pair(self.envelope(origin), self.store)
                self.assertEqual((reasons, self.received), (["BAD_SIGNATURE"], []))

    @staticmethod
    def verify_leaf(san="engine.invalid", *, version="TLSv1.3", alpn="http/1.1", reused=False):
        """Check a valid, correctly pinned leaf from a synthetic handshake."""
        der = leaf(standard_key(), san).public_bytes(Encoding.DER)
        tls = SimpleNamespace(
            version=lambda: version, session_reused=reused,
            selected_alpn_protocol=lambda: alpn, getpeercert=lambda binary_form: der,
        )
        _verify_peer(tls, client._origin("https://engine.invalid"), hashlib.sha256(_raw_spki(der)).digest())

    async def test_peer_requires_modern_tls_exact_alpn_and_full_handshake(self):
        # The context already refuses old versions, so no real handshake can
        # show that the check on the negotiated version still exists.
        for version in ("TLSv1.2", "TLSv1.3"):
            self.verify_leaf(version=version)
        for name, handshake in (
            ("TLS 1.1", {"version": "TLSv1.1"}),
            ("no TLS version", {"version": None}),
            ("no ALPN", {"alpn": None}),
            ("other ALPN", {"alpn": "h2"}),
            ("resumed session", {"reused": True}),
        ):
            with self.subTest(name=name), self.assertRaises(client.IdentityMismatch):
                self.verify_leaf(**handshake)

    async def test_dns_origin_requires_exact_dns_san(self):
        for san in ("engine.invalid", "ENGINE.invalid"):
            self.verify_leaf(san)
        for san in ("other.invalid", "sub.engine.invalid", "*.invalid", "127.0.0.1"):
            with self.subTest(san=san), self.assertRaises(client.IdentityMismatch):
                self.verify_leaf(san)

    async def test_success_sends_once_and_saves_handle(self):
        origin = await self.serve(self.exchange)
        self.assertEqual(await client.pair(self.envelope(origin), self.store), "opaque-fixture-handle")
        self.assertEqual(len(self.received), 1)
        self.assertEqual(self.received[0]["grant"], GRANT)
        self.assertEqual(len(client._b64(self.received[0]["retryNonce"], 32)), 32)
        self.assertIsNotNone(self.store.record)
        self.assertNotIn(TOKEN, repr(self.store.record))

    async def test_the_date_in_the_receipt_is_kept_and_never_compared_with_the_clock(self):
        """The clock of this computer may be years ahead, and the engine moves the end anyway."""
        origin = await self.serve(lambda reader, writer: self.exchange(reader, writer, raw_payload=client._encode({
            "controllerId": "fixture", "tokenType": "Bearer", "accessToken": TOKEN,
            "permission": "read", "engineInstance": INSTANCE, "expiresAtUnixSeconds": 1,
        })))
        await client.pair(self.envelope(origin), self.store)
        self.assertEqual(self.store.record._expires, 1)

    async def test_signed_alternate_spki_uses_original_der_on_verified_socket(self):
        self.context, self.pin = self.certificate(alternate=True)
        origin, expect_mismatch, _ = await self.observe_application_bytes()
        await expect_mismatch(self.envelope(origin, self.normalized_pin))
        origin, _, expect_positive = await self.observe_application_bytes()
        await expect_positive(origin, self.pin)
        origin = await self.serve(self.exchange)
        self.assertEqual(await client.pair(self.envelope(origin), self.store), "opaque-fixture-handle")

    async def test_definitive_403_never_retries(self):
        async def reject(reader, writer):
            await self.exchange(reader, writer, 403)

        origin = await self.serve(reject)
        with self.assertRaises(client.PairingRejected):
            await client.pair(self.envelope(origin), self.store)
        self.assertEqual(len(self.received), 1)

    async def test_403_with_malformed_problem_is_uncertain(self):
        kind = "/problems/invalid_pairing_grant"
        title = "Invalid pairing grant"
        for problem in (
            {"type": kind, "title": title, "status": 503},
            {"type": kind, "status": 403},
            {"type": kind, "title": "Wrong title", "status": 403},
            {"type": kind, "title": title, "status": 403, "detail": "unexpected"},
        ):
            with self.subTest(problem=problem):
                self.received.clear()

                async def handler(reader, writer, problem=problem):
                    await self.exchange(reader, writer, 403, raw_payload=client._encode(problem))

                origin = await self.serve(handler)
                with self.assertRaises(client.PairingUncertain):
                    await client.pair(self.envelope(origin), self.store)
                self.assertEqual(len(self.received), 1)
                self.assertIsNone(self.store.record)

    async def test_pre_send_failure_is_unavailable_not_uncertain(self):
        with (
            patch.object(client, "open_pinned", side_effect=ConnectionError) as dial,
            self.assertRaises(client.Unavailable),
        ):
            await client.pair(self.envelope("https://engine.invalid"), self.store)
        self.assertEqual(dial.await_count, 1)

    async def test_transport_loss_after_request_is_uncertain_without_replay(self):
        async def handler(reader, writer):
            await self.exchange(reader, writer, None)

        origin = await self.serve(handler)
        with self.assertRaises(client.PairingUncertain) as failure:
            await client.pair(self.envelope(origin), self.store)
        self.assert_redacted(failure.exception)
        self.assertEqual(len(self.received), 1)
        self.assertIsNone(self.store.record)

    async def test_429_and_503_with_retry_after_never_replay(self):
        for status in (429, 503):
            with self.subTest(status=status):
                self.received.clear()

                async def handler(reader, writer, response_status=status):
                    await self.exchange(reader, writer, response_status)

                origin = await self.serve(handler)
                with patch.object(asyncio, "sleep", autospec=True) as delay, self.assertRaises(client.PairingUncertain):
                    await client.pair(self.envelope(origin), self.store)
                delay.assert_not_awaited()
                self.assertEqual(len(self.received), 1)
                self.assertIsNone(self.store.record)

    async def test_cancellation_after_request_closes_stream_without_replay(self):
        received = asyncio.Event()
        closed = asyncio.Event()

        async def handler(reader, writer):
            await self.exchange(reader, writer, None)
            received.set()
            self.assertEqual(await reader.read(1), b"")
            closed.set()

        origin = await self.serve(handler)
        task = asyncio.create_task(client.pair(self.envelope(origin), self.store))
        try:
            await asyncio.wait_for(received.wait(), 2)
        finally:
            task.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await task
        await asyncio.wait_for(closed.wait(), 2)
        self.assertEqual(len(self.received), 1)
        self.assertIsNone(self.store.record)

    async def test_storage_failure_never_returns_handle_or_replays_grant(self):
        origin = await self.serve(self.exchange)
        with (
            patch.object(self.store, "save", side_effect=OpaqueBackendFault(PRIVATE_MARKER)) as save,
            self.assertRaises(client.PairingUncertain) as failure,
            self.assertNoLogs(client.__name__),
        ):
            await client.pair(self.envelope(origin), self.store)
        self.assert_redacted(failure.exception)
        self.assertEqual(save.await_count, 1)
        self.assertEqual(len(self.received), 1)

    async def test_opaque_certificate_backend_failure_sends_no_application_bytes(self):
        origin, expect_mismatch, _ = await self.observe_application_bytes()
        with (
            patch.object(x509, "load_der_x509_certificate", side_effect=OpaqueBackendFault(PRIVATE_MARKER)),
            self.assertNoLogs("custom_components.cassist._local_transport"),
        ):
            await expect_mismatch(self.envelope(origin))
        self.assertIsNone(self.store.record)

    async def test_storage_load_failure_is_redacted_before_dial(self):
        with (
            patch.object(self.store, "load", side_effect=OpaqueBackendFault(PRIVATE_MARKER)),
            patch.object(client, "open_pinned") as dial,
            self.assertRaises(client.Unavailable) as failure,
            self.assertNoLogs(client.__name__),
        ):
            await client.verify_capabilities("opaque-fixture-handle", self.store)
        self.assert_redacted(failure.exception)
        dial.assert_not_awaited()

    async def test_corrupt_stored_record_is_unavailable_before_dial(self):
        valid = client.Credentials(
            client._origin("https://engine.invalid"), b"p" * 32, TOKEN, INSTANCE, 4_000_000_000,
        )
        self.assertTrue(client._valid_credentials(valid))
        for name, record in (
            ("type", object()),
            ("origin", replace(valid, _origin=replace(valid._origin, port=1))),
            ("pin", replace(valid, _pin=b"short")),
            ("token", replace(valid, _token=PRIVATE_MARKER)),
            ("instance", replace(valid, _instance=PRIVATE_MARKER)),
            ("expiry", replace(valid, _expires=0)),
        ):
            with self.subTest(name=name):
                self.store.record = record
                with (
                    patch.object(client, "open_pinned") as dial,
                    self.assertRaises(client.ClientError) as failure,
                    self.assertNoLogs(client.__name__),
                ):
                    await client.verify_capabilities("opaque-fixture-handle", self.store)
                self.assertIs(type(failure.exception), client.Unavailable)
                self.assertNotIn(PRIVATE_MARKER, "".join(traceback.format_exception(failure.exception)))
                dial.assert_not_awaited()

    async def test_nonobject_receipt_stays_uncertain_and_never_persists(self):
        async def handler(reader, writer):
            await self.exchange(reader, writer, raw_payload=b"[]")

        origin = await self.serve(handler)
        with self.assertRaises(client.PairingUncertain):
            await client.pair(self.envelope(origin), self.store)
        self.assertEqual(len(self.received), 1)
        self.assertIsNone(self.store.record)

    async def test_storage_cancellation_propagates_without_retry_or_dial(self):
        origin = await self.serve(self.exchange)
        with patch.object(self.store, "save", side_effect=asyncio.CancelledError), self.assertRaises(asyncio.CancelledError):
            await client.pair(self.envelope(origin), self.store)
        self.assertEqual(len(self.received), 1)
        with (
            patch.object(self.store, "load", side_effect=asyncio.CancelledError),
            patch.object(client, "open_pinned") as dial,
            self.assertRaises(asyncio.CancelledError),
        ):
            await client.verify_capabilities("opaque-fixture-handle", self.store)
        dial.assert_not_awaited()

    async def test_rejects_noncanonical_or_duplicate_handoff_before_io(self):
        values = [self.envelope(f"https://{host}") for host in (
            "engine.invalid:443", "ENGINE.invalid", "engine.invalid.", "a.0x12", "127.1", "001.0.0.1",
            "[0:0:0:0:0:0:0:1]", "[::ffff:c000:201]", "engine.invalid?query", "engine.invalid/path", "engine.invalid:01",
        )]
        values += [b'{"version":1,"version":1}', b'\xff', b'{"version":1e0}', b'[]', b'null']
        with patch.object(client, "open_pinned", side_effect=AssertionError("invalid handoff dialed")):
            for raw in values:
                with self.assertRaises(client.InvalidHandoff):
                    await client.pair(raw, self.store)

    async def verify(self, hello, reply, extra_headers=None, early=None):
        async def handler(reader, writer):
            wire = WSConnection(ConnectionType.SERVER)
            wire.receive_data(await reader.readuntil(b"\r\n\r\n"))
            request, = list(wire.events())
            self.assertEqual(request.target, "/v1/app")
            self.assertEqual(request.subprotocols, ["cassist.app.v1"])
            self.assertEqual(dict(request.extra_headers).get(b"authorization"), f"Bearer {TOKEN}".encode("ascii"))
            self.assertFalse({b"cookie", b"origin", b"sec-websocket-extensions"} & dict(request.extra_headers).keys())
            packet = wire.send(events.AcceptConnection(subprotocol="cassist.app.v1", extra_headers=extra_headers or [])) + wire.send(
                events.TextMessage(data=json.dumps(hello)),
            )
            if early is not None:
                packet += wire.send(events.TextMessage(data=early))
            writer.write(packet)
            await writer.drain()
            while data := await reader.read(2048):
                wire.receive_data(data)
                for event in wire.events():
                    if isinstance(event, events.TextMessage):
                        self.received.append(json.loads(event.data))
                        self.assertIsNotNone(reply)
                        writer.write(wire.send(events.TextMessage(data=reply)))
                        await writer.drain()
                    elif isinstance(event, events.CloseConnection):
                        return

        origin = await self.serve(handler)
        self.store.record = client.Credentials(client._origin(origin), client._b64(self.pin, 32), TOKEN, INSTANCE, 4_000_000_000)
        return await client.verify_capabilities("opaque-fixture-handle", self.store)

    async def test_pinned_upgrade_401_requires_reauthentication_without_retry(self):
        head, body = self.split_denial()
        length = str(len(body)).encode("ascii")
        await self.assert_pinned_denial([UPGRADE_DENIAL], client.ReauthenticationRequired)
        for name, malformed in (
            ("missing challenge", head.replace(b'WWW-Authenticate: Bearer realm="cassist-local"\r\n', b"") + body),
            ("extra header", head.replace(b"Connection:", b"Date: synthetic\r\nConnection:") + body),
            ("HTTP/1.0", head.replace(b"HTTP/1.1", b"HTTP/1.0") + body),
            ("folded challenge", head.replace(b"Bearer realm", b"Bearer\r\n realm") + body),
            ("duplicate length", head.replace(b"Content-Length: ", b"Content-Length: " + length + b"\r\nContent-Length: ") + body),
            ("comma length", head.replace(b"Content-Length: " + length, b"Content-Length: " + length + b", " + length) + body),
            ("ambiguous framing", head.replace(b"Content-Length:", b"Transfer-Encoding: chunked\r\nContent-Length:") + body),
            ("excessive length", head.replace(b"Content-Length: " + length, b"Content-Length: 1025") + body),
            ("trailing bytes", head + body + b"x"),
            ("wrong problem", head + body.replace(b'"status":401', b'"status":403')),
        ):
            with self.subTest(name=name):
                self.assertNotEqual(malformed, UPGRADE_DENIAL)
                await self.assert_pinned_denial([malformed], client.ProtocolFailure)

    async def test_pinned_upgrade_429_and_503_are_unavailable_without_retry(self):
        _, unauthenticated = self.split_denial()
        for status, refusal, other in (
            (429, UPGRADE_RATE_LIMITED, UPGRADE_UNAVAILABLE),
            (503, UPGRADE_UNAVAILABLE, UPGRADE_RATE_LIMITED),
        ):
            head, body = self.split_denial(refusal)
            _, other_body = self.split_denial(other)
            length = b"Content-Length: " + str(len(body)).encode("ascii")
            retry = b"Retry-After: 1\r\n"
            problem = json.loads(body)
            longest = head.replace(retry, b"Retry-After: 86400\r\n")
            for name, steps in (
                ("exact", [refusal]),
                ("split", [head[:7], head[7:], body[:20], body[20:]]),
                ("longest delay", [longest + body]),
            ):
                with self.subTest(status=status, name=name):
                    await self.assert_pinned_denial(steps, client.Unavailable)
            for name, malformed in (
                ("missing delay", head.replace(retry, b"") + body),
                ("zero delay", head.replace(retry, b"Retry-After: 0\r\n") + body),
                ("padded delay", head.replace(retry, b"Retry-After: 01\r\n") + body),
                ("excessive delay", head.replace(retry, b"Retry-After: 86401\r\n") + body),
                ("date delay", head.replace(retry, b"Retry-After: Thu, 01 Jan 1970 00:00:00 GMT\r\n") + body),
                ("duplicate delay", head.replace(retry, retry * 2) + body),
                ("challenge", head.replace(retry, retry + b'WWW-Authenticate: Bearer realm="cassist-local"\r\n') + body),
                ("missing cache control", head.replace(b"Cache-Control: no-store\r\n", b"") + body),
                ("extra header", head.replace(retry, retry + b"Date: synthetic\r\n") + body),
                ("HTTP/1.0", head.replace(b"HTTP/1.1", b"HTTP/1.0") + body),
                ("ambiguous framing", head.replace(length, b"Transfer-Encoding: chunked\r\n" + length) + body),
                ("trailing bytes", refusal + b"x"),
                *(
                    (name, head.replace(length, b"Content-Length: " + str(len(wrong)).encode("ascii")) + wrong)
                    for name, wrong in (
                        # Correctly framed, with exactly one wrong member each.
                        ("wrong type", client._encode({**problem, "type": "/problems/replay_capacity"})),
                        ("wrong title", client._encode({**problem, "title": "Synthetic"})),
                        ("wrong status", client._encode({**problem, "status": 500})),
                        ("other refusal", other_body),
                        ("credential denial", unauthenticated),
                        ("extra member", body[:-1] + b',"detail":"synthetic"}'),
                    )
                ),
            ):
                with self.subTest(status=status, name=name):
                    self.assertNotEqual(malformed, refusal)
                    await self.assert_pinned_denial([malformed], client.ProtocolFailure)
            with self.subTest(status=status, name="truncated body"):
                await self.assert_pinned_denial([head, body[:-1], EOF], client.ProtocolFailure)

    @staticmethod
    def split_denial(response=UPGRADE_DENIAL):
        head, separator, body = response.partition(b"\r\n\r\n")
        return head + separator, body

    async def test_split_denial_requires_reauthentication(self):
        head, body = self.split_denial()
        for name, chunks in (
            ("head then body", [head, body]),
            ("split body", [head, body[:1], body[1:-1], body[-1:]]),
            ("coalesced partial body", [head + body[:20], body[20:]]),
            ("split status line", [head[:7], head[7:], body]),
            ("split header", [head[:40], head[40:] + body]),
            ("split terminator", [head[:-3], head[-3:-1], head[-1:], body]),
        ):
            with self.subTest(name=name):
                self.assertEqual(b"".join(chunks), UPGRADE_DENIAL)
                await self.assert_pinned_denial(chunks, client.ReauthenticationRequired)

    async def test_incomplete_or_malformed_split_denial_never_rejects_credentials(self):
        head, body = self.split_denial()
        for name, steps, expected in (
            # Without a complete head there is no response to classify.
            ("partial head", [head[:-1], EOF], client.Unavailable),
            ("missing body", [head, EOF], client.ProtocolFailure),
            ("truncated body", [head, body[:-1], EOF], client.ProtocolFailure),
            ("wrong problem", [head, body.replace(b'"status":401', b'"status":403')], client.ProtocolFailure),
            ("overlong body", [head, body + b"x"], client.ProtocolFailure),
        ):
            with self.subTest(name=name):
                await self.assert_pinned_denial(steps, expected)

    async def test_cancellation_during_denial_body_closes_stream(self):
        head, body = self.split_denial()
        await self.assert_pinned_denial([head, body[:20], HOLD], asyncio.CancelledError)

    async def assert_pinned_denial(self, steps, expected):
        """Deliver one step per client read, so no split depends on timing.

        Bytes arrive only after the client has consumed every earlier step.
        EOF closes the peer cleanly; HOLD leaves the read pending and cancels.
        """
        steps = list(steps)
        handle = "opaque-fixture-handle"
        loop = asyncio.get_running_loop()
        observed = []
        requested, held = asyncio.Event(), asyncio.Event()
        actual_open = client.open_pinned

        async def paced_open(*args):
            reader, writer = await actual_open(*args)
            actual_read = reader.read

            async def read(limit):
                await requested.wait()
                if not steps:
                    self.fail("client read past the scripted denial")
                step = steps.pop(0)
                peer, = observed
                if step is HOLD:
                    held.set()
                elif step is EOF:
                    peer.transport.close()
                else:
                    self.assertLessEqual(len(step), limit)
                    peer.transport.write(step)
                    return await reader.readexactly(len(step))
                return await actual_read(limit)

            reader.read = read
            return reader, writer

        class DenyUpgrade(asyncio.Protocol):
            def connection_made(self, transport):
                self.transport = transport
                self.head = bytearray()
                self.sent = False
                self.extra = 0
                self.closed = loop.create_future()
                observed.append(self)

            def data_received(self, data):
                if self.sent:
                    self.extra += len(data)
                    return
                if len(self.head) + len(data) > 8192:
                    self.transport.abort()
                    return
                self.head.extend(data)
                end = self.head.find(b"\r\n\r\n")
                if end != -1:
                    self.extra = len(self.head) - (end + 4)
                    del self.head[end + 4:]
                    self.sent = True
                    requested.set()

            def connection_lost(self, _error):
                # The product intentionally aborts TLS. Observe plaintext as
                # delivered, before either EOF or a reset can mask a read.
                self.closed.set_result(None)

        server = await loop.create_server(DenyUpgrade, "127.0.0.1", 0, ssl=self.context)

        def abort_peers():
            for peer in observed:
                peer.transport.abort()

        self.addAsyncCleanup(server.wait_closed)
        self.addCleanup(abort_peers)
        self.addCleanup(server.close)
        origin = client._origin(f"https://127.0.0.1:{server.sockets[0].getsockname()[1]}")
        pin = client._b64(self.pin, 32)
        record = client.Credentials(origin, pin, TOKEN, INSTANCE, 4_000_000_000)
        self.store.record = record
        with (
            patch.object(client, "open_pinned", side_effect=paced_open) as dial,
            patch.object(self.store, "load", wraps=self.store.load) as load,
            patch.object(self.store, "save", wraps=self.store.save) as save,
            self.assertRaises(expected) as failure,
        ):
            task = asyncio.create_task(client.verify_capabilities(handle, self.store))
            self.addCleanup(task.cancel)
            if HOLD in steps:
                await asyncio.wait_for(held.wait(), 2)
                task.cancel()
            await task

        self.assertIs(type(failure.exception), expected)
        self.assertEqual(steps, [])
        dial.assert_awaited_once_with(origin, pin)
        load.assert_awaited_once_with(handle)
        save.assert_not_awaited()
        self.assertIs(self.store.record, record)
        observer, = observed
        await asyncio.wait_for(asyncio.shield(observer.closed), 2)
        self.assertTrue(observer.sent)
        self.assertEqual(observer.extra, 0)
        wire = WSConnection(ConnectionType.SERVER)
        wire.receive_data(bytes(observer.head))
        request, = wire.events()
        self.assertIsInstance(request, events.Request)
        self.assertEqual((request.target, request.subprotocols), ("/v1/app", ["cassist.app.v1"]))
        self.assertTrue(dict(request.extra_headers).get(b"authorization") == f"Bearer {TOKEN}".encode("ascii"))

    async def test_capability_success_uses_exact_negotiation_and_single_request(self):
        result = {"type": "result", "id": 1, "body": {
            "engineInstance": INSTANCE, "permission": "read", "targetSetIds": ["fixture-target"],
            "graphIds": [], "maxSessions": 32, "maxQueueEntries": 128,
            "features": {name: "unsupported" for name in client._REQUIRED_FEATURES},
        }}
        with patch.object(client.secrets, "randbelow", return_value=0):
            summary = await self.verify(HELLO, json.dumps(result))
        self.assertEqual(self.received, [{
            "type": "request", "id": 1, "op": "engine.capabilities", "timeoutMs": 5000, "body": {},
        }])
        self.assertEqual(summary.target_set_count, 1)
        self.assertNotIn("fixture-target", repr(summary))

    async def test_bad_hello_blocks_request_and_bad_result_never_becomes_snapshot(self):
        with self.assertRaises(client.IdentityMismatch):
            await self.verify({**HELLO, "engineInstance": b64(b"j" * 16)}, None)
        self.assertEqual(self.received, [])
        with self.assertRaises(client.ProtocolFailure):
            await self.verify(HELLO, '{"type":"result","id":1,"id":1,"body":{}}')
        with self.assertRaises(client.ProtocolFailure):
            await self.verify([], None)

    async def test_duplicate_negotiation_header_blocks_hello_and_request(self):
        with self.assertRaises(client.ProtocolFailure):
            await self.verify(HELLO, None, [(b"Sec-WebSocket-Protocol", b"cassist.app.v1")])
        self.assertEqual(self.received, [])

    async def test_coalesced_unsolicited_reply_blocks_request(self):
        with self.assertRaises(client.ProtocolFailure):
            await self.verify(HELLO, None, early='{"type":"result","id":1,"body":{}}')
        self.assertEqual(self.received, [])
