"""The contents of the router's messages; no I/O and no Home Assistant.

``api/router/operations.json`` defines them. An answer may hold fields and words
that this version does not know: they are left alone. Everything that is used is
checked, and a fault raises ``ProtocolFailure`` without a part of the message.
"""

from __future__ import annotations

import re
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field

from . import client
from ._player_types import Item, Modes, Page, Preparing, Queue, Skipped, Tags, Track
from ._router import Bus, Group, Input, Lists, Output, Player, Route

WATCH_LIMIT, ANSWER_LIMIT, REQUEST_LIMIT = 16 * 1024, 64 * 1024, 8 * 1024
_SAFE = 2**53 - 1
_WEEK_MS = 604_800_000
# A name to show: no control or direction characters. Unlike that of a file, it may hold a slash.
_TAG = re.compile("[^\\u0000-\\u001f\\u007f-\\u009f\\u061c\\u200e\\u200f\\u2028-\\u202e\\u2066-\\u2069]+")
_REPEAT = frozenset({"off", "all", "one"})
LISTS = ("inputs", "buses", "outputs", "groups", "routes")
_ID = re.compile("[A-Za-z0-9_-]{1,64}")
_WORD = re.compile("[a-z][a-z0-9_]{0,63}")
CURSOR_LIMIT = 128


@dataclass(frozen=True, slots=True)
class Part:
    """One message of the watch."""

    changed: Lists
    removed: Mapping[str, tuple[str, ...]] = field(repr=False)
    more: bool
    anew: bool = False  # everything that was known before it is gone


@dataclass(frozen=True, slots=True)
class Done:
    """The engine took it. ``ids`` has one for each change, or None."""

    changed: bool
    ids: tuple[str | None, ...] = field(default=(), repr=False)
    # Home Assistant has no place for a note after a button that worked, and an error would stop
    # a script although it was done. The guide says what they mean; the states show the truth.
    warnings: tuple[str, ...] = ()


@dataclass(frozen=True, slots=True)
class Refusal:
    """The engine did not do any of it. Its sentences are for agents; we have our own."""

    code: str
    id: str | None = field(default=None, repr=False)
    retry_after: float | None = None  # seconds


@dataclass(frozen=True, slots=True, repr=False)
class Answer:
    """What the body must be depends on the request, so it is not checked yet."""

    id: int
    body: object = None
    refusal: Refusal | None = None


@dataclass(frozen=True, slots=True, repr=False)
class News:
    sequence: int
    body: dict


@dataclass(frozen=True, slots=True, repr=False)
class End:
    code: str


def message(raw: bytes) -> Answer | News | End:
    """Check the envelope of one complete message from the engine."""
    try:
        body = client._json(raw, signed=True)
    except (ValueError, TypeError, RecursionError):
        body = None  # Raise below, so that no context keeps the text.
    _fields(body, "type")
    match body["type"]:
        case "result":
            _fields(body, "id", "body")
            _number(body)
            _need(len(raw) <= WATCH_LIMIT or not (isinstance(body["body"], dict) and "sequence" in body["body"]))
            return Answer(body["id"], body["body"])
        case "error":
            _fields(body, "id", "error")
            _number(body)
            return Answer(body["id"], refusal=refused(body["error"]))
        case "watchEvent":
            _fields(body, "sequence", "at", "from")
            _need(len(raw) <= WATCH_LIMIT and _is_int(body["sequence"], 1, 2**32 - 1))
            return News(body["sequence"], body)
        case "watchEnd":
            _fields(body, "code")
            return End(_word(body["code"]))
    raise client.ProtocolFailure


def _number(body: dict) -> None:
    _need(_is_int(body["id"], 1, 2**32 - 1))


def ids(value: object) -> tuple[str, ...]:
    _need(isinstance(value, list) and all(_is_id(id) for id in value) and len(set(value)) == len(value))
    return tuple(value)


def lists(entries: Mapping[str, Mapping[str, object]], received: Callable[[str], float]) -> Lists:
    """Check whole entries. A field that is missing has its usual value, or shows nothing.

    ``received`` tells when the track of an input arrived. A route can name something that comes later.
    """
    return Lists(
        {id: _input(one, received(id)) for id, one in entries["inputs"].items()},
        {id: _bus(one) for id, one in entries["buses"].items()},
        {id: _output(one) for id, one in entries["outputs"].items()},
        {id: _group(one) for id, one in entries["groups"].items()},
        {id: _route(one) for id, one in entries["routes"].items()},
    )


def page(body: object, asked: str | None) -> Page:
    """Check one page of the library. None is its root."""
    _fields(body, "id", "title", "items", "nextCursor", "truncated")
    title, cursor = body["title"], body["nextCursor"]
    _need(
        _is_id(body["id"]) and asked in (None, body["id"]) and (title is None or _is_text(title))
        and isinstance(body["items"], list) and type(body["truncated"]) is bool
        and (cursor is None or (isinstance(cursor, str) and 0 < len(cursor) <= CURSOR_LIMIT and body["items"]))
    )
    items = []
    for item in body["items"]:
        _fields(item, "id", "kind", "title", "lasting")
        _need(
            _is_id(item["id"]) and _is_word(item["kind"]) and _is_text(item["title"]) and type(item["lasting"]) is bool)
        items.append(Item(item["id"], item["kind"], item["title"], item["lasting"]))
    _need(len({body["id"], *(item.id for item in items)}) == len(items) + 1)
    return Page(body["id"], title, tuple(items), cursor, body["truncated"])


def done(body: object) -> Done:
    """Check the answer to ``transport`` or ``output``. ``changed`` is left out if it is true."""
    _need(isinstance(body, dict) and type(body.get("changed", True)) is bool)
    return Done(body.get("changed", True), warnings=_warning(body))


def _warning(body: dict) -> tuple[str, ...]:
    """It was done, but not all is as somebody may think."""
    if (warning := body.get("warning")) is None:
        return ()
    _fields(warning, "code")
    return (_word(warning["code"]),)


def applied(body: object, count: int) -> Done:
    """The answer to ``apply`` has one result for each change."""
    changed = done(body).changed
    _fields(body, "results")
    _need(isinstance(body["results"], list) and len(body["results"]) == count)
    ids, warnings = [], []
    for result in body["results"]:
        found, id = done(result), result.get("id")
        _need(id is None or _is_id(id))
        ids.append(id)
        warnings.extend(found.warnings)
    return Done(changed, tuple(ids), tuple(warnings))


def refused(value: object) -> Refusal:
    _fields(value, "code")
    id, wait = value.get("id"), value.get("retryAfterMs")
    _need(
        _is_word(value["code"]) and (id is None or isinstance(id, str))
        and (wait is None or _is_int(wait, 1, 86_400_000)))
    return Refusal(value["code"], id, None if wait is None else wait / 1000)


# One whole entry of a list. What only programs need is not looked at.


def _input(value: dict, received: float) -> Input:
    _fields(value, "id", "name", "kind", "state", "health")
    raw = value.get("player")
    return Input(
        _id(value), _name(value), _word(value["kind"]), _word(value["state"]), _maybe(value.get("reason")),
        _flag(value, "temporary"), _can(value.get("can", [])), _health(value["health"]),
        None if raw is None else _player(raw, received),
    )


def _player(value: object, received: float) -> Player:
    _fields(value, "modes")
    track = queue = tags = preparing = skipped = None
    if (raw := value.get("track")) is not None:
        _fields(raw, "trackInstance", "title")
        length, position, age = raw.get("durationMs"), raw.get("positionMs", 0), raw.get("sampleAgeMs", 0)
        _need(
            _is_int(raw["trackInstance"], 1, _SAFE) and _is_text(raw["title"])
            and _is_int(position, 0, _WEEK_MS) and _is_int(age, 0, 5000)
            and (length is None or _is_int(length, 0, _WEEK_MS))
        )
        track = Track(raw["trackInstance"], raw["title"], position, age, length)
    if (raw := value.get("queue")) is not None:
        _fields(raw, "position", "length")
        _need(_is_int(raw["length"], 1, _SAFE) and _is_int(raw["position"], 1, raw["length"]))
        queue = Queue(raw["position"], raw["length"], _flag(raw, "truncated"))
    raw = value["modes"]
    _fields(raw, "repeat")
    _need(_one_of(raw["repeat"], _REPEAT))
    modes = Modes(raw["repeat"], _flag(raw, "shuffle"), _flag(raw, "applies"))
    if (raw := value.get("tags")) is not None:
        _fields(raw)
        names = (raw.get("title"), raw.get("artist"), raw.get("album"))
        _need(all(name is None or _is_text(name) for name in names))
        tags = Tags(*names)
    if (raw := value.get("preparing")) is not None:
        _fields(raw, "id", "title", "state")
        percent = raw.get("percent")
        _need(_is_text(raw["title"]) and (percent is None or _is_int(percent, 0, 100)))
        preparing = Preparing(_id(raw), raw["title"], _word(raw["state"]), percent, _maybe(raw.get("error")))
    if (raw := value.get("skipped")) is not None:
        _fields(raw, "count", "lastTitle", "lastError")
        _need(_is_int(raw["count"], 1, _SAFE) and _is_text(raw["lastTitle"]))
        skipped = Skipped(raw["count"], raw["lastTitle"], _word(raw["lastError"]))
    return Player(track, queue, skipped, modes, tags, preparing, received)


def _bus(value: dict) -> Bus:
    _fields(value, "id", "name", "state")
    return Bus(_id(value), _name(value), _word(value["state"]), _maybe(value.get("reason")))


def _output(value: dict) -> Output:
    _fields(value, "id", "name", "kind", "connection", "health")
    left = value.get("syncInSeconds")
    _need(left is None or _is_int(left, 0, _SAFE))
    return Output(
        _id(value), _name(value), _word(value["kind"]), _flag(value, "available", usual=True), _word(value["connection"]),
        _maybe(value.get("reason")), _volume(value), _can(value.get("can", [])), _maybe(value.get("sync")), left,
        _health(value["health"]),
    )


def _group(value: dict) -> Group:
    _fields(value, "id", "name")
    return Group(_id(value), _name(value), ids(value.get("outputs", [])), _flag(value, "together"), _volume(value))


def _route(value: dict) -> Route:
    _fields(value, "id", "from", "to", "state")
    gain = value.get("gain", 0)
    _need(_is_id(value["from"]) and _is_id(value["to"]) and _is_int(gain, -900, 120))
    return Route(
        _id(value), value["from"], value["to"], gain, _flag(value, "mute"), _word(value["state"]), _maybe(value.get("reason")))


# Small checks


def _fields(value: object, *names: str) -> None:
    """These must be there. Others belong to a newer engine."""
    _need(isinstance(value, dict) and all(name in value for name in names))


def _flag(value: dict, name: str, *, usual: bool = False) -> bool:
    found = value.get(name, usual)
    _need(type(found) is bool)
    return found


def _id(value: dict) -> str:
    _need(_is_id(value["id"]))
    return value["id"]


def _name(value: dict) -> str:
    _need(_is_text(value["name"]))
    return value["name"]


def _volume(value: dict) -> int | None:
    volume = value.get("volume")
    _need(volume is None or _is_int(volume, 0, 100))
    return volume


def _health(value: object) -> str:
    _fields(value, "state")
    return _word(value["state"])


def _can(value: object) -> frozenset[str]:
    _need(isinstance(value, list) and all(_is_word(word) for word in value))
    return frozenset(value)


def _word(value: object) -> str:
    _need(_is_word(value))
    return value


def _maybe(value: object) -> str | None:
    return None if value is None else _word(value)


def _is_word(value: object) -> bool:
    return isinstance(value, str) and _WORD.fullmatch(value) is not None


def _is_id(value: object) -> bool:
    return isinstance(value, str) and _ID.fullmatch(value) is not None


def _is_text(value: object) -> bool:
    return _is_name(value, _TAG)


def _need(condition: bool) -> None:
    if not condition:
        raise client.ProtocolFailure


def _one_of(value: object, names: frozenset[str]) -> bool:
    return isinstance(value, str) and value in names


def _is_int(value: object, low: int, high: int) -> bool:
    return type(value) is int and low <= value <= high


def _is_name(value: object, pattern: re.Pattern[str]) -> bool:
    return isinstance(value, str) and pattern.fullmatch(value) is not None and len(value.encode("utf-8")) <= 255


def _text(body: dict) -> str:
    return client._encode(body).decode("ascii")
