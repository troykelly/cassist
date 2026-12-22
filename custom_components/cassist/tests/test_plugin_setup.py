"""Core loads the real manifest, entry and platforms, over a synthetic runtime.

Needs pytest-homeassistant-custom-component, so it runs only in that profile.
"""

from importlib.util import find_spec
from types import ModuleType
from unittest.mock import patch

from homeassistant.components import repairs
from homeassistant.config_entries import HANDLERS, ConfigEntryState, ConfigFlow
from homeassistant.const import Platform
from homeassistant.core import Context
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er
from homeassistant.loader import DATA_COMPONENTS
from pytest_homeassistant_custom_component.common import MockConfigEntry

from custom_components.cassist.tests.player_fixture import (
    APPROVAL,
    DOMAIN,
    PLAYER,
    STATUS,
    UNIQUE_ID,
    SyntheticRuntime,
    snapshot,
)

PLATFORMS = [Platform.MEDIA_PLAYER, Platform.SENSOR]


async def test_entry_device_entities_and_unload(
    hass, enable_custom_integrations, hass_admin_user, monkeypatch
):
    runtime = SyntheticRuntime()
    runtime.snapshot = snapshot()

    async def set_up(hass, entry):
        entry.runtime_data = runtime
        await hass.config_entries.async_forward_entry_setups(entry, PLATFORMS)
        return True

    async def unload(hass, entry):
        return await hass.config_entries.async_unload_platforms(entry, PLATFORMS)

    entry = MockConfigEntry(
        domain=DOMAIN, unique_id=UNIQUE_ID, title="Cassist player",
        data={"pairing": "synthetic-handle"},
    )
    entry.add_to_hass(hass)
    if find_spec("custom_components.cassist.config_flow") is None:
        # Until job B is merged. Core only needs the handler to exist.
        hass.data[DATA_COMPONENTS][f"{DOMAIN}.config_flow"] = ModuleType("synthetic")
        monkeypatch.setitem(HANDLERS, DOMAIN, ConfigFlow)
    with (
        patch("custom_components.cassist.async_setup_entry", set_up),
        patch("custom_components.cassist.async_unload_entry", unload),
    ):
        assert await hass.config_entries.async_setup(entry.entry_id)
        await hass.async_block_till_done()
        assert entry.state is ConfigEntryState.LOADED
        assert repairs.DOMAIN in hass.config.components

        entities = er.async_entries_for_config_entry(er.async_get(hass), entry.entry_id)
        assert {item.entity_id for item in entities} == {PLAYER, STATUS, APPROVAL}
        assert hass.states.get(PLAYER).name == "Cassist player"
        assert hass.states.get(STATUS).state == "working"
        (device,) = dr.async_entries_for_config_entry(dr.async_get(hass), entry.entry_id)
        assert device.identifiers == {(DOMAIN, UNIQUE_ID)}
        assert device.name == "Cassist player"

        # A real user of Core, and a call without one.
        for context, person in ((Context(user_id=hass_admin_user.id), True), (Context(), False)):
            await hass.services.async_call(
                "media_player", "media_stop", {"entity_id": PLAYER},
                blocking=True, context=context,
            )
            assert runtime.commands.pop()[1] is person

        assert await hass.config_entries.async_unload(entry.entry_id)
        await hass.async_block_till_done()
        assert runtime.listeners == []
        assert hass.states.get(PLAYER).state == "unavailable"
