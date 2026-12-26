"""The end-to-end tests once more, against the real player.

The same test bodies as with the fake engine, on a real Core: pairing window,
entities, reconnecting, quiet minute, repairs and removal. Needs a built engine:

    CASSIST_SYNTHETIC_PLAYER=/path/to/cassist-engine python -B -m \\
        custom_components.cassist.tests.test_real_engine

Without it every test here is reported as skipped, and nothing of this is proven.
One computer, loopback, no sound card, no frontend. One more test uses the real
ffmpeg, which must be installed, and checks what the sound card would get.
"""

import asyncio
import os
import time
import unittest

from custom_components.cassist.tests import (
    test_end_to_end,
    test_interruptions,
    test_pairing_again,
    test_unreadable_file,
)
from custom_components.cassist.tests.real_engine import (
    ALBUM,
    LIMIT,
    VARIABLE,
    RealEngine,
    SoundEngine,
)

DONE = "CASSIST_HA_REAL_PLAYER_OK"
MINIMUM = 37
RESULT = "CASSIST_REAL_PLAYER_RESULT"  # names a file for the two numbers
# Only the fake engine can do what these need. Every other test runs here too,
# also one that is added later.
FAKE_ONLY = {
    "a reply that is lost": {"test_a_lost_pairing_leaves_a_repair_until_it_is_done"},
    "a refused code at will": {"test_after_an_error_in_the_form"},
    "a moment inside the engine": {
        "test_while_a_command_is_open", "test_while_a_command_is_open_just_after_pairing_again",
        "test_while_the_answer_is_on_its_way", "test_while_the_player_is_opened",
    },
    "503 right after pairing": {
        "test_at_paired_but_not_connected", "test_while_pairing_again", "test_try_again_twice_adds_one_player",
        "test_two_windows_for_one_player", "test_browser_lost_while_entities_load_then_a_restart",
        "test_browser_lost_then_a_minute_of_music_then_a_restart",
        "test_browser_lost_while_entities_load_then_a_reload", "test_browser_lost_then_a_crash",
    },
}


@unittest.skipUnless(os.environ.get(VARIABLE), f"NOT RUN: {VARIABLE} names no engine")
class RealPlayer:
    """What differs with the real player, and nothing else."""

    after_stop = "working"  # it forgets the skipped files, too
    allowed_again = "stop"  # nothing is left that could be paused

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
        """Its owner starts a folder with a bad file; nobody tells us but the player."""
        await asyncio.to_thread(self.engine.owner, "play", ALBUM)
        await self.until(lambda: self.state() == "playing")
        await self.shows("skipped")

    async def block(self):
        """The player hangs for longer than a command may take, and then goes on."""
        shown = self.hass.states.get(test_end_to_end.PLAYER).attributes
        title = shown["media_title"]
        # After the last track there is no title to wait for.
        self.assertLess(shown["queue_position"], shown["queue_length"])
        # The client gives up after 5 s. From 10 s on the player would end the watch.
        self.engine.freeze()
        try:
            await self.refused("command_unconfirmed", "media_next_track")
        finally:
            self.engine.thaw()
        await self.shows("unconfirmed")
        # It did take effect, late, as the text says it may.
        await self.until(lambda: self.hass.states.get(test_end_to_end.PLAYER).attributes.get("media_title")
                         not in (None, title))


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

    def shown(self, name):
        return self.hass.states.get(test_end_to_end.PLAYER).attributes.get(name)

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
            status, so_far = engine.status(), heard(pitch)
            self.assertEqual(status["state"], "paused")
            self.assertAlmostEqual(so_far, status["renderedPositionMs"] / 1000, delta=near)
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
        await self.until(lambda: engine.status()["state"] == "stopped")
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
        self.assertEqual(self.sent(), ["play", "pause", "resume", "pause", "resume", "next", "pause", "seek", "resume"])
        self.assertIsNone(engine.status()["error"])
        _, starts, sockets, limited, *_ = engine._notes()
        self.assertEqual((sockets, limited), (0, starts))  # each time with its limits


class VolumeTest(RealPlayer, test_end_to_end.WholeCase):
    """The slider and the player's own command line show the same value."""

    def level(self):
        return self.hass.states.get(test_end_to_end.PLAYER).attributes.get("volume_level")

    def kept(self):
        """The player names its volume only if it is not full."""
        return self.engine.status().get("volume", 100)

    async def test_volume_both_ways(self):
        await self.pair()
        # Nobody has set it, so it starts at half: a new player must not be loud.
        self.assertEqual((self.state(), self.level(), self.kept()), ("idle", 0.5, 50))
        await asyncio.to_thread(self.engine.owner, "volume", "40")
        await self.until(lambda: self.level() == 0.4)
        await self.call("volume_set", volume_level=0.25)
        self.assertEqual(self.kept(), 25)
        await self.until(lambda: self.level() == 0.25)

        # A mouse wheel: 100 calls in about two seconds, on one connection.
        self.time.advance(5)
        upgrades, before = self.engine.upgrades, len(self.engine.commands)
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
        self.assertEqual(self.kept(), 39)
        await self.until(lambda: self.level() == 0.39)
        self.assertEqual(self.engine.upgrades, upgrades)
        sent = self.engine.commands[before:]
        self.assertTrue(1 < len(sent) <= 20, len(sent))
        self.assertEqual(sent[-1], {"kind": "volume", "percent": 39})

        # It outlasts a restart of the player.
        await self.engine.restart()
        await self.until(lambda: self.state() == "unavailable")
        await self.shows("working")
        self.assertEqual((self.level(), self.kept()), (0.39, 39))


class ModesTest(RealPlayer, test_end_to_end.WholeCase):
    """Repeat and shuffle, from Home Assistant and from the player's own command line."""

    def shown(self):
        state = self.hass.states.get(test_end_to_end.PLAYER).attributes
        return state.get("repeat"), state.get("shuffle")

    def kept(self):
        """The player names each only if it is on."""
        status = self.engine.status()
        return status.get("repeat", "off"), status.get("shuffle", False)

    async def test_modes_both_ways(self):
        await self.pair()
        self.assertEqual((self.state(), self.shown(), self.kept()), ("idle", ("off", False), ("off", False)))
        await asyncio.to_thread(self.engine.owner, "repeat", "all")
        await self.until(lambda: self.shown() == ("all", False))
        await self.play()
        queue = self.hass.states.get(test_end_to_end.PLAYER).attributes["queue_length"]
        await self.call("shuffle_set", person=False, shuffle=True)
        await self.call("repeat_set", repeat="one")
        self.assertEqual(self.kept(), ("one", True))
        await self.until(lambda: self.shown() == ("one", True))
        # What plays goes on, and is now the first of the folder.
        state = self.hass.states.get(test_end_to_end.PLAYER)
        self.assertEqual((state.state, state.attributes["queue_position"], state.attributes["queue_length"]),
                         ("playing", 1, queue))
        # Both stay through a stop, and end with the player.
        await self.call("media_stop")
        await self.until(lambda: self.state() == "idle")
        self.assertEqual(self.shown(), ("one", True))
        await self.engine.restart()
        await self.until(lambda: self.state() == "unavailable")
        await self.shows("working")
        self.assertEqual((self.shown(), self.kept()), (("off", False), ("off", False)))


def main():
    if not os.environ.get(VARIABLE):
        raise SystemExit(f"NOT RUN: {VARIABLE} names no engine")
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
