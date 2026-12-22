"""The player link against the fake engine; no Home Assistant and no real engine."""

import asyncio
import json
import logging
import socket
import time
import traceback
import unittest
from dataclasses import replace
from unittest.mock import patch

from wsproto import events as ws

from custom_components.cassist import _player_link as module
from custom_components.cassist import client
from custom_components.cassist._local_transport import IdentityMismatch
from custom_components.cassist._player_link import open_link
from custom_components.cassist._player_types import (
    Command,
    NotNegotiated,
    PlayerState,
    Reply,
    RequestFailed,
)
from custom_components.cassist.tests.fake_engine import EXAMPLES, HOLD, FakeEngine
from custom_components.cassist.tests.loopback_fixture import b64

ROOT, FOLDER = "R" * 21 + "A", "F" * 21 + "A"
TRACK, CURSOR = "T" * 21 + "A", "C" * 21 + "A"
PLAY = Command("play", id=TRACK)
ACCEPTED = Reply("accepted")
UNKNOWN = Reply("unknown")


class Events:
    def __init__(self):
        self.snapshots = []
        self.ended = []
        self.losses = 0
        self.changed = asyncio.Event()

    def snapshot(self, snapshot):
        self.snapshots.append(snapshot)
        self.changed.set()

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


class PlayerLinkTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.engine = await self.enterAsyncContext(FakeEngine())
        self.events = Events()
        self.problems = []
        asyncio.get_running_loop().set_exception_handler(lambda _loop, context: self.problems.append(context))
        self.records = []
        handler = logging.Handler()
        handler.emit = lambda record: self.records.append(record.getMessage())
        logging.getLogger("custom_components.cassist").addHandler(handler)
        self.addCleanup(logging.getLogger("custom_components.cassist").removeHandler, handler)

    async def asyncTearDown(self):
        self.assertEqual(self.problems, [])
        self.assertEqual(self.records, [])

    async def link(self, *, watching=False):
        link = await open_link(self.engine.credentials(), self.events)
        self.addAsyncCleanup(link.close)
        if watching:
            await link.watch()
            await self.engine.settled()
        return link

    def snapshot(self, note="A bad file was skipped"):
        return self.engine.example("watchEvent", note)["snapshot"]

    async def fails(self, awaitable, code):
        with self.assertRaises(RequestFailed) as failure:
            await awaitable
        self.assertEqual(failure.exception.code, code)
        return failure.exception

    async def refused(self, error, credentials=None):
        credentials = credentials or self.engine.credentials()
        with self.assertRaises(error) as failure:
            await open_link(credentials, self.events)
        text = "".join(traceback.format_exception(failure.exception))
        for private in (credentials._token, self.engine.instance, self.engine.origin):
            self.assertNotIn(private, text)
        self.assertEqual(self.events.losses, 0)
        return failure.exception

    # Opening

    async def test_open_watch_and_follow(self):
        link = await self.link()
        self.assertEqual(link.instance, self.engine.instance)
        first = await link.watch()
        self.assertIs(first.state, PlayerState.STOPPED)
        self.assertLessEqual(abs(first.received - asyncio.get_running_loop().time()), 2)
        await self.engine.settled()
        for note in ("A bad file was skipped", "Playback failed; track and queue stay", "Folder ended; skips stay"):
            await self.engine.publish(self.snapshot(note))
            await self.engine.settled()
        self.assertEqual([s.state.value for s in self.events.snapshots], ["playing", "failed", "stopped"])
        self.assertEqual(self.events.losses, 0)

    async def test_pairing_with_the_code_gives_usable_credentials(self):
        class Store:
            async def save(self, credentials):
                self.credentials = credentials
                return "handle"

        store = Store()
        code = self.engine.code()
        await client.pair(client.base64.urlsafe_b64decode(code + "=" * (-len(code) % 4)), store)
        link = await open_link(store.credentials, self.events)
        self.addAsyncCleanup(link.close)
        await link.watch()
        self.assertEqual(self.engine.pairings, 1)

    async def test_kernel_notices_a_vanished_engine(self):
        link = await self.link()
        connection = link._messages.writer.get_extra_info("socket")
        for level, option, value in (
            (socket.SOL_SOCKET, socket.SO_KEEPALIVE, 1), (socket.IPPROTO_TCP, socket.TCP_KEEPIDLE, 15),
            (socket.IPPROTO_TCP, socket.TCP_KEEPINTVL, 5), (socket.IPPROTO_TCP, socket.TCP_KEEPCNT, 3),
            (socket.IPPROTO_TCP, socket.TCP_USER_TIMEOUT, 30_000),
        ):
            self.assertEqual(connection.getsockopt(level, option), value)

    async def test_nothing_is_offered_without_keepalive(self):
        with patch.object(module, "_watch_for_silence", return_value=False):
            await self.refused(NotNegotiated)
        self.assertEqual(self.engine.upgrades, 0)

    async def test_wrong_pin_sends_nothing(self):
        await self.refused(IdentityMismatch, self.engine.credentials(pin=b64(b"x" * 32)))
        self.assertEqual((self.engine.upgrades, self.engine.connections), (0, 0))

    async def test_missing_or_double_echo_is_not_negotiated(self):
        for mode in ("no_echo", "double_echo"):
            with self.subTest(mode=mode):
                self.engine.upgrade = mode
                await self.refused(NotNegotiated)
        self.engine.upgrade = "accept"
        for value in (b"2", b"", b"1, 1", b"01"):
            with self.subTest(value=value):
                self.engine.echo = value
                await self.refused(NotNegotiated)

    async def test_refusals(self):
        self.engine.upgrade = "401"
        await self.refused(client.ReauthenticationRequired)
        self.engine.retry_after = 7
        for mode in ("429", "503"):
            self.engine.upgrade = mode
            self.assertEqual((await self.refused(client.Unavailable)).retry_after, 7)
        self.assertEqual(self.engine.upgrades, 3)

    async def test_no_answer_and_no_server(self):
        self.engine.upgrade = "hang"
        with patch.object(module, "REQUEST_SECONDS", 0.2):
            self.assertIsNone((await self.refused(client.Unavailable)).retry_after)
        credentials = self.engine.credentials()
        self.engine._server.close()
        await self.refused(client.Unavailable, credentials)

    async def test_unusable_record_contacts_nobody(self):
        await self.refused(client.Unavailable, replace(self.engine.credentials(), _token="short"))
        self.assertEqual(self.engine.upgrades, 0)

    async def test_the_engine_decides_about_expiry(self):
        link = await open_link(replace(self.engine.credentials(), _expires=1), self.events)
        await link.close()

    async def test_new_instance_is_accepted(self):
        credentials = self.engine.credentials()
        await self.engine.restart()
        link = await open_link(credentials, self.events)
        self.addAsyncCleanup(link.close)
        self.assertEqual(link.instance, self.engine.instance)
        self.assertNotEqual(link.instance, credentials._instance)

    async def raw_server(self, reply):
        """A TLS peer with the right key that sends fixed bytes and closes."""
        async def accepted(reader, writer):
            if reply is not None:
                await reader.readuntil(b"\r\n\r\n")
                writer.write(reply)
                await writer.drain()
            writer.close()

        if reply is None:  # It closes in the middle of the TLS handshake.
            async def cut(reader, writer):
                await reader.read(1)
                writer.close()
            server = await asyncio.start_server(cut, "127.0.0.1", 0)
        else:
            server = await asyncio.start_server(accepted, "127.0.0.1", 0, ssl=self.engine._context)
        self.addCleanup(server.close)
        origin = client._origin(f"https://127.0.0.1:{server.sockets[0].getsockname()[1]}")
        return replace(self.engine.credentials(), _origin=origin)

    async def test_restart_during_handshake_or_refusal_is_a_lost_connection(self):
        from custom_components.cassist.tests.loopback_fixture import UPGRADE_UNAVAILABLE

        for reply in (None, b"", UPGRADE_UNAVAILABLE[:40], UPGRADE_UNAVAILABLE[:-5]):
            with self.subTest(reply=reply):
                await self.refused(client.Unavailable, await self.raw_server(reply))

    async def test_tls_end_of_file_is_not_a_wrong_identity(self):
        import ssl
        for error in (ssl.SSLEOFError(8, "x"), ssl.SSLZeroReturnError(6, "x")):
            with patch.object(asyncio, "open_connection", side_effect=error):
                await self.refused(client.Unavailable)
        with patch.object(asyncio, "open_connection", side_effect=ssl.SSLError(1, "x")):
            await self.refused(IdentityMismatch)

    async def test_broken_upgrade_and_hello(self):
        await self.refused(client.ProtocolFailure, await self.raw_server(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"))
        hello = {
            "type": "hello", "version": 1, "engineInstance": self.engine.instance,
            "connectionId": b64(b"c" * 16), "binding": "direct_tls", "maxInFlight": 4,
        }
        client._read_hello(json.dumps(hello).encode())
        for change in ({"maxInFlight": 1}, {"engineInstance": "x"}, {"engineInstance": None}, {"version": 2},
                       {"extra": 1}, {"binding": "remote_attested"}):
            async def send(connection, _value, change=change):
                text = json.dumps(hello | change)
                connection.writer.write(connection.wire.send(ws.TextMessage(data=text)))
            with self.subTest(change=change), patch(
                "custom_components.cassist.tests.fake_engine._Connection.send", send,
            ):
                await self.refused(client.ProtocolFailure)

    # Watching

    async def test_watch_again_closes_the_old_one(self):
        link = await self.link(watching=True)
        await self.engine.publish(self.snapshot())
        await self.engine.settled()
        again = await link.watch()
        self.assertIs(again.state, PlayerState.PLAYING)
        await self.engine.settled()
        self.assertEqual((self.events.ended, self.events.losses), ([], 0))

    async def test_watch_failures(self):
        self.engine.right = "none"
        link = await self.link()
        failure = await self.fails(link.watch(), "not_found")
        self.assertIsNone(failure.retry_after)
        self.engine.right = "control"
        with patch.object(self.engine, "_watch", lambda c, n, _b: self.engine._respond(c, n, {"code": "unavailable"})):
            failure = await self.fails(link.watch(), "unavailable")
        self.assertEqual(failure.retry_after, 1.0)
        await link.watch()  # The connection is still good.

    async def test_end_of_a_watch_keeps_the_connection(self):
        link = await self.link(watching=True)
        for number, code in enumerate(("resync_required", "unavailable", "not_found"), 1):
            await self.engine.end_watch(code)
            await self.events.until(lambda number=number: len(self.events.ended) == number)
            await link.watch()
            await self.engine.settled()
        self.assertEqual(self.events.ended, ["resync_required", "unavailable", "not_found"])
        self.assertEqual((await link.command(Command("pause"))), ACCEPTED)

    async def test_watch_that_ends_at_once(self):
        link = await self.link()
        real = self.engine._watch

        async def ending(connection, number, body):
            await real(connection, number, body)
            await self.engine.end_watch("unavailable")

        with patch.object(self.engine, "_watch", ending):
            task = asyncio.ensure_future(link.watch())
            # Both messages can arrive before or after the caller runs again.
            try:
                await task
            except RequestFailed as failure:
                self.assertEqual(failure.code, "unavailable")
                self.assertEqual(self.events.ended, [])
            else:
                await self.events.until(lambda: self.events.ended == ["unavailable"])

    async def test_duplicates_are_ignored_and_gaps_close(self):
        await self.link(watching=True)
        await self.engine.publish(self.snapshot())
        await self.engine.settled()
        watch = self.engine._connection().watch
        event = self.engine.example("watchEvent", "A bad file was skipped") | {"watchId": watch}
        await self.engine.send_raw(event)
        await self.engine.publish(self.snapshot("Folder ended; skips stay"))
        await self.engine.settled()
        self.assertEqual(len(self.events.snapshots), 2)
        await self.engine.send_raw(event | {"sequence": 4})
        await self.events.until(lambda: self.events.losses)
        self.assertEqual(len(self.events.snapshots), 2)

    async def test_events_of_a_closed_watch_are_ignored(self):
        link = await self.link(watching=True)
        old = self.engine._connection().watch
        await link.watch()
        await self.engine.settled()
        event = self.engine.example("watchEvent", "A bad file was skipped") | {"watchId": old}
        await self.engine.send_raw(event)
        await self.engine.send_raw({"type": "watchEnd", "watchId": old, "code": "unavailable"})
        await link.command(Command("next"))
        self.assertEqual((self.events.snapshots, self.events.ended, self.events.losses), ([], [], 0))

    async def test_snapshot_is_acknowledged_after_the_callback(self):
        await self.link(watching=True)
        seen = []
        real = self.events.snapshot
        self.events.snapshot = lambda s: (seen.append(self.engine._connection().waiting), real(s))
        await self.engine.publish(self.snapshot())
        await self.engine.settled()
        self.assertEqual(seen, [True])

    async def test_a_failing_callback_ends_the_link_without_its_text(self):
        await self.link(watching=True)

        def fail(_snapshot):
            raise RuntimeError("03 Synthetic tone")

        self.events.snapshot = fail
        await self.engine.publish(self.snapshot())
        await self.events.until(lambda: self.events.losses)
        self.assertEqual(self.records, ["The player connection stopped: RuntimeError"])
        self.records.clear()

    async def test_every_invalid_engine_example_closes_the_link(self):
        count = 0
        for name, group in EXAMPLES.items():
            if group["sender"] != "engine":
                continue
            for case in group["invalid"]:
                with self.subTest(name=name, note=case["note"]):
                    frame = self.engine.example(name, case["note"])
                    self.events = Events()
                    link = await self.link(watching=name in ("watchEvent", "watchEnd"))
                    if name in ("watchEvent", "watchEnd"):
                        if frame["watchId"] != "W":
                            frame["watchId"] = self.engine._connection().watch
                        await self.engine.send_raw(frame)
                    else:
                        method, request = {
                            "watchResult": ("_watch", link.watch),
                            "commandResult": ("_command", lambda link=link: link.command(Command("pause"))),
                            "browseResult": ("_browse", link.browse),
                        }[name]

                        async def reply(connection, number, _body, frame=frame):
                            await connection.send(frame | {"id": number})

                        with patch.object(self.engine, method, reply):
                            if name == "commandResult":
                                self.assertEqual(await request(), UNKNOWN)
                            else:
                                await self.fails(request(), "lost")
                    await self.events.until(lambda: self.events.losses)
                    self.assertEqual(self.events.snapshots, [])
                    await self.engine.until(lambda: not self.engine.connections)
                    count += 1
        self.assertGreaterEqual(count, 45)

    # Commands

    async def test_every_command_and_outcome(self):
        link = await self.link()
        sent = [
            PLAY, Command("seek", position_ms=90000, track_instance=7), Command("pause"), Command("resume"),
            Command("next"), Command("previous"), Command("stop"),
        ]
        for command in sent:
            self.assertEqual(await link.command(command), ACCEPTED)
        self.assertEqual(
            self.engine.commands, [case["frame"]["body"] for case in EXAMPLES["commandRequest"]["valid"]],
        )
        self.engine.answer(
            {"outcome": "rejected", "reason": "stale_track"}, {"outcome": "unknown"}, {"code": "deadline_exceeded"},
        )
        self.assertEqual(await link.command(PLAY), Reply("rejected", "stale_track"))
        self.assertEqual(await link.command(PLAY), UNKNOWN)
        self.assertEqual(await link.command(PLAY), Reply("error", "deadline_exceeded"))
        self.engine.right = "read"
        self.assertEqual(await link.command(PLAY), Reply("error", "forbidden"))

    async def test_values_that_cannot_be_sent(self):
        link = await self.link()
        self.assertEqual(await link.command(Command("play", id="../x")), Reply("rejected", "not_found"))
        await self.fails(link.browse("../x"), "not_found")
        with self.assertRaises(ValueError):
            await link.command(Command("play"))
        self.assertEqual(self.engine.commands, [])

    async def test_silence_is_unknown_and_a_late_reply_is_ignored(self):
        link = await self.link()
        self.engine.answer(HOLD)
        with patch.object(module, "REQUEST_SECONDS", 0.1):
            self.assertEqual(await link.command(PLAY), UNKNOWN)
        await self.engine.release()
        self.assertEqual(await link.command(Command("next")), ACCEPTED)
        self.assertEqual(self.events.losses, 0)
        self.assertEqual([c["kind"] for c in self.engine.commands], ["play", "next"])

    async def test_lost_connection_is_unknown_then_not_sent(self):
        link = await self.link(watching=True)
        self.engine.answer(HOLD)
        task = asyncio.ensure_future(link.command(PLAY))
        await self.engine.until(lambda: self.engine.commands)
        await self.engine.drop()
        self.assertEqual(await task, UNKNOWN)
        self.assertEqual(self.events.losses, 1)
        self.assertEqual(await link.command(PLAY), Reply("not_sent"))
        await self.fails(link.watch(), "lost")
        await self.fails(link.browse(), "lost")
        self.assertEqual((len(self.engine.commands), self.engine.upgrades), (1, 1))

    async def test_stop_overtakes_a_waiting_play(self):
        link = await self.link()
        self.engine.answer(HOLD)
        play = asyncio.ensure_future(link.command(PLAY))
        await self.engine.until(lambda: self.engine.commands)
        self.assertEqual(await link.command(Command("stop")), ACCEPTED)
        self.assertEqual(await play, Reply("error", "cancelled"))

    async def test_a_second_command_is_a_mistake(self):
        link = await self.link()
        self.engine.answer(HOLD)
        play = asyncio.ensure_future(link.command(PLAY))
        await self.engine.until(lambda: self.engine.commands)
        with self.assertRaises(RuntimeError):
            await link.command(Command("pause"))
        await self.engine.release()
        self.assertEqual(await play, ACCEPTED)

    async def test_cancelled_caller_leaves_the_command_pending(self):
        link = await self.link()
        self.engine.answer(HOLD)
        play = asyncio.ensure_future(link.command(PLAY))
        await self.engine.until(lambda: self.engine.commands)
        play.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await play
        self.assertEqual(await link.command(Command("next")), Reply("error", "rate_limited"))
        await self.engine.release()
        await link.browse()  # Its reply comes after the one just released.
        self.assertEqual(await link.command(Command("next")), ACCEPTED)
        self.assertEqual([c["kind"] for c in self.engine.commands], ["play", "next"])

    # Browsing

    async def test_browse_pages(self):
        link = await self.link()
        first = await link.browse()
        self.assertEqual((first.id, first.title, len(first.items)), (ROOT, None, 2))
        last = await link.browse(first.id, first.next_cursor)
        self.assertEqual((last.next_cursor, len(last.items)), (None, 1))
        self.assertEqual((await link.browse(FOLDER)).title, "Synthetic album")
        await self.fails(link.browse(first.id, first.next_cursor), "cursor_expired")
        await self.fails(link.browse(TRACK), "not_found")

    async def test_browse_and_watch_beside_a_command(self):
        link = await self.link()
        self.engine.answer(HOLD)
        play = asyncio.ensure_future(link.command(PLAY))
        await self.engine.until(lambda: self.engine.commands)
        await asyncio.gather(link.watch(), link.browse(), link.command(Command("stop")))
        self.assertEqual(await play, Reply("error", "cancelled"))

    async def test_slow_browse(self):
        self.engine.folders[None] = [None]
        link = await self.link()
        with patch.object(module, "REQUEST_SECONDS", 0.1):
            await self.fails(link.browse(), "deadline_exceeded")
        self.assertEqual((await link.browse(FOLDER)).items, ())

    async def test_watch_without_an_answer_ends_the_connection(self):
        link = await self.link()

        async def silent(*_):
            pass

        with patch.object(self.engine, "_watch", silent), patch.object(module, "REQUEST_SECONDS", 0.1):
            await self.fails(link.watch(), "lost")
        self.assertEqual(self.events.losses, 1)

    async def test_cancelled_watch_leaves_none_behind(self):
        link = await self.link()
        task = asyncio.ensure_future(link.watch())
        await asyncio.sleep(0)
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await task
        await link.browse()
        await self.engine.until(lambda: not self.engine.watching)
        await link.watch()
        await self.engine.settled()

    # Bytes and memory

    async def test_other_frames(self):
        link = await self.link(watching=True)
        connection = self.engine._connection()
        connection.writer.write(connection.wire.send(ws.Ping(payload=b"x")))
        self.assertEqual(await link.command(Command("pause")), ACCEPTED)
        connection.writer.write(connection.wire.send(ws.BytesMessage(data=b"x")))
        await self.events.until(lambda: self.events.losses)

    async def test_message_limits(self):
        for text in ("x" * (68 * 1024 + 1), '{"type":"result"}', "[]", json.dumps({"type": "result", "id": 1, "body": {}})):
            with self.subTest(size=len(text)):
                self.events = Events()
                await self.link()
                await self.engine.send_raw(text)
                await self.events.until(lambda: self.events.losses)

    async def test_fragments_are_joined_but_bounded(self):
        link = await self.link()
        connection = self.engine._connection()

        async def fragments(_connection, number, body, *, end=True):
            text = json.dumps({"type": "result", "id": number, "body": {"outcome": "accepted"}})
            for character in text:
                connection.writer.write(connection.wire.send(ws.TextMessage(data=character, message_finished=False)))
            if end:
                connection.writer.write(connection.wire.send(ws.TextMessage(data="")))

        with patch.object(self.engine, "_command", fragments):
            self.assertEqual(await link.command(PLAY), ACCEPTED)

        async def endless(*_):
            empty = connection.wire.send(ws.TextMessage(data="", message_finished=False))
            empty += connection.wire.send(ws.TextMessage(data="", message_finished=False)) * 50_000
            connection.writer.write(empty)

        with patch.object(self.engine, "_command", endless):
            self.assertEqual(await link.command(PLAY), UNKNOWN)
        self.assertEqual(self.events.losses, 1)

    async def test_exact_size_and_fragment_limits(self):
        body = {"outcome": "accepted"}
        for size, pieces, outcome in (
            (68 * 1024, 1, ACCEPTED), (68 * 1024 + 1, 1, UNKNOWN), (600, 512, ACCEPTED), (600, 513, UNKNOWN),
        ):
            async def reply(connection, number, _body, size=size, pieces=pieces):
                text = json.dumps({"type": "result", "id": number, "body": body}).ljust(size)
                parts = [*text[:pieces - 1], text[pieces - 1:]]
                connection.writer.write(b"".join(
                    connection.wire.send(ws.TextMessage(data=part, message_finished=index == pieces))
                    for index, part in enumerate(parts, 1)
                ))
                await connection.writer.drain()

            with self.subTest(size=size, pieces=pieces), patch.object(self.engine, "_command", reply):
                link = await self.link()
                self.assertEqual(await link.command(PLAY), outcome)
                await link.close()
                await self.engine.until(lambda: not self.engine.connections)

    async def test_unfinished_message_has_a_deadline(self):
        with patch.object(module, "REQUEST_SECONDS", 0.2):
            await self.link()
            connection = self.engine._connection()
            connection.writer.write(connection.wire.send(ws.TextMessage(data="{", message_finished=False)))
            await self.events.until(lambda: self.events.losses)

    async def test_an_idle_link_sends_nothing(self):
        link = await self.link(watching=True)
        with patch.object(link._messages.writer.transport, "write", side_effect=AssertionError):
            await asyncio.sleep(0.3)
        self.assertEqual(self.events.losses, 0)
        self.assertEqual(link._requests, {})

    # Closing

    async def test_close(self):
        link = await self.link(watching=True)
        self.engine.answer(HOLD)
        play = asyncio.ensure_future(link.command(PLAY))
        await self.engine.until(lambda: self.engine.commands)
        started = time.monotonic()
        await link.close()
        self.assertLess(time.monotonic() - started, 1)
        self.assertEqual(await play, UNKNOWN)
        await self.engine.until(lambda: not self.engine.connections)
        await link.close()
        self.assertEqual(await link.command(PLAY), Reply("not_sent"))
        self.assertEqual(self.events.losses, 0)
        self.assertTrue(link._task.done())

    async def test_close_after_a_loss(self):
        link = await self.link(watching=True)
        await self.engine.drop()
        await self.events.until(lambda: self.events.losses)
        await link.close()
        self.assertEqual(self.events.losses, 1)

    async def test_one_controller_has_one_connection(self):
        credentials = self.engine.credentials()
        link = await open_link(credentials, self.events)
        self.addAsyncCleanup(link.close)
        await self.refused(client.Unavailable, credentials)
        await link.close()
        await self.engine.until(lambda: not self.engine.connections)
        await (await open_link(credentials, self.events)).close()

    async def test_no_secret_in_any_repr(self):
        link = await self.link(watching=True)
        await self.engine.publish(self.snapshot())
        await self.engine.settled()
        texts = repr((
            link, link._messages, link._watch, link._requests, self.events.snapshots,
            await link.browse(), PLAY, self.engine.credentials(),
        ))
        for private in ("tone", "Synthetic", TRACK, FOLDER, ROOT, CURSOR, self.engine._connection().watch):
            self.assertNotIn(private, texts)


class FakeEngineTest(unittest.IsolatedAsyncioTestCase):
    """The fake refuses what the contract refuses; otherwise it could hide faults."""

    async def fault(self, *frames):
        engine = FakeEngine()
        with self.assertRaisesRegex(AssertionError, "broke the contract"):
            async with engine:
                link = await open_link(engine.credentials(), Events())
                try:
                    for frame in frames:
                        link._send(frame if isinstance(frame, str) else json.dumps(frame))
                    await engine.until(lambda: engine.faults)
                finally:
                    await link.close()
        return engine

    async def test_faults(self):
        request = {"type": "request", "id": 5, "op": "localplayer.command", "timeoutMs": 5000, "body": {"kind": "pause"}}
        watch = {"type": "request", "id": 5, "op": "localplayer.watch", "timeoutMs": 5000, "body": {}}
        await self.fault(request, request)
        await self.fault(request | {"timeoutMs": 5001})
        await self.fault({"type": "cancel", "id": 5})
        await self.fault({"type": "watchAck", "watchId": TRACK, "sequence": 0})
        await self.fault(watch, {"type": "watchClose", "watchId": TRACK})
        for name, group in EXAMPLES.items():
            for case in group["invalid"] if group["sender"] == "client" else ():
                with self.subTest(name=name, note=case["note"]):
                    await self.fault(case["frame"])

    async def test_missing_acknowledgement(self):
        engine = FakeEngine()
        engine.acknowledge_seconds = 0.05
        events = Events()
        with self.assertRaisesRegex(AssertionError, "not acknowledged"):
            async with engine:
                link = await open_link(engine.credentials(), events)
                await link.watch()
                await engine.settled()
                with patch.object(link, "_send", return_value=True):
                    await engine.publish(engine.example("watchEvent", "A bad file was skipped")["snapshot"])
                    await events.until(lambda: events.ended == ["resync_required"])
                await link.close()

    async def test_only_one_command_at_a_time(self):
        async with FakeEngine() as engine:
            link = await open_link(engine.credentials(), Events())
            engine.answer(HOLD)
            play = asyncio.ensure_future(link.command(PLAY))
            await engine.until(lambda: engine.commands)
            link._slots.clear()
            self.assertEqual(await link.command(Command("next")), Reply("error", "rate_limited"))
            link._slots["command"] = next(iter(link._requests.values()))
            await engine.release()
            self.assertEqual(await play, ACCEPTED)
            await link.close()


if __name__ == "__main__":
    unittest.main()
