# Goes together with the old player protocol of the engine.
"""One live connection to the local player; no Home Assistant import.

The link never reconnects, never sends a command twice and never asks for the
state by itself. ``api/app-wire/local-player.md`` defines the rules, and
``player-volume.md``, ``player-tags.md``, ``player-preparing.md`` and
``player-modes.md`` beside it those of the extras.
"""

from __future__ import annotations

import asyncio
import logging
import secrets
import socket
import sys
from collections import deque
from collections.abc import Callable
from dataclasses import dataclass
from typing import Protocol

import h11
from wsproto import events as ws
from wsproto.connection import ConnectionState
from wsproto.utilities import ProtocolError

import _player_wire as wire
from custom_components.cassist import client
from custom_components.cassist._local_transport import open_pinned
from _player_values import Command, Reply, Snapshot
from custom_components.cassist._player_types import NotNegotiated, Page, RequestFailed
from custom_components.cassist.const import REQUEST_SECONDS

_LOGGER = logging.getLogger(__name__)
_EXTRAS = {
    "volume": client._VOLUME_HEADER, "tags": client._TAGS_HEADER, "preparing": client._PREPARING_HEADER,
    "modes": client._MODES_HEADER,
}
# These commands belong to an extra.
_NEEDS = {"volume": "volume", "cancelPreparing": "preparing", "repeat": "modes", "shuffle": "modes"}
_CHUNK = 8192
_CLOSE_SECONDS = 2
_MAX_FRAGMENTS = 512  # the engine needs one; more would only cost time
# The kernel watches the connection. The engine sends a ping only if another
# connection asks for this one's place, at most every 10 seconds, and a pong
# only for a ping, which this link never sends. At most this many may come in
# any such time, and inside one unfinished message. An idle connection has no
# limit in total.
_MAX_CONTROLS = 8
_CONTROL_SECONDS = 60
# Messages that answer no open request. The engine sends at most one event per
# second, and only after an acknowledgement; so this is over six times as many.
_MAX_UNASKED = 64
_UNASKED_SECONDS = 10
# In any second, the contract allows a client 16 browse requests and 24 messages
# of all kinds, apart from a stop. The engine refuses over 24 browse requests, and
# over 32 messages, each stop included, end the connection. A browse waits for its
# turn. A command never waits: beyond the limit it is refused here, and a stop is
# always sent. The eight places above _PACE_MESSAGES are for what must go at once.
# A command and a stop can become unknown together. Then a watch is closed, a new
# one registered and its snapshot acknowledged, twice; and two events can follow.
_PACE_SECONDS = 1
_PACE_BROWSES = 12
_PACE_MESSAGES = 16
_MAX_MESSAGES = 24


class LinkEvents(Protocol):
    """Plain callbacks on the event loop. They must not block or raise.

    They can come as soon as ``open_link`` has returned.
    """

    def snapshot(self, snapshot: Snapshot) -> None:
        """Show a later snapshot; ``watch()`` itself returns the first one."""

    def watch_ended(self, code: str) -> None:
        """The engine ended the live watch; the connection is still open."""

    def lost(self) -> None:
        """The connection is gone. Called once, unless ``close()`` came first.

        Open requests get their outcome right after this call.
        """


@dataclass(slots=True, repr=False)
class _Request:
    slot: str
    operation: str
    done: asyncio.Future
    timer: asyncio.TimerHandle
    folder: str | None = None
    abandoned: bool = False  # its caller was cancelled


@dataclass(slots=True, repr=False)
class _Watch:
    id: str
    sequence: int = 0
    accepted: bool = False  # the first snapshot is acknowledged
    ended: str | None = None


class _Quota:
    """At most ``count`` events in any ``seconds``."""

    def __init__(self, count: int, seconds: float) -> None:
        self._times: deque[float] = deque(maxlen=count)
        self._seconds = seconds

    def take(self) -> None:
        now = asyncio.get_running_loop().time()
        if len(self._times) == self._times.maxlen and now - self._times[0] < self._seconds:
            raise client.ProtocolFailure
        self._times.append(now)


class _Pace:
    """What was sent in the last second. It sets no timer.

    Browse requests and commands each wait for the reply to the one before. So
    even if the network delays messages, they reach the engine at most one more
    than this in the same time.
    """

    def __init__(self, clock: Callable[[], float]) -> None:
        self._clock = clock
        self._messages: deque[float] = deque(maxlen=_MAX_MESSAGES)
        self._browses: deque[float] = deque(maxlen=_PACE_BROWSES)

    def sent(self) -> None:
        self._messages.append(self._clock())

    def browsed(self) -> None:
        """The message just sent was a browse."""
        self._browses.append(self._messages[-1])

    def delay(self, limit: int) -> float:
        """How long until fewer than ``limit`` messages were sent in a second."""
        return self._until(self._messages, limit)

    def browse_delay(self) -> float:
        return max(self._until(self._messages, _PACE_MESSAGES), self._until(self._browses, _PACE_BROWSES))

    def _until(self, times: deque[float], limit: int) -> float:
        if len(times) < limit:
            return 0.0
        return max(0.0, times[-limit] + _PACE_SECONDS - self._clock())


class _Frames:
    """Tell whether the stream stands inside a frame; wsproto does not say."""

    def __init__(self) -> None:
        self._header = bytearray()
        self._left = 0

    @property
    def inside(self) -> bool:
        return bool(self._header or self._left)

    def feed(self, data: bytes) -> None:
        at = 0
        while at < len(data):
            if self._left:
                step = min(self._left, len(data) - at)
                self._left -= step
                at += step
                continue
            self._header.append(data[at])
            at += 1
            if len(self._header) < 2:
                continue
            # A server never masks, and wsproto refuses it.
            size = self._header[1] & 127
            extra = {126: 2, 127: 8}.get(size, 0)
            if len(self._header) == 2 + extra:
                self._left = int.from_bytes(self._header[2:]) if extra else size
                self._header.clear()


class _Messages:
    """Complete text messages over one upgraded stream.

    Memory and work are bounded by the text limit, the number of fragments and
    the number of control frames. What wsproto holds beyond that is less than
    one chunk and one frame header.
    """

    def __init__(self, reader, writer, connection, pending, trailing: bytes) -> None:
        self._reader = reader
        self.writer = writer
        self._wire = connection
        self._events = pending[0]
        self._frames = _Frames()
        self._frames.feed(trailing)
        self._controls = _Quota(_MAX_CONTROLS, _CONTROL_SECONDS)
        self.pace = _Pace(asyncio.get_running_loop().time)

    async def receive(self, limit: int) -> bytes:
        text = bytearray()
        started = False
        fragments = controls = 0
        async with asyncio.timeout(None) as deadline:
            while True:
                event = next(self._events, None)
                if event is None:
                    # wsproto has used all it can. If a frame or a message is
                    # not complete, the rest must come soon.
                    if not (started or self._frames.inside):
                        deadline.reschedule(None)
                    elif deadline.when() is None:
                        deadline.reschedule(asyncio.get_running_loop().time() + REQUEST_SECONDS)
                    chunk = await self._reader.read(_CHUNK)
                    if not chunk:
                        raise ConnectionError
                    # read() returns at once while bytes are waiting.
                    await asyncio.sleep(0)
                    self._frames.feed(chunk)
                    self._wire.receive_data(chunk)
                    self._events = self._wire.events()
                elif isinstance(event, ws.TextMessage):
                    started = True
                    data = event.data.encode("utf-8")
                    # A frame that arrives in parts gives an event for each.
                    fragments += event.frame_finished
                    if fragments > _MAX_FRAGMENTS or len(text) + len(data) > limit:
                        raise client.ProtocolFailure
                    text += data
                    if event.message_finished:
                        return bytes(text)
                elif isinstance(event, (ws.Ping, ws.Pong)):
                    self._controls.take()
                    controls += started
                    if controls > _MAX_CONTROLS:
                        raise client.ProtocolFailure
                    # Beyond the limit a ping gets no answer; a later one does.
                    if isinstance(event, ws.Ping) and self.pace.delay(_MAX_MESSAGES) <= 0:
                        self.writer.write(self._wire.send(event.response()))
                        self.pace.sent()
                elif isinstance(event, ws.CloseConnection) and self._wire.state is ConnectionState.REMOTE_CLOSING:
                    raise ConnectionError
                else:  # A binary message, or a frame that wsproto refused.
                    raise client.ProtocolFailure

    def packet(self, text: str) -> bytes:
        return self._wire.send(ws.TextMessage(data=text))

    def goodbye(self) -> bytes:
        return self._wire.send(ws.CloseConnection(code=1000))


class PlayerLink:
    """At most one watch request, browse, command and ``stop`` at a time.

    A second one while the first still has a waiting caller is a mistake in the
    calling code and raises ``RuntimeError``.
    """

    def __init__(
        self, messages: _Messages, instance: str, events: LinkEvents,
        extras: frozenset[str] = frozenset(),
    ) -> None:
        self.instance = instance
        self.extras = extras  # what the engine shows beyond the local-player contract
        self._messages = messages
        self._events = events
        self._loop = asyncio.get_running_loop()
        self._first_id = self._next_id = secrets.randbelow(2**31 - 1) + 1
        self._requests: dict[int, _Request] = {}
        self._slots: dict[str, _Request] = {}
        self._watch: _Watch | None = None
        # Events of these can still be on their way.
        self._retired: deque[str] = deque(maxlen=4)
        self._unasked = _Quota(_MAX_UNASKED, _UNASKED_SECONDS)
        self._browsing = False
        self._over = False
        self.malformed = False  # it ended because the engine broke the contract
        self._ended = self._loop.create_future()
        self._task = self._loop.create_task(self._run(), name="cassist player link")

    async def watch(self) -> Snapshot:
        """Close an old watch, register a new one and return its first snapshot.

        Without an answer in time the whole connection ends, because a late
        answer would start a watch that nobody knows of. That is ``lost`` too.
        ``ProtocolFailure`` means that it ended because of a malformed message.
        """
        self._check_slot("watch")
        self._close_watch()
        request = self._start("watch", wire.WATCH, {})
        if request is None:
            raise self._loss()
        try:
            start = await asyncio.shield(request.done)
        except asyncio.CancelledError:
            request.abandoned = True
            if self._watch is not None and not self._watch.accepted:
                self._close_watch()
            raise
        if isinstance(start, client.ClientError):
            raise start
        current = self._watch
        if self._over or current is None or current.id != start.watch:
            raise self._loss()
        if current.ended is not None:
            self._watch = None
            raise RequestFailed(current.ended)
        # Acknowledge here and not on arrival: then no later snapshot can
        # overtake the first one.
        current.accepted = True
        self._send(wire.watch_ack(current.id, 0))
        return start.snapshot

    async def command(self, command: Command) -> Reply:
        """Send once. Every outcome is a ``Reply``; only a misuse raises."""
        body = wire.command_body(command)
        if isinstance(body, Reply):
            return body
        if command.kind in _NEEDS and _NEEDS[command.kind] not in self.extras:
            return Reply("not_sent")
        slot = "stop" if command.kind == "stop" else "command"
        if self._check_slot(slot, raising=False):
            # The command of a cancelled caller has no answer yet. The engine
            # would refuse this one in the same way.
            return Reply("error", "rate_limited")
        if slot != "stop" and self.command_delay() > 0:
            # Not sent, but the same as if the engine had refused it.
            return Reply("error", "rate_limited")
        request = self._start(slot, wire.COMMAND, body)
        if request is None:
            return Reply("not_sent")
        return await self._wait(request)

    def command_delay(self) -> float:
        """How long until a command, apart from a stop, is not refused here."""
        return self._messages.pace.delay(_PACE_MESSAGES)

    async def browse(self, id: str | None = None, cursor: str | None = None) -> Page:
        """Fetch one page of a folder; without ``id`` that is the library root.

        It may wait for its turn before it is sent, and is sent once more if the
        engine asks for a pause. All of that is part of its time.
        """
        body = wire.browse_body(id, cursor)
        if isinstance(body, str):
            raise RequestFailed(body)
        if self._browsing:
            raise RuntimeError("the player link has such a request already")
        self._check_slot("browse")
        due = self._loop.time() + REQUEST_SECONDS
        self._browsing = True
        try:
            await self._turn(0.0, due, RequestFailed("deadline_exceeded"))
            result = await self._browse_once(id, body, due)
            if isinstance(result, RequestFailed) and result.code == "rate_limited":
                # Once more, and only after the time that the engine asks for.
                # Such a refusal keeps the list that the cursor belongs to.
                await self._turn(self._loop.time() + result.retry_after, due, result)
                result = await self._browse_once(id, body, due)
        finally:
            self._browsing = False
        if isinstance(result, RequestFailed):
            raise result
        return result

    async def _turn(self, earliest: float, due: float, failure: RequestFailed) -> None:
        """Wait until a browse may go; raise ``failure`` if that is too late."""
        while not self._over:
            now = self._loop.time()
            delay = max(0.0, earliest - now, self._messages.pace.browse_delay())
            if now + delay >= due:
                raise failure
            if delay <= 0:
                return
            await asyncio.wait([self._ended], timeout=delay)

    async def _browse_once(self, folder: str | None, body: dict, due: float) -> Page | RequestFailed:
        request = self._start("browse", wire.BROWSE, body, folder=folder, due=due)
        if request is None:
            return RequestFailed("lost")
        self._messages.pace.browsed()
        return await self._wait(request)

    async def close(self) -> None:
        """Close for good. Open commands become ``unknown``; ``lost`` is not called."""
        writer = self._messages.writer
        try:
            if not self._over:
                self._finish()
                try:
                    writer.write(self._messages.goodbye())
                    writer.close()
                except (OSError, ProtocolError):
                    writer.transport.abort()
            # The engine accepts one connection per controller. So let it see
            # the end before the caller opens another one.
            await asyncio.wait({self._task}, timeout=_CLOSE_SECONDS)
        finally:
            writer.transport.abort()

    # Requests

    def _check_slot(self, slot: str, *, raising: bool = True) -> bool:
        request = self._slots.get(slot)
        if request is None:
            return False
        if not request.abandoned:
            raise RuntimeError("the player link has such a request already")
        if raising:
            raise RequestFailed("rate_limited")
        return True

    def _start(
        self, slot: str, operation: str, body: dict, *, folder: str | None = None, due: float | None = None,
    ) -> _Request | None:
        """Write one request, or return None if not a byte of it was written."""
        number = self._next_id
        now = self._loop.time()
        due = now + REQUEST_SECONDS if due is None else due
        # The engine gives up when this side does.
        if number >= 2**32 or not self._send(wire.request(number, operation, body, due - now)):
            return None
        self._next_id += 1
        request = _Request(
            slot, operation, self._loop.create_future(),
            self._loop.call_at(due, self._expire, number), folder,
        )
        self._requests[number] = self._slots[slot] = request
        return request

    def _send(self, text: str) -> bool:
        writer = self._messages.writer
        if self._over or writer.transport.is_closing():
            return False
        try:
            packet = self._messages.packet(text)
        except ProtocolError:
            return False
        # From here on, bytes may have left. There is no drain here: requests
        # are few and small, and the reading side waits for acknowledgements.
        writer.write(packet)
        self._messages.pace.sent()
        return True

    @staticmethod
    async def _wait(request: _Request):
        try:
            return await asyncio.shield(request.done)
        except asyncio.CancelledError:
            request.abandoned = True
            raise

    def _take(self, number: int) -> _Request:
        request = self._requests.pop(number)
        del self._slots[request.slot]
        request.timer.cancel()
        return request

    def _expire(self, number: int) -> None:
        operation = self._requests[number].operation
        if operation == wire.WATCH:
            # Its late result would start a watch that nobody knows of.
            self._lose()
            return
        request = self._take(number)
        request.done.set_result(
            Reply("unknown") if operation == wire.COMMAND else RequestFailed("deadline_exceeded")
        )

    # Incoming

    async def _run(self) -> None:
        try:
            while True:
                raw = await self._messages.receive(wire.MESSAGE_LIMIT)
                if not self._over:
                    self._handle(wire.message(raw, self._loop.time(), self.extras))
                    # Read no more while the engine does not take our answers.
                    await self._messages.writer.drain()
        except (ProtocolError, client.ProtocolFailure):
            self.malformed = True
        except (OSError, TimeoutError):
            pass
        except Exception as error:  # noqa: BLE001 - its text could hold a title
            _LOGGER.error("The player connection stopped: %s", type(error).__name__)
        finally:
            self._lose()

    def _handle(self, message: wire.Result | wire.Failure | wire.WatchEvent | wire.WatchEnd) -> None:
        reply = isinstance(message, (wire.Result, wire.Failure))
        if not (reply and message.id in self._requests):
            self._unasked.take()
        if reply:
            self._reply(message)
        elif message.watch in self._retired:
            return
        elif self._watch is None or message.watch != self._watch.id:
            raise client.ProtocolFailure
        elif isinstance(message, wire.WatchEnd):
            self._retired.append(self._watch.id)
            if self._watch.accepted:
                self._watch = None
                self._events.watch_ended(message.code)
            else:  # watch() has not returned yet, and reports it.
                self._watch.ended = message.code
        else:
            self._event(self._watch, message)

    def _event(self, watch: _Watch, message: wire.WatchEvent) -> None:
        if message.sequence <= watch.sequence:
            return
        if not watch.accepted or message.sequence != watch.sequence + 1:
            raise client.ProtocolFailure
        self._events.snapshot(message.snapshot)
        watch.sequence = message.sequence
        self._send(wire.watch_ack(watch.id, message.sequence))

    def _reply(self, message: wire.Result | wire.Failure) -> None:
        request = self._requests.get(message.id)
        if request is None:
            # A late reply is ignored; a reply to nothing is a fault.
            if self._first_id <= message.id < self._next_id:
                return
            raise client.ProtocolFailure
        # Check first: after a malformed reply the request is still open, and
        # _lose() then gives it its outcome.
        if isinstance(message, wire.Failure):
            failure = wire.failure(request.operation, message)
            outcome = (
                Reply("error", failure.code) if request.operation == wire.COMMAND
                else RequestFailed(failure.code, failure.retry_after)
            )
        elif request.operation == wire.COMMAND:
            outcome = wire.command_result(message.body)
        elif request.operation == wire.BROWSE:
            outcome = wire.page(message.body, request.folder)
        else:
            outcome = wire.watch_result(message.body, self._loop.time(), self.extras)
            self._watch = _Watch(outcome.watch)
            if request.abandoned:
                self._close_watch()
        self._take(message.id)
        request.done.set_result(outcome)

    def _close_watch(self) -> None:
        watch, self._watch = self._watch, None
        if watch is not None and watch.ended is None:
            self._retired.append(watch.id)
            self._send(wire.watch_close(watch.id))

    # The end

    def _loss(self) -> client.ClientError:
        return client.ProtocolFailure() if self.malformed else RequestFailed("lost")

    def _finish(self) -> None:
        self._over = True
        self._ended.set_result(None)
        self._watch = None
        for number in list(self._requests):
            request = self._take(number)
            request.done.set_result(
                Reply("unknown") if request.operation == wire.COMMAND
                else self._loss() if request.operation == wire.WATCH else RequestFailed("lost")
            )

    def _lose(self) -> None:
        self._messages.writer.transport.abort()
        if not self._over:
            self._finish()
            self._events.lost()


async def open_link(credentials: client.Credentials, events: LinkEvents) -> PlayerLink:
    """Connect once, and offer and require the local-player extension.

    The extras are offered too, but an engine without them is just as good.
    """
    messages, instance, echoed = await open_stream(credentials, client._PLAYER_HEADER)
    return PlayerLink(
        messages, instance, events,
        frozenset(name for name, header in _EXTRAS.items() if header in echoed),
    )


async def open_stream(credentials: client.Credentials, needed: bytes) -> tuple[_Messages, str, set[bytes]]:
    """Connect once; ``needed`` is the offer without which this is no use.

    The saved instance is not compared: the pin and the accepted bearer prove
    the engine, and a restarted engine has a new instance.
    """
    if not client._valid_credentials(credentials):
        # A fault in our own storage; nobody was contacted.
        raise client.Unavailable
    writer = None
    opened = False
    try:
        async with asyncio.timeout(REQUEST_SECONDS):
            reader, writer = await open_pinned(credentials._origin, credentials._pin)
            if not _watch_for_silence(writer):
                raise NotNegotiated  # Without it we may not even offer.
            connection, pending, echoed, trailing = await client._negotiate(reader, writer, credentials, player=True)
            if needed not in echoed:
                raise NotNegotiated
            messages = _Messages(reader, writer, connection, pending, trailing)
            instance, in_flight = client._read_hello(await messages.receive(wire.HELLO_LIMIT))
            if in_flight != wire.MAX_IN_FLIGHT:
                raise client.ProtocolFailure
        opened = True
        return messages, instance, echoed
    except (OSError, TimeoutError):
        raise client.Unavailable() from None
    except (ValueError, TypeError, RecursionError, ProtocolError, h11.ProtocolError):
        raise client.ProtocolFailure() from None
    finally:
        if writer is not None and not opened:
            writer.transport.abort()


def _watch_for_silence(writer: asyncio.StreamWriter) -> bool:
    """Let the kernel notice a vanished engine; False if it cannot."""
    if writer.transport.is_closing():
        raise ConnectionError
    idle = getattr(socket, "TCP_KEEPIDLE", None) or getattr(socket, "TCP_KEEPALIVE", None)
    try:
        connection = writer.get_extra_info("socket")
        connection.setsockopt(socket.SOL_SOCKET, socket.SO_KEEPALIVE, 1)
        connection.setsockopt(socket.IPPROTO_TCP, idle, 15)
        connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_KEEPINTVL, 5)
        connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_KEEPCNT, 3)
        if sys.platform == "linux":
            connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_USER_TIMEOUT, 30_000)
    except (OSError, AttributeError, TypeError):
        return False
    return True
