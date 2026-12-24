"""The shared examples of the router API. The Android app checks the same ones."""

import copy
import json
import traceback
import unittest
from pathlib import Path

from custom_components.cassist import _router_wire as router_wire
from custom_components.cassist import client
from custom_components.cassist._router import Router
from custom_components.cassist._router_reader import Again, Reader

ROUTER = Path(__file__).resolve().parents[3] / "api/router"
EXAMPLES = json.loads((ROUTER / "examples.json").read_text(encoding="utf-8"))
OPERATIONS = json.loads((ROUTER / "operations.json").read_text(encoding="utf-8"))


def whole(body):
    """Read the answer to a watch. One that goes on needs a client that stands there."""
    reader = Reader()
    if body.get("resumed"):
        reader._safe, reader._instance = body["from"], body["engineInstance"]
    return reader.begin(body, 1.0)


def later(body):
    """Read an event on top of everything that the first answer of the examples brings."""
    reader = Reader()
    first = EXAMPLES["watch"]["answer"]["valid"][0]["body"]
    reader.begin(first, 1.0)
    reader._at, reader._sequence = body.get("from"), body.get("sequence", 0) - 1
    known = EXAMPLES["state"]["answer"]["valid"]
    for case in known:
        for name in router_wire.LISTS:
            reader._raw[name].update({entry["id"]: entry for entry in case["body"].get(name, [])})
    news = router_wire.message(json.dumps(body).encode())
    return reader.take(news.body, 1.0)


READ = {
    ("watch", "answer"): whole,
    ("watch", "event"): later,
    ("browse", "answer"): lambda body: router_wire.page(body, None),
    ("transport", "answer"): router_wire.done,
    ("output", "answer"): router_wire.done,
    ("errors", "answer"): router_wire.refused,
}


def all_of(body):
    return router_wire.lists(
        {name: {one["id"]: one for one in body.get(name, [])} for name in router_wire.LISTS}, lambda _id: 1.0)


class RouterWireTest(unittest.TestCase):
    def refuse(self, read, body):
        with self.assertRaises(client.ProtocolFailure) as failure:
            read(body)
        self.assertNotIn("Synthetic", "".join(traceback.format_exception(failure.exception)))

    def test_every_example_for_a_client(self):
        seen = 0
        for (operation, side), read in READ.items():
            for kind in ("valid", "invalid"):
                for case in EXAMPLES[operation][side].get(kind, ()):
                    if case["note"] == "What to do next is always said":
                        continue  # it is for agents; we have our own words
                    with self.subTest(operation, side=side, note=case["note"]):
                        if kind == "valid":
                            self.assertNotIn("ynthetic", repr(read(case["body"])))
                        else:
                            with self.assertRaises((client.ProtocolFailure, Again)):
                                read(case["body"])
                        seen += 1
        for case in EXAMPLES["apply"]["answer"]["valid"]:
            router_wire.applied(case["body"], len(case["body"]["results"]))
            seen += 1
        self.assertGreaterEqual(seen, 28)

    def test_every_shared_sequence(self):
        """Messages in their order, and what every client then has. The reference reader proves the same."""
        self.assertGreaterEqual(len(EXAMPLES["sequences"]), 21)
        for sequence in EXAMPLES["sequences"]:
            with self.subTest(sequence["note"]):
                reader, router = Reader(), Router()
                router.begin()
                for number, step in enumerate(sequence["steps"], 1):
                    read = reader.begin if "begin" in step else reader.take
                    try:
                        part = read(step.get("begin") or step["take"], float(number))
                    except (Again, client.ProtocolFailure):
                        self.assertTrue(step.get("again"))
                        continue
                    self.assertFalse(step.get("again"))
                    if part.anew:
                        router.begin()
                    router.take(part.changed, part.removed, more=part.more)
                then = sequence["then"]
                self.assertEqual((reader._at, reader._safe), (then["at"], then["safe"]))
                entries = {name: {one["id"]: one for one in then.get(name, [])} for name in router_wire.LISTS}
                wanted = router_wire.lists(entries, lambda _id: 0.0)
                known = router_wire.lists(reader._raw, lambda _id: 0.0)
                self.assertEqual(known, wanted)
                if not any(step.get("more") for one in sequence["steps"] for step in one.values() if isinstance(step, dict)):
                    self.assertEqual(router.lists, wanted)

    def test_a_position_counts_from_the_message_that_brought_it(self):
        reader = Reader()
        first = next(s for s in EXAMPLES["sequences"] if s["note"].startswith("A volume, then"))["steps"][0]["begin"]
        id = first["changed"]["inputs"][0]["id"]
        player = reader.begin(first, 100.0).changed.inputs[id].player
        self.assertEqual(player.received, 100.0)
        event = {"type": "watchEvent", "sequence": 1, "from": first["at"], "at": "a2",
                 "changed": {"inputs": [{"id": id, "name": "New name"}]}}
        renamed = reader.take(event, 130.0).changed.inputs[id]
        self.assertEqual((renamed.name, renamed.player.received), ("New name", 100.0))
        track = first["changed"]["inputs"][0]["player"]["track"] | {"positionMs": 5}
        event = {"sequence": 2, "from": "a2", "at": "a3", "changed": {"inputs": [{"id": id, "player": {"track": track}}]}}
        self.assertEqual(reader.take(event, 140.0).changed.inputs[id].player.received, 140.0)

    def test_a_message_counts_completely_or_not_at_all(self):
        reader = Reader()
        first = next(s for s in EXAMPLES["sequences"] if s["note"].startswith("A volume, then"))["steps"][0]["begin"]
        reader.begin(first, 1.0)
        before = copy.deepcopy((reader._raw, reader._at, reader._sequence, reader.place))
        output = first["changed"]["outputs"][0]["id"]
        for bad in ({"outputs": [{"id": output, "volume": 7}], "routes": [{"id": "r9", "gain": 1}]},
                    {"outputs": [{"id": output, "volume": 7}, {"id": output, "volume": 8}]},
                    {"outputs": [{"id": output, "volume": 101}]}):
            with self.subTest(bad=bad), self.assertRaises((client.ProtocolFailure, Again)):
                reader.take({"sequence": 1, "from": first["at"], "at": "a2", "changed": bad}, 2.0)
            self.assertEqual((reader._raw, reader._at, reader._sequence, reader.place), before)

    def test_every_envelope_from_the_engine(self):
        found = {}
        for side in ("result", "error", "watchEvent", "watchEnd"):
            for kind in ("valid", "invalid"):
                for case in EXAMPLES["messages"][side].get(kind, ()):
                    raw = json.dumps(case["body"]).encode()
                    with self.subTest(side, note=case["note"]):
                        if kind == "valid":
                            found[side] = router_wire.message(raw)
                        else:
                            self.refuse(router_wire.message, raw)
        self.assertEqual(found["error"].refusal.code, "output_busy")
        self.assertEqual(found["watchEvent"].sequence, EXAMPLES["messages"]["watchEvent"]["valid"][0]["body"]["sequence"])
        self.assertEqual(found["watchEnd"].code, "resync_required")
        limit = {"type": "error", "id": 7, "error": EXAMPLES["messages"]["error"]["valid"][0]["body"]["error"] | {
            "code": "rate_limited", "retryAfterMs": 1500}}
        self.assertEqual(router_wire.message(json.dumps(limit).encode()).refusal.retry_after, 1.5)

    def test_number_and_text_forms(self):
        """What Python would let through, or what two readers would understand differently."""
        body = next(s for s in EXAMPLES["sequences"] if s["note"].startswith("Play, a pause"))["steps"][0]["begin"]
        body = copy.deepcopy(body)
        body["changed"]["inputs"][0]["player"]["track"] = {
            "trackInstance": 1, "title": "Synthetic tone", "positionMs": 7, "sampleAgeMs": 0, "durationMs": 9000}
        text = json.dumps({"type": "result", "id": 7, "body": body})

        def read(text):
            return Reader().begin(router_wire.message(text.encode()).body, 1.0)

        read(text)
        for old, new in (
            ('"positionMs": 7', '"positionMs": 7.0'), ('"positionMs": 7', '"positionMs": 7e0'),
            ('"positionMs": 7', '"positionMs": -7'), ('"positionMs": 7', '"positionMs": NaN'),
            ('"positionMs": 7', '"positionMs": true'), ('"positionMs": 7', '"positionMs": 7, "positionMs": 8'),
            ('"id": 7', '"id": true'), ('"id": 7', '"id": 4294967296'), ('"sequence": 0', '"sequence": false'),
            ('"Synthetic tone"', '"\\ud800"'), ('"Synthetic tone"', '"a\\u202eb"'), ('"Synthetic tone"', '["x"]'),
            ('"trackInstance": 1', '"trackInstance": 0'), ('"durationMs": 9000', '"durationMs": "9000"'),
        ):
            with self.subTest(new=new):
                self.assertIn(old, text)
                self.refuse(read, text.replace(old, new, 1))
        for raw in (b"", b"[]", b"7", b"{", b"\xff", b"[" * 5000, b'{"type":"hello"}', b'{"type":["result"]}'):
            with self.subTest(raw=raw[:8]):
                self.refuse(router_wire.message, raw)

    def test_a_message_of_the_watch_has_a_limit_of_its_own(self):
        event = json.dumps(EXAMPLES["messages"]["watchEvent"]["valid"][0]["body"]).encode()
        answer = json.dumps({"type": "result", "id": 7, "body": EXAMPLES["watch"]["answer"]["valid"][0]["body"]}).encode()
        for raw in (event, answer):
            router_wire.message(raw.ljust(router_wire.WATCH_LIMIT))
            self.refuse(router_wire.message, raw.ljust(router_wire.WATCH_LIMIT + 1))
        page = {"type": "result", "id": 7, "body": EXAMPLES["browse"]["answer"]["valid"][0]["body"]}
        router_wire.message(json.dumps(page).encode().ljust(router_wire.WATCH_LIMIT + 1))

    def test_a_page_belongs_to_the_folder_that_was_asked_for(self):
        body = EXAMPLES["browse"]["answer"]["valid"][0]["body"]
        self.assertEqual(router_wire.page(body, body["id"]).id, body["id"])
        self.refuse(lambda value: router_wire.page(value, "another"), body)
        item = {"id": "x", "kind": "track", "title": "Synthetic", "lasting": False}
        for id in (body["id"], "x"):  # itself inside itself; one entry twice
            self.refuse(lambda value: router_wire.page(value, None), body | {"items": [item, item | {"id": id}]})

    def test_what_must_be_said_and_what_may_be_left_out(self):
        body = next(c["body"] for c in EXAMPLES["state"]["answer"]["valid"] if c["note"].startswith("A player, a studio"))
        entries = {name: {one["id"]: one for one in body.get(name, [])} for name in router_wire.LISTS}

        def read(entries):
            return router_wire.lists(entries, lambda _id: 1.0)

        shown = read(entries)
        for name in router_wire.LISTS:
            for id, entry in entries[name].items():
                for field in entry:
                    less = entries | {name: entries[name] | {id: {k: v for k, v in entry.items() if k != field}}}
                    needed = field in {"id", "state", "name", "kind", "connection", "health", "from", "to"}
                    with self.subTest(name=name, field=field):
                        if needed:
                            self.refuse(read, less)
                        else:
                            read(less)
                more = entries | {name: entries[name] | {id: entry | {"a_new_field": {"a": [1]}}}}
                self.assertEqual(read(more), shown)

    def test_a_result_for_each_change(self):
        body = {"results": [{}, {"id": "in-5"}, {"changed": False, "warning": {"code": "a_new_word", "message": "x"}}]}
        self.assertEqual(
            router_wire.applied(body, 3), router_wire.Done(True, (None, "in-5", None), ("a_new_word",)))
        for count in (2, 4):
            self.refuse(lambda value, count=count: router_wire.applied(value, count), body)
        self.refuse(lambda value: router_wire.applied(value, 1), {"changed": True})

    def test_our_buttons_fit_the_schema(self):
        self.assertEqual(
            router_wire.done({"warning": {"code": "live_goes_on", "message": "x"}}).warnings, ("live_goes_on",))
        """The fields of every change that we make, against the one description of all operations."""
        kinds = {one["properties"]["kind"]["const"]: one for one in OPERATIONS["defs"]["change"]["oneOf"]}
        found = Router()
        found.begin()
        body = next(c["body"] for c in EXAMPLES["state"]["answer"]["valid"] if c["note"].startswith("A player, a studio"))
        found.take(all_of(body), {}, more=False)
        outputs = list(found.lists.outputs)
        changes = [*found.play(outputs[0], {"id": "x"}), *found.choose(outputs[0], None)]
        for id in outputs:
            changes += [*found.press(id, "pause"), *found.stop(id), *found.join(id, [*outputs, "another"]), *found.leave(id)]
        silent = Router()
        silent.begin()
        silent.take(all_of(body | {"routes": []}), {}, more=False)
        changes += silent.join(outputs[0], ["another"])
        self.assertLessEqual({"playHere", "setRoutes", "transport"}, {change.kind for change in changes})
        for change in changes:
            schema = kinds[change.kind]
            with self.subTest(kind=change.kind):
                self.assertLessEqual(change.body().keys(), schema["properties"].keys())
                self.assertLessEqual(set(schema["required"]), change.body().keys())
        actions = kinds["transport"]["properties"]["action"]["enum"]
        self.assertLessEqual({"resume", "pause", "next", "previous", "stop"}, set(actions))


if __name__ == "__main__":
    unittest.main()
