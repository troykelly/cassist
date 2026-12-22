"""Repairs exist exactly while they are true, and their windows act once."""

import asyncio
import unittest
from types import MappingProxyType, SimpleNamespace
from unittest.mock import AsyncMock, patch

from homeassistant.components.repairs import issue_handler
from homeassistant.config_entries import ConfigEntry, ConfigEntryDisabler
from homeassistant.data_entry_flow import FlowResultType
from homeassistant.helpers import issue_registry as ir

from custom_components.cassist import _player_link, issues, repairs
from custom_components.cassist._local_transport import IdentityMismatch
from custom_components.cassist.const import COMMANDS, DOMAIN
from custom_components.cassist.runtime import Access
from custom_components.cassist.storage import PairingFile, StorageFailed
from custom_components.cassist.tests.runtime_fixture import (
    DAY,
    NAME,
    EntryVersion,
    RuntimeCase,
)


def repairs_manager(hass):
    """The two Core versions keep it in different places."""
    data = hass.data["repairs"]
    return data["flow_manager"] if isinstance(data, dict) else data.flow_manager


async def mismatch(*_):
    raise IdentityMismatch


class RepairsTest(RuntimeCase):
    async def open_fix(self, kind):
        """Open the window of a repair, as Core does."""
        issue = next(i for i in ir.async_get(self.hass).issues.values() if i.translation_key == kind)
        flow = await repairs.async_create_fix_flow(self.hass, issue.issue_id, issue.data)
        flow.hass, flow.data, flow.handler, flow.flow_id = self.hass, issue.data, DOMAIN, "synthetic"
        flow.context = {"issue_id": issue.issue_id}
        form = await flow.async_step_init({"issue_id": issue.issue_id})
        self.assertEqual((form["type"], form["step_id"]), (FlowResultType.FORM, "confirm"))
        self.assertEqual(form["description_placeholders"], issue.translation_placeholders)
        return flow

    async def test_the_reminder_comes_seven_days_before_the_end(self):
        player = await self.live(days=30)
        self.time.advance(23 * DAY - 1)
        self.assertEqual(self.issues(), set())
        self.time.advance(1)
        self.assertEqual(self.issues(), {"approval_ending"})
        self.time.advance(7 * DAY)
        self.assertEqual(self.issues(), set())  # "ends soon" is not true any more
        self.assertIs(player.access, Access.LIVE)  # the engine decides, not the date

    async def test_the_reminder_follows_a_changed_clock(self):
        await self.live(days=30)
        self.time.wall += 24 * DAY  # corrected, or the computer was suspended
        self.assertEqual(self.issues(), set())
        self.time.advance(DAY)
        self.assertEqual(self.issues(), {"approval_ending"})
        self.time.wall += 30 * DAY  # far ahead: over
        self.time.advance(DAY)
        self.assertEqual(self.issues(), set())
        self.time.wall -= 30 * DAY  # and back
        self.time.advance(DAY)
        self.assertEqual(self.issues(), {"approval_ending"})

    async def test_the_reminder_is_there_at_setup_and_goes_with_access(self):
        player = await self.live(days=6)
        self.assertEqual(self.issues(), {"approval_ending"})
        await self.engine.end_watch("not_found")
        await self.until(lambda: player.access is Access.REMOVED)
        self.assertEqual(self.issues(), set())

    async def test_the_reminder_leads_to_the_pairing_window(self):
        await self.live(days=6)
        flow = await self.open_fix("approval_ending")
        started = {"type": FlowResultType.FORM, "flow_id": "next"}
        manager = SimpleNamespace(
            async_init=AsyncMock(return_value=started),
            async_get=lambda _: {"context": {"entry_id": self.entry.entry_id}},
            async_progress_by_handler=lambda *_, **__: [],
        )
        with patch.object(self.hass.config_entries, "flow", manager):
            result = await flow.async_step_confirm({})
        manager.async_init.assert_awaited_once_with(
            DOMAIN, context={"source": "reconfigure", "entry_id": self.entry.entry_id})
        self.assertEqual((result["type"], result["reason"]), (FlowResultType.ABORT, "pair_again"))
        self.assertEqual(result["next_flow"][1], "next")

    async def test_cores_own_flow_managers_accept_the_windows(self):
        await self.live(days=6)
        self.hass.config.components.add(DOMAIN)
        self.hass.data.setdefault("repairs", {})  # Core 2026.10 fills this one
        issue_handler.async_setup(self.hass)
        manager = repairs_manager(self.hass)
        issue, = ir.async_get(self.hass).issues.values()
        for _ in range(2):  # the second time, the pairing window is open already
            form = await manager.async_init(DOMAIN, context={"issue_id": issue.issue_id})
            self.assertEqual(form["step_id"], "confirm")
            result = await manager.async_configure(form["flow_id"], {})
            self.assertIs(result["type"], FlowResultType.ABORT)
            window, = self.hass.config_entries.flow.async_progress()
            self.assertEqual(window["step_id"], "reconfigure")
            self.assertEqual(result["next_flow"][1], window["flow_id"])
        self.assertEqual(self.issues(), {"approval_ending"})  # until paired again

    async def test_two_windows_of_the_reminder_open_one_pairing_window(self):
        await self.live(days=6)
        gate = asyncio.Event()

        async def slow(flow, _input=None):
            await gate.wait()
            return flow.async_show_form(step_id="reconfigure")

        flows = [await self.open_fix("approval_ending") for _ in range(2)]
        with patch.object(EntryVersion, "async_step_reconfigure", slow):
            both = [asyncio.create_task(flow.async_step_confirm({})) for flow in flows]
            await self.idle()
            gate.set()
            results = await asyncio.gather(*both)
        window, = self.hass.config_entries.flow.async_progress()
        self.assertEqual({result["next_flow"][1] for result in results}, {window["flow_id"]})

    async def not_confirmed(self):
        self.entry = await self.add_entry()
        with patch.object(_player_link, "open_link", mismatch):
            self.player = await self.set_up(self.entry)
            await self.until(lambda: self.player.access is Access.NOT_CONFIRMED)
        self.assertEqual(self.issues(), {"not_confirmed"})
        return await self.open_fix("not_confirmed")

    async def test_try_again_connects(self):
        flow = await self.not_confirmed()
        result = await flow.async_step_confirm({})
        self.assertIs(result["type"], FlowResultType.CREATE_ENTRY)
        self.assertIs(self.player.access, Access.LIVE)
        self.assertEqual(self.issues(), set())

    async def test_try_again_says_what_is_still_wrong(self):
        flow = await self.not_confirmed()
        with patch.object(_player_link, "open_link", mismatch):
            result = await flow.async_step_confirm({})
        self.assertEqual(result["errors"], {"base": "still_not_confirmed"})
        self.engine._server.close()
        result = await flow.async_step_confirm({})
        self.assertEqual(result["errors"], {"base": "no_answer"})
        self.assertIs(self.player.access, Access.NOT_CONFIRMED)
        self.assertEqual(self.issues(), {"not_confirmed"})
        links = self.links
        self.time.advance(3600)
        await self.idle()
        self.assertEqual(self.links, links)  # only a person tries again

    async def test_a_refusal_for_now_keeps_the_repair(self):
        flow = await self.not_confirmed()
        for upgrade in ("503", "429"):
            self.engine.upgrade = upgrade
            result = await flow.async_step_confirm({})
            self.assertEqual(result["errors"], {"base": "no_answer"})
            self.assertEqual(self.issues(), {"not_confirmed"})
        self.assertNotIn("retry", self.player._timers)
        self.engine.upgrade = "accept"
        self.assertIs((await flow.async_step_confirm({}))["type"], FlowResultType.CREATE_ENTRY)
        self.assertEqual(self.issues(), set())


class LeftoverTest(RuntimeCase):
    async def asyncSetUp(self):
        await super().asyncSetUp()
        self.later = []

        def call_later(_hass, _delay, job):
            self.later.append(job.target)
            return lambda: self.later.remove(job.target)

        self.enterContext(patch.object(issues, "async_call_later", call_later))

    async def attempt(self, name=None):
        attempt = await self.pairings.begin_attempt(name)
        await self.pairings.release(attempt)
        return attempt

    async def left(self):
        return [left.attempt for left in await self.pairings.leftovers(set())]

    open_fix = RepairsTest.open_fix

    async def test_the_two_texts_and_their_placeholders(self):
        await self.attempt()
        await self.attempt(NAME)
        await issues.raise_leftovers(self.hass)
        found = {i.translation_key: i for i in ir.async_get(self.hass).issues.values()}
        self.assertEqual(found.keys(), {"pairing_uncertain", "pairing_uncertain_again"})
        self.assertEqual(found["pairing_uncertain"].translation_placeholders, COMMANDS)
        self.assertEqual(found["pairing_uncertain_again"].translation_placeholders, {**COMMANDS, "name": NAME})
        self.assertTrue(all(issue.is_persistent and issue.is_fixable for issue in found.values()))

    async def test_an_open_window_raises_nothing(self):
        await self.pairings.begin_attempt(None)
        await issues.raise_leftovers(self.hass)
        self.assertEqual(self.issues(), set())

    async def test_done_ends_the_attempt(self):
        attempt = await self.attempt()
        await issues.raise_leftovers(self.hass)
        flow = await self.open_fix("pairing_uncertain")
        self.assertIs((await flow.async_step_confirm({}))["type"], FlowResultType.CREATE_ENTRY)
        self.assertEqual((self.issues(), await self.left(), self.later), (set(), [], []))
        self.assertTrue(attempt)

    async def test_the_mark_stays_until_the_repair_is_on_disk(self):
        attempt = await self.attempt()
        await issues.raise_leftovers(self.hass)
        saved, = self.later
        await saved(None)
        self.assertEqual(await self.left(), [attempt])  # not written yet
        await issues.raise_leftovers(self.hass)
        registry = ir.async_get(self.hass)
        await registry._store.async_save(registry._data_to_save())
        await self.later[-1](None)
        self.assertEqual(await self.left(), [])
        self.assertEqual(self.issues(), {"pairing_uncertain"})

    async def test_clear_removes_the_repair_and_its_timer(self):
        attempt = await self.attempt()
        issues.leftover(self.hass, attempt, None)
        issues.clear_leftover(self.hass, attempt)
        self.assertEqual((self.issues(), self.later), (set(), []))

    async def test_used_handles_include_every_entry_or_nothing_is_deleted(self):
        entries = [await self.add_entry(), await self.add_entry()]
        object.__setattr__(entries[1], "disabled_by", ConfigEntryDisabler.USER)
        handles = {entry.data["pairing"] for entry in entries}
        self.assertEqual(issues.used_handles(self.hass), handles)
        unclear = ConfigEntry(
            data={"pairing": None}, discovery_keys=MappingProxyType({}), domain=DOMAIN, minor_version=1,
            options={}, source="synthetic", subentries_data=None, title=NAME, unique_id=None, version=1,
        )
        self.hass.config_entries._entries[unclear.entry_id] = unclear
        self.assertIsNone(issues.used_handles(self.hass))
        with patch.object(PairingFile, "tidy") as tidy:
            await issues.tidy(self.hass)
        tidy.assert_not_called()

    async def test_an_unreadable_file_does_not_stop_the_player(self):
        with (
            patch.object(PairingFile, "leftovers", side_effect=StorageFailed),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            await self.live()
        with (
            patch.object(PairingFile, "tidy", side_effect=StorageFailed),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            self.time.advance(60)
            await self.until(lambda: not self.player._tasks)
        self.assertIs(self.player.access, Access.LIVE)


if __name__ == "__main__":
    unittest.main()
