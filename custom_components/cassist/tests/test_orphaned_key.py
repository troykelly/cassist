"""Someone deletes Cassist's files first and removes the player afterwards.

Core then calls nothing of ours, so the key stays. A real Core and the fake
engine, as in test_end_to_end.py. "Without our files" means that Core finds no
such integration; what it then does with the entry is its own code.
"""

import contextlib
import unittest
from pathlib import Path
from unittest.mock import patch

from homeassistant import loader
from homeassistant.config_entries import ConfigEntryDisabler, ConfigEntryState
from homeassistant.data_entry_flow import FlowResultType
from homeassistant.helpers import issue_registry as ir
from homeassistant.helpers.translation import async_get_translations

from custom_components.cassist.storage import PairingFile
from custom_components.cassist.tests import test_end_to_end
from custom_components.cassist.tests.fake_engine import FakeEngine
from custom_components.cassist.tests.test_interruptions import InterruptedCase

ORPHANED = "pairing_orphaned"


class OrphanedKeyTest(InterruptedCase):
    @contextlib.asynccontextmanager
    async def without_our_files(self):
        """One run of Core that does not find the integration."""
        real = test_end_to_end.async_setup_component

        async def setup(hass, domain, config):
            loaded = await real(hass, domain, config)
            self.assertEqual(loaded, domain != "cassist")
            return True

        await self.stop()
        with (
            patch.object(loader, "_get_custom_components", lambda _hass: {}),
            patch.object(test_end_to_end, "async_setup_component", setup),
        ):
            await self.boot()
            yield self.hass.config_entries.async_entries("cassist")
            await self.hass.async_block_till_done()
            await self.stop()

    async def settled_pair(self):
        """A player that has worked for longer than a minute."""
        entry = await self.pair()
        await self.settled()
        return entry

    async def settled(self):
        """The player works for longer than a minute, and Core saves."""
        # Status names only the first player, so ask this engine.
        await self.engine.settled()
        await self.hass.async_block_till_done()
        await self.core_saves()
        self.time.advance(60)
        await self.hass.async_block_till_done()
        await self.until(lambda: not self.stored()["attempts"])

    async def orphan(self):
        """Remove every player while our files are missing, and put them back."""
        async with self.without_our_files() as entries:
            self.assertTrue(entries)
            for entry in entries:
                self.assertIs(entry.state, ConfigEntryState.NOT_LOADED)
                await self.hass.config_entries.async_remove(entry.entry_id)
        self.assertTrue(self.tokens())  # or this would prove nothing
        await self.boot()

    async def texts(self):
        return await async_get_translations(self.hass, "en", "issues", {"cassist"})

    def assert_no_key_on_disk(self, *engines):
        for path in Path(self.config).rglob("*"):
            if path.is_file():
                text = path.read_text(encoding="utf-8", errors="replace")
                for engine in engines or (self.engine,):
                    self.assertFalse([token for token in engine._tokens if token in text], path.name)

    async def test_the_key_goes_and_one_repair_stays_until_done(self):
        await self.settled_pair()
        await self.orphan()
        # Only being installed again changes nothing, as the guide says.
        await self.hass.async_block_till_done()
        self.assertEqual((len(self.tokens()), self.issues()), (1, {}))
        await self.start_flow()
        self.assert_no_key_on_disk()
        self.assertEqual(self.issues().keys(), {ORPHANED})
        self.assertLessEqual(
            {"paired_command", "unpair_command"}, self.issues()[ORPHANED].translation_placeholders.keys())

        await self.restart()
        self.assertEqual(self.issues().keys(), {ORPHANED})
        # The guide says to answer it before the files go again: this is why.
        self.assertTrue(await self.texts())
        async with self.without_our_files():
            self.assertEqual((self.issues().keys(), await self.texts()), ({ORPHANED}, {}))
        await self.boot()
        self.assertIs((await self.fix(ORPHANED))["type"], FlowResultType.CREATE_ENTRY)
        await self.restart()
        await self.start_flow()
        self.assertEqual(self.issues(), {})
        self.assertEqual(self.engine.pairings, 1)

    async def test_a_new_pairing_works_and_keeps_the_repair(self):
        await self.settled_pair()
        await self.orphan()
        await self.pair()
        self.assertEqual(self.issues().keys(), {ORPHANED})
        await self.call("media_stop")
        self.assertEqual((self.sent(), len(self.tokens())), (["stop"], 1))
        await self.restart()
        await self.shows("working")
        self.assertEqual(self.issues().keys(), {ORPHANED})

    async def test_in_the_first_minute_there_is_only_the_other_repair(self):
        await self.pair()
        await self.core_saves()
        self.assertTrue(self.stored()["attempts"])
        await self.orphan()
        await self.start_flow()
        self.assert_no_key_on_disk()
        self.assertEqual(self.issues().keys(), {"pairing_uncertain"})

    async def test_two_players_give_one_repair(self):
        await self.settled_pair()
        first = self.engine
        self.engine = await self.enterAsyncContext(FakeEngine())
        await self.settled_pair()
        self.assertEqual(len(self.tokens()), 2)
        await first.until(lambda: first.watching)
        await self.orphan()
        await self.start_flow()
        self.assert_no_key_on_disk(first, self.engine)
        self.assertEqual([issue.translation_key for issue in self.issues().values()], [ORPHANED])

    async def test_a_second_time_there_is_a_new_repair(self):
        """Whatever the owner did with the first one, and never two at once."""
        for answer in ("done", "ignored", "nothing yet"):
            with self.subTest(answer):
                await self.settled_pair()
                await self.orphan()
                await self.start_flow()
                first = self.issues()[ORPHANED].issue_id
                if answer == "done":
                    await self.fix(ORPHANED)
                elif answer == "ignored":
                    ir.async_ignore_issue(self.hass, "cassist", first, True)
                await self.settled_pair()
                await self.orphan()
                await self.start_flow()
                self.assert_no_key_on_disk()
                issue = self.issues()[ORPHANED]
                self.assertNotEqual(issue.issue_id, first)
                self.assertIsNone(issue.dismissed_version)
                self.assertEqual(
                    [key for key in ir.async_get(self.hass).issues if key[0] == "cassist"],
                    [("cassist", issue.issue_id)])
                await self.fix(ORPHANED)
                self.assertEqual(self.issues(), {})

    async def test_killed_between_the_deletion_and_the_repair(self):
        await self.settled_pair()
        await self.orphan()
        left, recover = [], PairingFile.recover

        async def killed(file):
            result = await recover(file)
            left.append(self.copy())
            return result

        with patch.object(PairingFile, "recover", killed):
            await self.start_flow()
        await self.crash(left[0])
        self.assertEqual((self.tokens(), self.issues()), (set(), {}))
        await self.start_flow()
        self.assertEqual(self.issues().keys(), {ORPHANED})

    async def test_the_files_come_back_before_the_player_is_removed(self):
        entry = await self.settled_pair()
        async with self.without_our_files() as entries:
            self.assertEqual(len(entries), 1)
        await self.boot()
        await self.shows("working")
        await self.start_flow()
        self.assertEqual((len(self.tokens()), self.issues()), (1, {}))
        await self.hass.config_entries.async_remove(entry.entry_id)
        await self.hass.async_block_till_done()
        self.assert_no_key_on_disk()
        self.assertEqual(self.issues(), {})

    async def test_a_disabled_player_keeps_its_key(self):
        entry = await self.settled_pair()
        await self.hass.config_entries.async_set_disabled_by(entry.entry_id, ConfigEntryDisabler.USER)
        await self.core_saves()
        async with self.without_our_files():
            pass
        await self.boot()
        await self.start_flow()
        self.assertEqual((len(self.tokens()), self.issues()), (1, {}))
        await self.hass.config_entries.async_set_disabled_by(entry.entry_id, None)
        await self.shows("working")

    async def test_nothing_is_deleted_if_core_has_lost_its_list(self):
        entry = await self.settled_pair()
        await self.stop()
        path = Path(self.config, ".storage", "core.config_entries")
        good = path.read_text(encoding="utf-8")
        path.write_text(good[:-40], encoding="utf-8")
        await self.boot()
        self.assertEqual(self.hass.config_entries.async_entries("cassist"), [])
        await self.start_flow()
        self.assertEqual((len(self.tokens()), self.issues()), (1, {}))
        # The next change of any entry makes Core write a new list. That one is
        # sound and names no player, but nobody has removed ours.
        self.hass.config_entries._async_schedule_save()
        await self.core_saves()
        self.assertNotIn("cassist", path.read_text(encoding="utf-8"))
        await self.start_flow()
        self.assertEqual((len(self.tokens()), self.issues()), (1, {}))

        # The owner restores the list, and the player is back.
        await self.stop()
        path.write_text(good, encoding="utf-8")
        await self.boot()
        await self.shows("working")
        self.assertIsNotNone(self.hass.config_entries.async_get_entry(entry.entry_id))

    async def test_a_replaced_key_stays_while_a_damaged_list_is_there(self):
        entry = await self.settled_pair()
        copy = Path(self.config, ".storage", "core.config_entries.corrupt.2026-12-22T12:00:00+00:00")
        copy.write_text("{", encoding="utf-8")
        old = entry.data["pairing"]
        result = await self.submit((await self.start_flow(entry))["flow_id"])
        self.assertEqual(result["reason"], "reconfigure_successful")
        await self.settled()
        self.assertEqual(self.stored()["pairings"].keys(), {old, entry.data["pairing"]})

        # What it is kept for: a restored older list still names the old key.
        await self.stop()
        path = Path(self.config, ".storage", "core.config_entries")
        newer = path.read_text(encoding="utf-8")
        path.write_text(newer.replace(entry.data["pairing"], old), encoding="utf-8")
        await self.boot()
        await self.shows("working")
        await self.settled()
        await self.call("media_stop")
        self.assertEqual(self.sent(), ["stop"])
        self.assertEqual(len(self.tokens()), 2)
        await self.stop()
        path.write_text(newer, encoding="utf-8")
        await self.boot()
        await self.shows("working")

        # Once the copy is gone, a minute after the next start is enough.
        await self.stop()
        copy.unlink()
        await self.boot()
        await self.shows("working")
        await self.settled()
        await self.until(lambda: self.stored()["pairings"].keys() == {entry.data["pairing"]})

        # With the copy there again, removing the player still takes all its keys.
        copy.write_text("{", encoding="utf-8")
        entry = self.hass.config_entries.async_get_entry(entry.entry_id)
        await self.submit((await self.start_flow(entry))["flow_id"])
        await self.settled()
        self.assertEqual(len(self.tokens()), 2)
        await self.hass.config_entries.async_remove(entry.entry_id)
        await self.hass.async_block_till_done()
        self.assert_no_key_on_disk()


if __name__ == "__main__":
    unittest.main()
