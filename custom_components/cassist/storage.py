"""The private file with tokens and with marks for unfinished pairing.

A token is stored here and nowhere else; a config entry holds only its handle.
Core writes the file atomically and readable for its owner only.
"""

from __future__ import annotations

import asyncio
import secrets
import time
from collections.abc import Callable
from contextlib import suppress
from dataclasses import dataclass, field
from typing import Any

from homeassistant.core import CoreState, HomeAssistant
from homeassistant.helpers.storage import Store
from homeassistant.util.hass_dict import HassKey

from . import client

_KEY = "cassist.pairings"
_VERSION = 1
# The engine forgets an unused code after 5 minutes. A day also covers a clock
# that was corrected in between.
_SENT_SECONDS = 86400


class StorageFailed(Exception):
    """The file could not be read, or a change is not proven to be on disk."""


class CodeUsed(Exception):
    """This code may have been sent before, so it is never sent again."""


@dataclass(frozen=True, repr=False)
class StoredPairing:
    credentials: client.Credentials
    expires: int  # Unix seconds; also "Approval ends"
    watched: bool  # had a live watch: reconnecting is allowed
    settled: bool  # last run ended without an open command

    @property
    def address(self) -> str:
        return f"https://{self.credentials._origin.authority}"


@dataclass(frozen=True, slots=True)
class Leftover:
    """An attempt that may have left a pairing on the player."""

    attempt: str
    name: str | None = field(repr=False)  # None: the player was never added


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
        replaces: str | None = None,
    ) -> str:
        """Store a new token and return its handle, once it is on disk.

        With an attempt, both are bound in one write, and nothing is stored if
        its flow has ended. ``replaces`` is the token the entry used until now.
        """
        if not client._valid_credentials(credentials):
            raise StorageFailed
        handle = secrets.token_urlsafe(16)
        record = _record(credentials, replaces)

        def change(data: dict[str, Any]) -> bool:
            if attempt is not None:
                if attempt not in self._open or attempt not in data["attempts"]:
                    raise StorageFailed
                data["attempts"][attempt]["handle"] = handle
                self._open[attempt] = handle
            data["pairings"][handle] = record
            if replaces is not None:
                # An entry uses that token, so the attempt it came from worked.
                for done in _bound(data, {replaces}):
                    self._forget(data, done)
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

    async def set_flags(
        self, handle: str, *, watched: bool | None = None, settled: bool | None = None
    ) -> None:
        def change(data: dict[str, Any]) -> bool:
            record = data["pairings"].get(handle)
            if not isinstance(record, dict):
                return False
            before = dict(record)
            if watched is not None:
                record["watched"] = watched
            if settled is not None:
                record["settled"] = settled
                record["replaces"] = None
            return record != before

        await self._change(change, may_wait=True)

    async def delete(self, handle: str) -> None:
        """Forget the token of a removed entry, and the attempt it came from."""

        def change(data: dict[str, Any]) -> bool:
            for attempt in _bound(data, {handle}):
                self._forget(data, attempt)
            return data["pairings"].pop(handle, None) is not None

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
        except (CodeUsed, StorageFailed):
            self._open.pop(attempt, None)
            if marked:
                self._sent.discard(mark)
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
        """Forget an attempt. ``unsent`` lets its code be used again."""

        def change(data: dict[str, Any]) -> bool:
            if attempt not in data["attempts"]:
                return False
            mark = self._forget(data, attempt)
            if unsent:
                self._sent.discard(mark)
                data["sent"].pop(mark, None)
            return True

        self._open.pop(attempt, None)
        await self._change(change, may_wait=True)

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
        return [
            Leftover(attempt, record.get("name"))
            for attempt, record in data["attempts"].items()
            if attempt not in self._open and record.get("handle") not in used
        ]

    async def tidy(self, used: set[str]) -> None:
        """End attempts that led to an entry, and delete tokens nobody uses."""

        def change(data: dict[str, Any]) -> bool:
            ended = _bound(data, used)
            for attempt in ended:
                self._forget(data, attempt)
            keep = used | set(self._open.values())
            unused = [handle for handle in data["pairings"] if handle not in keep]
            for handle in unused:
                del data["pairings"][handle]
            return bool(ended or unused)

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
        if (
            not isinstance(data, dict)
            or not isinstance(data.get("pairings"), dict)
            or not isinstance(data.get("attempts"), dict)
            or not isinstance(data.get("sent"), dict)
            or not all(isinstance(record, dict) for record in data["attempts"].values())
            or not all(type(sent) is int for sent in data["sent"].values())
        ):
            raise StorageFailed
        return data

    async def _change(
        self, change: Callable[[dict[str, Any]], bool], *, may_wait: bool = False
    ) -> None:
        """Finish a started write even if its caller is cancelled.

        Otherwise the next one could overtake it and be overwritten.
        """
        task = self._hass.async_create_task(
            self._change_locked(change, may_wait), "cassist pairing file"
        )
        task.add_done_callback(lambda done: done.cancelled() or done.exception())
        await asyncio.wait({task})
        task.result()

    async def _change_locked(
        self, change: Callable[[dict[str, Any]], bool], may_wait: bool
    ) -> None:
        async with self._lock:
            data = await self._read(self._store)
            # While it stops, Core only queues the write for its last moment.
            queued = self._hass.state is CoreState.stopping
            if queued and not may_wait:
                raise StorageFailed
            if not change(data):
                return
            await self._store.async_save(data)
            # Core logs a failed write and does not raise it, so look.
            if not queued and await self._read(self._new_store()) != data:
                raise StorageFailed


_PAIRING_FILE: HassKey[PairingFile] = HassKey(_KEY)


def _bound(data: dict[str, Any], handles: set[str]) -> list[str]:
    return [
        attempt for attempt, record in data["attempts"].items()
        if record.get("handle") in handles
    ]


def _record(credentials: client.Credentials, replaces: str | None) -> dict[str, Any]:
    return {
        "address": f"https://{credentials._origin.authority}",
        "pin": credentials._pin.hex(),
        "token": credentials._token,
        "instance": credentials._instance,
        "expires": credentials._expires,
        "watched": False,
        "settled": True,
        "replaces": replaces,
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
        settled = record["settled"] is True
        if (old := record["replaces"]) is not None:
            # Until the first run with this token, the last run used the old one.
            settled = settled and pairings.get(old, {}).get("settled") is True
        return StoredPairing(
            credentials, credentials._expires, record["watched"] is True, settled
        )
    except (AttributeError, KeyError, TypeError, ValueError):
        return None
