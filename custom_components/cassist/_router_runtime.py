"""All rooms of one paired engine: what they show, and what is done there.

The way to the engine is that of ``runtime.Connection``. Nothing here polls. An
action goes out once; if its answer is lost, ``RouterLink.settle`` finds out what
became of it, and only then somebody hears that nobody knows.
"""

from __future__ import annotations

import asyncio
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from typing import Any

from . import client
from ._player_types import Item, Page, RequestFailed
from ._router import Change, Router
from ._router_link import REPEAT_SECONDS, SUPERSEDED, Action, RouterLink
from ._router_reader import Reader
from ._router_wire import Done, Part, Refusal
from .const import REQUEST_SECONDS
from .runtime import Access, Connection, _Events

PART_SECONDS = 10  # at most between two parts of the lists
AGAIN_SECONDS = 5  # the contract: a new watch not more often than this
# After a gap in the messages, the old state may be wrong. A new watch asks for all of it at once.
CHECK_SECONDS = 5  # without all of the answer by then, the rooms are not connected
SAY_SECONDS = 1  # mostly it is here before anybody could read that we are checking
UNSURE_SECONDS = 30  # between two questions about a lost answer
SETTLE_SECONDS = 1
BROWSE_SECONDS = 20
BROWSE_PAGES = 64
BROWSERS = 5  # one that reads and four that wait
# A slider can ask for a new volume many times a second. The last value always counts.
VOLUME_SECONDS = 0.25
# Until the lists show it, a step up or down counts from the value that was asked for.
VOLUME_SHOWN_SECONDS = 2
_LOST = "lost"
# After these, nobody knows whether it was done. So ask.
_OPEN = frozenset({_LOST, "unavailable", "deadline_exceeded", SUPERSEDED.code})


@dataclass(slots=True, eq=False)
class _Run:
    """An action that is on its way."""

    places: frozenset[str] | None  # the outputs that it concerns; None if nobody knows
    silences: bool = False  # somebody wants it quiet there
    asks_only: bool = False  # something newer was asked for: never send this again
    dropped: bool = False  # somebody wanted silence there: do not send it at all


@dataclass(slots=True)
class _Level:
    """The volume that was asked for last in one room."""

    id: str
    places: frozenset[str]
    percent: int
    run: _Run
    task: asyncio.Task[Done | Refusal] | None = None
    waits: bool = True  # not sent yet, so a newer value can take its place
    over: float = float("-inf")  # when the answer came


class RouterRuntime(Connection):
    """The rooms of one engine, for their entities and repairs."""

    def __init__(self, *arguments: Any) -> None:
        super().__init__(*arguments)
        self.router = Router()
        self.reader = Reader()  # it outlives a connection, so that only what is new comes again
        self._unsure: list[Action] = []
        self._levels: dict[str, _Level] = {}
        self._open_levels: list[_Level] = []  # not answered yet, in the order of the wishes
        self._resynced = float("-inf")
        self.checking = False  # for a moment, nobody knows whether what is shown is still true
        self._browsing = asyncio.Lock()
        self._browsers = 0
        self._rooms: dict[str, list[Callable[[], None]]] = {}
        self._told: tuple[object, ...] = ()
        self._runs: list[_Run] = []
        self._shared: dict[object, tuple[set[str], asyncio.Task[Done | Refusal]]] = {}
        self._turn = asyncio.Event()  # the state of the connection has changed

    @property
    def view_only(self) -> bool:
        """This pairing may look and not touch."""
        return self.reader.right == "view"

    @property
    def unsure(self) -> bool:
        """Nobody knows yet whether the last action was done."""
        return bool(self._unsure)

    def subscribe_room(self, id: str, changed: Callable[[], None]) -> Callable[[], None]:
        """Call ``changed`` when this room or group may look different."""
        here = self._rooms.setdefault(id, [])
        here.append(changed)
        return lambda: here.remove(changed)

    def _notify(self) -> None:
        touched, way = self.router.taken(), (self.access, self.instance, self.reader.right, self.checking)
        if way != self._told:  # the connection concerns all of them
            self._told, touched = way, set(self._rooms)
        if not self._stopped:
            for id in touched & self._rooms.keys():
                self._tell(self._rooms[id])
        super()._notify()

    # What is done

    async def do(self, changes: Iterable[Change]) -> Done | Refusal:
        """Do all of this or none. A cancelled script does not lose the outcome."""
        changes = list(changes)
        if not changes:
            return Done(False)
        link = self._live_link()
        if link is None:
            return Refusal("not_sent")
        run = _Run(self.router.places(changes), all(change.silences for change in changes))
        self._goes_before(run)
        self._runs.append(run)
        task = self._spawn(self._settled_action(Action.of(changes, link), link, run), "action")
        task.add_done_callback(lambda _task: self._runs.remove(run))
        return await self._shielded(task)

    def _goes_before(self, run: _Run) -> None:
        """What somebody wants now comes before what is still open from earlier.

        An older action is never sent again after this one, whatever becomes of it. If this
        one wants silence, an older one for the same place that still waits is not sent.
        An older wish for silence is only given up for new sound in the same place.
        """
        for older in self._runs:
            here = older.places is None or run.places is None or not older.places.isdisjoint(run.places)
            if older.silences:
                older.asks_only |= here and not run.silences
            else:
                older.asks_only = True
                older.dropped |= here and run.silences

    async def do_once(self, key: object, room: str, changes: Iterable[Change]) -> Done | Refusal:
        """Do it once for a call that reaches several rooms with the same player.

        "Next" for a whole area would otherwise skip as many tracks as rooms are joined.
        Those calls all begin before the first one ends. The same room again, or a call
        after the end, is a wish of its own.
        """
        rooms, task = self._shared.get(key, (set(), None))
        if task is None or task.done() or room in rooms:
            rooms, task = set(), self._spawn(self.do(changes), "action for joined rooms")
            shared = self._shared[key] = rooms, task
            task.add_done_callback(
                lambda _task: self._shared.pop(key) if self._shared.get(key) is shared else None)
        rooms.add(room)
        return await self._shielded(task)

    async def set_volume(self, id: str, percent: int) -> Done | Refusal:
        """Set the volume of a room or a group, or a newer one that comes while this one waits."""
        if self._live_link() is None:
            return Refusal("not_sent")
        # A room can also get its volume from a group. What was asked for last must also be done last.
        places = self.router.members(id)
        earlier = [level for level in self._open_levels if not level.places.isdisjoint(places)]
        if earlier and earlier[-1].id == id and earlier[-1].waits:
            level = earlier[-1]
            level.percent = percent
        else:
            for level in earlier:
                level.run.asks_only = True
            before, level = self._levels.get(id), _Level(id, places, percent, _Run(places))
            self._levels[id] = level
            self._open_levels.append(level)
            level.task = self._spawn(self._send_level(level, before, earlier), "volume")
        return await self._shielded(level.task)

    def volume(self, id: str) -> int | None:
        """The volume that a step up or down starts from."""
        level = self._levels.get(id)
        if level is not None and (
            level.waits or not level.task.done() or self._around.now() < level.over + VOLUME_SHOWN_SECONDS
        ):
            return level.percent
        shown = self.router.lists.outputs.get(id) or self.router.lists.groups.get(id)
        return None if shown is None else shown.volume

    async def browse_folder(self, id: str | None) -> tuple[Page, tuple[Item, ...]]:
        """Fetch all pages of a folder, or raise ``RequestFailed``.

        One folder at a time, so that buttons always find a place. A caller who
        leaves ends the reading with the page that is on its way.
        """
        if self._browsers >= BROWSERS:
            raise RequestFailed("rate_limited")
        self._browsers += 1
        begin = self._around.now()
        try:
            async with self._browsing:
                return await self._read_folder(id, begin)
        finally:
            self._browsers -= 1

    async def _read_folder(self, id: str | None, begin: float) -> tuple[Page, tuple[Item, ...]]:
        link = self._live_link()
        first: Page | None = None
        items: list[Item] = []
        cursor: str | None = None
        for _ in range(BROWSE_PAGES):
            page = await self._read_page(link, id if first is None else first.id, cursor, begin)
            first = first or page
            items.extend(page.items)
            if (cursor := page.next_cursor) is None:
                break
        # Beyond the last page that was fetched, the list is cut. An entry can move while pages are read.
        found = {item.id: item for item in items}
        return Page(first.id, first.title, (), None, first.truncated or cursor is not None), tuple(found.values())

    async def _read_page(self, link: RouterLink | None, id: str | None, cursor: str | None, begin: float) -> Page:
        """Ask once, and once more if the engine only asks for a pause."""
        for again in (False, True):
            if link is None or link is not self._live_link():
                raise RequestFailed(_LOST)
            left = begin + BROWSE_SECONDS - REQUEST_SECONDS - self._around.now()
            if left < 0:
                raise RequestFailed("deadline_exceeded")
            page = await link.browse(id, cursor)
            if not isinstance(page, Refusal):
                return page
            if again or page.code != "rate_limited" or page.retry_after is None or page.retry_after > left:
                break
            pause = asyncio.Event()
            self._set_timer("browse", page.retry_after, pause.set)
            await pause.wait()
        raise RequestFailed(page.code, page.retry_after)

    # Outcomes

    def _live_link(self) -> RouterLink | None:
        return self._link if self.access is Access.LIVE and not self._stopped else None

    @staticmethod
    async def _shielded(task: asyncio.Task[Done | Refusal]) -> Done | Refusal:
        try:
            return await asyncio.shield(task)
        except asyncio.CancelledError:
            if task.cancelled():  # unloaded meanwhile
                return Refusal("outcome_unknown")
            raise

    async def _settled_action(self, action: Action, link: RouterLink, run: _Run | None = None) -> Done | Refusal:
        """Send it; if the answer is lost, find out for as long as a person waits."""
        found = await link.send(action, None if run is None else lambda: not run.dropped)
        if found is SUPERSEDED:
            return Refusal("cancelled")
        try:
            async with asyncio.timeout(REPEAT_SECONDS):
                if isinstance(found, Refusal) and found.code in _OPEN and found.retry_after:
                    await asyncio.sleep(found.retry_after)  # the engine said when
                while isinstance(found, Refusal) and found.code in _OPEN:
                    while (now := self._live_link()) is None:
                        self._turn.clear()
                        await self._turn.wait()
                    found = await now.settle(action, None if run is None else lambda: not run.asks_only)
                    if isinstance(found, Refusal) and found.code == _LOST and now is self._live_link():
                        await asyncio.sleep(SETTLE_SECONDS)
        except TimeoutError:
            # Say so now. Later this only asks, and the lists show the truth anyway.
            self._unsure.append(action)
            self._ask_later()
            self._notify()
            return Refusal("outcome_unknown")
        return found

    def _ask_later(self) -> None:
        self._set_timer("unsure", UNSURE_SECONDS, self._ask_now)

    def _ask_now(self) -> None:
        if self._unsure and self._live_link() is not None:
            self._spawn(self._ask(), "ask")

    async def _ask(self) -> None:
        for action in tuple(self._unsure):
            if (link := self._live_link()) is None:
                return  # the next live watch asks again
            found = await link.settle(action, lambda: False)
            if (not isinstance(found, Refusal) or found.code != _LOST) and action in self._unsure:
                self._unsure.remove(action)
        if self._unsure:
            self._ask_later()
        self._notify()

    async def _send_level(self, level: _Level, before: _Level | None, earlier: list[_Level]) -> Done | Refusal:
        """One at a time for each room, and not more often than somebody can hear."""
        id = level.id
        try:
            if tasks := [one.task for one in earlier if not one.task.done()]:
                await asyncio.wait(tasks)
            if before is not None and (left := before.over + VOLUME_SECONDS - self._around.now()) > 0:
                pause = asyncio.Event()
                self._set_timer(f"volume {id}", left, pause.set)
                await pause.wait()
            link = self._live_link()
            level.waits = False
            if link is None:
                return Refusal("not_sent")
            found = await self._settled_action(
                Action("output", {"id": id, "percent": level.percent}, link.instance, link.way), link, level.run)
            if isinstance(found, Refusal) and self._levels.get(id) is level:
                del self._levels[id]  # so that a step counts from what is shown
            return found
        finally:
            level.waits = False
            level.over = self._around.now()
            self._open_levels.remove(level)

    # The watch

    async def _follow(self, link: RouterLink, events: _Events) -> None:
        """Begin a watch, and wait until all lists are complete."""
        if self.access is not Access.LIVE:
            await self._follow_all(link, events)
            return
        # After a gap. Meanwhile the rooms show what they showed, so this must not take long.
        try:
            async with asyncio.timeout(CHECK_SECONDS):
                await self._follow_all(link, events)
        except TimeoutError:
            self._drop_link()
            raise RequestFailed(_LOST) from None

    async def _follow_all(self, link: RouterLink, events: _Events) -> None:
        events.early, events.more = [], False
        part = await link.watch(self.reader)
        if link.malformed:
            raise client.ProtocolFailure  # only an update helps then
        if isinstance(part, Refusal):
            # Without the right to look, this pairing is of no use.
            raise RequestFailed("not_found" if part.code == "forbidden" else part.code, part.retry_after)
        early, events.early = events.early, None
        for one in (part, *early):
            self._take(one)
            events.more = one.more
        while True:
            # Look here each time: the end can come right behind the last part.
            if events.dead:
                raise client.ProtocolFailure if link.malformed else RequestFailed(_LOST)
            if events.ended is not None:
                raise RequestFailed(events.ended, AGAIN_SECONDS if events.ended == "resync_required" else None)
            if not events.more:
                return
            self._turn.clear()
            try:
                async with asyncio.timeout(PART_SECONDS):
                    await self._turn.wait()
            except TimeoutError:
                self._drop_link()
                raise RequestFailed(_LOST) from None

    def _take(self, part: Part | None) -> None:
        if part is not None:
            if part.anew:
                self.router.begin()
            self.router.take(part.changed, part.removed, more=part.more)

    def _on_part(self, events: _Events, part: Part) -> None:
        if events is not self._events or self._stopped:
            return
        if events.early is not None:
            events.early.append(part)
            return
        self._take(part)
        events.more = part.more
        self._turn.set()
        if not self._trying and self.access is Access.LIVE:
            self._notify()

    def _on_watch_ended(self, events: _Events, code: str) -> None:
        now = self._around.now()
        if (
            code == "resync_required" and events is self._events and not self._stopped and not self._trying
            and self.access is Access.LIVE and now - self._resynced >= AGAIN_SECONDS
        ):
            # The rooms stay as they were until the new lists are complete, so that no automation
            # takes a gap for the end of the music.
            self._resynced = now
            self._set_timer("checking", SAY_SECONDS, self._say_checking)
            self._start_attempt()
            return
        if code == "resync_required" and events is self._events and not self._stopped and not self._trying:
            if self.access is Access.LIVE:
                self._failed(RequestFailed(code, AGAIN_SECONDS), False)
        else:
            super()._on_watch_ended(events, code)
        self._turn.set()

    def _on_lost(self, events: _Events) -> None:
        super()._on_lost(events)
        self._turn.set()

    def _say_checking(self) -> None:
        self.checking = True
        self._notify()

    def _checked(self) -> None:
        self._cancel("checking")
        self.checking = False

    def _went_live(self) -> None:
        self._checked()
        self._turn.set()
        self._ask_now()

    def _forget_state(self) -> None:
        super()._forget_state()
        self._checked()
        self._levels = {id: level for id, level in self._levels.items() if level.waits}

    def _state(self) -> tuple[object, ...]:
        return self.router.version, self.unsure, self.reader.right, self.checking
