"""What the entities of a room or a group share."""

from __future__ import annotations

from collections.abc import Callable, Hashable, Iterable
from typing import TYPE_CHECKING

from homeassistant.core import callback
from homeassistant.helpers.device_registry import DeviceInfo
from homeassistant.helpers.entity import Entity
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from ._router import Group, Output, Room
from ._router_wire import Done, Refusal
from .const import DOMAIN
from .errors import refusal_error
from .runtime import Access

if TYPE_CHECKING:
    from homeassistant.config_entries import ConfigEntry

    from ._router_runtime import RouterRuntime

type RoomEntry = ConfigEntry[RouterRuntime]


@callback
def add_rooms(
    entry: RoomEntry, add: AddConfigEntryEntitiesCallback, make: Callable[[Output | Group], Iterable[Entity]],
) -> None:
    """Add the entities of all rooms and groups, now and whenever the engine shows a new one.

    Those of one that is gone stay, and are unavailable: areas and automations use them.
    """
    runtime, known = entry.runtime_data, set()

    @callback
    def look() -> None:
        lists = runtime.router.lists
        new = [place for place in (*lists.outputs.values(), *lists.groups.values()) if place.id not in known]
        if new:
            known.update(place.id for place in new)
            add([entity for place in new for entity in make(place)])

    look()
    entry.async_on_unload(runtime.subscribe(look))


class RoomEntity(Entity):
    """It is told only when its room may look different, and writes only what does."""

    _attr_has_entity_name = True
    _attr_should_poll = False

    def __init__(self, entry: RoomEntry, place: Output | Group, key: str | None = None) -> None:
        self._runtime = entry.runtime_data
        self._id = place.id
        name = f"{entry.unique_id}_{place.id}"
        self._attr_unique_id = name if key is None else f"{name}_{key}"
        if key is not None:
            self._attr_translation_key = key
        self._attr_device_info = DeviceInfo(identifiers={(DOMAIN, name)}, name=place.name, manufacturer="Cassist")
        if self._runtime.device is not None:
            self._attr_device_info["via_device_id"] = self._runtime.device
        self._shown = self._read()

    def _read(self) -> Hashable:
        """Take over what the lists say; return what tells it apart."""
        raise NotImplementedError

    def _now(self) -> Room | None:
        """The room, or None without a connection or if the engine does not know it any more."""
        return self._runtime.router.room(self._id) if self._runtime.access is Access.LIVE else None

    async def async_added_to_hass(self) -> None:
        """Core writes the first state after this."""
        self.async_on_remove(self._runtime.subscribe_room(self._id, self._changed))
        self._shown = self._read()

    @callback
    def _changed(self) -> None:
        shown = self._read()
        if shown != self._shown:
            self._shown = shown
            self.async_write_ha_state()


def checked(found: Done | Refusal) -> Done:
    """Return the outcome, or raise the error for a refusal."""
    if isinstance(found, Refusal):
        raise refusal_error(found.code)
    return found
