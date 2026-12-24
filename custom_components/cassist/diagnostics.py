"""Diagnostics: only a fixed list of facts, never everything minus some fields.

Core adds its own data, including an unsalted SHA-256 of the unique ID, the
player's lasting public key.
"""

from __future__ import annotations

from collections import Counter
from typing import Any

from homeassistant.core import HomeAssistant

from ._room_entity import RoomEntry


async def async_get_config_entry_diagnostics(hass: HomeAssistant, entry: RoomEntry) -> dict[str, Any]:
    """Return what helps with a report: counts and words, without names, IDs, addresses or keys."""
    runtime = getattr(entry, "runtime_data", None)
    if runtime is None:  # an entry that never loaded
        return {"loaded": False}
    lists = runtime.router.lists

    def count(things: Any, *names: str) -> dict[str, int]:
        return dict(Counter(" ".join(str(getattr(thing, name)) for name in names) for thing in things.values()))

    return {
        "loaded": True,
        "access": runtime.access.value,
        "view_only": runtime.view_only,
        "unsure": runtime.unsure,
        "inputs": count(lists.inputs, "kind", "state", "reason", "health"),
        "mixes": count(lists.buses, "state", "reason"),
        "rooms": count(lists.outputs, "kind", "available", "connection", "reason", "sync", "health"),
        "groups": len(lists.groups),
        "routes": count(lists.routes, "state", "reason"),
    }
