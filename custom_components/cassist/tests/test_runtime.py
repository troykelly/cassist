"""The runtime with the real link and a fake engine; not the real engine."""

import asyncio
import gc
import shutil
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from unittest.mock import AsyncMock, patch

from homeassistant.config_entries import (
    ConfigEntries,
    ConfigEntry,
    ConfigEntryDisabler,
    ConfigEntryState,
)
from homeassistant.const import EVENT_HOMEASSISTANT_STOP
from homeassistant.core import CoreState, HomeAssistant

from custom_components import cassist
from custom_components.cassist import _player_link, client, issues, runtime
from custom_components.cassist._local_transport import IdentityMismatch
from custom_components.cassist._player_types import (
    Command,
    Item,
    Page,
    Refused,
    Reply,
    RequestFailed,
)
from custom_components.cassist.const import DOMAIN
from custom_components.cassist.runtime import Access
from custom_components.cassist.storage import PairingFile, StorageFailed
from custom_components.cassist.tests.fake_engine import HOLD
from custom_components.cassist.tests.runtime_fixture import RuntimeCase

REAUTH = ConfigEntry.async_start_reauth  # before the fixture replaces it
PAUSE, STOP, NEXT = Command("pause"), Command("stop"), Command("next")


class ConnectionTest(RuntimeCase):
    async def retry_delay(self):
        """Wait until the next attempt is planned; return its delay."""
        await self.until(lambda: "retry" in self.player._timers and not self.player._trying)
        return round(self.player._timers["retry"].when - self.time.now, 3)

    async def test_setup_loads_the_platforms_and_goes_live(self):
        player = await self.live()
        self.assertIs(self.entry.state, ConfigEntryState.LOADED)
        self.forward.assert_awaited_once_with(self.entry, runtime.PLATFORMS)
        self.assertEqual(player.instance, self.engine.instance)
        self.assertIsNotNone(player.snapshot)
        self.assertFalse(player.unconfirmed)
        self.assertEqual(self.issues(), set())

    async def test_events_reach_the_subscribers_until_they_leave(self):
        player = await self.live()
        calls = []
        leave = player.subscribe(lambda: calls.append(player.snapshot.state))
        frame = self.engine.example("watchEvent", "A bad file was skipped")
        await self.engine.publish(frame["snapshot"])
        await self.engine.settled()
        self.assertEqual(calls, [frame["snapshot"]["state"]])
        leave()
        await self.engine.drop()
        await self.until(lambda: player.access is Access.WAITING)
        self.assertEqual(len(calls), 1)

    async def test_nothing_is_sent_while_nothing_happens(self):
        await self.live()
        self.time.advance(20 * 86400)
        await self.idle()
        self.assertEqual((self.links, self.engine.commands), (1, []))
        self.assertEqual(self.waits(), [])

    async def test_delays_grow_to_a_cap_with_a_random_part(self):
        await self.live()
        self.engine.upgrade = "503"
        await self.engine.drop()
        delays = [await self.retry_delay()]
        for _ in range(6):
            self.time.advance(delays[-1])
            delays.append(await self.retry_delay())
        self.assertEqual(delays, [2, 4, 8, 16, 32, 60, 60])
        self.player._around = replace(self.around, chance=lambda: 1.0)
        self.time.advance(60)
        self.assertEqual(await self.retry_delay(), 90)

    async def test_retry_after_is_the_least_delay(self):
        await self.live()
        self.engine.upgrade, self.engine.retry_after = "429", 300
        await self.engine.drop()
        self.time.advance(await self.retry_delay())
        self.assertEqual(await self.retry_delay(), 300)
        # The random part comes on top, or all clients would return at once.
        self.player._around = replace(self.around, chance=lambda: 1.0)
        self.time.advance(300)
        self.assertEqual(await self.retry_delay(), 450)

    async def test_a_watch_can_ask_for_a_longer_delay(self):
        await self.live()

        async def refuse(connection, number, _body):
            await self.engine._respond(connection, number, {"code": "rate_limited", "retryAfterMs": 45000})

        await self.engine.end_watch("unavailable")
        with patch.object(self.engine, "_watch", refuse):
            self.time.advance(await self.retry_delay())
            self.assertEqual(await self.retry_delay(), 45)
        self.assertEqual(self.engine.connections, 1)

    async def test_the_old_connection_ends_before_a_new_one_starts(self):
        player = await self.live()
        gate = asyncio.Event()
        close = player._link.close

        async def slow():
            await gate.wait()
            await close()

        with patch.object(player._link, "close", slow):
            self.engine.answer({"code": "invalid_request"})
            reply = await player.command(PAUSE, person=True)
            self.assertEqual(reply, Reply("error", "invalid_request"))
            self.assertIs(player.access, Access.WAITING)
            self.time.advance(await self.retry_delay())
            await self.idle()
            self.assertEqual(self.links, 1)
            gate.set()
            await self.until(lambda: player.access is Access.LIVE)
        self.assertEqual((self.links, self.engine.connections), (2, 1))

    async def test_what_happens_before_the_watch_returns_counts(self):
        player = await self.live()
        newer = replace(player.snapshot, received=player.snapshot.received + 1000)
        cases = (
            (lambda events: events.snapshot(newer), Access.LIVE),
            (lambda events: events.watch_ended("unavailable"), Access.WAITING),
            (lambda events: events.watch_ended("not_found"), Access.REMOVED),
        )
        for happen, access in cases:
            with self.subTest(access=access):
                await self.engine.end_watch("unavailable")
                delay = await self.retry_delay()
                watch = player._link.watch

                async def busy(watch=watch, happen=happen):
                    snapshot = await watch()
                    happen(player._events)
                    return snapshot

                with patch.object(player._link, "watch", busy):
                    self.time.advance(delay)
                    await self.until(lambda: not player._trying)
                self.assertIs(player.access, access)
                self.assertIs(player.snapshot, newer if access is Access.LIVE else None)
                if access is Access.WAITING:
                    self.time.advance(await self.retry_delay())
                    await self.until(lambda: player.access is Access.LIVE)
                await self.idle()

    async def test_only_changes_are_told_and_one_bad_listener_harms_nobody(self):
        player = await self.live()
        calls = []

        def bad():
            raise ValueError("synthetic-sensitive-detail")

        player.subscribe(bad)
        player.subscribe(lambda: calls.append(player.unconfirmed))
        self.assertEqual(await player.command(PAUSE, person=True), Reply("accepted"))
        self.assertEqual(calls, [])  # nothing on screen is different
        self.engine.answer(None)
        task = asyncio.create_task(player.command(NEXT, person=True))
        await self.until(lambda: len(self.engine.commands) == 2)
        with self.assertLogs("custom_components.cassist", "ERROR") as logs:
            self.expire()
            self.assertEqual(await task, Reply("unknown"))
        self.assertEqual(calls, [True])
        self.assertNotIn("synthetic-sensitive-detail", "".join(logs.output))

    async def test_only_the_engine_ends_a_pairing_never_the_saved_date(self):
        """It stays valid while it is used, and the engine moves its end without a word."""
        player = await self.live(days=-400)
        self.time.advance(400 * 86400)
        await self.idle()
        self.assertEqual((player.access, self.issues(), self.links), (Access.LIVE, set(), 1))
        self.reauth.assert_not_called()
        self.engine.upgrade = "401"
        await self.engine.drop()
        await self.until(lambda: player.access is Access.WAITING)
        self.time.advance(3)
        await self.until(lambda: player.access is Access.REMOVED)
        self.reauth.assert_called_once()

    async def test_the_delay_starts_over_only_after_a_live_minute(self):
        player = await self.live()
        for live_for, expected in ((0, 2), (59, 4), (60, 2)):
            self.time.advance(live_for)
            await self.engine.drop()
            self.assertEqual(await self.retry_delay(), expected)
            self.assertIsNone(player.snapshot)
            self.time.advance(expected)
            await self.until(lambda: player.access is Access.LIVE)

    async def test_an_ended_watch_uses_the_same_connection_after_the_delay(self):
        player = await self.live()
        for code, delay in (("resync_required", 2), ("unavailable", 4)):
            with self.subTest(code=code):
                await self.engine.end_watch(code)
                self.assertEqual(await self.retry_delay(), delay)
                self.assertIs(player.access, Access.WAITING)
                self.time.advance(delay)
                await self.until(lambda: player.access is Access.LIVE)
                self.assertEqual(self.links, 1)

    async def test_an_idle_close_neither_counts_nor_shortens_the_delay(self):
        player = await self.live()
        await self.engine.end_watch("unavailable")
        self.assertEqual(await self.retry_delay(), 2)
        await self.engine.drop()
        await self.until(lambda: player._link is None)
        self.assertEqual((await self.retry_delay(), player._failures), (2, 1))

    async def test_a_long_delay_closes_the_connection_first(self):
        player = await self.live()
        await self.engine.end_watch("unavailable")
        await self.retry_delay()
        await self.idle()
        self.assertEqual(self.engine.connections, 1)
        self.time.advance(2)
        await self.until(lambda: player.access is Access.LIVE)
        player._failures = 5
        await self.engine.end_watch("unavailable")
        self.assertEqual(await self.retry_delay(), 60)
        await self.until(lambda: self.engine.connections == 0)

    async def test_a_new_instance_is_the_same_player(self):
        player = await self.live()
        await self.engine.restart()
        self.time.advance(await self.retry_delay())
        await self.until(lambda: player.access is Access.LIVE)
        self.assertEqual(player.instance, self.engine.instance)

    async def test_a_player_that_was_never_live_is_not_tried_again(self):
        self.engine.upgrade = "503"
        self.entry = await self.add_entry(watched=False)
        player = await self.set_up(self.entry)
        await self.until(lambda: player.access is Access.NO_ANSWER)
        self.time.advance(3600)
        await self.idle()
        self.assertEqual((self.links, self.engine.connections), (1, 0))
        self.assertIs(self.entry.state, ConfigEntryState.LOADED)
        self.engine.upgrade = "accept"  # and a reload is the way out
        await self.unload(self.entry)
        player = await self.set_up(self.entry)
        await self.until(lambda: player.access is Access.LIVE)

    async def test_the_first_live_watch_permits_reconnecting(self):
        await self.live(watched=False)
        await self.idle()
        self.assertEqual(await self.flags(), (True, False))
        await self.engine.drop()
        self.assertEqual(await self.retry_delay(), 2)

    async def test_final_answers_stop_for_good(self):
        def mismatch(*_):
            raise IdentityMismatch

        cases = (
            ("401", None, 30, Access.REMOVED, set(), True),
            ("accept", mismatch, 30, Access.NOT_CONFIRMED, {"not_confirmed"}, False),
        )
        for upgrade, failing, days, access, repairs, reauth in cases:
            with self.subTest(upgrade=upgrade, access=access):
                self.reauth.reset_mock()
                self.engine.upgrade = upgrade
                self.entry = await self.add_entry(days=days)
                with patch.object(_player_link, "open_link", failing or _player_link.open_link):
                    player = await self.set_up(self.entry)
                    await self.until(lambda player=player, access=access: player.access is access)
                attempts = self.links
                self.time.advance(3600)
                await self.idle()
                self.assertEqual(self.links, attempts)
                self.assertEqual(self.issues(), repairs)
                self.assertEqual(self.reauth.called, reauth)
                await self.unload(self.entry)
                self.assertEqual(self.issues(), set())

    async def test_an_engine_that_is_too_old_is_tried_rarely_and_found_after_its_update(self):
        for upgrade in ("no_echo", "double_echo"):
            with self.subTest(upgrade=upgrade):
                self.engine.upgrade = upgrade
                self.entry = await self.add_entry()
                player = await self.set_up(self.entry)
                await self.until(lambda player=player: player.access is Access.UPDATE_NEEDED)
                attempts = self.links
                self.time.advance(899)
                await self.idle()
                self.assertEqual((self.links, self.issues()), (attempts, {"update_needed"}))
                self.engine.upgrade = "accept"
                self.time.advance(1)
                await self.until(lambda player=player: player.access is Access.LIVE)
                self.time.advance(60)
                self.assertEqual((self.links, self.issues()), (attempts + 1, set()))
                await self.unload(self.entry)
                await self.engine.until(lambda: not self.engine.connections)

    def newer_player(self):
        """It adds a field to every snapshot, without having negotiated it."""
        seen = self.engine._seen
        return patch.object(self.engine, "_seen", lambda: seen() | {"fromTheFuture": 1})

    async def test_a_newer_player_is_tried_only_rarely(self):
        player = await self.live()
        with self.newer_player():
            await self.engine.publish(self.engine.snapshot)
            self.assertEqual(await self.retry_delay(), 2)
            self.assertIs(player.access, Access.WAITING)
            self.assertEqual(self.issues(), {"update_needed"})
            self.time.advance(2)
            for _ in range(3):
                await self.until(lambda: player.access is Access.UPDATE_NEEDED and not player._trying)
                self.assertEqual(await self.retry_delay(), 900)
                await self.until(lambda: not self.engine.connections)
                self.assertEqual(self.issues(), {"update_needed"})
                links = self.links
                self.time.advance(899)
                await self.idle()
                self.assertEqual(self.links, links)
                self.time.advance(1)
                await self.until(lambda links=links: self.links == links + 1)
            await self.until(lambda: player.access is Access.UPDATE_NEEDED and not player._trying)
        # One side was updated. Nobody has to do anything here.
        self.time.advance(await self.retry_delay())
        await self.until(lambda: player.access is Access.LIVE)
        self.assertEqual(self.issues(), {"update_needed"})
        self.time.advance(60)
        await self.idle()
        self.assertEqual(self.issues(), set())
        await self.engine.drop()
        self.assertEqual(await self.retry_delay(), 2)

    async def test_a_second_unreadable_message_within_a_live_minute_counts(self):
        player = await self.live()
        for live_for, access, delay in ((0, Access.WAITING, 2), (60, Access.WAITING, 2), (59, Access.UPDATE_NEEDED, 900)):
            with self.subTest(live_for=live_for, access=access):
                self.time.advance(live_for)
                await self.idle()
                with self.newer_player():
                    await self.engine.publish(self.engine.snapshot)
                    await self.until(lambda access=access: player.access is access)
                self.assertEqual((await self.retry_delay(), self.issues()), (delay, {"update_needed"}))
                self.time.advance(delay)
                await self.until(lambda: player.access is Access.LIVE)

    async def test_an_attempt_that_finds_nobody_goes_back_to_the_usual_delays(self):
        player = await self.live()
        with self.newer_player():
            await self.engine.publish(self.engine.snapshot)
            self.time.advance(await self.retry_delay())
            await self.until(lambda: player.access is Access.UPDATE_NEEDED and not player._trying)
        self.engine.upgrade = "503"  # it is being updated
        self.time.advance(await self.retry_delay())
        await self.until(lambda: player.access is Access.WAITING)
        self.assertLess(await self.retry_delay(), 60)

    async def test_a_newer_player_that_was_never_live_is_not_tried_again(self):
        with self.newer_player():
            self.entry = await self.add_entry(watched=False)
            player = await self.set_up(self.entry)
            await self.until(lambda: player.access is Access.UPDATE_NEEDED and not player._trying)
        self.assertNotIn("retry", player._timers)
        self.assertEqual(self.issues(), {"update_needed"})

    async def test_an_unreadable_message_while_the_watch_begins(self):
        player = await self.live()
        await self.engine.end_watch("unavailable")
        delay = await self.retry_delay()
        watch = player._link.watch

        async def then_unreadable():
            snapshot = await watch()
            with self.newer_player():
                await self.engine.publish(self.engine.snapshot)
                await self.until(lambda: player._events.dead)
            return snapshot

        with patch.object(player._link, "watch", then_unreadable):
            self.time.advance(delay)
            await self.until(lambda: player.access is Access.UPDATE_NEEDED and not player._trying)
        self.assertEqual(await self.retry_delay(), 900)

    async def test_one_unreadable_folder_does_not_end_access(self):
        player = await self.live()

        async def newer(connection, number, _body):
            await connection.send({"type": "result", "id": number, "body": {"fromTheFuture": 1}})

        with patch.object(self.engine, "_browse", newer), self.assertRaises(RequestFailed):
            await player.browse_folder(None)
        self.assertEqual(self.issues(), {"update_needed"})
        self.time.advance(await self.retry_delay())
        await self.until(lambda: player.access is Access.LIVE)
        self.time.advance(60)
        await self.idle()
        self.assertEqual((player.access, self.issues()), (Access.LIVE, set()))

    async def test_a_reload_that_works_withdraws_the_request_for_a_code(self):
        self.reauth.side_effect = lambda *a: REAUTH(self.entry, *a)
        self.engine.upgrade = "401"
        self.entry = await self.add_entry()
        self.player = await self.set_up(self.entry)
        await self.until(lambda: self.player.access is Access.REMOVED)
        await self.hass.async_block_till_done()
        self.assertEqual(self.issues(), {"config_entry_reauth"})
        await self.unload(self.entry)
        self.engine.upgrade = "accept"
        self.player = await self.set_up(self.entry)
        await self.until(lambda: self.player.access is Access.LIVE)
        await self.hass.async_block_till_done()
        self.assertEqual((self.issues(), self.hass.config_entries.flow.async_progress()), (set(), []))

    async def test_a_right_that_ends_drops_everything(self):
        player = await self.live()
        await self.engine.end_watch("not_found")
        await self.until(lambda: player.access is Access.REMOVED)
        self.assertIsNone(player.snapshot)
        self.reauth.assert_called_once()
        await self.until(lambda: self.engine.connections == 0)
        self.assertNotIn("retry", player._timers)

    async def test_unload_leaves_nothing_behind(self):
        for state in ("live", "waiting", "connecting"):
            with self.subTest(state=state):
                player = await self.live()
                if state != "live":
                    self.engine.upgrade = "hang" if state == "connecting" else "accept"
                    await self.engine.drop()
                    delay = await self.retry_delay()
                    if state == "connecting":
                        self.time.advance(delay)
                        await self.idle()
                        self.assertTrue(player._trying)
                self.assertTrue(await self.unload(self.entry))
                self.assertEqual((self.time.timers, player._tasks, player._link), ([], set(), None))
                await self.until(lambda: self.engine.connections == 0)
                self.assertEqual(self.count_stop_listeners(), self.stop_listeners)
                self.assertIs(self.entry.state, ConfigEntryState.NOT_LOADED)
                self.engine.upgrade = "accept"

    async def test_a_missing_or_unreadable_record(self):
        entry = await self.add_entry()
        with patch.object(PairingFile, "pairing", side_effect=StorageFailed), self.assertLogs(level="ERROR"):
            await self.set_up(entry)
        self.assertIs(entry.state, ConfigEntryState.SETUP_ERROR)
        self.assertEqual(entry.error_reason_translation_key, "pairing_unreadable")
        self.reauth.assert_not_called()
        await self.pairings.delete(entry.data["pairing"])
        with self.assertLogs(level="WARNING"):
            await self.set_up(entry)
        self.assertIs(entry.state, ConfigEntryState.SETUP_ERROR)
        self.assertEqual(entry.error_reason_translation_key, "pairing_missing")
        self.reauth.assert_called_once()
        self.assertEqual(self.links, 0)

    async def test_unused_tokens_go_after_a_live_minute_and_not_before(self):
        old = (await self.add_entry()).data["pairing"]
        self.hass.config_entries._entries.clear()
        await self.live()
        self.time.advance(59)
        await self.hass.async_block_till_done()
        self.assertIsNotNone(await self.pairings.pairing(old))
        self.time.advance(1)
        await self.until(lambda: not self.player._tasks)
        self.assertIsNone(await self.pairings.pairing(old))
        self.assertIsNotNone(await self.pairings.pairing(self.entry.data["pairing"]))

    async def test_removal_deletes_the_token(self):
        await self.live()
        await self.unload(self.entry)
        await self.remove()
        self.assertIsNone(await self.pairings.pairing(self.entry.data["pairing"]))

    async def test_removal_soon_after_pairing_again_leaves_no_token(self):
        for reloaded in (True, False):
            with self.subTest(reloaded=reloaded):
                await self.live()
                kept = await self.add_entry()
                object.__setattr__(kept, "disabled_by", ConfigEntryDisabler.USER)
                # The third belongs to no entry, as after an unfinished flow.
                handles = [
                    self.entry.data["pairing"], await self.pair_again(),
                    await self.pairings.save(self.engine.credentials()),
                ]
                if reloaded:
                    await self.unload(self.entry)
                    self.player = await self.set_up(self.entry)
                    await self.until(lambda: self.player.access is Access.LIVE)
                await self.remove()
                self.assertEqual([await self.pairings.pairing(handle) for handle in handles], [None] * 3)
                self.assertIsNotNone(await self.pairings.pairing(kept.data["pairing"]))
                del self.hass.config_entries._entries[kept.entry_id]

    async def test_two_ends_wait_for_the_same_work(self):
        player = await self.live()
        gate = asyncio.Event()
        close = player._link.close

        async def slow():
            await gate.wait()
            await close()

        with patch.object(player._link, "close", slow):
            unload = asyncio.create_task(self.unload(self.entry))
            await self.idle()
            stop = asyncio.create_task(player.stop())
            await self.idle()
            self.assertFalse(unload.done() or stop.done())
            stop.cancel()  # one that gives up does not end the work
            await self.idle()
            gate.set()
            self.assertTrue(await unload)
        self.assertEqual((player._tasks, self.time.timers), (set(), []))
        self.assertEqual(await self.flags(), (True, True))

    async def test_an_end_that_gives_up_does_not_free_the_next_one(self):
        player = await self.live()
        gate = asyncio.Event()
        close = player._link.close

        async def slow():
            await gate.wait()
            await close()

        with patch.object(player._link, "close", slow):
            first = asyncio.create_task(player.stop())
            await self.idle()
            first.cancel()
            await asyncio.wait([first])
            second = asyncio.create_task(player.stop())
            await self.idle()
            self.assertFalse(second.done())
            gate.set()
            await second
        self.assertEqual((player._tasks, self.time.timers), (set(), []))
        self.assertEqual(await self.flags(), (True, True))

    async def test_core_really_stops(self):
        """Core cancels background tasks first, and only then tells anybody."""
        for command_open in (False, True):
            with self.subTest(command_open=command_open):
                if command_open:
                    await self.asyncSetUp()  # another Core and engine
                player = await self.live()
                task = None
                if command_open:
                    self.engine.answer(HOLD)
                    task = asyncio.create_task(player.command(NEXT, person=True))
                    await self.until(lambda: self.engine.commands)
                await self.hass.async_stop(force=True)
                if task is not None:
                    self.assertEqual(await task, Reply("unknown"))
                self.assertEqual((player._tasks, self.time.timers, player._link), (set(), [], None))
                # Read what is on disk, not what this run remembers.
                stored = await PairingFile(self.hass).pairing(self.entry.data["pairing"])
                self.assertEqual((stored.watched, stored.settled), (True, not command_open))

    async def slow_setup(self):
        """Start a setup whose platforms are not loaded yet."""
        gate = asyncio.Event()

        async def load(*_):
            await gate.wait()

        self.forward.side_effect = load
        self.entry = await self.add_entry()
        setup = asyncio.create_task(self.set_up(self.entry))
        await self.until(lambda: self.forward.called)
        return gate, setup

    async def test_an_unload_waits_for_a_slow_setup(self):
        gate, setup = await self.slow_setup()
        unload = asyncio.create_task(self.unload(self.entry))
        await self.idle()
        self.assertFalse(unload.done())
        self.assertEqual(self.links, 0)  # no connection before the entities
        gate.set()
        player = await setup
        self.assertTrue(await unload)
        self.assertEqual((player._tasks, self.time.timers, player._link), (set(), [], None))
        await self.until(lambda: self.engine.connections == 0)
        self.assertEqual(await self.flags(), (True, True))

    async def test_no_connection_starts_while_home_assistant_stops(self):
        gate, setup = await self.slow_setup()
        self.hass.bus.async_fire(EVENT_HOMEASSISTANT_STOP)
        await self.idle()
        gate.set()
        player = await setup
        await self.idle()
        self.assertEqual((self.links, player._tasks, self.time.timers), (0, set(), []))
        self.assertEqual(await self.flags(), (True, True))

    async def test_a_setup_that_meets_the_end_of_home_assistant_changes_nothing(self):
        async def stopping(_hass):
            self.hass.set_state(CoreState.stopping)

        for settled in (True, False):
            with self.subTest(settled=settled):
                self.hass.set_state(CoreState.running)
                self.entry = await self.add_entry(settled=settled)
                with patch.object(issues, "raise_leftovers", stopping):
                    await self.set_up(self.entry)
                await self.idle()
                self.assertEqual((self.links, self.time.timers), (0, []))
                self.assertEqual(await self.flags(), (True, settled))

    async def test_platforms_that_fail_to_load_leave_nothing_behind(self):
        self.forward.side_effect = ValueError("synthetic")
        self.entry = await self.add_entry()
        with self.assertLogs(level="ERROR"):
            await self.set_up(self.entry)
        self.assertIs(self.entry.state, ConfigEntryState.SETUP_ERROR)
        self.hass.config_entries.async_unload_platforms.assert_awaited_once_with(self.entry, runtime.PLATFORMS)
        self.assertEqual((self.links, self.time.timers), (0, []))
        self.assertEqual(self.count_stop_listeners(), self.stop_listeners)
        self.assertEqual(await self.flags(), (True, True))

    async def entries_on_disk(self):
        """What Core would load if it started now."""
        with tempfile.TemporaryDirectory() as copy:
            shutil.copytree(self.hass.config.path(".storage"), Path(copy, ".storage"))
            other = HomeAssistant(copy)
            try:
                other.config_entries = ConfigEntries(other, {})
                await other.config_entries.async_initialize()
                return {entry.entry_id: dict(entry.data) for entry in other.config_entries.async_entries()}
            finally:
                await other.async_stop(force=True)

    async def test_an_entry_whose_first_setup_was_cancelled_survives_a_restart(self):
        # For the first player of all, Core loads Cassist itself on the way.
        for crash, first in ((True, False), (False, False), (True, True)):
            with self.subTest(crash=crash, first=first):
                if not crash or first:
                    await self.asyncSetUp()  # another Core and engine
                if not first:
                    self.hass.config.components.add(DOMAIN)
                self.entry = await self.add_entry()
                manager = self.hass.config_entries
                manager._entries.clear()  # Core adds it, as after the flow
                gate, loaded = asyncio.Event(), []

                async def load(*_, gate=gate, loaded=loaded):
                    await gate.wait()
                    loaded.append(True)

                self.forward.side_effect = load
                with (
                    patch("homeassistant.config_entries.SAVE_DELAY", 0 if crash else 1),
                    self.assertLogs(level="ERROR"),
                ):
                    adding = asyncio.create_task(manager.async_add(self.entry))
                    await self.until(lambda: self.forward.called)
                    adding.cancel()  # the browser has gone
                    await self.idle()
                    self.assertFalse(adding.done())  # loading is not cut off
                    gate.set()
                    await asyncio.wait([adding])
                    self.assertEqual((loaded, adding.cancelled()), ([True], True))
                    self.hass.config_entries.async_unload_platforms.assert_awaited()
                    self.forward.side_effect = None
                    self.assertTrue(await manager.async_reload(self.entry.entry_id))
                    self.player = self.entry.runtime_data
                    await self.until(lambda: self.player.access is Access.LIVE)
                    self.time.advance(60)
                    await self.until(lambda: not self.player._tasks)
                    if crash:
                        await self.hass.async_block_till_done()
                    else:
                        await self.hass.async_stop(force=True)
                self.assertEqual(await self.entries_on_disk(), {self.entry.entry_id: dict(self.entry.data)})

    async def test_core_is_asked_to_save_an_entry_only_once(self):
        await self.live()
        with patch.object(self.hass.config_entries, "_async_schedule_save") as save:
            for _ in range(2):
                await self.unload(self.entry)
                self.player = await self.set_up(self.entry)
        save.assert_not_called()

    async def test_a_second_cancel_does_not_cut_off_the_way_back(self):
        gate, setup = await self.slow_setup()
        with self.assertLogs(level="ERROR"):
            for _ in range(3):
                setup.cancel()
                await self.idle()
                self.assertFalse(setup.done())
            gate.set()
            await asyncio.wait([setup])
        self.assertTrue(setup.cancelled())
        self.hass.config_entries.async_unload_platforms.assert_awaited_once()
        self.assertEqual((self.links, self.time.timers), (0, []))

    async def test_a_cancel_during_the_way_back_of_a_failed_setup_is_passed_on(self):
        gate, begun = asyncio.Event(), asyncio.Event()

        async def unload(*_):
            begun.set()
            await gate.wait()
            return True

        self.forward.side_effect = ValueError("synthetic")
        self.entry = await self.add_entry()
        with patch.object(self.hass.config_entries, "async_unload_platforms", unload):
            setup = asyncio.create_task(runtime.async_setup_player(self.hass, self.entry))
            await begun.wait()
            setup.cancel()
            await self.idle()
            self.assertFalse(setup.done())
            gate.set()
            await asyncio.wait([setup])
        self.assertTrue(setup.cancelled())  # and not the ValueError

    async def cancelled_removal(self, delete):
        """The browser goes away twice while the token is being deleted."""
        await self.live()
        await self.unload(self.entry)
        gate = asyncio.Event()
        begun = asyncio.Event()

        async def slow(*arguments):
            begun.set()
            await gate.wait()
            await delete(*arguments)

        manager = self.hass.config_entries
        with patch.object(self.pairings, "remove", slow), patch.object(manager, "_async_schedule_save") as save:
            removing = asyncio.create_task(manager.async_remove(self.entry.entry_id))
            await begun.wait()
            for _ in range(2):
                removing.cancel()
                await self.idle()
                self.assertFalse(removing.done())
            gate.set()
            await asyncio.wait([removing])
        self.assertTrue(removing.cancelled())
        save.assert_called()  # or the entry would be back after a restart

    async def test_a_cancelled_removal_is_still_complete(self):
        await self.cancelled_removal(self.pairings.remove)
        self.assertIsNone(await self.pairings.pairing(self.entry.data["pairing"]))
        self.assertEqual(self.issues(), set())

    async def test_a_removal_that_fails_and_is_cancelled_is_still_saved(self):
        await self.live()
        await self.unload(self.entry)
        gate, begun = asyncio.Event(), asyncio.Event()

        async def fail(*_):
            begun.set()
            await gate.wait()
            raise ValueError("synthetic-sensitive-detail")

        manager = self.hass.config_entries
        with (
            patch.object(runtime, "async_remove_player", fail),
            patch.object(manager, "_async_schedule_save") as save,
            self.assertLogs("custom_components.cassist", "ERROR") as logs,
        ):
            removing = asyncio.create_task(manager.async_remove(self.entry.entry_id))
            await begun.wait()
            removing.cancel()
            await self.idle()
            gate.set()
            await asyncio.wait([removing])
        save.assert_called()  # or the entry would be back after a restart
        self.assertTrue(removing.cancelled())
        self.assertNotIn("synthetic-sensitive-detail", "".join(logs.output))

    async def test_a_time_limit_around_a_removal_still_ends_it(self):
        await self.live()
        await self.unload(self.entry)
        gate, real = asyncio.Event(), self.pairings.remove

        async def slow(*arguments):
            await gate.wait()
            await real(*arguments)

        async def limited():
            async with asyncio.timeout(0.01):
                await cassist.async_remove_entry(self.hass, self.entry)
                await asyncio.sleep(0)  # Core's next real wait

        del self.hass.config_entries._entries[self.entry.entry_id]
        with patch.object(self.pairings, "remove", slow):
            removing = asyncio.create_task(limited())
            await asyncio.wait([removing], timeout=0.05)
            self.assertFalse(removing.done())
            gate.set()
            await asyncio.wait([removing])
        self.assertIsInstance(removing.exception(), TimeoutError)
        self.assertIsNone(await self.pairings.pairing(self.entry.data["pairing"]))

    async def test_a_cancel_counts_more_than_a_failure(self):
        gate = asyncio.Event()

        async def fail():
            await gate.wait()
            raise ValueError("synthetic-sensitive-detail")

        for cancel in (True, False):
            with self.subTest(cancel=cancel):
                gate.clear()
                waiting = asyncio.create_task(cassist.finish(self.hass, fail(), "synthetic work"))
                await self.idle()
                if cancel:
                    waiting.cancel()
                    await self.idle()
                    with self.assertLogs("custom_components.cassist", "ERROR") as logs:
                        gate.set()
                        await asyncio.wait([waiting])
                    self.assertTrue(waiting.cancelled())
                    self.assertNotIn("synthetic-sensitive-detail", "".join(logs.output))
                else:
                    gate.set()
                    with self.assertRaises(ValueError):
                        await waiting

    async def test_a_cancelled_removal_still_says_what_is_left(self):
        with self.assertLogs("custom_components.cassist", "WARNING"):
            await self.cancelled_removal(AsyncMock(side_effect=StorageFailed))
        self.assertEqual(self.issues(), {"pairing_not_deleted"})

    async def test_loading_that_never_ends_is_cut_off_after_a_while(self):
        cut_off = []

        async def load(*_):
            try:
                await asyncio.Event().wait()
            except asyncio.CancelledError:
                cut_off.append(True)
                raise

        self.forward.side_effect = load
        self.entry = await self.add_entry()
        with patch.object(runtime, "STOP_SECONDS", 0.01), self.assertLogs(level="ERROR"):
            setup = asyncio.create_task(self.set_up(self.entry))
            await self.until(lambda: self.forward.called)
            setup.cancel()
            done, _ = await asyncio.wait([setup], timeout=5)
        self.assertEqual((len(done), cut_off), (1, [True]))
        self.assertTrue(setup.cancelled())
        self.assertEqual((self.links, self.time.timers), (0, []))
        self.assertEqual(await self.flags(), (True, True))

    async def failed_unload(self, **options):
        player = await self.live(**options)
        with patch.object(self.hass.config_entries, "async_unload_platforms", AsyncMock(return_value=False)):
            self.assertFalse(await self.unload(self.entry))
        self.assertIs(player.access, Access.LIVE)
        return player

    async def test_removal_after_a_failed_unload_still_ends_everything(self):
        player = await self.failed_unload()
        player._set_issue("no_connection", True)
        await self.remove()
        self.assertEqual(self.issues(), set())
        self.assertEqual((player._tasks, self.time.timers, player._link), (set(), [], None))
        await self.until(lambda: self.engine.connections == 0)
        self.assertIsNone(await self.pairings.pairing(self.entry.data["pairing"]))

    async def test_a_connection_that_does_not_end_cannot_keep_the_token(self):
        for problem in ("hangs", "fails"):
            with self.subTest(problem=problem):
                player = await self.failed_unload()
                forever = asyncio.Event()
                # Also if this test fails: Core waits minutes for an open task.
                self.addCleanup(forever.set)

                async def broken(problem=problem, forever=forever):
                    if problem == "fails":
                        raise ValueError("synthetic-sensitive-detail")
                    await forever.wait()

                with (
                    patch.object(player, "_stop", broken), patch.object(runtime, "STOP_SECONDS", 0),
                    self.assertLogs("custom_components.cassist", "WARNING") as logs,
                ):
                    await self.remove()
                self.assertNotIn("synthetic-sensitive-detail", "".join(logs.output))
                self.assertIsNone(await self.pairings.pairing(self.entry.data["pairing"]))
                forever.set()
                await player._stop()

    async def test_a_token_that_cannot_be_deleted_does_not_keep_the_connection(self):
        player = await self.failed_unload()
        with (
            patch.object(PairingFile, "remove", side_effect=StorageFailed),
            self.assertLogs("custom_components.cassist", "WARNING"),
        ):
            await self.remove()
        self.assertEqual((player._tasks, self.time.timers, player._link), (set(), [], None))


class CommandTest(RuntimeCase):
    async def unknown(self, command=NEXT, **options):
        """A command whose reply does not come in time."""
        self.engine.answer(None)
        sent = len(self.engine.commands)
        task = asyncio.create_task(self.player.command(command, person=True, **options))
        await self.until(lambda: len(self.engine.commands) > sent)
        self.expire()
        self.assertEqual(await task, Reply("unknown"))

    async def fresh(self):
        await self.until(lambda: not self.player._guard.needs_snapshot)

    async def refused(self, command, *, person):
        with self.assertRaises(Refused) as refusal:
            await self.player.command(command, person=person)
        return refusal.exception.key

    async def test_replies_pass_through(self):
        player = await self.live()
        self.engine.answer({"outcome": "accepted"}, {"outcome": "rejected", "reason": "stale_track"}, {"code": "forbidden"})
        self.assertEqual(await player.command(PAUSE, person=False), Reply("accepted"))
        self.assertEqual(await player.command(PAUSE, person=False), Reply("rejected", "stale_track"))
        self.assertEqual(await player.command(PAUSE, person=False), Reply("error", "forbidden"))
        self.assertFalse(player.unconfirmed)

    async def test_an_unknown_command_is_never_sent_again(self):
        player = await self.live()
        await self.unknown()
        self.assertTrue(player.unconfirmed)
        self.assertIs(player.access, Access.LIVE)  # Stop stays within reach
        self.assertIsNotNone(player.snapshot)
        await self.fresh()
        self.assertEqual(self.links, 1)  # a new watch on the same connection
        self.time.advance(60)
        await self.idle()
        self.assertFalse(player.unconfirmed)
        self.assertEqual([command["kind"] for command in self.engine.commands], ["next"])

    async def test_automations_are_refused_and_not_kept(self):
        player = await self.live()
        await self.unknown()
        for command in (PAUSE, STOP):
            self.assertEqual(await self.refused(command, person=False), "automation_refused")
        await self.fresh()
        self.time.advance(59)
        for command in (PAUSE, STOP):
            self.assertEqual(await self.refused(command, person=False), "automation_refused")
        self.time.advance(1)
        self.assertEqual(await player.command(PAUSE, person=False), Reply("accepted"))
        self.assertEqual([command["kind"] for command in self.engine.commands], ["next", "pause"])

    async def test_a_persons_stop_does_not_wait_for_the_snapshot(self):
        player = await self.live()
        with patch.object(self.engine, "_watch", self.silence):
            await self.unknown()
            self.assertEqual(await self.refused(PAUSE, person=True), "still_checking")
            self.assertEqual(await player.command(STOP, person=True), Reply("accepted"))
            self.assertTrue(player.unconfirmed)

    async def silence(self, *_):
        """A watch request that gets no answer."""

    async def test_a_persons_stop_needs_no_watch(self):
        player = await self.live()
        await self.engine.end_watch("unavailable")
        await self.until(lambda: player.access is Access.WAITING)
        self.assertEqual(await player.command(PAUSE, person=True), Reply("not_sent"))
        self.assertEqual(await player.command(STOP, person=False), Reply("not_sent"))
        self.assertEqual(await player.command(STOP, person=True), Reply("accepted"))
        self.assertEqual([command["kind"] for command in self.engine.commands], ["stop"])

    async def test_a_second_unknown_needs_a_second_watch(self):
        player = await self.live()
        register, waiting = self.engine._watch, []

        async def hold(*request):
            waiting.append(request)

        with patch.object(self.engine, "_watch", hold):
            await self.unknown()
            await self.until(lambda: len(waiting) == 1)
            await self.unknown(STOP)
            await register(*waiting[0])
            await self.until(lambda: len(waiting) == 2)
            self.assertEqual(await self.refused(PAUSE, person=True), "still_checking")
            await register(*waiting[1])
            await self.fresh()
        self.assertTrue(player.unconfirmed)
        self.assertEqual((len(waiting), self.links), (2, 1))

    async def test_a_lost_watch_ends_the_old_minute(self):
        await self.live()
        await self.unknown()
        await self.fresh()
        self.engine.upgrade = "503"
        await self.engine.drop()
        await self.until(lambda: self.player.access is Access.WAITING)
        self.time.advance(61)
        await self.unload(self.entry)
        self.assertEqual(await self.flags(), (True, False))

    async def test_the_answer_to_an_earlier_command_proves_nothing(self):
        player = await self.live()
        self.engine.answer(HOLD, None)
        earlier = asyncio.create_task(player.command(NEXT, person=True))
        await self.until(lambda: len(self.engine.commands) == 1)
        stop = asyncio.create_task(player.command(STOP, person=True))
        await self.until(lambda: len(self.engine.commands) == 2)
        self.expire("stop")
        self.assertEqual(await stop, Reply("unknown"))
        await self.fresh()
        await self.engine.release()
        self.assertEqual(await earlier, Reply("accepted"))
        self.assertTrue(player.unconfirmed)

    async def test_a_command_answered_by_the_link_leaves_its_place_free(self):
        player = await self.live()
        gone = await player.command(Command("play", id="not an identifier"), person=True)
        self.assertEqual(gone, Reply("rejected", "not_found"))
        self.assertEqual(await player.command(PAUSE, person=True), Reply("accepted"))

    async def test_a_persons_accepted_command_ends_the_minute(self):
        player = await self.live()
        await self.unknown()
        await self.fresh()
        self.assertEqual(await player.command(PAUSE, person=True), Reply("accepted"))
        self.assertFalse(player.unconfirmed)
        self.assertNotIn("quiet", player._timers)

    async def test_a_lost_connection_waits_and_needs_a_new_minute(self):
        player = await self.live()
        self.engine.answer(HOLD)
        task = asyncio.create_task(player.command(NEXT, person=False))
        await self.until(lambda: self.engine.commands)
        await self.engine.drop()
        self.assertEqual(await task, Reply("unknown"))
        self.assertIs(player.access, Access.WAITING)
        await self.idle()
        self.assertEqual(self.links, 1)  # not at once: the usual delay
        self.assertEqual(await player.command(STOP, person=True), Reply("not_sent"))
        self.time.advance(2)
        await self.until(lambda: player.access is Access.LIVE)
        self.time.advance(59)
        self.assertTrue(player.unconfirmed)
        self.time.advance(1)
        self.assertFalse(player.unconfirmed)
        self.assertEqual(len(self.engine.commands), 1)

    async def test_a_cancelled_script_does_not_lose_the_outcome(self):
        player = await self.live()
        self.engine.answer(HOLD)
        script = asyncio.create_task(player.command(NEXT, person=False))
        await self.until(lambda: self.engine.commands)
        script.cancel()
        await asyncio.wait([script])
        self.assertTrue(script.cancelled())
        self.expire()
        await self.until(lambda: player.unconfirmed)

    async def test_a_second_command_is_not_sent_but_stop_is(self):
        player = await self.live()
        self.engine.answer(HOLD)
        first = asyncio.create_task(player.command(NEXT, person=True))
        await self.until(lambda: self.engine.commands)
        self.assertEqual(await player.command(Command("resume"), person=True), Reply("error", "rate_limited"))
        stops = [asyncio.create_task(player.command(STOP, person=True)) for _ in range(2)]
        await self.until(lambda: len(self.engine.commands) == 2)
        await self.engine.release()
        self.assertEqual(await asyncio.gather(*stops), [Reply("accepted")] * 2)
        self.assertEqual(await first, Reply("accepted"))
        self.assertEqual([command["kind"] for command in self.engine.commands], ["next", "stop"])

    async def test_a_restart_during_a_block_starts_blocked(self):
        await self.live()
        self.assertEqual(await self.flags(), (True, False))
        await self.unknown()
        await self.unload(self.entry)
        self.assertEqual(await self.flags(), (True, False))
        self.player = await self.set_up(self.entry)
        self.assertTrue(self.player.unconfirmed)
        await self.until(lambda: self.player.access is Access.LIVE)
        self.assertEqual(await self.refused(STOP, person=False), "automation_refused")
        self.time.advance(60)
        self.assertFalse(self.player.unconfirmed)

    async def test_pairing_again_keeps_the_block_and_adds_none(self):
        for unknown in (True, False):
            with self.subTest(unknown=unknown):
                await self.live()
                if unknown:
                    await self.unknown()
                old = self.entry.data["pairing"]
                await self.pair_again()
                await self.unload(self.entry)
                if unknown:
                    await self.pairings.delete(old)  # the copy must do then
                self.player = await self.set_up(self.entry)
                self.assertEqual(self.player.unconfirmed, unknown)
                await self.unload(self.entry)

    async def test_an_error_that_ends_access_while_a_watch_is_registered(self):
        for code, access in (("invalid_request", Access.WAITING), ("not_found", Access.REMOVED)):
            with self.subTest(code=code):
                player = await self.live()
                # The watch request must not end by its own time limit first.
                with (
                    patch.object(self.engine, "_watch", self.silence),
                    patch.object(_player_link, "REQUEST_SECONDS", 60),
                ):
                    await self.unknown()
                    self.assertTrue(player._trying)
                    self.engine.answer({"code": code})
                    self.assertEqual(await player.command(STOP, person=True), Reply("error", code))
                    await self.until(lambda player=player: not player._trying)
                self.assertIs(player.access, access)
                self.assertEqual("retry" in player._timers, access is Access.WAITING)
                await self.unload(self.entry)

    async def test_a_clean_unload_starts_without_a_block(self):
        await self.live()
        await self.unload(self.entry)
        self.assertEqual(await self.flags(), (True, True))
        self.player = await self.set_up(self.entry)
        self.assertFalse(self.player.unconfirmed)

    async def test_an_unload_with_an_open_command_is_not_clean(self):
        player = await self.live()
        self.engine.answer(HOLD)
        task = asyncio.create_task(player.command(NEXT, person=True))
        await self.until(lambda: self.engine.commands)
        await self.unload(self.entry)
        self.assertEqual(await task, Reply("unknown"))
        self.assertEqual(await self.flags(), (True, False))
        self.assertEqual((player._tasks, self.time.timers), (set(), []))

    async def test_home_assistant_stopping_is_a_clean_end(self):
        player = await self.live()
        self.hass.bus.async_fire(EVENT_HOMEASSISTANT_STOP)
        await self.hass.async_block_till_done()
        self.assertEqual(await self.flags(), (True, True))
        self.assertEqual((player._tasks, self.time.timers), (set(), []))
        self.assertTrue(await self.unload(self.entry))

    async def test_a_command_answered_not_found_ends_access(self):
        player = await self.live()
        self.engine.answer({"code": "not_found"})
        self.assertEqual(await player.command(PAUSE, person=True), Reply("error", "not_found"))
        self.assertIs(player.access, Access.REMOVED)
        self.reauth.assert_called_once()


class VolumeTest(RuntimeCase):
    async def live(self, volume=40, **options):
        self.engine.volume = volume
        return await super().live(**options)

    def ask(self, percent, *, person=True):
        return asyncio.create_task(self.player.set_volume(percent, person=person))

    def sent(self):
        return [command.get("percent", command["kind"]) for command in self.engine.commands]

    async def held(self, percent=10):
        """A volume that the player has not answered."""
        self.engine.answer(HOLD)
        task = self.ask(percent)
        await self.until(lambda: self.engine.commands)
        return task

    async def test_a_slow_drag_sends_one_at_a_time_and_ends_with_the_last(self):
        await self.live()
        first = await self.held(10)
        later = [self.ask(percent) for percent in (20, 30, 50)]
        await self.idle()
        self.assertEqual(self.sent(), [10])
        await self.engine.release()
        self.assertEqual(await first, Reply("accepted"))
        await self.idle()
        self.assertEqual(self.sent(), [10])  # not before its turn
        self.time.advance(runtime.VOLUME_SECONDS)
        self.assertEqual(await asyncio.gather(*later), [Reply("accepted")] * 3)
        self.assertEqual(self.sent(), [10, 50])

    async def test_a_wheel_sends_few_messages(self):
        player = await self.live()
        asked = []
        for step in range(100):  # two seconds
            asked.append(self.ask(step % 90))
            await self.idle()
            self.time.advance(0.02)
        self.time.advance(1)
        self.assertEqual(set(await asyncio.gather(*asked)), {Reply("accepted")})
        self.assertLessEqual(len(self.sent()), 10)
        self.assertEqual(self.sent()[-1], 9)
        self.assertIs(player.access, Access.LIVE)

    async def test_the_same_value_twice_is_sent_once(self):
        await self.live()
        first = await self.held(10)
        again = self.ask(10)
        await self.idle()
        await self.engine.release()
        await first
        await self.idle()
        self.time.advance(runtime.VOLUME_SECONDS)
        self.assertEqual(await again, Reply("accepted"))
        self.assertEqual(self.sent(), [10])
        # Later, somebody else may have changed it.
        self.time.advance(5)
        self.assertEqual(await self.ask(10), Reply("accepted"))
        self.assertEqual(self.sent(), [10, 10])

    async def test_the_same_value_after_a_long_wait_is_sent(self):
        player = await self.live()
        await self.ask(10)
        self.engine.answer(HOLD)
        following = asyncio.create_task(player.command(NEXT, person=True))
        await self.until(lambda: len(self.engine.commands) == 2)
        volume = self.ask(10)
        await self.idle()
        self.time.advance(3)
        await self.engine.release()
        self.assertEqual(await asyncio.gather(following, volume), [Reply("accepted")] * 2)
        self.assertEqual(self.sent(), [10, "next", 10])

    async def test_a_lost_connection_forgets_what_was_asked_for(self):
        player = await self.live()
        await self.ask(50)
        await self.engine.drop()
        await self.until(lambda: player.access is Access.WAITING)
        self.assertIsNone(player.volume)

    async def test_a_button_waits_for_the_volume_and_goes_before_the_next_one(self):
        player = await self.live()
        first = await self.held(10)
        waiting = self.ask(20)
        pause = asyncio.create_task(player.command(PAUSE, person=True))
        await self.idle()
        self.assertEqual(self.sent(), [10])
        await self.engine.release()
        self.assertEqual(await asyncio.gather(first, pause), [Reply("accepted")] * 2)
        self.time.advance(1)
        self.assertEqual(await waiting, Reply("accepted"))
        self.assertEqual(self.sent(), [10, "pause", 20])

    async def test_the_volume_waits_for_another_command(self):
        player = await self.live()
        self.engine.answer(HOLD)
        following = asyncio.create_task(player.command(NEXT, person=True))
        await self.until(lambda: self.engine.commands)
        volume = self.ask(20)
        await self.idle()
        self.assertEqual(self.sent(), ["next"])
        await self.engine.release()
        self.assertEqual(await asyncio.gather(following, volume), [Reply("accepted")] * 2)
        self.assertEqual(self.sent(), ["next", 20])

    async def test_stop_never_waits_and_drops_a_waiting_button(self):
        player = await self.live()
        first = await self.held(10)
        resume = asyncio.create_task(player.command(Command("resume"), person=True))
        await self.idle()
        stop = asyncio.create_task(player.command(STOP, person=True))
        await self.until(lambda: self.sent() == [10, "stop"])
        await self.engine.release()
        self.assertEqual(await asyncio.gather(first, stop), [Reply("accepted")] * 2)
        self.assertEqual(await resume, Reply("error", "cancelled"))
        self.assertEqual(self.sent(), [10, "stop"])

    async def test_the_last_value_waits_until_the_link_may_send(self):
        player = await self.live()
        # As if somebody had just opened several large folders.
        with patch.object(player._link, "command_delay", return_value=0.6):
            volume = self.ask(20)
            await self.idle()
            self.assertEqual(self.waits()[0], 0.6)
        self.assertEqual(self.sent(), [])
        self.time.advance(0.6)
        self.assertEqual(await volume, Reply("accepted"))
        self.assertEqual(self.sent(), [20])

    async def test_a_link_at_its_limit_delays_the_volume_and_loses_nothing(self):
        player = await self.live()
        for _ in range(_player_link._PACE_MESSAGES):
            player._link._messages.pace.sent()
        self.assertEqual(await player.command(PAUSE, person=True), Reply("error", "rate_limited"))
        volume = self.ask(20)
        await self.idle()
        self.assertEqual(self.sent(), [])
        while not volume.done():  # the link counts in real time, about a second
            await asyncio.sleep(0.02)
            self.time.advance(0.02)
        self.assertEqual(await volume, Reply("accepted"))
        self.assertEqual(self.sent(), [20])

    async def test_each_caller_gets_the_words_for_itself(self):
        await self.live()
        first = await self.held(10)
        for order in ((True, False), (False, True)):
            waiting = [self.ask(20 + person, person=person) for person in order]
        await self.idle()
        self.expire()
        self.assertEqual(await first, Reply("unknown"))
        refused = await asyncio.gather(*waiting, return_exceptions=True)
        self.assertEqual([error.key for error in refused], ["automation_refused", "still_checking"])

    async def test_a_button_after_a_stop_goes_once_both_are_answered(self):
        player = await self.live()
        first = await self.held(10)
        stop = asyncio.create_task(player.command(STOP, person=True))
        await self.until(lambda: self.sent() == [10, "stop"])
        following = asyncio.create_task(player.command(NEXT, person=True))
        await self.idle()
        self.assertFalse(following.done())
        await self.engine.release()
        self.assertEqual(await asyncio.gather(first, stop), [Reply("accepted")] * 2)
        # Either it came after the reply to the stop, or it was refused; never before it.
        reply = await following
        self.assertIn(reply, (Reply("accepted"), Reply("error", "rate_limited")))
        self.assertEqual(self.sent(), [10, "stop", *(["next"] if reply.outcome == "accepted" else [])])

    async def test_nothing_that_waits_outlives_an_unknown_outcome(self):
        player = await self.live()
        first = await self.held(10)
        waiting = [self.ask(20), asyncio.create_task(player.command(PAUSE, person=True))]
        automation = asyncio.create_task(player.command(NEXT, person=False))
        await self.idle()
        self.expire()
        self.assertEqual(await first, Reply("unknown"))
        refused = await asyncio.gather(*waiting, automation, return_exceptions=True)
        self.assertEqual([error.key for error in refused], ["still_checking"] * 2 + ["automation_refused"])
        await self.until(lambda: not player._guard.needs_snapshot)
        self.assertTrue(player.unconfirmed)
        self.assertEqual(player.volume, 40)
        with self.assertRaises(Refused):
            await player.set_volume(30, person=False)
        self.time.advance(60)
        await self.idle()
        self.assertEqual(self.sent(), [10])

    async def test_two_blocks_can_wait_for_their_turn_at_once(self):
        """The value of an earlier block must end too, and not hang."""
        player = await self.live()
        await self.ask(10)
        old = self.ask(20)
        await self.idle()
        self.engine.answer(None)
        following = asyncio.create_task(player.command(NEXT, person=True))
        await self.until(lambda: len(self.engine.commands) == 2)
        self.expire()
        self.assertEqual(await following, Reply("unknown"))
        await self.until(lambda: not player._guard.needs_snapshot)
        new = self.ask(30)
        await self.idle()
        self.time.advance(1)
        with self.assertRaises(Refused):
            await old
        self.assertEqual(await new, Reply("accepted"))
        self.assertEqual(self.sent(), [10, "next", 30])

    async def test_a_lost_connection_drops_a_waiting_value(self):
        player = await self.live()
        first = await self.held(10)
        waiting = [self.ask(20), asyncio.create_task(player.command(PAUSE, person=True))]
        await self.idle()
        await self.engine.drop()
        self.assertEqual(await first, Reply("unknown"))
        self.assertEqual(await asyncio.gather(*waiting), [Reply("not_sent")] * 2)
        self.assertEqual(await self.ask(30), Reply("not_sent"))
        self.time.advance(2)
        await self.until(lambda: player.access is Access.LIVE)
        self.assertEqual(self.sent(), [10])
        self.assertEqual(player.volume, 40)

    async def test_steps_count_from_what_was_asked_for(self):
        player = await self.live()
        self.assertEqual(player.volume, 40)
        self.assertEqual(await self.ask(50), Reply("accepted"))
        self.assertEqual((player.volume, player.snapshot.volume), (50, 40))
        self.time.advance(runtime.VOLUME_SHOWN_SECONDS)
        self.assertEqual(player.volume, 40)
        self.engine.answer({"code": "forbidden"})
        self.assertEqual(await self.ask(60), Reply("error", "forbidden"))
        self.assertEqual(player.volume, 40)

    async def test_a_player_without_volume(self):
        player = await self.live(volume=None)
        self.assertIsNone(player.volume)
        self.assertEqual(await self.ask(50), Reply("not_sent"))
        self.assertEqual(self.sent(), [])

    async def test_an_unload_ends_what_waits_and_is_clean(self):
        await self.live()
        await self.ask(10)
        waiting = self.ask(20)
        await self.idle()
        self.assertTrue(await self.unload(self.entry))
        self.assertEqual(await waiting, Reply("not_sent"))
        self.assertEqual(self.time.timers, [])
        self.assertEqual(await self.flags(), (True, True))

    async def test_a_refused_value_of_a_cancelled_script_is_not_logged(self):
        player = await self.live()
        problems = []
        self.hass.loop.set_exception_handler(lambda _loop, context: problems.append(context["message"]))
        await self.held(10)
        script = self.ask(20, person=False)
        await self.idle()
        script.cancel()
        await asyncio.wait([script])
        self.expire()
        await self.until(lambda: player.unconfirmed and player._volume_run is None)
        await self.idle()
        gc.collect()
        self.assertEqual(problems, [])

    async def test_a_cancelled_script_leaves_the_others(self):
        await self.live()
        first = await self.held(10)
        script, person = self.ask(20, person=False), self.ask(20)
        await self.idle()
        script.cancel()
        await asyncio.wait([script])
        await self.engine.release()
        await first
        await self.idle()
        self.time.advance(1)
        self.assertEqual(await person, Reply("accepted"))
        self.assertEqual(self.sent(), [10, 20])


class PauseAfterPlayTest(RuntimeCase):
    """Somebody chose a book, and the doorbell rings before the player has answered."""

    PLAY = Command("play", id="T" * 21 + "A")

    async def held(self):
        player = await self.live()
        self.engine.answer(HOLD)
        play = asyncio.create_task(player.command(self.PLAY, person=True))
        await self.until(lambda: self.engine.commands)
        pause = asyncio.create_task(player.command(PAUSE, person=False))
        await self.idle()
        self.assertFalse(pause.done())
        return player, play, pause

    def sent(self):
        return [command["kind"] for command in self.engine.commands]

    async def test_a_pause_waits_and_is_sent(self):
        player, play, pause = await self.held()
        # Only a pause waits, and only one: anything else is refused as before.
        self.assertEqual(await player.command(NEXT, person=True), Reply("error", "rate_limited"))
        await self.engine.release()
        self.assertEqual(await asyncio.gather(play, pause), [Reply("accepted")] * 2)
        self.assertEqual(self.sent(), ["play", "pause"])

    async def test_a_waiting_volume_does_not_take_its_place(self):
        self.engine.volume = 40
        player = await self.live()
        self.engine.answer(HOLD)
        play = asyncio.create_task(player.command(self.PLAY, person=True))
        await self.until(lambda: self.engine.commands)
        volume = asyncio.create_task(player.set_volume(20, person=True))
        await self.idle()
        pause = asyncio.create_task(player.command(PAUSE, person=False))
        await self.idle()
        await self.engine.release()
        await self.idle()
        self.time.advance(1)
        self.assertEqual(await asyncio.gather(play, volume, pause), [Reply("accepted")] * 3)
        # The volume was asked for first, but the pause is more urgent.
        self.assertEqual(self.sent(), ["play", "pause", "volume"])

    async def test_it_is_sent_also_after_a_refused_play(self):
        """Then it still pauses what plays already."""
        _, play, pause = await self.held()
        await self.engine.release({"outcome": "rejected", "reason": "not_found"})
        self.assertEqual(await play, Reply("rejected", "not_found"))
        self.assertEqual(await pause, Reply("accepted"))

    async def test_a_stop_goes_first_and_drops_it(self):
        player, play, pause = await self.held()
        self.assertEqual(await player.command(STOP, person=True), Reply("accepted"))
        self.assertEqual(await play, Reply("error", "cancelled"))
        self.assertEqual(await pause, Reply("error", "cancelled"))
        self.assertEqual(self.sent(), ["play", "stop"])
        self.assertEqual(player._pauses, 0)

    async def test_a_refused_stop_does_not_take_the_pause_away(self):
        player, play, pause = await self.held()
        send = player._link.command

        async def refuse(command):
            return Reply("error", "rate_limited") if command.kind == "stop" else await send(command)

        with patch.object(player._link, "command", refuse):
            self.assertEqual(await player.command(STOP, person=True), Reply("error", "rate_limited"))
            await self.engine.release()
            self.assertEqual(await asyncio.gather(play, pause), [Reply("accepted")] * 2)
        self.assertEqual(self.sent(), ["play", "pause"])

    async def test_a_pause_waits_behind_any_command(self):
        """Somebody taps a button, and the doorbell rings."""
        self.engine.modes = {"repeat": "off", "shuffle": False, "applies": True}
        player = await self.live()
        for number, first in enumerate((NEXT, Command("previous"), Command("resume"), Command("repeat", mode="all"),
                                        Command("shuffle", on=True)), 1):
            with self.subTest(kind=first.kind):
                self.engine.answer(HOLD)
                button = asyncio.create_task(player.command(first, person=True))
                await self.until(lambda number=number: len(self.engine.commands) == 2 * number - 1)
                pause = asyncio.create_task(player.command(PAUSE, person=False))
                await self.idle()
                self.assertFalse(pause.done())
                await self.engine.release()
                self.assertEqual(await asyncio.gather(button, pause), [Reply("accepted")] * 2)
                self.assertEqual(self.sent()[-2:], [first.kind, "pause"])

    async def test_nothing_but_a_stop_goes_before_a_waiting_pause(self):
        """A caller that sends the next command as soon as it has its answer."""
        player = await self.live()
        self.engine.answer(HOLD)
        replies = []

        async def impatient():
            while len(replies) < 5:
                replies.append(await player.command(NEXT, person=False))

        caller = asyncio.create_task(impatient())
        await self.until(lambda: self.engine.commands)
        pause = asyncio.create_task(player.command(PAUSE, person=False))
        await self.idle()
        await self.engine.release()
        self.assertEqual(await pause, Reply("accepted"))
        await caller
        self.assertEqual(self.sent()[:2], ["next", "pause"])
        self.assertEqual(replies[:2], [Reply("accepted"), Reply("error", "rate_limited")])
        self.assertEqual(player._pauses, 0)

    async def test_a_pause_goes_before_a_button_that_waits_for_the_same_volume(self):
        self.engine.volume = 40
        player = await self.live()
        self.engine.answer(HOLD)
        volume = asyncio.create_task(player.set_volume(20, person=True))
        await self.until(lambda: self.engine.commands)
        button = asyncio.create_task(player.command(NEXT, person=True))
        await self.idle()
        pause = asyncio.create_task(player.command(PAUSE, person=False))
        await self.idle()
        await self.engine.release()
        self.assertEqual(await asyncio.gather(volume, button, pause), [
            Reply("accepted"), Reply("error", "rate_limited"), Reply("accepted")])
        self.assertEqual(self.sent(), ["volume", "pause"])

    async def test_a_pause_that_gave_up_holds_nobody_back(self):
        player, play, pause = await self.held()
        pause.cancel()
        await asyncio.wait([pause])
        await self.engine.release()
        self.assertEqual(await play, Reply("accepted"))
        self.assertEqual(await player.command(NEXT, person=True), Reply("accepted"))
        self.assertEqual(self.sent(), ["play", "next"])

    async def test_two_pauses_are_one(self):
        """Two automations, or a doorbell and a person."""
        player, play, pause = await self.held()
        second = asyncio.create_task(player.command(PAUSE, person=True))
        await self.idle()
        await self.engine.release()
        self.assertEqual(await asyncio.gather(play, pause, second), [Reply("accepted")] * 3)
        self.assertEqual(self.sent(), ["play", "pause"])
        # Not only while one waits: also behind a pause that is on its way.
        self.engine.answer(HOLD)
        pauses = [asyncio.create_task(player.command(PAUSE, person=False)) for _ in range(2)]
        await self.until(lambda: len(self.engine.commands) == 3)
        await self.idle()
        await self.engine.release({"outcome": "rejected", "reason": "not_active"})
        self.assertEqual(await asyncio.gather(*pauses), [Reply("rejected", "not_active")] * 2)
        self.assertEqual(self.sent(), ["play", "pause", "pause"])

    async def test_it_does_not_outlive_an_unknown_outcome(self):
        player, play, pause = await self.held()
        self.expire()
        self.assertEqual(await play, Reply("unknown"))
        with self.assertRaises(Refused) as refusal:
            await pause
        self.assertEqual(refusal.exception.key, "automation_refused")
        self.assertEqual(self.sent(), ["play"])
        self.assertEqual(player._pauses, 0)

    async def test_it_does_not_outlive_the_connection(self):
        player, play, pause = await self.held()
        await self.engine.drop()
        self.assertEqual(await asyncio.gather(play, pause), [Reply("unknown"), Reply("not_sent")])
        self.assertEqual(self.sent(), ["play"])
        self.assertEqual(player._pauses, 0)


class CopyTest(RuntimeCase):
    async def test_which_of_two_failures_came_last(self):
        self.engine.preparing_known = True
        player = await self.live()
        playing = self.engine.example("watchEvent", "A bad file was skipped")["snapshot"]
        broken = self.engine.example("watchEvent", "Playback failed; track and queue stay")["snapshot"]
        failed = {"id": "T" * 21 + "A", "title": "Synthetic book", "state": "failed", "percent": None,
                  "error": "source_unavailable"}

        async def shows(shown, copy):
            self.engine.preparing = copy
            await self.engine.publish(shown)
            await self.engine.settled()
            return player.copy_failed_last

        self.assertFalse(await shows(playing, None))
        self.assertTrue(await shows(playing, failed))
        self.assertFalse(await shows(broken, failed))  # then the player itself
        self.assertFalse(await shows(broken, None))
        self.assertFalse(await shows(broken, failed | {"state": "copying", "error": None}))
        self.assertTrue(await shows(broken, failed))  # somebody chose a book after that
        await self.engine.drop()
        self.time.advance(2)
        await self.until(lambda: player.access is Access.LIVE)
        self.assertFalse(player.copy_failed_last)  # nobody knows any more


class BrowseTest(RuntimeCase):
    async def test_all_pages_are_joined(self):
        player = await self.live()
        page, items = await player.browse_folder(None)
        pages = self.engine.folders[None]
        self.assertEqual(page.id, pages[0]["id"])
        self.assertEqual([item.id for item in items], [item["id"] for part in pages for item in part["items"]])

    async def test_runs_wait_for_each_other_and_only_five_fit(self):
        player = await self.live()
        runs = [asyncio.create_task(player.browse_folder(None)) for _ in range(5)]
        await asyncio.sleep(0)
        with self.assertRaises(Refused) as refusal:
            await player.browse_folder(None)
        self.assertEqual(refusal.exception.key, "browse_busy")
        results = await asyncio.gather(*runs)
        self.assertTrue(all(result == results[0] for result in results))
        await player.browse_folder(None)

    async def test_a_slow_folder_ends_before_twenty_seconds(self):
        player = await self.live()
        browse = player._link.browse

        async def slow(*arguments):
            self.time.now += 16
            return await browse(*arguments)

        with patch.object(player._link, "browse", slow), self.assertRaises(Refused) as refusal:
            await player.browse_folder(None)
        self.assertEqual(refusal.exception.key, "browse_slow")
        self.assertIs(player.access, Access.LIVE)

    async def test_errors_and_a_lost_connection(self):
        player = await self.live()
        with self.assertRaises(RequestFailed) as failure:
            await player.browse_folder("U" * 21 + "Q")
        self.assertEqual(failure.exception.code, "not_found")
        self.assertIs(player.access, Access.LIVE)
        await self.engine.drop()
        await self.until(lambda: player.access is Access.WAITING)
        with self.assertRaises(RequestFailed) as failure:
            await player.browse_folder(None)
        self.assertEqual(failure.exception.code, "lost")

    async def test_pages_that_do_not_fit_together_end_the_connection(self):
        item = Item("a", "track", "Synthetic")
        page = Page("folder", "Synthetic", (item,), "next", False)
        cases = {
            "another folder": [page, replace(page, id="other", items=(replace(item, id="b"),), next_cursor=None)],
            "an item twice": [page, replace(page, next_cursor=None)],
            "no end": [replace(page, items=(Item(str(n), "track", "Synthetic"),)) for n in range(17)],
        }
        for name, pages in cases.items():
            with self.subTest(name):
                player = await self.live()
                with (
                    patch.object(player._link, "browse", AsyncMock(side_effect=pages)) as browse,
                    self.assertRaises(RequestFailed) as failure,
                ):
                    await player.browse_folder(None)
                self.assertLessEqual(browse.await_count, 16)
                self.assertEqual(failure.exception.code, "lost")
                self.assertIs(player.access, Access.WAITING)
                await self.until(lambda: self.engine.connections == 0)
                await self.unload(self.entry)

    async def test_no_further_page_is_fetched_for_a_caller_who_left(self):
        player = await self.live()
        gate = asyncio.Event()
        page = Page("folder", None, (Item("a", "track", "Synthetic"),), "next", False)

        async def slow(*_):
            await gate.wait()
            return page

        with patch.object(player._link, "browse", AsyncMock(side_effect=slow)) as browse:
            gone = asyncio.create_task(player.browse_folder(None))
            await self.idle()
            gone.cancel()
            await self.idle()
            gate.set()
            await self.until(lambda: not player._browse_runs)
        self.assertEqual(browse.await_count, 1)
        self.assertIs(player.access, Access.LIVE)

    async def test_a_cancelled_caller_does_not_block_the_next_one(self):
        player = await self.live()
        gone = asyncio.create_task(player.browse_folder(None))
        await asyncio.sleep(0)
        gone.cancel()
        _, items = await player.browse_folder(None)
        self.assertTrue(items)
        self.assertTrue(gone.cancelled())


class PrivacyTest(RuntimeCase):
    async def test_an_unexpected_error_shows_only_its_type(self):
        async def broken(*_):
            raise ValueError("synthetic-sensitive-detail")

        self.entry = await self.add_entry()
        with patch.object(_player_link, "open_link", broken), self.assertLogs("custom_components.cassist") as logs:
            player = await self.set_up(self.entry)
            await self.until(lambda: player.access is Access.WAITING)
        self.assertNotIn("synthetic-sensitive-detail", "".join(logs.output))
        self.assertIn("ValueError", "".join(logs.output))

    async def test_an_entry_without_data_keeps_the_older_path(self):
        self.assertIs(client.ClientError, client.Unavailable.__mro__[1])
        entry = await self.add_entry()
        object.__setattr__(entry, "data", {})
        with patch.object(runtime, "async_setup_player") as new, self.assertLogs(level="ERROR"):
            await self.set_up(entry)
        new.assert_not_called()
        self.assertIs(entry.state, ConfigEntryState.SETUP_ERROR)
        self.assertEqual(entry.domain, DOMAIN)


if __name__ == "__main__":
    unittest.main()
