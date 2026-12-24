"""A real Core, a fake engine and a clock that only the test moves."""

import asyncio
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from types import MappingProxyType, ModuleType
from unittest.mock import AsyncMock, patch

from homeassistant import loader
from homeassistant.config_entries import (
    HANDLERS,
    ConfigEntries,
    ConfigEntry,
    ConfigFlow,
)
from homeassistant.const import EVENT_HOMEASSISTANT_STOP
from homeassistant.core import HomeAssistant
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er
from homeassistant.helpers import frame
from homeassistant.helpers import issue_registry as ir

from custom_components import cassist
from custom_components.cassist import _player_link, runtime
from custom_components.cassist.const import DOMAIN
from custom_components.cassist.storage import PairingFile
from custom_components.cassist.tests.fake_engine import FakeEngine

DAY = 86400
NAME = "Synthetic player"


class FakeTime:
    """now() and call_later() without waiting."""

    def __init__(self):
        self.now = 1000.0
        self.wall = 1_800_000_000.0
        self.timers = []

    def call_later(self, delay, action):
        timer = FakeTimer(self, self.now + delay, action)
        self.timers.append(timer)
        return timer

    def advance(self, seconds):
        end, wall = self.now + seconds, self.wall + seconds
        while due := [timer for timer in self.timers if timer.when <= end]:
            timer = min(due, key=lambda timer: timer.when)
            self.timers.remove(timer)
            self.wall += timer.when - self.now
            self.now = timer.when
            timer.action()
        self.now, self.wall = end, wall


class FakeTimer:
    def __init__(self, time, when, action):
        self.time, self.when, self.action = time, when, action

    def cancel(self):
        if self in self.time.timers:
            self.time.timers.remove(self)


class EntryVersion(ConfigFlow):
    """Supply Core migration metadata and the first step of a reauth."""

    async def async_step_reauth(self, _data):
        return await self.async_step_reauth_removed()

    async def async_step_reconfigure(self, _input=None):
        return self.async_show_form(step_id="reconfigure")

    async def async_step_reauth_removed(self, _input=None):
        return self.async_show_form(step_id="reauth_removed")


class RuntimeCase(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.engine = await self.enterAsyncContext(FakeEngine())
        temporary = self.enterContext(tempfile.TemporaryDirectory())
        self.hass = HomeAssistant(temporary)
        self.addAsyncCleanup(self.hass.async_stop, force=True)
        loader.async_setup(self.hass)
        frame.async_setup(self.hass)
        self.hass.config_entries = ConfigEntries(self.hass, {})
        # In Core's own order: one waits for the other.
        dr.async_setup(self.hass)
        await ir.async_load(self.hass)
        await self.hass.config_entries.async_initialize()
        await dr.async_load(self.hass)
        await er.async_load(self.hass)
        self.stop_listeners = self.count_stop_listeners()  # Core's own
        self.integration = loader.Integration(
            self.hass, cassist.__name__, Path(cassist.__file__).parent,
            {"domain": DOMAIN, "name": "Synthetic Cassist runtime", "version": "0.0.0"},
            {path.name for path in Path(cassist.__file__).parent.iterdir()},
        )
        self.hass.data[loader.DATA_INTEGRATIONS][DOMAIN] = self.integration
        self.hass.data[loader.DATA_COMPONENTS][DOMAIN] = cassist
        self.hass.data[loader.DATA_COMPONENTS][f"{DOMAIN}.config_flow"] = ModuleType("synthetic_entry_version")
        self.enterContext(patch.dict(HANDLERS, {DOMAIN: EntryVersion}))
        # The entities are another job's; here only that they are forwarded.
        self.forward = self.enterContext(patch.object(
            self.hass.config_entries, "async_forward_entry_setups", AsyncMock()))
        self.enterContext(patch.object(
            self.hass.config_entries, "async_unload_platforms", AsyncMock(return_value=True)))
        self.reauth = self.enterContext(patch.object(ConfigEntry, "async_start_reauth"))
        self.enterContext(patch.object(runtime, "_make", self.make_runtime))
        self.time = FakeTime()
        self.links = 0
        self.around = runtime.Surroundings(
            lambda: self.time.now, self.time.call_later, lambda: self.time.wall, lambda: 0.0, self.open_link,
        )
        self.enterContext(patch.object(runtime, "Surroundings", lambda *_: self.around))
        self.pairings = PairingFile.get(self.hass)

    @staticmethod
    def make_runtime(*arguments):
        return runtime.PlayerRuntime(*arguments)

    def count_stop_listeners(self):
        return self.hass.bus.async_listeners().get(EVENT_HOMEASSISTANT_STOP, 0)

    async def open_link(self, credentials, events):
        self.links += 1
        return await _player_link.open_link(credentials, events)

    async def add_entry(self, *, days=30, **flags):
        """Store a pairing and add its entry, but do not set it up."""
        credentials = replace(self.engine.credentials(), _expires=int(self.time.wall + days * DAY))
        handle = await self.pairings.save(credentials)
        await self.pairings.set_flags(handle, **{"watched": True, **flags})
        entry = ConfigEntry(
            data={"pairing": handle}, discovery_keys=MappingProxyType({}), domain=DOMAIN, minor_version=1,
            options={}, source="synthetic", subentries_data=None, title=NAME,
            unique_id=self.engine.pin, version=1,
        )
        self.hass.config_entries._entries[entry.entry_id] = entry
        return entry

    async def set_up(self, entry):
        async with entry.setup_lock:
            await entry.async_setup(self.hass, integration=self.integration)
        return getattr(entry, "runtime_data", None)

    async def unload(self, entry):
        async with entry.setup_lock:
            return await entry.async_unload(self.hass, integration=self.integration)

    async def remove(self):
        """Remove the entry as Core does, up to its registries."""
        await self.hass.config_entries._async_remove(self.entry.entry_id)

    async def pair_again(self):
        """Give the entry a new token as the flow does, before the reload."""
        attempt = await self.pairings.begin_attempt(NAME)
        credentials = replace(self.engine.credentials(), _expires=int(self.time.wall + 30 * DAY))
        handle = await self.pairings.save(credentials, attempt=attempt)
        await self.pairings.set_flags(handle, watched=True)
        await self.pairings.adopt(attempt, handle, self.entry.data["pairing"])
        object.__setattr__(self.entry, "data", MappingProxyType({"pairing": handle}))
        return handle

    async def live(self, **options):
        """An entry with a live watch."""
        self.entry = await self.add_entry(**options)
        self.player = await self.set_up(self.entry)
        await self.until(lambda: self.player.access is runtime.Access.LIVE)
        await self.engine.settled()
        return self.player

    async def until(self, condition):
        """Wait for loopback work, never for time to pass."""
        async with asyncio.timeout(5):
            while not condition():
                await asyncio.sleep(0)

    async def idle(self):
        """Let everything that is ready run, also on the loopback socket."""
        for _ in range(50):
            await asyncio.sleep(0)

    def expire(self, *slots):
        """Pass the 5 seconds that a command may take, for the oldest one."""
        link = self.player._link
        link._expire(next(n for n, r in link._requests.items() if r.slot in (slots or ("command", "stop"))))

    def issues(self):
        return {issue.translation_key for issue in ir.async_get(self.hass).issues.values()}

    def waits(self):
        """Seconds until each timer that is set."""
        return sorted(round(timer.when - self.time.now, 3) for timer in self.time.timers)

    async def flags(self):
        stored = await self.pairings.pairing(self.entry.data["pairing"])
        return stored.watched, stored.settled
