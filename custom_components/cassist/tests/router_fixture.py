"""An engine with rooms, for tests of the runtime on a real Core."""

from unittest.mock import patch

from custom_components.cassist import _router_link, _router_runtime
from custom_components.cassist._router import Change
from custom_components.cassist._router_link import open_router
from custom_components.cassist.tests import runtime_fixture
from custom_components.cassist.tests.fake_router import LISTS, FakeRouter, example

KITCHEN = "out-kitchen"
PAUSE = [Change("transport", {"input": "in-player-1", "action": "pause"})]


class RouterCase(runtime_fixture.RuntimeCase):
    async def asyncSetUp(self):
        self.enterContext(patch.object(runtime_fixture, "FakeEngine", FakeRouter))
        # Confirm at once: the tests wait until everything is confirmed.
        self.enterContext(patch.object(_router_link, "CONFIRM_SECONDS", 0))
        await super().asyncSetUp()
        body = example("A player, a studio line, a bus, a group")
        self.engine.set(**{name: body[name] for name in LISTS})

    @staticmethod
    def make_runtime(*arguments):
        return _router_runtime.RouterRuntime(*arguments)

    async def open_link(self, credentials, events):
        self.links += 1
        return await open_router(credentials, events)

    async def news(self):
        """Somebody turns the volume in the kitchen."""
        await self.engine.show(outputs=[self.engine.lists["outputs"][KITCHEN] | {"volume": 7}])
