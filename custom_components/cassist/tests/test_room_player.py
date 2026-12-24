"""The media players of rooms and groups on a real Core, over a synthetic runtime."""

import asyncio
import logging
import time
import unittest
from dataclasses import replace
from unittest.mock import patch

from homeassistant.components import media_player as component
from homeassistant.components.media_player import BrowseError, MediaPlayerEntityFeature
from homeassistant.core import Context
from homeassistant.exceptions import HomeAssistantError, ServiceNotSupported
from homeassistant.helpers import entity_registry as er
from homeassistant.util.ulid import ulid_at_time

from custom_components.cassist import media_player
from custom_components.cassist._player_types import (
    Item,
    Modes,
    Page,
    Preparing,
    Queue,
    RequestFailed,
    Skipped,
    Tags,
    Track,
)
from custom_components.cassist._room_player import RoomPlayer, async_add_players
from custom_components.cassist._router import (
    Bus,
    Group,
    Input,
    Lists,
    Output,
    Player,
    Route,
    Router,
)
from custom_components.cassist._router_wire import Done, Refusal
from custom_components.cassist.const import DOMAIN
from custom_components.cassist.entity import is_person
from custom_components.cassist.runtime import Access
from custom_components.cassist.tests.player_fixture import (
    FORMER,
    MACHINE,
    PERSON,
    UNIQUE_ID,
    PlayerCase,
)
from custom_components.cassist.tests.test_texts import STRINGS

Feature = MediaPlayerEntityFeature
CAN = frozenset({"play", "pause", "resume", "next", "previous", "seek", "repeat", "shuffle"})
MODES = Modes("off", False, True)
SONG = Track(7, "Synthetic song", 90_000, 1_500, 245_900)
FILES = Input("in-1", "Synthetic player", "player", "playing", can=CAN, player=Player(SONG, Queue(3, 12, False), modes=MODES))
STUDIO = Input("in-2", "Studio A", "aes67", "playing")
CALL = Input("in-9", "Synthetic doorbell", "announcement", "playing", temporary=True)
MIX = Bus("bus-1", "Evening", "playing")
KITCHEN, LIVING = (
    Output(f"out-{name}", f"Synthetic {name}", "cast_device", True, "connected", volume=40, can=frozenset({"volume"}))
    for name in ("kitchen", "living"))
DOWN = Group("grp-1", "Synthetic downstairs", ("out-kitchen", "out-living"), True, 40)
ROOM, OTHER, GROUP = (f"media_player.synthetic_{name}" for name in ("kitchen", "living", "downstairs"))


def by_id(*things):
    return {thing.id: thing for thing in things}


class Rooms:
    """Records what is done, and answers what a test asks for."""

    def __init__(self):
        self.access, self.instance, self.view_only = Access.LIVE, "start-1", False
        self.device, self.unsure, self.checking = None, False, False
        self.router, self.listeners, self.rooms = Router(), [], {}
        self.told, self.keys, self.route = [], [], {}
        self.done, self.volumes, self.asked = [], [], []
        self.reply, self.listing, self.wait = Done(True), None, None

    def subscribe(self, changed):
        self.listeners.append(changed)
        return lambda: self.listeners.remove(changed)

    def subscribe_room(self, id, changed):
        self.rooms.setdefault(id, []).append(changed)
        return lambda: self.rooms[id].remove(changed)

    def show(self, *routes, sources=(FILES, STUDIO, CALL, MIX), outputs=(KITCHEN, LIVING), groups=()):
        self.router.begin()
        self.router.take(Lists(
            by_id(*(one for one in sources if isinstance(one, Input))), by_id(*(one for one in sources if isinstance(one, Bus))),
            by_id(*outputs), by_id(*groups),
            {f"{source.id}-{to}": Route(f"{source.id}-{to}", source.id, to, **self.route) for source, to in routes},
        ), {}, more=False)
        touched = self.router.taken()
        self.told = sorted(touched)
        if self.access is not Access.LIVE:
            touched = set(self.rooms)
        for changed in [*self.listeners, *(one for id in touched for one in self.rooms.get(id, []))]:
            changed()

    async def do(self, changes):
        self.done.extend((change.kind, dict(change.fields)) for change in changes)
        if self.wait:
            await self.wait.wait()
        return self.reply

    async def do_once(self, key, room, changes):
        self.keys.append((key, room))
        if key != getattr(self, "key", None):
            self.key = key
            return await self.do(changes)
        return self.reply

    async def set_volume(self, id, percent):
        self.volumes.append((id, percent))
        return self.reply

    def volume(self, id):
        return self.volumes[-1][1] if self.volumes else self.router.room(id).place.volume

    async def browse_folder(self, id):
        self.asked.append(id)
        if isinstance(self.listing, Exception):
            raise self.listing
        return self.listing


class RoomPlayerTest(PlayerCase):
    async def asyncSetUp(self):
        await super().asyncSetUp()
        self.runtime = self.entry.runtime_data = Rooms()
        self.enterContext(patch.object(media_player, "async_setup_entry", async_add_players))
        self.here = (FILES, "out-kitchen")

    async def rooms(self, *routes, **more):
        self.runtime.show(*(routes or (self.here,)), **more)
        await self.add(component)
        return self.state(ROOM)

    async def ask(self, service, room=ROOM, context=None, **data):
        await self.hass.services.async_call(
            "media_player", service, {"entity_id": room, **data}, blocking=True, context=context or Context(user_id=PERSON))
        done, self.runtime.done = self.runtime.done, []
        return done

    async def refused(self, key, *arguments, **data):
        with self.assertRaises(HomeAssistantError) as failure:
            await self.ask(*arguments, **data)
        self.assertEqual(failure.exception.translation_key, key)

    async def test_files(self):
        shown = await self.rooms()
        self.assertEqual((shown.state, shown.attributes["media_title"], shown.attributes["source"]),
                         ("playing", "Synthetic song", "Synthetic player"))
        self.assertEqual((shown.attributes["media_position"], shown.attributes["media_duration"]), (91, 245))
        self.assertEqual((shown.attributes["volume_level"], shown.attributes["queue_position"]), (0.4, 3))
        self.assertEqual((shown.attributes["repeat"], shown.attributes["shuffle"]), ("off", False))
        for feature in (Feature.PLAY, Feature.PAUSE, Feature.NEXT_TRACK, Feature.SEEK, Feature.GROUPING, Feature.VOLUME_SET):
            self.assertTrue(shown.attributes["supported_features"] & feature, feature)

    async def test_each_state(self):
        def files(state="playing", **changes):
            return replace(FILES, state=state, player=replace(FILES.player, **changes))

        def book(stage):
            return Preparing("b", "Synthetic book", stage, 40, None)

        await self.rooms()
        waits = replace(STUDIO, state="waiting", reason="input_lost")
        joining = (replace(KITCHEN, sync="joining"), LIVING)
        for name, source, outputs, state, title in (
            ("paused", files("paused"), None, "paused", "Synthetic song"),
            ("stopped", files("stopped", track=None), None, "idle", None),
            ("copied first", files("stopped", track=None, preparing=book("copying")), None, "buffering", "Synthetic book"),
            ("copied beside music", files(preparing=book("copying")), None, "playing", "Synthetic song"),
            ("looks for its place", files(preparing=book("finding")), None, "buffering", "Synthetic book"),
            ("live", STUDIO, None, "playing", "Studio A"),
            ("its sender is gone", waits, None, "buffering", "Studio A"),
            ("a mix", MIX, None, "playing", "Evening"),
            ("joins", FILES, joining, "buffering", "Synthetic song"),
            ("tags", files(tags=Tags("Song", "Artist", "Album")), None, "playing", "Song"),
        ):
            with self.subTest(name):
                self.runtime.show((source, "out-kitchen"), sources=(source,), outputs=outputs or (KITCHEN, LIVING))
                shown = self.state(ROOM)
                self.assertEqual((shown.state, shown.attributes.get("media_title")), (state, title))
                self.assertIn(source.name, shown.attributes["source_list"])

    async def test_nothing_several_and_an_announcement(self):
        await self.rooms()
        self.runtime.show((CALL, "out-kitchen"))
        shown = self.state(ROOM)
        self.assertEqual((shown.state, shown.attributes["source"], shown.attributes["volume_level"]), ("idle", "Nothing", 0.4))
        self.runtime.show((FILES, "out-kitchen"), (STUDIO, "out-kitchen"))
        shown = self.state(ROOM)
        self.assertEqual((shown.state, shown.attributes["source"], shown.attributes["media_title"]),
                         ("playing", "Several sources", "Synthetic song"))

    async def test_a_source_that_plays_elsewhere_is_not_called_playing_here(self):
        await self.rooms()
        for route, state in (
            ({"state": "waiting", "reason": "other_app"}, "buffering"), ({"state": "waiting"}, "buffering"),
            ({"state": "stopped"}, "idle"), ({"state": "a_new_word"}, "idle"), ({}, "playing"),
        ):
            with self.subTest(route=route):
                self.runtime.route = route
                self.runtime.show(self.here)
                self.assertEqual(self.state(ROOM).state, state)

    async def test_two_sources_with_one_name(self):
        twin = replace(STUDIO, id="in-3")
        shown = await self.rooms((twin, "out-kitchen"), sources=(STUDIO, twin))
        self.assertEqual(shown.attributes["source_list"], ["Nothing", "Studio A", "Studio A 2"])
        self.assertEqual(shown.attributes["source"], "Studio A 2")
        self.assertEqual(await self.ask("select_source", source="Studio A"), [("setRoutes", {"to": "out-kitchen", "from": ["in-2"]})])
        self.assertEqual(await self.ask("select_source", source="Nothing"), [("setRoutes", {"to": "out-kitchen", "from": []})])
        await self.refused("source_gone", "select_source", source="Studio B")

    async def test_view_only_shows_everything_and_offers_nothing(self):
        self.runtime.view_only = True
        shown = await self.rooms()
        self.assertEqual((shown.state, shown.attributes["media_title"]), ("playing", "Synthetic song"))
        self.assertEqual(shown.attributes["supported_features"], 0)
        for service in ("media_stop", "media_play", "media_pause", "media_next_track"):
            with self.assertRaises(ServiceNotSupported):
                await self.ask(service)

    async def test_unavailable(self):
        await self.rooms()
        self.runtime.show(self.here, outputs=(replace(KITCHEN, available=False), LIVING))
        self.assertEqual(self.state(ROOM).state, "unavailable")
        self.runtime.show(self.here, outputs=(LIVING,))  # the engine has forgotten it
        self.assertEqual(self.state(ROOM).state, "unavailable")
        self.runtime.show(self.here)
        self.assertEqual(self.state(ROOM).state, "playing")
        self.runtime.access = Access.WAITING
        self.runtime.show(self.here)
        self.assertEqual((self.state(ROOM).state, self.state(OTHER).state), ("unavailable", "unavailable"))

    async def test_a_new_room_appears_once(self):
        await self.rooms(outputs=(KITCHEN,))
        self.assertIsNone(self.state(OTHER))
        for _ in range(2):
            self.runtime.show(self.here, groups=(DOWN,))
            await self.hass.async_block_till_done()
        self.assertEqual({self.state(id).state for id in (OTHER, GROUP)}, {"idle"})
        registry = er.async_get(self.hass)
        self.assertEqual(registry.async_get(OTHER).unique_id, f"{UNIQUE_ID}_out-living")

    async def test_buttons(self):
        await self.rooms()
        def pressed(action, **more):
            return [("transport", {"input": "in-1", "action": action, **more})]

        for service, data, done in (
            ("media_play", {}, pressed("resume")), ("media_pause", {}, [("transport", {"output": "out-kitchen", "action": "pause"})]),
            ("media_next_track", {}, pressed("next")), ("media_previous_track", {}, pressed("previous")),
            ("repeat_set", {"repeat": "one"}, pressed("repeat", mode="one")),
            ("shuffle_set", {"shuffle": True}, pressed("shuffle", on=True)),
            ("media_seek", {"seek_position": 12.5}, pressed("seek", positionMs=12_500, trackInstance=7)),
        ):
            with self.subTest(service):
                self.assertEqual(await self.ask(service, **data), done)

    async def test_stop_and_pause_name_the_room(self):
        """The engine decides what they mean there; a silent room is no error for a doorbell."""
        await self.rooms((STUDIO, "out-kitchen"))
        for action in ("stop", "pause"):
            self.assertEqual(await self.ask(f"media_{action}"), [("transport", {"output": "out-kitchen", "action": action})])
        self.runtime.reply = Done(False)
        await self.ask("media_pause")
        self.runtime.reply = Refusal("unsupported")  # only live sound goes there
        await self.refused("live_has_no_pause", "media_pause")

    async def test_next_for_joined_rooms_skips_one_track(self):
        await self.rooms(self.here, (FILES, "out-living"))
        self.assertEqual(self.state(ROOM).attributes["group_members"], [ROOM, OTHER])
        self.assertEqual(len(await self.ask("media_next_track", [ROOM, OTHER])), 1)
        (key, room), (other_key, other_room) = self.runtime.keys
        self.assertEqual((key, {room, other_room}), (other_key, {"out-kitchen", "out-living"}))
        self.assertEqual(len(await self.ask("media_next_track", ROOM)), 1)

    async def test_positions(self):
        """Never beyond the end, without an age while paused, and a jump back to the same place is written."""
        await self.rooms()
        now = asyncio.get_running_loop().time()

        def at(state="playing", position=90_000, received=now, length=245_900):
            track = replace(SONG, position_ms=position, duration_ms=length)
            return replace(FILES, state=state, player=replace(FILES.player, track=track, received=received))

        for source, position, length in (
            (at(position=245_800), 245, 245), (at("paused"), 90, 245), (at(length=None), 91, None),
        ):
            self.runtime.show((source, "out-kitchen"), sources=(source,))
            shown = self.state(ROOM).attributes
            self.assertEqual((shown["media_position"], shown.get("media_duration")), (position, length))
            self.assertEqual(bool(shown["supported_features"] & Feature.SEEK), length is not None)
        self.runtime.show((at(received=now - 30), "out-kitchen"), sources=(at(received=now - 30),))
        before = self.state(ROOM).attributes["media_position_updated_at"]
        self.runtime.show((at(), "out-kitchen"), sources=(at(),))
        after = self.state(ROOM).attributes["media_position_updated_at"]
        self.assertAlmostEqual((after - before).total_seconds(), 30, delta=1)

    async def test_seek_limits(self):
        await self.rooms()
        entity = self.hass.data[component.DATA_COMPONENT].get_entity(ROOM)
        for position in (604_801, float("nan"), float("inf"), -1):
            with self.assertRaises(HomeAssistantError) as failure:
                await entity.async_media_seek(position)
            self.assertEqual(failure.exception.translation_key, "position_refused")
        self.assertEqual(self.runtime.done, [])

    async def test_play_starts_a_book_that_waits_only_for_a_person(self):
        await self.rooms()
        for state, waiting, action in (
            ("stopped", "held", "play"), ("stopped", "ready", "play"), ("stopped", "failed", "play"),
            ("paused", "ready", "resume"), ("stopped", "copying", "resume"),
        ):
            source = replace(FILES, state=state, player=replace(FILES.player, preparing=Preparing("b", "Book", waiting, None, None)))
            self.runtime.show((source, "out-kitchen"), sources=(source,))
            with self.subTest(state=state, waiting=waiting):
                done = await self.ask("media_play")
                more = {"source": {"id": "b"}} if action == "play" else {}
                self.assertEqual(done, [("transport", {"input": "in-1", "action": action, **more})])
                if action == "play":
                    await self.refused("automation_cannot_choose", "media_play", context=Context())

    async def test_a_speaker_without_a_volume(self):
        silent = replace(KITCHEN, volume=None, can=frozenset())
        shown = await self.rooms(outputs=(silent, LIVING))
        self.assertNotIn("volume_level", shown.attributes)
        for service, data in (("volume_set", {"volume_level": 0.5}), ("volume_up", {})):
            with self.assertRaises(ServiceNotSupported):
                await self.ask(service, **data)
        self.assertEqual(self.runtime.volumes, [])

    async def test_who_is_a_person(self):
        """Only somebody who has just pressed something, never a machine or an old wish."""
        for ago, whose, result in (
            (0, PERSON, True), (4, PERSON, True), (5.2, PERSON, False), (-60, PERSON, False),
            (0, FORMER, False), (0, MACHINE, False), (0, "synthetic-unknown", False), (0, None, False),
        ):
            with self.subTest(ago=ago, whose=whose):
                context = Context(user_id=whose, id=ulid_at_time(time.time() - ago))
                self.assertIs(await is_person(self.hass, context), result)
        for context in (None, Context(user_id=PERSON, id="not a ulid")):
            self.assertFalse(await is_person(self.hass, context))

    async def test_browse_problems_have_words(self):
        await self.rooms()
        browse = self.hass.data[component.DATA_COMPONENT].get_entity(ROOM).async_browse_media
        for id in (f"cassist:~{UNIQUE_ID}:track:t-1", "cassist:note", "https://media.example/", "cassist:start-0:folder:f-1"):
            with self.subTest(id=id), self.assertRaises(BrowseError) as failure:
                await browse("directory", id)
            self.assertEqual(failure.exception.translation_key, "browse_gone")
        self.assertEqual(self.runtime.asked, [])
        for code, key in (
            ("cursor_expired", "browse_expired"), ("lost", "browse_closed"), ("not_found", "browse_gone"),
            ("rate_limited", "browse_busy"), ("deadline_exceeded", "browse_slow"),
        ):
            self.runtime.listing = RequestFailed(code)
            with self.subTest(code), self.assertRaises(BrowseError) as failure:
                await browse()
            self.assertEqual(failure.exception.translation_key, key)
            self.assertIsNone(failure.exception.__cause__)

    async def test_an_opened_folder_lasts_only_if_it_did_before(self):
        await self.rooms()
        self.runtime.listing = Page("f-1", "Folder", (), None, False), (Item("t-1", "track", "Synthetic tone"),)
        for id in ("cassist:start-1:folder:f-1", f"cassist:~{UNIQUE_ID}:folder:f-1"):
            shown = await self.hass.data[component.DATA_COMPONENT].get_entity(ROOM).async_browse_media("directory", id)
            self.assertEqual((shown.media_content_id, shown.can_play), (id, True))

    async def test_an_empty_folder(self):
        await self.rooms()
        self.runtime.listing = Page("f-1", "Empty", (), None, False), ()
        shown = await self.hass.data[component.DATA_COMPONENT].get_entity(ROOM).async_browse_media(
            "directory", f"cassist:~{UNIQUE_ID}:folder:f-1")
        self.assertEqual((shown.title, shown.children, shown.can_play), ("Empty", [], False))

    async def test_names_are_in_the_language_of_the_server(self):
        self.hass.config.language, asked = "de", []

        async def translations(_hass, language, category, integrations):
            asked.append((language, category, integrations))
            return {f"component.{DOMAIN}.common.library_root": "Synthetische Musik",
                    f"component.{DOMAIN}.common.source_nothing": "Synthetisch nichts"}

        with patch("custom_components.cassist._room_player.async_get_translations", translations):
            shown = await self.rooms()
        self.assertEqual((asked, shown.attributes["source_list"][0]), ([("de", "common", {DOMAIN})], "Synthetisch nichts"))
        self.runtime.listing = Page("root", None, (), None, False), ()
        root = await self.hass.data[component.DATA_COMPONENT].get_entity(ROOM).async_browse_media()
        self.assertEqual(root.title, "Synthetische Musik")

    async def test_the_engine_restarts_while_somebody_browses(self):
        await self.rooms()

        async def restarts(_id):
            self.runtime.instance = "start-2"
            return Page("root", None, (), None, False), (Item("t-1", "track", "Synthetic tone"),)

        self.runtime.browse_folder = restarts
        with self.assertRaises(BrowseError) as failure:
            await self.hass.data[component.DATA_COMPONENT].get_entity(ROOM).async_browse_media()
        self.assertEqual(failure.exception.translation_key, "browse_closed")

    async def test_logs_hold_no_names(self):
        records, handler = [], logging.Handler(0)
        handler.emit = lambda record: records.append(record.getMessage())
        logger = logging.getLogger("custom_components.cassist")
        logger.addHandler(handler)
        self.addCleanup(logger.removeHandler, handler)
        self.addCleanup(logger.setLevel, logger.level)
        logger.setLevel(logging.DEBUG)
        await self.rooms()
        self.runtime.reply = Refusal("a_new_word", "in-1")
        await self.refused("refused_unknown", "play_media", media_content_id="https://radio.example/live", media_content_type="music")
        self.runtime.show((MIX, "out-kitchen"))
        self.assertEqual(records, [])

    async def test_one_that_is_taken_away_listens_no_more(self):
        await self.rooms(self.here, (FILES, "out-living"))
        await self.hass.data[component.DATA_COMPONENT].get_entity(OTHER).async_remove()
        self.assertEqual({id: len(listeners) for id, listeners in self.runtime.rooms.items()}, {"out-kitchen": 1, "out-living": 0})
        self.assertEqual(self.state(ROOM).attributes["group_members"], [ROOM])

    async def test_a_renamed_room_is_named_anew_by_the_others(self):
        await self.rooms(self.here, (FILES, "out-living"))
        er.async_get(self.hass).async_update_entity(OTHER, new_entity_id="media_player.den")
        await self.hass.async_block_till_done()
        for id in (ROOM, "media_player.den"):
            self.assertEqual(self.state(id).attributes["group_members"], [ROOM, "media_player.den"])

    async def test_join_and_leave(self):
        await self.rooms()
        joined = [("setRoutes", {"to": "out-living", "from": ["in-1"]})]
        self.assertEqual(await self.ask("join", group_members=[OTHER]), joined)
        await self.refused("other_computer", "join", group_members=["media_player.somebody_else"])
        self.assertEqual(await self.ask("unjoin"), [])
        self.runtime.show(self.here, (FILES, "out-living"))
        self.assertEqual(await self.ask("unjoin"), [("setRoutes", {"to": "out-kitchen", "from": []})])

    async def test_volume(self):
        await self.rooms(groups=(DOWN,))
        await self.ask("volume_set", volume_level=0.25)
        await self.ask("volume_up")
        await self.ask("volume_set", GROUP, volume_level=0.5)
        self.assertEqual(self.runtime.volumes, [("out-kitchen", 25), ("out-kitchen", 35), ("grp-1", 50)])

    async def test_a_group(self):
        await self.rooms(self.here, groups=(DOWN,))
        self.assertEqual(self.state(GROUP).state, "idle")  # only one of its rooms plays it
        self.runtime.show(self.here, (FILES, "out-living"), (STUDIO, "out-living"), groups=(DOWN,))
        shown = self.state(GROUP)
        self.assertEqual((shown.state, shown.attributes["media_title"]), ("playing", "Synthetic song"))
        self.assertFalse(shown.attributes["supported_features"] & Feature.GROUPING)
        self.assertEqual(await self.ask("media_pause", GROUP), [("transport", {"output": "grp-1", "action": "pause"})])
        self.assertEqual(await self.ask("play_media", GROUP, media_content_id="https://radio.example/live", media_content_type="music"), [
            ("playHere", {"output": "grp-1", "source": {"url": "https://radio.example/live"}, "ifBusy": "replace"})])

    async def play(self, id, **options):
        return await self.ask("play_media", media_content_id=id, media_content_type="music", **options)

    async def test_what_people_and_automations_may_play(self):
        await self.rooms()
        machine = Context()
        lasting, passing = f"cassist:~{UNIQUE_ID}:track:x-1", "cassist:start-1:track:x-1"
        done = [("playHere", {"output": "out-kitchen", "source": {"id": "x-1"}, "ifBusy": "replace"})]
        self.assertEqual(await self.play(lasting, context=machine), done)
        self.assertEqual(await self.play(passing), done)
        for id, context, key in (
            (passing, machine, "automation_cannot_choose"), ("cassist:start-0:track:x-1", None, "item_gone"),
            (f"cassist:~{'q' * 43}:track:x-1", None, "item_gone"), ("media-source://tts/x", None, "only_own_music"),
            ("cassist:note", None, "folder_cut"), ("file:///etc/passwd", None, "only_own_music"),
        ):
            with self.subTest(id=id):
                await self.refused(key, "play_media", media_content_id=id, media_content_type="music", context=context)

    async def test_there_is_no_waiting_list_and_no_announcement_yet(self):
        await self.rooms()
        lasting = f"cassist:~{UNIQUE_ID}:track:x-1"
        for enqueue in ("add", "next"):
            with self.assertRaises(ServiceNotSupported):
                await self.play(lasting, enqueue=enqueue)
        await self.refused("only_own_music", "play_media", media_content_id=lasting, media_content_type="music", announce=True)
        self.assertEqual(self.runtime.done, [])

    async def test_a_pause_is_sent_while_something_is_being_started(self):
        """The doorbell rings while the engine still looks for the book. The engine keeps the order."""
        await self.rooms((STUDIO, "out-living"))
        self.runtime.wait, self.runtime.reply = asyncio.Event(), Done(True, ("in-5",))
        play = self.hass.async_create_task(self.play("https://radio.example/live"))
        pause = self.hass.async_create_task(self.ask("media_pause", context=Context()))
        await self.until_sent(2)
        self.assertEqual(self.runtime.done[1], ("transport", {"output": "out-kitchen", "action": "pause"}))
        self.runtime.wait.set()
        await asyncio.gather(play, pause)

    async def until_sent(self, count):
        async with asyncio.timeout(2):
            while len(self.runtime.done) < count:
                await asyncio.sleep(0)

    async def test_refusals_have_words(self):
        await self.rooms()
        for code, key in (
            ("output_in_use", "speaker_in_use"), ("output_unavailable", "speaker_gone"), ("no_capacity", "too_much_at_once"),
            ("outcome_unknown", "not_sure"), ("not_sent", "player_closed"), ("a_new_word", "refused_unknown"),
        ):
            self.runtime.reply = Refusal(code)
            with self.subTest(code):
                await self.refused(key, "media_pause")

    async def test_browse(self):
        await self.rooms()
        items = (Item("f-1", "folder", "Synthetic folder", True), Item("t-1", "track", "Synthetic tone"))
        self.runtime.listing = Page("root", None, (), None, True), items
        entity = self.hass.data[component.DATA_COMPONENT].get_entity(ROOM)
        shown = (await entity.async_browse_media()).as_dict()
        self.assertEqual((shown["title"], shown["can_play"]), ("Music on this player", False))
        note, folder, song = shown["children"]
        self.assertEqual((note["media_content_id"], note["can_play"], note["can_expand"]), ("cassist:note", False, False))
        self.assertEqual(folder["media_content_id"], f"cassist:~{UNIQUE_ID}:folder:f-1")
        self.assertEqual((song["media_content_id"], song["can_play"]), ("cassist:start-1:track:t-1", True))
        await entity.async_browse_media("directory", folder["media_content_id"])
        self.assertEqual(self.runtime.asked, [None, "f-1"])
        self.runtime.listing = RequestFailed("not_found")
        for id in (None, "cassist:start-0:folder:f-1"):
            with self.assertRaises(BrowseError):
                await entity.async_browse_media("directory", id)

    async def test_in_a_large_home_one_volume_updates_one_player(self):
        """Counted, not timed: the work must not grow with the number of rooms."""
        many = [replace(KITCHEN, id=f"out-{n}", name=f"Room {n}") for n in range(200)]
        inputs = [replace(FILES, id=f"in-{n}", name=f"Player {n}") for n in range(200)]
        await self.rooms(*((one, room.id) for one, room in zip(inputs, many, strict=True)), sources=inputs, outputs=many)
        with (
            patch.object(RoomPlayer, "_read", autospec=True, side_effect=RoomPlayer._read) as read,
            patch.object(RoomPlayer, "async_write_ha_state", autospec=True) as written,
        ):
            self.runtime.router.take(Lists(outputs={"out-7": replace(many[7], volume=41)}), {}, more=False)
            for id in self.runtime.router.taken():
                for changed in self.runtime.rooms[id]:
                    changed()
        self.assertEqual((read.call_count, written.call_count), (1, 1))

    async def test_skipped_files_and_a_folder_that_is_too_long(self):
        source = replace(FILES, player=replace(
            FILES.player, skipped=Skipped(2, "Synthetic skipped title", "decoder_failed"), queue=Queue(3, 12, True)))
        shown = (await self.rooms((source, "out-kitchen"), sources=(source,))).attributes
        self.assertEqual((shown["skipped_count"], shown["last_skipped_title"], shown["last_skipped_reason"], shown["queue_cut"]),
                         (2, "Synthetic skipped title", "damaged", True))
        texts = STRINGS["entity"]["media_player"]["room"]["state_attributes"]
        names = [name for name in shown if name.startswith(("queue_", "skipped_", "last_skipped_", "copy_"))]
        self.assertEqual([name for name in names if name not in texts], [])

    async def test_only_what_changed_is_written(self):
        await self.rooms()
        entity = self.hass.data[component.DATA_COMPONENT].get_entity(ROOM)
        self.assertFalse(entity.should_poll)
        # What somebody listens to does not go into the history of the home.
        self.assertLessEqual({"copy_title", "copy_percent", "last_skipped_title"}, entity._unrecorded_attributes)
        before = {id: self.state(id).last_reported for id in (ROOM, OTHER)}
        self.runtime.show(self.here)
        self.assertEqual({id: self.state(id).last_reported for id in (ROOM, OTHER)}, before)
        self.runtime.show(self.here, outputs=(KITCHEN, replace(LIVING, volume=41)))
        self.assertEqual(self.state(ROOM).last_reported, before[ROOM])
        self.assertNotEqual(self.state(OTHER).last_reported, before[OTHER])


if __name__ == "__main__":
    unittest.main()
