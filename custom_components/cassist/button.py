"""One button: do not wait for the item that is copied, and leave the music alone."""

from __future__ import annotations

from collections.abc import Hashable

from homeassistant.components.button import ButtonEntity
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from ._player_types import Command, Refused, Reply
from ._room_entity import RoomEntry, add_rooms
from ._room_status import CancelCopy
from ._router import Output
from .entity import CassistEntity, PlayerEntry, is_person
from .errors import command_error, refused
from .runtime import Access

PARALLEL_UPDATES = 0


async def async_setup_entry(
    hass: HomeAssistant, entry: RoomEntry, async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    """Add one for each room."""
    add_rooms(entry, async_add_entities, lambda place: [CancelCopy(entry, place)] if isinstance(place, Output) else [])


async def async_setup_old(
    hass: HomeAssistant,
    entry: PlayerEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    """Add the button."""
    async_add_entities([CancelCopyButton(entry)])


class CancelCopyButton(CassistEntity, ButtonEntity):
    """The media player's card has no Stop while nothing plays yet."""

    def __init__(self, entry: PlayerEntry) -> None:
        super().__init__(entry, "cancel_copy")

    def _read(self) -> Hashable:
        snapshot = self._runtime.snapshot
        self._attr_available = (
            self._runtime.access is Access.LIVE
            and snapshot is not None
            and snapshot.control_allowed
            and snapshot.preparing is not None
        )
        return self._attr_available

    async def async_press(self) -> None:
        """Cancel the copy, or put away a finished or failed one."""
        person = await is_person(self.hass, self._context)
        try:
            reply = await self._runtime.command(Command("cancelPreparing"), person=person)
        except Refused as err:
            failed = refused(err)
        else:
            # It began to play, or somebody else was quicker: nothing waits any more.
            gone = reply == Reply("rejected", "not_active")
            failed = None if gone else command_error(reply)
        if failed is not None:
            raise failed from None
