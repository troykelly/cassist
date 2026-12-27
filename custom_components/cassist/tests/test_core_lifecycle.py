"""Real Core ConfigEntry lifecycle; loader metadata is synthetic and private."""

import asyncio
import tempfile
import unittest
from pathlib import Path
from types import MappingProxyType, ModuleType
from unittest.mock import call, patch

from homeassistant import loader
from homeassistant.config_entries import (
    HANDLERS,
    ConfigEntry,
    ConfigEntryState,
    ConfigFlow,
)
from homeassistant.const import __version__ as CORE_VERSION
from homeassistant.core import HomeAssistant
from homeassistant.exceptions import ConfigEntryAuthFailed, ConfigEntryError

from custom_components import cassist
from custom_components.cassist import client
from custom_components.cassist._entry import (
    APPROVAL_REQUIRED,
    AUTH_REQUIRED,
    DOMAIN,
    VERIFICATION_FAILED,
    async_verify_entry,
    explicit_entry_verification,
)

SNAPSHOT = client.CapabilityCheck("read", (), 0, 0, 32, 128)
HANDLE = "synthetic-volatile-handle"
MARKER = "synthetic-sensitive-verification-detail"


class VolatileStore:
    async def load(self, handle):
        return None

    async def save(self, credentials):
        raise AssertionError("verification must not store credentials")


class EntryVersion(ConfigFlow):
    """Supply Core migration metadata; deliberately no entry flow steps."""


class CoreLifecycleTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        temporary = self.enterContext(tempfile.TemporaryDirectory())
        self.hass = HomeAssistant(temporary)
        self.addAsyncCleanup(self.hass.async_stop, force=True)
        loader.async_setup(self.hass)
        self.integration = loader.Integration(
            self.hass, cassist.__name__, Path(cassist.__file__).parent,
            {"domain": DOMAIN, "name": "Synthetic Cassist lifecycle", "version": "0.0.0"},
        )
        self.hass.data[loader.DATA_INTEGRATIONS][DOMAIN] = self.integration
        self.hass.data[loader.DATA_COMPONENTS][DOMAIN] = cassist
        self.hass.data[loader.DATA_COMPONENTS][f"{DOMAIN}.config_flow"] = ModuleType("synthetic_entry_version")
        self.enterContext(patch.dict(HANDLERS, {DOMAIN: EntryVersion}))
        self.entry = self.new_entry()
        self.store = VolatileStore()

    @staticmethod
    def new_entry():
        return ConfigEntry(
            data={}, discovery_keys=MappingProxyType({}), domain=DOMAIN, minor_version=1,
            options={}, source="synthetic", subentries_data=None, title="Synthetic engine",
            unique_id=None, version=1,
        )

    async def setup_entry(self, entry):
        async with entry.setup_lock:
            await entry.async_setup(self.hass, integration=self.integration)

    async def unload_entry(self):
        async with self.entry.setup_lock:
            return await self.entry.async_unload(self.hass, integration=self.integration)

    async def assert_unapproved(self, entry):
        """Core sees only a reason string; check the hook's exact class too."""
        with self.assertRaises(ConfigEntryError) as failure:
            await cassist.async_setup_entry(self.hass, entry)
        self.assertIs(type(failure.exception), ConfigEntryError)
        self.assertEqual(str(failure.exception), APPROVAL_REQUIRED)

    async def test_load_and_unload_keep_only_snapshot_and_never_reuse_binding(self):
        with patch.object(client, "verify_capabilities", return_value=SNAPSHOT) as verify:
            with explicit_entry_verification(self.hass, self.entry, HANDLE, self.store):
                await self.setup_entry(self.entry)
            self.assertIs(self.entry.state, ConfigEntryState.LOADED)
            self.assertIs(self.entry.runtime_data, SNAPSHOT)
            self.assertFalse(self.entry.data or self.entry.options)
            self.assertNotIn("runtime_data", self.entry.as_dict())
            self.assertTrue(await self.unload_entry())
            self.assertIs(self.entry.state, ConfigEntryState.NOT_LOADED)
            self.assertFalse(hasattr(self.entry, "runtime_data"))
            with self.assertLogs(level="WARNING"):
                await self.setup_entry(self.entry)
            self.assertEqual(self.entry.reason, APPROVAL_REQUIRED)
            verify.assert_awaited_once_with(HANDLE, self.store)

    async def test_native_entry_hooks_return_expected_success(self):
        # Assert the actual callbacks independently of Core's acceptance of
        # backward-compatible returns. The two hosted profiles pin versions.
        expected = {"2026.10.4": True, "2026.12.2": None}[CORE_VERSION]
        with (
            patch.object(client, "verify_capabilities", return_value=SNAPSHOT) as verify,
            explicit_entry_verification(self.hass, self.entry, HANDLE, self.store),
        ):
            self.assertIs(await cassist.async_setup_entry(self.hass, self.entry), expected)
        self.assertIs(await cassist.async_unload_entry(self.hass, self.entry), expected)
        verify.assert_awaited_once_with(HANDLE, self.store)

    async def test_scope_cannot_verify_another_entry(self):
        other = self.new_entry()
        with (
            patch.object(client, "verify_capabilities", return_value=SNAPSHOT) as verify,
            explicit_entry_verification(self.hass, self.entry, HANDLE, self.store),
        ):
            with self.assertLogs(level="WARNING"):
                await self.setup_entry(other)
            self.assertEqual(other.reason, APPROVAL_REQUIRED)
            await self.assert_unapproved(other)
            verify.assert_not_awaited()
            await self.setup_entry(self.entry)
        verify.assert_awaited_once_with(HANDLE, self.store)

    async def test_missing_credential_uses_real_client_and_never_dials(self):
        with (
            patch.object(client, "open_pinned") as dial,
            self.assertLogs(level="WARNING"),
            explicit_entry_verification(self.hass, self.entry, HANDLE, self.store),
        ):
            await self.setup_entry(self.entry)
        dial.assert_not_awaited()
        self.assertIs(self.entry.state, ConfigEntryState.SETUP_ERROR)
        self.assertEqual(self.entry.reason, AUTH_REQUIRED)
        self.assertFalse(hasattr(self.entry, "runtime_data"))

    async def test_inherited_task_cannot_consume_scope(self):
        with patch.object(client, "verify_capabilities", return_value=SNAPSHOT) as verify:
            scope_exited = asyncio.Event()

            async def after_exit():
                await scope_exited.wait()
                await self.setup_entry(self.entry)
                await self.assert_unapproved(self.entry)

            with (
                self.assertLogs(level="WARNING"),
                explicit_entry_verification(self.hass, self.entry, HANDLE, self.store),
            ):
                await asyncio.create_task(self.setup_entry(self.entry))
                self.assertEqual(self.entry.reason, APPROVAL_REQUIRED)
                await asyncio.create_task(self.assert_unapproved(self.entry))
                verify.assert_not_awaited()
                self.assertTrue(await self.unload_entry())
                stale = asyncio.create_task(after_exit())
            scope_exited.set()
            with self.assertLogs(level="WARNING"):
                await stale
            self.assertEqual(self.entry.reason, APPROVAL_REQUIRED)
            verify.assert_not_awaited()

    async def test_spent_inherited_scope_permits_only_a_separate_approval(self):
        fresh = "synthetic-fresh-handle"

        async def refused_while_live():
            with (
                self.assertRaises(ValueError),
                explicit_entry_verification(self.hass, self.new_entry(), fresh, self.store),
            ):
                self.fail("replaced a live inherited approval")

        async def approve_own(ready):
            await ready.wait()
            entry = self.new_entry()
            await self.assert_unapproved(entry)
            before = verify.await_count
            with explicit_entry_verification(self.hass, entry, fresh, self.store):
                await self.assert_unapproved(self.entry)
                await asyncio.create_task(self.assert_unapproved(entry))
                with self.assertRaises(ConfigEntryError) as failure:
                    await async_verify_entry(object(), entry)
                self.assertEqual(str(failure.exception), APPROVAL_REQUIRED)
                self.assertEqual(verify.await_count, before)
                await self.setup_entry(entry)
                await self.assert_unapproved(entry)
            self.assertIs(entry.state, ConfigEntryState.LOADED)
            await self.assert_unapproved(entry)

        with patch.object(client, "verify_capabilities", return_value=SNAPSHOT) as verify:
            used, exited = asyncio.Event(), asyncio.Event()
            with explicit_entry_verification(self.hass, self.entry, HANDLE, self.store):
                await asyncio.create_task(refused_while_live())
                await self.setup_entry(self.entry)
                used.set()
                await asyncio.create_task(approve_own(used))
            # Never used: leaving the scope is what spends this approval.
            with explicit_entry_verification(self.hass, self.new_entry(), HANDLE, self.store):
                later = asyncio.create_task(approve_own(exited))
            exited.set()
            await later
        self.assertEqual(verify.await_args_list, [
            call(HANDLE, self.store), call(fresh, self.store), call(fresh, self.store),
        ])

    async def test_reauth_and_failed_setup_have_safe_reasons_without_retry_or_flow(self):
        for fault, reason, classified in (
            (client.ReauthenticationRequired, AUTH_REQUIRED, ConfigEntryAuthFailed),
            (client.Unavailable, VERIFICATION_FAILED, ConfigEntryError),
            (client.ProtocolFailure, VERIFICATION_FAILED, ConfigEntryError),
            (client.IdentityMismatch, VERIFICATION_FAILED, ConfigEntryError),
        ):
            with self.subTest(fault=fault.__name__):
                entry = self.new_entry()
                with (
                    patch.object(client, "verify_capabilities", side_effect=fault(MARKER)) as verify,
                    patch.object(ConfigEntry, "async_start_reauth", autospec=True) as reauth,
                    self.assertLogs(level="DEBUG") as logs,
                    explicit_entry_verification(self.hass, entry, HANDLE, self.store),
                ):
                    await self.setup_entry(entry)
                self.assertIs(entry.state, ConfigEntryState.SETUP_ERROR)
                self.assertEqual(entry.reason, reason)
                classified_errors = [record.exc_info[1] for record in logs.records
                                     if record.exc_info and type(record.exc_info[1]) is classified]
                self.assertTrue(classified_errors)
                for error in classified_errors:
                    self.assertIsNone(error.__context__)
                    self.assertIsNone(error.__cause__)
                self.assertNotIn(MARKER, "\n".join(logs.output))
                self.assertFalse(hasattr(entry, "runtime_data"))
                reauth.assert_not_called()
                verify.assert_awaited_once_with(HANDLE, self.store)

    async def test_entry_lock_serializes_teardown_and_cancel_leaves_no_runtime(self):
        entered, retired = asyncio.Event(), asyncio.Event()

        async def pending(*_args):
            entered.set()
            try:
                await asyncio.Future()
            finally:
                retired.set()

        async def scoped_setup():
            with explicit_entry_verification(self.hass, self.entry, HANDLE, self.store):
                await self.setup_entry(self.entry)

        with (
            patch.object(client, "verify_capabilities", side_effect=pending) as verify,
            self.assertLogs(level="ERROR"),
        ):
            setup = asyncio.create_task(scoped_setup())
            unload = None
            try:
                async with asyncio.timeout(2):
                    await entered.wait()
                    # The higher-level manager can reject unload in this state.
                    unload = asyncio.create_task(self.unload_entry())
                    await asyncio.sleep(0)
                    self.assertFalse(unload.done())
                    setup.cancel()
                    with self.assertRaises(asyncio.CancelledError):
                        await setup
                    self.assertTrue(await unload)
            finally:
                setup.cancel()
                if unload is not None:
                    unload.cancel()
                await asyncio.gather(*(task for task in (setup, unload) if task is not None), return_exceptions=True)
        self.assertTrue(retired.is_set())
        self.assertIs(self.entry.state, ConfigEntryState.NOT_LOADED)
        self.assertFalse(hasattr(self.entry, "runtime_data"))
        verify.assert_awaited_once_with(HANDLE, self.store)
