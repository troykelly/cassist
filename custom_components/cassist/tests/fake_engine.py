"""What every made-up engine here has: loopback TLS, pairing, the upgrade and the stream.

It proves a client against ``api/v1`` and ``api/app-wire``, NOT against the real
engine. No Home Assistant import. What a router says is in ``fake_router.py``; by
itself this one knows no request, like an engine from before the router.

Set these at any time; they apply from the next request:

- ``pairing``: accept, refuse, lose_reply (it did pair), busy.
- ``upgrade``: accept, no_echo, double_echo, 401, 429, 503, hang.
- ``retry_after``: seconds in a 429 or 503. ``right``: control, read, none.

Like the engine, it counts in windows of ``limit_seconds`` (1). A window starts with
the first message after the last window is over. A connection that sends more than
``message_limit`` messages (32) in one is cut without a close frame, and the last
message is not carried out; this is a fault too.

There are no deadlines: nothing is dropped only because time passes.

Read these: ``upgrades`` (attempts), ``connections`` (open now), ``pairings``
(requests that arrived), ``watching``, ``faults``.

If the client breaks the contract, the fake notes it in ``faults``, cuts the
connection, and leaving the ``async with`` block raises ``AssertionError``. A
test that does this on purpose clears ``faults``.
"""

from __future__ import annotations

import asyncio
import hashlib
import json
import secrets
import time
from typing import Self

import h11
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from wsproto import ConnectionType, WSConnection, events
from wsproto.utilities import ProtocolError

from .loopback_fixture import (
    UPGRADE_DENIAL,
    UPGRADE_RATE_LIMITED,
    UPGRADE_UNAVAILABLE,
    b64,
    leaf,
    server_context,
    standard_key,
)

HOLD = object()  # answer(HOLD): no answer until release()

_WAIT = 2


class _Fault(Exception):
    """The client broke the contract."""


class _Connection:
    def __init__(self, writer, wire, token) -> None:
        self.writer, self.wire, self.token = writer, wire, token
        self.last_id = 0
        self.watch: str | None = None
        self.sequence = 0
        self.browse_window, self.browses = 0.0, 0

    async def send(self, value) -> None:
        text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
        try:
            self.writer.write(self.wire.send(events.TextMessage(data=text)))
            await self.writer.drain()
        except (OSError, ProtocolError):
            self.writer.transport.abort()


class FakeEngine:
    """See the module text."""

    def __init__(self) -> None:
        key = standard_key()
        self._context = server_context(leaf(key, "127.0.0.1", False), key)
        spki = key.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)
        self.pin = b64(hashlib.sha256(spki).digest())
        self.instance = b64(secrets.token_bytes(16))
        self.origin = ""
        self.pairing = self.upgrade = "accept"
        self.right = "control"
        self.is_router = False  # see fake_router.py
        self.retry_after = 1
        self.message_limit = 32
        self.browse_limit = 24
        self.limit_seconds: float = 1
        self.faults: list[str] = []
        self.upgrades = self.pairings = 0
        self._answers: list = []
        self._grants: set[str] = set()
        self._tokens: set[str] = set()
        self._open: list[_Connection] = []
        self._writers: set[asyncio.StreamWriter] = set()
        self._tasks: set[asyncio.Task] = set()
        self._changed = asyncio.Event()

    async def __aenter__(self) -> Self:
        self._server = await asyncio.start_server(self._accept, "127.0.0.1", 0, ssl=self._context)
        self.origin = f"https://127.0.0.1:{self._server.sockets[0].getsockname()[1]}"
        return self

    async def __aexit__(self, kind, error, trace) -> None:
        self._server.close()
        await self.drop()
        for writer in list(self._writers):
            writer.transport.abort()
        if self._tasks:
            _, late = await asyncio.wait(self._tasks, timeout=_WAIT)
            for task in late:
                task.cancel()
        if self.faults and kind is None:
            raise AssertionError(f"the client broke the contract: {self.faults}")

    # What a test uses

    @property
    def connections(self) -> int:
        return len(self._open)

    @property
    def watching(self) -> bool:
        return any(connection.watch for connection in self._open)

    def code(self, *, origin: str | None = None, pin: str | None = None) -> str:
        """A new one-time code, as ``player pair`` prints it."""
        grant = b64(secrets.token_bytes(32))
        self._grants.add(grant)
        return b64(json.dumps({
            "version": 1, "origin": origin or self.origin, "spkiSha256": pin or self.pin, "grant": grant,
        }, separators=(",", ":")).encode("ascii"))

    def credentials(self, *, pin: str | None = None):
        """The credentials of a new pairing, without pairing over the network."""
        from custom_components.cassist import client

        return client.Credentials(
            client._origin(self.origin), client._b64(pin or self.pin, 32), self._token(), self.instance,
            int(time.time()) + 30 * 86400,
        )

    def answer(self, *replies) -> None:
        """Set what happens to the next requests; see the module text of the subclass."""
        self._answers.extend(replies)

    async def send_raw(self, frame: dict | str) -> None:
        """Send any frame, also one that breaks the contract."""
        await self._connection().send(frame)

    async def drop(self) -> None:
        """Cut every connection, without a close frame, and wait for the end."""
        for connection in list(self._open):
            connection.writer.transport.abort()
        await self.until(lambda: not self._open)

    async def restart(self, *, keep_pairings: bool = True) -> None:
        """Cut all connections and come back as a new instance at the same address."""
        await self.drop()
        self.instance = b64(secrets.token_bytes(16))
        if not keep_pairings:
            self._tokens.clear()

    async def until(self, condition) -> None:
        """Wait until something that this fake can see is true, at most 2 s."""
        async with asyncio.timeout(_WAIT):
            while not condition():
                self._changed.clear()
                await self._changed.wait()

    # Connections

    def _connection(self) -> _Connection:
        if len(self._open) != 1:
            raise AssertionError(f"expected one open connection, not {len(self._open)}")
        return self._open[0]

    def _token(self) -> str:
        token = b64(secrets.token_bytes(32))
        self._tokens.add(token)
        return token

    async def _accept(self, reader, writer) -> None:
        self._writers.add(writer)
        task = asyncio.current_task()
        self._tasks.add(task)
        try:
            head = await reader.readuntil(b"\r\n\r\n")
            if head.startswith(b"POST "):
                await self._pair(reader, writer, head)
            else:
                await self._serve(reader, writer, head)
        except _Fault as fault:
            self.faults.append(str(fault))
        except (ConnectionError, asyncio.IncompleteReadError):
            pass
        except (h11.ProtocolError, ProtocolError, ValueError, KeyError, TypeError) as error:
            self.faults.append(f"unreadable: {type(error).__name__}")
        finally:
            writer.transport.abort()
            self._writers.discard(writer)
            self._tasks.discard(task)
            self._changed.set()

    async def _pair(self, reader, writer, head: bytes) -> None:
        wire = h11.Connection(h11.SERVER)
        wire.receive_data(head)
        body = b""
        while not isinstance(event := wire.next_event(), h11.EndOfMessage):
            if event is h11.NEED_DATA:
                wire.receive_data(await reader.read(2048))
            elif isinstance(event, h11.Request):
                self._need((event.method, event.target) == (b"POST", b"/v1/pairing"), "wrong pairing request")
            elif isinstance(event, h11.Data):
                body += event.data
        self.pairings += 1
        self._changed.set()
        value = json.loads(body)
        self._need(value.keys() == {"grant", "retryNonce"}, "wrong pairing body")
        self._need(len(value["retryNonce"]) == 43, "wrong nonce")
        problem = None
        if self.pairing == "busy":
            problem = (429, "rate_limited", "Rate limited")
        elif self.pairing == "refuse" or value["grant"] not in self._grants:
            problem = (403, "invalid_pairing_grant", "Invalid pairing grant")
        if problem is None:
            self._grants.discard(value["grant"])
            status, reply = 201, {
                "controllerId": "fixture", "tokenType": "Bearer", "accessToken": self._token(),
                "permission": "read" if self.right == "read" else "control", "engineInstance": self.instance,
                "expiresAtUnixSeconds": int(time.time()) + 30 * 86400,
            }
            if self.pairing == "lose_reply":
                return
        else:
            status, name, title = problem
            reply = {"type": f"/problems/{name}", "title": title, "status": status}
        payload = json.dumps(reply).encode("ascii")
        headers = [
            ("Connection", "close"), ("Cache-Control", "no-store"), ("Content-Length", str(len(payload))),
            ("Content-Type", "application/json" if status == 201 else "application/problem+json"),
        ]
        if status == 429:
            headers.append(("Retry-After", str(self.retry_after)))
        writer.write(
            wire.send(h11.Response(status_code=status, headers=headers))
            + wire.send(h11.Data(data=payload)) + wire.send(h11.EndOfMessage())
        )
        await writer.drain()
        await reader.read(1)  # Let the client close first.

    async def _serve(self, reader, writer, head: bytes) -> None:
        wire = WSConnection(ConnectionType.SERVER)
        wire.receive_data(head)
        request = next(wire.events())
        self._need(isinstance(request, events.Request) and request.target == "/v1/app", "wrong upgrade")
        self._need(request.subprotocols == ["cassist.app.v1"] and not request.extensions, "wrong negotiation")
        fields = [(name.lower(), value) for name, value in request.extra_headers]
        names = [name for name, _ in fields]
        self._need(not {b"cookie", b"origin"} & set(names), "forbidden header")
        self._need(names.count(b"authorization") == 1, "one bearer is needed")
        token = dict(fields)[b"authorization"].removeprefix(b"Bearer ").decode("ascii")
        router = self.is_router and [value for name, value in fields if name == b"cassist-router"] == [b"1"]
        self.upgrades += 1
        self._changed.set()
        if self.upgrade == "hang":
            await reader.read(1)
            return
        refusal = None
        if self.upgrade == "503":
            refusal = UPGRADE_UNAVAILABLE
        elif self.upgrade == "401" or token not in self._tokens:
            refusal = UPGRADE_DENIAL
        elif self.upgrade == "429" or any(other.token == token for other in self._open):
            refusal = UPGRADE_RATE_LIMITED
        if refusal is not None:
            writer.write(refusal.replace(b"Retry-After: 1\r", b"Retry-After: %d\r" % self.retry_after))
            await writer.drain()
            await reader.read(1)
            return
        connection = _Connection(writer, wire, token)
        writer.write(wire.send(events.AcceptConnection(subprotocol="cassist.app.v1", extra_headers=[
            *[(b"Cassist-Router", b"1")] * (router and {"no_echo": 0, "double_echo": 2}.get(self.upgrade, 1)),
        ])))
        self._open.append(connection)
        self._changed.set()
        try:
            await connection.send({
                "type": "hello", "version": 1, "engineInstance": self.instance,
                "connectionId": b64(secrets.token_bytes(16)), "binding": "direct_tls",
                "maxInFlight": 4,
            })
            await self._read(reader, connection)
        finally:
            self._open.remove(connection)

    async def _read(self, reader, connection: _Connection) -> None:
        text = ""
        clock = asyncio.get_running_loop().time
        begun, count = clock(), 0
        while chunk := await reader.read(4096):
            connection.wire.receive_data(chunk)
            for event in connection.wire.events():
                if getattr(event, "message_finished", True):
                    if (now := clock()) - begun >= self.limit_seconds:
                        begun, count = now, 0
                    count += 1
                    self._need(count <= self.message_limit, "too many messages in a second")
                if isinstance(event, events.CloseConnection):
                    self._need(event.code == 1000, "the client closed with an error")
                    return
                if isinstance(event, events.Pong):
                    continue
                self._need(isinstance(event, events.TextMessage), "not a text message")
                text += event.data
                self._need(len(text.encode("utf-8")) <= 8192, "message too long")
                if event.message_finished:
                    message, text = json.loads(text), ""
                    await self._message(connection, message)
                    self._changed.set()

    # Messages

    async def _message(self, connection: _Connection, value: dict) -> None:
        raise _Fault("this engine knows no requests")

    @staticmethod
    def _need(condition: bool, fault: str) -> None:
        if not condition:
            raise _Fault(fault)
