"""Repairs exist exactly while they are true, and their windows act once."""

import asyncio
import json
import logging
import time
import unittest
from pathlib import Path
from types import MappingProxyType, SimpleNamespace
from unittest.mock import AsyncMock, patch

from homeassistant.components.repairs import issue_handler
from homeassistant.config_entries import (
    HANDLERS,
    ConfigEntry,
    ConfigEntryDisabler,
    ConfigEntryState,
)
from homeassistant.data_entry_flow import FlowResultType
from homeassistant.helpers import issue_registry as ir

from custom_components.cassist import (
    _player_link,
    config_flow,
    issues,
    repairs,
    runtime,
)
from custom_components.cassist._local_transport import IdentityMismatch
from custom_components.cassist.const import COMMANDS, DOMAIN
from custom_components.cassist.runtime import Access
from custom_components.cassist.storage import PairingFile, Recovery, StorageFailed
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

    async def not_confirmed(self, **options):
        self.entry = await self.add_entry(**options)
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

    async def test_a_refusal_for_now_proves_the_player(self):
        for upgrade in ("503", "429"):
            with self.subTest(upgrade=upgrade):
                self.engine.upgrade, self.engine.retry_after = "accept", 45
                flow = await self.not_confirmed()
                self.engine.upgrade = upgrade
                result = await flow.async_step_confirm({})
                self.assertIs(result["type"], FlowResultType.CREATE_ENTRY)
                self.assertEqual((self.issues(), self.player.access), (set(), Access.WAITING))
                self.assertEqual(self.player._timers["retry"].when - self.time.now, 45)
                await self.unload(self.entry)

    async def test_a_refusal_for_now_keeps_the_repair_of_a_player_never_live(self):
        flow = await self.not_confirmed(watched=False)
        for upgrade in ("503", "429"):
            self.engine.upgrade = upgrade
            result = await flow.async_step_confirm({})
            self.assertEqual(result["errors"], {"base": "no_answer"})
            self.assertEqual(self.issues(), {"not_confirmed"})
        self.assertNotIn("retry", self.player._timers)
        self.engine.upgrade = "accept"
        self.assertIs((await flow.async_step_confirm({}))["type"], FlowResultType.CREATE_ENTRY)
        self.assertEqual(self.issues(), set())

    async def test_a_token_that_may_be_left_is_said_and_taken_back(self):
        await self.live()
        await self.unload(self.entry)
        gate, real = asyncio.Event(), self.pairings.remove
        self.addCleanup(gate.set)

        async def slow(*arguments):
            await gate.wait()
            await real(*arguments)

        with (
            patch.object(self.pairings, "remove", slow), patch.object(runtime, "STOP_SECONDS", 0.01),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            await self.remove()  # comes back, although the disk hangs
        issue, = ir.async_get(self.hass).issues.values()
        self.assertEqual((issue.translation_key, issue.is_persistent), ("pairing_not_deleted", True))
        self.assertEqual(issue.translation_placeholders, {**COMMANDS, "name": NAME})
        gate.set()
        await self.until(lambda: not self.issues())
        self.assertIsNone(await self.pairings.pairing(self.entry.data["pairing"]))

    async def test_a_token_that_could_not_be_deleted_is_said_until_done(self):
        await self.live()
        await self.unload(self.entry)
        with (
            patch.object(self.pairings, "remove", side_effect=StorageFailed),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            await self.remove()
        flow = await self.open_fix("pairing_not_deleted")
        self.assertIs((await flow.async_step_confirm({}))["type"], FlowResultType.CREATE_ENTRY)

    async def silent(self):
        """A live player that then stops answering."""
        await self.live()
        self.engine.upgrade = "503"
        await self.engine.drop()
        await self.attempt_failed()

    async def attempt_failed(self):
        await self.until(lambda: "retry" in self.player._timers and not self.player._trying)
        await self.until(lambda: not self.player._tasks)

    async def try_after(self, seconds):
        """Pass time, also on the date, and let one planned attempt fail."""
        self.time.wall += seconds
        self.time.advance(self.player._timers["retry"].when - self.time.now)
        await self.attempt_failed()

    async def silent_since(self):
        return (await self.pairings.pairing(self.entry.data["pairing"])).silent_since

    async def test_a_day_without_a_connection_is_a_repair_until_it_works(self):
        await self.silent()
        began = int(self.time.wall)
        await self.try_after(DAY - 60)
        self.assertEqual(self.issues(), set())
        links = self.links
        await self.try_after(60)
        self.assertEqual(self.issues(), {"no_connection"})
        self.assertEqual(self.links, links + 1)  # no attempt but the planned one
        issue, = ir.async_get(self.hass).issues.values()
        self.assertEqual((issue.is_fixable, issue.translation_placeholders), (False, {"name": NAME}))
        self.assertEqual(await self.silent_since(), began)
        self.engine.upgrade = "accept"
        self.time.advance(60)
        await self.until(lambda: self.player.access is Access.LIVE and not self.player._tasks)
        self.assertEqual(self.issues(), set())
        self.assertIsNone(await self.silent_since())

    async def test_a_restart_does_not_start_the_day_again(self):
        await self.silent()
        await self.try_after(3600)
        await self.unload(self.entry)
        self.time.wall += DAY
        self.player = await self.set_up(self.entry)
        self.assertEqual(self.issues(), set())  # not before an attempt has failed
        await self.attempt_failed()
        self.assertEqual(self.issues(), {"no_connection"})
        await self.unload(self.entry)
        self.assertEqual(self.issues(), set())

    async def test_a_short_outage_writes_nothing(self):
        with patch.object(PairingFile, "set_flags", wraps=self.pairings.set_flags) as write:
            await self.silent()
            await self.try_after(3500)
            self.engine.upgrade = "accept"
            self.time.advance(60)
            await self.until(lambda: self.player.access is Access.LIVE and not self.player._tasks)
        self.assertFalse(any("silent_since" in call.kwargs for call in write.call_args_list))
        await self.engine.drop()  # and the next outage counts for itself
        await self.attempt_failed()
        self.assertAlmostEqual(self.player._silent_since, self.time.wall, delta=1)

    async def test_a_long_outage_is_written_once(self):
        await self.silent()
        with patch.object(PairingFile, "set_flags", wraps=self.pairings.set_flags) as write:
            for _ in range(4):
                await self.try_after(3600)
        self.assertEqual(write.call_count, 1)

    async def test_a_clock_that_was_ahead_does_not_hide_the_outage(self):
        await self.silent()
        await self.try_after(3600)
        await self.try_after(-30 * DAY)
        await self.try_after(DAY)
        self.assertEqual(self.issues(), {"no_connection"})
        self.assertLess(await self.silent_since(), self.time.wall)

    async def test_a_date_that_cannot_be_cleared_is_cleared_later(self):
        await self.silent()
        await self.try_after(3600)
        self.engine.upgrade = "accept"
        with (
            patch.object(PairingFile, "set_flags", side_effect=StorageFailed),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            self.time.advance(60)
            await self.until(lambda: self.player.access is Access.LIVE and not self.player._tasks)
        old = await self.silent_since()
        self.time.wall += DAY
        await self.engine.drop()
        await self.attempt_failed()
        self.assertGreater(await self.silent_since(), old)  # or a restart would count from there
        self.assertEqual(self.issues(), set())
        self.time.advance(60)
        await self.until(lambda: self.player.access is Access.LIVE and not self.player._tasks)
        self.assertIsNone(await self.silent_since())

    async def test_a_drop_while_the_date_is_being_cleared(self):
        await self.silent()
        await self.try_after(3600)
        gate, real = asyncio.Event(), self.pairings.set_flags

        async def slow(handle, **flags):
            await gate.wait()
            await real(handle, **flags)

        self.engine.upgrade = "accept"
        with patch.object(self.pairings, "set_flags", slow):
            self.time.advance(60)
            await self.until(lambda: self.player.access is Access.LIVE)
            self.engine.upgrade = "503"
            await self.engine.drop()
            await self.until(lambda: self.player.access is Access.WAITING)
            gate.set()
            await self.attempt_failed()
        self.engine.upgrade = "accept"
        self.time.advance(90)
        await self.until(lambda: self.player.access is Access.LIVE and not self.player._tasks)
        self.assertIsNone(await self.silent_since())

    async def test_a_player_that_is_back_while_the_date_is_being_saved(self):
        await self.silent()
        gate, begun, real = asyncio.Event(), asyncio.Event(), self.pairings.set_flags

        async def slow(handle, **flags):
            begun.set()
            await gate.wait()
            await real(handle, **flags)

        with patch.object(self.pairings, "set_flags", slow):
            self.time.wall += 3600
            self.time.advance(self.player._timers["retry"].when - self.time.now)
            await begun.wait()
            self.engine.upgrade = "accept"
            await self.until(lambda: "retry" in self.player._timers and not self.player._trying)
            self.time.advance(60)
            await self.until(lambda: self.player.access is Access.LIVE)
            gate.set()
            await self.until(lambda: not self.player._tasks)
        self.assertIsNone(await self.silent_since())  # or a restart would count from there

    async def test_a_date_that_could_not_be_saved_is_tried_again(self):
        await self.silent()
        began = int(self.time.wall)
        with (
            patch.object(PairingFile, "set_flags", side_effect=StorageFailed),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            await self.try_after(3600)
        self.assertIsNone(await self.silent_since())
        await self.try_after(60)
        self.assertEqual(await self.silent_since(), began)

    async def test_a_token_that_goes_later_takes_its_repair_along(self):
        await self.live()
        await self.unload(self.entry)
        with (
            patch.object(self.pairings, "remove", side_effect=StorageFailed),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            await self.remove()
        self.assertEqual(self.issues(), {"pairing_not_deleted"})
        with patch.object(self.pairings, "tidy", AsyncMock()):
            await issues.tidy(self.hass)
        self.assertEqual(self.issues(), {"pairing_not_deleted"})  # it is still there
        await issues.tidy(self.hass)
        self.assertEqual(self.issues(), set())

    async def test_a_token_that_another_removal_deletes_takes_its_repair_along(self):
        await self.live()
        await self.unload(self.entry)
        first, second = self.entry, await self.add_entry()
        with (
            patch.object(self.pairings, "remove", side_effect=StorageFailed),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            await self.remove()
        self.assertEqual(self.issues(), {"pairing_not_deleted"})
        # Core's file no longer names the first one.
        self.hass.config_entries._async_schedule_save()
        await self.hass.config_entries._store._async_handle_write_data()
        self.entry = second
        await self.remove()
        self.assertIsNone(await self.pairings.pairing(first.data["pairing"]))
        self.assertEqual(self.issues(), set())

    async def test_a_damaged_record_can_still_hold_the_token(self):
        await self.live()
        await self.unload(self.entry)
        with (
            patch.object(self.pairings, "remove", side_effect=StorageFailed),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            await self.remove()
        handle = self.entry.data["pairing"]

        def damage(data):
            data["pairings"][handle]["address"] = "synthetic"
            return True

        await self.pairings._change(damage)
        self.assertIsNone(await self.pairings.pairing(handle))  # of no use, but there
        await issues.clear_deleted(self.hass)
        self.assertEqual(self.issues(), {"pairing_not_deleted"})
        await issues.tidy(self.hass)
        self.assertFalse(await self.pairings.has(handle))
        self.assertEqual(self.issues(), set())

    async def test_a_failed_look_at_older_repairs_is_no_failed_deletion(self):
        await self.live()
        await self.unload(self.entry)
        with patch.object(issues, "clear_deleted", side_effect=StorageFailed) as look:
            await self.remove()
        look.assert_awaited_once()
        self.assertIsNone(await self.pairings.pairing(self.entry.data["pairing"]))
        self.assertEqual(self.issues(), set())

    async def test_a_write_that_only_seems_to_fail_is_repeated(self):
        await self.silent()
        real = self.pairings.set_flags

        async def unproven(handle, **flags):
            await real(handle, **flags)
            raise StorageFailed

        with (
            patch.object(self.pairings, "set_flags", unproven),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            await self.try_after(3600)
        self.assertIsNotNone(await self.silent_since())
        self.engine.upgrade = "accept"
        self.time.advance(60)
        await self.until(lambda: self.player.access is Access.LIVE and not self.player._tasks)
        self.assertIsNone(await self.silent_since())

    async def test_the_date_has_one_write_at_a_time(self):
        await self.live()
        gate, open_now, most = asyncio.Event(), 0, 0

        async def slow(_handle, **_flags):
            nonlocal open_now, most
            open_now += 1
            most = max(most, open_now)
            await gate.wait()
            open_now -= 1

        with patch.object(self.pairings, "set_flags", slow):
            for date in (1, 2, 3):
                self.player._save_silence(date)
                await self.idle()
            gate.set()
            await self.until(lambda: not self.player._tasks)
        self.assertEqual((most, self.player._silent_saved), (1, 3))

    async def test_no_connection_replaces_the_advice_to_update(self):
        await self.live()
        await self.engine.send_raw({"fromTheFuture": 1})
        await self.until(lambda: self.issues() == {"update_needed"})
        self.engine.upgrade = "503"
        self.time.advance(self.player._timers["retry"].when - self.time.now)
        await self.attempt_failed()
        await self.try_after(DAY - 60)
        self.assertEqual(self.issues(), {"update_needed"})
        await self.try_after(120)
        self.assertEqual(self.issues(), {"no_connection"})

    async def test_the_repair_goes_when_nothing_tries_again(self):
        cases = (("401", Access.REMOVED, set()), ("no_echo", Access.UPDATE_NEEDED, {"update_needed"}))
        for upgrade, access, repairs_left in cases:
            with self.subTest(access=access):
                await self.silent()
                await self.try_after(DAY)
                self.assertEqual(self.issues(), {"no_connection"})
                self.engine.upgrade = upgrade
                self.time.advance(90)
                await self.until(lambda access=access: self.player.access is access)
                self.assertEqual(self.issues(), repairs_left)
                self.engine.upgrade = "accept"
                await self.unload(self.entry)


class LeftoverTest(RuntimeCase):
    async def asyncSetUp(self):
        await super().asyncSetUp()
        self.later, self.names, self.delays = [], {}, {}

        def call_later(_hass, delay, job):
            self.later.append(job.target)
            self.names[job.target] = job.name
            self.delays[job.target] = delay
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

    def put_unusable(self, version=1):
        """A file that parses but cannot be used, and no saved entry."""
        path = Path(self.pairings._store.path)
        path.parent.mkdir(exist_ok=True)
        path.write_text(json.dumps({
            "version": version, "minor_version": 1, "key": path.name, "data": ["synthetic"],
        }), encoding="utf-8")
        (path.parent / "core.config_entries").write_text(json.dumps({
            "version": 1, "minor_version": 5, "key": "core.config_entries", "data": {"entries": []},
        }), encoding="utf-8")
        return path

    async def test_an_unusable_file_makes_way_and_the_owner_hears_of_it(self):
        path = self.put_unusable()
        await issues.recover(self.hass)
        issue, = ir.async_get(self.hass).issues.values()
        name = issue.translation_placeholders["file"]
        self.assertEqual(issue.translation_placeholders, {**COMMANDS, "file": name})
        self.assertEqual((issue.translation_key, issue.is_persistent), ("pairings_unreadable", True))
        self.assertFalse((path.parent / name).exists())  # no entry needs it: deleted
        self.assertNotIn("/", name)

        for _ in range(2):  # repeated calls add no repair and no timer
            await issues.recover(self.hass)
        self.assertEqual((len(ir.async_get(self.hass).issues), len(self.later)), (1, 1))
        await self.told()
        self.assertEqual((await self.pairings.recover()).untold, [name])  # no proof yet
        registry = ir.async_get(self.hass)
        await registry._store.async_save(registry._data_to_save())
        await issues.recover(self.hass)
        await self.told()
        self.assertEqual((await self.pairings.recover()).untold, [])

        flow = await self.open_fix("pairings_unreadable")
        self.assertIs((await flow.async_step_confirm({}))["type"], FlowResultType.CREATE_ENTRY)

    async def told(self):
        """Run the timer that looks for the repair on disk."""
        job = next(job for job in self.later if "unreadable" in self.names[job])
        self.later.remove(job)
        await job(None)

    async def test_done_before_the_look_at_the_disk_counts(self):
        self.put_unusable()
        await issues.recover(self.hass)
        issue, = ir.async_get(self.hass).issues.values()
        ir.async_delete_issue(self.hass, DOMAIN, issue.issue_id)
        await issues.recover(self.hass)
        self.assertEqual(self.issues(), set())  # does not come back
        await self.told()
        self.assertEqual((await self.pairings.recover()).untold, [])

    async def test_a_file_that_an_entry_needs_stays_where_it_is(self):
        entry = await self.add_entry()
        path = self.put_unusable()
        before = path.read_bytes()
        self.hass.data.pop("cassist.pairings")  # as after a restart
        with self.assertLogs(level="ERROR"):
            await self.set_up(entry)
        self.assertEqual(entry.error_reason_translation_key, "pairing_unreadable")
        self.assertEqual(path.read_bytes(), before)
        self.assertNotIn("pairings_unreadable", self.issues())

    async def test_done_is_remembered_at_once(self):
        self.put_unusable()
        await issues.recover(self.hass)
        flow = await self.open_fix("pairings_unreadable")
        await flow.async_step_confirm({})
        self.assertFalse([job for job in self.later if "unreadable" in self.names[job]])
        self.assertEqual((await PairingFile(self.hass).recover()).untold, [])  # as after a restart

    async def test_one_unusable_file_is_one_repair(self):
        await self.live()
        await self.unload(self.entry)
        path = self.put_unusable()
        self.hass.data.pop("cassist.pairings")
        with self.assertLogs("custom_components.cassist", "WARNING"):
            await self.remove()
        self.assertEqual(self.issues(), {"pairing_not_deleted"})
        await issues.recover(self.hass)
        self.assertEqual(self.issues(), {"pairings_unreadable"})
        self.assertTrue(path.exists())  # a new, usable one
        # A later failure is about a key in the new file and stays.
        later = await self.add_entry()
        with self.assertLogs("custom_components.cassist", "WARNING"):
            issues.set_not_deleted(self.hass, later, True)
        self.hass.data.pop(issues._RECOVERY)
        await issues.recover(self.hass)
        self.assertEqual(self.issues(), {"pairings_unreadable", "pairing_not_deleted"})

    async def orphan(self, count=1):
        """Keys as they are left if Core removed the players without us."""
        handles = [await self.pairings.save(self.engine.credentials()) for _ in range(count)]
        self.core_file()
        return handles

    def core_file(self, *entries):
        Path(self.hass.config.path(".storage", "core.config_entries")).write_text(json.dumps({
            "version": 1, "minor_version": 5, "key": "core.config_entries",
            "data": {"entries": list(entries)},
        }), encoding="utf-8")

    async def restarted_file(self):
        """What the storage says after a restart, when no timer is left."""
        self.hass.data.pop(issues._RECOVERY, None)
        self.later.clear()
        self.hass.data.pop("cassist.pairings")
        self.pairings = PairingFile.get(self.hass)
        return self.pairings

    async def registry_saved(self):
        registry = ir.async_get(self.hass)
        await registry._store.async_save(registry._data_to_save())

    async def told_orphaned(self):
        job = next(job for job in self.later if "orphaned" in self.names[job])
        self.later.remove(job)
        await job(None)

    async def test_keys_without_a_player_are_one_repair_until_done(self):
        handles = await self.orphan(3)
        for _ in range(3):  # repeated calls add no repair and no timer
            await issues.recover(self.hass)
        self.assertEqual([await self.pairings.has(handle) for handle in handles], [False] * 3)
        issue, = ir.async_get(self.hass).issues.values()
        self.assertEqual((issue.translation_key, issue.translation_placeholders), ("pairing_orphaned", COMMANDS))
        self.assertTrue(issue.is_persistent and issue.is_fixable)
        self.assertEqual(len(self.later), 1)

        flow = await self.open_fix("pairing_orphaned")
        self.assertEqual(self.issues(), {"pairing_orphaned"})  # looking is not Done
        self.assertIs((await flow.async_step_confirm({}))["type"], FlowResultType.CREATE_ENTRY)
        self.assertEqual(self.later, [])
        self.assertEqual((await (await self.restarted_file()).recover()).orphaned, [])

    async def test_a_crash_after_the_deletion_does_not_lose_the_message(self):
        handle, = await self.orphan()
        await self.pairings.recover()  # and here Home Assistant is killed
        self.assertFalse(await (await self.restarted_file()).has(handle))
        self.assertEqual(self.issues(), set())
        await issues.recover(self.hass)
        self.assertEqual(self.issues(), {"pairing_orphaned"})

    async def test_the_note_stays_until_the_repair_is_on_disk(self):
        await self.orphan()
        await issues.recover(self.hass)
        with patch.object(self.pairings, "told", wraps=self.pairings.told) as told:
            await self.told_orphaned()  # not written yet
            told.assert_not_awaited()
            await issues.recover(self.hass)
            await self.registry_saved()
            await self.told_orphaned()
            told.assert_awaited_once()
        self.assertEqual((await self.pairings.recover()).orphaned, [])
        self.assertEqual(self.issues(), {"pairing_orphaned"})  # only Done ends it

    async def test_done_in_cores_own_window_counts(self):
        await self.orphan()
        await issues.recover(self.hass)
        issue, = ir.async_get(self.hass).issues.values()
        ir.async_delete_issue(self.hass, DOMAIN, issue.issue_id)
        await issues.recover(self.hass)  # someone opens the window again
        self.assertEqual(self.issues(), set())
        await self.told_orphaned()
        self.assertEqual((await self.pairings.recover()).orphaned, [])

    async def test_a_second_clean_up_replaces_the_older_repair(self):
        await self.orphan()
        await issues.recover(self.hass)
        older, = ir.async_get(self.hass).issues.values()
        ir.async_ignore_issue(self.hass, DOMAIN, older.issue_id, True)
        await self.registry_saved()
        await self.told_orphaned()
        await self.orphan()
        await issues.recover(self.hass)
        newer, = ir.async_get(self.hass).issues.values()
        self.assertNotEqual(newer.issue_id, older.issue_id)
        self.assertIsNone(newer.dismissed_version)  # ignoring the old one does not hide it

    async def test_keys_deleted_right_after_done_have_a_message_of_their_own(self):
        await self.orphan()
        await issues.recover(self.hass)
        issue, = ir.async_get(self.hass).issues.values()
        ir.async_delete_issue(self.hass, DOMAIN, issue.issue_id)  # Done in Core's own window
        await self.orphan()
        await issues.recover(self.hass)
        self.assertEqual(self.issues(), {"pairing_orphaned"})
        while any("orphaned" in self.names[job] for job in self.later):
            await self.told_orphaned()
        self.assertEqual(self.issues(), {"pairing_orphaned"})
        self.assertEqual(len((await self.pairings.recover()).orphaned), 1)  # not on disk yet

    async def test_ignoring_a_repair_does_not_hide_the_next_clean_up(self):
        await self.orphan()
        await issues.recover(self.hass)
        older, = ir.async_get(self.hass).issues.values()
        ir.async_ignore_issue(self.hass, DOMAIN, older.issue_id, True)
        await self.registry_saved()
        await self.restarted_file()  # before the note was ended
        await self.orphan()
        await issues.recover(self.hass)
        newer, = ir.async_get(self.hass).issues.values()
        self.assertEqual(newer.translation_key, "pairing_orphaned")
        self.assertIsNone(newer.dismissed_version)

    async def test_a_deletion_without_proof_says_nothing(self):
        await self.orphan()
        with patch.object(self.pairings, "_save", side_effect=StorageFailed), self.assertRaises(StorageFailed):
            await issues.recover(self.hass)
        self.assertEqual((self.issues(), self.later), (set(), []))

    async def test_an_entry_of_any_kind_keeps_the_key(self):
        entry = await self.add_entry()
        for change in ({"disabled_by": ConfigEntryDisabler.USER}, {"state": ConfigEntryState.SETUP_ERROR}):
            with self.subTest(change=change):
                for name, value in change.items():
                    object.__setattr__(entry, name, value)
                self.core_file()  # Core's list alone is enough
                await issues.recover(self.hass)
                self.assertTrue(await self.pairings.has(entry.data["pairing"]))
                self.assertEqual(self.issues(), set())
        self.hass.config_entries._entries.clear()  # and so is its file
        for content in ('{"data": {"entries": [{"domain": "cassist", "data": {}}]}}', "{broken", None):
            with self.subTest(content=content):
                path = Path(self.hass.config.path(".storage", "core.config_entries"))
                path.unlink() if content is None else path.write_text(content, encoding="utf-8")
                await issues.recover(self.hass)
                self.assertTrue(await self.pairings.has(entry.data["pairing"]))
                self.assertEqual(self.issues(), set())

    async def test_an_unfinished_pairing_has_only_its_own_repair(self):
        for other_key, expected in ((False, {"pairing_uncertain"}), (True, {"pairing_uncertain", "pairing_orphaned"})):
            with self.subTest(other_key=other_key):
                attempt = await self.pairings.begin_attempt(None)
                await self.pairings.save(self.engine.credentials(), attempt=attempt)
                await self.restarted_file()  # no window is open any more
                if other_key:
                    await self.pairings.save(self.engine.credentials())
                self.core_file()
                await issues.recover(self.hass)
                await issues.raise_leftovers(self.hass)
                self.assertEqual(self.issues(), expected)
                await issues.finish_leftover(self.hass, attempt)

    async def test_a_key_that_could_not_be_deleted_is_then_one_message(self):
        await self.live()
        await self.unload(self.entry)
        with (
            patch.object(self.pairings, "remove", side_effect=StorageFailed),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            await self.remove()
        self.assertEqual(self.issues(), {"pairing_not_deleted"})
        self.core_file()
        damaged = Path(self.hass.config.path(".storage", "core.config_entries.corrupt.synthetic"))
        damaged.write_text(self.entry.data["pairing"], encoding="utf-8")
        await self.orphan()
        await issues.recover(self.hass)
        # Core lost its list once, so no key goes, and the message stays true.
        self.assertEqual(self.issues(), {"pairing_not_deleted"})
        damaged.unlink()
        await self.restarted_file()
        await self.registry_saved()
        await issues.recover(self.hass)
        self.assertEqual(self.issues(), {"pairing_orphaned"})

    async def test_a_key_of_an_unfinished_pairing_takes_its_old_message_along(self):
        await self.live()
        await self.unload(self.entry)
        with (
            patch.object(self.pairings, "remove", side_effect=StorageFailed),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            await self.remove()
        attempt = await self.pairings.begin_attempt(None)

        def bind(data):  # as if the minute after the pairing were not over
            data["attempts"][attempt]["handle"] = self.entry.data["pairing"]
            return True

        await self.pairings._change(bind)
        await self.registry_saved()
        await self.restarted_file()
        self.core_file()
        await issues.recover(self.hass)
        await issues.raise_leftovers(self.hass)
        self.assertFalse(await self.pairings.has(self.entry.data["pairing"]))
        self.assertEqual(self.issues(), {"pairing_uncertain"})

    async def test_other_repairs_stay(self):
        await self.attempt()
        await issues.raise_leftovers(self.hass)
        await self.orphan()
        await issues.recover(self.hass)
        self.assertEqual(self.issues(), {"pairing_uncertain", "pairing_orphaned"})

    async def test_the_window_cleans_up_and_pairs_as_usual(self):
        self.time.wall = time.time()  # the fake engine dates its approvals by the real clock
        handle, = await self.orphan()
        with patch.dict(HANDLERS, {DOMAIN: config_flow.CassistConfigFlow}):
            flows = self.hass.config_entries.flow
            window = await flows.async_init(DOMAIN, context={"source": "user"})
            self.assertEqual((window["type"], window["errors"] or {}), (FlowResultType.FORM, {}))
            self.assertFalse(await self.pairings.has(handle))
            self.assertEqual(self.issues(), {"pairing_orphaned"})
            result = await flows.async_configure(
                window["flow_id"], {"address": self.engine.origin, "code": self.engine.code()})
            while result["type"] in (FlowResultType.SHOW_PROGRESS, FlowResultType.SHOW_PROGRESS_DONE):
                await self.hass.async_block_till_done()
                result = await flows.async_configure(window["flow_id"])
        self.assertIs(result["type"], FlowResultType.CREATE_ENTRY)
        self.entry = result["result"]
        self.player = self.entry.runtime_data
        await self.until(lambda: self.player.access is Access.LIVE)
        self.assertTrue(await self.pairings.has(self.entry.data["pairing"]))
        self.assertEqual(self.issues(), {"pairing_orphaned"})
        await self.unload(self.entry)

    async def test_a_newer_file_is_looked_at_again_with_one_timer(self):
        self.put_unusable(version=2)
        for _ in range(2):
            await issues.recover(self.hass)
        again, = (job for job in self.later if "recover" in self.names[job])
        self.assertGreater(self.delays[again], 0)
        with patch.object(PairingFile, "recover", side_effect=StorageFailed), self.assertLogs(level="WARNING"):
            await again(None)  # a failure is no error of the timer

    async def test_a_failed_recovery_never_stops_a_pairing(self):
        for error in (StorageFailed(), ValueError("synthetic-sensitive-detail")):
            with (
                self.subTest(error=type(error)), patch.dict(HANDLERS, {DOMAIN: config_flow.CassistConfigFlow}),
                patch.object(PairingFile, "recover", side_effect=error) as recover,
                self.assertLogs(level="WARNING") as logs,
            ):
                logging.getLogger("custom_components.cassist").warning("synthetic")  # there may be no other
                flows, pairings = self.hass.config_entries.flow, self.engine.pairings
                window = await flows.async_init(DOMAIN, context={"source": "user"})
                self.assertEqual((window["type"], window["errors"] or {}), (FlowResultType.FORM, {}))
                result = await flows.async_configure(
                    window["flow_id"], {"address": self.engine.origin, "code": self.engine.code()})
                while result["type"] in (FlowResultType.SHOW_PROGRESS, FlowResultType.SHOW_PROGRESS_DONE):
                    await self.hass.async_block_till_done()
                    result = await flows.async_configure(window["flow_id"])
                self.assertIs(result["type"], FlowResultType.CREATE_ENTRY)
                self.assertEqual(self.engine.pairings, pairings + 1)
                self.assertGreaterEqual(recover.await_count, 3)  # window, before sending, setup
                self.entry = result["result"]
                self.player = self.entry.runtime_data
                await self.until(lambda: self.player.access is Access.LIVE)
                await self.unload(self.entry)
                await self.remove()
            self.assertNotIn("synthetic-sensitive-detail", "".join(logs.output))

    async def test_recovery_runs_again_after_a_removal(self):
        await self.live()
        await self.unload(self.entry)
        with patch.object(PairingFile, "recover", return_value=Recovery([], None)) as recover:
            await self.remove()
            recover.assert_not_awaited()  # Core's file still names the entry
            job, = self.later
            await job(None)
        recover.assert_awaited_once()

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
