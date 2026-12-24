# Goes together with the old player protocol of the engine.
"""Messages of the local-player contract, version 1; no I/O and no Home Assistant.

``api/app-wire/local-player.md`` and its schema define them. Every object is
closed. Anything that breaks the contract raises ``ProtocolFailure``, which
never holds a part of the message.

``extras`` names what the connection negotiated beyond that: ``volume``, ``tags``,
``preparing`` and ``modes``, each with a file of its own in ``api/app-wire``. A snapshot then has
exactly these fields more. Any other field breaks the contract, as before.
"""

from __future__ import annotations

import re
from dataclasses import dataclass

from custom_components.cassist import client
from _player_values import Command, PlayerState, Reply, Snapshot
from custom_components.cassist._player_types import Item, Modes, Page, Preparing, Queue, Skipped, Tags, Track
from custom_components.cassist.const import REQUEST_SECONDS

HELLO_LIMIT = 1024
MESSAGE_LIMIT = 68 * 1024
SNAPSHOT_LIMIT = 4096
MAX_IN_FLIGHT = 4
WATCH, COMMAND, BROWSE = "localplayer.watch", "localplayer.command", "localplayer.browse"

_SAFE = 2**53 - 1
_WEEK_MS = 604_800_000
_ID = re.compile(r"[A-Za-z0-9_-]{21}[AQgw]")
_TITLE = re.compile(
    "[^/\\u0000-\\u001f\\u007f-\\u009f\\u061c\\u200e\\u200f\\u2028-\\u202e\\u2066-\\u2069]+"
)
# Unlike the name of a file, it may hold a slash.
_TAG = re.compile(_TITLE.pattern.replace("/", "", 1))
_PLAYBACK_ERRORS = frozenset({
    "decoder_failed", "decoder_unavailable", "output_failed", "output_unavailable",
    "library_io", "not_found", "path_refused", "permission_denied",
    "not_a_regular_file", "unsupported_type", "unsupported_kernel", "internal",
})
_COPY_ERRORS = frozenset({
    "source_unavailable", "source_no_space", "not_found", "unsupported_type", "nothing_playable", "library_io",
})
_REPEAT = frozenset({"off", "all", "one"})
_REASONS = frozenset({
    "not_active", "stale_track", "invalid_position", "not_found", "permission_denied",
    "not_a_regular_file", "unsupported_type", "nothing_playable", "library_busy",
    "library_io", "unsupported_kernel",
})
_BROWSE_ERRORS = frozenset({
    "invalid_request", "capability_unsupported", "not_found", "cursor_expired",
    "rate_limited", "unavailable", "deadline_exceeded", "cancelled",
})
_ERRORS = _BROWSE_ERRORS | {"unsupported_operation", "forbidden"}
_END_CODES = frozenset({"resync_required", "not_found", "unavailable"})


@dataclass(frozen=True, slots=True, repr=False)
class Result:
    """The body is not checked yet: what it must be depends on the request."""

    id: int
    body: object


@dataclass(frozen=True, slots=True)
class Failure:
    id: int
    code: str
    retry_after: float | None  # seconds


@dataclass(frozen=True, slots=True, repr=False)
class WatchStart:
    watch: str
    snapshot: Snapshot


@dataclass(frozen=True, slots=True, repr=False)
class WatchEvent:
    watch: str
    sequence: int
    snapshot: Snapshot


@dataclass(frozen=True, slots=True, repr=False)
class WatchEnd:
    watch: str
    code: str


# Client to engine


def request(request_id: int, operation: str, body: dict, seconds: float = REQUEST_SECONDS) -> str:
    """``seconds`` is the time that is left; the contract allows 1 to 5,000 ms."""
    return _text({
        "type": "request", "id": request_id, "op": operation,
        "timeoutMs": min(max(1, round(seconds * 1000)), REQUEST_SECONDS * 1000), "body": body,
    })


def watch_ack(watch: str, sequence: int) -> str:
    return _text({"type": "watchAck", "watchId": watch, "sequence": sequence})


def watch_close(watch: str) -> str:
    return _text({"type": "watchClose", "watchId": watch})


def command_body(command: Command) -> dict | Reply:
    """Return the body, or the engine's certain answer to a value it cannot take.

    An identifier and a position can come from a user. A wrong combination of
    fields is a mistake in our own code and raises ``ValueError``.
    """
    kind, identifier = command.kind, command.id
    position, instance = command.position_ms, command.track_instance
    given = (identifier is not None, position is not None, instance is not None)
    if kind == "volume" and not any(given) and _is_int(command.percent, 0, 100):
        return {"kind": kind, "percent": command.percent}
    if kind == "repeat" and not any(given) and _one_of(command.mode, _REPEAT):
        return {"kind": kind, "mode": command.mode}
    if kind == "shuffle" and not any(given) and type(command.on) is bool:
        return {"kind": kind, "on": command.on}
    if (command.percent, command.mode, command.on) != (None, None, None):
        raise ValueError
    if kind == "play" and given == (True, False, False):
        return {"kind": kind, "id": identifier} if _is_id(identifier) else Reply("rejected", "not_found")
    if kind == "seek" and given == (False, True, True):
        if not _is_int(instance, 1, _SAFE) or type(position) is not int:
            raise ValueError
        if not 0 <= position <= _WEEK_MS:
            return Reply("rejected", "invalid_position")
        return {"kind": kind, "positionMs": position, "trackInstance": instance}
    if kind in ("pause", "resume", "next", "previous", "stop", "cancelPreparing") and not any(given):
        return {"kind": kind}
    raise ValueError


def browse_body(identifier: str | None, cursor: str | None) -> dict | str:
    """Return the body, or the error code that a malformed value would get."""
    if identifier is None:
        if cursor is not None:
            raise ValueError
        return {}
    if not _is_id(identifier):
        return "not_found"
    if cursor is None:
        return {"id": identifier}
    return {"id": identifier, "cursor": cursor} if _is_id(cursor) else "cursor_expired"


# Engine to client


def message(
    raw: bytes, received: float, extras: frozenset[str] = frozenset(),
) -> Result | Failure | WatchEvent | WatchEnd:
    """Check one complete message. ``received`` is the loop time of its arrival."""
    try:
        body = client._json(raw)
    except (ValueError, TypeError, RecursionError):
        body = None  # Raise below, so that no context keeps the text.
    if body is None:
        raise client.ProtocolFailure
    kind = body.get("type")
    if kind == "result":
        _closed(body, {"type", "id", "body"})
        _need(_is_int(body["id"], 1, 2**32 - 1))
        # The limit of a snapshot is that of its whole message.
        inner = body["body"]
        _need(len(raw) <= SNAPSHOT_LIMIT or not (isinstance(inner, dict) and "snapshot" in inner))
        return Result(body["id"], inner)
    if kind == "error":
        code = body.get("code")
        waits = code in ("rate_limited", "unavailable")
        _closed(body, {"type", "id", "code"} | ({"retryAfterMs"} if waits else set()))
        _need(_is_int(body["id"], 1, 2**32 - 1) and _one_of(code, _ERRORS))
        if not waits:
            return Failure(body["id"], code, None)
        _need(_is_int(body["retryAfterMs"], 1, 86_400_000))
        return Failure(body["id"], code, body["retryAfterMs"] / 1000)
    if kind == "watchEvent":
        _closed(body, {"type", "watchId", "sequence", "snapshot"})
        _need(
            len(raw) <= SNAPSHOT_LIMIT and _is_id(body["watchId"])
            and _is_int(body["sequence"], 1, 2**32 - 1)
        )
        return WatchEvent(body["watchId"], body["sequence"], _snapshot(body["snapshot"], received, extras))
    if kind == "watchEnd":
        _closed(body, {"type", "watchId", "code"})
        _need(_is_id(body["watchId"]) and _one_of(body["code"], _END_CODES))
        return WatchEnd(body["watchId"], body["code"])
    raise client.ProtocolFailure


def watch_result(body: object, received: float, extras: frozenset[str] = frozenset()) -> WatchStart:
    _closed(body, {"watchId", "sequence", "snapshot"})
    _need(_is_id(body["watchId"]) and _is_int(body["sequence"], 0, 0))
    return WatchStart(body["watchId"], _snapshot(body["snapshot"], received, extras))


def command_result(body: object) -> Reply:
    _need(isinstance(body, dict))
    outcome = body.get("outcome")
    if outcome == "rejected":
        _closed(body, {"outcome", "reason"})
        _need(_one_of(body["reason"], _REASONS))
        return Reply("rejected", body["reason"])
    _closed(body, {"outcome"})
    _need(outcome in ("accepted", "unknown"))
    return Reply(outcome)


def failure(operation: str, value: Failure) -> Failure:
    """Refuse a base error that this operation can never have."""
    _need(value.code in _BROWSE_ERRORS if operation == BROWSE else value.code != "cursor_expired")
    return value


def page(body: object, asked: str | None) -> Page:
    """Check one page of the folder ``asked``; None is the library root."""
    _closed(body, {"id", "title", "items", "nextCursor", "truncated"})
    title, items, cursor = body["title"], body["items"], body["nextCursor"]
    _need(
        _is_id(body["id"]) and asked in (None, body["id"])
        and (title is None or (asked is not None and _is_title(title)))
        and isinstance(items, list) and len(items) <= 64
        and (cursor is None or (_is_id(cursor) and len(items) > 0))
        and type(body["truncated"]) is bool
    )
    result = []
    for item in items:
        _closed(item, {"id", "kind", "title"})
        _need(_is_id(item["id"]) and item["kind"] in ("folder", "track") and _is_title(item["title"]))
        result.append(Item(item["id"], item["kind"], item["title"]))
    _need(len({body["id"], *(item.id for item in result)}) == len(result) + 1)
    return Page(body["id"], title, tuple(result), cursor, body["truncated"])


def _snapshot(value: object, received: float, extras: frozenset[str]) -> Snapshot:
    _closed(value, {"state", "controlAllowed", "track", "queue", "skipped", "error"} | extras)
    _need("volume" not in extras or _is_int(value["volume"], 0, 100))
    state, error = value["state"], value["error"]
    _need(
        _one_of(state, frozenset(PlayerState)) and type(value["controlAllowed"]) is bool
        and (_one_of(error, _PLAYBACK_ERRORS) if state == "failed" else error is None)
    )
    track = queue = skipped = None
    if (raw := value["track"]) is not None:
        _closed(raw, {"trackInstance", "title", "positionMs", "sampleAgeMs", "durationMs"})
        _need(
            _is_int(raw["trackInstance"], 1, _SAFE) and _is_title(raw["title"])
            and _is_int(raw["positionMs"], 0, _WEEK_MS) and _is_int(raw["sampleAgeMs"], 0, 5000)
            and (raw["durationMs"] is None or _is_int(raw["durationMs"], 0, _WEEK_MS))
        )
        track = Track(
            raw["trackInstance"], raw["title"], raw["positionMs"], raw["sampleAgeMs"], raw["durationMs"],
        )
    if (raw := value["queue"]) is not None:
        _closed(raw, {"position", "length", "truncated"})
        _need(
            _is_int(raw["length"], 1, 1024) and _is_int(raw["position"], 1, raw["length"])
            and type(raw["truncated"]) is bool
        )
        queue = Queue(raw["position"], raw["length"], raw["truncated"])
    if (raw := value["skipped"]) is not None:
        _closed(raw, {"count", "lastTitle", "lastError"})
        _need(
            _is_int(raw["count"], 1, queue.length if queue else 1024)
            and _is_title(raw["lastTitle"]) and _one_of(raw["lastError"], _PLAYBACK_ERRORS)
        )
        skipped = Skipped(raw["count"], raw["lastTitle"], raw["lastError"])
    names = None
    if (raw := value.get("tags")) is not None:
        _closed(raw, {"title", "artist", "album"})
        _need(track is not None and all(name is None or _is_name(name, _TAG) for name in raw.values()))
        names = Tags(raw["title"], raw["artist"], raw["album"])
    preparing = None
    if (raw := value.get("preparing")) is not None:
        _closed(raw, {"id", "title", "state", "percent", "error"})
        doing = raw["state"]
        _need(
            _is_id(raw["id"]) and _is_title(raw["title"])
            and _one_of(doing, frozenset({"copying", "held", "ready", "failed"}))
            and (raw["percent"] is None or (doing in ("copying", "held") and _is_int(raw["percent"], 0, 100)))
            and (_one_of(raw["error"], _COPY_ERRORS) if doing == "failed" else raw["error"] is None)
        )
        preparing = Preparing(raw["id"], raw["title"], doing, raw["percent"], raw["error"])
    modes = None
    if "modes" in extras:
        _closed(raw := value["modes"], {"repeat", "shuffle", "applies"})
        _need(_one_of(raw["repeat"], _REPEAT) and type(raw["shuffle"]) is bool and type(raw["applies"]) is bool)
        modes = Modes(raw["repeat"], raw["shuffle"], raw["applies"])
    _need(track is not None or queue is None)
    if state != "failed":
        _need((track is None) == (state == "stopped"))
    return Snapshot(
        PlayerState(state), value["controlAllowed"], track, queue, skipped, error, received, value.get("volume"),
        names, preparing, modes,
    )


def _need(condition: bool) -> None:
    if not condition:
        raise client.ProtocolFailure


def _closed(value: object, fields: set[str]) -> None:
    _need(client._fields(value, fields))


def _one_of(value: object, names: frozenset[str]) -> bool:
    return isinstance(value, str) and value in names


def _is_int(value: object, low: int, high: int) -> bool:
    return type(value) is int and low <= value <= high


def _is_id(value: object) -> bool:
    return isinstance(value, str) and _ID.fullmatch(value) is not None


def _is_title(value: object) -> bool:
    return _is_name(value, _TITLE)


def _is_name(value: object, pattern: re.Pattern[str]) -> bool:
    return isinstance(value, str) and pattern.fullmatch(value) is not None and len(value.encode("utf-8")) <= 255


def _text(body: dict) -> str:
    return client._encode(body).decode("ascii")
