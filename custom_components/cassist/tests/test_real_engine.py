"""The end-to-end tests once more, against the real player.

The same test bodies as with the fake engine, on a real Core: pairing window,
entities, reconnecting, quiet minute, repairs and removal. Needs a built engine:

    CASSIST_SYNTHETIC_PLAYER=/path/to/cassist-engine python -B -m \\
        custom_components.cassist.tests.test_real_engine

Without it every test here is reported as skipped, and nothing of this is proven.
One computer, loopback, no sound card, no frontend.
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
)

DONE = "CASSIST_HA_REAL_PLAYER_OK"
MINIMUM = 34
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


def main():
    if not os.environ.get(VARIABLE):
        raise SystemExit(f"NOT RUN: {VARIABLE} names no engine")
    suite = unittest.defaultTestLoader.loadTestsFromName(__name__ if __name__ != "__main__" else
                                                        "custom_components.cassist.tests.test_real_engine")
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    if not result.wasSuccessful() or result.testsRun < MINIMUM or result.skipped or result.expectedFailures:
        raise SystemExit(1)
    print(f"{DONE} tests={result.testsRun}", flush=True)


if __name__ == "__main__":
    main()
