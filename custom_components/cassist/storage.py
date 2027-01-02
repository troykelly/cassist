"""The private file with tokens and with marks for unfinished pairing.

A token is stored here and nowhere else; a config entry holds only its handle.
Core writes the file atomically and readable for its owner only.
"""

from __future__ import annotations

import asyncio
import errno
import json
import os
import re
import secrets
import stat
import time
from collections.abc import Callable, Coroutine
from contextlib import suppress
from dataclasses import dataclass, field
from typing import Any

from homeassistant.config_entries import SOURCE_IGNORE
from homeassistant.config_entries import STORAGE_KEY as ENTRIES_KEY
from homeassistant.core import CoreState, HomeAssistant
from homeassistant.helpers.storage import STORAGE_DIR, Store
from homeassistant.util.hass_dict import HassKey

from . import client
from .const import CONF_PAIRING, DOMAIN

_KEY = "cassist.pairings"
# The release reads this line, to say whether an older version can use the file.
_VERSION = 1
# The engine forgets an unused code after 5 minutes. A day also covers a clock
# that was corrected in between.
_SENT_SECONDS = 86400
# A file from a newer version may be wanted again. After 90 days without
# use its tokens have ended. Only time that this process has seen pass counts, because a
# date is worth nothing if a clock was wrong.
_KEEP_SECONDS = 90 * 86400
_COUNT_SECONDS = 6 * 3600  # at most this much is lost at a restart
_NEWER = f"{_KEY}.newer."
_UNUSABLE = f"{_KEY}.unusable."
_ASIDE = re.compile(rf"{re.escape(_KEY)}\.(?:newer|unusable)\.[0-9a-f]{{32}}")
# How Core names what it could not parse: only our key, and only its own time.
_CORRUPT = re.compile(
    rf"{re.escape(_KEY)}\.corrupt\.[0-9]{{4}}-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9](?:\.[0-9]{{6}})?\+00:00"
)


class StorageFailed(Exception):
    """The file could not be read, or a change is not proven to be on disk."""


class CodeUsed(Exception):
    """This code may have been sent before, so it is never sent again."""


@dataclass(frozen=True, repr=False)
class StoredPairing:
    credentials: client.Credentials
    expires: int  # Unix seconds, as the engine said when pairing; nothing is decided by it
    watched: bool  # had a live watch: reconnecting is allowed
    settled: bool  # last run ended without an open command
    silent_since: int | None = None  # Unix seconds; an outage worth remembering

    @property
    def address(self) -> str:
        return f"https://{self.credentials._origin.authority}"


@dataclass(frozen=True, slots=True)
class Leftover:
    """An attempt that may have left a pairing on the player."""

    attempt: str
    name: str | None = field(repr=False)  # None: the player was never added


@dataclass(frozen=True, slots=True)
class Recovery:
    """What is left to do about files that could not be used."""

    untold: list[str]  # names of files that the owner has not heard of
    again_in: float | None  # seconds until another call is useful
    # An untold note that keys without a player were deleted; at most one.
    orphaned: list[str] = field(default_factory=list)


class PairingFile:
    """All access to the file, one operation at a time."""

    def __init__(self, hass: HomeAssistant) -> None:
        self._hass = hass
        self._store = self._new_store()
        self._lock = asyncio.Lock()
        # Known only to this run. After a restart no flow is open, so every
        # attempt without an entry is a leftover.
        self._open: dict[str, str | None] = {}  # attempt of an open flow: token
        self._sent: set[str] = set()  # marks of codes
        # Attempts that are over, until the file says so too: was it unsent?
        self._ended: dict[str, bool] = {}
        self._counted: dict[str, float] = {}  # file kept aside: monotonic time

    @staticmethod
    def get(hass: HomeAssistant) -> PairingFile:
        if (file := hass.data.get(_PAIRING_FILE)) is None:
            file = hass.data[_PAIRING_FILE] = PairingFile(hass)
        return file

    # Pairings

    async def save(
        self,
        credentials: client.Credentials,
        *,
        attempt: str | None = None,
    ) -> str:
        """Store a new token and return its handle, once it is on disk.

        With an attempt, both are bound in one write, and nothing is stored if
        its flow has ended.
        """
        if not client._valid_credentials(credentials):
            raise StorageFailed
        handle = secrets.token_urlsafe(16)
        record = _record(credentials)

        def change(data: dict[str, Any]) -> bool:
            if attempt is not None:
                if attempt not in self._open or attempt not in data["attempts"]:
                    raise StorageFailed
                data["attempts"][attempt]["handle"] = handle
                self._open[attempt] = handle
            data["pairings"][handle] = record
            return True

        await self._change(change)
        return handle

    async def load(self, handle: str) -> client.Credentials | None:
        pairing = await self.pairing(handle)
        return None if pairing is None else pairing.credentials

    async def pairing(self, handle: str) -> StoredPairing | None:
        """Return None for a missing or damaged record."""
        async with self._lock:
            data = await self._read(self._store)
        return _pairing(data["pairings"], handle)

    async def has(self, handle: str) -> bool:
        """Whether there is a record, usable or not: it can still hold a token."""
        async with self._lock:
            data = await self._read(self._store)
        return handle in data["pairings"]

    async def set_flags(
        self,
        handle: str,
        *,
        watched: bool | None = None,
        settled: bool | None = None,
        silent_since: int | None = None,
    ) -> None:
        """Change what is given; a ``silent_since`` of 0 clears it."""

        def change(data: dict[str, Any]) -> bool:
            record = data["pairings"].get(handle)
            if not isinstance(record, dict):
                return False
            before = dict(record)
            changed = False
            if watched is not None:
                record["watched"] = watched
            if settled is not None:
                record["settled"] = settled
                record["inherits"] = False
                # If Core is killed before it has saved the entry, the next
                # start uses the token before this one. The last run is the
                # same for both, so both must say how it ended.
                for old in _lineage(data["pairings"], handle)[1:]:
                    if data["pairings"][old].get("settled") is not settled:
                        data["pairings"][old]["settled"] = settled
                        changed = True
            if silent_since:
                record["silent_since"] = silent_since
            elif silent_since is not None:
                record.pop("silent_since", None)
            return changed or record != before

        await self._change(change, may_wait=True)

    async def adopt(self, attempt: str, handle: str, current: str | None) -> None:
        """Prepare a tested token to replace the one an entry uses now.

        Whatever the last run left open must still block the first run with
        the new token, also if the old one is deleted before that run.
        """

        def change(data: dict[str, Any]) -> bool:
            pairings = data["pairings"]
            if attempt not in self._open or handle not in pairings:
                raise StorageFailed
            pairings[handle].update(
                replaces=current, inherits=True, settled=_settled(pairings, current)
            )
            return True

        await self._change(change)
        self._close_flow_of(current)

    def _close_flow_of(self, handle: str | None) -> None:
        """The flow that saved this token has ended: an entry has used it."""
        for attempt in [one for one, held in self._open.items() if held is not None and held == handle]:
            del self._open[attempt]

    async def remove(self, handle: str, remaining: set[str] | None) -> None:
        """Delete the token of a removed entry and all that is unused without it.

        ``remaining`` has the tokens of all other entries, or None if that is
        unclear. Then, or if Core's file is, only the entry's own token and
        those it replaced go. Their attempts need no proof: the owner has
        removed what they led to.
        """

        def change(data: dict[str, Any], saved: set[str] | None, lost: bool) -> bool:
            pairings = data["pairings"]
            # A damaged record has no lineage, but can still hold a token.
            own = {handle, *_lineage(pairings, handle)} - (remaining or set())
            ended = _bound(data, own | {handle})
            for attempt in ended:
                self._forget(data, attempt)
            gone = [old for old in own if old in pairings]
            for old in gone:
                del pairings[old]
            rest = (
                remaining is not None and saved is not None
                and self._drop_unused(data, remaining, saved, lost)
            )
            return bool(ended or gone or rest)

        # Also if the file cannot be read, or recover() would wait for the flow.
        self._close_flow_of(handle)
        await self._change_knowing_entries(change)

    async def delete(self, handle: str) -> None:
        """Forget the token of a removed entry, and the attempt it came from."""

        def change(data: dict[str, Any]) -> bool:
            for attempt in _bound(data, {handle}):
                self._forget(data, attempt)
            if handle not in data["pairings"]:
                return False
            del data["pairings"][handle]
            return True

        await self._change(change, may_wait=True)

    # Attempts

    async def begin_attempt(self, name: str | None, mark: str | None = None) -> str:
        """Save a mark before a code is sent, so that a crash cannot hide it.

        ``mark`` stands for the code. One that was sent before raises CodeUsed,
        also if another window sends it at the same moment.
        """
        attempt = secrets.token_urlsafe(16)
        marked = False

        def change(data: dict[str, Any]) -> bool:
            nonlocal marked
            if mark is not None:
                if mark in self._sent or mark in data["sent"] or any(
                    other.get("mark") == mark for other in data["attempts"].values()
                ):
                    raise CodeUsed
                self._sent.add(mark)
                marked = True
            data["attempts"][attempt] = {"name": name, "handle": None, "mark": mark}
            return True

        self._open[attempt] = None
        try:
            await self._change(change)
        except CodeUsed:
            self._open.pop(attempt, None)
            raise
        except StorageFailed:
            # Nothing was sent. The mark may be on disk without proof.
            self._open.pop(attempt, None)
            if marked:
                self._sent.discard(mark)
            self._ended[attempt] = True
            raise
        except asyncio.CancelledError:
            # Nothing was sent, but the write may still finish.
            self._hass.async_create_task(self._end_unsent(attempt))
            raise
        return attempt

    async def _end_unsent(self, attempt: str) -> None:
        with suppress(StorageFailed):
            await self.end_attempt(attempt, unsent=True)

    async def end_attempt(self, attempt: str, *, unsent: bool = False) -> None:
        """Forget an attempt that no entry uses, and its token if it has one.

        ``unsent`` lets its code be used again. If the write fails, this object
        still counts it as ended, and the next write carries it.
        """

        def change(data: dict[str, Any]) -> bool:
            if attempt not in data["attempts"]:
                return False
            # An earlier change may have dropped the note, because it ran before
            # the attempt itself was written.
            self._ended[attempt] = unsent
            return bool(self._apply_ended(data))

        self._open.pop(attempt, None)
        self._ended[attempt] = unsent
        try:
            await self._change(change, may_wait=True)
        except StorageFailed:
            self._ended[attempt] = unsent
            raise

    async def settle(self) -> None:
        """Write what an earlier failure left unwritten."""
        if self._ended:
            await self._change(lambda data: False, may_wait=True)

    def _apply_ended(self, data: dict[str, Any]) -> list[str]:
        """Drop the attempts that are over from data that was just read."""
        applied = []
        for attempt, unsent in list(self._ended.items()):
            if attempt not in data["attempts"]:
                del self._ended[attempt]
                continue
            data["pairings"].pop(data["attempts"][attempt].get("handle"), None)
            mark = self._forget(data, attempt)
            if unsent:
                self._sent.discard(mark)
                data["sent"].pop(mark, None)
            applied.append(attempt)
        return applied

    async def release(self, attempt: str) -> None:
        """A flow ended without success: keep its attempt, delete its token.

        The first step runs before the first await, so a save that is still
        under way cannot store a token afterwards.
        """
        self._open.pop(attempt, None)

        def change(data: dict[str, Any]) -> bool:
            record = data["attempts"].get(attempt)
            if record is None or record.get("handle") is None:
                return False
            data["pairings"].pop(record["handle"], None)
            record["handle"] = None
            return True

        await self._change(change, may_wait=True)

    async def leftovers(self, used: set[str]) -> list[Leftover]:
        """Return the attempts that no entry and no open flow uses."""
        async with self._lock:
            data = await self._read(self._store)
        # Until tidy() has proof, attempts of replaced tokens are still there.
        used = _with_replaced(data, used)
        return [
            Leftover(attempt, record.get("name"))
            for attempt, record in data["attempts"].items()
            if attempt not in self._open and attempt not in self._ended
            and record.get("handle") not in used
        ]

    async def tidy(self, used: set[str]) -> None:
        """End attempts that led to an entry, and delete tokens nobody uses.

        An entry in memory proves nothing. If the browser disconnects while
        Core sets up a new one, Core does not plan to save it, and it is gone
        after a restart. The attempt is then the only trace of the pairing.
        """

        def change(data: dict[str, Any], saved: set[str] | None, lost: bool) -> bool:
            if saved is None:
                raise StorageFailed
            return self._drop_unused(data, used, saved, lost)

        await self._change_knowing_entries(change)

    def _drop_unused(
        self, data: dict[str, Any], used: set[str], saved: set[str], lost: bool
    ) -> bool:
        """Keep attempts without a saved entry: each still needs its repair.

        If Core has lost its list, keep every key as well: the owner can still
        restore the list, and the players in it need theirs.
        """
        proven = used & saved
        ended = _bound(data, _with_replaced(data, proven))
        # Core's file can still name an older token, which counts after a crash,
        # or an entry that is just being removed. Whatever is in only one of
        # the two keeps what it replaced, so that remove() finds it.
        keep = saved | _with_replaced(data, used ^ saved)
        for attempt in ended:
            self._forget(data, attempt)
        if lost:
            return bool(ended)
        keep |= set(self._open.values())
        unused = [handle for handle in data["pairings"] if handle not in keep]
        for handle in unused:
            del data["pairings"][handle]
        return bool(ended or unused)

    async def _saved_handles(self) -> set[str] | None:
        """The tokens that entries in Core's file use, or None if unclear."""
        return (await self._saved_entries())[0]

    async def _saved_entries(self) -> tuple[set[str] | None, bool]:
        path = self._hass.config.path(STORAGE_DIR, ENTRIES_KEY)
        return await self._hass.async_add_executor_job(_read_entries, path)

    # Files that cannot be used

    async def recover(self) -> Recovery:
        """Make way for a new file if no entry needs the unusable one.

        Safe to repeat, also after a crash at any step: a file is renamed, then
        noted here, then deleted if it may be. The note stays until told().

        Also delete keys that were left when Core removed the last player while
        our files were missing, because nothing of ours ran then.
        """
        return await self._finish(self._recover())

    async def _recover(self) -> Recovery:
        run = self._hass.async_add_executor_job
        async with self._lock:
            if self._hass.state is CoreState.stopping:
                raise StorageFailed
            _, none_saved = await self._saved_entries()
            unneeded = (
                none_saved and not self._open
                and not self._hass.config_entries.async_entries(DOMAIN, include_ignore=False)
            )
            if unneeded:
                await run(_move_unusable, self._store.path)
            data = await self._read(self._store)
            found = await run(_find_aside, self._store.path, unneeded)
            notes = data.get("aside", {})
            before = {name: dict(note) for name, note in notes.items()}
            for name in found:
                note = notes.setdefault(name, {"age": 0, "told": False})
                if name.startswith(_NEWER):
                    now = time.monotonic()
                    note["age"] += int(now - self._counted.setdefault(name, now))
                    self._counted[name] = now
            for name in [name for name, note in notes.items() if note["told"] and name not in found]:
                del notes[name]
            orphaned = unneeded and await self._drop_orphaned(data)
            if notes != before:
                data["aside"] = notes
            if orphaned or notes != before:
                await self._save(data)
            again = None
            for name, deletable in found.items():
                if not deletable:
                    continue
                left = _KEEP_SECONDS - notes[name]["age"] if name.startswith(_NEWER) else 0
                if left <= 0 and await run(_delete_aside, self._store.path, name):
                    continue
                again = min(_COUNT_SECONDS, max(left, 60), again or _COUNT_SECONDS)
            return Recovery(
                [name for name, note in notes.items() if not note["told"]], again,
                list(data.get("orphaned", ())),
            )

    async def _drop_orphaned(self, data: dict[str, Any]) -> bool:
        """Delete every key, now that it is proven that no player is left.

        The caller writes the deletion and the note about it in one step. A key
        of an unfinished attempt needs no note, because the attempt stays and
        has a repair of its own.
        """
        pairings = data["pairings"]
        if not pairings:
            return False
        path = self._hass.config.path(STORAGE_DIR, ENTRIES_KEY)
        if await self._hass.async_add_executor_job(_list_was_lost, path):
            return False
        gone = set(pairings)
        pairings.clear()
        for record in data["attempts"].values():
            if record.get("handle") in gone:
                gone.discard(record["handle"])
                record["handle"] = None
        if gone:
            # Always a new note: the owner may have dealt with, or ignored, the
            # repair for the one before, and must still hear of these keys.
            data["orphaned"] = [secrets.token_hex(16)]
        return True

    async def told(self, name: str) -> None:
        """The repair for this file or note is saved, so it needs no other trace."""

        def change(data: dict[str, Any]) -> bool:
            if name in (orphaned := data.get("orphaned", ())):
                orphaned.remove(name)
                return True
            note = data.get("aside", {}).get(name)
            if note is None or note["told"]:
                return False
            note["told"] = True
            return True

        await self._change(change, may_wait=True)

    def _forget(self, data: dict[str, Any], attempt: str) -> str | None:
        """Drop an attempt, but remember that its code was sent."""
        self._open.pop(attempt, None)
        mark = data["attempts"].pop(attempt).get("mark")
        if mark is not None:
            now = int(time.time())
            for old in [old for old, sent in data["sent"].items() if abs(now - sent) > _SENT_SECONDS]:
                del data["sent"][old]
            data["sent"][mark] = now
            self._sent.add(mark)  # also if the write fails
        return mark

    # The file

    def _new_store(self) -> Store[dict[str, Any]]:
        return Store(self._hass, _VERSION, _KEY, private=True, atomic_writes=True)

    async def _read(self, store: Store[dict[str, Any]]) -> dict[str, Any]:
        """Never mistake an unreadable file for an empty one."""
        try:
            data = await store.async_load()
        except Exception:  # noqa: BLE001 - no detail of this file may escape
            raise StorageFailed from None
        if data is None:
            return {"pairings": {}, "attempts": {}, "sent": {}}
        if not _usable(data):
            raise StorageFailed
        return data

    async def _change(
        self, change: Callable[[dict[str, Any]], bool], *, may_wait: bool = False
    ) -> None:
        """Finish a started write even if its caller is cancelled.

        Otherwise the next one could overtake it and be overwritten.
        """
        await self._finish(self._change_locked(change, may_wait))

    async def _change_knowing_entries(
        self, change: Callable[[dict[str, Any], set[str] | None, bool], bool]
    ) -> None:
        """Read Core's entries under the same lock, and also if cancelled.

        The change also learns whether Core has lost its list of them.
        """
        path = self._hass.config.path(STORAGE_DIR, ENTRIES_KEY)

        async def work() -> None:
            async with self._lock:
                # Look before and after: the copy can come or go in between,
                # and what was read then does not fit it.
                lost = await self._hass.async_add_executor_job(_list_was_lost, path)
                saved = await self._saved_handles()
                lost = lost or await self._hass.async_add_executor_job(_list_was_lost, path)
                await self._change_now(lambda data: change(data, saved, lost), may_wait=True)

        await self._finish(work())

    async def _finish[T](self, work: Coroutine[Any, Any, T]) -> T:
        task = self._hass.async_create_task(work, "cassist pairing file")
        task.add_done_callback(lambda done: done.cancelled() or done.exception())
        await asyncio.wait({task})
        return task.result()

    async def _change_locked(
        self, change: Callable[[dict[str, Any]], bool], may_wait: bool
    ) -> None:
        async with self._lock:
            await self._change_now(change, may_wait)

    async def _change_now(
        self, change: Callable[[dict[str, Any]], bool], may_wait: bool
    ) -> None:
        data = await self._read(self._store)
        if self._hass.state is CoreState.stopping and not may_wait:
            raise StorageFailed
        ended = self._apply_ended(data)
        if not change(data) and not ended:
            return
        await self._save(data)
        for attempt in ended:
            self._ended.pop(attempt, None)

    async def _save(self, data: dict[str, Any]) -> None:
        # While it stops, Core only queues the write for its last moment.
        queued = self._hass.state is CoreState.stopping
        await self._store.async_save(data)
        # Core logs a failed write and does not raise it, so look.
        if not queued:
            if await self._read(self._new_store()) != data:
                raise StorageFailed
            await self._hass.async_add_executor_job(_sync_folder, self._store.path)


_PAIRING_FILE: HassKey[PairingFile] = HassKey(_KEY)


def _bound(data: dict[str, Any], handles: set[str]) -> list[str]:
    return [
        attempt for attempt, record in data["attempts"].items()
        if record.get("handle") in handles
    ]


def _sync_folder(path: str) -> None:
    """Core only logs it if the new name of the file is not on disk yet."""
    try:
        folder = os.open(os.path.dirname(path), os.O_RDONLY)
        try:
            _sync(folder)
        finally:
            os.close(folder)
    except OSError:
        raise StorageFailed from None


def _sync(descriptor: int) -> None:
    try:
        os.fsync(descriptor)
    except OSError as error:
        if error.errno not in (errno.EINVAL, errno.ENOTSUP):  # cannot be asked for
            raise


def _read_entries(path: str) -> tuple[set[str] | None, bool]:
    """Read Core's entries from disk; runs in the executor.

    Return the tokens they use, or None if unclear, and whether it is certain
    that none is ours. Core does not sync this file. Without that, a power
    failure could still take back what was read here.
    """
    try:
        with open(path, "rb") as file:
            _sync(file.fileno())
            entries = json.loads(file.read())["data"]["entries"]
        _sync_folder(path)
        ours = [
            entry["data"] for entry in entries
            if entry["domain"] == DOMAIN and entry.get("source") != SOURCE_IGNORE
        ]
        found = {data[CONF_PAIRING] for data in ours if data.get(CONF_PAIRING) is not None}
        if not all(isinstance(handle, str) for handle in found):
            return None, False
        return found, not ours
    except FileNotFoundError:
        return set(), False  # Core has never saved an entry, or lost them all
    except (AttributeError, KeyError, OSError, StorageFailed, TypeError, ValueError):
        return None, False


def _list_was_lost(path: str) -> bool:
    """Whether Core has ever set a damaged list aside; runs in the executor.

    It then starts an empty list, although nobody has removed a player, and the
    owner can still restore the old one. What the copy does not name proves
    nothing: it can be cut off or empty. So no key goes while a copy is there.
    """
    folder, name = os.path.split(path)
    try:
        with os.scandir(folder) as files:
            return any(one.name.startswith(f"{name}.corrupt.") for one in files)
    except OSError:
        return True  # unclear


def _usable(data: object) -> bool:
    return (
        isinstance(data, dict)
        and isinstance(data.get("pairings"), dict)
        and isinstance(data.get("attempts"), dict)
        and isinstance(data.get("sent"), dict)
        and all(isinstance(record, dict) for record in data["attempts"].values())
        and all(type(sent) is int for sent in data["sent"].values())
        and isinstance(orphaned := data.get("orphaned", []), list)
        and all(isinstance(note, str) for note in orphaned)
        and isinstance(notes := data.get("aside", {}), dict)
        and all(
            isinstance(note, dict) and type(note.get("age")) is int and type(note.get("told")) is bool
            for note in notes.values()
        )
    )


def _move_unusable(path: str) -> None:
    """Rename a file that this version cannot use; runs in the executor.

    Nothing happens after a disk error: the file may be good.
    """
    try:
        if not stat.S_ISREG(os.lstat(path).st_mode):
            prefix = _UNUSABLE  # a folder, for example
        else:
            with open(path, "rb") as file:
                raw = file.read()
            prefix = _UNUSABLE
            with suppress(ValueError, RecursionError):
                whole = json.loads(raw)
                version = whole.get("version") if isinstance(whole, dict) else None
                if type(version) is int and version > _VERSION:
                    prefix = _NEWER
                elif version == _VERSION and _usable(whole.get("data")):
                    return
        # The name is new, so nothing is overwritten. A rename keeps the rights.
        os.rename(path, os.path.join(os.path.dirname(path), prefix + secrets.token_hex(16)))
    except FileNotFoundError:
        return
    except OSError:
        raise StorageFailed from None
    _sync_folder(path)


def _find_aside(path: str, unneeded: bool) -> dict[str, bool]:
    """Names of files that were set aside, and whether each may be deleted.

    What Core has set aside counts only while no entry is left.
    """
    found = {}
    try:
        with os.scandir(os.path.dirname(path)) as folder:
            for one in folder:
                if _ASIDE.fullmatch(one.name):
                    found[one.name] = _is_own_file(one.stat(follow_symlinks=False))
                elif unneeded and _CORRUPT.fullmatch(one.name) and _is_own_file(one.stat(follow_symlinks=False)):
                    found[one.name] = True
    except FileNotFoundError:
        return {}
    except OSError:
        raise StorageFailed from None
    return found


def _is_own_file(info: os.stat_result) -> bool:
    return stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid()


def _delete_aside(path: str, name: str) -> bool:
    """Delete one file, never a folder. False: try again later."""
    try:
        os.unlink(os.path.join(os.path.dirname(path), name))
        _sync_folder(path)
    except (OSError, StorageFailed):
        return False
    return True


def _with_replaced(data: dict[str, Any], handles: set[str]) -> set[str]:
    """Add the tokens that these have replaced."""
    return handles.union(*(_lineage(data["pairings"], handle) for handle in handles))


def _lineage(pairings: dict[str, Any], handle: str | None) -> list[str]:
    """Return a token and those it replaced, newest first."""
    found: list[str] = []
    while isinstance(handle, str) and handle not in found and isinstance(pairings.get(handle), dict):
        found.append(handle)
        handle = pairings[handle].get("replaces")
    return found


def _settled(pairings: dict[str, Any], handle: str | None) -> bool:
    """Whether the last run is known to have left nothing open.

    Until its own first run, a token has the state of the one it replaces. If
    that one is gone, the copy made at the change counts.
    """
    settled = False
    for one in _lineage(pairings, handle):
        settled = pairings[one].get("settled") is True
        if pairings[one].get("inherits") is not True:
            break
    return settled


def _record(credentials: client.Credentials) -> dict[str, Any]:
    return {
        "address": f"https://{credentials._origin.authority}",
        "pin": credentials._pin.hex(),
        "token": credentials._token,
        "instance": credentials._instance,
        "expires": credentials._expires,
        "watched": False,
        "settled": True,
        "replaces": None,
        "inherits": False,
    }


def _pairing(pairings: dict[str, Any], handle: str) -> StoredPairing | None:
    try:
        record = pairings[handle]
        credentials = client.Credentials(
            client._origin(record["address"]), bytes.fromhex(record["pin"]),
            record["token"], record["instance"], record["expires"],
        )
        if not client._valid_credentials(credentials):
            return None
        silent = record.get("silent_since")
        return StoredPairing(
            credentials, credentials._expires, record["watched"] is True,
            _settled(pairings, handle), silent if type(silent) is int and silent > 0 else None,
        )
    except (AttributeError, KeyError, TypeError, ValueError):
        return None
