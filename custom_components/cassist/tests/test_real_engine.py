"""The end-to-end tests once more, against the real engine.

The same test bodies as with the made-up engines, on a real Core: pairing window,
rooms, reconnecting, repairs and removal. Needs a built engine that speaks the router API:

    CASSIST_SYNTHETIC_PLAYER=/path/to/cassist-engine python -B -m \\
        custom_components.cassist.tests.test_real_engine

Without it this ends with an error, and nothing of this is proven.
WRITTEN BEFORE SUCH AN ENGINE EXISTED, so nobody has seen these tests pass. What they
assume of its test home stands in one place, ``HOME`` in real_engine.py.
One computer, loopback, no speaker, no frontend. One more test uses the real
ffmpeg, which must be installed, and checks what a speaker would get.
"""

import asyncio
import os
import time
import unittest

from homeassistant.config_entries import SOURCE_USER
from homeassistant.data_entry_flow import FlowResultType

from custom_components.cassist.const import DOMAIN
from custom_components.cassist.tests import (
    test_end_to_end,
    test_interruptions,
    test_pairing_again,
    test_unreadable_file,
)
from custom_components.cassist.tests.real_engine import (
    HOME,
    LIMIT,
    VARIABLE,
    RealEngine,
    SoundEngine,
)
from custom_components.cassist.tests.router_scenes import Scenes

DONE = "CASSIST_HA_REAL_PLAYER_OK"
MINIMUM = 40
RESULT = "CASSIST_REAL_PLAYER_RESULT"  # names a file for the two numbers
# Only a made-up engine can do what these need. Every other test runs here too,
# also one that is added later.
FAKE_ONLY = {
    "a reply that is lost": {"test_a_lost_pairing_leaves_a_repair_until_it_is_done"},
    "a refused code at will": {"test_after_an_error_in_the_form"},
    "a moment inside the engine": {
        "test_while_a_command_is_open", "test_while_a_command_is_open_just_after_pairing_again",
        "test_while_the_answer_is_on_its_way", "test_while_the_player_is_opened",
        "test_a_lost_answer_is_found_after_the_break",
    },
    "503 right after pairing": {
        "test_at_paired_but_not_connected", "test_while_pairing_again", "test_try_again_twice_adds_one_player",
        "test_two_windows_for_one_player", "test_browser_lost_while_entities_load_then_a_restart",
        "test_browser_lost_then_a_minute_of_music_then_a_restart",
        "test_browser_lost_while_entities_load_then_a_reload", "test_browser_lost_then_a_crash",
    },
}


def setUpModule():
    """Without an engine this is an error, whoever starts it. "OK, all skipped" would look like a pass."""
    if not os.environ.get(VARIABLE):
        raise RuntimeError(f"NOT RUN, SO NOTHING IS PROVEN: {VARIABLE} names no engine")


class RealPlayer:
    """What differs with the real player, and nothing else."""

    def make_engine(self):
        return RealEngine()

    async def until(self, condition):
        async with asyncio.timeout(LIMIT):
            while not condition():
                await asyncio.sleep(0.01)

    async def shows(self, status):
        """A real player may need longer, or ask us to come again. Let that time pass."""
        end = time.monotonic() + LIMIT
        while (shown := self.state(test_end_to_end.STATUS)) != status:
            if time.monotonic() > end:
                self.fail(f"{status!r} expected, not {shown!r}")
            if shown == "reconnecting":
                self.time.advance(2)
            await asyncio.sleep(0.05)

    def assert_accepted(self, number):
        self.assertEqual(len(self.engine.paired()), number)
        self.assertEqual(len(self.engine._tokens), number)

    def assert_upgrades(self, least):
        # Attempts while it was starting count as well.
        self.assertGreaterEqual(self.engine.upgrades, least)

    async def engine_leaves(self):
        self.assertTrue(await self.engine.stop())

    async def engine_returns(self):
        await self.engine.start()

    async def pairings_are_removed(self):
        self.engine.forget_pairings()

    async def play(self):
        """Somebody chooses a folder with a bad file; the engine tells what it skipped."""
        root = (await self.call("browse_media", response=True))[test_end_to_end.PLAYER]
        album = next(child for child in root.children if child.can_expand)
        await self.call("play_media", media_content_id=album.media_content_id, media_content_type=album.media_content_type)
        await self.until(lambda: self.state() == "playing" and self.shown("skipped_count"))
        self.engine.requests.clear()  # the tests count what comes after it

    def shown(self, name):
        return self.hass.states.get(test_end_to_end.PLAYER).attributes.get(name)


def _with_real_player(name, case):
    left_out = {test: None for tests in FAKE_ONLY.values() for test in tests if hasattr(case, test)}
    return type(name, (RealPlayer, case), {"__module__": __name__, **left_out})


EndToEndTest = _with_real_player("EndToEndTest", test_end_to_end.EndToEndTest)
CrashTest = _with_real_player("CrashTest", test_interruptions.CrashTest)
ClosedWindowTest = _with_real_player("ClosedWindowTest", test_interruptions.ClosedWindowTest)
PairingAgainTest = _with_real_player("PairingAgainTest", test_pairing_again.PairingAgainTest)
UnreadableFileTest = _with_real_player("UnreadableFileTest", test_unreadable_file.UnreadableFileTest)


class SoundTest(RealPlayer, test_end_to_end.WholeCase):
    """Real files through the real ffmpeg, up to what the sound card would get."""

    def make_engine(self):
        return SoundEngine()

    def names(self):
        return tuple(self.shown(name) for name in ("media_title", "media_artist", "media_album_name"))

    async def test_a_folder_of_real_music(self):
        engine, near = self.engine, 0.3  # seconds; the pipe to the card holds a little
        one, two, three, four = (pitch for _, pitch, _ in engine.TRACKS)
        long = [seconds for _, _, seconds in engine.TRACKS]

        def heard(pitch, pieces=None):
            return engine.seconds(engine.sound() if pieces is None else pieces, pitch)

        async def browse(**choice):
            result = await self.call("browse_media", response=True, **choice)
            return result[test_end_to_end.PLAYER].as_dict()["children"]

        await self.pair()
        folder, = await browse()
        choice = {"media_content_id": folder["media_content_id"], "media_content_type": folder["media_content_type"]}
        names = [name.rpartition(".")[0] for name, _, _ in engine.TRACKS]
        self.assertEqual([track["title"] for track in await browse(**choice)], names)

        async def pause(pitch):
            """Pause; the card got just as much of this track as the player says. Return that."""
            await self.call("media_pause")
            await self.until(lambda: self.state() == "paused")
            await self.until(lambda: engine.sound()[-20:] == [0] * 20)
            so_far = heard(pitch)
            # Home Assistant shows whole seconds.
            self.assertAlmostEqual(so_far, self.shown("media_position"), delta=near + 1)
            return so_far

        # The first one: a pause sends silence, and nothing is lost or heard twice.
        await self.call("play_media", **choice)
        await self.until(lambda: self.state() == "playing" and heard(one) > 3)
        self.assertEqual(self.shown("media_duration"), long[0])
        await self.until(lambda: self.names() == ("Synthetic: one / first", "Synthetic artist", "Synthetic album"))
        before = await pause(one)
        await asyncio.sleep(0.5)
        self.assertEqual(heard(one), before)
        await self.call("media_play")
        await self.until(lambda: self.state() == "playing" and heard(one) > before + 3)
        first = await pause(one)
        await self.call("media_play")
        await self.until(lambda: self.state() == "playing")

        # The second one: after the seek only its second half. It is paused meanwhile, so
        # that it does not matter how long the answer takes.
        await self.call("media_next_track")
        await self.until(lambda: self.names() == (names[1], "Synthetic second artist", None) and heard(two) > 1)
        self.assertEqual(self.shown("media_duration"), long[1])
        before = await pause(two)
        await self.call("media_seek", seek_position=long[1] / 2)
        at = len(engine.sound())
        await self.call("media_play")
        # It goes on by itself, to the end of the folder.
        await self.until(lambda: self.shown("media_title") == names[2])
        self.assertEqual(self.names(), (names[2], None, None))
        await self.until(lambda: self.state() == "idle")
        pieces = engine.sound()
        lengths = {
            one: (first, long[0]),
            two: (before + long[1] / 2 - near, before + long[1] / 2 + near),
            three: (long[2] - near, long[2] + near), four: (long[3] - near, long[3] + near),
        }
        # It may need a moment to open a file.
        if faults := engine.faults(pieces, lengths, silence=engine.seconds(pieces[:at], 0) + 5):
            engine.keep()
            self.fail("\n".join([*faults, engine.around(pieces, lengths)]))
        self.assertEqual(
            self.sent(), ["playHere", "pause", "resume", "pause", "resume", "next", "pause", "seek", "resume"])


class VolumeTest(RealPlayer, test_end_to_end.WholeCase):
    """The slider."""

    async def test_a_wheel_sends_few_messages(self):
        await self.pair()
        await self.call("volume_set", volume_level=0.25)
        await self.until(lambda: self.shown("volume_level") == 0.25)
        # A mouse wheel: 100 calls in about two seconds, on one connection.
        self.time.advance(5)
        upgrades, before = self.engine.upgrades, len(self.engine.requests)
        turns = []
        for step in range(100):
            turns.append(asyncio.create_task(self.call("volume_set", volume_level=(step % 60) / 100)))
            await asyncio.sleep(0.02)
            self.time.advance(0.02)
        end = time.monotonic() + LIMIT
        while not all(turn.done() for turn in turns) and time.monotonic() < end:
            await asyncio.sleep(0.02)
            self.time.advance(0.02)
        await asyncio.gather(*turns)
        await self.until(lambda: self.shown("volume_level") == 0.39)
        self.assertEqual(self.engine.upgrades, upgrades)
        sent = self.engine.requests[before:]
        self.assertTrue(1 < len(sent) <= 20, len(sent))
        self.assertEqual(sent[-1][1]["percent"], 39)


class ModesTest(RealPlayer, test_end_to_end.WholeCase):
    """Repeat and shuffle."""

    async def test_modes(self):
        await self.pair()
        await self.play()
        length = self.shown("queue_length")
        await self.call("shuffle_set", person=False, shuffle=True)
        await self.call("repeat_set", repeat="one")
        await self.until(lambda: (self.shown("repeat"), self.shown("shuffle")) == ("one", True))
        # What plays goes on, and is now the first of the folder.
        self.assertEqual((self.state(), self.shown("queue_position"), self.shown("queue_length")), ("playing", 1, length))
        # Both stay through a stop.
        await self.call("media_stop")
        await self.until(lambda: self.state() == "idle")
        self.assertEqual((self.shown("repeat"), self.shown("shuffle")), ("one", True))


class RealScenes(Scenes, unittest.IsolatedAsyncioTestCase):
    """The scenes with two rooms, which test_scenes_with_fake_engine.py runs with a made-up engine."""

    KITCHEN, LIVING, LIVE = HOME

    async def begin(self):
        self.engine = await self.enterAsyncContext(RealEngine())
        flows = self.hass.config_entries.flow
        form = await flows.async_init(DOMAIN, context={"source": SOURCE_USER})
        result = await flows.async_configure(
            form["flow_id"], {"address": self.engine.origin, "code": self.engine.code()})
        if result["type"] is FlowResultType.SHOW_PROGRESS:
            await self.hass.async_block_till_done()
            result = await flows.async_configure(form["flow_id"])
        self.assertIs(result["type"], FlowResultType.CREATE_ENTRY)
        return result["result"]

    async def cut(self):
        await self.engine.drop()


def main():
    if not os.environ.get(VARIABLE):
        raise SystemExit(f"NOT RUN, SO NOTHING IS PROVEN: {VARIABLE} names no engine")
    suite = unittest.defaultTestLoader.loadTestsFromName(__name__ if __name__ != "__main__" else
                                                        "custom_components.cassist.tests.test_real_engine")
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    if path := os.environ.get(RESULT):
        # Written whatever the result is; whether it counts is decided below.
        with open(path, "x", encoding="ascii") as numbers:
            numbers.write(f"{result.testsRun} {len(result.skipped)}\n")
    if not result.wasSuccessful() or result.testsRun < MINIMUM or result.skipped or result.expectedFailures:
        raise SystemExit(1)
    print(f"{DONE} tests={result.testsRun}", flush=True)


if __name__ == "__main__":
    main()
