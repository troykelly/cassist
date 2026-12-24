"""One live connection to a router; no Home Assistant import.

It never reconnects by itself. ``api/router`` defines
the contents, and its README how they are wrapped. The stream, its limits and
the opening are those of ``_stream``.
"""

from __future__ import annotations

import asyncio
import logging
import secrets
import time
from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass, field
from typing import Literal, Protocol

from wsproto.utilities import ProtocolError

from . import _router_wire as router_wire
from . import _stream as stream
from . import client
from ._player_types import Page
from ._router import Change
from ._router_reader import Again, Reader
from ._router_wire import Done, Part, Refusal
from .const import REQUEST_SECONDS

_LOGGER = logging.getLogger(__name__)
_CLOSE_SECONDS = 2
CONFIRM_MESSAGES = 4
CONFIRM_SECONDS = 1
_NOT_NOW = frozenset({"rate_limited", "unavailable", "deadline_exceeded", "not_sent"})
_PLACES = stream.MAX_IN_FLIGHT - 1  # the last one is only for a stop
REPEAT_SECONDS = 10  # after what a person did; later nothing may start by itself
# The engine knows a request for 10 minutes. Shortly before that, "not received" could be untrue.
ASK_SECONDS = 9 * 60
_UNKNOWN = Refusal("outcome_unknown")
_LOST = Refusal("lost")  # a word of ours: no answer came, so nobody knows whether it was done
SUPERSEDED = Refusal("superseded")  # ours too: not sent, because something newer came first
MAX_PARTS = 512  # of one change; at 16 KiB each, more than any home has


def _clock() -> float:
    """Seconds that also count while the computer sleeps, unlike those of the event loop."""
    return time.clock_gettime(getattr(time, "CLOCK_BOOTTIME", time.CLOCK_MONOTONIC))


@dataclass(frozen=True, slots=True)
class Action:
    """Something that a person wants once, and now.

    The engine tells a repetition by the ID. The start of the engine belongs to
    it: with that of a later start, the engine would take it for a new action.
    ``way`` is the address, the key and the pairing that it was meant for.
    """

    operation: Literal["apply", "transport", "output"]
    body: Mapping[str, object] = field(repr=False)
    instance: str = field(repr=False)
    way: client.Credentials = field(repr=False)
    begun: float = field(default_factory=_clock)
    id: str = field(default_factory=lambda: secrets.token_urlsafe(16), repr=False)

    @classmethod
    def of(cls, changes: Iterable[Change], link: RouterLink) -> Action:
        """One list of changes. A single stop goes the way that is always free."""
        changes = list(changes)
        if len(changes) == 1 and changes[0].kind == "transport" and not str(changes[0].fields.get("input")).startswith("ref:"):
            return cls("transport", dict(changes[0].fields), link.instance, link.way)
        return cls("apply", {"changes": [change.body() for change in changes]}, link.instance, link.way)

    @property
    def stops(self) -> bool:
        return self.operation == "transport" and self.body["action"] == "stop"


class LinkEvents(Protocol):
    """Plain callbacks on the event loop. They must not block or raise."""

    def part(self, part: Part) -> None:
        """Take a later part; ``watch()`` itself returns the first one."""

    def watch_ended(self, code: str) -> None:
        """The engine ended the watch; the connection is still open."""

    def lost(self) -> None:
        """The connection is gone. Called once, unless ``close()`` came first."""


@dataclass(slots=True, repr=False)
class _Request:
    operation: str
    done: asyncio.Future
    timer: asyncio.TimerHandle
    results: int | None = None  # how many changes it had
    folder: str | None = None


@dataclass(slots=True, repr=False)
class _Watch:
    reader: Reader
    accepted: bool = False
    more: bool = False
    parts: int = 0  # of the change that is coming
    sequence: int = 0  # of the last message that was read
    unconfirmed: int = 1  # messages; the answer is the first one
    ended: str | None = None


async def open_router(credentials: client.Credentials, events: LinkEvents) -> RouterLink:
    """Connect once to an engine that is a router; ``NotNegotiated`` if it is an older one."""
    messages, instance, _ = await stream.open_stream(credentials, client._ROUTER_HEADER)
    return RouterLink(messages, instance, credentials, events)


class RouterLink:
    def __init__(self, messages: stream.Messages, instance: str, way: client.Credentials, events: LinkEvents) -> None:
        self.instance, self.way = instance, way
        self._messages = messages
        self._events = events
        self._loop = asyncio.get_running_loop()
        self._first = self._next = secrets.randbelow(2**31 - 1) + 1
        self._requests: dict[int, _Request] = {}
        self._watch: _Watch | None = None
        self._unwanted = False  # the caller of watch() has gone
        self._reader = Reader()
        self._asked = False  # there was a watch, so something of it can still come
        self._unasked = stream.Quota(stream.MAX_UNASKED, stream.UNASKED_SECONDS)
        self._line = asyncio.Lock()  # actions reach the engine in the order of the wishes
        self._over = False
        self.malformed = False  # it ended because the engine broke the contract
        self._ended = self._loop.create_future()
        self._task = self._loop.create_task(self._run(), name="cassist router link")

    async def watch(self, reader: Reader) -> Part | Refusal:
        """Follow all lists, from where ``reader`` stands. Return the first part.

        The rest comes to ``part()``, perhaps before this returns.
        """
        self._unwanted = False
        self._watch, self._asked = None, True  # what still comes belongs to the old watch
        self._reader = reader
        try:
            found = await self._ask("watch", reader.place)
        except asyncio.CancelledError:
            self._unwanted = True
            if self._watch is not None and not self._watch.accepted:
                self._close_watch()
            raise
        if isinstance(found, Refusal):
            return found
        watch = self._watch
        if self._over or watch is None:
            return _LOST
        watch.accepted = True
        if watch.ended is not None:
            self._watch = None
            return Refusal(watch.ended)
        return found

    async def send(self, action: Action, wanted: Callable[[], bool] | None = None) -> Done | Refusal:
        """Send it for the first time, if it is still wanted when a place is free."""
        return await self._act(action, {}, wanted=wanted)

    async def settle(self, action: Action, wanted: Callable[[], bool] | None = None) -> Done | Refusal:
        """Find out what became of an action whose answer was lost.

        Soon after the person's wish it is sent again, which does it at most once.
        Later, or once it is not ``wanted`` any more, this only asks, so that no
        music starts out of nowhere or after a Stop. The result is
        that of the first time, ``not_received`` if it was not done, ``lost`` if
        there was no answer once more, ``superseded`` if this must only ask now, or
        ``outcome_unknown`` if nobody can know.
        """
        age = _clock() - action.begun
        if action.way != self.way or action.instance != self.instance or not 0 <= age < ASK_SECONDS:
            return _UNKNOWN
        left = REPEAT_SECONDS - age
        if left > 0 and (wanted is None or wanted()):
            found = await self._act(action, {}, left, wanted)
        else:
            found = await self._act(action, {"ask": True})
        # These are about this second try, and say nothing about the first.
        return _LOST if isinstance(found, Refusal) and found.code in _NOT_NOW else found

    async def _act(
        self, action: Action, more: dict, seconds: float = REQUEST_SECONDS, wanted: Callable[[], bool] | None = None,
    ) -> Done | Refusal:
        body = {**action.body, "requestId": action.id, "engineInstance": action.instance, **more}
        changes = action.body.get("changes")
        seconds, results = min(seconds, REQUEST_SECONDS), None if changes is None else len(changes)
        if action.stops or more:  # a stop waits for nobody, and a question changes nothing
            return await self._ask(action.operation, body, urgent=action.stops, results=results, seconds=seconds)
        return await self._ask(action.operation, body, results=results, seconds=seconds, wanted=wanted, line=self._line)

    async def browse(self, id: str | None = None, cursor: str | None = None) -> Page | Refusal:
        """Fetch one page of a folder; without ``id`` that is the root."""
        body = {name: value for name, value in (("id", id), ("cursor", cursor)) if value is not None}
        return await self._ask("browse", body, folder=id)

    async def close(self) -> None:
        """Close for good; ``lost`` is not called."""
        writer = self._messages.writer
        try:
            if not self._over:
                self._finish()
                try:
                    writer.write(self._messages.goodbye())
                    writer.close()
                except (OSError, ProtocolError):
                    writer.transport.abort()
            # The engine accepts one connection for each client, so let it see the end.
            await asyncio.wait({self._task}, timeout=_CLOSE_SECONDS)
        finally:
            writer.transport.abort()

    # Requests

    async def _ask(
        self, operation: str, body: dict, *, urgent: bool = False, results: int | None = None,
        folder: str | None = None, seconds: float = REQUEST_SECONDS, wanted: Callable[[], bool] | None = None,
        line: asyncio.Lock | None = None,
    ):
        """Wait for a place, send once and return the checked answer."""
        due = self._loop.time() + seconds
        if line is not None:
            try:
                async with asyncio.timeout_at(due):
                    await line.acquire()
            except TimeoutError:
                return _LOST if self._over else Refusal("rate_limited")
        try:
            if not await self._room(urgent, due, browse=operation == "browse"):
                return _LOST if self._over else Refusal("rate_limited")
            # No await from here until it is sent.
            if wanted is not None and not wanted():
                return SUPERSEDED
            number, left = self._next, due - self._loop.time()
            text = self._request(number, operation, body, left)
            if len(text.encode("utf-8")) > router_wire.REQUEST_LIMIT:
                return Refusal("too_large")  # ours: too many rooms at once
            if number >= 2**32 or not self._send(text):
                return Refusal("not_sent")  # ours
            if self._watch is not None and operation != "watch":
                self._watch.unconfirmed = 0  # the request said how far we have read
            self._next += 1
            if operation == "browse":
                self._messages.pace.browsed()
            request = self._requests[number] = _Request(
                operation, self._loop.create_future(), self._loop.call_at(due, self._expire, number), results, folder)
        finally:
            if line is not None:
                line.release()
        # A caller that is cancelled must not take the answer away from the connection.
        return await asyncio.shield(request.done)

    def _request(self, number: int, operation: str, body: dict, seconds: float) -> str:
        message = {
            "type": "request", "id": number, "op": f"router.{operation}",
            "timeoutMs": min(max(1, round(seconds * 1000)), REQUEST_SECONDS * 1000), "body": body,
        }
        if self._watch is not None and self._watch.unconfirmed and operation != "watch":
            message["seen"] = self._watch.sequence
        return router_wire._text(message)

    async def _room(self, urgent: bool, due: float, *, browse: bool) -> bool:
        """Wait until the engine would take one more; False if that is too late.

        It takes fewer requests for folders in a second than others.
        """
        pace = self._messages.pace
        places = stream.MAX_IN_FLIGHT if urgent else _PLACES
        messages = stream.MAX_MESSAGES if urgent else stream.PACE_MESSAGES
        while not self._over:
            free, delay = len(self._requests) < places, pace.browse_delay() if browse else pace.delay(messages)
            if free and delay <= 0:
                return True
            left = due - self._loop.time()
            if left <= 0:
                return False
            waits = [self._ended] if free else [self._ended, *(one.done for one in self._requests.values())]
            await asyncio.wait(waits, timeout=min(left, delay) if free else left, return_when=asyncio.FIRST_COMPLETED)
        return False

    def _send(self, text: str) -> bool:
        writer = self._messages.writer
        if self._over or writer.transport.is_closing():
            return False
        try:
            packet = self._messages.packet(text)
        except ProtocolError:
            return False
        writer.write(packet)
        self._messages.pace.sent()
        return True

    def _take(self, number: int) -> _Request:
        request = self._requests.pop(number)
        request.timer.cancel()
        return request

    def _expire(self, number: int) -> None:
        if self._requests[number].operation == "watch":
            # Its late answer would start a watch that nobody knows of.
            self._lose()
        else:
            self._take(number).done.set_result(_LOST)

    # Incoming

    async def _run(self) -> None:
        try:
            while True:
                raw = await self._messages.receive(router_wire.ANSWER_LIMIT)
                if not self._over:
                    self._handle(router_wire.message(raw))
                    # Read no more while the engine does not take our messages.
                    await self._messages.writer.drain()
        except (ProtocolError, client.ProtocolFailure):
            self.malformed = True
        except (OSError, TimeoutError):
            pass
        except Exception as error:  # noqa: BLE001 - its text could hold a title
            _LOGGER.error("The player connection stopped: %s", type(error).__name__)
        finally:
            self._lose()

    def _handle(self, message: router_wire.Answer | router_wire.News | router_wire.End) -> None:
        if isinstance(message, router_wire.Answer):
            self._answer(message)
            return
        watch = self._watch
        if watch is None:
            # The rest of a watch that was closed, or that a new one replaces.
            self._unasked.take()
            if not self._asked:
                raise client.ProtocolFailure
        elif isinstance(message, router_wire.End):
            self._end_watch(watch, message.code)
        else:
            self._news(watch, message)

    def _news(self, watch: _Watch, message: router_wire.News) -> None:
        if not watch.more:
            self._unasked.take()
        try:
            part = watch.reader.take(message.body, self._loop.time())
        except Again:
            self._close_watch()
            self._end_watch(watch, "resync_required")
            return
        watch.sequence, watch.more = message.sequence, part.more
        watch.parts = watch.parts + 1 if part.more else 0
        if watch.parts > MAX_PARTS:
            raise client.ProtocolFailure
        watch.unconfirmed += 1
        self._events.part(part)
        self._confirm(watch)

    def _end_watch(self, watch: _Watch, code: str) -> None:
        if watch.accepted:
            self._watch = None
            self._events.watch_ended(code)
        else:  # watch() has not returned yet, and reports it.
            self._watch, watch.ended = watch, code

    def _confirm(self, watch: _Watch) -> None:
        """Say how far we have read: at once after a few messages, otherwise a little later.

        Each confirmation costs a packet and wakes both sides, and one is enough for many.
        """
        if watch.unconfirmed >= CONFIRM_MESSAGES:
            self._confirm_now(watch)
        elif watch.unconfirmed == 1:
            self._loop.call_later(CONFIRM_SECONDS, self._confirm_now, watch)

    def _confirm_now(self, watch: _Watch) -> None:
        if watch.unconfirmed and watch is self._watch and self._send(
            router_wire._text({"type": "watchAck", "sequence": watch.sequence}),
        ):
            watch.unconfirmed = 0

    def _answer(self, message: router_wire.Answer) -> None:
        request = self._requests.get(message.id)
        if request is None:
            # A late answer is ignored; an answer to nothing is a fault.
            self._unasked.take()
            if not self._first <= message.id < self._next:
                raise client.ProtocolFailure
            return
        # Check first: if it is malformed, the request is still open, and gets its outcome at the end.
        outcome = message.refusal
        if outcome is None:
            match request.operation:
                case "watch":
                    outcome = self._started(message.body)
                case "browse":
                    outcome = router_wire.page(message.body, request.folder)
                case "apply":
                    outcome = router_wire.applied(message.body, request.results)
                case _:
                    outcome = router_wire.done(message.body)
        self._take(message.id).done.set_result(outcome)

    def _started(self, body: object) -> Part | Refusal:
        """The numbers begin again with this answer."""
        try:
            part = self._reader.begin(body, self._loop.time())
        except Again:
            self._reader.forget()
            return Refusal("resync_required")
        router_wire._need(body["engineInstance"] == self.instance)
        watch = self._watch = _Watch(self._reader, more=part.more)
        if self._unwanted:
            self._close_watch()
        else:
            self._confirm(watch)
        return part

    def _close_watch(self) -> None:
        if self._watch is not None:
            self._watch = None
            self._send(router_wire._text({"type": "watchClose"}))

    # The end

    def _finish(self) -> None:
        self._over = True
        self._ended.set_result(None)
        self._watch = None
        for number in list(self._requests):
            self._take(number).done.set_result(_LOST)

    def _lose(self) -> None:
        self._messages.writer.transport.abort()
        if not self._over:
            self._finish()
            self._events.lost()
