"""The connection to a router, against the fake one; no Home Assistant and no real engine."""

import asyncio
import json
import unittest
from dataclasses import replace
from unittest.mock import patch

from custom_components.cassist import _router_link
from custom_components.cassist._player_types import NotNegotiated
from custom_components.cassist._router import Change, Router
from custom_components.cassist._router_link import Action, open_router
from custom_components.cassist._router_reader import Reader
from custom_components.cassist._router_wire import Done, Refusal
from custom_components.cassist.tests.fake_engine import HOLD, FakeEngine
from custom_components.cassist.tests.fake_router import DOC as OPERATIONS
from custom_components.cassist.tests.fake_router import (
    EXAMPLES,
    LISTS,
    LOSE,
    FakeRouter,
    example,
    fits,
)

LOST = Refusal("lost")


def press(action, input="in-player-1"):
    return Change("transport", {"input": input, "action": action})


class Seen:
    """What the link told."""

    def __init__(self):
        self.parts, self.ended, self.losses = [], [], 0
        self.changed = asyncio.Event()

    def watch_ended(self, code):
        self.ended.append(code)
        self.changed.set()

    def lost(self):
        self.losses += 1
        self.changed.set()

    async def until(self, condition):
        async with asyncio.timeout(2):
            while not condition():
                self.changed.clear()
                await self.changed.wait()

    def part(self, part):
        self.parts.append(part)
        self.changed.set()

    async def until_quiet(self, condition):
        """For what no callback tells."""
        async with asyncio.timeout(2):
            while not condition():
                await asyncio.sleep(0.01)


class RouterLinkTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.enterContext(patch.object(_router_link, "CONFIRM_SECONDS", 0))
        self.engine = await self.enterAsyncContext(FakeRouter())
        body = example("A player, a studio line, a bus, a group")
        self.engine.set(**{name: body[name] for name in LISTS})
        self.credentials = self.engine.credentials()
        self.events = Seen()

    async def link(self):
        link = await open_router(self.credentials, self.events)
        self.addAsyncCleanup(link.close)
        return link

    async def test_the_fake_checks_as_the_shared_examples_do(self):
        for operation, sides in EXAMPLES.items():
            if operation == "sequences":
                continue
            part = OPERATIONS["messages"] if operation == "messages" else OPERATIONS["operations"].get(operation, {})
            for kind in ("valid", "invalid"):
                for case in sides.get("request", {}).get(kind, ()):
                    if case.get("rule", "schema") == "schema":
                        with self.subTest(operation, note=case["note"]):
                            self.assertEqual(fits(part["request"], case["body"]), kind == "valid")

    async def test_the_lists_come_in_parts_and_then_as_news(self):
        self.engine.part = 1
        router = Router()
        link = await self.link()
        router.begin()
        first = await link.watch(Reader())
        self.assertTrue(first.more)
        self.assertFalse(router.take(first.changed, first.removed, more=first.more))
        await self.engine.settled()
        for part in self.events.parts:
            router.take(part.changed, part.removed, more=part.more)
        self.assertFalse(part.more)
        for name in LISTS:
            self.assertEqual(list(getattr(router.lists, name)), list(self.engine.lists[name]))
        self.events.parts.clear()
        output = next(iter(self.engine.lists["outputs"].values()))
        await self.engine.show(outputs=[output | {"volume": 7, "a_new_field": 1}])
        await self.engine.hide(routes=[next(iter(self.engine.lists["routes"]))])
        await self.engine.settled()
        volume, gone = self.events.parts
        self.assertEqual(volume.changed.outputs[output["id"]].volume, 7)
        self.assertEqual(len(gone.removed["routes"]), 1)

    async def lost(self, action="next", *, arrives=True):
        """An action whose answer is lost, and a new connection."""
        link = await self.link()
        wish = Action.of([press(action)], link)
        if arrives:
            self.engine.answer(LOSE)
            waiting = asyncio.create_task(link.send(wish))
            await self.engine.until(lambda: self.engine.requests)
            await self.engine.drop()
            self.assertEqual(await waiting, LOST)
        else:
            await self.engine.drop()
        self.engine.requests.clear()
        return wish, await self.link()

    def later(self, seconds):
        """The computer may have slept, so this clock is not that of the event loop."""
        now = _router_link._clock()
        patcher = patch.object(_router_link, "_clock", lambda: now + seconds)
        patcher.start()
        self.addCleanup(patcher.stop)

    async def test_soon_it_is_sent_again_and_done_once(self):
        wish, link = await self.lost()
        self.assertEqual(await link.settle(wish), Done(True))
        self.assertEqual(self.engine.requests, [("transport", self.engine.done[0])])
        self.assertEqual(len(self.engine.done), 1)

    async def test_soon_it_is_done_if_it_never_arrived(self):
        wish, link = await self.lost(arrives=False)
        self.assertEqual(await link.settle(wish), Done(True))
        self.assertEqual(len(self.engine.done), 1)

    async def test_later_it_only_asks(self):
        for arrives, answer, done in ((True, Done(True), 1), (False, Refusal("not_received"), 0)):
            with self.subTest(arrives=arrives):
                self.engine.done.clear()
                wish, link = await self.lost(arrives=arrives)
                self.later(11)
                self.assertEqual(await link.settle(wish), answer)
                self.assertEqual([body.get("ask") for _, body in self.engine.requests], [True])
                self.assertEqual(len(self.engine.done), done)
                await link.close()

    async def test_the_repetition_does_not_reach_the_engine_late(self):
        """It waits for a place no longer than the ten seconds."""
        wish, link = await self.lost(arrives=False)
        self.engine.answer(HOLD, HOLD, HOLD)
        held = [asyncio.create_task(link.send(Action.of([press("pause", f"in-{n}")], link))) for n in range(3)]
        await self.engine.until(lambda: len(self.engine.requests) == 3)
        self.later(9.9)
        self.assertEqual(await link.settle(wish), LOST)
        for _ in held:
            await self.engine.release()
        await asyncio.gather(*held)
        self.assertEqual(len(self.engine.requests), 3)

    async def test_when_nobody_can_know_nothing_is_sent(self):
        wish, link = await self.lost()
        other = replace(wish, way=self.engine.credentials())
        self.assertEqual((await link.settle(other)).code, "outcome_unknown")
        self.later(9 * 60)  # soon the engine will have forgotten it
        self.assertEqual((await link.settle(wish)).code, "outcome_unknown")
        self.assertEqual(self.engine.requests, [])

    async def test_a_restarted_engine_does_nothing_twice(self):
        wish, _ = await self.lost()
        await self.engine.restart()
        link = await self.link()
        self.assertEqual((await link.settle(wish)).code, "outcome_unknown")
        self.assertEqual((self.engine.requests, len(self.engine.done)), ([], 1))
        # And if it were sent, the engine would still know that it is from before.
        self.assertEqual((await link.send(wish)).code, "outcome_unknown")
        self.assertEqual(len(self.engine.done), 1)

    async def test_a_second_try_that_is_refused_for_now_says_nothing_about_the_first(self):
        wish, link = await self.lost(arrives=False)
        for code in ("rate_limited", "unavailable", "deadline_exceeded"):
            self.engine.answer(code)
            self.assertEqual(await link.settle(replace(wish, id=code)), LOST)
        for code in ("output_busy", "cancelled"):  # these are the truth: it was not done
            self.engine.answer(code)
            self.assertEqual((await link.settle(replace(wish, id=code))).code, code)

    async def test_changes_go_as_one_list(self):
        link = await self.link()
        changes = [Change("setRoutes", {"to": "out-kitchen", "from": ["bus-1"]}), press("stop")]
        done = await link.send(Action.of(changes, link))
        self.assertEqual((done.changed, len(done.ids)), (True, 2))
        (operation, body), = self.engine.requests
        self.assertEqual((operation, [change["kind"] for change in body["changes"]]), ("apply", ["setRoutes", "transport"]))

    async def test_a_refusal(self):
        link = await self.link()
        self.engine.answer("output_busy", "rate_limited")
        self.assertEqual(await link.send(Action.of([press("play")], link)), Refusal("output_busy"))
        self.assertEqual((await link.send(Action.of([press("play")], link))).retry_after, 1)
        self.assertEqual(self.engine.done, [])

    async def test_a_stop_has_a_place_when_all_others_are_taken(self):
        link = await self.link()
        self.engine.answer(HOLD, HOLD, HOLD)
        held = [asyncio.create_task(link.send(Action.of([press("pause", f"in-{n}")], link))) for n in range(3)]
        await self.engine.until(lambda: len(self.engine.requests) == 3)
        waits = asyncio.create_task(link.send(Action.of([press("pause", "in-3")], link)))
        await asyncio.sleep(0)
        self.assertEqual(await link.send(Action.of([press("stop", "in-4")], link)), Done(True))
        self.assertFalse(waits.done())
        self.assertEqual(len(self.engine.requests), 4)
        for _ in range(3):
            await self.engine.release()
        self.assertEqual(await asyncio.gather(*held, waits), [Done(True)] * 4)

    async def test_too_much_for_one_message_is_not_sent(self):
        link = await self.link()
        changes = [Change("setRoutes", {"to": f"{n:064d}", "from": ["bus-1"]}) for n in range(90)]
        self.assertEqual((await link.send(Action.of(changes, link))).code, "too_large")
        self.assertEqual(self.engine.requests, [])

    async def test_browse(self):
        body = next(case["body"] for case in EXAMPLES["browse"]["answer"]["valid"])
        self.engine.pages[None, None] = body
        link = await self.link()
        page = await link.browse()
        self.assertEqual([item.id for item in page.items], [item["id"] for item in body["items"]])
        self.assertEqual((await link.browse("elsewhere")).code, "not_found")

    async def test_the_end_of_the_watch_and_of_the_connection(self):
        link = await self.link()
        await link.watch(Reader())
        await self.engine.settled()
        await self.engine.end_watch("resync_required")
        await self.events.until(lambda: self.events.ended)
        self.assertEqual(self.events.ended, ["resync_required"])
        await link.watch(Reader())
        await self.engine.settled()
        await self.engine.drop()
        await self.events.until(lambda: self.events.losses)
        self.assertEqual(await link.watch(Reader()), LOST)
        self.assertFalse(link.malformed)

    async def test_wrong_messages_end_the_connection(self):
        for wrong in ({"type": "news"}, {"type": "result", "id": 2**32 - 1, "body": {}}, "[]", {"type": "error", "id": 5}):
            with self.subTest(wrong=wrong):
                link = await self.link()
                await self.engine.send_raw(wrong)
                await self.events.until(lambda: self.events.losses)
                self.assertTrue(link.malformed)
                await self.engine.until(lambda: not self.engine.connections)
                self.events.losses = 0

    async def faulty(self, link, sending):
        """The request gets no outcome, and the connection ends because of the engine."""
        self.assertEqual(await sending, LOST)
        self.assertTrue(link.malformed)
        await self.engine.until(lambda: not self.engine.connections)
        self.engine.faults.clear()

    async def test_answers_that_do_not_fit_the_request(self):
        link = await self.link()
        with patch.object(self.engine, "instance", "another-start"):
            await self.faulty(link, link.watch(Reader()))
        link = await self.link()
        self.engine.answer(HOLD)
        action = Action.of([Change("setRoutes", {"to": "out-kitchen", "from": []})], link)
        sending = asyncio.create_task(link.send(action))
        await self.engine.until(lambda: self.engine.requests)
        connection, number, reply = self.engine._holding[0]
        self.engine._holding[0] = connection, number, reply | {"results": []}
        await self.engine.release()
        await self.faulty(link, sending)

    async def test_after_a_gap_the_watch_begins_again_and_nothing_wrong_is_shown(self):
        for wrong in ({"sequence": 3}, {"from": "elsewhere"}, {"changed": {"routes": [{"id": "unknown", "gain": 1}]}}):
            with self.subTest(wrong=wrong):
                link, reader = await self.link(), Reader()
                await link.watch(reader)
                await self.engine.settled()
                self.events.parts.clear()
                self.events.ended.clear()
                before = reader.place
                event = {"type": "watchEvent", "sequence": 1, "from": before["at"], "at": "x-1", **wrong}
                await self.engine.send_raw(event)
                await self.events.until(lambda: self.events.ended)
                self.assertEqual((self.events.ended, self.events.parts), (["resync_required"], []))
                self.assertEqual((reader.place, self.events.losses), (before, 0))
                await self.engine.until(lambda: not self.engine.watching)
                found = await link.watch(reader)  # from where it stood
                self.assertEqual((found.anew, found.changed.outputs), (False, {}))
                await link.close()
                await self.engine.until(lambda: not self.engine.connections)

    async def test_after_a_lost_connection_only_what_is_new_comes(self):
        reader = Reader()
        link = await self.link()
        self.assertTrue((await link.watch(reader)).anew)
        await self.engine.settled()
        await self.engine.drop()
        output = next(iter(self.engine.lists["outputs"].values()))
        route = next(iter(self.engine.lists["routes"]))
        await self.engine.show(outputs=[output | {"volume": 7}])
        await self.engine.hide(routes=[route])
        found = await (await self.link()).watch(reader)
        self.assertFalse(found.anew)
        self.assertEqual((list(found.changed.outputs), found.removed["routes"], found.changed.inputs), ([output["id"]], (route,), {}))
        await self.engine.restart()
        await self.events.until(lambda: self.events.losses == 2)
        self.assertTrue((await (await self.link()).watch(reader)).anew)

    async def test_the_time_of_a_request_stays_within_the_contract(self):
        link = await self.link()
        for seconds, wanted in ((5, 5000), (60, 5000), (1.2345, 1234), (0.0001, 1), (-3, 1)):
            self.assertEqual(json.loads(link._request(1, "browse", {}, seconds))["timeoutMs"], wanted)

    async def test_stop_by_room_has_the_reserved_place(self):
        link = await self.link()
        for action in ("stop", "pause"):
            one = Action.of([Change("transport", {"output": "out-kitchen", "action": action})], link)
            self.assertEqual((one.operation, one.stops), ("transport", action == "stop"))
            self.assertEqual(await link.send(one), Done(True))
        self.assertEqual([body["output"] for _, body in self.engine.requests], ["out-kitchen"] * 2)

    async def test_few_confirmations_for_many_messages(self):
        """At once after four, otherwise a second after the first; a request says it too."""
        link = await self.link()
        sent, send = [], link._send

        def note(text):
            sent.append(json.loads(text))
            return send(text)

        output = next(iter(self.engine.lists["outputs"].values()))
        with patch.object(link, "_send", note), patch.object(_router_link, "CONFIRM_SECONDS", 0.05):
            await link.watch(Reader())
            for volume in range(8):
                await self.engine.show(outputs=[output | {"volume": volume}])
            await self.events.until(lambda: len(self.events.parts) == 8)
            self.assertEqual([m["sequence"] for m in sent if m["type"] == "watchAck"], [3, 7])
            await self.events.until_quiet(lambda: self.engine._open[0].confirmed == 8)
            await self.engine.show(outputs=[output])
            await self.events.until(lambda: len(self.events.parts) == 9)
            await link.send(Action.of([press("pause")], link))
            self.assertEqual(sent[-1]["seen"], 9)
            await asyncio.sleep(0.1)
        self.assertEqual([m["sequence"] for m in sent if m["type"] == "watchAck"], [3, 7, 8])

    async def test_an_older_engine_is_no_router(self):
        async with FakeEngine() as old:
            with self.assertRaises(NotNegotiated):
                await open_router(old.credentials(), self.events)

    async def test_nothing_private_in_a_repr(self):
        link = await self.link()
        action = Action.of([press("pause")], link)
        for value in (action, link):
            for private in (link.instance, action.id, "in-player-1", self.credentials._token):
                self.assertNotIn(private, repr(value))


if __name__ == "__main__":
    unittest.main()
