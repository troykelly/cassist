"""Diagnostics built only from named values that are safe to share.

Never add a title, an identifier, an address, a token or a whole object here.
"""

from __future__ import annotations

from typing import Any

from homeassistant.core import HomeAssistant
from homeassistant.util import dt as dt_util

from ._player_types import Snapshot
from .entity import PlayerEntry
from .errors import failure, skip_reason
from .sensor import status


async def async_get_config_entry_diagnostics(
    hass: HomeAssistant, entry: PlayerEntry
) -> dict[str, Any]:
    """Return the state of the connection and the player."""
    runtime = getattr(entry, "runtime_data", None)
    if not entry.data or runtime is None:
        return {"loaded": False}
    return {
        "loaded": True,
        "access": str(runtime.access),
        "status": status(runtime),
        "unconfirmed": runtime.unconfirmed,
        "approval_days_left": (runtime.expires - dt_util.utcnow()).days,
        "player": _player(runtime.snapshot),
    }


def _player(snapshot: Snapshot | None) -> dict[str, Any] | None:
    if snapshot is None:
        return None
    track, queue, skipped = snapshot.track, snapshot.queue, snapshot.skipped
    return {
        "state": str(snapshot.state),
        "control_allowed": snapshot.control_allowed,
        "volume": snapshot.volume,
        "repeat": snapshot.modes.repeat if snapshot.modes else None,
        "shuffle": snapshot.modes.shuffle if snapshot.modes else None,
        "failure": None if snapshot.error is None else failure(snapshot.error),
        "has_track": track is not None,
        "length_known": track is not None and track.duration_ms is not None,
        "sample_age_ms": track.sample_age_ms if track else None,
        "queue_position": queue.position if queue else None,
        "queue_length": queue.length if queue else None,
        "queue_cut": queue.truncated if queue else None,
        "copy": snapshot.preparing.state if snapshot.preparing else None,
        "skipped_count": skipped.count if skipped else 0,
        "last_skipped_reason": skip_reason(skipped.last_error) if skipped else None,
    }
