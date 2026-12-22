"""Test the real Core manager with a private, filesystem-loaded Cassist copy."""

import asyncio
import hashlib
import json
import runpy
import shutil
import sys
import tempfile
import time
import unittest
from dataclasses import replace
from pathlib import Path
from types import MappingProxyType
from unittest.mock import patch

from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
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
from wsproto import ConnectionType, WSConnection, events

DOMAIN = "cassist"
HANDLE = "synthetic-manager-volatile-handle"
TITLE = "Synthetic Cassist manager fixture"
APPROVAL_REQUIRED = "Cassist setup was not explicitly approved"
AUTH_REQUIRED = "Fresh Cassist approval is required"
VERIFICATION_FAILED = "Cassist verification failed"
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


class VolatileCredential(AbsentCredential):
    def __init__(self, record):
        super().__init__()
        self.record = record

    async def load(self, handle):
        await super().load(handle)
        return self.record if handle == HANDLE else None


class CapabilityPeer(asyncio.Protocol):
    """Observe actual TLS plaintext events, including close before a reset."""

    def __init__(self, test, token, hello, body, *, denial=None, hold=False):
        self.test = test
        self.token = token
        self.hello = hello
        self.body = body
        self.denial = denial
        self.hold = hold
        self.wire = WSConnection(ConnectionType.SERVER)
        self.closed = asyncio.get_running_loop().create_future()
        self.ready = asyncio.Event()
        self.requests = []
        self.close_code = None
        self.upgraded = False
        self.extra_bytes = 0
        self.transport = None
        self.message = ""

    def connection_made(self, transport):
        self.transport = transport

    def data_received(self, data):
        if self.upgraded and (self.denial is not None or self.hold):
            self.extra_bytes += len(data)
            return
        try:
            self.wire.receive_data(data)
            for event in self.wire.events():
                self.receive(event)
        except Exception as error:  # noqa: BLE001 - transfer callback failure to the test task
            if not self.closed.done():
                self.closed.set_exception(error)
            self.transport.abort()

    def receive(self, event):
        test = self.test
        if isinstance(event, events.Request):
            test.assertFalse(self.upgraded)
            test.assertEqual(event.target, "/v1/app")
            test.assertEqual(event.subprotocols, ["cassist.app.v1"])
            headers = dict(event.extra_headers)
            test.assertTrue(headers.get(b"authorization") == f"Bearer {self.token}".encode("ascii"))
            test.assertFalse({b"cookie", b"origin", b"sec-websocket-extensions"} & headers.keys())
            self.upgraded = True
            if self.denial is not None:
                self.transport.write(self.denial)
            elif not self.hold:
                self.transport.write(
                    self.wire.send(events.AcceptConnection(subprotocol="cassist.app.v1"))
                    + self.wire.send(events.TextMessage(data=json.dumps(self.hello)))
                )
            self.ready.set()
        elif isinstance(event, events.TextMessage):
            test.assertTrue(self.upgraded)
            test.assertFalse(self.requests)
            self.message += event.data
            test.assertLessEqual(len(self.message), 1024)
            if event.message_finished:
                request = json.loads(self.message)
                request_id = request.get("id")
                test.assertIs(type(request_id), int)
                test.assertGreaterEqual(request_id, 1)
                test.assertLess(request_id, 2**32)
                test.assertEqual(request, {
                    "type": "request", "id": request_id, "op": "engine.capabilities", "timeoutMs": 5000, "body": {},
                })
                self.requests.append(request)
                self.transport.write(self.wire.send(events.TextMessage(data=json.dumps({
                    "type": "result", "id": request_id, "body": self.body,
                }))))
        elif isinstance(event, events.CloseConnection):
            test.assertEqual(len(self.requests), 1)
            test.assertIsNone(self.close_code)
            self.close_code = event.code
        else:
            test.fail("unexpected synthetic peer event")

    def connection_lost(self, error):
        if not self.closed.done():
            self.closed.set_result(None)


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

    def test_warm_approved_tls_load_and_unload(self):
        self.assertNotIn("custom_components", sys.modules)
        # -I omits the test directory from sys.path. Load only the known
        # fixture file, without importing the checkout's Cassist package.
        fixture = runpy.run_path(str(Path(__file__).with_name("loopback_fixture.py")))
        with tempfile.TemporaryDirectory() as scratch:
            config = Path(scratch)
            self.stage_component(config)
            entry_id, markers = asyncio.run(self.exercise_tls(config, fixture))
            self.assert_disk_entry(config, entry_id)
            self.assert_no_storage_material(config, markers)
            with patch("asyncio.open_connection", side_effect=AssertionError("unexpected engine dial")) as dial:
                asyncio.run(self.exercise_restart(config, entry_id))
                dial.assert_not_called()
            self.assertEqual(self.disk_entries(config), [])

    async def exercise_tls(self, config, fixture):
        hass = await self.make_core(config)
        try:
            integration = await loader.async_get_integration(hass, DOMAIN)
            self.assertEqual(integration.file_path, config / "custom_components" / DOMAIN)
            hooks = await integration.async_get_component()
            lifecycle = await hass.async_add_import_executor_job(hooks._entry_module)
            client = lifecycle.client
            self.assertEqual(Path(client.__file__).parent, integration.file_path)
            key = fixture["standard_key"]()
            cert = fixture["leaf"](key, "127.0.0.1", False)
            context = fixture["server_context"](cert, key)
            pin = hashlib.sha256(key.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)).digest()
            features = {
                "sessionControl": "unsupported", "queueEditing": "unavailable", "seek": "unsupported",
                "presentationEvidence": "unsupported", "graphEditing": "unsupported",
            }
            body = {
                "engineInstance": fixture["INSTANCE"], "permission": "read", "targetSetIds": ["fixture-target"],
                "graphIds": [], "maxSessions": 32, "maxQueueEntries": 128, "features": features,
            }
            peers = []
            response = {}

            def peer_factory():
                peer = CapabilityPeer(self, fixture["TOKEN"], fixture["HELLO"], body, **response)
                peers.append(peer)
                return peer

            server = await hass.loop.create_server(peer_factory, "127.0.0.1", 0, ssl=context)
            try:
                port = server.sockets[0].getsockname()[1]
                origin = client._origin(f"https://127.0.0.1:{port}")
                store = VolatileCredential(client.Credentials(
                    origin, pin, fixture["TOKEN"], fixture["INSTANCE"], int(time.time()) + 3600,
                ))
                with patch.object(asyncio, "open_connection", wraps=asyncio.open_connection) as dial:
                    entry_id = await self.exercise_approved_reload(
                        hass, lifecycle, store, features, peers, dial, response, fixture["UPGRADE_DENIAL"],
                    )
                return entry_id, (
                    fixture["TOKEN"], fixture["INSTANCE"], "fixture-target", fixture["b64"](pin),
                    f"https://127.0.0.1:{port}",
                )
            finally:
                server.close()
                server.abort_clients()
                await asyncio.wait_for(server.wait_closed(), 2)
                for peer in peers:
                    if peer.closed.done() and not peer.closed.cancelled():
                        peer.closed.exception()
        finally:
            await hass.async_stop(force=True)

    async def exercise_approved_reload(self, hass, lifecycle, store, features, peers, dial, response, denial):
        manager = hass.config_entries
        entry = ConfigEntry(
            data={}, discovery_keys=MappingProxyType({}), domain=DOMAIN, minor_version=1,
            options={}, source=SOURCE_USER, subentries_data=None, title=TITLE,
            unique_id=None, version=1,
        )
        self.assertNotIn(DOMAIN, hass.config.components)
        with lifecycle.explicit_entry_verification(hass, entry, HANDLE, store):
            await manager.async_add(entry)
        await self.assert_inert(hass, entry)
        self.assertEqual(store.loads, [])
        dial.assert_not_called()

        with lifecycle.explicit_entry_verification(hass, entry, HANDLE, store):
            self.assertTrue(await manager.async_reload(entry.entry_id))
        self.assertIs(manager.async_get_entry(entry.entry_id), entry)
        self.assertIs(entry.state, ConfigEntryState.LOADED)
        self.assertEqual(entry.runtime_data, lifecycle.client.CapabilityCheck(
            "read", tuple(sorted(features.items())), 1, 0, 32, 128,
        ))
        self.assertEqual(store.loads, [HANDLE])
        dial.assert_awaited_once()
        peer, = peers
        await asyncio.wait_for(asyncio.shield(peer.closed), 2)
        self.assertEqual(peer.close_code, 1000)
        self.assertEqual(len(peer.requests), 1)
        await self.assert_no_authority_surfaces(hass, entry)

        self.assertTrue(await manager.async_unload(entry.entry_id))
        self.assertIs(entry.state, ConfigEntryState.NOT_LOADED)
        self.assertFalse(hasattr(entry, "runtime_data"))
        dial.assert_awaited_once()

        # An unapproved reload fails before consulting even a valid record.
        self.assertFalse(await manager.async_reload(entry.entry_id))
        self.assertEqual(store.loads, [HANDLE])
        await self.assert_inert(hass, entry)
        dial.assert_awaited_once()

        # Expiry is deterministic, with no clock change, delay or reconnect.
        store.record = replace(store.record, _expires=1)
        with lifecycle.explicit_entry_verification(hass, entry, HANDLE, store):
            self.assertFalse(await manager.async_reload(entry.entry_id))
        self.assertEqual(store.loads, [HANDLE, HANDLE])
        dial.assert_awaited_once()
        await self.assert_inert(hass, entry, AUTH_REQUIRED)
        dial.assert_called_once()
        self.assertEqual(len(peers), 1)
        store.record = replace(store.record, _expires=int(time.time()) + 3600)
        await self.exercise_denial_and_cancellation(hass, lifecycle, entry, store, peers, dial, response, denial)
        store.record = None
        return entry.entry_id

    async def exercise_denial_and_cancellation(self, hass, lifecycle, entry, store, peers, dial, response, denial):
        manager = hass.config_entries
        malformed = denial.replace(b'"status":401', b'"status":403')
        self.assertNotEqual(malformed, denial)
        # Observe Core's real reauth decision without installing a reauth step.
        original = ConfigEntry.async_start_reauth_if_available
        with patch.object(ConfigEntry, "async_start_reauth_if_available", autospec=True, side_effect=original) as reauth:
            for raw, reason, auth_calls in (
                (denial, AUTH_REQUIRED, 1),
                (malformed, VERIFICATION_FAILED, 0),
            ):
                response["denial"] = raw
                previous_dials = dial.await_count
                reauth.reset_mock()
                with lifecycle.explicit_entry_verification(hass, entry, HANDLE, store):
                    self.assertFalse(await manager.async_reload(entry.entry_id))
                peer = peers[-1]
                await asyncio.wait_for(asyncio.shield(peer.closed), 2)
                self.assertTrue(peer.upgraded)
                self.assertEqual(peer.requests, [])
                self.assertEqual(peer.extra_bytes, 0)
                self.assertIsNone(peer.close_code)
                self.assertEqual(dial.await_count, previous_dials + 1)
                self.assertEqual(reauth.call_count, auth_calls)
                await self.assert_inert(hass, entry, reason)

            response.clear()
            previous_dials = dial.await_count
            reauth.reset_mock()
            with (
                patch.object(store, "load", side_effect=RuntimeError("synthetic custody failure")),
                lifecycle.explicit_entry_verification(hass, entry, HANDLE, store),
            ):
                self.assertFalse(await manager.async_reload(entry.entry_id))
            await self.assert_inert(hass, entry, VERIFICATION_FAILED)
            reauth.assert_not_called()
            self.assertEqual(dial.await_count, previous_dials)

            # Nor is a loaded but corrupt record evidence of a rejected bearer.
            valid = store.record
            store.record = replace(valid, _pin=b"corrupt")
            with lifecycle.explicit_entry_verification(hass, entry, HANDLE, store):
                self.assertFalse(await manager.async_reload(entry.entry_id))
            store.record = valid
            await self.assert_inert(hass, entry, VERIFICATION_FAILED)
            reauth.assert_not_called()
            self.assertEqual(dial.await_count, previous_dials)

            self.assertFalse(await manager.async_reload(entry.entry_id))
            await self.assert_inert(hass, entry)
            reauth.assert_not_called()
            self.assertEqual(dial.await_count, previous_dials)

            response["hold"] = True
            peer_count = len(peers)

            async def approved():
                with lifecycle.explicit_entry_verification(hass, entry, HANDLE, store):
                    await manager.async_reload(entry.entry_id)

            # Wait on an actual accepted Upgrade, not a timing-dependent sleep.
            accepted = asyncio.Event()
            original_peer = CapabilityPeer.connection_made

            def connection_made(peer, transport):
                original_peer(peer, transport)
                accepted.set()

            with patch.object(CapabilityPeer, "connection_made", connection_made):
                task = asyncio.create_task(approved())
                try:
                    await asyncio.wait_for(accepted.wait(), 2)
                    peer = peers[-1]
                    await asyncio.wait_for(peer.ready.wait(), 2)
                finally:
                    task.cancel()
                    with self.assertRaises(asyncio.CancelledError):
                        await task
            await asyncio.wait_for(asyncio.shield(peer.closed), 2)
            self.assertEqual(len(peers), peer_count + 1)
            self.assertEqual(peer.requests, [])
            self.assertEqual(peer.extra_bytes, 0)
            self.assertEqual(dial.await_count, previous_dials + 1)
            self.assertIs(entry.state, ConfigEntryState.SETUP_ERROR)
            self.assertFalse(hasattr(entry, "runtime_data"))
            await self.assert_no_authority_surfaces(hass, entry)
            reauth.assert_not_called()
            self.assertTrue(await manager.async_unload(entry.entry_id))
            self.assertFalse(await manager.async_reload(entry.entry_id))
            await self.assert_inert(hass, entry)
            reauth.assert_not_called()
            self.assertEqual(dial.await_count, previous_dials + 1)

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
            await self.assert_inert(hass, entry, AUTH_REQUIRED)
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

    async def assert_inert(self, hass, entry, reason=APPROVAL_REQUIRED):
        await self.assert_no_authority_surfaces(hass, entry)
        self.assertIs(entry.state, ConfigEntryState.SETUP_ERROR)
        self.assertEqual(entry.reason, reason)
        self.assertFalse(hasattr(entry, "runtime_data"))

    async def assert_no_authority_surfaces(self, hass, entry):
        await hass.async_block_till_done()
        self.assertFalse(entry.data or entry.options or entry.subentries)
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
        self.assert_no_storage_material(config, (HANDLE,))

    def assert_no_storage_material(self, config, markers):
        for path in (config / ".storage").iterdir():
            data = path.read_bytes()
            for marker in markers:
                self.assertTrue(marker.encode() not in data, "unexpected synthetic storage material")


if __name__ == "__main__":
    result = unittest.main(exit=False).result
    if result.testsRun != 1 or not result.wasSuccessful() or result.skipped or result.expectedFailures:
        raise SystemExit(1)
