"""The contract's own examples, and the rules that its schema cannot express."""

import copy
import json
import traceback
import unittest
from pathlib import Path

from custom_components.cassist import _player_wire as wire
from custom_components.cassist import client
from custom_components.cassist._player_types import Command, PlayerState, Reply

EXAMPLES = json.loads(
    (Path(__file__).resolve().parents[3] / "api/app-wire/local-player.examples.json").read_text(encoding="utf-8"),
)
TAGS, PREPARING = frozenset({"tags"}), frozenset({"preparing"})
ROOT, FOLDER = "R" * 21 + "A", "F" * 21 + "A"
TRACK, CURSOR, WATCH = "T" * 21 + "A", "C" * 21 + "A", "W" * 21 + "A"


def raw(frame):
    return json.dumps(frame, ensure_ascii=False).encode("utf-8")


def frame(name, note):
    return copy.deepcopy(next(case["frame"] for case in EXAMPLES[name]["valid"] if case["note"] == note))


def parse(name, value):
    """Check one engine frame as the link does for that kind of request."""
    result = wire.message(value if isinstance(value, bytes) else raw(value), 12.5)
    if name == "watchResult":
        return wire.watch_result(result.body, 12.5)
    if name == "commandResult":
        return wire.command_result(result.body)
    if name == "browseResult":
        asked = None if result.body["title"] is None else result.body["id"]
        return wire.page(result.body, asked)
    return result


class PlayerWireTest(unittest.TestCase):
    def refuse(self, name, value):
        with self.assertRaises(client.ProtocolFailure) as failure:
            parse(name, value)
        self.assertEqual(str(failure.exception), "")
        self.assertIsNone(failure.exception.__context__)
        self.assertNotIn("Synthetic", "".join(traceback.format_exception(failure.exception)))

    def test_every_engine_example(self):
        seen = {"valid": 0, "invalid": 0}
        for name, group in EXAMPLES.items():
            if group["sender"] != "engine":
                continue
            for case in group["valid"]:
                with self.subTest(name=name, note=case["note"]):
                    parsed = parse(name, case["frame"])
                    for private in ("tone", "Synthetic", WATCH, TRACK, FOLDER, CURSOR):
                        self.assertNotIn(private, repr(parsed))
                    seen["valid"] += 1
            for case in group["invalid"]:
                with self.subTest(name=name, note=case["note"]):
                    self.refuse(name, case["frame"])
                    seen["invalid"] += 1
        self.assertGreaterEqual(seen["valid"], 15)
        self.assertGreaterEqual(seen["invalid"], 45)

    def test_a_new_field_in_any_object_is_refused(self):
        def places(value, path=()):
            if isinstance(value, dict):
                yield path
            for key, item in value.items() if isinstance(value, dict) else enumerate(value) if isinstance(value, list) else ():
                yield from places(item, (*path, key))

        seen = set()
        for name, group in EXAMPLES.items():
            for case in group["valid"] if group["sender"] == "engine" else ():
                for path in places(case["frame"]):
                    changed = target = copy.deepcopy(case["frame"])
                    for key in path:
                        target = target[key]
                    target["fromTheFuture"] = 1
                    with self.subTest(name=name, note=case["note"], path=path):
                        self.refuse(name, changed)
                    seen.add((name, *("item" if isinstance(key, int) else key for key in path)))
        # The examples hold no error, and none has "skipped" in the first snapshot.
        for error in ({"code": "not_found"}, {"code": "unavailable", "retryAfterMs": 1000}):
            valid = {"type": "error", "id": 1, **error}
            parse("error", valid)
            self.refuse("error", valid | {"fromTheFuture": 1})
        snapshot = {("snapshot", *inner) for inner in ((), ("track",), ("queue",), ("skipped",))}
        self.assertEqual(seen, {
            ("watchResult",), ("watchResult", "body"), *(("watchResult", "body", *inner) for inner in snapshot if inner[-1] != "skipped"),
            ("watchEvent",), *(("watchEvent", *inner) for inner in snapshot), ("watchEnd",),
            ("commandResult",), ("commandResult", "body"),
            ("browseResult",), ("browseResult", "body"), ("browseResult", "body", "items", "item"),
        })

    def test_every_client_example_is_built_exactly(self):
        def body(value):
            if value["op"] == wire.WATCH:
                return {}
            fields = value["body"]
            if value["op"] == wire.BROWSE:
                return wire.browse_body(fields.get("id"), fields.get("cursor"))
            return wire.command_body(Command(
                fields["kind"], fields.get("id"), fields.get("positionMs"), fields.get("trackInstance"),
            ))

        built = 0
        for name, group in EXAMPLES.items():
            if group["sender"] != "client":
                continue
            for case in group["valid"]:
                value = case["frame"]
                with self.subTest(name=name, note=case["note"]):
                    if name == "watchAck":
                        text = wire.watch_ack(value["watchId"], value["sequence"])
                    elif name == "watchClose":
                        text = wire.watch_close(value["watchId"])
                    else:
                        text = wire.request(value["id"], value["op"], body(value))
                    self.assertEqual(json.loads(text), value)
                    built += 1
        self.assertGreaterEqual(built, 13)

    def test_time_of_a_request_stays_within_the_contract(self):
        for seconds, expected in ((5, 5000), (60, 5000), (1.2345, 1234), (0.0001, 1), (-3, 1)):
            text = wire.request(1, wire.BROWSE, {}, seconds)
            self.assertEqual(json.loads(text)["timeoutMs"], expected)

    def test_values_that_the_contract_forbids_are_never_built(self):
        for identifier in ("", "..", "album/01.flac", TRACK + "\n", "T" * 22, 7):
            self.assertEqual(wire.command_body(Command("play", id=identifier)), Reply("rejected", "not_found"))
            self.assertEqual(wire.browse_body(identifier, None), "not_found")
            self.assertEqual(wire.browse_body(FOLDER, identifier), "cursor_expired")
        for position in (-1, 604_800_001):
            self.assertEqual(
                wire.command_body(Command("seek", position_ms=position, track_instance=7)),
                Reply("rejected", "invalid_position"),
            )
        for command in (
            Command("play"), Command("play", id=TRACK, position_ms=0), Command("pause", id=TRACK),
            Command("seek", position_ms=1), Command("seek", track_instance=1), Command("shuffle"),
            Command("seek", position_ms=1.5, track_instance=1), Command("seek", position_ms=1, track_instance=0),
        ):
            with self.subTest(command=command), self.assertRaises(ValueError):
                wire.command_body(command)
        with self.assertRaises(ValueError):
            wire.browse_body(None, CURSOR)

    def test_values_are_carried_over(self):
        event = parse("watchEvent", frame("watchEvent", "A bad file was skipped"))
        self.assertEqual((event.watch, event.sequence), (WATCH, 1))
        value = event.snapshot
        self.assertIs(value.state, PlayerState.PLAYING)
        self.assertEqual((value.track.instance, value.track.title), (9, "03 Synthetic tone"))
        self.assertEqual((value.queue.position, value.queue.length, value.queue.truncated), (3, 12, False))
        self.assertEqual(
            (value.skipped.count, value.skipped.last_title, value.skipped.last_error),
            (1, "02 Damaged tone", "decoder_failed"),
        )
        self.assertEqual((value.error, value.received, value.control_allowed), (None, 12.5, True))
        page = parse("browseResult", frame("browseResult", "First page of the root"))
        self.assertEqual((page.id, page.title, page.next_cursor), (ROOT, None, CURSOR))
        self.assertEqual([(i.id, i.kind) for i in page.items], [(FOLDER, "folder"), (TRACK, "track")])

    def test_rules_beyond_the_schema(self):
        event = frame("watchEvent", "A bad file was skipped")
        event["snapshot"]["track"]["title"] = "é" * 127 + "a"  # 255 bytes
        parse("watchEvent", event)
        event["snapshot"]["track"]["title"] = "é" * 128
        self.refuse("watchEvent", event)

        event = frame("watchEvent", "A bad file was skipped")
        event["snapshot"]["queue"]["position"] = 13
        self.refuse("watchEvent", event)

        event = frame("watchEvent", "A bad file was skipped")
        event["snapshot"]["skipped"]["count"] = 13
        self.refuse("watchEvent", event)
        event["snapshot"]["queue"] = None  # Without a queue there is no such limit.
        parse("watchEvent", event)

        for index, identifier in ((0, ROOT), (1, FOLDER)):
            page = frame("browseResult", "First page of the root")
            page["body"]["items"][index]["id"] = identifier
            self.refuse("browseResult", page)

    def test_page_belongs_to_the_folder_that_was_asked_for(self):
        body = frame("browseResult", "An empty folder")["body"]
        wire.page(body, FOLDER)
        for asked in (ROOT, None):  # Another folder; the root, which has no title.
            with self.assertRaises(client.ProtocolFailure):
                wire.page(body, asked)
        root = frame("browseResult", "First page of the root")["body"]
        self.assertIsNone(wire.page(root, ROOT).title)

    def test_number_and_text_forms(self):
        text = json.dumps(frame("watchEvent", "A bad file was skipped"))
        parse("watchEvent", text.encode())
        for old, new in (
            ('"positionMs": 0', '"positionMs": 0.0'), ('"positionMs": 0', '"positionMs": 0e0'),
            ('"positionMs": 0', '"positionMs": -0'), ('"positionMs": 0', '"positionMs": NaN'),
            ('"sequence": 1', '"sequence": true'), ('"sequence": 1', '"sequence": 4294967296'),
            ('"error": null', '"error": null, "error": null'), ('"truncated": false', '"truncated": 0'),
            ('"03 Synthetic tone"', '"\\ud800"'), ('"playing"', '["playing"]'), ('"playing"', '{}'),
            ('"decoder_failed"', '["decoder_failed"]'),
        ):
            with self.subTest(new=new):
                self.assertIn(old, text)
                self.refuse("watchEvent", text.replace(old, new, 1).encode())
        for value in (b"", b"[]", b"7", b"{", b"\xff", b"[" * 5000, b'{"type":"hello"}', b'{"type":["result"]}'):
            with self.subTest(value=value[:8]):
                self.refuse("watchEvent", value)

    def test_snapshot_message_limit(self):
        for name, note in (("watchEvent", "A bad file was skipped"), ("watchResult", "Nothing playing")):
            value = raw(frame(name, note))
            parse(name, value + b" " * (4096 - len(value)))
            self.refuse(name, value + b" " * (4097 - len(value)))
        page = raw(frame("browseResult", "An empty folder"))
        parse("browseResult", page + b" " * 5000)

    def test_volume_only_if_it_was_negotiated(self):
        first = frame("watchResult", "Nothing playing")
        event = frame("watchEvent", "A bad file was skipped")

        def both(value, *, volume):
            """The volume of a first snapshot and of a later one."""
            start = copy.deepcopy(first)
            start["body"]["snapshot"] |= value
            later = event | {"snapshot": event["snapshot"] | value}
            shown = wire.message(raw(start), 0.0, frozenset({"volume"} if volume else ()))
            return (wire.watch_result(shown.body, 0.0, frozenset({"volume"} if volume else ())).snapshot.volume,
                    wire.message(raw(later), 0.0, frozenset({"volume"} if volume else ())).snapshot.volume)

        def refused(value, *, volume):
            start = first["body"] | {"snapshot": first["body"]["snapshot"] | value}
            later = event | {"snapshot": event["snapshot"] | value}
            with self.assertRaises(client.ProtocolFailure):
                wire.watch_result(start, 0.0, frozenset({"volume"} if volume else ()))
            with self.assertRaises(client.ProtocolFailure):
                wire.message(raw(later), 0.0, frozenset({"volume"} if volume else ()))

        self.assertEqual(both({}, volume=False), (None, None))
        for percent in (0, 40, 100):
            self.assertEqual(both({"volume": percent}, volume=True), (percent, percent))
        refused({"volume": 40}, volume=False)
        for value in ({}, *({"volume": bad} for bad in (-1, 101, 40.5, "40", None, True))):
            with self.subTest(value=value):
                refused(value, volume=True)

    def test_tags_only_if_they_were_negotiated(self):
        event = frame("watchEvent", "A bad file was skipped")
        nothing = frame("watchResult", "Nothing playing")["body"]

        def shown(value, extras=frozenset()):
            return wire.message(raw(event | {"snapshot": event["snapshot"] | {"tags": value}}), 0.0, extras).snapshot

        names = {"title": "Synthetic: tone / one", "artist": "Synthetic artist", "album": None}
        snapshot = shown(names, TAGS)
        self.assertEqual(
            (snapshot.tags.title, snapshot.tags.artist, snapshot.tags.album), tuple(names.values()))
        self.assertNotIn("Synthetic", repr(snapshot))
        self.assertIsNone(shown(None, TAGS).tags)
        self.assertEqual(shown(names | {"artist": "é" * 127}, TAGS).tags.artist, "é" * 127)
        for wrong in ({}, {"title": "Synthetic"}, names | {"genre": None}, "Synthetic", [],
                      *(names | {"artist": bad} for bad in ("", 7, "a\nb", "a\u202eb", "a" * 256, "é" * 128))):
            with self.subTest(wrong=wrong), self.assertRaises(client.ProtocolFailure):
                shown(wrong, TAGS)
        with self.assertRaises(client.ProtocolFailure):
            shown(None)
        with self.assertRaises(client.ProtocolFailure):
            wire.message(raw(event), 0.0, frozenset({"tags"}))
        # Without a track they are null.
        wire.watch_result(nothing | {"snapshot": nothing["snapshot"] | {"tags": None}}, 0.0, frozenset({"tags"}))
        with self.assertRaises(client.ProtocolFailure):
            wire.watch_result(nothing | {"snapshot": nothing["snapshot"] | {"tags": names}}, 0.0, frozenset({"tags"}))

    def test_preparing_only_if_it_was_negotiated(self):
        event = frame("watchEvent", "A bad file was skipped")

        def shown(value, extras=PREPARING):
            return wire.message(raw(event | {"snapshot": event["snapshot"] | {"preparing": value}}), 0.0, extras).snapshot

        copying = {"id": TRACK, "title": "Synthetic book", "state": "copying", "percent": 40, "error": None}
        snapshot = shown(copying)
        copy_ = snapshot.preparing
        self.assertEqual((copy_.id, copy_.title, copy_.state, copy_.percent, copy_.error), tuple(copying.values()))
        for private in ("Synthetic", TRACK):
            self.assertNotIn(private, repr(snapshot))
        self.assertIsNone(shown(None).preparing)
        for valid in (copying | {"percent": None}, copying | {"state": "held", "percent": 100},
                      copying | {"state": "ready", "percent": None},
                      *(copying | {"state": "failed", "percent": None, "error": error} for error in (
                          "source_unavailable", "source_no_space", "not_found", "unsupported_type",
                          "nothing_playable", "library_io"))):
            with self.subTest(valid=valid):
                self.assertEqual(shown(valid).preparing.state, valid["state"])
        for wrong in ({}, "copying", copying | {"id": "x"}, copying | {"title": "a/b"}, copying | {"title": None},
                      copying | {"state": "waiting"}, copying | {"percent": 101}, copying | {"percent": 4.5},
                      copying | {"percent": True}, copying | {"error": "library_io"}, copying | {"size": 1},
                      copying | {"state": "ready"}, copying | {"state": "failed", "percent": None},
                      copying | {"state": "failed", "error": "library_io"},
                      copying | {"state": "failed", "percent": None, "error": "decoder_failed"}):
            with self.subTest(wrong=wrong), self.assertRaises(client.ProtocolFailure):
                shown(wrong)
        for extras in (frozenset(), TAGS):
            with self.assertRaises(client.ProtocolFailure):
                shown(None, extras)
        with self.assertRaises(client.ProtocolFailure):
            wire.message(raw(event), 0.0, PREPARING)

    def test_modes_only_if_they_were_negotiated(self):
        event, known = frame("watchEvent", "A bad file was skipped"), frozenset({"modes"})

        def shown(value, extras=known):
            return wire.message(raw(event | {"snapshot": event["snapshot"] | {"modes": value}}), 0.0, extras).snapshot

        valid = {"repeat": "all", "shuffle": True, "applies": False}
        modes = shown(valid).modes
        self.assertEqual((modes.repeat, modes.shuffle, modes.applies), ("all", True, False))
        for repeat in ("off", "one"):
            self.assertEqual(shown(valid | {"repeat": repeat}).modes.repeat, repeat)
        for wrong in (None, {}, [], valid | {"repeat": "none"}, valid | {"repeat": None}, valid | {"shuffle": 1},
                      valid | {"applies": None}, valid | {"more": 1}, {"repeat": "all", "shuffle": True}):
            with self.subTest(wrong=wrong), self.assertRaises(client.ProtocolFailure):
                shown(wrong)
        with self.assertRaises(client.ProtocolFailure):
            shown(valid, frozenset())
        with self.assertRaises(client.ProtocolFailure):
            wire.message(raw(event), 0.0, known)

    def test_mode_commands(self):
        for command, body in (
            (Command("repeat", mode="off"), {"kind": "repeat", "mode": "off"}),
            (Command("shuffle", on=False), {"kind": "shuffle", "on": False}),
        ):
            self.assertEqual(wire.command_body(command), body)
        for wrong in (Command("repeat"), Command("repeat", mode="none"), Command("repeat", on=True), Command("shuffle"),
                      Command("shuffle", on=1), Command("shuffle", mode="all"), Command("pause", on=True),
                      Command("pause", mode="all")):
            with self.subTest(wrong=wrong), self.assertRaises(ValueError):
                wire.command_body(wrong)

    def test_volume_command(self):
        for percent in (0, 40, 100):
            self.assertEqual(wire.command_body(Command("volume", percent=percent)), {"kind": "volume", "percent": percent})
        for wrong in (Command("volume"), Command("volume", percent=101), Command("volume", percent=-1),
                      Command("volume", percent=True), Command("volume", percent=40.0), Command("pause", percent=40),
                      Command("volume", id=TRACK, percent=40)):
            with self.subTest(wrong=wrong), self.assertRaises(ValueError):
                wire.command_body(wrong)

    def test_base_errors(self):
        for code in ("invalid_request", "unsupported_operation", "capability_unsupported", "forbidden",
                     "not_found", "cursor_expired", "deadline_exceeded", "cancelled"):
            self.assertEqual(
                wire.message(raw({"type": "error", "id": 5, "code": code}), 0.0), wire.Failure(5, code, None),
            )
            self.refuse("error", {"type": "error", "id": 5, "code": code, "retryAfterMs": 1})
        for code in ("rate_limited", "unavailable"):
            value = {"type": "error", "id": 5, "code": code, "retryAfterMs": 1500}
            self.assertEqual(wire.message(raw(value), 0.0), wire.Failure(5, code, 1.5))
            for delay in (0, 86_400_001, "1", None, True):
                self.refuse("error", value | {"retryAfterMs": delay})
            self.refuse("error", {"type": "error", "id": 5, "code": code})
        for value in (
            {"type": "error", "id": 5, "code": "player_busy"}, {"type": "error", "id": 5, "code": ["not_found"]},
            {"type": "error", "id": 0, "code": "not_found"}, {"type": "error", "id": 2**32, "code": "not_found"},
            {"type": "error", "id": 5}, {"type": "error", "id": 5, "code": "not_found", "detail": "x"},
        ):
            self.refuse("error", value)
        for code in ("forbidden", "unsupported_operation"):
            with self.assertRaises(client.ProtocolFailure):
                wire.failure(wire.BROWSE, wire.Failure(1, code, None))
        for operation in (wire.WATCH, wire.COMMAND):
            with self.assertRaises(client.ProtocolFailure):
                wire.failure(operation, wire.Failure(1, "cursor_expired", None))


if __name__ == "__main__":
    unittest.main()
