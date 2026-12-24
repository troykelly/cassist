"""What came last counts: a Stop, a pause, each press, and a new connection."""

import asyncio
from unittest.mock import patch

from custom_components.cassist import _router_runtime
from custom_components.cassist._router import Change, Lists
from custom_components.cassist._router_wire import Done, Part, Refusal
from custom_components.cassist.runtime import Access
from custom_components.cassist.tests.fake_engine import HOLD
from custom_components.cassist.tests.fake_router import LISTS
from custom_components.cassist.tests.router_fixture import KITCHEN, PAUSE, RouterCase


class RouterOrderTest(RouterCase):
    async def back(self):
        """The connection ends, and the first new attempt works."""
        await self.engine.drop()
        await self.until(lambda: self.player.access is Access.WAITING)
        self.time.advance(3)
        await self.until(lambda: self.player.access is Access.LIVE)

    async def again(self):
        """Leave this entry, so that the next case begins with a clean engine."""
        await self.unload(self.entry)
        self.engine.requests.clear()
        self.engine.done.clear()
        self.engine._first.clear()

    async def test_a_play_that_was_lost_never_starts_after_a_later_stop_or_pause(self):
        """It never arrived, and its repetition is refused for now. Then somebody wants it quiet."""
        for silence in ("stop", "pause"):
            with self.subTest(silence=silence):
                player = await self.live()
                act = self.engine._act

                async def lost_on_the_way(_connection, _number, operation, body):
                    self.engine.requests.append((operation, body))

                self.engine._act = lost_on_the_way
                play = asyncio.create_task(player.do(player.router.play(KITCHEN, {"id": "x"})))
                await self.engine.until(lambda: self.engine.requests)
                self.engine._act = act
                self.engine.answer("unavailable")
                await self.back()
                await self.engine.until(lambda: len(self.engine.requests) == 2)
                self.engine._first.clear()  # a refusal from before the work is not kept
                self.assertEqual(await player.do(getattr(player.router, silence)(KITCHEN)), Done(True))
                self.assertEqual(await play, Refusal("not_received"))
                self.assertEqual([body.get("action", "play") for body in self.engine.done], [silence])
                self.assertTrue(self.engine.requests[-1][1]["ask"])
                await self.again()

    async def test_a_play_that_still_waits_is_dropped_by_a_later_stop_or_pause(self):
        """Nothing is lost here: three answers are open, and a stop has a place of its own."""
        for silence, room in (("stop", KITCHEN), ("pause", KITCHEN), ("stop", "out-bath")):
            with self.subTest(silence=silence, room=room):
                player = await self.live()
                self.engine.answer(HOLD, HOLD, HOLD)
                held = [
                    asyncio.create_task(player.do([Change("transport", {"input": f"in-{n}", "action": "next"})]))
                    for n in range(3)]
                await self.engine.until(lambda: len(self.engine.requests) == 3)
                play = asyncio.create_task(player.do(player.router.play(KITCHEN, {"id": "x"})))
                await self.idle()
                quiet = asyncio.create_task(player.do(getattr(player.router, silence)(room)))
                await self.idle()
                for _ in held:
                    await self.engine.release()
                await asyncio.gather(*held)
                here = room == KITCHEN
                self.assertEqual(await quiet, Done(True))
                found = await play
                self.assertEqual(getattr(found, "code", None), "cancelled" if here else None)
                self.assertEqual("apply" in [operation for operation, _ in self.engine.requests], not here)
                await self.again()

    async def test_the_volume_that_was_asked_for_last_is_set_last(self):
        """A group and one of its rooms. Nobody may be loud after somebody made it quiet."""
        group = next(iter(self.engine.lists["groups"].values()))
        self.assertIn(KITCHEN, group["outputs"])
        player = await self.live()
        self.engine.answer("unavailable")
        loud = asyncio.create_task(player.set_volume(group["id"], 90))
        await self.engine.until(lambda: self.engine.requests)
        self.engine._first.clear()
        quiet = asyncio.create_task(player.set_volume(KITCHEN, 10))
        self.assertEqual((await loud, await quiet), (Refusal("not_received"), Done(True)))
        self.assertEqual([(body["id"], body["percent"]) for body in self.engine.done], [(KITCHEN, 10)])

        # While the group waits for its turn, a room is asked for, and then the group once more.
        self.engine.done.clear()
        wishes = ((group["id"], 50), (group["id"], 60), (KITCHEN, 20), (group["id"], 30), ("out-elsewhere", 5))
        asked = [asyncio.create_task(player.set_volume(*wish)) for wish in wishes]
        for _ in range(12):
            await self.idle()
            self.time.advance(_router_runtime.VOLUME_SECONDS)
        await asyncio.gather(*asked)
        done = [(body["id"], body["percent"]) for body in self.engine.done]
        self.assertEqual([one for one in done if one[0] != "out-elsewhere"][-2:], [(KITCHEN, 20), (group["id"], 30)])
        self.assertEqual(player._open_levels, [])

    async def test_an_older_wish_for_silence_is_not_given_up_for_another_one(self):
        """An automation pauses two rooms at once, and each pause is refused for now."""
        player = await self.live()
        self.engine.answer("unavailable", "unavailable")
        both = [asyncio.create_task(player.do(player.router.pause(room))) for room in (KITCHEN, "out-bath")]
        await self.engine.until(lambda: len(self.engine.requests) == 2)
        self.engine._first.clear()
        self.assertEqual(await asyncio.gather(*both), [Done(True)] * 2)
        self.assertEqual({body["output"] for body in self.engine.done}, {KITCHEN, "out-bath"})
        await self.again()

        # "Nothing" was chosen and still waits. A pause does not take its place.
        player = await self.live()
        self.engine.answer(HOLD, HOLD, HOLD)
        held = [
            asyncio.create_task(player.do([Change("transport", {"input": f"in-{n}", "action": "next"})])) for n in range(3)]
        await self.engine.until(lambda: len(self.engine.requests) == 3)
        nothing = asyncio.create_task(player.do(player.router.choose(KITCHEN, None)))
        await self.idle()
        pause = asyncio.create_task(player.do(player.router.pause(KITCHEN)))
        await self.idle()
        for _ in held:
            await self.engine.release()
        await asyncio.gather(*held)
        self.assertEqual((getattr(await nothing, "changed", None), await pause), (True, Done(True)))

    async def test_a_play_after_a_lost_pause_makes_that_pause_ask_only(self):
        player = await self.live()
        self.engine.answer("unavailable")
        pause = asyncio.create_task(player.do(player.router.pause(KITCHEN)))
        await self.engine.until(lambda: self.engine.requests)
        self.engine._first.clear()
        self.assertTrue((await player.do(player.router.play(KITCHEN, {"id": "x"}))).changed)
        self.assertEqual(await pause, Refusal("not_received"))
        self.assertEqual(len(self.engine.done), 1)

    async def test_not_available_and_too_late_mean_that_nobody_knows(self):
        """It may have been done after all, so the engine is asked, and nobody hears "not done"."""
        for code in ("unavailable", "deadline_exceeded"):
            with self.subTest(code=code):
                player = await self.live()
                self.engine.answer(code)
                doing = asyncio.create_task(player.do(PAUSE))
                await self.engine.until(lambda: self.engine.requests)
                self.engine._first.clear()  # the engine keeps no refusal from before the work
                self.assertEqual(await doing, Done(True))
                self.assertEqual(len({body["requestId"] for _, body in self.engine.requests}), 1)
                self.assertEqual(len(self.engine.done), 1)
                await self.again()

    async def test_joined_rooms_share_one_next_and_each_press_counts(self):
        player = await self.live()

        def press(key, room, input="in-1"):
            return asyncio.create_task(player.do_once(
                (key, input), room, [Change("transport", {"input": input, "action": "next"})]))

        def sent():
            found = sorted(body["input"] for _, body in self.engine.requests)
            self.engine.requests.clear()
            return found

        inputs = {"a": "in-1", "b": "in-1", "c": "in-7"}
        for order in ("abc", "acb", "cab"):  # Core's order of the rooms varies
            await asyncio.gather(*(press(order, room, inputs[room]) for room in order))
            self.assertEqual(sent(), ["in-1", "in-7"])
        for _ in range(3):  # one script, three times in a row
            await asyncio.gather(press("script", "a"), press("script", "b"))
        self.assertEqual(sent(), ["in-1"] * 3)
        await asyncio.gather(press("quick", "a"), press("quick", "a"))
        self.assertEqual(sent(), ["in-1"] * 2)
        self.engine.answer("rate_limited")
        self.assertEqual((await press("again", "a")).code, "rate_limited")
        self.assertEqual(await press("again", "a"), Done(True))
        self.assertEqual(player._shared, {})

    async def test_a_lost_connection_forgets_the_volume_that_was_asked_for(self):
        player = await self.live()
        shown = player.volume(KITCHEN)
        await player.set_volume(KITCHEN, 50)
        self.assertEqual(player.volume(KITCHEN), 50)
        await self.engine.drop()
        await self.until(lambda: player.access is Access.WAITING)
        self.assertEqual(player.volume(KITCHEN), shown)

    async def test_lists_that_stop_half_way_do_not_hold_the_connection(self):
        self.engine.part = 1
        send = self.engine._send_part

        async def never(_connection):
            pass

        self.engine._send_part = never
        self.entry = await self.add_entry()
        with patch.object(_router_runtime, "PART_SECONDS", 0.05):
            self.player = await self.set_up(self.entry)
            await self.until(lambda: self.player.access is Access.WAITING)
        self.engine._send_part = send
        self.time.advance(3)
        await self.until(lambda: self.player.access is Access.LIVE)

    async def test_after_a_second_gap_the_next_watch_waits_five_seconds(self):
        player = await self.live()
        await self.engine.end_watch("resync_required")
        await self.until(lambda: self.engine.watching and not player._trying)
        await self.engine.end_watch("resync_required")
        await self.until(lambda: player.access is Access.WAITING)
        self.assertGreaterEqual(min(self.waits()), _router_runtime.AGAIN_SECONDS)

    async def gap(self, *, answers=True):
        """A message is missing, and the answer with all of the state takes a while."""
        player, seen = self.player, []
        player.subscribe_room(KITCHEN, lambda: seen.append((player.access, player.checking, player.router.lists.outputs[KITCHEN].volume)))
        go_on, respond = asyncio.Event(), self.engine._respond

        async def slow(*arguments):
            if answers:
                await go_on.wait()
                await respond(*arguments)

        self.engine._respond = slow
        self.engine.set(outputs=[self.engine.lists["outputs"][KITCHEN] | {"volume": 7}])  # nobody told us
        await self.engine.end_watch("resync_required")
        await self.until(lambda: player._trying and "checking" in player._timers)
        await self.idle()
        self.engine._respond = respond
        return seen, go_on

    async def test_after_a_gap_nothing_jumps_and_after_a_second_it_says_that_it_checks(self):
        player = await self.live()
        for waits in (False, True):
            with self.subTest(waits=waits):
                before = player.router.lists.outputs[KITCHEN].volume
                seen, go_on = await self.gap()
                self.assertEqual((player.access, player.router.lists.outputs[KITCHEN].volume, seen), (Access.LIVE, before, []))
                self.assertIsNotNone(player._live_link())  # buttons still work
                if waits:
                    self.time.advance(_router_runtime.SAY_SECONDS)
                    self.assertEqual(seen, [(Access.LIVE, True, before)])
                go_on.set()
                await self.until(lambda: not player._trying)
                self.assertEqual(seen[-1], (Access.LIVE, False, 7))
                self.assertEqual((player.checking, "checking" in player._timers, self.links), (False, False, 1))
                self.engine.set(outputs=[self.engine.lists["outputs"][KITCHEN] | {"volume": 40}])
                self.time.advance(_router_runtime.AGAIN_SECONDS)  # and then again at once

    async def test_after_a_gap_without_an_answer_the_rooms_are_not_connected(self):
        player = await self.live()
        with patch.object(_router_runtime, "CHECK_SECONDS", 0.05):
            seen, _ = await self.gap(answers=False)
            await self.until(lambda: player.access is Access.WAITING)
        self.assertEqual({access for access, *_ in seen}, {Access.WAITING})
        self.assertEqual((player.checking, "checking" in player._timers), (False, False))
        self.time.advance(3)
        await self.until(lambda: player.access is Access.LIVE)
        self.assertEqual(player.router.lists.outputs[KITCHEN].volume, 7)

    async def test_all_parts_of_the_new_state_have_five_seconds_together(self):
        """The engine answers at once, but the rest comes slowly. Each part alone would be in time."""
        player = await self.live()
        self.engine.part = 1
        # Only what changed meanwhile comes again, so several things must have changed.
        self.engine.set(outputs=[one | {"volume": 7} for one in self.engine.lists["outputs"].values()])
        send, parts = self.engine._send_part, []

        async def slowly(connection):
            await asyncio.sleep(0.04)
            parts.append(1)
            await self.engine.send_raw({
                "type": "watchEvent", "sequence": len(parts), "from": connection.place, "at": connection.place, "more": True})
            connection.sequence = len(parts)
            if len(parts) < 40:
                self.hass.async_create_task(slowly(connection))

        self.engine._send_part = slowly
        with patch.object(_router_runtime, "CHECK_SECONDS", 0.2), patch.object(_router_runtime, "PART_SECONDS", 1):
            await self.engine.end_watch("resync_required")
            await self.until(lambda: player.access is Access.WAITING)
        self.assertLess(len(parts), 12)
        parts.extend([1] * 40)
        self.engine._send_part = send
        self.engine.faults.clear()

    async def test_what_an_older_connection_still_says_is_ignored(self):
        player = await self.live()
        events = player._events
        await self.back()
        version = player.router.version
        gone = dict.fromkeys(LISTS, ()) | {"outputs": (KITCHEN,)}
        events.part(Part(Lists(), gone, False))
        self.assertEqual((player.router.version, KITCHEN in player.router.lists.outputs), (version, True))
