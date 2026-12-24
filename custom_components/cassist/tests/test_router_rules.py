"""Rooms and their buttons against the shared fake engine, which keeps the rules of the router.

``tools/fake-engine`` finds the players, routes, and joins; ``fake_router.py`` only
answers. Neither is the real engine.
"""

import asyncio
import hashlib
import importlib.util
import sys
import threading
import time
import unittest
from pathlib import Path

from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

from custom_components.cassist import client
from custom_components.cassist._router import Router
from custom_components.cassist._router_link import Action, open_router
from custom_components.cassist._router_reader import Reader
from custom_components.cassist._router_wire import Done
from custom_components.cassist.tests.loopback_fixture import (
    b64,
    leaf,
    server_context,
    standard_key,
)

TOOL = Path(__file__).resolve().parents[3] / "tools/fake-engine"


def load():
    """Its modules import each other by plain names. Leave no trace of that."""
    names = ("schema", "model", "server")
    before = {name: sys.modules.pop(name, None) for name in names}
    sys.path.insert(0, str(TOOL))
    try:
        spec = importlib.util.spec_from_file_location("server", TOOL / "server.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module
    finally:
        sys.path.remove(str(TOOL))
        for name in names:
            sys.modules.pop(name, None)
            if before[name] is not None:
                sys.modules[name] = before[name]


server = load()


class RouterRulesTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        key = standard_key()
        self.model = server.Engine()
        self.fake = server.serve(self.model, 0)
        self.fake.socket = server_context(leaf(key, "127.0.0.1", False), key).wrap_socket(self.fake.socket, server_side=True)
        self.fake.tls = True
        thread = threading.Thread(target=self.fake.serve_forever, daemon=True)
        thread.start()
        spki = key.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)
        self.link = await open_router(client.Credentials(
            client._origin(f"https://127.0.0.1:{self.fake.server_port}"), hashlib.sha256(spki).digest(),
            b64(b"t" * 32), self.model.instance, int(time.time()) + 9999), self)
        self.router, self.news, self.losses = Router(), asyncio.Event(), 0
        self.router.begin()
        self.reader = Reader()
        self.part(await self.link.watch(self.reader))
        await self.until(lambda: self.router.lists.outputs)

    async def asyncTearDown(self):
        await self.link.close()
        await asyncio.to_thread(self.fake.shutdown)
        self.fake.server_close()
        self.assertEqual((self.losses, self.link.malformed), (0, False))

    def part(self, part):
        self.router.take(part.changed, part.removed, more=part.more)
        self.news.set()

    def watch_ended(self, code):
        raise AssertionError(code)

    def lost(self):
        self.losses += 1

    async def until(self, condition):
        async with asyncio.timeout(5):
            while not condition():
                self.news.clear()
                await self.news.wait()

    async def do(self, changes, **rooms):
        """Send it, and wait until each room shows (name of the source, playing, rooms together)."""
        done = await self.link.send(Action.of(changes, self.link))
        self.assertTrue(getattr(done, "changed", False), done)

        def shown(id):
            room = self.router.room(f"out-{id}")
            return room.source and room.source.name.removeprefix("Synthetic "), room.playing, len(room.together)

        try:
            await self.until(lambda: all(shown(id) == wanted for id, wanted in rooms.items()))
        except TimeoutError:
            self.assertEqual({id: shown(id) for id in rooms}, rooms)

    async def test_an_evening_in_two_rooms(self):
        router, kitchen, living = self.router, "out-kitchen", "out-living"
        source = {"id": (await self.link.browse()).items[0].id}
        first, second = "kitchen player", "kitchen player 2"
        await self.do(router.join(kitchen, [living]), kitchen=(first, False, 2), living=(first, False, 2))
        await self.do(router.play(living, source), kitchen=(first, True, 2), living=(first, True, 2))
        await self.do(router.press(kitchen, "pause"), kitchen=(first, False, 2), living=(first, False, 2))
        await self.do(router.press(living, "resume"), kitchen=(first, True, 2), living=(first, True, 2))
        await self.do(router.leave(kitchen), kitchen=(None, False, 1), living=(first, True, 1))
        await self.do(router.play(kitchen, source), kitchen=(second, True, 1), living=(first, True, 1))
        await self.do(router.choose(kitchen, "in-studio"), kitchen=("studio", True, 1), living=(first, True, 1))
        await self.do(router.stop(kitchen), kitchen=(None, False, 1), living=(first, True, 1))
        # What was heard here before is paused and kept, so that nobody loses the place in a book.
        third = "kitchen player 3"
        await self.do(router.play(kitchen, source), kitchen=(third, True, 1), living=(first, True, 1))
        await self.do(router.stop(living), kitchen=(third, True, 1), living=(first, False, 1))
        states = {one.name.removeprefix("Synthetic "): one.state for one in router.lists.inputs.values() if one.player}
        self.assertEqual(states, {first: "stopped", second: "paused", third: "playing"})
        # A stopped one is used again: there is no fourth.
        await self.do(router.stop(kitchen), kitchen=(third, False, 1))
        await self.do(router.choose(kitchen, "in-studio"), kitchen=("studio", True, 1))
        await self.do(router.play(kitchen, source), kitchen=(third, True, 1))

    async def test_joining_takes_a_room_from_what_it_plays(self):
        router, source = self.router, {"id": (await self.link.browse()).items[0].id}
        await self.do(router.play("out-kitchen", source), kitchen=("kitchen player", True, 1))
        await self.do(router.choose("out-living", "in-studio"), living=("studio", True, 1))
        await self.do(router.join("out-living", ["out-kitchen"]), kitchen=("studio", True, 2), living=("studio", True, 2))
        # Stop on a live input only leaves this room.
        await self.do(router.stop("out-living"), kitchen=("studio", True, 1), living=(None, False, 1))

    async def test_the_doorbell_pauses_a_room_whatever_is_there(self):
        router, kitchen, source = self.router, "out-kitchen", {"id": (await self.link.browse()).items[0].id}

        async def pause():
            return await self.link.send(Action.of(router.pause(kitchen), self.link))

        self.assertEqual(await pause(), Done(False))  # a silent room is no error
        # The player of this room is made in the same moment; our lists do not show it yet.
        play = asyncio.ensure_future(self.link.send(Action.of(router.play(kitchen, source), self.link)))
        await asyncio.sleep(0)
        paused = await pause()
        self.assertEqual((getattr(await play, "changed", None), getattr(paused, "changed", None)), (True, True))
        await self.until(lambda: (room := router.room(kitchen)).player and room.player.state == "paused")
        self.assertEqual(await pause(), Done(False))
        await self.do(router.choose(kitchen, "in-studio"), kitchen=("studio", True, 1))
        self.assertEqual((await pause()).code, "unsupported")

    async def test_a_speaker_that_somebody_else_uses(self):
        source = {"id": (await self.link.browse()).items[0].id}
        self.model.pretend("out-kitchen", other_app=True)
        refused = await self.link.send(Action.of(self.router.play("out-kitchen", source), self.link))
        self.assertEqual(refused.code, "output_in_use")


if __name__ == "__main__":
    unittest.main()
