"""Core loads the real manifest, entry and platforms, over a synthetic runtime.

Needs pytest-homeassistant-custom-component, so it runs only in that profile.
"""

from unittest.mock import patch

import pytest
from homeassistant.components import repairs
from homeassistant.config_entries import ConfigEntryState
from homeassistant.const import Platform
from homeassistant.core import Context
from homeassistant.exceptions import HomeAssistantError
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er
from pytest_homeassistant_custom_component.common import MockConfigEntry

from custom_components.cassist.tests.player_fixture import DOMAIN, UNIQUE_ID
from custom_components.cassist.tests.test_room_player import FILES, KITCHEN, Rooms

PLATFORMS = [Platform.BINARY_SENSOR, Platform.BUTTON, Platform.MEDIA_PLAYER, Platform.SENSOR]
PLAYER, STATUS = "media_player.synthetic_kitchen", "sensor.cassist_player_status"


async def test_entry_device_entities_and_unload(
    hass, enable_custom_integrations, hass_admin_user
):
    runtime = Rooms()
    runtime.show((FILES, "out-kitchen"), outputs=(KITCHEN,))

    async def set_up(hass, entry):
        entry.runtime_data = runtime
        runtime.device = dr.async_get(hass).async_get_or_create(
            config_entry_id=entry.entry_id, identifiers={(DOMAIN, UNIQUE_ID)}, name=entry.title).id
        await hass.config_entries.async_forward_entry_setups(entry, PLATFORMS)
        return True

    async def unload(hass, entry):
        return await hass.config_entries.async_unload_platforms(entry, PLATFORMS)

    entry = MockConfigEntry(
        domain=DOMAIN, unique_id=UNIQUE_ID, title="Cassist player",
        data={"pairing": "synthetic-handle"},
    )
    entry.add_to_hass(hass)
    with (
        patch("custom_components.cassist.async_setup_entry", set_up),
        patch("custom_components.cassist.async_unload_entry", unload),
    ):
        assert await hass.config_entries.async_setup(entry.entry_id)
        await hass.async_block_till_done()
        assert entry.state is ConfigEntryState.LOADED
        assert repairs.DOMAIN in hass.config.components

        entities = er.async_entries_for_config_entry(er.async_get(hass), entry.entry_id)
        assert {item.entity_id for item in entities} == {
            PLAYER, STATUS, "sensor.synthetic_kitchen_status", "binary_sensor.synthetic_kitchen_problem",
            "button.synthetic_kitchen_cancel_copy"}
        assert hass.states.get(PLAYER).name == "Synthetic kitchen"
        assert hass.states.get(STATUS).state == "working"
        devices = {device.name: device for device in dr.async_entries_for_config_entry(dr.async_get(hass), entry.entry_id)}
        assert devices.keys() == {"Cassist player", "Synthetic kitchen"}
        assert devices["Synthetic kitchen"].via_device_id == devices["Cassist player"].id

        # A real user of Core chooses from the library, and a call without one may not.
        choice = {"entity_id": PLAYER, "media_content_type": "music", "media_content_id": "cassist:start-1:track:t-1"}
        await hass.services.async_call(
            "media_player", "play_media", choice, blocking=True, context=Context(user_id=hass_admin_user.id))
        assert runtime.done.pop()[0] == "playHere"
        with pytest.raises(HomeAssistantError):
            await hass.services.async_call("media_player", "play_media", choice, blocking=True, context=Context())
        assert runtime.done == []

        assert await hass.config_entries.async_unload(entry.entry_id)
        await hass.async_block_till_done()
        assert runtime.listeners == []
        assert not any(runtime.rooms.values())
        assert hass.states.get(PLAYER).state == "unavailable"
