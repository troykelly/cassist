"""The media player and its browser on a real Core, over a synthetic runtime."""

import asyncio
import logging
import time
import unittest
from dataclasses import replace
from datetime import timedelta
from unittest.mock import patch

from homeassistant.components.media_player import (
    BrowseError,
    MediaPlayerEntityFeature,
)
from homeassistant.core import Context
from homeassistant.exceptions import HomeAssistantError, ServiceNotSupported
from homeassistant.helpers import entity_registry as er
from homeassistant.util import dt as dt_util
from homeassistant.util.ulid import ulid_at_time

from custom_components.cassist import browse, media_player
from custom_components.cassist._player_types import (
    Command,
    Modes,
    PlayerState,
    Queue,
    Refused,
    Reply,
    RequestFailed,
    Tags,
)
from custom_components.cassist.entity import is_person
from custom_components.cassist.tests.player_fixture import (
    BOOK,
    CANCEL,
    DOMAIN,
    FOLDER_ID,
    FORMER,
    INSTANCE,
    MACHINE,
    PERSON,
    PLAYER,
    SKIPPED_TITLE,
    SKIPS,
    TITLE,
    TRACK_ID,
    UNIQUE_ID,
    Access,
    PlayerCase,
    file,
    folder,
    page,
    preparing,
    snapshot,
    track,
)

Feature = MediaPlayerEntityFeature
IDLE = Feature.STOP | Feature.PLAY_MEDIA | Feature.BROWSE_MEDIA
ACTIVE = (
    IDLE | Feature.PLAY | Feature.PAUSE | Feature.NEXT_TRACK | Feature.PREVIOUS_TRACK
)
TRACK = f"cassist:{INSTANCE}:track:{TRACK_ID}"
FOLDER = f"cassist:{INSTANCE}:folder:{FOLDER_ID}"


class MediaPlayerTest(PlayerCase):
    def entity(self):
        return self.hass.data["media_player"].get_entity(PLAYER)

    async def assert_refused(self, key, call):
        with self.assertRaises(HomeAssistantError) as failure:
            await call
        self.assertEqual(failure.exception.translation_key, key)
        self.assertIsNone(failure.exception.__cause__)

    async def test_playing(self):
        before = dt_util.utcnow()
        state = await self.add_player()
        self.assertEqual(state.state, "playing")
        self.assertEqual(state.attributes["supported_features"], ACTIVE | Feature.SEEK)
        self.assertEqual(state.attributes["media_title"], TITLE)
        self.assertEqual(state.attributes["media_duration"], 245)
        self.assertEqual(state.attributes["media_position"], 91)
        self.assertEqual(state.attributes["media_content_type"], "music")
        self.assertNotIn("media_content_id", state.attributes)
        # 91.5 s at arrival is 91 s half a second earlier.
        updated = state.attributes["media_position_updated_at"]
        self.assertLess(abs(updated - before + timedelta(seconds=0.5)), timedelta(seconds=0.4))
        self.assertEqual(state.attributes["queue_position"], 3)
        self.assertEqual(state.attributes["queue_length"], 12)
        self.assertIs(state.attributes["queue_cut"], False)
        self.assertNotIn("skipped_count", state.attributes)

    async def test_position_counts_from_arrival(self):
        late = snapshot(received=asyncio.get_running_loop().time() - 20)
        self.runtime.snapshot = late
        updated = (await self.add_player()).attributes["media_position_updated_at"]
        self.assertGreater(dt_util.utcnow() - updated, timedelta(seconds=20))

    async def test_states_and_features(self):
        await self.add_player()
        for shown, state, features in (
            (snapshot(PlayerState.PAUSED), "paused", ACTIVE | Feature.SEEK),
            (snapshot(track=track(duration_ms=None)), "playing", ACTIVE),
            (snapshot(PlayerState.STOPPED), "idle", IDLE),
            (snapshot(PlayerState.FAILED, error="library_io"), "idle", IDLE),
            (snapshot(control_allowed=False), "playing", Feature(0)),
        ):
            with self.subTest(state=state, features=features):
                self.runtime.publish(snapshot=shown)
                self.assertEqual(self.state().state, state)
                self.assertEqual(self.state().attributes["supported_features"], features)
        self.runtime.publish(snapshot=snapshot(PlayerState.FAILED, error="library_io"))
        self.assertEqual(self.state().attributes["media_title"], TITLE)
        self.runtime.publish(snapshot=None, access=Access.WAITING)
        self.assertEqual(self.state().state, "unavailable")
        self.assertNotIn("media_title", self.state().attributes)

    async def test_an_old_snapshot_is_never_shown_without_a_connection(self):
        await self.add_player()
        self.runtime.publish(access=Access.WAITING)  # the snapshot is still there
        self.assertEqual(self.state().state, "unavailable")

    async def test_a_jump_back_to_the_same_position_is_written(self):
        first = snapshot()
        self.runtime.snapshot = first
        before = (await self.add_player()).attributes["media_position_updated_at"]
        self.runtime.publish(snapshot=snapshot(received=first.received + 30))
        after = self.state().attributes["media_position_updated_at"]
        self.assertAlmostEqual((after - before).total_seconds(), 30, delta=1)

    async def test_position_never_exceeds_the_length(self):
        self.runtime.snapshot = snapshot(track=track(position_ms=245_800))
        self.assertEqual((await self.add_player()).attributes["media_position"], 245)

    async def test_paused_position_has_no_age(self):
        self.runtime.snapshot = snapshot(PlayerState.PAUSED)
        self.assertEqual((await self.add_player()).attributes["media_position"], 90)

    async def test_skips_and_single_file(self):
        self.runtime.snapshot = snapshot(queue=None, skipped=SKIPS)
        attributes = (await self.add_player()).attributes
        self.assertEqual(attributes["skipped_count"], 2)
        self.assertEqual(attributes["last_skipped_title"], SKIPPED_TITLE)
        self.assertEqual(attributes["last_skipped_reason"], "damaged")
        self.assertNotIn("queue_position", attributes)
        self.assertIn("last_skipped_title", type(self.entity())._unrecorded_attributes)

    async def test_writes_only_changes_and_never_polls(self):
        await self.add_player()
        writes = []
        entity = self.entity()
        self.assertFalse(entity.should_poll)
        self.assertEqual(media_player.PARALLEL_UPDATES, 0)
        self.assertIsNone(entity.parallel_updates)
        self.assertFalse(hasattr(entity, "async_update") or hasattr(entity, "update"))
        with patch.object(entity, "async_write_ha_state", side_effect=lambda: writes.append(1)):
            self.runtime.publish()
            self.runtime.publish(unconfirmed=True)
            self.assertEqual(len(writes), 0)
            paused = snapshot(PlayerState.PAUSED)
            self.runtime.publish(snapshot=paused)
            self.assertEqual(len(writes), 1)
            # The same standstill, reported again later.
            again = snapshot(PlayerState.PAUSED, received=paused.received + 9,
                             track=track(sample_age_ms=4_000))
            self.runtime.publish(snapshot=again)
            self.assertEqual(len(writes), 1)
            self.runtime.publish(snapshot=snapshot(PlayerState.PAUSED, queue=Queue(4, 12, False)))
            self.assertEqual(len(writes), 2)

    async def test_registry_and_removal(self):
        await self.add_player()
        entry = er.async_get(self.hass).async_get(PLAYER)
        self.assertEqual(entry.unique_id, f"{UNIQUE_ID}_player")
        self.assertEqual(len(self.runtime.listeners), 1)
        await self.entity().async_remove()
        self.assertEqual(self.runtime.listeners, [])

    async def test_buttons(self):
        await self.add_player()
        for service, data, command in (
            ("media_play", {}, Command("resume")),
            ("media_pause", {}, Command("pause")),
            ("media_stop", {}, Command("stop")),
            ("media_next_track", {}, Command("next")),
            ("media_previous_track", {}, Command("previous")),
            ("media_seek", {"seek_position": 12.5},
             Command("seek", position_ms=12_500, track_instance=7)),
        ):
            with self.subTest(service=service):
                await self.call(service, **data)
                self.assertEqual(self.runtime.commands.pop(), (command, True))
                self.assertEqual(self.runtime.commands, [])

    async def test_volume(self):
        self.runtime.snapshot = snapshot(volume=40)
        state = await self.add_player()
        self.assertEqual(state.attributes["volume_level"], 0.4)
        self.assertNotIn("is_volume_muted", state.attributes)
        self.assertEqual(state.attributes["supported_features"], ACTIVE | Feature.SEEK | Feature.VOLUME_SET)
        for level, percent in ((0, 0), (0.29, 29), (0.555, 56), (1, 100)):
            await self.call("volume_set", volume_level=level)
            self.assertEqual(self.runtime.volumes.pop(), (percent, True))
        await self.call("volume_set", Context(), volume_level=0.2)
        self.assertEqual(self.runtime.volumes.pop(), (20, False))
        self.assertEqual(self.runtime.commands, [])
        # Also while nothing plays, and a change alone is shown.
        self.runtime.publish(snapshot=snapshot(PlayerState.STOPPED, volume=0))
        self.assertEqual(self.state().attributes["supported_features"], IDLE | Feature.VOLUME_SET)
        self.assertEqual(self.state().attributes["volume_level"], 0)
        self.runtime.publish(snapshot=snapshot(PlayerState.STOPPED, volume=7))
        self.assertEqual(self.state().attributes["volume_level"], 0.07)

    async def test_names_from_the_file(self):
        self.runtime.snapshot = snapshot()
        attributes = (await self.add_player()).attributes
        self.assertEqual(attributes["media_title"], TITLE)
        for name in ("media_artist", "media_album_name"):
            self.assertNotIn(name, attributes)
        for paused in (False, True):
            state = PlayerState.PAUSED if paused else PlayerState.PLAYING
            for tags, title in ((Tags("Synthetic name", "Synthetic artist", "Synthetic album"), "Synthetic name"),
                                (Tags(None, "Synthetic artist", None), TITLE)):
                with self.subTest(paused=paused, title=title):
                    self.runtime.publish(snapshot=snapshot(state, tags=tags))
                    attributes = self.state().attributes
                    self.assertEqual(attributes["media_title"], title)
                    self.assertEqual(attributes["media_artist"], "Synthetic artist")
                    self.assertEqual(attributes.get("media_album_name"), tags.album)
        # They never stay for the next track.
        self.runtime.publish(snapshot=snapshot())
        self.assertNotIn("media_artist", self.state().attributes)

    async def test_a_book_that_is_copied_first(self):
        self.runtime.copies_first = True
        await self.add_player()
        stopped, playing, paused = PlayerState.STOPPED, PlayerState.PLAYING, PlayerState.PAUSED
        play = Feature.PLAY
        for player, copy, state, title, features in (
            (stopped, preparing(), "buffering", BOOK, IDLE | Feature.PAUSE),
            (stopped, preparing("held"), "idle", None, IDLE | play | Feature.PAUSE),
            (stopped, preparing("ready"), "idle", None, IDLE | play | Feature.PAUSE),
            (stopped, preparing("failed", error="library_io"), "idle", None, IDLE | play | Feature.PAUSE),
            (PlayerState.FAILED, preparing(), "buffering", BOOK, IDLE | Feature.PAUSE),
            (playing, preparing(), "playing", TITLE, ACTIVE | Feature.SEEK),
            (paused, preparing("held"), "paused", TITLE, ACTIVE | Feature.SEEK),
        ):
            with self.subTest(player=player, copy=copy.state):
                error = "library_io" if player is PlayerState.FAILED else None
                self.runtime.publish(snapshot=snapshot(player, preparing=copy, error=error))
                shown = self.state()
                self.assertEqual((shown.state, shown.attributes.get("media_title")), (state, title))
                self.assertEqual(shown.attributes["supported_features"], features)
                self.assertEqual(shown.attributes["copy_title"], BOOK)
                self.assertEqual(shown.attributes["copy_percent"], copy.percent)
                self.assertEqual("media_position" in shown.attributes, player in (playing, paused))
        self.runtime.publish(snapshot=snapshot(preparing=preparing("ready"), control_allowed=False))
        self.assertEqual(self.state().attributes["supported_features"], Feature(0))
        self.runtime.publish(snapshot=snapshot())
        self.assertNotIn("copy_title", self.state().attributes)
        self.assertLessEqual({"copy_title", "copy_percent"}, type(self.entity())._unrecorded_attributes)

    async def test_play_starts_the_copy_only_if_nothing_can_be_resumed(self):
        await self.add_player()
        for state in ("held", "ready", "failed"):
            copy = preparing(state, error="library_io" if state == "failed" else None)
            self.runtime.publish(snapshot=snapshot(PlayerState.STOPPED, preparing=copy))
            await self.call("media_play")
            self.assertEqual(self.runtime.commands.pop(), (Command("play", id=FOLDER_ID), True))
            # Which book is a choice, so an automation cannot make it.
            await self.assert_refused("automation_cannot_choose", self.call("media_play", Context()))
        for shown in (snapshot(PlayerState.PAUSED, preparing=preparing("ready")), snapshot(PlayerState.PAUSED)):
            self.runtime.publish(snapshot=shown)
            await self.call("media_play")
            self.assertEqual(self.runtime.commands.pop(), (Command("resume"), True))
        self.assertEqual(self.runtime.commands, [])

    async def test_a_pause_keeps_a_book_from_starting(self):
        self.runtime.copies_first = True
        self.runtime.snapshot = snapshot(PlayerState.STOPPED, preparing=preparing())
        await self.add_player()
        # The player heeds a pause while nothing plays, and rejects it all the same.
        self.runtime.reply = Reply("rejected", "not_active")
        for context, person in ((Context(), False), (None, True)):
            await self.call("media_pause", context)
            self.assertEqual(self.runtime.commands.pop(), (Command("pause"), person))
        for reply, key in ((Reply("unknown"), "command_unconfirmed"), (Refused("automation_refused"), "automation_refused")):
            self.runtime.reply = reply
            await self.assert_refused(key, self.call("media_pause"))
        # The news can come before the reply. What counts is the moment of the call.
        self.runtime.reply = Reply("rejected", "not_active")
        self.runtime.waiting["pause"] = release = asyncio.Event()
        self.runtime.commands.clear()
        pause = self.hass.async_create_task(self.call("media_pause"))
        while not self.runtime.commands:
            await asyncio.sleep(0)
        self.runtime.publish(snapshot=snapshot(PlayerState.STOPPED, preparing=preparing("held")))
        self.assertEqual(self.state().state, "idle")
        release.set()
        await pause
        # A book chosen just now: the player has not told of it yet.
        self.runtime.waiting.clear()
        self.runtime.publish(snapshot=snapshot(PlayerState.STOPPED))
        await self.call("media_pause", Context())
        self.assertEqual(self.runtime.commands.pop(), (Command("pause"), False))
        # A Stop that came while the pause waited has done the same, whatever played.
        for state in (PlayerState.STOPPED, PlayerState.PLAYING):
            self.runtime.reply = Reply("error", "cancelled")
            self.runtime.publish(snapshot=snapshot(state))
            await self.call("media_pause", Context())
        self.runtime.reply = Reply("rejected", "not_active")
        # While something plays, or with a player that never copies, it is an ordinary error.
        self.runtime.reply = Reply("rejected", "not_active")
        self.runtime.publish(snapshot=snapshot())
        await self.assert_refused("nothing_playing", self.call("media_pause"))
        self.runtime.copies_first = False
        self.runtime.publish(snapshot=snapshot(PlayerState.STOPPED))
        with self.assertRaises(ServiceNotSupported):
            await self.call("media_pause")
        await self.assert_refused("nothing_playing", self.entity().async_media_pause())

    async def press(self, context=None):
        await self.hass.services.async_call(
            "button", "press", {"entity_id": CANCEL}, blocking=True, context=context or Context(user_id=PERSON))

    async def test_cancel_copy(self):
        self.runtime.snapshot = snapshot(PlayerState.STOPPED)
        await self.add_button()
        self.assertEqual(self.state(CANCEL).state, "unavailable")
        await self.press()
        self.assertEqual(self.runtime.commands, [])
        for state in ("copying", "held", "ready", "failed"):
            copy = preparing(state, error="library_io" if state == "failed" else None)
            for player in (PlayerState.STOPPED, PlayerState.PLAYING):
                self.runtime.publish(snapshot=snapshot(player, preparing=copy))
                self.assertNotEqual(self.state(CANCEL).state, "unavailable")
                await self.press()
                self.assertEqual(self.runtime.commands.pop(), (Command("cancelPreparing"), True))
        await self.press(Context())
        self.assertEqual(self.runtime.commands.pop(), (Command("cancelPreparing"), False))
        self.runtime.reply = Reply("rejected", "not_active")
        await self.press()  # it is gone already, as wanted
        for reply, key in ((Reply("unknown"), "command_unconfirmed"), (Refused("still_checking"), "still_checking")):
            self.runtime.reply = reply
            await self.assert_refused(key, self.press())
        for changes in ({"snapshot": snapshot(preparing=copy, control_allowed=False)},
                        {"snapshot": snapshot(preparing=copy), "access": Access.WAITING}):
            self.runtime.publish(**changes)
            self.assertEqual(self.state(CANCEL).state, "unavailable")

    async def test_busy_does_not_speak_of_copying_if_the_player_copies_by_itself(self):
        await self.add_player()
        self.runtime.reply = Reply("rejected", "library_busy")
        for copies_first, key in ((False, "storage_busy"), (True, "storage_slow")):
            self.runtime.copies_first = copies_first
            await self.assert_refused(key, self.play())

    async def test_repeat_and_shuffle(self):
        both = Feature.REPEAT_SET | Feature.SHUFFLE_SET
        self.runtime.snapshot = snapshot(modes=Modes("all", False, True))
        state = await self.add_player()
        self.assertEqual((state.attributes["repeat"], state.attributes["shuffle"]), ("all", False))
        self.assertEqual(state.attributes["supported_features"], ACTIVE | Feature.SEEK | both)
        for service, data, command in (
            *(("repeat_set", {"repeat": mode}, Command("repeat", mode=mode)) for mode in ("off", "all", "one")),
            *(("shuffle_set", {"shuffle": on}, Command("shuffle", on=on)) for on in (True, False)),
        ):
            for context, person in ((None, True), (Context(), False)):  # it chooses no music
                await self.call(service, context, **data)
                self.assertEqual(self.runtime.commands.pop(), (command, person))
        # A change alone is shown, also while nothing plays.
        self.runtime.publish(snapshot=snapshot(PlayerState.STOPPED, modes=Modes("one", True, True)))
        self.assertEqual(self.state().attributes["supported_features"], IDLE | both)
        self.assertEqual((self.state().attributes["repeat"], self.state().attributes["shuffle"]), ("one", True))
        for shown in (snapshot(), snapshot(modes=Modes("all", True, True), control_allowed=False)):
            self.runtime.publish(snapshot=shown)
            for service, data in (("repeat_set", {"repeat": "off"}), ("shuffle_set", {"shuffle": True})):
                with self.assertRaises(ServiceNotSupported):
                    await self.call(service, **data)
        self.assertEqual(self.runtime.commands, [])

    async def test_repeat_and_shuffle_during_a_book(self):
        """They change nothing now, and count for the next folder. An automation must not fail."""
        self.runtime.snapshot = snapshot(modes=Modes("off", False, False))
        before = await self.add_player()
        self.assertEqual(
            before.attributes["supported_features"], ACTIVE | Feature.SEEK | Feature.REPEAT_SET | Feature.SHUFFLE_SET)
        await self.call("shuffle_set", Context(), shuffle=True)
        await self.call("repeat_set", Context(), repeat="all")
        self.assertEqual(self.runtime.commands, [
            (Command("shuffle", on=True), False), (Command("repeat", mode="all"), False)])
        self.runtime.publish(snapshot=replace(self.runtime.snapshot, modes=Modes("all", True, False)))
        after = self.state()
        self.assertEqual((after.attributes["repeat"], after.attributes["shuffle"]), ("all", True))
        for name in ("media_title", "queue_position", "queue_length", "media_position"):
            self.assertEqual(after.attributes[name], before.attributes[name], name)

    async def test_quick_volume_steps_add_up(self):
        self.runtime.snapshot = snapshot(volume=75)
        await self.add_player()
        for _ in range(4):
            await self.call("volume_up")
        # The screen still shows 75. At the end of the scale nothing is sent.
        self.assertEqual([percent for percent, _ in self.runtime.volumes], [85, 95, 100])
        await self.call("volume_down")
        self.assertEqual(self.runtime.volumes[-1], (90, True))

    async def test_no_volume_with_an_older_player_or_view_only(self):
        for shown in (snapshot(), snapshot(volume=40, control_allowed=False)):
            self.runtime.snapshot = shown
            await self.add_player()
            for service, data in (("volume_set", {"volume_level": 0.5}), ("volume_up", {}), ("volume_down", {})):
                with self.assertRaises(ServiceNotSupported):
                    await self.call(service, **data)
            self.assertEqual(self.state().attributes.get("volume_level"), shown.volume and 0.4)
            await self.entity().async_remove()
        self.assertEqual(self.runtime.volumes, [])

    async def test_a_volume_that_failed_says_so(self):
        self.runtime.snapshot = snapshot(volume=40)
        await self.add_player()
        for reply, key in ((Reply("unknown"), "command_unconfirmed"), (Refused("still_checking"), "still_checking")):
            self.runtime.reply = reply
            await self.assert_refused(key, self.call("volume_set", volume_level=0.5))
        self.assertEqual(len(self.runtime.volumes), 2)

    async def test_automation_buttons_are_marked(self):
        await self.add_player()
        for context in (
            Context(), Context(user_id=MACHINE),
            Context(user_id=PERSON, parent_id=Context().id),
            Context(user_id=PERSON, id=ulid_at_time(time.time() - 6)),
        ):
            await self.call("media_stop", context)
            self.assertEqual(self.runtime.commands.pop(), (Command("stop"), False))

    async def test_person(self):
        person = Context(user_id=PERSON)
        self.assertTrue(await is_person(self.hass, person))
        recent = Context(user_id=PERSON, id=ulid_at_time(time.time() - 4))
        self.assertTrue(await is_person(self.hass, recent))
        for context in (
            None, Context(user_id="synthetic-unknown"),
            Context(user_id=PERSON, id="not a ulid"), Context(user_id=FORMER),
            Context(user_id=PERSON, id=ulid_at_time(time.time() - 5.2)),
            Context(user_id=PERSON, id=ulid_at_time(time.time() + 60)),
        ):
            self.assertFalse(await is_person(self.hass, context))

    async def test_outcomes_reach_the_caller_and_nothing_is_repeated(self):
        await self.add_player()
        for reply, key in (
            (Reply("unknown"), "command_unconfirmed"),
            (Reply("not_sent"), "player_closed"),
            (Refused("still_checking"), "still_checking"),
        ):
            self.runtime.reply = reply
            self.runtime.commands.clear()
            await self.assert_refused(key, self.call("media_next_track"))
            self.assertEqual(len(self.runtime.commands), 1)
        self.assertEqual(self.state().state, "playing")

    async def test_stop_overtakes_play_and_browse(self):
        await self.add_player()
        release = asyncio.Event()
        self.runtime.waiting["play"] = release
        browsing = asyncio.Event()

        async def slow(id):
            await browsing.wait()
            return page()

        self.runtime.browse_folder = slow
        play = self.hass.async_create_task(
            self.call("play_media", media_content_id=TRACK, media_content_type="music"))
        browse = self.hass.async_create_task(self.entity().async_browse_media())
        while not self.runtime.commands:
            await asyncio.sleep(0)
        async with asyncio.timeout(2):
            await self.call("media_stop")
        self.assertEqual([item[0].kind for item in self.runtime.commands], ["play", "stop"])
        self.assertFalse(play.done() or browse.done())
        release.set()
        browsing.set()
        await asyncio.gather(play, browse)

    async def test_view_only_offers_nothing(self):
        self.runtime.snapshot = snapshot(control_allowed=False)
        await self.add_player()
        for service in ("media_stop", "media_play", "media_next_track"):
            with self.assertRaises(ServiceNotSupported):
                await self.call(service)
        self.assertEqual(self.runtime.commands, [])

    def play(self, media_id=TRACK, context=None, **data):
        return self.call("play_media", context, media_content_id=media_id,
                         media_content_type="music", **data)

    async def test_people_play_what_they_chose(self):
        await self.add_player()
        for media_id, id in ((TRACK, TRACK_ID), (FOLDER, FOLDER_ID)):
            await self.play(media_id)
            self.assertEqual(self.runtime.commands.pop(), (Command("play", id=id), True))
        await self.play(enqueue="play")
        await self.play(enqueue="replace")
        self.assertEqual(len(self.runtime.commands), 2)

    async def test_play_media_refusals_in_order(self):
        await self.add_player()
        machine = Context()
        await self.assert_refused("folder_cut", self.play("cassist:note", machine))
        for media_id in ("https://media.example/a.mp3", "media-source://tts/x",
                         "cassist:x:track:short", TRACK + "\n"):
            await self.assert_refused("only_own_music", self.play(media_id, machine))
        await self.assert_refused("only_own_music", self.play(announce=True, context=machine))
        for enqueue in ("add", "next"):
            with self.assertRaises(ServiceNotSupported):
                await self.play(enqueue=enqueue, context=machine)
        self.runtime.instance = "AnotherInstance"
        await self.assert_refused("automation_cannot_choose", self.play(context=machine))
        await self.assert_refused("item_gone", self.play())
        self.assertEqual(self.runtime.commands, [])

    async def test_seek_limits(self):
        await self.add_player()
        for position in (604_801, float("nan"), float("inf"), -1):
            await self.assert_refused("position_refused", self.entity().async_media_seek(position))
        self.runtime.publish(snapshot=snapshot(track=None))
        await self.assert_refused("nothing_playing", self.entity().async_media_seek(1))
        self.assertEqual(self.runtime.commands, [])

    async def test_browse_root(self):
        await self.add_player()
        self.runtime.listing = page([folder("Synthetic folder"), folder("Another")])
        shown = (await self.entity().async_browse_media()).as_dict()
        self.assertEqual(self.runtime.browsed, [None])
        self.assertEqual(shown["title"], "Music on this player")
        self.assertEqual(shown["media_content_id"], FOLDER)
        self.assertEqual((shown["media_class"], shown["children_media_class"]), ("directory", "music"))
        self.assertFalse(shown["can_play"])
        self.assertEqual(shown["not_shown"], 0)
        self.assertEqual([child["title"] for child in shown["children"]], ["Synthetic folder", "Another"])
        self.assertTrue(all(c["can_expand"] and not c["can_play"] for c in shown["children"]))

    async def test_browse_folder_with_tracks_and_note(self):
        await self.add_player()
        self.runtime.listing = page(
            [folder("Extras"), file("1 Synthetic")], title="Synthetic folder", truncated=True)
        shown = (await self.entity().async_browse_media("directory", FOLDER)).as_dict()
        self.assertEqual(self.runtime.browsed, [FOLDER_ID])
        self.assertEqual(shown["title"], "Synthetic folder")
        self.assertTrue(shown["can_play"])
        note, extras, song = shown["children"]
        self.assertEqual(note["title"], "Not everything is shown. Folder too long.")
        self.assertEqual(note["media_content_id"], "cassist:note")
        self.assertFalse(note["can_play"] or note["can_expand"])
        self.assertTrue(extras["can_expand"] and not extras["can_play"])
        self.assertEqual((song["media_class"], song["media_content_id"]), ("music", TRACK))
        self.assertTrue(song["can_play"] and not song["can_expand"])

    async def test_browse_texts_are_in_the_language_of_the_server(self):
        await self.add_player()
        self.hass.config.language = "de"
        asked = []

        async def translations(_hass, language, category, integrations):
            asked.append((language, category, integrations))
            return {f"component.{DOMAIN}.common.library_root": "Synthetische Musik"}

        with patch.object(browse, "async_get_translations", translations):
            shown = await self.entity().async_browse_media()
        self.assertEqual(asked, [("de", "common", {DOMAIN})])
        self.assertEqual(shown.title, "Synthetische Musik")

    async def test_empty_folder(self):
        await self.add_player()
        self.runtime.listing = page(title="Empty")
        shown = (await self.entity().async_browse_media("directory", FOLDER)).as_dict()
        self.assertEqual((shown["children"], shown["can_play"]), ([], False))

    async def test_browse_problems(self):
        await self.add_player()
        browse = self.entity().async_browse_media
        for media_id in (TRACK, "cassist:note", "https://media.example/",
                         f"cassist:AnotherInstance:folder:{FOLDER_ID}"):
            with self.assertRaises(BrowseError) as failure:
                await browse("directory", media_id)
            self.assertEqual(failure.exception.translation_key, "browse_gone")
        self.assertEqual(self.runtime.browsed, [])
        for problem, key in (
            (RequestFailed("cursor_expired"), "browse_expired"),
            (RequestFailed("lost"), "browse_closed"),
            (Refused("browse_busy"), "browse_busy"),
            (Refused("browse_slow"), "browse_slow"),
        ):
            self.runtime.listing = problem
            with self.assertRaises(BrowseError) as failure:
                await browse()
            self.assertEqual(failure.exception.translation_key, key)
            self.assertIsNone(failure.exception.__cause__)
        # What Core puts in front of the person. Core 2026.10 drops the last full stop.
        self.assertEqual(
            str(failure.exception).removesuffix("."),
            "The folder took too long to open. Check the player's disk, network "
            "storage or music server, then try again",
        )

    async def test_player_restarts_while_browsing(self):
        await self.add_player()

        async def restarts(id):
            self.runtime.instance = "AnotherInstance"
            return page([file("1 Synthetic")])

        self.runtime.browse_folder = restarts
        with self.assertRaises(BrowseError) as failure:
            await self.entity().async_browse_media()
        self.assertEqual(failure.exception.translation_key, "browse_closed")

    async def test_logs_hold_no_titles_or_identifiers(self):
        records = []
        handler = logging.Handler(0)
        handler.emit = lambda record: records.append(record.getMessage())
        logger = logging.getLogger(f"custom_components.{DOMAIN}")
        logger.addHandler(handler)
        self.addCleanup(logger.removeHandler, handler)
        self.addCleanup(logger.setLevel, logger.level)
        logger.setLevel(logging.DEBUG)
        await self.add_player()
        self.runtime.reply = Reply("unknown")
        await self.assert_refused("command_unconfirmed", self.play())
        self.runtime.publish(snapshot=snapshot(skipped=SKIPS))
        self.assertEqual(records, [])


if __name__ == "__main__":
    unittest.main()
