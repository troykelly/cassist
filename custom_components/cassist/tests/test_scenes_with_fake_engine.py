"""The scenes with rooms, against the MADE-UP engine of tools/fake-engine.

This tries the scenes themselves, and Home Assistant against the rules of the API. It
is NOT the test with a real engine and never counts as one: nothing plays here.
"""

import hashlib
import threading
import time
import unittest
from types import MappingProxyType

from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from homeassistant.config_entries import ConfigEntry

from custom_components.cassist import client
from custom_components.cassist.const import DOMAIN
from custom_components.cassist.storage import PairingFile
from custom_components.cassist.tests.loopback_fixture import (
    b64,
    leaf,
    server_context,
    standard_key,
)
from custom_components.cassist.tests.router_scenes import Scenes
from custom_components.cassist.tests.test_router_rules import server


class FakeEngineScenes(Scenes, unittest.IsolatedAsyncioTestCase):
    KITCHEN, LIVING, LIVE = "Synthetic kitchen", "Synthetic living room", "Synthetic studio"

    async def begin(self):
        """It cannot pair a client and takes any token, so the pairing is written by hand."""
        key, self.model = standard_key(), server.Engine()
        self.fake = server.serve(self.model, 0)
        self.fake.socket = server_context(leaf(key, "127.0.0.1", False), key).wrap_socket(self.fake.socket, server_side=True)
        self.fake.tls = True
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.addCleanup(self.fake.server_close)
        self.addCleanup(self.fake.shutdown)
        pin = hashlib.sha256(key.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)).digest()
        handle = await PairingFile.get(self.hass).save(client.Credentials(
            client._origin(f"https://127.0.0.1:{self.fake.server_port}"), pin, b64(b"t" * 32), self.model.instance,
            int(time.time()) + 9999))
        await PairingFile.get(self.hass).set_flags(handle, watched=True)
        entry = ConfigEntry(
            data={"pairing": handle}, discovery_keys=MappingProxyType({}), domain=DOMAIN, minor_version=1, options={},
            source="user", subentries_data=None, title="Synthetic Cassist", unique_id=b64(pin), version=1)
        await self.hass.config_entries.async_add(entry)
        await self.hass.async_block_till_done()
        return entry

    async def cut(self):
        self.entry.runtime_data._link._messages.writer.transport.abort()


if __name__ == "__main__":
    unittest.main()
