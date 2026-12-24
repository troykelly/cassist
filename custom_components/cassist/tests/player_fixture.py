"""A real Core with our entities on it, over a synthetic runtime.

The runtime here is a stand-in: it records calls and returns what a test asks
for. It proves nothing about the connection, the quiet minute or the engine.
"""

import asyncio
import tempfile
import unittest
from pathlib import Path
from types import MappingProxyType, SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

from homeassistant import loader
from homeassistant.auth.models import User
from homeassistant.components import button, media_player, sensor
from homeassistant.config_entries import ConfigEntry
from homeassistant.core import Context, HomeAssistant
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er
from homeassistant.helpers import translation

from custom_components import cassist
from custom_components.cassist import button as our_button
from custom_components.cassist import media_player as our_media_player
from custom_components.cassist import sensor as our_sensor
from custom_components.cassist._player_types import (
    Item,
    Page,
    PlayerState,
    Preparing,
    Queue,
    Reply,
    Skipped,
    Snapshot,
    Track,
)
from custom_components.cassist.runtime import Access

DOMAIN = "cassist"
INSTANCE = "SyntheticInstance"
FOLDER_ID = "F" * 21 + "A"
TRACK_ID = "T" * 21 + "A"
PLAYER = "media_player.cassist_player"
STATUS = "sensor.cassist_player_status"
CANCEL = "button.cassist_player_cancel_copy"
UNIQUE_ID = "p" * 43
TITLE = "Synthetic title"
SKIPPED_TITLE = "Synthetic skipped title"
BOOK = "Synthetic book"
PERSON = "synthetic-person"
MACHINE = "synthetic-machine"
FORMER = "synthetic-former-person"


def track(**changes):
    values = {
        "instance": 7, "title": TITLE, "position_ms": 90_000,
        "sample_age_ms": 1_500, "duration_ms": 245_900,
    }
    return Track(**(values | changes))


def snapshot(state=PlayerState.PLAYING, **changes):
    values = {
        "control_allowed": True, "queue": Queue(3, 12, False), "skipped": None,
        "error": None, "received": asyncio.get_running_loop().time(),
        "track": None if state is PlayerState.STOPPED else track(),
    }
    return Snapshot(state=state, **(values | changes))


def preparing(state="copying", **changes):
    values = {"id": FOLDER_ID, "title": BOOK, "percent": 40 if state in ("copying", "held") else None, "error": None}
    return Preparing(state=state, **(values | changes))


SKIPS = Skipped(2, SKIPPED_TITLE, "decoder_failed")


def page(items=(), *, title=None, truncated=False):
    items = tuple(items)
    return Page(FOLDER_ID, title, items, None, truncated), items


def folder(title):
    return Item(FOLDER_ID, "folder", title)


def file(title):
    return Item(TRACK_ID, "track", title)


class SyntheticRuntime:
    def __init__(self):
        self.access = Access.LIVE
        self.snapshot = None
        self.unconfirmed = False
        self.instance = INSTANCE
        self.listeners = []
        self.commands = []
        self.volumes = []
        self.browsed = []
        self.copies_first = self.copy_failed_last = False
        self.reply = Reply("accepted")
        self.waiting = {}  # command kind: an event to wait for
        self.listing = page()

    def subscribe(self, changed):
        self.listeners.append(changed)
        return lambda: self.listeners.remove(changed)

    def publish(self, **changes):
        for name, value in changes.items():
            setattr(self, name, value)
        for changed in list(self.listeners):
            changed()

    async def command(self, command, *, person):
        self.commands.append((command, person))
        if event := self.waiting.get(command.kind):
            await event.wait()
        if isinstance(self.reply, Exception):
            raise self.reply
        return self.reply

    @property
    def volume(self):
        return self.volumes[-1][0] if self.volumes else self.snapshot and self.snapshot.volume

    async def set_volume(self, percent, *, person):
        self.volumes.append((percent, person))
        if isinstance(self.reply, Exception):
            raise self.reply
        return self.reply

    async def browse_folder(self, id):
        self.browsed.append(id)
        if isinstance(self.listing, Exception):
            raise self.listing
        return self.listing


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
        self.runtime = SyntheticRuntime()
        self.runtime.snapshot = snapshot()
        self.entry = ConfigEntry(
            data={"pairing": "synthetic-handle"},
            discovery_keys=MappingProxyType({}), domain=DOMAIN, minor_version=1,
            options={}, source="user", subentries_data=None, title="Cassist player",
            unique_id=UNIQUE_ID, version=1,
        )
        self.entry.runtime_data = self.runtime
        self.hass.config_entries.async_get_entry.return_value = self.entry

    async def add(self, component):
        await component.async_setup(self.hass, {})
        await component.async_setup_entry(self.hass, self.entry)
        await self.hass.async_block_till_done()

    async def add_player(self):
        with patch.object(our_media_player, "async_setup_entry", our_media_player.async_setup_old):
            await self.add(media_player)
        return self.hass.states.get(PLAYER)

    async def add_button(self):
        with patch.object(our_button, "async_setup_entry", our_button.async_setup_old):
            await self.add(button)

    async def add_sensors(self):
        with patch.object(our_sensor, "async_setup_entry", our_sensor.async_setup_old):
            await self.add(sensor)

    def state(self, entity_id=PLAYER):
        return self.hass.states.get(entity_id)

    async def call(self, service, context=None, **data):
        await self.hass.services.async_call(
            "media_player", service, {"entity_id": PLAYER, **data}, blocking=True,
            context=context or Context(user_id=PERSON),
        )
