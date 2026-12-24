"""One upgraded connection to an engine: opening, frames, limits and pace; no Home Assistant import.

What the messages mean is not known here. ``api/app-wire/local-player.md`` and
``api/router/README.md`` have the limits.
"""

from __future__ import annotations

import asyncio
import socket
import sys
from collections import deque
from collections.abc import Callable

import h11
from wsproto import events as ws
from wsproto.connection import ConnectionState
from wsproto.utilities import ProtocolError

from . import client
from ._local_transport import open_pinned
from ._player_types import NotNegotiated
from .const import REQUEST_SECONDS

HELLO_LIMIT = 1024
MAX_IN_FLIGHT = 4
_CHUNK = 8192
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
MAX_UNASKED = 64
UNASKED_SECONDS = 10
# In any second, the contract allows a client 16 browse requests and 24 messages
# of all kinds, apart from a stop. The engine refuses over 24 browse requests, and
# over 32 messages, each stop included, end the connection. The places above
# PACE_MESSAGES are for a stop, for confirmations and for the answer to a ping.
_PACE_SECONDS = 1
_PACE_BROWSES = 12
PACE_MESSAGES = 16
MAX_MESSAGES = 24


class Quota:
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
        self._messages: deque[float] = deque(maxlen=MAX_MESSAGES)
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
        return max(self._until(self._messages, PACE_MESSAGES), self._until(self._browses, _PACE_BROWSES))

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


class Messages:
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
        self._controls = Quota(_MAX_CONTROLS, _CONTROL_SECONDS)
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
                    if isinstance(event, ws.Ping) and self.pace.delay(MAX_MESSAGES) <= 0:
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


async def open_stream(credentials: client.Credentials, needed: bytes) -> tuple[Messages, str, set[bytes]]:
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
            messages = Messages(reader, writer, connection, pending, trailing)
            instance, in_flight = client._read_hello(await messages.receive(HELLO_LIMIT))
            if in_flight != MAX_IN_FLIGHT:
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
