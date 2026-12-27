"""What all entities share: the device, pushed updates and who is calling."""

from __future__ import annotations

import time
from collections.abc import Hashable
from typing import TYPE_CHECKING

from homeassistant.core import Context, HomeAssistant, callback
from homeassistant.helpers.device_registry import DeviceInfo
from homeassistant.helpers.entity import Entity
from homeassistant.util.ulid import ulid_to_bytes_or_none

from .const import DOMAIN, PERSON_SECONDS

if TYPE_CHECKING:
    from homeassistant.config_entries import ConfigEntry

    from .runtime import PlayerRuntime

type PlayerEntry = ConfigEntry[PlayerRuntime]


async def is_person(hass: HomeAssistant, context: Context | None) -> bool:
    """Return whether a person clearly made this call just now.

    Anything unclear is not a person. A program that uses a person's access
    token looks like that person; Core does not say how a call came in.
    """
    if context is None or context.user_id is None or context.parent_id is not None:
        return False
    if (raw := ulid_to_bytes_or_none(context.id)) is None:
        return False
    # The first 48 bits of a ULID are its time in milliseconds.
    age = time.time() - int.from_bytes(raw[:6]) / 1000
    if not -0.001 <= age <= PERSON_SECONDS:
        return False
    user = await hass.auth.async_get_user(context.user_id)
    return user is not None and user.is_active and not user.system_generated


class CassistEntity(Entity):
    """An entity that shows the runtime, and writes only what changed."""

    _attr_has_entity_name = True
    _attr_should_poll = False

    def __init__(self, entry: PlayerEntry, key: str) -> None:
        self._runtime = entry.runtime_data
        self._attr_translation_key = key
        self._attr_unique_id = f"{entry.unique_id}_{key}"
        self._attr_device_info = DeviceInfo(
            identifiers={(DOMAIN, entry.unique_id)}, translation_key="player"
        )
        self._shown = self._read()

    def _read(self) -> Hashable:
        """Take over the runtime's values; return what tells them apart."""
        raise NotImplementedError

    async def async_added_to_hass(self) -> None:
        """Listen to the runtime. Core writes the first state after this."""
        self.async_on_remove(self._runtime.subscribe(self._changed))
        self._shown = self._read()

    @callback
    def _changed(self) -> None:
        shown = self._read()
        if shown != self._shown:
            self._shown = shown
            self.async_write_ha_state()
