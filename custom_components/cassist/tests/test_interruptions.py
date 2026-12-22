"""Crashes and closed windows, on a real Core against the fake engine.

A crash is what a killed Home Assistant leaves: its folder exactly as it was at
that moment, and cut connections. So the folder is copied at that moment, and
the next Core starts from the copy; nothing that the old one does afterwards
gets into it. This does not cover a disk that loses or tears a finished write.

What was sent is counted by the engine, not by us.
"""

import asyncio
import shutil
import stat
import tempfile
import unittest
from contextlib import suppress
from pathlib import Path
from unittest.mock import patch

from homeassistant.config_entries import ConfigEntryState
from homeassistant.data_entry_flow import FlowResultType, UnknownFlow

from custom_components.cassist import client
from custom_components.cassist.storage import PairingFile
from custom_components.cassist.tests.fake_engine import HOLD
from custom_components.cassist.tests.test_end_to_end import STATUS, WholeCase


class InterruptedCase(WholeCase):
    """What was left, and what the engine counted."""

    async def asyncSetUp(self):
        # Deleted last, after the Core that uses a copy in it has stopped.
        self.copies = Path(self.enterContext(tempfile.TemporaryDirectory()))
        await super().asyncSetUp()

    def copy(self):
        """Keep the folder as it is now."""
        def one(source, target):
            # Core writes in other threads; a temporary file can be gone again.
            with suppress(FileNotFoundError):
                shutil.copy2(source, target)

        target = self.copies / str(len(list(self.copies.iterdir())))
        shutil.copytree(self.config, target, copy_function=one)
        return str(target)

    async def crash(self, left=None):
        """Go on from what a killed Home Assistant left behind."""
        left = left or self.copy()
        await self.engine.drop()
        await self.stop()
        self.config = left
        self.assert_file_is_sound()
        await self.boot()

    def assert_file_is_sound(self):
        folder = Path(self.config, ".storage")
        self.assertEqual([p.name for p in folder.iterdir() if "corrupt" in p.name], [])
        path = folder / "cassist.pairings"
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        self.assertLessEqual({"pairings", "attempts"}, self.stored().keys())

    def assert_grants(self, *, sent, accepted):
        """The engine got this many requests, and none for a used code."""
        self.assertEqual(self.engine.pairings, sent)
        self.assertEqual(len(self.codes) - len(self.engine._grants), accepted)
        self.assertEqual(len(self.engine._tokens), accepted)

    def tokens(self):
        return {record["token"] for record in self.stored()["pairings"].values()}

    async def paired(self):
        """An entry that Core has saved, with a live player."""
        entry = await self.pair()
        await self.restart()
        await self.shows("working")
        return self.hass.config_entries.async_get_entry(entry.entry_id)

    async def new_pairing_works(self, *, sent, accepted):
        """Pair with a new code; the repair stays until its button is used."""
        repairs = self.issues().keys()
        await self.pair()
        self.assert_grants(sent=sent + 1, accepted=accepted + 1)
        self.assertEqual(self.issues().keys(), repairs)
        if repairs:
            await self.fix("pairing_uncertain")
        self.assertEqual(self.issues(), {})
        await self.call("media_stop")
        self.assertEqual(self.sent(), ["stop"])
        # Only the token in use is kept, and the engine knows it.
        self.assertEqual(len(self.tokens()), 1)
        self.assertLessEqual(self.tokens(), self.engine._tokens)


class CrashTest(InterruptedCase):
    async def blocked_after(self):
        """Automations stay refused until a person acts, and nothing is repeated."""
        await self.shows("unconfirmed")
        for service in ("media_stop", "media_play", "media_next_track"):
            await self.refused("automation_refused", service, person=False)
        self.assertEqual(self.sent(), ["next"])
        await self.call("media_stop")
        await self.shows("skipped")
        self.assertEqual(self.sent(), ["next", "stop"])
        await self.call("media_pause", person=False)
        self.assertEqual(self.sent(), ["next", "stop", "pause"])
        self.assertEqual((self.engine.pairings, self.tokens()), (1, self.engine._tokens))

    async def test_while_a_command_is_open(self):
        await self.paired()
        await self.play()
        self.engine.answer(HOLD)
        call = asyncio.ensure_future(self.refused("command_unconfirmed", "media_next_track"))
        await self.engine.until(lambda: self.engine.commands)
        self.assertFalse(call.done())
        await self.crash()
        await call
        await self.engine.release()
        await self.blocked_after()

    async def test_while_a_command_is_open_just_after_pairing_again(self):
        """Core saves the entry a second later, so its file names the old token."""
        entry = await self.paired()
        old = entry.data["pairing"]
        await self.play()
        result = await self.submit((await self.start_flow(entry))["flow_id"])
        self.assertEqual(result["reason"], "reconfigure_successful")
        await self.shows("skipped")
        self.engine.answer(HOLD)
        call = asyncio.ensure_future(self.refused("command_unconfirmed", "media_next_track"))
        await self.engine.until(lambda: self.engine.commands)
        left = self.copy()
        entries = Path(left, ".storage", "core.config_entries").read_text(encoding="utf-8")
        self.assertIn(old, entries)  # or this test would prove nothing
        self.assertNotIn(entry.data["pairing"], entries)
        await self.crash(left)
        await call
        await self.shows("unconfirmed")
        await self.refused("automation_refused", "media_pause", person=False)
        self.assertEqual(self.sent(), ["next"])

    async def test_in_the_quiet_minute(self):
        await self.paired()
        await self.play()
        await self.block()
        await self.crash()
        await self.blocked_after()

    async def test_after_the_mark_and_before_the_code_is_sent(self):
        left = []

        async def killed(*_):
            left.append(self.copy())
            raise client.Unavailable  # so that the doomed Core sends nothing

        form = await self.start_flow()
        with patch.object(client, "pair", killed):
            await self.submit(form["flow_id"])
        self.assert_grants(sent=0, accepted=0)
        await self.crash(*left)
        self.assertEqual((len(self.stored()["attempts"]), self.tokens()), (1, set()))

        # Nobody can know that it was not sent, so it is not used again.
        window = await self.start_flow()
        self.assertEqual(self.issues().keys(), {"pairing_uncertain"})
        await self.not_sent_again(window)
        await self.new_pairing_works(sent=0, accepted=0)

    async def not_sent_again(self, window):
        flows = self.hass.config_entries.flow
        before = self.engine.pairings
        result = await flows.async_configure(
            window["flow_id"], {"address": self.engine.origin, "code": self.codes[0]})
        self.assertEqual(result["errors"], {"code": "code_refused"})
        self.assertEqual(self.engine.pairings, before)
        flows.async_abort(window["flow_id"])

    def killed_before_the_token_is_saved(self):
        """Copy the folder when the answer is here, and let the old Core go on."""
        left, save = [], PairingFile.save

        async def saving(*arguments, **more):
            left.append(self.copy())
            return await save(*arguments, **more)

        return left, patch.object(PairingFile, "save", saving)

    async def test_after_the_code_was_sent_and_before_the_token_is_saved(self):
        form = await self.start_flow()
        left, killed = self.killed_before_the_token_is_saved()
        with killed:
            await self.submit(form["flow_id"])
        self.assert_grants(sent=1, accepted=1)
        await self.crash(*left)
        self.assertEqual((len(self.stored()["attempts"]), self.tokens()), (1, set()))
        window = await self.start_flow()
        self.assertEqual(self.issues().keys(), {"pairing_uncertain"})
        await self.not_sent_again(window)
        await self.new_pairing_works(sent=1, accepted=1)

    async def test_the_same_while_pairing_again(self):
        entry = await self.paired()
        old = self.tokens()
        window = await self.start_flow(entry)
        left, killed = self.killed_before_the_token_is_saved()
        with killed:
            await self.submit(window["flow_id"])
        self.assert_grants(sent=2, accepted=2)
        await self.crash(*left)
        # The old token still works, and the repair is there without a window.
        # After a crash, a command may have been open: the quiet minute runs.
        await self.shows("unconfirmed")
        self.time.advance(60)
        await self.shows("working")
        self.assertEqual(self.tokens(), old)
        self.assertEqual(self.issues().keys(), {"pairing_uncertain_again"})
        self.assertEqual(self.engine.pairings, 2)

    async def test_just_after_the_player_was_removed(self):
        """Core saves the removal a second later, so the entry comes back."""
        entry = await self.paired()
        removed = entry.data["pairing"]
        await self.hass.config_entries.async_remove(entry.entry_id)
        await self.hass.async_block_till_done()
        self.assertEqual(self.stored()["pairings"], {})
        left = self.copy()
        self.assertIn(removed, Path(left, ".storage", "core.config_entries").read_text(encoding="utf-8"))
        await self.crash(left)
        entry, = self.hass.config_entries.async_entries("cassist")
        self.assertIs(entry.state, ConfigEntryState.SETUP_ERROR)
        self.assertEqual(entry.error_reason_translation_key, "pairing_missing")
        # Core drops the last full stop.
        self.assertEqual(
            entry.reason.removesuffix("."), "The saved pairing is missing. Pair again with a new code")
        upgrades = self.engine.upgrades
        self.time.advance(3600)
        self.assertEqual((self.engine.upgrades, self.engine.pairings), (upgrades, 1))

        # Core asks for a new code by itself, and that repairs the entry.
        await self.hass.async_block_till_done()
        window, = self.hass.config_entries.flow.async_progress()
        self.assertEqual(window["step_id"], "reauth_removed")
        result = await self.submit(window["flow_id"])
        self.assertEqual(result["reason"], "reauth_successful")
        # Nothing is left that could rule out an open command.
        await self.shows("unconfirmed")
        await self.refused("automation_refused", "media_stop", person=False)
        self.time.advance(60)
        await self.shows("working")
        self.assert_grants(sent=2, accepted=2)

    async def test_after_pairing_and_before_core_saved_the_entry(self):
        await self.pair()
        self.assertEqual(len(self.tokens()), 1)
        self.assertFalse(Path(self.config, ".storage", "core.config_entries").exists())
        await self.crash()
        self.assertEqual(self.hass.config_entries.async_entries("cassist"), [])
        await self.start_flow()
        self.assertEqual(self.issues().keys(), {"pairing_uncertain"})
        await self.pair()
        self.assert_grants(sent=2, accepted=2)
        await self.fix("pairing_uncertain")
        await self.core_saves()
        self.time.advance(60)
        await self.until(lambda: len(self.tokens()) == 1)
        self.assertEqual(self.issues(), {})


class ClosedWindowTest(InterruptedCase):
    async def close(self, form):
        self.hass.config_entries.flow.async_abort(form["flow_id"])
        await self.hass.async_block_till_done()
        self.assertEqual(self.hass.config_entries.flow.async_progress(), [])

    async def send(self, form):
        """Select "Pair" without waiting for the end."""
        self.codes.append(self.engine.code())
        result = await self.hass.config_entries.flow.async_configure(
            form["flow_id"], {"address": self.engine.origin, "code": self.codes[-1]})
        self.assertIs(result["type"], FlowResultType.SHOW_PROGRESS)

    def assert_leftover(self):
        """One repair, no token, and still so after a restart."""
        self.assertEqual(self.issues().keys(), {"pairing_uncertain"})
        self.assertEqual(self.tokens(), set())

    async def test_at_the_form(self):
        await self.close(await self.start_flow())
        self.assertEqual(self.issues(), {})
        await self.new_pairing_works(sent=0, accepted=0)

    async def test_after_an_error_in_the_form(self):
        self.engine.pairing = "refuse"
        form = await self.start_flow()
        result = await self.submit(form["flow_id"])
        self.assertEqual(result["errors"], {"code": "code_refused"})
        await self.close(form)
        self.assertEqual((self.issues(), self.stored()["attempts"]), ({}, {}))
        self.engine.pairing = "accept"
        await self.new_pairing_works(sent=1, accepted=0)

    async def test_while_the_mark_is_saved(self):
        form = await self.start_flow()
        begin = PairingFile.begin_attempt

        async def beginning(*arguments):
            attempt = await begin(*arguments)
            self.hass.config_entries.flow.async_abort(form["flow_id"])
            return attempt

        with patch.object(PairingFile, "begin_attempt", beginning), self.assertRaises(UnknownFlow):
            await self.send(form)
        await self.hass.async_block_till_done()
        self.assert_grants(sent=0, accepted=0)
        self.assertEqual((self.issues(), self.stored()["attempts"]), ({}, {}))
        await self.new_pairing_works(sent=0, accepted=0)

    async def test_before_the_code_is_sent(self):
        form = await self.start_flow()
        await self.send(form)
        await self.close(form)
        self.assert_grants(sent=0, accepted=0)
        self.assert_leftover()
        await self.new_pairing_works(sent=0, accepted=0)

    async def test_while_the_answer_is_on_its_way(self):
        form = await self.start_flow()
        await self.send(form)
        await self.engine.until(lambda: self.engine.pairings)
        await self.close(form)
        self.assert_grants(sent=1, accepted=1)
        self.assert_leftover()
        await self.new_pairing_works(sent=1, accepted=1)

    async def test_while_the_token_is_saved(self):
        form = await self.start_flow()
        save = PairingFile.save

        async def saving(*arguments, **more):
            self.hass.loop.call_soon(self.hass.config_entries.flow.async_abort, form["flow_id"])
            return await save(*arguments, **more)

        with patch.object(PairingFile, "save", saving):
            await self.send(form)
            await self.hass.async_block_till_done()
        self.assert_grants(sent=1, accepted=1)
        self.assert_leftover()
        await self.new_pairing_works(sent=1, accepted=1)

    async def test_while_the_player_is_opened(self):
        self.engine.upgrade = "hang"
        form = await self.start_flow()
        await self.send(form)
        await self.engine.until(lambda: self.engine.upgrades)
        self.assertEqual(len(self.tokens()), 1)
        await self.close(form)
        self.assert_leftover()
        self.engine.upgrade = "accept"
        await self.new_pairing_works(sent=1, accepted=1)

    async def test_at_paired_but_not_connected(self):
        self.engine.upgrade = "503"
        form = await self.start_flow()
        result = await self.submit(form["flow_id"])
        self.assertEqual(result["step_id"], "connect")
        await self.close(form)
        self.assert_leftover()
        await self.restart()
        await self.close(await self.start_flow())
        self.assert_leftover()
        self.engine.upgrade = "accept"
        await self.new_pairing_works(sent=1, accepted=1)

    async def test_while_pairing_again(self):
        entry = await self.paired()
        old = self.tokens()
        self.engine.upgrade = "503"
        window = await self.start_flow(entry)
        result = await self.submit(window["flow_id"])
        self.assertEqual(result["step_id"], "connect")
        await self.close(window)
        self.assertEqual(self.issues().keys(), {"pairing_uncertain_again"})
        self.assertEqual(self.tokens(), old)
        self.assertEqual(self.state(STATUS), "working")
        await self.call("media_stop")  # still with the old token
        self.engine.upgrade = "accept"
        result = await self.submit((await self.start_flow(entry))["flow_id"])
        self.assertEqual(result["reason"], "reconfigure_successful")
        self.assert_grants(sent=3, accepted=3)
        await self.shows("working")


if __name__ == "__main__":
    unittest.main()
