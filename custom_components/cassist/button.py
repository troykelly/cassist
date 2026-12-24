"""Cancel the copy of a book that must be there before it can play."""

from __future__ import annotations

from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from ._room_entity import RoomEntry, add_rooms
from ._room_status import CancelCopy
from ._router import Output

PARALLEL_UPDATES = 0


async def async_setup_entry(
    hass: HomeAssistant, entry: RoomEntry, async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    """Add one for each room."""
    add_rooms(entry, async_add_entities, lambda place: [CancelCopy(entry, place)] if isinstance(place, Output) else [])
