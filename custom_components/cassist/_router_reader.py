"""Keep the lists of the router from small messages; no I/O and no Home Assistant.

A message has only what changed. ``api/router/reader.py`` is the reference for
the rules, and the shared ``sequences`` prove both. Here every entry that
changed is checked as a whole and becomes one of our values. A message counts
completely or not at all.
"""

from __future__ import annotations

from collections.abc import Mapping

from . import _router_wire as router_wire
from ._router_wire import LISTS, Part

_PLAYER = ("track", "queue", "tags", "preparing", "skipped")


class Again(Exception):
    """This does not follow what is known. The watch must begin again."""


class Reader:
    """What this client knows, and where it stands."""

    def __init__(self) -> None:
        self._raw: dict[str, dict[str, dict]] = {}
        self._received: dict[str, float] = {}  # when the track of an input arrived
        self.right = "view"
        self._instance: str | None = None
        self.forget()

    def forget(self) -> None:
        """The next watch brings everything."""
        self._raw = {name: {} for name in LISTS}
        self._received = {}
        self._at: str | None = None  # the last message; the next one must begin there
        self._safe: str | None = None  # the last one without ``more``: from here a watch can go on
        self._sequence = 0

    @property
    def place(self) -> dict[str, str]:
        """What a new watch asks for, so that only what is new comes."""
        return {} if self._safe is None else {"at": self._safe, "engineInstance": self._instance}

    def begin(self, body: object, received: float) -> Part:
        """Take the answer to a watch. The part says whether everything before it is gone."""
        router_wire._fields(body, "engineInstance", "sequence", "at", "right")
        router_wire._need(
            router_wire._is_id(body["engineInstance"]) and router_wire._is_int(body["sequence"], 0, 0)
            and body["right"] in ("view", "control", "setup") and type(body.get("resumed", False)) is bool)
        resumed = body.get("resumed", False)
        if resumed:
            if body.get("from") != self._safe or body["engineInstance"] != self._instance:
                raise Again
            self._at = self._safe  # parts of a message that never ended do not count
        else:
            self.forget()
        self._instance, self.right = body["engineInstance"], body["right"]
        return self._take(body, received, anew=not resumed)

    def take(self, body: Mapping[str, object], received: float) -> Part:
        """Take a later message of the same watch, or raise ``Again``."""
        if body.get("from") != self._at or body["sequence"] != self._sequence + 1:
            raise Again
        return self._take(body, received, anew=False)

    def _take(self, body: Mapping[str, object], received: float, *, anew: bool) -> Part:
        at, more = body["at"], body.get("more", False)
        changed, removed = body.get("changed", {}), body.get("removed", {})
        router_wire._need(
            isinstance(at, str) and 0 < len(at) <= router_wire.CURSOR_LIMIT and type(more) is bool
            and isinstance(changed, dict) and isinstance(removed, dict))
        gone = {name: router_wire.ids(removed.get(name, [])) for name in LISTS}
        entries, arrived = {}, {}
        for name in LISTS:
            entries[name] = self._entries(name, changed.get(name, []), received, arrived)
            router_wire._need(not entries[name].keys() & set(gone[name]))
        # First check everything, and only then keep any of it.
        shown = router_wire.lists(entries, lambda id: arrived.get(id, self._received.get(id, received)))
        for name in LISTS:
            self._raw[name].update(entries[name])
            for id in gone[name]:
                self._raw[name].pop(id, None)
        self._received.update(arrived)
        for id in gone["inputs"]:
            self._received.pop(id, None)
        self._at, self._sequence = at, body["sequence"]
        if not more:
            self._safe = at
        return Part(shown, gone, more, anew)

    def _entries(self, name: str, value: object, received: float, arrived: dict[str, float]) -> dict[str, dict]:
        router_wire._need(isinstance(value, list) and all(isinstance(one, dict) and router_wire._is_id(one.get("id")) for one in value))
        found = {}
        for entry in value:
            id, whole = entry["id"], entry.get("whole", False)
            router_wire._need(id not in found and type(whole) is bool)
            if not whole and id not in self._raw[name]:
                raise Again
            if whole and name in ("inputs", "outputs") and "state" not in _dict(entry.get("health", {})):
                raise Again  # its absence never means that all is well
            if name == "inputs" and entry.get("player") is not None and (whole or "track" in _dict(entry["player"])):
                arrived[id] = received
            found[id] = dict(entry) if whole else _merged(self._raw[name][id], entry)
        return found


def _merged(old: dict, change: dict) -> dict:
    """An entry after a change, which has the real values. Only ``player`` goes one level deeper."""
    new = old | change
    if change.get("player") is not None:
        new["player"] = _dict(old.get("player") or {}) | _dict(change["player"])
    # An age counts from the message that brought it, and goes with what it belongs to.
    if "sync" in change and "syncInSeconds" not in change:
        new.pop("syncInSeconds", None)
    return new


def _dict(value: object) -> dict:
    router_wire._need(isinstance(value, dict))
    return value
