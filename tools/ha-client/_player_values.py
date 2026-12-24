# Goes together with the old player protocol of the engine.
"""Values of the old player protocol, which Home Assistant speaks no more."""

from __future__ import annotations

from dataclasses import dataclass, field
from enum import StrEnum
from typing import Literal

from custom_components.cassist._player_types import Modes, Preparing, Queue, Skipped, Tags, Track


class PlayerState(StrEnum):
    STOPPED = "stopped"
    PLAYING = "playing"
    PAUSED = "paused"
    FAILED = "failed"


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
