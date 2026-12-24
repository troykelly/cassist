"""What the engine and each room say in words."""

from __future__ import annotations

from homeassistant.components.sensor import SensorDeviceClass, SensorEntity
from homeassistant.const import EntityCategory
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers.device_registry import DeviceInfo
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from ._room_entity import RoomEntry, add_rooms
from ._room_status import RoomStatus
from ._router import Output
from .const import DOMAIN
from .runtime import Access

PARALLEL_UPDATES = 0
_ENDED = {
    Access.REMOVED: "pair_again",
    Access.NOT_CONFIRMED: "not_confirmed",
    Access.UPDATE_NEEDED: "update_needed",
    Access.NO_ANSWER: "no_answer",
}

ENGINE_STATUSES = ["working", "view_only", "checking", "reconnecting", *_ENDED.values()]


async def async_setup_entry(
    hass: HomeAssistant, entry: RoomEntry, async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    """Add one for the engine and one for each room."""
    async_add_entities([EngineStatus(entry)])
    add_rooms(entry, async_add_entities, lambda place: [RoomStatus(entry, place)] if isinstance(place, Output) else [])


class EngineStatus(SensorEntity):
    """How Home Assistant stands with this engine. It stays available without a connection."""

    _attr_has_entity_name = True
    _attr_should_poll = False
    _attr_translation_key = "status"
    _attr_device_class = SensorDeviceClass.ENUM
    _attr_entity_category = EntityCategory.DIAGNOSTIC
    _attr_options = ENGINE_STATUSES

    def __init__(self, entry: RoomEntry) -> None:
        self._runtime = entry.runtime_data
        self._attr_unique_id = f"{entry.unique_id}_status"
        self._attr_device_info = DeviceInfo(identifiers={(DOMAIN, entry.unique_id)})
        self._attr_native_value = self._read()

    def _read(self) -> str:
        if self._runtime.checking:
            return "checking"
        if self._runtime.access is Access.LIVE:
            return "view_only" if self._runtime.view_only else "working"
        return _ENDED.get(self._runtime.access, "reconnecting")

    async def async_added_to_hass(self) -> None:
        """Core writes the first state after this."""
        self.async_on_remove(self._runtime.subscribe(self._changed))
        self._attr_native_value = self._read()

    @callback
    def _changed(self) -> None:
        if (now := self._read()) != self._attr_native_value:
            self._attr_native_value = now
            self.async_write_ha_state()
