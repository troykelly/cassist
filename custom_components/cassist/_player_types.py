"""Values shared by the local-player modules; no Home Assistant import.

Titles and identifiers use ``field(repr=False)``, so that no log can show them.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from enum import StrEnum
from typing import Literal

from .client import ClientError


class PlayerState(StrEnum):
    STOPPED = "stopped"
    PLAYING = "playing"
    PAUSED = "paused"
    FAILED = "failed"


@dataclass(frozen=True, slots=True)
class Track:
    instance: int
    title: str = field(repr=False)
    position_ms: int
    sample_age_ms: int
    duration_ms: int | None


@dataclass(frozen=True, slots=True)
class Tags:
    """What the file says about itself."""

    title: str | None = field(repr=False)
    artist: str | None = field(repr=False)
    album: str | None = field(repr=False)


@dataclass(frozen=True, slots=True)
class Preparing:
    """An item of a music server that is copied before it plays."""

    id: str = field(repr=False)
    title: str = field(repr=False)
    state: Literal["copying", "held", "ready", "failed"]
    percent: int | None
    error: str | None


@dataclass(frozen=True, slots=True)
class Modes:
    repeat: Literal["off", "all", "one"]
    shuffle: bool
    applies: bool  # not to a whole book


@dataclass(frozen=True, slots=True)
class Queue:
    position: int
    length: int
    truncated: bool


@dataclass(frozen=True, slots=True)
class Skipped:
    count: int
    last_title: str = field(repr=False)
    last_error: str


@dataclass(frozen=True, slots=True)
class Snapshot:
    state: PlayerState
    control_allowed: bool
    track: Track | None
    queue: Queue | None
    skipped: Skipped | None
    error: str | None
    received: float  # loop.time() when the message arrived
    volume: int | None = None  # 0 to 100; None if the player has no volume for us
    tags: Tags | None = None
    preparing: Preparing | None = None
    modes: Modes | None = None  # None if the player has none for us


@dataclass(frozen=True, slots=True)
class Item:
    id: str = field(repr=False)
    kind: str  # folder or track; a newer player can have others
    title: str = field(repr=False)
    lasting: bool = False  # its id may be stored


@dataclass(frozen=True, slots=True)
class Page:
    id: str = field(repr=False)
    title: str | None = field(repr=False)
    items: tuple[Item, ...]
    next_cursor: str | None = field(repr=False)
    truncated: bool


@dataclass(frozen=True, slots=True)
class Command:
    kind: Literal["play", "pause", "resume", "next", "previous", "stop", "seek", "volume", "cancelPreparing", "repeat", "shuffle"]
    id: str | None = field(default=None, repr=False)  # play
    position_ms: int | None = None  # seek
    track_instance: int | None = None  # seek
    percent: int | None = None  # volume
    mode: str | None = None  # repeat
    on: bool | None = None  # shuffle


@dataclass(frozen=True, slots=True)
class Reply:
    """accepted; rejected(code = reason); error(code = base error); unknown; not_sent."""

    outcome: Literal["accepted", "rejected", "error", "unknown", "not_sent"]
    code: str | None = None


class NotNegotiated(ClientError):
    """The upgrade worked, but without our echo."""


class RequestFailed(ClientError):
    """A watch or browse failed with a base error code, or with "lost"."""

    def __init__(self, code: str, retry_after: float | None = None) -> None:
        super().__init__(code)
        self.code = code
        self.retry_after = retry_after


class Refused(Exception):
    """Runtime to entity: not sent, by our own rule."""

    def __init__(self, key: str) -> None:
        super().__init__(key)
        self.key = key  # under `exceptions` in strings.json
