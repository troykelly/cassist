"""A real Core with our entities on it, over a synthetic runtime.

The runtime here is a stand-in: it records calls and returns what a test asks
for. It proves nothing about the connection or the engine.
"""

import tempfile
import unittest
from pathlib import Path
from types import MappingProxyType, SimpleNamespace
from unittest.mock import AsyncMock, Mock

from homeassistant import loader
from homeassistant.auth.models import User
from homeassistant.config_entries import ConfigEntry
from homeassistant.core import HomeAssistant
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er
from homeassistant.helpers import translation

from custom_components import cassist

DOMAIN = "cassist"
UNIQUE_ID = "p" * 43
PERSON = "synthetic-person"
MACHINE = "synthetic-machine"
FORMER = "synthetic-former-person"


class PlayerCase(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.hass = HomeAssistant(self.enterContext(tempfile.TemporaryDirectory()))
        self.addAsyncCleanup(self.hass.async_stop, force=True)
        loader.async_setup(self.hass)
        translation.async_setup(self.hass)
        self.hass.http = Mock()
        self.hass.config_entries = Mock(async_wait_initialized=AsyncMock())
        users = {
            id: User(
                name=id, perm_lookup=None, id=id, is_owner=True, is_active=id != FORMER,
                system_generated=id == MACHINE,
            )
            for id in (PERSON, MACHINE, FORMER)
        }

        async def get_user(user_id):
            return users.get(user_id)

        self.hass.auth = SimpleNamespace(async_get_user=get_user)
        for registry in (dr, er):
            if registry is dr:
                registry.async_setup(self.hass)
            await registry.async_load(self.hass)
        source = Path(cassist.__file__).parent
        integration = loader.Integration(
            self.hass, cassist.__name__, source,
            {"domain": DOMAIN, "name": "Cassist", "version": "0.0.0"},
            {path.name for path in source.iterdir()},
        )
        self.hass.data[loader.DATA_INTEGRATIONS][DOMAIN] = integration
        self.hass.data[loader.DATA_COMPONENTS][DOMAIN] = cassist
        self.hass.config.components.add(DOMAIN)
        await translation.async_load_integrations(self.hass, {DOMAIN})
        self.entry = ConfigEntry(
            data={"pairing": "synthetic-handle"},
            discovery_keys=MappingProxyType({}), domain=DOMAIN, minor_version=1,
            options={}, source="user", subentries_data=None, title="Cassist player",
            unique_id=UNIQUE_ID, version=1,
        )
        self.hass.config_entries.async_get_entry.return_value = self.entry

    async def add(self, component):
        await component.async_setup(self.hass, {})
        await component.async_setup_entry(self.hass, self.entry)
        await self.hass.async_block_till_done()

    def state(self, entity_id):
        return self.hass.states.get(entity_id)
