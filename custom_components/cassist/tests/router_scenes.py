"""What people do in a home with rooms, on a real Core, for any engine that speaks the router API.

A subclass brings the engine: ``test_scenes_with_fake_engine.py`` the made-up one of
tools/fake-engine, and later test_real_engine.py the real one. Only the second proves
anything about Cassist itself. A scene uses nothing but Home Assistant, so it never
says what an engine cannot do.
"""

import asyncio
import tempfile
import time

from homeassistant import bootstrap, loader
from homeassistant.auth import auth_manager_from_config
from homeassistant.config_entries import ConfigEntries
from homeassistant.core import Context, HomeAssistant
from homeassistant.exceptions import HomeAssistantError
from homeassistant.helpers import entity_registry as er
from homeassistant.setup import async_setup_component

LIMIT = 10


class Scenes:
    """Mix into an IsolatedAsyncioTestCase. ``KITCHEN`` and ``LIVING`` are the names of two rooms."""

    KITCHEN = LIVING = LIVE = None  # LIVE names an input that is always there

    async def begin(self):
        """Start the engine, and return an entry that is paired with it."""
        raise NotImplementedError

    async def cut(self):
        """Every connection ends, as when the Wi-Fi drops."""
        raise NotImplementedError

    async def asyncSetUp(self):
        self.hass = hass = HomeAssistant(self.enterContext(tempfile.TemporaryDirectory()))
        hass.config.skip_pip = True
        loader.async_setup(hass)
        hass.config_entries = ConfigEntries(hass, {})
        await bootstrap.async_load_base_functionality(hass)
        hass.auth = await auth_manager_from_config(hass, [], [])
        self.person = await hass.auth.async_create_user("Synthetic person")
        self.addAsyncCleanup(hass.async_stop, force=True)
        self.assertTrue(await async_setup_component(hass, "homeassistant", {}))
        self.entry = await self.begin()
        await self.until(lambda: self.room(self.KITCHEN) and self.state(self.KITCHEN) != "unavailable")

    async def until(self, condition):
        end = time.monotonic() + LIMIT
        while not condition():
            if time.monotonic() > end:
                self.fail({state.entity_id: (state.state, state.attributes.get("source"), state.attributes.get("group_members"))
                           for state in self.hass.states.async_all("media_player")})
            await asyncio.sleep(0.01)

    # What somebody sees

    def room(self, name, kind="media_player"):
        for one in er.async_entries_for_config_entry(er.async_get(self.hass), self.entry.entry_id):
            state = self.hass.states.get(one.entity_id)
            if one.domain == kind and state and state.name.startswith(name):
                return one.entity_id
        return None

    def state(self, name):
        return self.hass.states.get(self.room(name)).state

    def shows(self, name, what):
        return self.hass.states.get(self.room(name)).attributes.get(what)

    def together(self, *names):
        return all(set(self.shows(name, "group_members")) == {self.room(one) for one in names} for name in names)

    # What somebody does

    async def call(self, service, *names, person=True, response=False, **data):
        found = await self.hass.services.async_call(
            "media_player", service, {"entity_id": [self.room(name) for name in names], **data}, blocking=True,
            context=Context(user_id=self.person.id) if person else Context(), return_response=response)
        return found[self.room(names[0])] if response else None

    async def music(self, name):
        """The first folder of the library with something to play in it."""
        todo = list((await self.call("browse_media", name, response=True)).children)
        while todo:
            child = todo.pop(0)
            if child.can_expand:
                opened = await self.call(
                    "browse_media", name, response=True, media_content_id=child.media_content_id,
                    media_content_type=child.media_content_type)
                if opened.can_play and len(opened.children) > 1:
                    return {"media_content_id": opened.media_content_id, "media_content_type": opened.media_content_type}
                todo.extend(opened.children)
        self.fail("no folder with music")

    # Scenes

    async def test_an_evening_with_two_rooms(self):
        kitchen, living = self.KITCHEN, self.LIVING
        await self.call("play_media", kitchen, **await self.music(kitchen))
        await self.until(lambda: self.state(kitchen) == "playing" and self.shows(kitchen, "media_title"))
        await self.call("join", kitchen, group_members=[self.room(living)])
        await self.until(lambda: self.together(kitchen, living) and self.state(living) in ("playing", "buffering"))
        await self.call("media_pause", living)
        await self.until(lambda: {self.state(kitchen), self.state(living)} == {"paused"})
        await self.call("media_play", kitchen)
        await self.until(lambda: self.state(kitchen) == "playing")
        await self.call("unjoin", living)
        await self.until(lambda: self.state(living) == "idle" and self.together(kitchen))
        self.assertEqual(self.state(kitchen), "playing")
        await self.call("media_stop", kitchen)
        await self.until(lambda: self.state(kitchen) == "idle")

    async def test_next_for_both_rooms_skips_one_track(self):
        kitchen, living = self.KITCHEN, self.LIVING
        await self.call("play_media", kitchen, **await self.music(kitchen))
        await self.call("join", kitchen, group_members=[self.room(living)])
        await self.until(lambda: self.together(kitchen, living) and self.shows(kitchen, "queue_position"))
        before = self.shows(kitchen, "queue_position")
        await self.call("media_next_track", kitchen, living)
        await self.until(lambda: self.shows(kitchen, "queue_position") != before)
        await asyncio.sleep(0.3)
        self.assertEqual(self.shows(kitchen, "queue_position"), before + 1)

    async def test_the_doorbell(self):
        kitchen = self.KITCHEN
        await self.call("media_pause", kitchen, person=False)  # a silent room is no error
        music = await self.music(kitchen)
        await asyncio.gather(
            self.call("play_media", kitchen, **music), self.call("media_pause", kitchen, person=False))
        await self.until(lambda: self.state(kitchen) == "paused")
        await self.call("select_source", kitchen, source=self.LIVE)
        await self.until(lambda: self.shows(kitchen, "source") == self.LIVE and self.state(kitchen) == "playing")
        with self.assertRaises(HomeAssistantError) as failure:
            await self.call("media_pause", kitchen, person=False)
        self.assertEqual(failure.exception.translation_key, "live_has_no_pause")
        await self.call("media_stop", kitchen)
        await self.until(lambda: self.state(kitchen) == "idle")

    async def test_the_volume_of_one_room(self):
        kitchen, living = self.KITCHEN, self.LIVING
        other = self.shows(living, "volume_level")
        await self.call("volume_set", kitchen, volume_level=0.3)
        await self.until(lambda: self.shows(kitchen, "volume_level") == 0.3)
        await self.call("volume_up", kitchen)
        await self.until(lambda: self.shows(kitchen, "volume_level") == 0.4)
        self.assertEqual(self.shows(living, "volume_level"), other)

    async def test_the_wifi_drops_during_the_music(self):
        kitchen = self.KITCHEN
        await self.call("play_media", kitchen, **await self.music(kitchen))
        await self.until(lambda: self.state(kitchen) == "playing")
        title = self.shows(kitchen, "media_title")
        await self.cut()
        await self.until(lambda: self.state(kitchen) == "unavailable")
        await self.until(lambda: self.state(kitchen) == "playing")
        self.assertEqual(self.shows(kitchen, "media_title"), title)
        await self.call("media_pause", kitchen)
        await self.until(lambda: self.state(kitchen) == "paused")

    async def test_nobody_starts_what_only_a_person_may_choose(self):
        kitchen = self.KITCHEN
        with self.assertRaises(HomeAssistantError):
            await self.call("play_media", kitchen, person=False, **await self.music(kitchen))
        self.assertEqual(self.state(kitchen), "idle")


