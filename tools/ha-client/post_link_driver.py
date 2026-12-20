# SPDX-License-Identifier: Apache-2.0
"""Private synthetic foreground exercise; read a single envelope from stdin."""

import asyncio
from pathlib import Path
import sys


class Store:
    def __init__(self):
        self.record = None

    async def save(self, credentials):
        if self.record is not None:
            raise ValueError("duplicate save")
        self.record = credentials
        return "synthetic-handle"

    async def load(self, handle):
        return self.record if handle == "synthetic-handle" else None


async def exercise(client, envelope):
    store = Store()
    async with asyncio.timeout(14):
        handle = await client.pair(envelope, store)
        if handle != "synthetic-handle" or store.record is None:
            raise ValueError("pairing did not save")
        snapshot = await client.verify_capabilities(handle, store)
        features = dict(snapshot.features)
        if (snapshot.permission != "read"
                or any(features.get(name) != "unsupported" for name in (
                    "sessionControl", "seek", "presentationEvidence", "graphEditing"))
                or features.get("queueEditing") not in {"unsupported", "unavailable"}
                or (snapshot.max_sessions, snapshot.max_queue_entries) != (32, 128)
                or snapshot.graph_count != 0):
            raise ValueError("unexpected capability projection")


def main():
    if len(sys.argv) != 2 or not sys.flags.isolated:
        raise ValueError("private isolated launch required")
    # Only the caller's checkout supplies product modules; isolated mode
    # otherwise excludes the script directory, user site and PYTHONPATH.
    root = Path(sys.argv[1]).resolve(strict=True)
    if Path(__file__).resolve() != root / "tools/ha-client/post_link_driver.py":
        raise ValueError("driver checkout mismatch")
    sys.path.insert(0, str(root))
    from custom_components.cassist import client

    envelope = sys.stdin.buffer.read(1025)
    if not 1 <= len(envelope) <= 1024:
        raise ValueError("bounded synthetic handoff")
    asyncio.run(exercise(client, envelope))


if __name__ == "__main__":
    try:
        main()
    except BaseException:
        # A nonzero result is sufficient; never emit credentials, endpoint,
        # peer bytes, arbitrary exception text or chained tracebacks.
        raise SystemExit(1) from None
