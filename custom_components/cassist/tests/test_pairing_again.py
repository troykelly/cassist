"""Double clicks, two windows and a quick removal, while entities load slowly.

A real Core and the fake engine, as in test_end_to_end.py. "Slowly" is an event
that the test sets, so nothing here waits for time to pass.
"""

import asyncio
import shutil
import tempfile
import unittest
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import patch

from homeassistant.data_entry_flow import FlowResultType, UnknownFlow

from custom_components.cassist import media_player, runtime
from custom_components.cassist.tests.test_end_to_end import WholeCase


class PairingAgainTest(WholeCase):
    @asynccontextmanager
    async def slow_platform(self):
        """Hold the media player's setup; yields (it has begun, let it go on)."""
        begun, go_on, real = asyncio.Event(), asyncio.Event(), media_player.async_setup_entry

        async def setup(*arguments):
            begun.set()
            await go_on.wait()
            await real(*arguments)

        with patch.object(media_player, "async_setup_entry", setup):
            try:
                yield begun, go_on
            finally:
                go_on.set()

    async def twice(self, flow_id, answer):
        """Send the same step again while the first one loads the entities."""
        configure = self.hass.config_entries.flow.async_configure
        async with asyncio.timeout(5), self.slow_platform() as (begun, go_on):
            first = asyncio.create_task(configure(flow_id, answer))
            await begun.wait()
            second = asyncio.create_task(configure(flow_id, answer))
            for _ in range(50):
                await asyncio.sleep(0)
            go_on.set()
            results = await asyncio.gather(first, second, return_exceptions=True)
        self.assertIs(results[0]["type"], FlowResultType.CREATE_ENTRY)
        self.assertIsInstance(results[1], UnknownFlow)
        await self.hass.async_block_till_done()
        await self.one_working_entry()
        self.assertEqual((self.engine.pairings, len(self.engine._tokens)), (1, 1))

    async def one_working_entry(self):
        """One entry, whose token is the only one, on disk and at the player."""
        entry, = self.hass.config_entries.async_entries("cassist")
        await self.shows("working")
        await self.call("media_stop")
        await self.core_saves()
        self.time.advance(60)
        await self.hass.async_block_till_done()
        await self.until(lambda: self.stored()["pairings"].keys() == {entry.data["pairing"]})
        await self.until(lambda: not self.stored()["attempts"])
        self.assertIn(self.stored()["pairings"][entry.data["pairing"]]["token"], self.engine._tokens)
        self.assertEqual((self.stored()["attempts"], self.issues()), ({}, {}))
        await self.restart()
        await self.shows("working")
        self.assertEqual(self.issues(), {})

    async def test_try_again_twice_adds_one_player(self):
        self.engine.upgrade = "503"
        form = await self.start_flow()
        result = await self.submit(form["flow_id"])
        self.assertEqual(result["step_id"], "connect")
        self.engine.upgrade = "accept"
        await self.twice(form["flow_id"], {})

    async def test_the_end_of_the_progress_twice_adds_one_player(self):
        form = await self.start_flow()
        self.codes.append(self.engine.code())
        result = await self.hass.config_entries.flow.async_configure(
            form["flow_id"], {"address": self.engine.origin, "code": self.codes[-1]})
        self.assertIs(result["type"], FlowResultType.SHOW_PROGRESS)
        await self.hass.async_block_till_done()
        await self.twice(form["flow_id"], None)

    async def test_two_windows_for_one_player(self):
        entry = await self.pair()
        await self.play()
        slow, quick = await self.start_flow(entry), await self.start_flow(entry)
        self.engine.upgrade = "503"
        result = await self.submit(slow["flow_id"])
        self.assertEqual(result["step_id"], "connect")
        self.engine.upgrade = "accept"
        await self.block()
        result = await self.submit(quick["flow_id"])
        self.assertEqual(result["reason"], "reconfigure_successful")

        # The other window is closed. It had paired, so its pairing needs a repair.
        flows = self.hass.config_entries.flow
        self.assertEqual(flows.async_progress(), [])
        with self.assertRaises(UnknownFlow):
            await flows.async_configure(slow["flow_id"], {})
        self.assertEqual(self.issues().keys(), {"pairing_uncertain_again"})
        self.assertEqual((self.engine.pairings, len(self.engine._tokens)), (3, 3))
        # The new token takes over the quiet minute of the old one.
        await self.shows("unconfirmed")
        await self.refused("automation_refused", "media_stop", person=False)
        self.assertEqual(self.sent(), ["next"])

        await self.fix("pairing_uncertain_again")
        await self.engine.publish(self.engine.example("watchResult", "Nothing playing")["body"]["snapshot"])
        await self.engine.settled()
        await self.core_saves()
        self.time.advance(60)
        await self.one_working_entry()

    async def removed_soon(self, *, loading):
        entry = await self.pair()
        async with asyncio.timeout(5), self.slow_platform() as (begun, go_on):
            window = await self.start_flow(entry)
            self.codes.append(self.engine.code())
            flows = self.hass.config_entries.flow
            result = await flows.async_configure(
                window["flow_id"], {"address": self.engine.origin, "code": self.codes[-1]})
            while result["type"] is FlowResultType.SHOW_PROGRESS:
                await asyncio.wait([flows._progress[window["flow_id"]]._task])
                result = await flows.async_configure(window["flow_id"])
            self.assertEqual(result["reason"], "reconfigure_successful")
            await begun.wait()
            if not loading:
                go_on.set()
                await self.shows("working")
            removal = asyncio.create_task(self.hass.config_entries.async_remove(entry.entry_id))
            for _ in range(50):
                await asyncio.sleep(0)
            go_on.set()
            await removal
        await self.hass.async_block_till_done()
        self.assertEqual(self.hass.config_entries.async_entries("cassist"), [])
        await self.engine.until(lambda: self.engine.connections == 0)
        await self.stop()
        self.assertEqual(len(self.engine._tokens), 2)
        for path in Path(self.config).rglob("*"):
            if path.is_file():
                text = path.read_text(encoding="utf-8", errors="replace")
                self.assertEqual([token for token in self.engine._tokens if token in text], [], path.name)
        self.assertEqual(self.stored()["pairings"], {})

    async def test_removed_soon_after_pairing_again(self):
        await self.removed_soon(loading=False)

    async def test_removed_while_loading_after_pairing_again(self):
        await self.removed_soon(loading=True)

    # The browser goes away. Core then cancels the request, and the setup of the
    # new entry with it, and does not save the entry by itself.

    async def disconnect(self, *, loading):
        """Lose the browser during the setup, before or while entities load."""
        self.engine.upgrade = "503"
        form = await self.start_flow()
        self.assertEqual((await self.submit(form["flow_id"]))["step_id"], "connect")
        self.engine.upgrade = "accept"
        begun = asyncio.Event()

        async def hang(*_):
            begun.set()
            await asyncio.Event().wait()

        held = (media_player, "async_setup_entry") if loading else (runtime.issues, "raise_leftovers")
        with patch.object(*held, hang), patch.object(runtime, "STOP_SECONDS", 1):
            request = asyncio.create_task(
                self.hass.config_entries.flow.async_configure(form["flow_id"], {}))
            async with asyncio.timeout(5):
                await begun.wait()
            request.cancel()
            await asyncio.wait({request})
        await self.hass.async_block_till_done()
        entry, = self.hass.config_entries.async_entries("cassist")
        return entry

    async def still_there(self, entry):
        """The same player, working, with the one token that exists."""
        kept, = self.hass.config_entries.async_entries("cassist")
        self.assertEqual((kept.entry_id, kept.data["pairing"]), (entry.entry_id, entry.data["pairing"]))
        self.assertEqual((self.engine.pairings, len(self.engine._tokens)), (1, 1))
        await self.one_working_entry()

    async def test_browser_lost_while_entities_load_then_a_restart(self):
        entry = await self.disconnect(loading=True)
        await self.saved_by_core(entry)
        await self.restart()
        await self.shows("working")
        await self.still_there(entry)

    async def test_browser_lost_then_a_minute_of_music_then_a_restart(self):
        entry = await self.disconnect(loading=False)
        await self.hass.config_entries.async_reload(entry.entry_id)
        # The setup that was cut off may leave a quiet minute; let it pass.
        await self.until(lambda: self.state() == "idle")
        self.time.advance(60)
        await self.shows("working")
        await self.saved_by_core(entry)
        await self.restart()
        await self.shows("working")
        await self.still_there(entry)

    async def test_browser_lost_while_entities_load_then_a_reload(self):
        entry = await self.disconnect(loading=True)
        self.assertTrue(await self.hass.config_entries.async_reload(entry.entry_id))
        await self.shows("working")
        await self.still_there(entry)

    async def test_browser_lost_then_a_crash(self):
        entry = await self.disconnect(loading=True)
        await self.saved_by_core(entry)
        left = Path(self.enterContext(tempfile.TemporaryDirectory()), "config")
        shutil.copytree(self.config, left)
        await self.engine.drop()
        await self.stop()
        self.config = str(left)
        await self.boot()
        await self.shows("working")  # the setup was undone, so no command was open
        await self.still_there(entry)


if __name__ == "__main__":
    unittest.main()
