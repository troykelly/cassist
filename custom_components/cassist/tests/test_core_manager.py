"""Test the real Core manager with a private, filesystem-loaded Cassist copy."""

import asyncio
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from types import MappingProxyType
from unittest.mock import patch

from homeassistant import loader
from homeassistant.config_entries import (
    SOURCE_USER,
    ConfigEntries,
    ConfigEntry,
    ConfigEntryState,
)
from homeassistant.core import HomeAssistant
from homeassistant.data_entry_flow import FlowResultType
from homeassistant.helpers import (
    device_registry,
    entity_registry,
    frame,
    issue_registry,
    translation,
)

DOMAIN = "cassist"
HANDLE = "synthetic-manager-volatile-handle"
TITLE = "Synthetic Cassist manager fixture"
AUTH_REQUIRED = "Fresh Cassist approval is required"
SOURCE = Path(__file__).resolve().parents[1]
FIXTURE_FLOW = '''\
from homeassistant.config_entries import ConfigFlow


class FixtureFlow(ConfigFlow, domain="cassist"):
    async def async_step_user(self, user_input=None):
        return self.async_create_entry(title="Synthetic Cassist manager fixture", data={})
'''


class AbsentCredential:
    def __init__(self):
        self.loads = []

    async def load(self, handle):
        self.loads.append(handle)

    async def save(self, credentials):
        raise AssertionError("entry setup must not save credentials")


class CoreManagerTest(unittest.TestCase):
    def test_cold_add_failed_publication_reload_and_remove_across_restart(self):
        # Run this suite in a fresh interpreter: the installed fixture, not the
        # checkout's previously imported package, must be resolved by Core.
        self.assertNotIn("custom_components", sys.modules)
        with tempfile.TemporaryDirectory() as scratch:
            config = Path(scratch)
            self.stage_component(config)
            with patch("asyncio.open_connection", side_effect=AssertionError("unexpected engine dial")) as dial:
                entry_id = asyncio.run(self.exercise_publication(config))
                self.assert_disk_entry(config, entry_id)
                asyncio.run(self.exercise_restart(config, entry_id))
                dial.assert_not_called()
            self.assertEqual(self.disk_entries(config), [])

    @staticmethod
    def stage_component(config):
        target = config / "custom_components" / DOMAIN
        target.mkdir(parents=True)
        (target.parent / "__init__.py").touch()
        for name in ("__init__.py", "_entry.py", "client.py", "_local_transport.py"):
            shutil.copyfile(SOURCE / name, target / name)
        (target / "manifest.json").write_text(json.dumps({
            "domain": DOMAIN, "name": TITLE, "version": "0.0.0",
            "config_flow": True, "import_executor": True,
        }), encoding="utf-8")
        (target / "config_flow.py").write_text(FIXTURE_FLOW, encoding="utf-8")

    @staticmethod
    async def make_core(config):
        hass = HomeAssistant(str(config))
        try:
            hass.config.skip_pip = True
            loader.async_setup(hass)
            hass.config_entries = ConfigEntries(hass, {})
            # Match the relevant Core bootstrap prerequisites on both pins.
            frame.async_setup(hass)
            translation.async_setup(hass)
            device_registry.async_setup(hass)
            await issue_registry.async_load(hass)
            await hass.config_entries.async_initialize()
            await device_registry.async_load(hass)
            await entity_registry.async_load(hass)
        except BaseException:
            await hass.async_stop(force=True)
            raise
        return hass

    async def exercise_publication(self, config):
        hass = await self.make_core(config)
        try:
            manager = hass.config_entries
            integration = await loader.async_get_integration(hass, DOMAIN)
            self.assertEqual(integration.file_path, config / "custom_components" / DOMAIN)
            self.assertNotIn(DOMAIN, hass.config.components)
            hooks = await integration.async_get_component()
            lifecycle = await hass.async_add_import_executor_job(hooks._entry_module)
            store = AbsentCredential()
            entry = ConfigEntry(
                data={}, discovery_keys=MappingProxyType({}), domain=DOMAIN, minor_version=1,
                options={}, source=SOURCE_USER, subentries_data=None, title=TITLE,
                unique_id=None, version=1,
            )

            # Same object and HA, but cold bootstrap runs setup on a different
            # Core task. It must not get as far as the credential store.
            with lifecycle.explicit_entry_verification(hass, entry, HANDLE, store):
                await manager.async_add(entry)
            self.assertIn(DOMAIN, hass.config.components)
            self.assertIs(manager.async_get_entry(entry.entry_id), entry)
            self.assertEqual(store.loads, [])
            await self.assert_inert(hass, entry)

            # A warm explicit reload can reach the real client on the owning
            # task, but an absent credential still fails closed before the dial.
            with lifecycle.explicit_entry_verification(hass, entry, HANDLE, store):
                self.assertFalse(await manager.async_reload(entry.entry_id))
            self.assertEqual(store.loads, [HANDLE])
            self.assertFalse(await manager.async_reload(entry.entry_id))
            self.assertEqual(store.loads, [HANDLE])
            await self.assert_inert(hass, entry)
            await self.remove(hass, entry.entry_id)

            # Native CREATE_ENTRY does not roll back on a setup error. No flow
            # step fabricates authority or wraps the Core-created entry.
            result = await manager.flow.async_init(DOMAIN, context={"source": SOURCE_USER})
            self.assertIs(result["type"], FlowResultType.CREATE_ENTRY)
            entry = result["result"]
            self.assertIs(manager.async_get_entry(entry.entry_id), entry)
            await self.assert_inert(hass, entry)
            return entry.entry_id
        finally:
            # Core emits FINAL_WRITE and flushes pending entry storage itself.
            await hass.async_stop(force=True)

    async def exercise_restart(self, config, entry_id):
        hass = await self.make_core(config)
        try:
            self.assertNotIn(DOMAIN, hass.config.components)
            manager = hass.config_entries
            entry = manager.async_get_known_entry(entry_id)
            self.assertIs(entry.state, ConfigEntryState.NOT_LOADED)
            self.assertFalse(await manager.async_setup(entry_id))
            self.assertIn(DOMAIN, hass.config.components)
            await self.assert_inert(hass, entry)
            self.assertFalse(await manager.async_reload(entry_id))
            await self.assert_inert(hass, entry)
            await self.remove(hass, entry_id)
        finally:
            await hass.async_stop(force=True)

    async def assert_inert(self, hass, entry):
        await hass.async_block_till_done()
        self.assertIs(entry.state, ConfigEntryState.SETUP_ERROR)
        self.assertEqual(entry.reason, AUTH_REQUIRED)
        self.assertFalse(entry.data or entry.options or entry.subentries)
        self.assertFalse(hasattr(entry, "runtime_data"))
        self.assertEqual(hass.config_entries.flow.async_progress_by_handler(DOMAIN), [])
        self.assertFalse(device_registry.async_get(hass).devices)
        self.assertFalse(entity_registry.async_get(hass).entities)
        self.assertFalse(hass.states.async_entity_ids())
        self.assertNotIn(DOMAIN, hass.services.async_services())

    async def remove(self, hass, entry_id):
        manager = hass.config_entries
        self.assertEqual(await manager.async_remove(entry_id), {"require_restart": False})
        self.assertIsNone(manager.async_get_entry(entry_id))
        self.assertEqual(manager.async_entries(DOMAIN), [])

    @staticmethod
    def disk_entries(config):
        storage = config / ".storage" / "core.config_entries"
        return json.loads(storage.read_text(encoding="utf-8"))["data"]["entries"]

    def assert_disk_entry(self, config, entry_id):
        entry, = self.disk_entries(config)
        self.assertEqual(entry["entry_id"], entry_id)
        self.assertEqual(entry["domain"], DOMAIN)
        self.assertEqual(entry["title"], TITLE)
        self.assertEqual(entry["source"], SOURCE_USER)
        self.assertIsNone(entry["unique_id"])
        self.assertEqual(entry["data"], {})
        self.assertEqual(entry["options"], {})
        self.assertFalse(entry["subentries"] or entry["discovery_keys"])
        self.assertNotIn("runtime_data", entry)
        for path in (config / ".storage").iterdir():
            self.assertNotIn(HANDLE.encode(), path.read_bytes())


if __name__ == "__main__":
    result = unittest.main(exit=False).result
    if result.testsRun != 1 or not result.wasSuccessful() or result.skipped or result.expectedFailures:
        raise SystemExit(1)
