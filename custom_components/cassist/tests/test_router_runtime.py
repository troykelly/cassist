"""All rooms of an engine on a real Core, against the fake router."""

import asyncio
from dataclasses import replace
from unittest.mock import AsyncMock, patch

from custom_components.cassist import _router_link, _router_runtime, issues, runtime
from custom_components.cassist._player_types import Item, Page, RequestFailed
from custom_components.cassist._router_wire import Done, Refusal
from custom_components.cassist.tests.fake_engine import HOLD
from custom_components.cassist.tests.fake_router import (
    EXAMPLES,
    LOSE,
)
from custom_components.cassist.tests.router_fixture import KITCHEN, PAUSE, RouterCase

Access = runtime.Access


class RouterRuntimeTest(RouterCase):
    def later(self, seconds):
        now = _router_link._clock()
        patcher = patch.object(_router_link, "_clock", lambda: now + seconds)
        patcher.start()
        self.addCleanup(patcher.stop)

    async def back(self):
        """The connection ends, and the first new attempt works."""
        await self.engine.drop()
        await self.until(lambda: self.player.access is Access.WAITING)
        self.time.advance(3)
        await self.until(lambda: self.player.access is Access.LIVE)

    async def test_live_only_when_all_lists_are_complete(self):
        self.engine.part = 1
        seen = []
        with patch.object(_router_runtime.RouterRuntime, "_live", autospec=True,
                          side_effect=lambda one, state: seen.append(dict(one.router.lists.outputs))) as live:
            self.entry = await self.add_entry()
            self.player = await self.set_up(self.entry)
            await self.until(lambda: live.called)
        self.assertEqual(list(seen[0]), list(self.engine.lists["outputs"]))

    async def test_news_reaches_the_rooms(self):
        player = await self.live()
        told = []
        player.subscribe(lambda: told.append(player.router.room(KITCHEN).place.volume))
        await self.engine.show(outputs=[self.engine.lists["outputs"][KITCHEN] | {"volume": 7}])
        await self.engine.settled()
        self.assertEqual(told, [7])

    async def test_a_new_watch_once_a_minute_keeps_the_rooms(self):
        player = await self.live()
        states = set()
        player.subscribe(lambda: states.add((player.access, len(player.router.lists.outputs))))
        rooms = len(player.router.lists.outputs)
        self.engine.part = 1  # so that the new lists are incomplete for a while
        await self.engine.end_watch("resync_required")
        await self.until(lambda: self.engine.watching)
        await self.engine.settled()
        await self.until(lambda: not player._trying)
        self.assertLessEqual(states, {(Access.LIVE, rooms)})
        self.assertEqual((player.access, self.links), (Access.LIVE, 1))
        await self.engine.end_watch("resync_required")
        await self.until(lambda: player.access is Access.WAITING)

    async def test_an_action_and_a_refusal(self):
        player = await self.live()
        self.assertEqual(await player.do(PAUSE), Done(True))
        self.engine.answer("output_busy")
        self.assertEqual(await player.do(PAUSE), Refusal("output_busy"))
        self.assertEqual(await player.do([]), Done(False))
        self.assertEqual(len(self.engine.done), 1)

    async def test_a_lost_answer_is_found_after_the_connection_is_back(self):
        player = await self.live()
        self.engine.answer(LOSE)
        doing = asyncio.create_task(player.do(PAUSE))
        await self.engine.until(lambda: self.engine.requests)
        await self.back()
        self.assertEqual(await doing, Done(True))
        self.assertEqual((len(self.engine.done), player.unsure), (1, False))

    async def test_when_it_takes_too_long_it_says_so_and_asks_later(self):
        player = await self.live()
        self.engine.answer(LOSE)
        with patch.object(_router_runtime, "REPEAT_SECONDS", 0.05):
            doing = asyncio.create_task(player.do(PAUSE))
            await self.engine.until(lambda: self.engine.requests)
            await self.engine.drop()
            self.assertEqual((await doing).code, "outcome_unknown")
        self.assertTrue(player.unsure)
        self.later(60)
        self.time.advance(3)
        await self.until(lambda: not player.unsure)
        self.assertEqual([body.get("ask") for _, body in self.engine.requests], [None, True])
        self.assertEqual(len(self.engine.done), 1)

    async def test_nothing_is_sent_without_a_connection(self):
        player = await self.live()
        await self.engine.drop()
        await self.until(lambda: player.access is Access.WAITING)
        self.assertEqual(await player.do(PAUSE), Refusal("not_sent"))
        self.assertEqual(await player.set_volume(KITCHEN, 5), Refusal("not_sent"))
        self.assertEqual(self.engine.requests, [])

    async def test_a_slider_sends_few_values_and_the_last(self):
        player = await self.live()
        sending = [asyncio.create_task(player.set_volume(KITCHEN, percent)) for percent in range(20, 40)]
        other = asyncio.create_task(player.set_volume("out-living", 11))
        await self.idle()
        self.assertEqual(player.volume(KITCHEN), 39)
        self.time.advance(1)
        self.assertEqual(await asyncio.gather(*sending, other), [Done(True)] * 21)
        values = [(body["id"], body["percent"]) for _, body in self.engine.requests]
        self.assertEqual([value for value in values if value[0] == KITCHEN][-1], (KITCHEN, 39))
        self.assertLessEqual(len(values), 3)
        self.time.advance(3)
        self.assertEqual(player.volume(KITCHEN), self.engine.lists["outputs"][KITCHEN]["volume"])

    async def test_browse(self):
        player = await self.live()
        body = next(case["body"] for case in EXAMPLES["browse"]["answer"]["valid"])
        last = body | {"items": [body["items"][0] | {"id": "another"}, body["items"][0]], "nextCursor": None}
        self.engine.pages = {(None, None): body | {"nextCursor": "next"}, (body["id"], "next"): last}
        page, items = await player.browse_folder(None)
        self.assertEqual((page.id, page.truncated), (body["id"], body["truncated"]))
        self.assertEqual([item.id for item in items], [*(item["id"] for item in body["items"]), "another"])
        with self.assertRaises(RequestFailed) as failure:
            await player.browse_folder("elsewhere")
        self.assertEqual(failure.exception.code, "not_found")

    def ask(self, percent, id=KITCHEN):
        return asyncio.create_task(self.player.set_volume(id, percent))

    def volumes(self):
        return [body["percent"] for operation, body in self.engine.requests if operation == "output"]

    async def test_a_slow_drag_sends_one_at_a_time_and_ends_with_the_last(self):
        await self.live()
        self.engine.answer(HOLD)
        first = self.ask(10)
        await self.until(lambda: self.engine.requests)
        later = [self.ask(percent) for percent in (20, 30, 50)]
        await self.idle()
        self.assertEqual(self.volumes(), [10])
        await self.engine.release()
        self.assertEqual(await first, Done(True))
        await self.idle()
        self.assertEqual(self.volumes(), [10])  # not before its turn
        self.time.advance(_router_runtime.VOLUME_SECONDS)
        self.assertEqual(await asyncio.gather(*later), [Done(True)] * 3)
        self.assertEqual(self.volumes(), [10, 50])

    async def test_a_wheel_sends_few_messages(self):
        await self.live()
        asked = []
        for step in range(100):  # two seconds
            asked.append(self.ask(step % 90))
            await self.idle()
            self.time.advance(0.02)
        self.time.advance(1)
        self.assertEqual(await asyncio.gather(*asked), [Done(True)] * 100)
        self.assertLessEqual(len(self.volumes()), 10)
        self.assertEqual(self.volumes()[-1], 9)

    async def test_steps_count_from_what_was_asked_for_and_a_refusal_ends_that(self):
        player = await self.live()
        shown = player.volume(KITCHEN)
        await self.ask(50)
        self.assertEqual(player.volume(KITCHEN), 50)
        self.time.advance(_router_runtime.VOLUME_SHOWN_SECONDS)
        self.assertEqual(player.volume(KITCHEN), shown)
        self.engine.answer("output_unavailable")
        self.assertEqual((await self.ask(60)).code, "output_unavailable")
        self.assertEqual(player.volume(KITCHEN), shown)

    async def test_a_waiting_volume_is_not_sent_after_the_connection_was_lost(self):
        player = await self.live()
        await self.ask(10)
        waiting = self.ask(20)
        await self.idle()
        await self.engine.drop()
        await self.until(lambda: player.access is Access.WAITING)
        self.time.advance(1)
        self.assertEqual(await waiting, Refusal("not_sent"))
        self.time.advance(2)
        await self.until(lambda: player.access is Access.LIVE)
        self.assertEqual(self.volumes(), [10])

    async def test_a_cancelled_script_leaves_the_volume_of_the_others(self):
        await self.live()
        self.engine.answer(HOLD)
        first = self.ask(10)
        await self.until(lambda: self.engine.requests)
        script, person = self.ask(20), self.ask(20)
        await self.idle()
        script.cancel()
        await asyncio.wait([script])
        await self.engine.release()
        await first
        await self.idle()
        self.time.advance(1)
        self.assertEqual(await person, Done(True))
        self.assertEqual(self.volumes(), [10, 20])

    async def test_an_unload_ends_a_waiting_volume(self):
        await self.live()
        await self.ask(10)
        waiting = self.ask(20)
        await self.idle()
        self.assertTrue(await self.unload(self.entry))
        self.assertIn((await waiting).code, ("not_sent", "outcome_unknown"))
        self.assertEqual((self.time.timers, self.volumes()), ([], [10]))

    async def folder(self, **changes):
        body = next(case["body"] for case in EXAMPLES["browse"]["answer"]["valid"])
        self.engine.pages[None, None] = body | {"nextCursor": None} | changes
        return await self.live()

    async def test_a_page_that_is_refused_for_now_is_asked_for_once_more(self):
        player = await self.folder()
        respond, refusals = self.engine._respond, []

        async def busy(connection, number, reply):
            if "items" in reply and len(refusals) < self.times:
                refusals.append(number)
                reply = self.engine._error("rate_limited")
            await respond(connection, number, reply)

        for self.times, works in ((1, True), (2, False)):
            with self.subTest(times=self.times), patch.object(self.engine, "_respond", busy):
                refusals.clear()
                reading = asyncio.create_task(player.browse_folder(None))
                await self.until(lambda: "browse" in player._timers)
                self.assertFalse(reading.done())
                self.time.advance(1)
                if works:
                    self.assertTrue((await reading)[1])
                else:
                    with self.assertRaises(RequestFailed) as failure:
                        await reading
                    self.assertEqual(failure.exception.code, "rate_limited")

    async def test_a_slow_folder_ends_and_the_connection_stays(self):
        player = await self.folder()
        browse = player._link.browse

        async def slow(*arguments):
            self.time.now += _router_runtime.BROWSE_SECONDS
            return replace(await browse(*arguments), next_cursor="more")

        with patch.object(player._link, "browse", slow), self.assertRaises(RequestFailed) as failure:
            await player.browse_folder(None)
        self.assertEqual((failure.exception.code, player.access), ("deadline_exceeded", Access.LIVE))

    async def test_browsing_without_a_connection_and_what_is_not_there(self):
        player = await self.folder()
        with self.assertRaises(RequestFailed) as failure:
            await player.browse_folder("unknown")
        self.assertEqual((failure.exception.code, player.access), ("not_found", Access.LIVE))
        await self.engine.drop()
        await self.until(lambda: player.access is Access.WAITING)
        with self.assertRaises(RequestFailed) as failure:
            await player.browse_folder(None)
        self.assertEqual(failure.exception.code, "lost")

    async def test_pages_that_do_not_fit_together(self):
        """Another folder is a fault. An entry that moved is shown once, and a list without an end is cut."""
        player = await self.folder()
        item = Item("a", "track", "Synthetic")
        page = Page("folder", "Synthetic", (item,), "next", False)
        for pages, count, cut in (
            ([page, replace(page, next_cursor=None)], 1, False),
            ([replace(page, items=(replace(item, id=str(n)),)) for n in range(_router_runtime.BROWSE_PAGES)],
             _router_runtime.BROWSE_PAGES, True),
        ):
            with patch.object(player._link, "browse", AsyncMock(side_effect=pages)) as browse:
                shown, items = await player.browse_folder(None)
            self.assertEqual((len(items), shown.truncated, browse.await_count), (count, cut, len(pages)))
        other = self.engine.pages[None, None]
        self.engine.pages[None, None] = other | {"nextCursor": "next"}
        self.engine.pages[other["id"], "next"] = other | {"id": "another"}
        with self.assertRaises(RequestFailed):
            await player.browse_folder(None)
        await self.until(lambda: player.access is not Access.LIVE)

    async def test_many_who_browse_leave_room_for_the_buttons(self):
        player = await self.folder()
        gate, message, asked = asyncio.Event(), self.engine._message, []

        async def slow(connection, value):
            if value.get("op") == "router.browse":
                asked.append(value["id"])
                self.hass.async_create_task(self.answer_later(gate, message, connection, value))
            else:
                await message(connection, value)

        with patch.object(self.engine, "_message", slow):
            reading = [asyncio.create_task(player.browse_folder(None)) for _ in range(5)]
            await self.until(lambda: asked)
            with self.assertRaises(RequestFailed):
                await player.browse_folder(None)
            self.assertEqual(await player.do(PAUSE), Done(True))
            self.assertEqual(len(asked), 1)
            reading[0].cancel()  # its caller has gone
            gate.set()
            found = await asyncio.gather(*reading, return_exceptions=True)
        self.assertIsInstance(found[0], asyncio.CancelledError)
        self.assertEqual(len([one for one in found[1:] if one == found[1]]), 4)
        await player.browse_folder(None)

    @staticmethod
    async def answer_later(gate, message, connection, value):
        await gate.wait()
        await message(connection, value)

    async def test_an_engine_that_is_no_router_needs_an_update_and_keeps_the_pairing(self):
        player = await self.live()
        await self.engine.drop()
        self.engine.is_router = False
        await self.until(lambda: player.access is Access.WAITING)
        self.time.advance(3)
        await self.until(lambda: player.access is Access.UPDATE_NEEDED)
        self.assertIn(issues.UPDATE_NEEDED, self.issues())
        self.assertIsNotNone(await self.pairings.pairing(self.entry.data["pairing"]))
        self.engine.is_router = True
        await self.engine.until(lambda: not self.engine.connections)
        self.time.advance(1400)
        await self.until(lambda: player.access is Access.LIVE)

    async def test_an_unload_ends_everything(self):
        player = await self.live()
        self.engine.answer(LOSE)
        doing = asyncio.create_task(player.do(PAUSE))
        await self.engine.until(lambda: self.engine.requests)
        self.assertTrue(await self.unload(self.entry))
        self.assertEqual((await doing).code, "outcome_unknown")
        await self.engine.until(lambda: not self.engine.connections)
        self.assertEqual((player._tasks, self.time.timers), (set(), []))
