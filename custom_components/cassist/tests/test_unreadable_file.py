"""A pairing file that cannot be read: the way out, and what the owner is told.

A real Core and the fake engine, as in test_end_to_end.py.
"""

import json
import unittest
from pathlib import Path

from homeassistant.config_entries import ConfigEntryState
from homeassistant.data_entry_flow import FlowResultType

from custom_components.cassist.tests.test_end_to_end import WholeCase


class UnreadableFileTest(WholeCase):
    async def damaged(self, damage):
        """One player, whose file is changed while Home Assistant is off."""
        await self.pair()
        await self.stop()
        self.folder = Path(self.config, ".storage")
        self.file = self.folder / "cassist.pairings"
        self.file.write_text(damage(json.loads(self.file.read_text(encoding="utf-8"))), encoding="utf-8")
        self.file.chmod(0o600)
        self.damaged_text = self.file.read_text(encoding="utf-8")
        await self.boot()
        entry, = self.hass.config_entries.async_entries("cassist")
        self.assertIs(entry.state, ConfigEntryState.SETUP_ERROR)
        # Core may be opening its window for a new code. If the entry goes in that
        # moment, Core logs an error of its own and leaves nothing behind.
        await self.hass.async_block_till_done()
        return entry

    def asides(self):
        return {path.name for path in self.folder.iterdir()
                if path.name.startswith("cassist.pairings.")}

    async def remove_and_add(self, entry):
        """What the text tells the owner to do."""
        await self.hass.config_entries.async_remove(entry.entry_id)
        await self.hass.async_block_till_done()
        await self.core_saves()  # Core's file must no longer name the entry
        self.engine.commands.clear()
        await self.pair()
        self.assertEqual(self.engine.pairings, 2)
        await self.call("media_stop")
        self.assertEqual(self.sent(), ["stop"])
        self.assertEqual(self.stored()["pairings"].keys(), {
            one.data["pairing"] for one in self.hass.config_entries.async_entries("cassist")})

    async def repair_until_done(self):
        """It names the file, outlives a restart, and Done ends it for good."""
        issue = self.issues()["pairings_unreadable"]
        name = issue.translation_placeholders["file"]
        self.assertRegex(name, r"^cassist\.pairings\.[^/]+$")
        self.assertEqual(issue.translation_placeholders.keys() - {"file"} - {
            "pair_command", "stop_command"}, {"paired_command", "unpair_command"})
        await self.hass.async_block_till_done()
        await self.restart()
        await self.shows("working")
        self.assertIn("pairings_unreadable", self.issues())
        result = await self.fix("pairings_unreadable")
        self.assertIs(result["type"], FlowResultType.CREATE_ENTRY)
        await self.restart()
        await self.shows("working")
        await self.start_flow()
        self.assertEqual(self.issues(), {})
        return name

    async def test_wrong_shape(self):
        entry = await self.damaged(lambda file: json.dumps(file | {"data": {"pairings": []}}))
        self.assertEqual(entry.error_reason_translation_key, "pairing_unreadable")
        self.assertEqual(self.file.read_text(encoding="utf-8"), self.damaged_text)
        await self.remove_and_add(entry)
        await self.repair_until_done()

    async def test_newer_version_is_kept_as_it_was(self):
        entry = await self.damaged(lambda file: json.dumps(file | {"version": 2}))
        self.assertEqual(entry.error_reason_translation_key, "pairing_unreadable")
        self.assertEqual(self.file.read_text(encoding="utf-8"), self.damaged_text)
        await self.remove_and_add(entry)
        name = await self.repair_until_done()
        self.assertEqual((self.folder / name).read_text(encoding="utf-8"), self.damaged_text)

    async def test_broken_json(self):
        entry = await self.damaged(lambda file: json.dumps(file)[:-9])
        await self.remove_and_add(entry)
        await self.repair_until_done()

    async def test_nothing_moves_while_a_player_is_left(self):
        await self.damaged(lambda file: json.dumps(file | {"version": 2}))
        await self.start_flow()
        await self.hass.async_block_till_done()
        self.assertEqual(self.file.read_text(encoding="utf-8"), self.damaged_text)
        self.assertEqual((self.asides(), self.issues()), (set(), {}))


if __name__ == "__main__":
    unittest.main()
