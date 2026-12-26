"""The player link against the fake engine; no Home Assistant and no real engine."""

import asyncio
import json
import logging
import socket
import sys
import time
import traceback
import unittest
from dataclasses import replace
from unittest.mock import Mock, patch

from wsproto import ConnectionType
from wsproto import events as ws
from wsproto.connection import Connection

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
from custom_components.cassist.tests.loopback_fixture import (
    NO_ACCESS_LATER,
    UPGRADE_DENIAL,
    UPGRADE_RATE_LIMITED,
    b64,
    no_access,
)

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

    async def test_volume_is_an_extra(self):
        link = await self.link(watching=True)  # an engine that does not know it
        self.assertNotIn("volume", link.extras)
        self.assertEqual(await link.command(Command("volume", percent=40)), Reply("not_sent"))
        self.assertEqual(self.engine.commands, [])
        await link.close()
        self.engine.volume = 30
        link = await self.link()
        self.assertIn("volume", link.extras)
        self.assertEqual((await link.watch()).volume, 30)
        self.assertEqual(await link.command(Command("volume", percent=40)), ACCEPTED)
        self.assertEqual(self.engine.commands, [{"kind": "volume", "percent": 40}])
        self.engine.volume = 40
        await self.engine.publish(self.snapshot())
        await self.engine.settled()
        self.assertEqual(self.events.snapshots[-1].volume, 40)
        await link.close()
        # Doubled, it does not count; the player itself still does.
        self.engine.volume_echoes = 2
        link = await self.link(watching=True)
        self.assertNotIn("volume", link.extras)
        await link.close()
        # And without the player it means nothing.
        self.engine.volume_echoes, self.engine.upgrade = 1, "no_echo"
        await self.refused(NotNegotiated)

    async def test_no_extra_needs_another(self):
        copying = {"id": FOLDER, "title": "Synthetic book", "state": "copying", "percent": 1, "error": None}
        self.engine.tags, self.engine.preparing = {"title": None, "artist": None, "album": "Synthetic album"}, copying
        self.engine.snapshot = self.snapshot()
        for number in range(16):
            wanted = {name for bit, name in enumerate(("volume", "tags", "preparing", "modes")) if number >> bit & 1}
            with self.subTest(wanted=wanted):
                self.engine.volume = 40 if "volume" in wanted else None
                self.engine.tags_known, self.engine.preparing_known = "tags" in wanted, "preparing" in wanted
                self.engine.modes = {"repeat": "all", "shuffle": False, "applies": True} if "modes" in wanted else None
                link = await self.link()
                self.assertEqual(link.extras, wanted)
                shown = await link.watch()
                self.assertEqual(
                    {name for name in ("volume", "tags", "preparing", "modes") if getattr(shown, name) is not None}, wanted)
                await link.close()

    async def test_repeat_and_shuffle_need_a_player_that_knows_them(self):
        commands = [Command("repeat", mode="one"), Command("shuffle", on=True), Command("shuffle", on=False)]
        link = await self.link()
        for command in commands:
            self.assertEqual(await link.command(command), Reply("not_sent"))
        await link.close()
        self.engine.modes = {"repeat": "off", "shuffle": False, "applies": True}
        link = await self.link()
        for command in commands:
            self.assertEqual(await link.command(command), ACCEPTED)
        self.assertEqual(self.engine.commands, [
            {"kind": "repeat", "mode": "one"}, {"kind": "shuffle", "on": True}, {"kind": "shuffle", "on": False}])

    async def test_cancel_needs_a_player_that_copies_first(self):
        link = await self.link()
        self.assertEqual(await link.command(Command("cancelPreparing")), Reply("not_sent"))
        await link.close()
        self.engine.preparing_known = True
        link = await self.link()
        self.assertEqual(await link.command(Command("cancelPreparing")), ACCEPTED)
        self.assertEqual(self.engine.commands, [{"kind": "cancelPreparing"}])

    async def test_refusals(self):
        self.engine.upgrade = "401"
        await self.refused(client.ReauthenticationRequired)
        self.engine.retry_after = 7
        for mode in ("429", "503"):
            self.engine.upgrade = mode
            self.assertEqual((await self.refused(client.Unavailable)).retry_after, 7)
        self.assertEqual(self.engine.upgrades, 3)

    async def test_no_access_for_now_and_why(self):
        """The contract's bytes, a later word and a later field: never another version."""
        for answer, reason in (
            (no_access(), "limit_unknown"), (NO_ACCESS_LATER, "synthetic_word"),
            (no_access("}", ',"more":{"new":1}}'), "limit_unknown"), (no_access("limit_unknown", "Not A Word"), ""),
            (no_access("No access now", "Another title"), "limit_unknown"),
            (no_access("}", ',"a":-1,"b":1.5,"c":null,"d":%s}' % ("9" * 40)), "limit_unknown"),
            (no_access('"limit_unknown"', "7"), ""), (no_access(',"noAccess":"limit_unknown"', ""), ""),
        ):
            with self.subTest(answer=answer):
                self.engine.upgrade = answer
                failure = await self.refused(client.NoAccessNow)
                self.assertEqual((failure.reason, failure.retry_after), (reason, 60))
        for answer in (
            no_access(":503", ":403"), no_access("no_access_now", "something_else"),
            no_access().replace(b"Retry-After: 60\r\n", b""), no_access().replace(b"503 Service", b"429 Service"),
        ):
            with self.subTest(answer=answer):
                self.engine.upgrade = answer
                await self.refused(client.ProtocolFailure)

    async def test_only_that_answer_may_hold_any_number(self):
        for answer in (UPGRADE_DENIAL, UPGRADE_RATE_LIMITED):
            head, body = answer.split(b"\r\n\r\n")
            changed = body.replace(b"}", b',"more":1.5}')
            self.engine.upgrade = head.replace(b"Length: %d" % len(body), b"Length: %d" % len(changed)) + b"\r\n\r\n" + changed
            # Even if the names of the fields did not matter.
            with self.subTest(answer=answer), patch.object(client, "_fields", lambda value, _: True):
                await self.refused(client.ProtocolFailure)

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
            for mode, error in (("no_echo", NotNegotiated), ("401", client.ReauthenticationRequired)):
                self.engine.upgrade = mode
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
                            elif name == "watchResult":
                                with self.assertRaises(client.ProtocolFailure):
                                    await request()
                            else:
                                await self.fails(request(), "lost")
                    await self.events.until(lambda: self.events.losses)
                    self.assertTrue(link.malformed)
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
        self.assertEqual(await link.command(PLAY), Reply("error", "rate_limited"))
        await self.engine.release()  # Only now has the player answered it.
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
        await self.fails(link.browse(FOLDER), "rate_limited")
        self.engine.release_browse()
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

    async def test_watch_cancelled_after_its_result_arrived(self):
        link = await self.link()
        real = link._reply

        def reply(message):
            real(message)
            task.cancel()

        with patch.object(link, "_reply", reply):
            task = asyncio.ensure_future(link.watch())
            with self.assertRaises(asyncio.CancelledError):
                await task
        self.assertIsNone(link._watch)
        await self.engine.until(lambda: not self.engine.watching)
        await link.watch()
        await self.engine.settled()

    # Pace

    def large_folders(self, count, pages=16):
        """Folders of ``pages`` pages each; return their identifiers."""
        def identifier(*parts):
            return b64(bytes(parts).ljust(16, b"\0"))

        for folder in range(count):
            key = identifier(1, folder)
            self.engine.folders[key] = [{
                "id": key, "title": f"Synthetic {folder}", "truncated": False,
                "items": [{"id": identifier(2, folder, page), "kind": "track", "title": f"{page}"}],
                "nextCursor": identifier(3, folder, page) if page + 1 < pages else None,
            } for page in range(pages)]
        return [identifier(1, folder) for folder in range(count)]

    async def read(self, link, folder):
        cursor, titles = None, []
        while True:
            page = await link.browse(folder, cursor)
            titles += [item.title for item in page.items]
            if (cursor := page.next_cursor) is None:
                return titles

    def faster(self, factor):
        """Let the second of both sides pass faster."""
        self.engine.limit_seconds = 1 / factor
        self.enterContext(patch.object(module, "_PACE_SECONDS", 1 / factor))

    async def test_five_large_folders_in_a_row_stay_connected(self):
        self.faster(4)
        folders = self.large_folders(5)
        link = await self.link(watching=True)
        for folder in folders:
            self.assertEqual(await self.read(link, folder), [str(page) for page in range(16)])
        self.assertEqual((self.events.losses, self.engine.faults), (0, []))

    async def test_one_large_folder_takes_little_time(self):
        folder, = self.large_folders(1)
        link = await self.link(watching=True)
        started = time.monotonic()
        await self.read(link, folder)  # in real time
        self.assertLess(time.monotonic() - started, 4)

    async def test_the_engine_limit_is_real(self):
        folders = self.large_folders(3)
        link = await self.link()
        self.engine.browse_limit = 10**6
        with patch.object(module._Pace, "browse_delay", return_value=0.0), self.assertRaises(RequestFailed):
            for folder in folders:
                await self.read(link, folder)
        self.assertEqual(self.engine.faults, ["too many messages in a second"])
        self.engine.faults.clear()

    async def paced(self, link):
        """A browse that has to wait for its turn."""
        for _ in range(module._PACE_BROWSES):
            await link.browse(FOLDER)
        browse = asyncio.ensure_future(link.browse(FOLDER))
        await asyncio.sleep(0)
        self.assertNotIn("browse", link._slots)
        return browse

    async def test_nothing_else_waits_behind_a_browse(self):
        link = await self.link(watching=True)
        browse = await self.paced(link)
        self.engine.answer(HOLD)
        play = asyncio.ensure_future(link.command(PLAY))
        await self.engine.until(lambda: self.engine.commands)
        self.assertEqual(await link.command(Command("stop")), ACCEPTED)
        self.assertEqual(await play, Reply("error", "cancelled"))
        await self.engine.publish(self.snapshot())
        await self.engine.settled()  # acknowledged
        self.assertFalse(browse.done())
        self.assertNotIn("browse", link._slots)
        with self.assertRaises(RuntimeError):
            await link.browse()
        self.assertEqual((await browse).id, FOLDER)

    async def test_commands_never_wait_and_only_a_stop_is_always_sent(self):
        link = await self.link()
        for _ in range(module._PACE_MESSAGES):
            self.assertEqual(await link.command(Command("next")), ACCEPTED)
        started = time.monotonic()
        self.assertEqual(await link.command(Command("pause")), Reply("error", "rate_limited"))
        for _ in range(3):
            self.assertEqual(await link.command(Command("stop")), ACCEPTED)
        await link.watch()  # A new watch and its acknowledgement have room too.
        await self.engine.settled()
        self.assertLess(time.monotonic() - started, 0.3)
        kinds = [command["kind"] for command in self.engine.commands]
        self.assertEqual(kinds, ["next"] * module._PACE_MESSAGES + ["stop"] * 3)
        await link.browse()
        self.assertGreater(time.monotonic() - started, 0.5)
        self.assertEqual(await link.command(Command("pause")), ACCEPTED)

    async def test_new_watches_after_commands_stay_below_the_limit(self):
        link = await self.link(watching=True)
        sent = []
        real = link._messages.pace.sent
        link._messages.pace.sent = lambda: (sent.append(asyncio.get_running_loop().time()), real())
        # The worst case of the runtime: each command is unknown, so each one is
        # followed by a new watch, and every watch has an event.
        for _ in range(60):
            self.engine.answer({"outcome": "unknown"})
            if await link.command(Command("next")) == UNKNOWN:
                await link.watch()
                await self.engine.publish(self.snapshot())
                await self.engine.settled()
                await self.engine.release()
            else:
                self.engine._answers.clear()
                await asyncio.sleep(0.05)
        for start in sent:
            self.assertLessEqual(sum(start <= at < start + 1 for at in sent), module._MAX_MESSAGES)
        self.assertGreater(len(sent), 40)

    async def test_room_for_two_unknown_outcomes_at_once(self):
        link = await self.link(watching=True)
        with patch.object(link._messages.pace, "sent", wraps=link._messages.pace.sent) as sent:
            await asyncio.sleep(1)  # the messages of link() are over
            started = time.monotonic()
            for _ in range(module._PACE_MESSAGES - 1):
                self.assertEqual(await link.command(Command("next")), ACCEPTED)
            self.engine.answer(HOLD)
            both = [asyncio.ensure_future(link.command(Command(kind))) for kind in ("next", "stop")]
            await self.engine.until(lambda: self.engine.commands[-1]["kind"] == "stop")
            for number in list(link._requests):
                link._expire(number)  # as if their 5 s were over
            self.assertEqual(await asyncio.gather(*both), [UNKNOWN, UNKNOWN])
            # The runtime then watches twice, and events can follow.
            for _ in range(2):
                await link.watch()
                await self.engine.settled()
            for _ in range(2):
                await self.engine.publish(self.snapshot())
                await self.engine.settled()
            self.assertLess(time.monotonic() - started, 0.9)
        self.assertEqual(sent.call_count - 1, module._MAX_MESSAGES)  # a stop does not count
        self.assertEqual(self.events.losses, 0)

    async def test_no_browse_is_sent_after_its_time(self):
        link = await self.link()
        late = asyncio.get_running_loop().time() - 1
        failure = RequestFailed("deadline_exceeded")
        for earliest in (0.0, late):
            with self.assertRaises(RequestFailed) as raised:
                await link._turn(earliest, late, failure)
            self.assertIs(raised.exception, failure)
        # The same for a whole browse: the loop is blocked while it waits to repeat.
        self.engine.browse_limit = 0
        with patch.object(module, "REQUEST_SECONDS", 1.2):
            browse = asyncio.ensure_future(link.browse(FOLDER))
            await self.engine.until(lambda: self.engine._connection().browses)
            await link.command(Command("next"))  # The refusal came before this reply.
            time.sleep(1.3)  # noqa: ASYNC251 - blocking the loop is the point
            await self.fails(browse, "rate_limited")
        await link.command(Command("next"))
        self.assertEqual(self.engine._connection().browses, 1)

    async def test_rate_limited_page_is_asked_for_once_more(self):
        folder, = self.large_folders(1, pages=3)
        link = await self.link()
        first = await link.browse(folder)
        real, seen = self.engine._browse, []

        def refuse(times):
            async def browse(connection, number, body):
                seen.append((asyncio.get_running_loop().time(), body))
                if len(seen) <= times:
                    await self.engine._respond(connection, number, {"code": "rate_limited", "retryAfterMs": 200})
                else:
                    await real(connection, number, body)
            return patch.object(self.engine, "_browse", browse)

        with refuse(1):
            page = await link.browse(folder, first.next_cursor)
        self.assertEqual([item.title for item in page.items], ["1"])
        self.assertEqual([body for _, body in seen], [{"id": folder, "cursor": first.next_cursor}] * 2)
        self.assertGreaterEqual(seen[1][0] - seen[0][0], 0.199)
        seen.clear()
        with refuse(9):
            await self.fails(link.browse(folder, first.next_cursor), "rate_limited")
            self.assertEqual(len(seen), 2)
            # No wait that cannot end in time.
            with patch.object(module, "REQUEST_SECONDS", 0.15):
                seen.clear()
                await self.fails(link.browse(folder), "rate_limited")
            self.assertEqual(len(seen), 1)

    async def test_a_browse_waits_to_repeat_without_holding_a_stop(self):
        link = await self.link()
        self.engine.browse_limit = 0
        browse = asyncio.ensure_future(link.browse(FOLDER))
        await self.engine.until(lambda: self.engine._connection().browses)
        await link.command(Command("next"))  # The refusal came before this reply.
        with self.assertRaises(RuntimeError):
            await link.browse()
        self.assertEqual(await link.command(Command("stop")), ACCEPTED)
        self.assertFalse(browse.done())
        await self.engine.drop()
        await self.fails(browse, "lost")

    async def test_fake_refuses_browsing_above_the_limit_but_keeps_the_list(self):
        folder, = self.large_folders(1, pages=3)
        link = await self.link()
        with patch.object(module._Pace, "browse_delay", return_value=0.0):
            for _ in range(self.engine.browse_limit):
                first = await link.browse(folder)
            page = await link.browse(folder, first.next_cursor)  # refused, then repeated
        self.assertEqual([item.title for item in page.items], ["1"])
        self.assertEqual((self.engine._connection().browses, self.engine.faults), (1, []))

    async def test_the_engine_gets_the_time_that_is_left(self):
        times = []
        real = self.engine._message

        async def message(connection, value):
            times.append(value.get("timeoutMs"))
            await real(connection, value)

        with patch.object(self.engine, "_message", message):
            link = await self.link()
            await link.command(Command("next"))
            browse = await self.paced(link)
            await browse
        self.assertEqual(times[:2], [5000, 5000])
        self.assertTrue(3500 < times[-1] < 4900, times[-1])

    async def test_waiting_is_part_of_the_time_of_a_browse(self):
        with patch.object(module, "_PACE_SECONDS", 60):
            link = await self.link()
            browse = await self.paced(link)
            await self.fails(browse, "deadline_exceeded")
        with patch.object(module, "_PACE_SECONDS", 0.2), patch.object(module, "REQUEST_SECONDS", 0.4):
            link = await self.link()
            for _ in range(module._PACE_BROWSES):
                await link.browse(FOLDER)
            self.engine.folders[FOLDER] = [None]
            started = time.monotonic()
            await self.fails(link.browse(FOLDER), "deadline_exceeded")
            self.assertLess(time.monotonic() - started, 0.55)

    async def test_a_waiting_browse_ends_with_the_link_or_its_caller(self):
        with patch.object(module, "_PACE_SECONDS", 4):
            for end in ("drop", "close", "cancel"):
                with self.subTest(end=end):
                    self.events = Events()
                    link = await self.link()
                    browse = await self.paced(link)
                    started = time.monotonic()
                    if end == "cancel":
                        browse.cancel()
                        with self.assertRaises(asyncio.CancelledError):
                            await browse
                        self.assertFalse(link._browsing)
                        self.assertEqual(await link.command(Command("next")), ACCEPTED)
                        await link.close()
                    else:
                        await (link.close() if end == "close" else self.engine.drop())
                        await self.fails(browse, "lost")
                    self.assertLess(time.monotonic() - started, 1)
                    await self.engine.until(lambda: not self.engine.connections)

    async def test_no_timer_without_a_waiting_browse(self):
        link = await self.link(watching=True)
        await (await self.paced(link))
        loop = asyncio.get_running_loop()
        with patch.object(loop, "call_at", side_effect=AssertionError), patch.object(
            loop, "call_later", side_effect=AssertionError,
        ):
            await asyncio.sleep(0)
            await link._loop.run_in_executor(None, time.sleep, 0.05)
        self.assertEqual(link._requests, {})

    async def test_no_pong_above_the_limit(self):
        link = await self.link()
        for _ in range(module._PACE_MESSAGES):
            await link.command(Command("next"))
        for _ in range(module._MAX_MESSAGES - module._PACE_MESSAGES):
            await link.command(Command("stop"))
        with patch.object(link._messages.pace, "sent") as sent:
            self.pings(1)
            self.assertEqual(await link.command(Command("stop")), ACCEPTED)
        self.assertEqual(sent.call_count, 1)  # the stop, and no pong
        self.assertEqual(self.events.losses, 0)

    async def test_pongs_count_too(self):
        link = await self.link()
        self.pings(3)
        await link.command(Command("next"))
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
                    self.assertLessEqual(sum(start <= at < start + 1 - 1e-9 for at in messages), module._PACE_MESSAGES + others)
                # Not slower than it has to be.
                self.assertLess(clock(), 200 / min(12, module._PACE_MESSAGES / (1 + others)) + 2)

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

    def pings(self, count, kind=ws.Ping):
        connection = self.engine._connection()
        connection.writer.write(b"".join(connection.wire.send(kind(payload=b"")) for _ in range(count)))

    async def test_a_few_control_frames_are_fine_and_a_flood_is_not(self):
        for kind in (ws.Ping, ws.Pong):
            with self.subTest(kind=kind.__name__):
                self.events = Events()
                link = await self.link()
                self.pings(module._MAX_CONTROLS, kind)
                self.assertEqual(await link.command(Command("pause")), ACCEPTED)
                self.assertEqual(self.events.losses, 0)
                self.pings(1, kind)  # Messages in between do not help.
                await self.events.until(lambda: self.events.losses)
                await self.engine.until(lambda: not self.engine.connections)

    async def test_rare_control_frames_never_add_up_on_an_idle_link(self):
        self.engine.message_limit = 10**6  # another limit is tested here
        with patch.object(module, "_CONTROL_SECONDS", 0):  # as if a minute passed after each
            link = await self.link(watching=True)
            self.pings(module._MAX_CONTROLS * 5)
            self.assertEqual(await link.command(Command("pause")), ACCEPTED)
            self.assertEqual(self.events.losses, 0)

    async def test_control_frames_inside_one_message_are_limited(self):
        with patch.object(module, "_CONTROL_SECONDS", 0):
            for extra, outcome in ((0, ACCEPTED), (1, UNKNOWN)):
                async def reply(connection, number, _body, extra=extra):
                    text = json.dumps({"type": "result", "id": number, "body": {"outcome": "accepted"}})
                    connection.writer.write(connection.wire.send(ws.TextMessage(data=text[:5], message_finished=False)))
                    self.pings(module._MAX_CONTROLS + extra)
                    connection.writer.write(connection.wire.send(ws.TextMessage(data=text[5:])))

                with self.subTest(extra=extra), patch.object(self.engine, "_command", reply):
                    link = await self.link()
                    self.assertEqual(await link.command(PLAY), outcome)
                    await link.close()
                    await self.engine.until(lambda: not self.engine.connections)

    async def test_a_flood_of_messages_ends(self):
        self.engine.message_limit = 10**6  # another limit is tested here
        await self.link(watching=True)
        for _ in range(module._MAX_UNASKED):
            await self.engine.publish(self.snapshot())
            await self.engine.settled()
        self.assertEqual((len(self.events.snapshots), self.events.losses), (module._MAX_UNASKED, 0))
        await self.engine.publish(self.snapshot())
        await self.events.until(lambda: self.events.losses)
        self.assertEqual(len(self.events.snapshots), module._MAX_UNASKED)

    async def test_a_flood_of_late_replies_ends(self):
        link = await self.link()
        await link.command(Command("pause"))
        late = {"type": "error", "id": link._first_id, "code": "cancelled"}
        for _ in range(module._MAX_UNASKED):
            await self.engine.send_raw(late)
        self.assertEqual(await link.command(Command("next")), ACCEPTED)
        self.assertEqual(self.events.losses, 0)
        await self.engine.send_raw(late)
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
        for _ in range(module._MAX_UNASKED * 2):
            self.assertEqual(await link.command(Command("next")), ACCEPTED)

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
            messages = module._Messages(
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
            self.assertEqual(await link.command(Command("pause")), ACCEPTED)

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
        self.assertEqual(await link.command(Command("pause")), ACCEPTED)

    async def test_a_message_right_behind_a_large_one(self):
        link = await self.link()

        async def reply(connection, number, _body):
            text = json.dumps({"type": "result", "id": number, "body": {"outcome": "accepted"}}).ljust(68 * 1024)
            parts = [*text[:511], text[511:]]
            packets = [
                connection.wire.send(ws.TextMessage(data=part, message_finished=index == 512))
                for index, part in enumerate(parts, 1)
            ]
            late = json.dumps({"type": "error", "id": number, "code": "cancelled"}).ljust(9000)
            connection.writer.write(b"".join(packets) + connection.wire.send(ws.TextMessage(data=late)))

        with patch.object(self.engine, "_command", reply):
            for _ in range(10):
                self.assertEqual(await link.command(PLAY), ACCEPTED)
        self.assertEqual(await link.command(PLAY), ACCEPTED)
        self.assertEqual(self.events.losses, 0)

    async def test_no_more_is_read_while_answers_are_stuck(self):
        link = await self.link(watching=True)
        stuck = asyncio.Event()
        with patch.object(link._messages.writer, "drain", stuck.wait):
            await self.engine.publish(self.snapshot())
            await self.engine.settled()
            await self.engine.publish(self.snapshot())
            await asyncio.sleep(0.05)
            self.assertEqual(len(self.events.snapshots), 1)
            stuck.set()
            await self.events.until(lambda: len(self.events.snapshots) == 2)

    async def test_unfinished_message_has_a_deadline(self):
        with patch.object(module, "REQUEST_SECONDS", 0.2):
            await self.link()
            connection = self.engine._connection()
            connection.writer.write(connection.wire.send(ws.TextMessage(data="{", message_finished=False)))
            await self.events.until(lambda: self.events.losses)

    async def test_a_timer_ends_with_its_request(self):
        with patch.object(module, "REQUEST_SECONDS", 0.05):
            link = await self.link()
            self.assertEqual(await link.command(Command("pause")), ACCEPTED)
            await link.browse()
            await asyncio.sleep(0.15)
        self.assertEqual((self.problems, self.events.losses), ([], 0))

    async def test_request_numbers_start_at_random(self):
        first, second = await self.link(), await self.link()
        self.assertNotEqual(first._first_id, second._first_id)
        self.assertLess(max(first._first_id, second._first_id), 2**31)

    async def test_reply_to_a_request_not_sent_yet(self):
        for offset in (0, -2):  # The next number, and one before the first.
            with self.subTest(offset=offset):
                self.events = Events()
                link = await self.link()
                await link.command(Command("pause"))
                await self.engine.send_raw({"type": "error", "id": link._next_id + offset, "code": "cancelled"})
                await self.events.until(lambda: self.events.losses)
                await self.engine.until(lambda: not self.engine.connections)

    async def test_closing_transport_takes_no_command(self):
        link = await self.link()
        with patch.object(link._messages.writer.transport, "is_closing", return_value=True):
            self.assertEqual(await link.command(PLAY), Reply("not_sent"))
        self.assertEqual(await link.command(Command("next")), ACCEPTED)
        self.assertEqual([c["kind"] for c in self.engine.commands], ["next"])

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

    async def test_close_does_not_wait_for_a_silent_engine(self):
        silent = asyncio.Event()

        async def read(*_):
            await silent.wait()

        with patch.object(self.engine, "_read", read), patch.object(module, "_CLOSE_SECONDS", 0.05):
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

    async def again(self, engine, link, credentials):
        await engine.drop()
        await link.close()
        link = await open_link(credentials, Events())
        self.addAsyncCleanup(link.close)
        return link

    async def test_a_command_counts_across_connections(self):
        async with FakeEngine() as engine:
            credentials = engine.credentials()
            for reply in (HOLD, {"outcome": "unknown"}):
                with self.subTest(reply=str(reply)[:12]):
                    link = await open_link(credentials, Events())
                    engine.answer(reply)
                    waiting = asyncio.ensure_future(link.command(Command("next")))
                    await engine.until(lambda: engine.commands and engine.commands[-1]["kind"] == "next")
                    link = await self.again(engine, link, credentials)
                    self.assertEqual(await waiting, UNKNOWN)
                    self.assertEqual(await link.command(Command("pause")), Reply("error", "rate_limited"))
                    stop = asyncio.ensure_future(link.command(Command("stop")))
                    await engine.until(lambda: engine.commands[-1]["kind"] == "stop")
                    await link.browse()
                    self.assertFalse(stop.done())  # The player takes it in its turn.
                    await engine.release()
                    self.assertEqual(await stop, ACCEPTED)
                    self.assertEqual(await link.command(Command("pause")), ACCEPTED)
                    await link.close()
                    await engine.until(lambda: not engine.connections)

    async def test_a_play_that_waits_for_storage_is_dropped_with_its_connection(self):
        async with FakeEngine() as engine:
            credentials = engine.credentials()
            link = await open_link(credentials, Events())
            engine.answer(HOLD)
            play = asyncio.ensure_future(link.command(PLAY))
            await engine.until(lambda: engine.commands)
            link = await self.again(engine, link, credentials)
            self.assertEqual(await play, UNKNOWN)
            self.assertEqual(await link.command(Command("pause")), ACCEPTED)
            self.assertEqual(await link.command(PLAY), Reply("error", "rate_limited"))
            await engine.release()
            self.assertEqual(await link.command(PLAY), ACCEPTED)
            await link.close()

    async def test_one_browse_waits_for_storage_across_connections(self):
        async with FakeEngine() as engine:
            engine.folders[None] = [None]
            credentials = engine.credentials()
            link = await open_link(credentials, Events())
            browse = asyncio.ensure_future(link.browse())
            await engine.until(lambda: engine._browsing)
            link = await self.again(engine, link, credentials)
            for wanted in (browse, link.browse(FOLDER)):
                with self.assertRaises(RequestFailed) as failure:
                    await wanted
            self.assertEqual(failure.exception.code, "rate_limited")
            engine.release_browse()
            await link.browse(FOLDER)
            await link.close()


if __name__ == "__main__":
    unittest.main()
