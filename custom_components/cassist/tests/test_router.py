"""What a room plays, and what its buttons change."""

import random
import unittest
from dataclasses import replace

from custom_components.cassist._player_types import Preparing, Track
from custom_components.cassist._router import (
    Bus,
    Change,
    Group,
    Input,
    Lists,
    Output,
    Player,
    Route,
    Router,
)

PLAYER = Input("p-1", "Synthetic player", "player", "playing", player=Player())
STUDIO = Input("i-1", "Studio A", "aes67", "playing")
CALL = Input("t-1", "Synthetic doorbell", "url", "playing", temporary=True)
MIX = Bus("b-1", "Evening", "playing")
ROOMS = {id: Output(id, f"Synthetic {id}", "cast_device", True, "connected") for id in ("kitchen", "living", "bath")}


def route(source, target, **changes):
    return Route(f"{source.id}-{target}", source.id, target, **changes)


def router(*routes, sources=(PLAYER, STUDIO, CALL, MIX)):
    found = Router()
    found.begin()
    found.take(Lists(
        {one.id: one for one in sources if isinstance(one, Input)}, {one.id: one for one in sources if isinstance(one, Bus)},
        ROOMS, {}, {one.id: one for one in routes}), {}, more=False)
    return found


def did(changes):
    return [(change.kind, dict(change.fields)) for change in changes]


class RoomTest(unittest.TestCase):
    def test_nothing_is_normal(self):
        room = router().room("kitchen")
        self.assertEqual((room.sources, room.source, room.playing, room.player, room.together),
                         ((), None, False, None, ("kitchen",)))
        self.assertIsNone(router().room("attic"))

    def test_one_source(self):
        for source, player in ((PLAYER, PLAYER), (STUDIO, None), (MIX, None)):
            with self.subTest(source=source.name):
                room = router(route(source, "kitchen")).room("kitchen")
                self.assertEqual((room.source, room.player, room.playing), (source, player, True))
        self.assertFalse(router(route(STUDIO, "kitchen", mute=True)).room("kitchen").playing)

    def test_several_sources(self):
        room = router(route(STUDIO, "kitchen"), route(PLAYER, "kitchen")).room("kitchen")
        self.assertEqual((room.source, room.player, len(room.sources)), (None, PLAYER, 2))
        second = replace(PLAYER, id="p-2")
        both = router(route(second, "kitchen"), route(PLAYER, "kitchen"), sources=(PLAYER, second))
        self.assertIsNone(both.room("kitchen").player)

    def test_waiting(self):
        for reason, shown in (("no_clock", "no_clock"), (None, "unknown")):
            silent = replace(STUDIO, state="waiting", reason=reason)
            room = router(route(silent, "kitchen"), sources=(silent,)).room("kitchen")
            self.assertEqual((room.waiting, room.playing), (shown, False))
        self.assertIsNone(router(route(STUDIO, "kitchen")).room("kitchen").waiting)

    def test_a_room_that_joins_is_silent_until_it_is_in_sync(self):
        found = router(route(STUDIO, "kitchen"), route(STUDIO, "living"))
        for sync, joining in (
                ("joining", True), ("adjusting", False), ("in_sync", False), ("out_of_sync", False),
                ("unknown", False), (None, False)):
            with self.subTest(sync=sync):
                found.take(Lists(outputs={"living": replace(ROOMS["living"], sync=sync)}), {}, more=False)
                room = found.room("living")
                self.assertEqual((room.joining, room.playing), (joining, not joining))
                self.assertTrue(found.room("kitchen").playing)

    def test_a_player_that_looks_for_its_place_is_silent(self):
        """Its state only says what it does afterwards."""
        book, song = (Track(1, title, 0, 0, None) for title in ("Synthetic book", "Synthetic song"))
        for stage, track, playing in (
            ("finding", book, False), ("finding", None, False), ("finding", song, False), ("copying", song, True),
            ("a_new_word", book, True),
        ):
            looking = replace(PLAYER, player=Player(track, preparing=Preparing("x", "Synthetic book", stage, None, None)))
            with self.subTest(stage=stage, track=track and track.title):
                room = router(route(looking, "kitchen"), sources=(looking,)).room("kitchen")
                self.assertEqual((room.playing, room.player.finding), (playing, not playing))

    def test_an_announcement_is_no_source(self):
        found = router(route(CALL, "kitchen"), route(PLAYER, "kitchen"), route(PLAYER, "living"))
        self.assertEqual(found.room("kitchen").source, PLAYER)
        self.assertEqual(found.room("kitchen").together, ("kitchen", "living"))
        self.assertNotIn(CALL, found.sources())

    def test_together_whoever_routed_it(self):
        found = router(route(PLAYER, "kitchen"), route(PLAYER, "living"), route(PLAYER, "bath"), route(STUDIO, "bath"))
        self.assertEqual(found.room("living").together, ("kitchen", "living"))
        self.assertEqual(found.room("bath").together, ("bath",))

    def test_sources_are_in_the_order_of_their_names(self):
        self.assertEqual(router().sources(), (MIX, STUDIO, PLAYER))

    def test_no_name_in_a_repr(self):
        found = router(route(STUDIO, "kitchen"))
        for value in (found.lists, found.room("kitchen"), found.join("kitchen", ["living"])):
            for private in ("Studio A", "Synthetic", "kitchen", "i-1"):
                self.assertNotIn(private, repr(value))


class PartsTest(unittest.TestCase):
    def test_a_new_watch_shows_the_old_lists_until_it_is_complete(self):
        found = router(route(PLAYER, "kitchen"))
        old = found.lists
        found.begin()
        self.assertFalse(found.take(Lists(outputs=ROOMS), {}, more=True))
        self.assertIs(found.lists, old)
        self.assertTrue(found.take(Lists(inputs={STUDIO.id: STUDIO}), {}, more=False))
        self.assertEqual((found.lists.inputs, found.lists.routes), ({STUDIO.id: STUDIO}, {}))

    def test_later_parts_change_and_remove(self):
        one = route(PLAYER, "kitchen")
        found = router(one)
        self.assertFalse(found.take(Lists(routes={one.id: one}), {}, more=False))
        self.assertTrue(found.take(Lists(routes={one.id: replace(one, mute=True)}), {}, more=False))
        self.assertTrue(found.take(Lists(), {"routes": [one.id, "unknown"]}, more=False))
        self.assertEqual(found.room("kitchen").sources, ())

    def test_only_the_rooms_that_something_touches_are_told(self):
        many = Lists(
            {f"i-{n}": replace(PLAYER, id=f"i-{n}", name=f"P {n}") for n in range(50)}, {},
            {f"o-{n}": replace(ROOMS["bath"], id=f"o-{n}") for n in range(50)}, {"g": Group("g", "Down", ("o-1", "o-2"), False)},
            {f"r-{n}": Route(f"r-{n}", f"i-{n}", f"o-{n}") for n in range(50)})
        found = Router()
        found.begin()
        found.take(many, {}, more=False)
        self.assertEqual(len(found.taken()), 51)
        lists, silent = found.lists, {"routes": ["r-3"]}
        for part, removed, touched in (
            (Lists(outputs={"o-3": replace(lists.outputs["o-3"], volume=5)}), {}, {"o-3"}),
            (Lists(inputs={"i-1": replace(lists.inputs["i-1"], state="paused")}), {}, {"o-1", "g"}),
            (Lists(routes={"r-4": replace(lists.routes["r-4"], source="i-5")}), {}, {"o-4", "o-5"}),  # joined now
            (Lists(routes={"r-4": lists.routes["r-4"]}), {}, {"o-4", "o-5"}),
            (Lists(), silent, {"o-3"}),
        ):
            version = found.version
            self.assertTrue(found.take(part, removed, more=False))
            self.assertEqual((found.taken(), found.version), (touched, version + 1))
        found.take(Lists(inputs={"i-9": replace(lists.inputs["i-9"], name="New")}), {}, more=False)
        self.assertEqual(len(found.taken()), 51)  # everybody can choose it
        self.assertFalse(found.take(Lists(outputs={"o-7": replace(lists.outputs["o-7"])}), {}, more=False))
        self.assertEqual(found.taken(), set())

    def test_no_room_is_ever_missed(self):
        """Whatever changes by chance: a room that looks different was named."""
        chance = random.Random(7)
        found = Router()
        found.begin()
        found.take(Lists(outputs={f"o{n}": replace(ROOMS["bath"], id=f"o{n}") for n in range(6)}), {}, more=False)

        def look():
            lists = found.lists
            return {id: (found.room(id), found.sources()) for id in (*lists.outputs, *lists.groups)}

        for _ in range(3000):
            before = look()
            found.taken()
            n, m = chance.randrange(6), chance.randrange(6)
            changed, removed = {name: {} for name in ("inputs", "buses", "outputs", "groups", "routes")}, {}
            for _ in range(chance.randint(1, 3)):
                match chance.choice(("input", "bus", "output", "group", "route", "gone")):
                    case "input":
                        changed["inputs"][f"i{n}"] = replace(
                            PLAYER, id=f"i{n}", name=f"P{m // 3}", state=chance.choice(("playing", "paused")), temporary=m == 5)
                    case "bus":
                        changed["buses"][f"b{n}"] = replace(MIX, id=f"b{n}", state=chance.choice(("playing", "stopped")))
                    case "output":
                        changed["outputs"][f"o{n}"] = replace(ROOMS["bath"], id=f"o{n}", volume=m)
                    case "group":
                        changed["groups"][f"g{n}"] = Group(f"g{n}", "G", tuple({f"o{n}", f"o{m}"}), False)
                    case "route":
                        source = chance.choice((f"i{m}", f"b{m}"))
                        changed["routes"][f"r{n}{m}"] = Route(f"r{n}{m}", source, f"o{n}", mute=chance.random() < 0.2)
                    case "gone":
                        name, letter = chance.choice((("inputs", "i"), ("buses", "b"), ("routes", "r"), ("outputs", "o"), ("groups", "g")))
                        id = f"r{n}{m}" if letter == "r" else f"{letter}{n}"
                        if id not in changed[name]:
                            removed.setdefault(name, []).append(id)
            found.take(Lists(**changed), removed, more=False)
            after, told = look(), found.taken()
            different = {id for id in before.keys() | after.keys() if before.get(id) != after.get(id)}
            self.assertLessEqual(different, told)

    def test_music_that_goes_on_is_no_news_and_a_jump_is(self):
        def at(position, received, state="playing", instance=1):
            track = Track(instance, "Synthetic song", position, 0, None)
            return replace(PLAYER, state=state, player=Player(track, received=received))

        found = router(route(PLAYER, "kitchen"))
        for now, new in (
            (at(0, 100.0), True), (at(30_000, 130.0), False), (at(30_000, 131.5), True),  # back by 1.5 s
            (at(90_000, 131.5), True), (at(90_000, 140.0), True),  # the same place chosen again
            (at(95_000, 145.0, "paused"), True), (at(95_000, 900.0, "paused"), False), (at(95_000, 901.0), True),
            (at(96_000, 902.0, instance=2), True),
        ):
            self.assertEqual(found.take(Lists(inputs={PLAYER.id: now}), {}, more=False), new, now)

    def test_a_player_concerns_all_its_rooms_also_through_a_mix(self):
        """A stop in one of them stops it in the others, so an older play there must not come after it."""
        found = router(
            route(PLAYER, "kitchen"), route(PLAYER, "living"), route(STUDIO, "living"), route(STUDIO, "bath"))
        self.assertEqual(found.places(found.stop("living")), {"kitchen", "living"})  # not the bath: that is live sound
        self.assertEqual(found.places(found.play("kitchen", {"id": "x"})), {"kitchen", "living"})
        mixed = router(Route("m", PLAYER.id, MIX.id), route(MIX, "bath"), route(PLAYER, "kitchen"))
        self.assertEqual(mixed.places(mixed.pause("bath")), {"kitchen", "bath"})
        self.assertIsNone(mixed.places([Change("transport", {"input": "unknown", "action": "next"})]))

    def test_a_route_can_come_before_its_source(self):
        found = router(route(PLAYER, "kitchen"), sources=())
        self.assertEqual(found.room("kitchen").sources, ())
        found.take(Lists(inputs={PLAYER.id: PLAYER}), {}, more=False)
        self.assertEqual(found.room("kitchen").player, PLAYER)


class ButtonsTest(unittest.TestCase):
    def test_play_replaces_and_the_engine_finds_the_player(self):
        self.assertEqual(did(router().play("kitchen", {"id": "x"})), [
            ("playHere", {"output": "kitchen", "source": {"id": "x"}, "ifBusy": "replace"})])

    def test_buttons_belong_to_the_player(self):
        found = router(route(PLAYER, "kitchen"), route(STUDIO, "living"))
        self.assertEqual(did(found.press("kitchen", "pause")), [("transport", {"input": "p-1", "action": "pause"})])
        self.assertEqual([found.press(room, "pause") for room in ("living", "bath", "attic")], [[], [], []])

    def test_stop_and_pause_name_the_room(self):
        """The engine knows what is there now; our lists can be a moment behind."""
        found = router(route(PLAYER, "kitchen"), route(STUDIO, "kitchen"))
        self.assertEqual(did(found.stop("kitchen")), [("transport", {"output": "kitchen", "action": "stop"})])
        self.assertEqual(did(found.pause("bath")), [("transport", {"output": "bath", "action": "pause"})])

    def test_choosing_a_source(self):
        found = router(route(PLAYER, "kitchen"), route(STUDIO, "kitchen"))
        self.assertEqual(did(found.choose("kitchen", "b-1")), [("setRoutes", {"to": "kitchen", "from": ["b-1"]})])
        self.assertEqual(did(found.choose("kitchen", None)), [("setRoutes", {"to": "kitchen", "from": []})])

    def test_join_and_leave(self):
        found = router(route(PLAYER, "kitchen"), route(STUDIO, "living"))
        self.assertEqual(did(found.join("kitchen", ["living", "kitchen", "bath", "living"])), [
            ("setRoutes", {"to": "living", "from": ["p-1"]}), ("setRoutes", {"to": "bath", "from": ["p-1"]})])
        self.assertEqual((found.join("kitchen", ["kitchen"]), found.leave("kitchen")), ([], []))
        joined = router(route(PLAYER, "kitchen"), route(PLAYER, "living"))
        self.assertEqual(did(joined.leave("kitchen")), [("setRoutes", {"to": "kitchen", "from": []})])

    def test_silent_rooms_are_joined_by_the_player_of_the_first(self):
        self.assertEqual(did(router().join("kitchen", ["living", "bath"])), [
            ("playHere", {"output": "kitchen", "ifBusy": "refuse", "ref": "player"}),
            ("setRoutes", {"to": "living", "from": ["ref:player"]}),
            ("setRoutes", {"to": "bath", "from": ["ref:player"]})])
        self.assertIsInstance(router().join("kitchen", ["living"])[0], Change)


if __name__ == "__main__":
    unittest.main()
