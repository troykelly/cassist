"""A fake engine with a local player, over real loopback TLS and WebSocket.

It proves a client against the contract in ``api/app-wire``, NOT against the
real engine. Its messages are the contract's own examples, and it checks each
client message against the valid client examples. No Home Assistant import.

    async with FakeEngine() as engine:
        link = await open_link(engine.credentials(), events)
        await link.watch()
        await engine.publish(engine.example("watchEvent", "A bad file was skipped")["snapshot"])
        await engine.settled()                      # the client acknowledged it
        engine.answer({"outcome": "rejected", "reason": "stale_track"}, {"code": "forbidden"}, None)

Set these at any time; they apply from the next request:

- ``pairing``: accept, refuse, lose_reply (it did pair), busy.
- ``upgrade``: accept, no_echo, double_echo, 401, 429, 503, hang.
- ``echo``: the value of the echoed header.
- ``volume``: 0 to 100, if the engine echoes the offer of ``player-volume.md``. None,
  as at first, is an engine without it. ``volume_echoes``: how often it echoes.
- ``tags``: null or an object, once ``tags_known`` says that it echoes the offer of
  ``player-tags.md``.
- ``preparing``: the same for ``player-preparing.md``, once ``preparing_known``.
- ``modes``: an object, if it echoes the offer of ``player-modes.md``. None: it does not.
- ``retry_after``: seconds in a 429 or 503. ``right``: control, read, none.
- ``snapshot``: what the next watch starts with; ``publish()`` replaces it.
- ``folders``: result bodies per folder ID, and None for the root. A cursor
  works as in the contract. ``{"code": ...}`` instead of a body is an error,
  and None is storage that hangs until ``release_browse()``.

As in the contract, a command counts for its controller until the player has
answered it, also on a new connection. Until then only a ``stop`` is taken:

- ``HOLD``: the player has not answered; ``release()`` lets it. A ``play`` waits
  for storage instead, so a ``stop`` or a lost connection drops it. Its storage
  call stays, and refuses another ``play``, until ``release()``.
- ``{"outcome": "unknown"}``: the same, but this reply is sent at once.
- None: the player has answered, but the reply is lost.
- A ``stop`` behind an unanswered command is answered after ``release()``.

Like the engine, it counts in windows of ``limit_seconds`` (1). A window starts with
the first message after the last window is over. A connection that sends more than
``message_limit`` messages (32) in one is cut without a close frame, and the last
message is not carried out; this is a fault too. More than ``browse_limit`` browse
requests (24) get ``rate_limited``, and their cursors stay valid.

There are no deadlines: nothing is dropped only because time passes.

Read these: ``commands`` (the body of every command that arrived, also of a
refused one), ``upgrades`` (attempts), ``connections`` (open now), ``pairings``
(requests that arrived), ``watching``, ``faults``.

If the client breaks the contract, the fake notes it in ``faults``, cuts the
connection, and leaving the ``async with`` block raises ``AssertionError``. A
test that does this on purpose clears ``faults``.
"""

from __future__ import annotations

import asyncio
import copy
import hashlib
import json
import re
import secrets
import time
from pathlib import Path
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

EXAMPLES = json.loads(
    (Path(__file__).resolve().parents[3] / "api/app-wire/local-player.examples.json").read_text(encoding="utf-8"),
)
HOLD = object()  # answer(HOLD): the player does not answer until release()

_ID = re.compile(r"[A-Za-z0-9_-]{21}[AQgw]")
_RANGES = {
    "id": (1, 2**32 - 1), "timeoutMs": (1, 5000), "sequence": (0, 2**32 - 1),
    "positionMs": (0, 604_800_000), "trackInstance": (1, 2**53 - 1),
}
_WAIT = 2


def matches(example, value, key=None) -> bool:
    """Whether a client frame has the shape of a valid example."""
    if isinstance(example, dict):
        return (
            isinstance(value, dict) and value.keys() == example.keys()
            and all(matches(example[name], value[name], name) for name in example)
        )
    if type(example) is int:
        low, high = _RANGES[key]
        return type(value) is int and low <= value <= high
    if _ID.fullmatch(example):
        return isinstance(value, str) and _ID.fullmatch(value) is not None
    return value == example


def client_frame(value) -> str | None:
    """The name of the client message in the contract, or None if it is not valid."""
    for name, group in EXAMPLES.items():
        if group["sender"] == "client" and any(matches(case["frame"], value) for case in group["valid"]):
            return name
    return None


def _sets_volume(value) -> bool:
    """Whether this is a valid command of ``player-volume.md``."""
    body = value.get("body")
    if not (isinstance(body, dict) and body.keys() == {"kind", "percent"} and body["kind"] == "volume"):
        return False
    percent = body["percent"]
    return type(percent) is int and 0 <= percent <= 100 and client_frame(value | {"body": {"kind": "stop"}}) == "commandRequest"


def _cancels(value) -> bool:
    """Whether this is a valid command of ``player-preparing.md``."""
    stop = value | {"body": {"kind": "stop"}}
    return value.get("body") == {"kind": "cancelPreparing"} and client_frame(stop) == "commandRequest"


def _sets_mode(value) -> bool:
    """Whether this is a valid command of ``player-modes.md``."""
    body = value.get("body")
    repeats = body in [{"kind": "repeat", "mode": mode} for mode in ("off", "all", "one")]
    shuffles = isinstance(body, dict) and body.keys() == {"kind", "on"} and body["kind"] == "shuffle" and type(body["on"]) is bool
    return (repeats or shuffles) and client_frame(value | {"body": {"kind": "stop"}}) == "commandRequest"


class _Fault(Exception):
    """The client broke the contract."""


class _Held:
    """A command that counts for its controller; no connection: nobody waits."""

    def __init__(self, connection, number: int, kind: str, reply) -> None:
        self.connection, self.number, self.kind, self.reply = connection, number, kind, reply


class _Connection:
    def __init__(self, writer, wire, token) -> None:
        self.writer, self.wire, self.token = writer, wire, token
        self.player = self.volume = self.tags = self.preparing = self.modes = False
        self.last_id = 0
        self.watch: str | None = None
        self.old_watches: set[str] = set()
        self.sequence = 0
        self.waiting = self.dirty = False  # for an acknowledgement; a newer snapshot
        self.timer: asyncio.TimerHandle | None = None
        self.cursors: dict[str, tuple[str | None, int]] = {}
        self.browse_window, self.browses = 0.0, 0

    async def send(self, value) -> None:
        text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
        try:
            self.writer.write(self.wire.send(events.TextMessage(data=text)))
            await self.writer.drain()
        except (OSError, ProtocolError):
            self.writer.transport.abort()

    def stop_timer(self) -> None:
        if self.timer is not None:
            self.timer.cancel()
            self.timer = None


class FakeEngine:
    """See the module text."""

    def __init__(self) -> None:
        key = self._key = standard_key()
        self._context = server_context(leaf(key, "127.0.0.1"), key)
        spki = key.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)
        self.pin = b64(hashlib.sha256(spki).digest())
        self.instance = b64(secrets.token_bytes(16))
        self.origin = ""
        self.pairing = self.upgrade = "accept"
        self.right = "control"
        self.echo = b"1"
        self.volume: int | None = None
        self.volume_echoes = 1
        self.tags_known = False
        self.tags: dict | None = None
        self.preparing_known = False
        self.modes: dict | None = None
        self.preparing: dict | None = None
        self.retry_after = 1
        self.acknowledge_seconds = 10
        self.message_limit = 32
        self.browse_limit = 24
        self.limit_seconds: float = 1
        self.snapshot = self.example("watchResult", "Nothing playing")["body"]["snapshot"]
        first = self.example("browseResult", "First page of the root")["body"]
        last = copy.deepcopy(first) | {"nextCursor": None}
        last["items"] = [{"id": "U" * 21 + "A", "kind": "track", "title": "02 Synthetic tone"}]
        folder = self.example("browseResult", "An empty folder")["body"]
        self.folders: dict[str | None, list[dict | None]] = {None: [first, last], folder["id"]: [folder]}
        self.commands: list[dict] = []
        self.faults: list[str] = []
        self.upgrades = self.pairings = 0
        self._answers: list = []
        # Per bearer, so that they outlive a connection.
        self._player: dict[str, list[_Held]] = {}
        self._storage: dict[str, _Held] = {}
        self._browsing: set[str] = set()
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

    async def renew(self, days: tuple[int, int]) -> None:
        """A new certificate with the same key and address, valid only on these days, counted from now."""
        port = self._server.sockets[0].getsockname()[1]
        self._server.close()
        await self.drop()
        self._context = server_context(leaf(self._key, "127.0.0.1", days), self._key)
        self._server = await asyncio.start_server(self._accept, "127.0.0.1", port, ssl=self._context)

    @property
    def watching(self) -> bool:
        return any(connection.watch for connection in self._open)

    def example(self, name: str, note: str) -> dict:
        """A copy of one frame of the contract, valid or invalid, by its note."""
        group = EXAMPLES[name]
        return next(copy.deepcopy(c["frame"]) for c in group["valid"] + group["invalid"] if c["note"] == note)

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
        """Set the replies to the next commands; after them, ``accepted`` again.

        A result body, ``{"code": ...}`` for a base error, None or ``HOLD``: see
        the module text.
        """
        self._answers.extend(replies)

    async def release(self, reply: dict | None = None) -> None:
        """Let the player, or storage, finish the one command that it works on."""
        waiting = [(token, None) for token in self._storage] + [(t, q) for t, q in self._player.items() if q]
        if len(waiting) != 1:
            raise AssertionError(f"expected one waiting command, not {len(waiting)}")
        token, queue = waiting[0]
        held = queue.pop(0) if queue else self._storage.pop(token)
        await self._give(held, reply or {"outcome": "accepted"})
        await self._work(token)

    def release_browse(self) -> None:
        """Let hanging storage finish; its late listing is dropped."""
        self._browsing.clear()

    async def publish(self, snapshot: dict) -> None:
        """Set the snapshot, and send it once the client has acknowledged the last."""
        self.snapshot = copy.deepcopy(snapshot)
        for connection in self._open:
            if connection.watch:
                connection.dirty = True
                await self._send_event(connection)

    async def end_watch(self, code: str) -> None:
        for connection in self._open:
            await self._end(connection, code)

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
        self._player.clear()
        self._storage.clear()
        self._browsing.clear()
        if not keep_pairings:
            self._tokens.clear()

    async def settled(self) -> None:
        """Wait until the client has acknowledged the newest snapshot."""
        await self.until(lambda: self.watching and not any(c.waiting or c.dirty for c in self._open))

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
        offered = [value for name, value in fields if name == b"cassist-local-player"] == [b"1"]
        volume = offered and self.volume is not None and [
            value for name, value in fields if name == b"cassist-player-volume"] == [b"1"]
        tags = offered and self.tags_known and [
            value for name, value in fields if name == b"cassist-player-tags"] == [b"1"]
        preparing = offered and self.preparing_known and [
            value for name, value in fields if name == b"cassist-player-preparing"] == [b"1"]
        modes = offered and self.modes is not None and [
            value for name, value in fields if name == b"cassist-player-modes"] == [b"1"]
        self.upgrades += 1
        self._changed.set()
        if self.upgrade == "hang":
            await reader.read(1)
            return
        refusal = None
        if isinstance(self.upgrade, bytes):
            refusal = self.upgrade
        elif self.upgrade == "503":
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
        connection.player = offered and self.upgrade == "accept"
        echoes = {"no_echo": 0, "double_echo": 2}.get(self.upgrade, 1) if offered else 0
        connection.tags, connection.preparing, connection.modes = tags, preparing, modes
        connection.volume = volume and self.volume_echoes == 1
        writer.write(wire.send(events.AcceptConnection(subprotocol="cassist.app.v1", extra_headers=[
            *[(b"Cassist-Local-Player", self.echo)] * echoes,
            *[(b"Cassist-Player-Volume", b"1")] * (self.volume_echoes if volume else 0),
            *[(b"Cassist-Player-Tags", b"1")] * tags,
            *[(b"Cassist-Player-Preparing", b"1")] * preparing,
            *[(b"Cassist-Player-Modes", b"1")] * modes,
        ])))
        self._open.append(connection)
        self._changed.set()
        try:
            await connection.send({
                "type": "hello", "version": 1, "engineInstance": self.instance,
                "connectionId": b64(secrets.token_bytes(16)), "binding": "direct_tls",
                "maxInFlight": 4 if connection.player else 1,
            })
            await self._read(reader, connection)
        finally:
            connection.stop_timer()
            self._open.remove(connection)
            play = self._storage.get(token)
            if play is not None and play.connection is connection:
                play.connection = None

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
        extra = (
            (connection.volume and _sets_volume(value)) or (connection.preparing and _cancels(value))
            or (connection.modes and _sets_mode(value))
        )
        name = "commandRequest" if extra else client_frame(value)
        self._need(name is not None, "not a valid client message")
        self._need(connection.player, "the player was not negotiated")
        if name == "watchAck":
            await self._acknowledge(connection, value)
        elif name == "watchClose":
            if value["watchId"] == connection.watch:
                self._retire(connection)
            else:
                self._need(value["watchId"] in connection.old_watches, "closed an unknown watch")
        else:
            number = value["id"]
            self._need(number > connection.last_id, "request ID does not rise")
            connection.last_id = number
            handler = {
                "watchRequest": self._watch, "commandRequest": self._command, "browseRequest": self._browse,
            }[name]
            await handler(connection, number, value["body"])

    async def _watch(self, connection: _Connection, number: int, _body: dict) -> None:
        if self.right == "none":
            await self._respond(connection, number, {"code": "not_found"})
        elif connection.watch:
            await self._respond(connection, number, {"code": "rate_limited"})
        else:
            connection.watch = b64(secrets.token_bytes(16))
            connection.sequence = 0
            connection.dirty = False
            self._expect(connection)
            await self._respond(connection, number, {
                "watchId": connection.watch, "sequence": 0, "snapshot": self._shown_to(connection),
            })

    async def _acknowledge(self, connection: _Connection, value: dict) -> None:
        if value["watchId"] != connection.watch:
            self._need(value["watchId"] in connection.old_watches, "acknowledged an unknown watch")
            return
        self._need(
            connection.waiting and value["sequence"] == connection.sequence, "acknowledged another snapshot",
        )
        connection.waiting = False
        connection.stop_timer()
        await self._send_event(connection)

    async def _send_event(self, connection: _Connection) -> None:
        if connection.dirty and not connection.waiting:
            connection.dirty = False
            connection.sequence += 1
            self._expect(connection)
            await connection.send({
                "type": "watchEvent", "watchId": connection.watch, "sequence": connection.sequence,
                "snapshot": self._shown_to(connection),
            })

    def _expect(self, connection: _Connection) -> None:
        connection.waiting = True
        connection.timer = asyncio.get_running_loop().call_later(
            self.acknowledge_seconds, self._late, connection,
        )

    def _late(self, connection: _Connection) -> None:
        self.faults.append("a snapshot was not acknowledged in time")
        task = asyncio.ensure_future(self._end(connection, "resync_required"))
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)

    async def _end(self, connection: _Connection, code: str) -> None:
        if connection.watch:
            watch = connection.watch
            self._retire(connection)
            await connection.send({"type": "watchEnd", "watchId": watch, "code": code})

    @staticmethod
    def _retire(connection: _Connection) -> None:
        connection.old_watches.add(connection.watch)
        connection.watch = None
        connection.waiting = connection.dirty = False
        connection.stop_timer()

    def _seen(self) -> dict:
        return self.snapshot | {"controlAllowed": self.right == "control"}

    def _shown_to(self, connection: _Connection) -> dict:
        extras = {"volume": self.volume} if connection.volume else {}
        if connection.tags:
            extras["tags"] = self.tags if self.snapshot["track"] else None
        if connection.preparing:
            extras["preparing"] = self.preparing
        if connection.modes:
            extras["modes"] = self.modes
        return self._seen() | extras

    async def _command(self, connection: _Connection, number: int, body: dict) -> None:
        self.commands.append(body)
        stop = body["kind"] == "stop"
        if self.right != "control":
            await self._respond(connection, number, {"code": "not_found" if self.right == "none" else "forbidden"})
            return
        queue = self._player.setdefault(connection.token, [])
        play = self._storage.get(connection.token)
        waiting = play is not None and play.connection is not None
        if stop:
            if waiting:  # The drop comes first and stands on its own.
                await self._give(play, {"code": "cancelled"})
                play.connection = None
            refused = sum(held.kind == "stop" and held.connection is connection for held in queue) >= 2
        else:
            refused = bool(queue) or waiting or (play is not None and body["kind"] == "play")
        if refused:
            await self._respond(connection, number, {"code": "rate_limited"})
            return
        reply = self._answers.pop(0) if self._answers else {"outcome": "accepted"}
        held = _Held(connection, number, body["kind"], reply)
        if reply is HOLD and held.kind == "play":
            self._storage[connection.token] = held
        else:
            queue.append(held)
            await self._work(connection.token)

    async def _work(self, token: str) -> None:
        """The player takes one command after the other, up to one it is stuck on."""
        queue = self._player.get(token, [])
        while queue and queue[0].reply is not HOLD:
            held = queue[0]
            reply, held.reply = held.reply, HOLD
            await self._give(held, reply)
            if reply == {"outcome": "unknown"}:
                held.connection = None
                return
            queue.pop(0)

    async def _give(self, held: _Held, reply: dict | None) -> None:
        if reply is not None and held.connection in self._open:
            await self._respond(held.connection, held.number, reply)

    async def _browse(self, connection: _Connection, number: int, body: dict) -> None:
        now = asyncio.get_running_loop().time()
        if now - connection.browse_window >= self.limit_seconds:
            connection.browse_window, connection.browses = now, 0
        connection.browses += 1
        if connection.browses > self.browse_limit:
            await self._respond(connection, number, {"code": "rate_limited"})
            return
        if self.right == "none":
            await self._respond(connection, number, {"code": "not_found"})
            return
        if connection.token in self._browsing:
            await self._respond(connection, number, {"code": "rate_limited"})
            return
        asked = body.get("id")
        root = self.folders.get(None)
        folder = None if root and root[0] and asked == root[0].get("id") else asked
        if "cursor" in body:
            held = connection.cursors.get(body["cursor"])
            if held is None or held[0] != folder:
                await self._respond(connection, number, {"code": "cursor_expired"})
                return
            index = held[1]
        else:  # A new listing ends all cursors of the one before.
            connection.cursors.clear()
            index = 0
        pages = self.folders.get(folder)
        reply = pages[index] if pages else {"code": "not_found"}
        if reply is None:
            self._browsing.add(connection.token)
        else:
            if reply.get("nextCursor"):
                connection.cursors[reply["nextCursor"]] = (folder, index + 1)
            await self._respond(connection, number, reply)

    async def _respond(self, connection: _Connection, number: int, reply: dict) -> None:
        if "code" in reply:
            waits = {"retryAfterMs": 1000} if reply["code"] in ("rate_limited", "unavailable") else {}
            await connection.send({"type": "error", "id": number} | waits | reply)
        else:
            await connection.send({"type": "result", "id": number, "body": reply})

    @staticmethod
    def _need(condition: bool, fault: str) -> None:
        if not condition:
            raise _Fault(fault)
