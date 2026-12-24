"""The way to one engine: attempts, delays, repairs and the end.

Nothing here polls. Each timer runs once. The rules are those of
api/app-wire/local-player.md. What the engine shows, and what people do with
it, is in _router_runtime.py.
"""

from __future__ import annotations

import asyncio
import logging
import random
import time
from collections.abc import Awaitable, Callable, Coroutine, Iterable
from dataclasses import dataclass
from enum import StrEnum, auto
from typing import TYPE_CHECKING, Any, Literal, Protocol

from homeassistant.config_entries import SOURCE_REAUTH, SOURCE_RECONFIGURE
from homeassistant.const import EVENT_HOMEASSISTANT_STOP, Platform
from homeassistant.exceptions import ConfigEntryAuthFailed, ConfigEntryError
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er

from . import client, finish, issues
from ._entry import ENTRY_SUCCESS
from ._local_transport import DatesOnly, IdentityMismatch
from ._player_types import NotNegotiated, RequestFailed
from ._router_link import open_router
from ._words import drop_unproven_link, engine_device, note_check
from .const import (
    CONF_PAIRING,
    DOMAIN,
    LIVE_SECONDS,
    RECONNECT_SECONDS,
    UPDATE_RETRY_SECONDS,
    WATCH_RETRY_CODES,
    WINDOW_SECONDS,
)
from .storage import PairingFile, StorageFailed

if TYPE_CHECKING:
    from homeassistant.config_entries import ConfigEntry
    from homeassistant.core import Event, HomeAssistant

    from .storage import StoredPairing

_LOGGER = logging.getLogger(__name__)

PLATFORMS = (Platform.BINARY_SENSOR, Platform.BUTTON, Platform.MEDIA_PLAYER, Platform.SENSOR)
IDLE_SECONDS = 60  # the engine closes a connection without a watch after this
STOP_SECONDS = 10  # at most, before a removal or a failed setup goes on
DAY = 86400
_UNSURE = -1
SILENT_SAVE_SECONDS = 3600  # shorter outages are not written to disk

type Attempt = Literal["ok", "not_confirmed", "no_answer"]


class Access(StrEnum):
    """Whether Home Assistant can use the player, and why not."""

    CONNECTING = auto()
    LIVE = auto()
    WAITING = auto()
    REMOVED = auto()
    NOT_CONFIRMED = auto()
    UPDATE_NEEDED = auto()
    NO_ANSWER = auto()  # never live with this pairing: nothing tries again


class Timer(Protocol):
    """What call_later returns."""

    def cancel(self) -> None:
        """Forget the call."""


@dataclass(frozen=True, slots=True)
class Surroundings:
    """Time, chance and network, so that tests need none of them."""

    now: Callable[[], float]
    call_later: Callable[[float, Callable[[], None]], Timer]
    wall: Callable[[], float] = time.time
    chance: Callable[[], float] = random.random
    open_link: Callable[..., Awaitable[Any]] = open_router


class _Events:
    """The callbacks of one link; those of an older link are ignored."""

    def __init__(self, runtime: Any) -> None:
        self._runtime = runtime
        self.ended: str | None = None
        self.dead = False
        self.more = False
        self.early: list[Any] | None = None  # parts that came before the first one was taken

    def part(self, part: Any) -> None:
        self._runtime._on_part(self, part)

    def watch_ended(self, code: str) -> None:
        self._runtime._on_watch_ended(self, code)

    def lost(self) -> None:
        self._runtime._on_lost(self)


class Connection:
    """The way to one paired engine: pairing, attempts, repairs and the end.

    What is followed there, and what is done with it, belongs to a subclass.
    """

    def __init__(
        self, hass: HomeAssistant, entry: ConfigEntry, pairings: PairingFile,
        stored: StoredPairing, around: Surroundings | None = None,
    ) -> None:
        self.access = Access.CONNECTING
        self.instance: str | None = None
        self._hass = hass
        self._entry = entry
        self._handle: str = entry.data[CONF_PAIRING]
        self._pairings = pairings
        self._credentials = stored.credentials
        self._watched = stored.watched
        # Wall time, because an outage goes on while Home Assistant restarts.
        self._silent_since = stored.silent_since
        self._silent_saved = stored.silent_since  # what the file says; _UNSURE after a failure
        self._silent_wanted = stored.silent_since  # what it should say
        self._silent_writer: asyncio.Task[None] | None = None
        self._around = around or Surroundings(hass.loop.time, hass.loop.call_later)
        self._subscribers: list[Callable[[], None]] = []
        self._shown: tuple[object, ...] | None = None
        self._tasks: set[asyncio.Task[Any]] = set()
        self._timers: dict[str, Timer] = {}
        self.device: str | None = None  # the ID of the device of this engine
        self._link: Any = None
        self._events: _Events | None = None
        self._closing: asyncio.Task[None] | None = None
        self._attempt: asyncio.Task[Attempt] | None = None
        self._trying = False
        self._failures = 0
        self._misread = False  # a malformed message came, and no live minute since
        self._windows: set[str] = set()  # they keep Core from asking for a code
        self._cleaned = False
        self._stopped = False
        self._stopping: asyncio.Task[None] | None = None
        # From the beginning, because the platforms can take a while to load.
        self._remove_stop_listener: Callable[[], None] | None = hass.bus.async_listen_once(
            EVENT_HOMEASSISTANT_STOP, self._on_home_assistant_stop,
        )

    # For a subclass

    async def _follow(self, link: Any, events: _Events) -> Any:
        """Register a watch and return what it shows first; raise if that fails."""
        raise NotImplementedError

    def _take(self, state: Any) -> None:
        """Keep what the watch shows."""
        raise NotImplementedError

    def _state(self) -> tuple[object, ...]:
        """What the entities show, to tell whether something is new."""
        raise NotImplementedError

    def _again(self) -> bool:
        """Whether the watch began too early, so that another one is needed."""
        return False

    def _went_live(self) -> None:
        """After the first state of a watch."""

    # For everybody

    def subscribe(self, changed: Callable[[], None]) -> Callable[[], None]:
        """Call `changed` on the event loop whenever something may differ."""
        self._subscribers.append(changed)
        return lambda: self._subscribers.remove(changed)

    async def try_again(self) -> Attempt:
        """Try once, because a person asked for it in the repair."""
        if not self._trying:
            if self.access is not Access.NOT_CONFIRMED or self._stopped:
                return "ok"
            self.access = Access.CONNECTING
            self._start_attempt(repair=True)
            self._notify()
        attempt = self._attempt
        try:
            return await asyncio.shield(attempt)
        except asyncio.CancelledError:
            if attempt.cancelled():  # unloaded meanwhile
                return "no_answer"
            raise

    def start(self) -> None:
        """Make the one attempt that each setup permits."""
        if self._stopped or self._hass.is_stopping:
            return
        self._start_attempt()

    async def _on_home_assistant_stop(self, _event: Event) -> None:
        # Core does not unload entries when it stops.
        self._remove_stop_listener = None
        await self.stop()

    async def stop(self) -> None:
        """Leave no task, timer or connection behind.

        An unload and the end of Home Assistant can meet here. Both wait for
        the same work, which goes on if one of them gives up.
        """
        if self._stopping is None:
            self._stopping = self._hass.async_create_task(self._stop(), "cassist stop", eager_start=True)
        await asyncio.shield(self._stopping)

    async def _stop(self) -> None:
        self._stopped = True
        if self._remove_stop_listener is not None:
            self._remove_stop_listener()
            self._remove_stop_listener = None
        for name in tuple(self._timers):
            self._cancel(name)
        if self._attempt is not None:
            self._attempt.cancel()
        self._drop_link()
        if self._closing is not None:
            await asyncio.wait([self._closing])
        while tasks := [task for task in self._tasks if not task.done()]:
            for task in tasks:
                task.cancel()
            await asyncio.wait(tasks)
        self._drop_link()
        if self._closing is not None:
            await asyncio.wait([self._closing])

    def remove_issues(self) -> None:
        """The repairs speak of a loaded entry; a reload raises them again."""
        for kind in (
            issues.NOT_CONFIRMED, issues.UPDATE_NEEDED, issues.NO_CONNECTION,
        ):
            issues.set_entry_issue(self._hass, self._entry, kind, False)

    def _start_attempt(self, *, repair: bool = False) -> None:
        self._attempt = self._spawn(self._try(repair), "connection attempt")

    async def _try(self, repair: bool) -> Attempt:
        self._trying = True
        try:
            while True:
                try:
                    await self._connect()
                except Exception as error:  # noqa: BLE001
                    return self._failed(error, repair)
                if not self._again():
                    return "ok"
        finally:
            self._trying = False

    async def _connect(self) -> None:
        """Open a connection if there is none, then register one watch."""
        if self._link is None:
            if self._closing is not None:
                # One controller has one connection.
                await asyncio.wait([self._closing])
            events = self._events = _Events(self)
            self._link = await self._around.open_link(self._credentials, events)
            self.instance = self._link.instance
            self._set_issue(issues.NOT_CONFIRMED, False)
            self._note_check(True)
        link, events = self._link, self._events
        events.ended = None
        if events.dead:
            raise RequestFailed("lost")
        self._live(await self._follow(link, events))

    def _failed(self, error: Exception, repair: bool) -> Attempt:
        """Decide between waiting and stopping for good."""
        match error:
            case IdentityMismatch():
                self._note_check(None if isinstance(error, DatesOnly) else False)
                self._end(Access.NOT_CONFIRMED)
                return "not_confirmed"
            case client.ReauthenticationRequired():
                self._note_check(True)  # the refusal comes after the check of the pin
                self._end(Access.REMOVED)  # it ended or was removed; nobody says which
            case client.ProtocolFailure() if self._link is not None:
                self._cannot_read(live=False)
            case NotNegotiated() | client.ProtocolFailure():
                self._needs_update()
            case RequestFailed(code="not_found"):
                self._end(Access.REMOVED)
            case RequestFailed(code=code) if code not in WATCH_RETRY_CODES:
                self._end(Access.UPDATE_NEEDED)
            case RequestFailed():
                if error.code == "lost":
                    self._drop_link()
                self._wait(error.retry_after)
            case _:
                if not isinstance(error, client.Unavailable):
                    # Only the type: a text could hold something private.
                    _LOGGER.error("Unexpected %s while connecting to the player", type(error).__name__)
                retry_after = getattr(error, "retry_after", None)
                self._drop_link()
                if repair and (retry_after is None or not self._watched):
                    # The repair stays, and only a person may try again.
                    self._end(Access.NOT_CONFIRMED)
                    return "no_answer"
                if retry_after is not None:
                    # A refusal for now comes after the check of the pin, so
                    # the player has proven itself.
                    self._set_issue(issues.NOT_CONFIRMED, False)
                    self._note_check(True)
                self._wait(retry_after)
        return "ok"

    def _note_check(self, ours: bool | None) -> None:
        """Lead people to this address only while the engine with our key answers there."""
        address = f"https://{self._credentials._origin.authority}"
        note_check(self._hass, self._entry, self._entry.unique_id, address, ours)
        if ours and (device := engine_device(self._hass, self._entry)) is not None:
            dr.async_get(self._hass).async_update_device(device.id, configuration_url=address)

    def _live(self, state: Any) -> None:
        if self.access is not Access.LIVE:
            _LOGGER.info("Connected to %s", self._entry.title)
        self.access = Access.LIVE
        self._take(state)
        self._set_timer("live", LIVE_SECONDS, self._lived)
        self._went_live()
        if not self._watched:
            self._watched = True
            self._spawn(self._set_flags(watched=True), "save flag")
        self._silent_since = None
        self._set_issue(issues.NO_CONNECTION, False)
        self._save_silence(None)
        self._drop_stale_reauth()
        self._notify()

    def _lived(self) -> None:
        self._failures = 0
        self._misread = False
        self._set_issue(issues.UPDATE_NEEDED, False)
        if not self._cleaned:
            # By now Core has saved the entry, so an old token can go.
            self._cleaned = True
            self._spawn(self._clean_up(), "clean up")

    def _wait(self, retry_after: float | None) -> None:
        """Drop the state and plan the next attempt, if one is allowed."""
        if self.access is Access.LIVE:
            _LOGGER.info("Lost the connection to %s", self._entry.title)
        self._forget_state()
        self.access = Access.WAITING
        if self._watched:
            step = RECONNECT_SECONDS[min(self._failures, len(RECONNECT_SECONDS) - 1)]
            self._failures += 1
            delay = max(step, retry_after or 0) * (1 + self._around.chance() * 0.5)
            if delay >= IDLE_SECONDS:
                self._drop_link()
            self._set_timer("retry", delay, self._start_attempt)
            self._check_silence()
        else:
            # The contract forbids another attempt; a reload makes one.
            self._drop_link()
            self.access = Access.NO_ANSWER
        self._notify()

    def _cannot_read(self, *, live: bool) -> None:
        """The player sent something that this version does not know.

        It may be newer. One such message on a working connection, for example
        about one folder, only costs a normal reconnection. If it happens again
        before a live minute, or already at the start, only an update can help.
        A rare attempt finds a player that has been updated.
        """
        again, self._misread = self._misread, True
        if live and not again:
            self._wait(None)
            self._set_issue(issues.UPDATE_NEEDED, True)
            return
        self._needs_update()

    def _needs_update(self) -> None:
        """Try only rarely, but do: the repair promises that it goes on by itself."""
        self._end(Access.UPDATE_NEEDED)
        if self._watched:
            delay = UPDATE_RETRY_SECONDS * (1 + self._around.chance() * 0.5)
            self._set_timer("retry", delay, self._start_attempt)

    def _end(self, access: Access) -> None:
        """Stop until a person or an administrator acts."""
        self._forget_state()
        self._cancel("retry")
        self._drop_link()
        self.access = access
        self._set_issue(issues.NOT_CONFIRMED, access is Access.NOT_CONFIRMED)
        self._set_issue(issues.UPDATE_NEEDED, access is Access.UPDATE_NEEDED)
        self._set_issue(issues.NO_CONNECTION, False)  # it says "keeps trying"
        self.ask_for_code()
        self._notify()

    def ask_for_code(self, closed: str | None = None) -> None:
        """Ask for a new code if access has ended.

        Core does nothing while a window to pair this player again is open, and
        does not notice if somebody just left it. So the windows in the way get
        a few minutes, and only they. Each calls this once more when it ends.
        """
        self._windows.discard(closed)
        if self.access is not Access.REMOVED or self._stopped:
            return
        open_now = [
            flow for source in (SOURCE_REAUTH, SOURCE_RECONFIGURE)
            for flow in self._entry.async_get_active_flows(self._hass, {source})
        ]
        self._entry.async_start_reauth(self._hass)
        if not open_now or open_now[0]["context"]["source"] == SOURCE_REAUTH:
            self._windows.clear()
            self._cancel("window")
        elif not self._windows:
            # A window that was opened later waits for its own turn.
            self._windows.update(flow["flow_id"] for flow in open_now)
            self._set_timer("window", WINDOW_SECONDS, self._close_windows)

    def _close_windows(self) -> None:
        late = self._windows.copy()
        self._windows.clear()
        for flow in tuple(self._entry.async_get_active_flows(self._hass, {SOURCE_RECONFIGURE})):
            # Not while a code is being used; such a window gets the time again.
            if flow["flow_id"] in late and flow.get("step_id") == "reconfigure":
                self._hass.config_entries.flow.async_abort(flow["flow_id"])
        self.ask_for_code()

    def _forget_state(self) -> None:
        """Whatever is shown now is too old."""
        self._cancel("live")

    def _drop_link(self) -> None:
        link, self._link, self._events, self.instance = self._link, None, None, None
        if link is not None:
            self._closing = self._spawn(link.close(), "close connection")

    def _on_watch_ended(self, events: _Events, code: str) -> None:
        if events is not self._events or self._stopped:
            return
        if self._trying:
            events.ended = code
        elif self.access is Access.LIVE:
            self._failed(RequestFailed(code), False)

    def _on_lost(self, events: _Events) -> None:
        if events is not self._events or self._stopped:
            return
        if self._trying:
            events.dead = True
            return
        malformed = self._link is not None and self._link.malformed
        self._drop_link()
        # While waiting, this is only the engine closing an idle connection.
        if self.access is Access.LIVE:
            if malformed:
                self._cannot_read(live=True)
            else:
                self._wait(None)

    def _gone(self, link: Any) -> bool:
        return self._stopped or link is None or link is not self._link or self.access is not Access.LIVE

    def _check_silence(self) -> None:
        """Say so if trying again has not helped for a day.

        Runs after each attempt that failed, so it needs no timer. The dates
        count, also over a restart or while the computer was suspended.
        """
        now = int(self._around.wall())
        if self._silent_since is None or self._silent_since > now:
            # The outage begins, or the clock was ahead when it did.
            self._silent_since = now
        silent = now - self._silent_since
        # A date of an earlier outage that could not be cleared is replaced at
        # once, or it would count after a restart.
        if silent >= SILENT_SAVE_SECONDS or self._silent_saved is not None:
            self._save_silence(self._silent_since)
        self._set_issue(issues.NO_CONNECTION, silent >= DAY)
        if silent >= DAY:
            # By now a player that is off is more likely than another version.
            self._set_issue(issues.UPDATE_NEEDED, False)

    def _save_silence(self, since: int | None) -> None:
        """Bring the file to this date, or to none, with one write at a time."""
        self._silent_wanted = since
        if self._silent_writer is None or self._silent_writer.done():
            self._silent_writer = self._spawn(self._write_silence(), "save outage")

    async def _write_silence(self) -> None:
        while (since := self._silent_wanted) != self._silent_saved:
            if not await self._set_flags(silent_since=since or 0):
                # The next failed attempt or live watch tries again.
                self._silent_saved = _UNSURE
                return
            self._silent_saved = since

    def _set_issue(self, kind: str, present: bool) -> None:
        issues.set_entry_issue(self._hass, self._entry, kind, present)

    def _drop_stale_reauth(self) -> None:
        """Access works again, so do not ask for a code any more."""
        for flow in tuple(self._entry.async_get_active_flows(self._hass, {SOURCE_REAUTH})):
            # Not while a code is being used.
            if str(flow.get("step_id")).startswith("reauth"):
                self._hass.config_entries.flow.async_abort(flow["flow_id"])

    async def _set_flags(self, **flags: int) -> bool:
        try:
            await self._pairings.set_flags(self._handle, **flags)
        except StorageFailed:
            # `watched` then keeps the careful value.
            _LOGGER.warning("Could not save the state of %s", self._entry.title)
            return False
        return True

    async def _clean_up(self) -> None:
        try:
            await issues.tidy(self._hass)
        except StorageFailed:
            _LOGGER.warning("Could not delete unused pairings of Cassist")

    def _spawn[T](self, work: Coroutine[Any, Any, T], name: str) -> asyncio.Task[T]:
        task = self._hass.async_create_background_task(work, f"cassist {name}", eager_start=True)
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)
        return task

    def _set_timer(self, name: str, delay: float, action: Callable[[], None]) -> None:
        self._cancel(name)

        def fire() -> None:
            self._timers.pop(name, None)
            action()

        self._timers[name] = self._around.call_later(delay, fire)

    def _cancel(self, name: str) -> None:
        if (timer := self._timers.pop(name, None)) is not None:
            timer.cancel()

    def _notify(self) -> None:
        """Tell the subscribers, but only if something is different."""
        shown = (self.access, self.instance, *self._state())
        if self._stopped or shown == self._shown:
            return
        self._shown = shown
        self._tell(self._subscribers)

    @staticmethod
    def _tell(subscribers: Iterable[Callable[[], None]]) -> None:
        for changed in tuple(subscribers):
            try:
                changed()
            except Exception as error:  # noqa: BLE001
                # The others must hear it, and a command must keep its reply.
                _LOGGER.error("Unexpected %s while showing the player", type(error).__name__)


def _make(*arguments: Any) -> Connection:
    from ._router_runtime import RouterRuntime  # it builds on this module

    return RouterRuntime(*arguments)


async def async_setup_player(
    hass: HomeAssistant, entry: ConfigEntry, around: Surroundings | None = None,
) -> bool | None:
    """Load the entities, then connect in the background."""
    drop_unproven_link(hass, entry)
    pairings = PairingFile.get(hass)
    handle = entry.data.get(CONF_PAIRING)
    try:
        await issues.recover(hass)
    except StorageFailed:
        pass  # the next step meets the same file, and says so
    try:
        stored = await pairings.pairing(handle) if isinstance(handle, str) else None
    except StorageFailed:
        # Not ConfigEntryNotReady: Core would plan attempts of its own.
        raise ConfigEntryError(translation_domain=DOMAIN, translation_key="pairing_unreadable") from None
    if stored is None:
        raise ConfigEntryAuthFailed(translation_domain=DOMAIN, translation_key="pairing_missing")
    try:
        await issues.raise_leftovers(hass)
    except StorageFailed:
        _LOGGER.warning("Could not look for unfinished pairings of Cassist")
    runtime = entry.runtime_data = _make(hass, entry, pairings, stored, around)
    # The rooms hang on this device, so it must be there before them. Its link to the web page
    # comes with the first connection, when the key is proven at that address.
    runtime.device = dr.async_get(hass).async_get_or_create(
        config_entry_id=entry.entry_id, identifiers={(DOMAIN, entry.unique_id)}, manufacturer="Cassist",
        name=entry.title,
    ).id
    _drop_old_entities(hass, entry, runtime.device)
    # If the browser goes away, Core cancels the setup of a new entry. Loading
    # must not be cut off then: Core remembers a component whose own loading
    # was cancelled as broken, for all integrations, until it restarts. So both
    # the loading and the way back have a task of their own.
    loading = hass.async_create_task(
        hass.config_entries.async_forward_entry_setups(entry, PLATFORMS), "cassist load entities",
    )
    try:
        await asyncio.shield(loading)
    except BaseException:
        # Core must not see the end of this setup before it is undone, or the
        # next one would lose its entities to this one.
        if await finish(hass, _undo(hass, entry, runtime, loading), "cassist undo setup"):
            raise asyncio.CancelledError from None
        raise
    runtime.start()
    return ENTRY_SUCCESS


def _drop_old_entities(hass: HomeAssistant, entry: ConfigEntry, device: str) -> None:
    """Remove the entities of the one player that Cassist had before it had rooms.

    Nothing would ever give them a state again. Only these three, only of this entry, and
    never one that belongs to the device of a room.
    """
    registry = er.async_get(hass)
    for platform, key in (
        (Platform.MEDIA_PLAYER, "player"), (Platform.BUTTON, "cancel_copy"), (Platform.SENSOR, "approval_ends"),
    ):
        entity_id = registry.async_get_entity_id(platform, DOMAIN, f"{entry.unique_id}_{key}")
        old = registry.async_get(entity_id) if entity_id else None
        if old is not None and old.config_entry_id == entry.entry_id and old.device_id in (None, device):
            registry.async_remove(entity_id)


async def _undo(
    hass: HomeAssistant, entry: ConfigEntry, runtime: Connection, loading: asyncio.Task[None],
) -> None:
    """Take back a setup that failed half way.

    Core keeps a platform that has loaded or was loading. The next setup would
    fail on it, or leave the entities with this runtime.
    """
    await asyncio.wait([loading], timeout=STOP_SECONDS)
    if not loading.done():
        loading.cancel()
        await asyncio.wait([loading])
    if not loading.cancelled():
        loading.exception()  # seen; the setup shows it, if it was the cause
    try:
        await hass.config_entries.async_unload_platforms(entry, PLATFORMS)
    except Exception as error:  # noqa: BLE001 - the first error is the one to show
        _LOGGER.error("Unexpected %s while unloading the player", type(error).__name__)
    finally:
        await runtime.stop()


async def async_unload_player(hass: HomeAssistant, entry: ConfigEntry) -> bool | None:
    """Unload the entities, then end everything that runs.

    The last step writes to the pairing file and has no time limit: a disk that
    never answers holds the unload. A limit would report an end that is not
    one, and the next setup would read the file while this one still writes.
    """
    if not await hass.config_entries.async_unload_platforms(entry, PLATFORMS):
        return False
    await entry.runtime_data.stop()
    entry.runtime_data.remove_issues()
    return ENTRY_SUCCESS


async def _delete(hass: HomeAssistant, handle: str, known: dict[str, Any]) -> None:
    # If this fails, `known` says when it was paired, so that the owner can find it.
    await PairingFile.get(hass).remove(handle, issues.used_handles(hass), known)
    # This can also have deleted what an earlier removal had to leave.
    try:
        await issues.clear_deleted(hass)
    except StorageFailed:
        pass  # this token is gone; the older repair waits for the next look


async def async_remove_player(hass: HomeAssistant, entry: ConfigEntry) -> None:
    """Delete the token; the pairing on the player ends by itself."""
    # Still there only if the platforms could not be unloaded. Core then
    # removes the entry without calling the unload again.
    if isinstance(runtime := getattr(entry, "runtime_data", None), Connection):
        try:
            async with asyncio.timeout(STOP_SECONDS):
                await runtime.stop()
        except TimeoutError:
            _LOGGER.warning("The connection to %s did not end in time", entry.title)
        except Exception as error:  # noqa: BLE001 - the token must go anyway
            _LOGGER.error("Unexpected %s while stopping the player", type(error).__name__)
        runtime.remove_issues()
    handle = entry.data.get(CONF_PAIRING)
    if not isinstance(handle, str):
        return
    # Core has taken this entry out of its list already.
    known: dict[str, Any] = {}
    deleting = hass.async_create_task(_delete(hass, handle, known), "cassist delete pairing")

    def settled(task: asyncio.Task[None]) -> None:
        issues.set_not_deleted(hass, entry, task.cancelled() or task.exception() is not None, **known)

    deleting.add_done_callback(settled)
    await asyncio.wait([deleting], timeout=STOP_SECONDS)
    if not deleting.done():
        # A disk can hang. Say that the token may still be there; settled()
        # takes that back if it goes after all.
        issues.set_not_deleted(hass, entry, True, **known)
    # An unusable file can make way once Core has saved that no entry is left.
    issues.recover_later(hass, issues.REMOVED_SECONDS)
