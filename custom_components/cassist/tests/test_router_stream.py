"""The stream below the router: opening, frames, limits, deadlines and the end; no Home Assistant."""

import asyncio
import json
import logging
import socket
import struct
import sys
import time
import traceback
import unittest
from dataclasses import replace
from unittest.mock import Mock, patch

from wsproto import ConnectionType
from wsproto import events as ws
from wsproto.connection import Connection

from custom_components.cassist import _stream as module
from custom_components.cassist import client
from custom_components.cassist._local_transport import IdentityMismatch
from custom_components.cassist._player_types import (
    NotNegotiated,
    RequestFailed,
)
from custom_components.cassist._router_link import Action, open_router
from custom_components.cassist._router_reader import Reader
from custom_components.cassist._router_wire import Done, Refusal
from custom_components.cassist.tests import fake_engine
from custom_components.cassist.tests.fake_engine import HOLD
from custom_components.cassist.tests.fake_router import LISTS, FakeRouter, example
from custom_components.cassist.tests.loopback_fixture import b64

ACCEPTED, LOST = Done(True), Refusal("lost")


def late(number):
    """An answer that nobody waits for."""
    return {"type": "error", "id": number, **FakeRouter._error(None, "cancelled")}


def act(link, action):
    return Action("transport", {"input": "in-player-1", "action": action}, link.instance, link.way)



class Events:
    def __init__(self):
        self.parts = []
        self.ended = []
        self.losses = 0
        self.changed = asyncio.Event()

    def part(self, part):
        self.parts.append(part)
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




class RouterStreamTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.enterContext(patch("custom_components.cassist._router_link.CONFIRM_SECONDS", 0))
        self.engine = await self.enterAsyncContext(FakeRouter())
        body = example("A player, a studio line, a bus, a group")
        self.engine.set(**{name: body[name] for name in LISTS})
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
        link = await open_router(self.engine.credentials(), self.events)
        self.addAsyncCleanup(link.close)
        if watching:
            await link.watch(Reader())
            await self.engine.settled()
        return link

    async def fails(self, awaitable, code):
        with self.assertRaises(RequestFailed) as failure:
            await awaitable
        self.assertEqual(failure.exception.code, code)
        return failure.exception

    async def refused(self, error, credentials=None):
        credentials = credentials or self.engine.credentials()
        with self.assertRaises(error) as failure:
            await open_router(credentials, self.events)
        text = "".join(traceback.format_exception(failure.exception))
        for private in (credentials._token, self.engine.instance, self.engine.origin):
            self.assertNotIn(private, text)
        self.assertEqual(self.events.losses, 0)
        return failure.exception

    async def news(self):
        """Somebody turns a volume."""
        self.turned = getattr(self, "turned", 0) % 100 + 1
        await self.engine.show(outputs=[self.engine.lists["outputs"]["out-kitchen"] | {"volume": self.turned}])

    # Opening

    async def test_pairing_with_the_code_gives_usable_credentials(self):
        class Store:
            async def save(self, credentials):
                self.credentials = credentials
                return "handle"

        store = Store()
        code = self.engine.code()
        await client.pair(client.base64.urlsafe_b64decode(code + "=" * (-len(code) % 4)), store)
        link = await open_router(store.credentials, self.events)
        self.addAsyncCleanup(link.close)
        await link.watch(Reader())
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
        link = await open_router(replace(self.engine.credentials(), _expires=1), self.events)
        await link.close()

    async def test_new_instance_is_accepted(self):
        credentials = self.engine.credentials()
        await self.engine.restart()
        link = await open_router(credentials, self.events)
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

    async def test_whoever_hangs_up_or_says_nothing_before_tls_is_tried_again(self):
        """Never a wrong identity: that would stop everything until a person comes."""
        done = asyncio.Event()

        async def hang_up(_reader, writer):
            writer.close()

        async def reset(_reader, writer):
            writer.transport.get_extra_info("socket").setsockopt(
                socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
            writer.transport.abort()

        async def say_nothing(_reader, writer):
            await done.wait()
            writer.close()

        for answer in (hang_up, reset, say_nothing):
            done.clear()
            server = await asyncio.start_server(answer, "127.0.0.1", 0)
            origin = client._origin(f"https://127.0.0.1:{server.sockets[0].getsockname()[1]}")
            with self.subTest(answer.__name__), patch.object(module, "REQUEST_SECONDS", 0.3):
                await self.refused(client.Unavailable, replace(self.engine.credentials(), _origin=origin))
            done.set()
            server.close()

    async def test_tls_end_of_file_is_not_a_wrong_identity(self):
        import ssl
        for error in (ssl.SSLEOFError(8, "x"), ssl.SSLZeroReturnError(6, "x")):
            with patch.object(asyncio, "open_connection", side_effect=error):
                await self.refused(client.Unavailable)
        with patch.object(asyncio, "open_connection", side_effect=ssl.SSLError(1, "x")):
            await self.refused(IdentityMismatch)

    async def alerting(self, level, code):
        """A peer that answers the TLS hello with one alert."""
        async def alert(reader, writer):
            await reader.read(4096)
            writer.write(bytes([21, 3, 3, 0, 2, level, code]))
            await writer.drain()
            writer.close()

        server = await asyncio.start_server(alert, "127.0.0.1", 0)
        self.addCleanup(server.close)
        origin = client._origin(f"https://127.0.0.1:{server.sockets[0].getsockname()[1]}")
        return replace(self.engine.credentials(), _origin=origin)

    async def test_alert_before_a_certificate_is_a_lost_connection(self):
        # close_notify, unexpected_message, handshake_failure, internal_error,
        # user_canceled, the oddly named ones, and two that have no name.
        for level, code in ((1, 0), (2, 0), (2, 10), (2, 40), (2, 80), (2, 90), (2, 110), (2, 112), (2, 113),
                            (2, 116), (2, 120), (2, 255)):
            nameless = level == 2 and code in (0, 255)
            expected = IdentityMismatch if nameless and sys.version_info < (3, 14) else client.Unavailable
            with self.subTest(level=level, code=code):
                await self.refused(expected, await self.alerting(level, code))

    async def test_our_own_tls_failures_stay_a_wrong_identity(self):
        import ssl
        # A peer that does not prove its key, or that speaks no TLS we accept.
        for number, reason in ((123, "BAD_SIGNATURE"), (267, "WRONG_VERSION_NUMBER"), (258, "UNSUPPORTED_PROTOCOL"),
                               (134, "CERTIFICATE_VERIFY_FAILED"), (0, "NOT_SSLV3_ALERT_CLOSE_NOTIFY")):
            error = ssl.SSLError(1, "x")
            error.reason = reason
            with self.subTest(reason=reason, number=number), patch.object(
                asyncio, "open_connection", side_effect=error,
            ):
                await self.refused(IdentityMismatch)
        for number in (999, 1256):
            error = ssl.SSLError(1, f"[SSL] unknown error (0x{0xA000000 + number:x}) (_ssl.c:1)")
            with patch.object(asyncio, "open_connection", side_effect=error):
                await self.refused(IdentityMismatch)

        async def not_tls(reader, writer):
            await reader.read(4096)
            writer.write(b"HTTP/1.1 400 Bad Request\r\n\r\n")
            await writer.drain()
            await reader.read(1)
            writer.close()

        server = await asyncio.start_server(not_tls, "127.0.0.1", 0)
        self.addCleanup(server.close)
        origin = client._origin(f"https://127.0.0.1:{server.sockets[0].getsockname()[1]}")
        await self.refused(IdentityMismatch, replace(self.engine.credentials(), _origin=origin))

    async def test_a_failed_opening_leaves_no_connection(self):
        writers = []
        real = module.open_pinned

        async def opened(*arguments):
            reader, writer = await real(*arguments)
            writers.append(writer)
            return reader, writer

        with patch.object(module, "open_pinned", opened):
            for mode, error in (("accept", NotNegotiated), ("401", client.ReauthenticationRequired)):
                self.engine.upgrade, self.engine.is_router = mode, False
                await self.refused(error)
                self.assertTrue(writers[-1].transport.is_closing())
        self.assertEqual(len(writers), 2)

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

    async def test_end_of_a_watch_keeps_the_connection(self):
        link = await self.link(watching=True)
        for number, code in enumerate(("resync_required", "unavailable", "not_found"), 1):
            await self.engine.end_watch(code)
            await self.events.until(lambda number=number: len(self.events.ended) == number)
            await link.watch(Reader())
            await self.engine.settled()
        self.assertEqual(self.events.ended, ["resync_required", "unavailable", "not_found"])
        self.assertEqual((await link.send(act(link, "pause"))), ACCEPTED)

    async def test_a_failing_callback_ends_the_link_without_its_text(self):
        await self.link(watching=True)

        def fail(_snapshot):
            raise RuntimeError("03 Synthetic tone")

        self.events.part = fail
        await self.news()
        await self.events.until(lambda: self.events.losses)
        self.assertEqual(self.records, ["The player connection stopped: RuntimeError"])
        self.records.clear()

    # Commands

    async def test_silence_is_unknown_and_a_late_reply_is_ignored(self):
        link = await self.link()
        self.engine.answer(HOLD)
        with patch.object(module, "REQUEST_SECONDS", 0.1):
            self.assertEqual(await link.send(act(link, "play")), LOST)
        await self.engine.release()
        self.assertEqual(await link.send(act(link, "next")), ACCEPTED)
        self.assertEqual(self.events.losses, 0)
        self.assertEqual([body["action"] for _, body in self.engine.requests], ["play", "next"])

    async def test_lost_connection_is_unknown_then_not_sent(self):
        link = await self.link(watching=True)
        self.engine.answer(HOLD)
        task = asyncio.ensure_future(link.send(act(link, "play")))
        await self.engine.until(lambda: self.engine.requests)
        await self.engine.drop()
        self.assertEqual(await task, LOST)
        self.assertEqual(self.events.losses, 1)
        self.assertEqual(await link.send(act(link, "play")), LOST)
        self.assertEqual(await link.watch(Reader()), LOST)
        self.assertEqual(await link.browse(), LOST)
        self.assertEqual((len(self.engine.requests), self.engine.upgrades), (1, 1))

    # Browsing

    # Pace

    async def test_no_pong_above_the_limit(self):
        link = await self.link()
        for _ in range(module.PACE_MESSAGES):
            await link.send(act(link, "next"))
        for _ in range(module.MAX_MESSAGES - module.PACE_MESSAGES):
            await link.send(act(link, "stop"))
        with patch.object(link._messages.pace, "sent") as sent:
            self.pings(1)
            self.assertEqual(await link.send(act(link, "stop")), ACCEPTED)
        self.assertEqual(sent.call_count, 1)  # the stop, and no pong
        self.assertEqual(self.events.losses, 0)

    async def test_pongs_count_too(self):
        link = await self.link()
        self.pings(3)
        await link.send(act(link, "next"))
        self.assertEqual(len(link._messages.pace._messages), 4)

    def test_pace_in_every_sliding_second(self):
        for others in (0, 1, 3):  # other messages after each browse
            clock = Mock(return_value=0.0)
            pace = module._Pace(clock)
            browses, messages = [], []
            for step in range(200):
                clock.return_value += pace.browse_delay()
                self.assertEqual(pace.browse_delay(), 0)
                pace.sent()
                pace.browsed()
                browses.append(clock())
                messages.append(clock())
                for _ in range(others):
                    clock.return_value += 0.001 * (step % 3)
                    pace.sent()
                    messages.append(clock())
            with self.subTest(others=others):
                for start in browses:
                    self.assertLessEqual(sum(start <= at < start + 1 - 1e-9 for at in browses), 12)
                for start in messages:
                    # What follows a browse at once was never held back.
                    self.assertLessEqual(sum(start <= at < start + 1 - 1e-9 for at in messages), module.PACE_MESSAGES + others)
                # Not slower than it has to be.
                self.assertLess(clock(), 200 / min(12, module.PACE_MESSAGES / (1 + others)) + 2)

    # Bytes and memory

    async def test_other_frames(self):
        link = await self.link(watching=True)
        connection = self.engine._connection()
        connection.writer.write(connection.wire.send(ws.Ping(payload=b"x")))
        self.assertEqual(await link.send(act(link, "pause")), ACCEPTED)
        connection.writer.write(connection.wire.send(ws.BytesMessage(data=b"x")))
        await self.events.until(lambda: self.events.losses)

    async def test_message_limits(self):
        for text in ("x" * (64 * 1024 + 1), '{"type":"result"}', "[]", json.dumps({"type": "result", "id": 1, "body": {}})):
            with self.subTest(size=len(text)):
                self.events = Events()
                await self.link()
                await self.engine.send_raw(text)
                await self.events.until(lambda: self.events.losses)

    async def test_fragments_are_joined_but_bounded(self):
        link = await self.link()
        connection = self.engine._connection()

        async def fragments(_connection, number, _operation, _body, *, end=True):
            text = json.dumps({"type": "result", "id": number, "body": {"accepted": True, "changed": True}})
            for character in text:
                connection.writer.write(connection.wire.send(ws.TextMessage(data=character, message_finished=False)))
            if end:
                connection.writer.write(connection.wire.send(ws.TextMessage(data="")))

        with patch.object(self.engine, "_act", fragments):
            self.assertEqual(await link.send(act(link, "play")), ACCEPTED)

        async def endless(*_):
            empty = connection.wire.send(ws.TextMessage(data="", message_finished=False))
            empty += connection.wire.send(ws.TextMessage(data="", message_finished=False)) * 50_000
            connection.writer.write(empty)

        with patch.object(self.engine, "_act", endless):
            self.assertEqual(await link.send(act(link, "play")), LOST)
        self.assertEqual(self.events.losses, 1)

    async def test_exact_size_and_fragment_limits(self):
        body = {"accepted": True, "changed": True}
        for size, pieces, outcome in (
            (64 * 1024, 1, ACCEPTED), (64 * 1024 + 1, 1, LOST), (600, 512, ACCEPTED), (600, 513, LOST),
        ):
            async def reply(connection, number, _operation, _body, size=size, pieces=pieces):
                text = json.dumps({"type": "result", "id": number, "body": body}).ljust(size)
                parts = [*text[:pieces - 1], text[pieces - 1:]]
                connection.writer.write(b"".join(
                    connection.wire.send(ws.TextMessage(data=part, message_finished=index == pieces))
                    for index, part in enumerate(parts, 1)
                ))
                await connection.writer.drain()

            with self.subTest(size=size, pieces=pieces), patch.object(self.engine, "_act", reply):
                link = await self.link()
                self.assertEqual(await link.send(act(link, "play")), outcome)
                await link.close()
                await self.engine.until(lambda: not self.engine.connections)

    def pings(self, count, kind=ws.Ping):
        connection = self.engine._connection()
        connection.writer.write(b"".join(connection.wire.send(kind(payload=b"")) for _ in range(count)))

    async def test_a_few_control_frames_are_fine_and_a_flood_is_not(self):
        for kind in (ws.Ping, ws.Pong):
            with self.subTest(kind=kind.__name__):
                self.events = Events()
                link = await self.link()
                self.pings(module._MAX_CONTROLS, kind)
                self.assertEqual(await link.send(act(link, "pause")), ACCEPTED)
                self.assertEqual(self.events.losses, 0)
                self.pings(1, kind)  # Messages in between do not help.
                await self.events.until(lambda: self.events.losses)
                await self.engine.until(lambda: not self.engine.connections)

    async def test_rare_control_frames_never_add_up_on_an_idle_link(self):
        self.engine.message_limit = 10**6  # another limit is tested here
        with patch.object(module, "_CONTROL_SECONDS", 0):  # as if a minute passed after each
            link = await self.link(watching=True)
            self.pings(module._MAX_CONTROLS * 5)
            self.assertEqual(await link.send(act(link, "pause")), ACCEPTED)
            self.assertEqual(self.events.losses, 0)

    async def test_control_frames_inside_one_message_are_limited(self):
        with patch.object(module, "_CONTROL_SECONDS", 0):
            for extra, outcome in ((0, ACCEPTED), (1, LOST)):
                async def reply(connection, number, _operation, _body, extra=extra):
                    text = json.dumps({"type": "result", "id": number, "body": {"accepted": True, "changed": True}})
                    connection.writer.write(connection.wire.send(ws.TextMessage(data=text[:5], message_finished=False)))
                    self.pings(module._MAX_CONTROLS + extra)
                    connection.writer.write(connection.wire.send(ws.TextMessage(data=text[5:])))

                with self.subTest(extra=extra), patch.object(self.engine, "_act", reply):
                    link = await self.link()
                    self.assertEqual(await link.send(act(link, "play")), outcome)
                    await link.close()
                    await self.engine.until(lambda: not self.engine.connections)

    async def test_a_flood_of_messages_ends(self):
        self.engine.message_limit = 10**6  # another limit is tested here
        await self.link(watching=True)
        for _ in range(module.MAX_UNASKED):
            await self.news()
            await self.engine.settled()
        self.assertEqual((len(self.events.parts), self.events.losses), (module.MAX_UNASKED, 0))
        await self.news()
        await self.events.until(lambda: self.events.losses)
        self.assertEqual(len(self.events.parts), module.MAX_UNASKED)

    async def test_a_flood_of_late_replies_ends(self):
        link = await self.link()
        await link.send(act(link, "pause"))
        old = late(link._first)
        for _ in range(module.MAX_UNASKED):
            await self.engine.send_raw(old)
        self.assertEqual(await link.send(act(link, "next")), ACCEPTED)
        self.assertEqual(self.events.losses, 0)
        await self.engine.send_raw(old)
        await self.events.until(lambda: self.events.losses)

    async def test_more_bytes_do_not_extend_the_deadline(self):
        with patch.object(module, "REQUEST_SECONDS", 0.3):
            await self.link()
            connection = self.engine._connection()
            started = time.monotonic()
            # A frame of 100 bytes that arrives byte by byte, for up to 2 s.
            for byte in b"\x81\x64" + b"x" * 98:
                if self.events.losses:
                    break
                connection.writer.write(bytes([byte]))
                await asyncio.sleep(0.02)
            self.assertEqual(self.events.losses, 1)
            self.assertLess(time.monotonic() - started, 1.5)

    async def test_replies_to_requests_are_not_counted(self):
        self.engine.message_limit = 10**6  # another limit is tested here
        self.enterContext(patch.object(module, "_PACE_SECONDS", 0))
        link = await self.link()
        for _ in range(module.MAX_UNASKED * 2):
            self.assertEqual(await link.send(act(link, "next")), ACCEPTED)

    async def test_reading_a_full_buffer_gives_way_to_others(self):
        reader = asyncio.StreamReader()
        reader.feed_data(b"\x8a\x00" * (module._CHUNK * 5))  # ten chunks of pongs
        reader.feed_eof()
        turns = 0

        def turn():
            nonlocal turns, handle
            turns += 1
            handle = loop.call_soon(turn)

        loop = asyncio.get_running_loop()
        handle = loop.call_soon(turn)
        with patch.object(module, "_MAX_CONTROLS", 10**6):
            messages = module.Messages(
                reader, None, Connection(ConnectionType.CLIENT), [iter(())], b"",
            )
            with self.assertRaises(ConnectionError):
                await messages.receive(100)
        handle.cancel()
        self.assertGreaterEqual(turns, 10)

    async def test_incomplete_frame_has_a_deadline(self):
        # One byte of a header, a header, a header with a length, and a ping.
        for data in (b"\x81", b"\x81\x05", b"\x81\x7e\x01", b"\x81\x7e\x01\x00", b"\x89\x01"):
            with self.subTest(data=data), patch.object(module, "REQUEST_SECONDS", 0.1):
                self.events = Events()
                link = await self.link()
                self.engine._connection().writer.write(data)
                await self.events.until(lambda: self.events.losses)
                await link.close()
                await self.engine.until(lambda: not self.engine.connections)

    async def test_no_deadline_between_complete_frames(self):
        with patch.object(module, "REQUEST_SECONDS", 0.1):
            link = await self.link(watching=True)
            connection = self.engine._connection()
            ping = connection.wire.send(ws.Ping(payload=b"x" * 125))
            connection.writer.write(ping[:60])
            await connection.writer.drain()
            await asyncio.sleep(0.02)
            connection.writer.write(ping[60:])
            await asyncio.sleep(0.25)
            self.assertEqual(self.events.losses, 0)
            self.assertEqual(await link.send(act(link, "pause")), ACCEPTED)

    def test_position_inside_a_frame(self):
        for size in (0, 1, 125, 126, 65535, 65536):
            if size < 126:
                length = bytes([size])
            else:
                length = b"\x7e" + size.to_bytes(2) if size < 65536 else b"\x7f" + size.to_bytes(8)
            frame = b"\x81" + length + b"x" * size
            for step in (1, 7, 8192, len(frame) + 5):
                frames = module._Frames()
                stream = frame * 2
                for at in range(0, len(stream), step):
                    frames.feed(stream[at:at + step])
                    done = min(at + step, len(stream))
                    self.assertEqual(frames.inside, done % len(frame) != 0, (size, step, done))

    async def test_hello_that_arrives_with_the_upgrade(self):
        real = module.client._negotiate

        async def negotiate(reader, writer, credentials, **options):
            return await real(_Joined(reader), writer, credentials, **options)

        class _Joined:
            """Deliver the upgrade and the first byte of the hello in one read."""

            def __init__(self, reader):
                self.reader = reader

            async def read(self, _size):
                data = bytearray()
                while b"\r\n\r\n" not in data or not data.partition(b"\r\n\r\n")[2]:
                    data += await self.reader.read(1 if b"\r\n\r\n" in data else 4)
                return bytes(data)

        with patch.object(module.client, "_negotiate", negotiate), patch.object(module, "REQUEST_SECONDS", 0.1):
            link = await self.link()
            self.assertFalse(link._messages._frames.inside)
            await asyncio.sleep(0.2)
        self.assertEqual(await link.send(act(link, "pause")), ACCEPTED)

    async def test_a_message_right_behind_a_large_one(self):
        link = await self.link()

        async def reply(connection, number, _operation, _body):
            text = json.dumps({"type": "result", "id": number, "body": {"accepted": True, "changed": True}}).ljust(64 * 1024)
            parts = [*text[:511], text[511:]]
            packets = [
                connection.wire.send(ws.TextMessage(data=part, message_finished=index == 512))
                for index, part in enumerate(parts, 1)
            ]
            behind = json.dumps(late(number)).ljust(9000)
            connection.writer.write(b"".join(packets) + connection.wire.send(ws.TextMessage(data=behind)))

        with patch.object(self.engine, "_act", reply):
            for _ in range(10):
                self.assertEqual(await link.send(act(link, "play")), ACCEPTED)
        self.assertEqual(await link.send(act(link, "play")), ACCEPTED)
        self.assertEqual(self.events.losses, 0)

    async def test_no_more_is_read_while_answers_are_stuck(self):
        link = await self.link(watching=True)
        stuck = asyncio.Event()
        with patch.object(link._messages.writer, "drain", stuck.wait):
            await self.news()
            await self.engine.settled()
            await self.news()
            await asyncio.sleep(0.05)
            self.assertEqual(len(self.events.parts), 1)
            stuck.set()
            await self.events.until(lambda: len(self.events.parts) == 2)

    async def test_unfinished_message_has_a_deadline(self):
        with patch.object(module, "REQUEST_SECONDS", 0.2):
            await self.link()
            connection = self.engine._connection()
            connection.writer.write(connection.wire.send(ws.TextMessage(data="{", message_finished=False)))
            await self.events.until(lambda: self.events.losses)

    async def test_a_timer_ends_with_its_request(self):
        with patch.object(module, "REQUEST_SECONDS", 0.05):
            link = await self.link()
            self.assertEqual(await link.send(act(link, "pause")), ACCEPTED)
            await link.browse()
            await asyncio.sleep(0.15)
        self.assertEqual((self.problems, self.events.losses), ([], 0))

    async def test_request_numbers_start_at_random(self):
        first, second = await self.link(), await self.link()
        self.assertNotEqual(first._first, second._first)
        self.assertLess(max(first._first, second._first), 2**31)

    async def test_reply_to_a_request_not_sent_yet(self):
        for offset in (0, -2):  # The next number, and one before the first.
            with self.subTest(offset=offset):
                self.events = Events()
                link = await self.link()
                await link.send(act(link, "pause"))
                await self.engine.send_raw(late(link._next + offset))
                await self.events.until(lambda: self.events.losses)
                await self.engine.until(lambda: not self.engine.connections)

    async def test_closing_transport_takes_no_command(self):
        link = await self.link()
        with patch.object(link._messages.writer.transport, "is_closing", return_value=True):
            self.assertEqual(await link.send(act(link, "play")), Refusal("not_sent"))
        self.assertEqual(await link.send(act(link, "next")), ACCEPTED)
        self.assertEqual([body["action"] for _, body in self.engine.requests], ["next"])

    async def test_an_idle_link_sends_nothing(self):
        link = await self.link(watching=True)
        with patch.object(link._messages.writer.transport, "write", side_effect=AssertionError):
            await asyncio.sleep(0.3)
        self.assertEqual(self.events.losses, 0)
        self.assertEqual(link._requests, {})

    async def test_missing_or_double_echo_is_not_negotiated(self):
        for change in (lambda head: head.replace(b"Cassist-Router: 1\r\n", b""), lambda head: head.replace(
                b"Cassist-Router: 1\r\n", b"Cassist-Router: 1\r\n" * 2),
                *(lambda head, value=value: head.replace(b"Router: 1", b"Router: " + value) for value in (b"2", b"", b"1, 1", b"01"))):
            real = fake_engine.WSConnection.send

            def send(wire, event, change=change, real=real):
                packet = real(wire, event)
                return change(packet) if isinstance(event, ws.AcceptConnection) else packet

            with self.subTest(), patch.object(fake_engine.WSConnection, "send", send):
                await self.refused(NotNegotiated)

    async def test_a_watch_without_an_answer_ends_the_connection(self):
        """Its late answer would start a watch that nobody knows of."""
        link = await self.link()

        async def silent(*_):
            pass

        with patch.object(module, "REQUEST_SECONDS", 0.05), patch("custom_components.cassist._router_link.REQUEST_SECONDS", 0.05), \
                patch.object(self.engine, "_message", silent):
            self.assertEqual(await link.watch(Reader()), LOST)
        self.assertEqual(self.events.losses, 1)

    async def test_a_part_is_acknowledged_after_it_was_taken(self):
        link = await self.link(watching=True)
        acknowledged = []
        real = link._send

        def send(text):
            acknowledged.append((len(self.events.parts), json.loads(text)["type"]))
            return real(text)

        with patch.object(link, "_send", send):
            await self.news()
            await self.engine.settled()
        self.assertEqual(acknowledged, [(1, "watchAck")])

    async def test_a_cancelled_watch_leaves_none_behind(self):
        link = await self.link()
        respond, gate = self.engine._respond, asyncio.Event()

        async def slow(*arguments):
            await gate.wait()
            await respond(*arguments)

        with patch.object(self.engine, "_respond", slow):
            watching = asyncio.ensure_future(link.watch(Reader()))
            await asyncio.sleep(0.05)
            watching.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await watching
            gate.set()
            await self.engine.until(lambda: not self.engine.watching)
        await self.engine.until(lambda: not self.engine.watching)
        self.assertEqual((link._watch, self.events.losses, self.engine.faults), (None, 0, []))

    async def test_a_watch_that_ends_at_once(self):
        link = await self.link()
        respond = self.engine._respond

        async def and_end(connection, number, reply):
            await respond(connection, number, reply)
            await self.engine.end_watch("resync_required")

        with patch.object(self.engine, "_respond", and_end):
            self.assertEqual(await link.watch(Reader()), Refusal("resync_required"))
        self.assertEqual((self.events.ended, link._watch, self.events.losses), ([], None, 0))

    async def test_the_engine_gets_the_time_that_is_left(self):
        link, times, message = await self.link(), [], self.engine._message

        async def note(connection, value):
            times.append(value.get("timeoutMs"))
            await message(connection, value)

        with patch.object(self.engine, "_message", note):
            self.engine.answer(HOLD, HOLD, HOLD)
            held = [asyncio.ensure_future(link.send(act(link, "play"))) for _ in range(3)]
            await self.engine.until(lambda: len(self.engine.requests) == 3)
            waits = asyncio.ensure_future(link.send(act(link, "next")))
            await asyncio.sleep(0.3)
            for _ in held:
                await self.engine.release()
            await asyncio.gather(*held, waits)
        self.assertGreater(times[0], 4900)
        self.assertTrue(4000 < times[-1] <= 4750, times)

    async def test_a_new_watch_replaces_the_old_one(self):
        """What still comes of the old one is left alone, and the numbers begin again."""
        link = await self.link(watching=True)
        await self.news()
        await self.engine.settled()
        self.events.parts.clear()
        old = {"type": "watchEvent", "sequence": 2, "from": "old", "at": "older"}
        message = self.engine._message

        async def late(connection, value):
            if value.get("op") == "router.watch":
                await connection.send(old)
                await connection.send({"type": "watchEnd", "code": "unavailable"})
            await message(connection, value)

        with patch.object(self.engine, "_message", late):
            await link.watch(Reader())
        await self.news()
        await self.engine.settled()
        self.assertEqual((len(self.events.parts), self.events.ended, self.events.losses, self.engine.faults), (1, [], 0, []))

    async def test_a_cancelled_caller_does_not_take_the_answer_away(self):
        link = await self.link()
        self.engine.answer(HOLD)
        doing = asyncio.ensure_future(link.send(act(link, "play")))
        await self.engine.until(lambda: self.engine.requests)
        doing.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await doing
        await self.engine.release()
        self.assertEqual(await link.send(act(link, "next")), ACCEPTED)
        self.assertEqual((link._requests, self.events.losses), ({}, 0))

    def folders(self, count, pages=16):
        """Folders of 1,024 entries, which come in pages of 64."""
        for folder in range(count):
            for page in range(pages):
                items = [{"id": f"t{folder}-{page}-{n}", "kind": "track", "title": f"Tone {n}", "lasting": False} for n in range(64)]
                self.engine.pages[f"f{folder}", f"c{page}" if page else None] = {
                    "id": f"f{folder}", "title": "Synthetic", "items": items, "truncated": False,
                    "nextCursor": f"c{page + 1}" if page + 1 < pages else None}
        return [f"f{folder}" for folder in range(count)]

    async def read(self, link, folder):
        cursor, seen = None, 0
        while True:
            page = await link.browse(folder, cursor)
            seen += len(page.items)
            if (cursor := page.next_cursor) is None:
                return seen

    async def test_large_folders_in_a_row_stay_below_the_limit_for_browsing(self):
        """At most 16 pages in a second. A button does not wait behind them."""
        folders, link = self.folders(3), await self.link(watching=True)
        started = time.monotonic()
        self.assertEqual(await self.read(link, folders[0]), 1024)
        self.assertLess(time.monotonic() - started, 2)  # a little more than a second
        waiting = asyncio.ensure_future(self.read(link, folders[1]))
        await asyncio.sleep(0.1)
        pressed = time.monotonic()
        self.assertEqual(await link.send(act(link, "pause")), ACCEPTED)
        self.assertLess(time.monotonic() - pressed, 0.5)
        self.assertEqual((await waiting, await self.read(link, folders[2])), (1024, 1024))
        self.assertGreater(time.monotonic() - started, 1.9)
        self.assertEqual((self.events.losses, self.engine.faults), (0, []))

    async def test_the_limit_for_browsing_is_real(self):
        folder, = self.folders(1)
        link = await self.link()
        with patch.object(module._Pace, "browse_delay", return_value=0.0):
            found = [await link.browse(folder) for _ in range(30)]
        self.assertIn("rate_limited", {getattr(page, "code", None) for page in found})

    async def test_many_actions_stay_below_the_limit_of_the_engine(self):
        """24 messages in a second is what the contract allows; the fake counts them."""
        link = await self.link(watching=True)
        for n in range(30):
            self.assertEqual(await link.send(act(link, "next" if n % 5 else "stop")), ACCEPTED)
        self.assertEqual((self.events.losses, self.engine.faults), (0, []))

    # Closing

    async def test_a_stop_does_not_wait_for_the_pace(self):
        """Other actions keep to 16 messages in a second. A stop may use what is left up to 24."""
        link = await self.link()
        for _ in range(module.PACE_MESSAGES):
            link._messages.pace.sent()
        begun = time.monotonic()
        self.assertEqual(await link.send(act(link, "stop")), ACCEPTED)
        self.assertLess(time.monotonic() - begun, 0.5)
        self.assertEqual(await link.send(act(link, "next")), ACCEPTED)
        self.assertGreater(time.monotonic() - begun, 0.8)

    async def test_a_change_without_an_end_is_a_fault(self):
        link = await self.link(watching=True)
        with patch("custom_components.cassist._router_link.MAX_PARTS", 3):
            place = link._watch.reader._at
            for number in range(1, 6):
                await self.engine.send_raw({
                    "type": "watchEvent", "sequence": number, "from": place, "at": f"x-{number}", "more": True})
                place = f"x-{number}"
            await self.events.until(lambda: self.events.losses)
        self.assertTrue(link.malformed)
        self.engine.faults.clear()

    async def test_close(self):
        link = await self.link(watching=True)
        self.engine.answer(HOLD)
        play = asyncio.ensure_future(link.send(act(link, "play")))
        await self.engine.until(lambda: self.engine.requests)
        started = time.monotonic()
        await link.close()
        self.assertLess(time.monotonic() - started, 1)
        self.assertEqual(await play, LOST)
        await self.engine.until(lambda: not self.engine.connections)
        await link.close()
        self.assertEqual(await link.send(act(link, "play")), LOST)
        self.assertEqual(self.events.losses, 0)
        self.assertTrue(link._task.done())

    async def test_close_does_not_wait_for_a_silent_engine(self):
        silent = asyncio.Event()

        async def read(*_):
            await silent.wait()

        with patch.object(self.engine, "_read", read), patch("custom_components.cassist._router_link._CLOSE_SECONDS", 0.05):
            link = await self.link()
            # As if the TLS goodbye got no answer either.
            with patch.object(link._messages.writer, "close"):
                await link.close()
            done, _ = await asyncio.wait({link._task}, timeout=0.5)
            self.assertTrue(done)
            silent.set()

    async def test_close_after_a_loss(self):
        link = await self.link(watching=True)
        await self.engine.drop()
        await self.events.until(lambda: self.events.losses)
        await link.close()
        self.assertEqual(self.events.losses, 1)

    async def test_one_controller_has_one_connection(self):
        credentials = self.engine.credentials()
        link = await open_router(credentials, self.events)
        self.addAsyncCleanup(link.close)
        await self.refused(client.Unavailable, credentials)
        await link.close()
        await self.engine.until(lambda: not self.engine.connections)
        await (await open_router(credentials, self.events)).close()

    async def test_no_secret_in_any_repr(self):
        link = await self.link(watching=True)
        text = repr([link, link._watch, link._messages, act(link, "play"), Reader(), *self.events.parts])
        credentials = self.engine.credentials()
        for private in (link.instance, credentials._token, "in-player-1", "ynthetic"):
            self.assertNotIn(private, text)
