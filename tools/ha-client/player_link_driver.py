# SPDX-License-Identifier: Apache-2.0
"""The client for the old player protocol against a real engine, with synthetic data.

It was Home Assistant's own; Home Assistant now speaks the router API. Goes together
with the old player protocol of the engine.

Standard input has three lines: the code, the address and a view-only code, as an
owner reads them. Standard output has only the fixed words of STEPS, WAITED and the
last line. The other side acts after some of them: after "idle" the owner plays the
album, after "quiet" the engine restarts and keeps its pairings, and after
"restarted" the owner removes this pairing. The client must notice each by itself.
"""

import asyncio
from pathlib import Path
import signal
import sys

SEEK_MS = 3_600_000
LIMIT = 20
# Without a watch, the engine closes a silent connection after 60 seconds.
IDLE = 65
MANY = 1000
# At the 12 browse requests in a second that the link allows itself, the 32 pages
# below take 2 seconds or more. Without a pace they took 1 second against a fake
# engine. A slow machine can hide a missing pace here, but never fail a kept one.
PACED = 1.5
STEPS = ("code", "paired", "linked", "linked-again", "browsed", "many-pages", "playing",
         "paused", "sought", "resumed", "next", "stale", "stopped", "viewer", "idle",
         "woken", "quiet", "restarted")
DONE = "CASSIST_PLAYER_LINK_HA_OK"
# Printed when the engine asked to come again later, as it may just after a close.
WAITED = "waited"


class Store:
    def __init__(self):
        self.record = None

    async def save(self, credentials):
        require(self.record is None)
        self.record = credentials
        return "synthetic-handle"

    async def load(self, handle):
        return self.record if handle == "synthetic-handle" else None


class Events:
    """What the engine told by itself. Nothing here ever asks."""

    def __init__(self):
        self.shown = None
        self.ended = None
        self.gone = False
        self._news = asyncio.Event()

    def snapshot(self, snapshot):
        self.shown = snapshot
        self._news.set()

    def watch_ended(self, code):
        self.ended = code
        self._news.set()

    def lost(self):
        self.gone = True
        self._news.set()

    async def until(self, ready):
        async with asyncio.timeout(LIMIT):
            while not ready(self):
                self._news.clear()
                await self._news.wait()


def require(condition):
    if not condition:
        raise ValueError("unexpected behaviour")


def say(step):
    print(step, flush=True)


async def exercise(modules, code, address, view_only):
    client, handoff, link, types = modules

    async def connect(store, events):
        """Like Home Assistant: wait and try again only if the engine asks for it."""
        for _ in range(3):
            try:
                return await link.open_link(store.record, events)
            except client.Unavailable as error:
                if error.retry_after is None:
                    raise
                say(WAITED)
                await asyncio.sleep(max(2, error.retry_after) * 1.25)
        return await link.open_link(store.record, events)

    steps = iter(STEPS)

    def done():
        say(next(steps))

    offer = handoff.read_code(code)
    require(handoff.read_address(address) == offer.origin)
    done()

    store = Store()
    handle = await client.pair(offer.envelope, store)
    require(handle == "synthetic-handle" and store.record is not None)
    done()

    events = Events()
    player = await connect(store, events)
    first = await player.watch()
    require(first.state == "stopped" and first.control_allowed and first.track is None)
    done()

    # As after a restart of Home Assistant: the old connection must not be in the way.
    await player.close()
    require(not events.gone)
    events = Events()
    player = await connect(store, events)
    events.shown = await player.watch()
    done()

    root = await player.browse()
    require(root.title is None and [item.title for item in root.items] == ["album", "many"])
    album, many = root.items
    inside = await player.browse(album.id)
    require(inside.title == "album" and not inside.truncated and inside.next_cursor is None)
    require([(item.kind, item.title) for item in inside.items]
            == [("track", "1 first"), ("track", "2 second")])
    done()

    # 16 pages each time, and no pause between them: the link itself has to keep
    # the pace that the contract asks for. That all pages arrive does not show it,
    # because the link asks again once if the engine refuses. The time does.
    async def whole(folder):
        first = page = await player.browse(folder)
        items = list(first.items)
        while page.next_cursor is not None:
            page = await player.browse(first.id, page.next_cursor)
            require((page.id, page.title, page.truncated) == (first.id, first.title, False))
            items.extend(page.items)
        return first, items

    begun = asyncio.get_running_loop().time()
    first, items = await whole(many.id)
    require([item.title for item in items] == [f"{n:04}" for n in range(1, MANY + 1)])
    require(len({item.id for item in items}) == MANY)
    again, same = await whole(many.id)
    require(asyncio.get_running_loop().time() - begun >= PACED)
    require([item.id for item in same] == [item.id for item in items])
    # Another folder ends the cursors of this one.
    await player.browse(album.id)
    try:
        await player.browse(again.id, again.next_cursor)
        raise ValueError("an old cursor still works")
    except link.RequestFailed as error:
        require(error.code == "cursor_expired")
    done()

    async def command(kind, **fields):
        reply = await player.command(types.Command(kind, **fields))
        return reply.outcome, reply.code

    accepted = ("accepted", None)

    async def pause_beyond(position):
        """Steady progress causes no event, so only a pause tells the position."""
        for _ in range(5):
            await asyncio.sleep(1)
            require(await command("pause") == accepted)
            await events.until(lambda e: e.shown.state == "paused")
            if events.shown.track.position_ms > position:
                return
            require(await command("resume") == accepted)
            await events.until(lambda e: e.shown.state == "playing")
        raise ValueError("no progress")

    require(await command("play", id=album.id) == accepted)
    await events.until(lambda e: e.shown.state == "playing" and e.shown.track.title == "1 first")
    track, queue = events.shown.track, events.shown.queue
    require((queue.position, queue.length) == (1, 2))
    done()

    await pause_beyond(0)
    require(events.shown.track.position_ms < SEEK_MS)
    done()

    seek = {"position_ms": SEEK_MS, "track_instance": track.instance}
    require(await command("seek", **seek) == accepted)
    await events.until(lambda e: e.shown.track.position_ms >= SEEK_MS)
    require(events.shown.state == "paused")
    done()

    require(await command("resume") == accepted)
    await events.until(lambda e: e.shown.state == "playing")
    await pause_beyond(SEEK_MS)
    done()

    require(await command("next") == accepted)
    await events.until(lambda e: e.shown.track.title == "2 second")
    require(events.shown.track.instance > track.instance)
    done()

    require(await command("seek", **seek) == ("rejected", "stale_track"))
    done()

    require(await command("stop") == accepted)
    await events.until(lambda e: e.shown.state == "stopped")
    require(events.shown.track is None and events.ended is None and not events.gone)
    done()

    # Another device that may only look.
    offer = handoff.read_code(view_only)
    require(offer.pin == handoff.read_code(code).pin)
    looking = Store()
    await client.pair(offer.envelope, looking)
    seen = Events()
    viewer = await connect(looking, seen)
    seen.shown = await viewer.watch()
    require(seen.shown.state == "stopped" and not seen.shown.control_allowed)
    require([item.title for item in (await viewer.browse()).items] == ["album", "many"])
    for kind in ("pause", "stop"):
        reply = await viewer.command(types.Command(kind))
        require((reply.outcome, reply.code) == ("error", "forbidden"))
    done()

    # Neither connection carries a message for longer than the idle limit.
    await asyncio.sleep(IDLE)
    require(not (events.gone or events.ended or seen.gone or seen.ended))
    done()

    # The owner plays now. Nobody asked, and both are told.
    for device in (events, seen):
        await device.until(lambda e: e.shown.state == "playing")
        require(device.shown.track.title == "1 first")
    done()

    require(await command("stop") == accepted)
    for device in (events, seen):
        await device.until(lambda e: e.shown.state == "stopped")
    await viewer.close()
    require(not seen.gone)
    done()

    # The engine restarts. Whatever it answers meanwhile, it must not be a 401.
    await events.until(lambda e: e.gone)
    before = player.instance
    events = Events()
    async with asyncio.timeout(2 * LIMIT):
        while True:
            await asyncio.sleep(2)
            try:
                player = await link.open_link(store.record, events)
                break
            except client.Unavailable:
                pass
    events.shown = await player.watch()
    require(player.instance != before and events.shown.state == "stopped")
    try:
        await player.browse(album.id)
        raise ValueError("an old identifier still works")
    except link.RequestFailed as error:
        require(error.code == "not_found")
    require([item.title for item in (await player.browse()).items] == ["album", "many"])
    done()

    # Now the owner removes this device.
    await events.until(lambda e: e.gone)
    try:
        await link.open_link(store.record, Events())
    except client.ReauthenticationRequired:
        return
    raise ValueError("a removed device was let in")


def main():
    if len(sys.argv) != 2 or not sys.flags.isolated:
        raise ValueError("private isolated launch required")
    # Ends this process whatever hangs, so that it never outlives its test for long.
    signal.alarm(170)
    root = Path(sys.argv[1]).resolve(strict=True)
    if Path(__file__).resolve() != root / "tools/ha-client/player_link_driver.py":
        raise ValueError("driver checkout mismatch")
    sys.path.insert(0, str(root))
    sys.path.insert(0, str(root / "tools/ha-client"))
    import _player_link
    import _player_values
    from custom_components.cassist import client, handoff

    code, address, view_only = sys.stdin.read(4096).splitlines()
    asyncio.run(exercise((client, handoff, _player_link, _player_values), code, address, view_only))
    say(DONE)


if __name__ == "__main__":
    try:
        main()
    except BaseException as error:
        # The kind of the error and the lines of this file, but never its text,
        # which could hold a code, a token or a name.
        lines, trace = [], error.__traceback__
        while trace is not None:
            place = Path(trace.tb_frame.f_code.co_filename).name
            lines.append(f"{place}:{trace.tb_lineno}")
            trace = trace.tb_next
        print("failed", type(error).__name__, *lines, flush=True)
        raise SystemExit(1) from None
