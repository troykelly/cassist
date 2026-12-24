"""Status, Problem and Cancel copy of a room on a real Core, over a synthetic runtime."""

import json
import unittest
from dataclasses import replace
from unittest.mock import patch

from homeassistant.components import binary_sensor, button, sensor
from homeassistant.exceptions import HomeAssistantError
from homeassistant.helpers import entity_registry as er

from custom_components.cassist import _room_status
from custom_components.cassist import button as our_button
from custom_components.cassist import sensor as our_sensor
from custom_components.cassist._player_types import Preparing
from custom_components.cassist._room_entity import add_rooms
from custom_components.cassist._router import Output
from custom_components.cassist._router_wire import Refusal
from custom_components.cassist.diagnostics import async_get_config_entry_diagnostics
from custom_components.cassist.runtime import Access
from custom_components.cassist.tests.player_fixture import UNIQUE_ID, PlayerCase
from custom_components.cassist.tests.test_room_player import (
    DOWN,
    FILES,
    KITCHEN,
    LIVING,
    MIX,
    STUDIO,
    Rooms,
)
from custom_components.cassist.tests.test_texts import HERE, STRINGS

STATUS, CANCEL = (
    "sensor.synthetic_kitchen_status", "button.synthetic_kitchen_cancel_copy")


def adds(*kinds):
    async def setup(hass, entry, add):
        add_rooms(entry, add, lambda place: [kind(entry, place) for kind in kinds if isinstance(place, Output)])
    return setup


def book(stage, state="stopped", error=None):
    return replace(FILES, state=state, player=replace(FILES.player, preparing=Preparing("b", "Synthetic book", stage, None, error)))


class RoomStatusTest(PlayerCase):
    async def asyncSetUp(self):
        await super().asyncSetUp()
        self.runtime = self.entry.runtime_data = Rooms()

    async def rooms(self, *platforms, source=FILES, **more):
        self.runtime.show((source, "out-kitchen"), sources=(source,), **more)
        await self.add(*platforms)

    async def test_each_status(self):
        with patch.object(our_sensor, "async_setup_entry", adds(_room_status.RoomStatus)):
            await self.rooms(sensor, groups=(DOWN,))
        self.assertIsNone(self.state("sensor.synthetic_downstairs_status"))
        waits = replace(STUDIO, state="waiting")
        seen = set()
        for source, room, status, *route in (
            (FILES, {"health": "ok"}, "working"), (MIX, {"health": "ok"}, "working"), (None, {}, "nothing_chosen"),
            (None, {"health": "ok"}, "nothing_chosen"), (None, {"health": "gaps"}, "loses_sound"),
            # Nobody has measured it, or nobody here knows the word: never "Working".
            (FILES, {}, "not_checked"), (FILES, {"health": "a_new_word"}, "unclear"),
            (FILES, {"health": "ok", "sync": "a_new_word"}, "unclear"),
            (FILES, {"health": "ok", "reason": "a_new_word"}, "unexpected"),
            (FILES, {"health": "engine_late"}, "computer_late"), (FILES, {"health": "clock_unsteady"}, "clock_unsteady"),
            (FILES, {"health": "ok", "reason": "network_unavailable"}, "no_network"),
            (FILES, {"reason": "no_listener"}, "nobody_receives"), (FILES, {"reason": "format_changed"}, "wrong_sound"),
            (FILES, {"reason": "port_in_use"}, "check_settings"), (FILES, {"reason": "settings_missing"}, "check_settings"),
            # It plays in other rooms, but not here.
            (FILES, {"health": "ok"}, "other_app", {"state": "waiting", "reason": "other_app"}),
            (FILES, {"health": "ok"}, "speaker_gone", {"state": "waiting", "reason": "unreachable"}),
            (FILES, {"health": "ok"}, "speaker_silent", {"state": "waiting", "reason": "not_taken"}),
            (FILES, {"health": "ok"}, "waiting", {"state": "waiting"}),
            (FILES, {"health": "ok"}, "not_playing_here", {"state": "stopped"}),
            (FILES, {"available": False, "reason": "unreachable"}, "speaker_gone"),
            (FILES, {"connection": "failed", "reason": "other_app"}, "other_app"),
            (FILES, {"connection": "failed", "reason": "a_new_word"}, "speaker_silent"),
            (FILES, {"connection": "failed"}, "speaker_silent"),
            (FILES, {"reason": "no_capacity"}, "too_much"),
            (FILES, {"sync": "joining"}, "joining"), (FILES, {"sync": "joining", "sync_in_seconds": 59}, "joining_1"),
            (FILES, {"sync": "joining", "sync_in_seconds": 60}, "joining_5"),
            (FILES, {"sync": "joining", "sync_in_seconds": 720}, "joining_12"),
            (FILES, {"sync": "joining", "sync_in_seconds": 721}, "joining"),
            (FILES, {"sync": "out_of_sync"}, "not_in_sync"), (FILES, {"sync": "unknown", "health": "ok"}, "working"),
            (FILES, {"sync": "adjusting", "health": "ok"}, "working"), (waits, {}, "waiting_for_source"),
            (FILES, {"health": "gaps"}, "loses_sound"), (FILES, {"health": "unreachable"}, "speaker_gone"),
            (book("copying"), {}, "copying"), (book("held"), {}, "copy_held"), (book("ready"), {}, "copy_ready"),
            (book("finding"), {}, "finding"),
            (book("failed", error="source_unavailable"), {}, "copy_failed_server"),
            (book("failed", error="source_no_space"), {}, "copy_failed_space"),
            (book("failed", error="library_io"), {}, "copy_failed_disk"),
            (book("failed", error="a_new_word"), {}, "copy_failed_item"),
            (replace(FILES, state="failed", reason="no_capacity"), {}, "too_much"),
            (replace(FILES, state="failed", reason="a_new_word"), {}, "unexpected"),
        ):
            with self.subTest(status=status, room=room, source=source and source.state):
                routes = [(source, "out-kitchen")] if source else []
                self.runtime.route = route[0] if route else {}
                self.runtime.show(*routes, sources=(source,) if source else (), outputs=(replace(KITCHEN, **room), LIVING))
                self.assertEqual(self.state(STATUS).state, status)
                seen.add(status)
        self.runtime.checking = True  # after a gap; the runtime tells every room of that
        for changed in self.runtime.rooms["out-kitchen"]:
            changed()
        seen.add(self.state(STATUS).state)
        self.runtime.checking = False
        self.assertEqual(seen, set(_room_status.ROOM_STATUSES))
        self.runtime.route = {}
        self.runtime.access = Access.WAITING
        self.runtime.show()
        self.assertEqual(self.state(STATUS).state, "unavailable")

    async def test_every_status_has_a_text_that_fits(self):
        texts = STRINGS["entity"]["sensor"]["room_status"]["state"]
        self.assertEqual(list(texts), _room_status.ROOM_STATUSES)
        self.assertEqual([text for text in texts.values() if len(text) > 45], [])
        self.assertNotIn("in sync.", " ".join(t for k, t in texts.items() if not k.startswith(("joining", "not_in"))).lower())

    async def test_icons_belong_to_what_there_is(self):
        icons = json.loads((HERE / "icons.json").read_text(encoding="utf-8"))["entity"]
        for platform, entities in icons.items():
            for key, found in entities.items():
                states = STRINGS["entity"][platform][key].get("state", {})
                self.assertLessEqual(found.get("state", {}).keys(), states.keys(), key)

    async def test_a_problem_nobody_knows_of_is_not_called_none(self):
        await self.rooms(binary_sensor, groups=(DOWN,))
        self.assertIsNone(self.state("binary_sensor.synthetic_downstairs_problem"))
        entity = "binary_sensor.synthetic_kitchen_problem"
        for room, state in (
            ({}, "unknown"), ({"health": "ok"}, "off"), ({"health": "gaps"}, "on"), ({"health": "a_new_word"}, "on"),
            ({"connection": "failed", "health": "ok"}, "on"), ({"available": False}, "on"),
        ):
            with self.subTest(room=room):
                self.runtime.show(outputs=(replace(KITCHEN, **room), LIVING))
                self.assertEqual(self.state(entity).state, state)

    async def test_the_engine_says_how_home_assistant_stands_with_it(self):
        await self.rooms(sensor)
        entity = "sensor.cassist_player_status"
        registered = er.async_get(self.hass).async_get(entity)
        self.assertEqual((registered.unique_id, registered.entity_category), (f"{UNIQUE_ID}_status", "diagnostic"))
        seen = set()
        for access in Access:
            self.runtime.access = access
            self.runtime.show((FILES, "out-kitchen"))
            seen.add(self.state(entity).state)
        self.runtime.access, self.runtime.checking = Access.LIVE, True
        self.runtime.show()
        seen.add(self.state(entity).state)
        self.runtime.checking = False
        self.runtime.access, self.runtime.view_only = Access.LIVE, True
        self.runtime.show()
        seen.add(self.state(entity).state)
        self.assertEqual(seen, set(self.state(entity).attributes["options"]))
        self.assertEqual(seen, set(STRINGS["entity"]["sensor"]["status"]["state"]))
        before = self.state(entity).last_reported
        self.runtime.show((FILES, "out-kitchen"))
        self.assertEqual(self.state(entity).last_reported, before)

    async def test_diagnostics_hold_counts_and_words_only(self):
        self.runtime.show((FILES, "out-kitchen"), (STUDIO, "out-living"), groups=(DOWN,))
        data = await async_get_config_entry_diagnostics(self.hass, self.entry)
        self.assertEqual(data["rooms"], {"cast_device True connected None None unknown": 2})
        self.assertEqual((data["loaded"], data["access"], data["groups"], data["view_only"]), (True, "live", 1, False))
        text = json.dumps(data)
        for secret in ("ynthetic", "Studio", "out-", "in-1", "start-1", UNIQUE_ID, "synthetic-handle"):
            self.assertNotIn(secret, text)
        del self.entry.runtime_data
        self.assertEqual(await async_get_config_entry_diagnostics(self.hass, self.entry), {"loaded": False})

    async def test_cancel_copy(self):
        with patch.object(our_button, "async_setup_entry", adds(_room_status.CancelCopy)):
            await self.rooms(button)
        self.assertEqual(self.state(CANCEL).state, "unavailable")
        self.runtime.show((book("copying"), "out-kitchen"), sources=(book("copying"),))
        self.assertEqual(self.state(CANCEL).state, "unknown")
        press = lambda: self.hass.services.async_call("button", "press", {"entity_id": CANCEL}, blocking=True)
        await press()
        self.assertEqual(self.runtime.done, [("transport", {"input": "in-1", "action": "cancel_preparing"})])
        self.runtime.reply = Refusal("not_active")
        await press()  # somebody else was quicker
        self.runtime.reply = Refusal("forbidden")
        with self.assertRaises(HomeAssistantError):
            await press()
        self.runtime.view_only = True  # the runtime tells every room of that
        for changed in self.runtime.rooms["out-kitchen"]:
            changed()
        self.assertEqual(self.state(CANCEL).state, "unavailable")


if __name__ == "__main__":
    unittest.main()
