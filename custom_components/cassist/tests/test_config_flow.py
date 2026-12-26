"""The pairing flow on Core's real flow manager, against the fake engine."""

import asyncio
import base64
import hashlib
import json
import logging
import socket
import struct
import tempfile
import time
import unittest
from contextlib import suppress
from dataclasses import replace
from pathlib import Path
from types import MappingProxyType
from unittest.mock import AsyncMock, Mock, patch

from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from homeassistant import loader
from homeassistant.config_entries import (
    SOURCE_RECONFIGURE,
    SOURCE_USER,
    ConfigEntries,
    ConfigEntry,
    ConfigEntryDisabler,
    ConfigEntryState,
)
from homeassistant.core import HomeAssistant
from homeassistant.data_entry_flow import FlowResultType, UnknownFlow
from homeassistant.helpers import (
    device_registry,
    entity_registry,
    frame,
    issue_registry,
    translation,
)
from homeassistant.util.file import WriteError

from custom_components import cassist
from custom_components.cassist import client, config_flow, handoff, issues
from custom_components.cassist._local_transport import DatesOnly, IdentityMismatch
from custom_components.cassist._player_types import RequestFailed
from custom_components.cassist._words import note_check
from custom_components.cassist.const import (
    CONF_PAIRING,
    DOMAIN,
    TITLE,
    WATCH_RETRY_CODES,
)
from custom_components.cassist.storage import PairingFile, StorageFailed
from custom_components.cassist.tests.fake_router import FakeRouter
from custom_components.cassist.tests.loopback_fixture import (
    b64,
    leaf,
    server_context,
    standard_key,
)

FORM, ABORT, CREATED = FlowResultType.FORM, FlowResultType.ABORT, FlowResultType.CREATE_ENTRY
WRITE = "homeassistant.helpers.storage.write_utf8_file_atomic"
TEXTS = json.loads((Path(cassist.__file__).parent / "strings.json").read_text(encoding="utf-8"))["config"]


def encode(value):
    raw = value if isinstance(value, bytes) else json.dumps(value).encode()
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode("ascii")


ENVELOPE = {"version": 1, "origin": "https://192.0.2.10:8443", "spkiSha256": "Z" * 42 + "U", "grant": "A" * 43}


class HandoffTest(unittest.TestCase):
    def test_address(self):
        for text in (
            "https://192.0.2.10:8443", " 192.0.2.10:8443/\n", "HTTPS://192.0.2.10:8443/",
        ):
            with self.subTest(text):
                self.assertEqual(handoff.read_address(text).authority, "192.0.2.10:8443")
        self.assertEqual(handoff.read_address("Player.example").port, 443)
        self.assertEqual(handoff.read_address("[2001:db8::1]:8443").host, "2001:db8::1")
        for text in (
            "", "/", "http://192.0.2.10:8443", "https://192.0.2.10:8443//", "192.0.2.10:0",
            "192.0.2.10:8443/path", "user@192.0.2.10", "192.0.2.010", "a b", "x" * 300, "https://https://a.example",
        ):
            with self.subTest(text), self.assertRaises(handoff.InvalidAddress) as failure:
                handoff.read_address(text)
            self.assertEqual(str(failure.exception), "")

    def test_code(self):
        code = encode(ENVELOPE)
        read = handoff.read_code(f" {code[:70]}\r\n  {code[70:]}\n")
        self.assertEqual(json.loads(read.envelope), ENVELOPE)
        self.assertEqual((read.pin, read.origin.authority), (ENVELOPE["spkiSha256"], "192.0.2.10:8443"))
        self.assertNotIn("A" * 43, repr(read))
        self.assertNotIn(read.mark, repr(read))

    def test_bad_codes(self):
        code = encode(ENVELOPE)
        raw = json.dumps(ENVELOPE)
        bad = {
            "empty": "", "blank": " \n", "cut": code[:-1], "half": code[:100], "padded": code + "=",
            "standard alphabet": code[:-1] + "+", "not ASCII": code + "é", "too long": "A" * 1400,
            "endless": " " * 100_000 + code, "not JSON": encode(b"synthetic"), "a list": encode([1]),
            "doubled key": encode(raw.replace('"version": 1', '"version": 1, "version": 1').encode()),
            "deep": encode(b"[" * 1000), "loose end": encode(raw.encode() + b" ")[:-1] + "B",
        } | {
            f"{key}={value!r}"[:40]: encode(ENVELOPE | {key: value}) for key, value in (
                ("version", 2), ("version", True), ("origin", "http://192.0.2.10"), ("origin", 1),
                ("origin", "https://192.0.2.10:8443/"), ("spkiSha256", "Z" * 43), ("grant", "A" * 42),
                ("grant", None), ("extra", 1),
            )
        } | {f"no {key}": encode({k: v for k, v in ENVELOPE.items() if k != key}) for key in ENVELOPE}
        for name, text in bad.items():
            with self.subTest(name), self.assertRaises(client.InvalidHandoff) as failure:
                handoff.read_code(text)
            self.assertEqual(str(failure.exception), "")
            self.assertTrue(failure.exception.__suppress_context__)


def async_fire_time(hass, seconds):
    """Run the timers that are due after so many seconds, without waiting."""
    due = hass.loop.time() + seconds
    for timer in list(hass.loop._scheduled):
        if not timer.cancelled() and "abandoned" in repr(timer._args) and timer.when() <= due:
            run, args = timer._callback, timer._args
            timer.cancel()
            run(*args)


class FlowTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        config = self.enterContext(tempfile.TemporaryDirectory())
        self.path = Path(config) / ".storage" / "cassist.pairings"
        self.hass = hass = HomeAssistant(config)
        self.addAsyncCleanup(hass.async_stop, force=True)
        hass.config.skip_pip = True
        loader.async_setup(hass)
        hass.config_entries = ConfigEntries(hass, {})
        frame.async_setup(hass)
        translation.async_setup(hass)
        device_registry.async_setup(hass)
        await issue_registry.async_load(hass)
        await hass.config_entries.async_initialize()
        await device_registry.async_load(hass)
        await entity_registry.async_load(hass)
        hass.data[loader.DATA_INTEGRATIONS][DOMAIN] = loader.Integration(
            hass, cassist.__name__, Path(cassist.__file__).parent,
            {"domain": DOMAIN, "name": "Synthetic Cassist", "version": "0.0.0", "config_flow": True},
        )
        hass.data[loader.DATA_COMPONENTS][DOMAIN] = cassist
        hass.data[loader.DATA_COMPONENTS][f"{DOMAIN}.config_flow"] = config_flow
        self.setups = []
        self.mock_entry()
        self.file = PairingFile.get(hass)
        self.engine = await self.enterAsyncContext(FakeRouter())
        self.flows = hass.config_entries.flow

    def mock_entry(self):
        self.enterContext(patch.object(cassist, "async_setup_entry", self.setup_entry))
        self.enterContext(patch.object(cassist, "async_unload_entry", AsyncMock(return_value=True)))
        self.delay = 0
        self.issues = Mock(raise_leftovers=AsyncMock(), recover=AsyncMock())
        self.enterContext(patch.object(config_flow, "issues", self.issues))

    async def setup_entry(self, hass, entry):
        """Note what the entry would find: its token, and a free player."""
        await asyncio.sleep(self.delay)
        pairing = await self.file.pairing(entry.data[CONF_PAIRING])
        self.setups.append((entry, pairing, self.engine.connections))
        return True

    async def core_saves(self):
        """Do now what Core does within about a second."""
        entries = self.hass.config_entries
        await entries._store.async_save(entries._data_to_save())

    async def tidy(self, used):
        await self.core_saves()
        await self.file.tidy(used)

    # Steps

    async def start(self, entry=None, source=SOURCE_RECONFIGURE):
        if entry is None:
            return await self.flows.async_init(DOMAIN, context={"source": SOURCE_USER})
        return await self.flows.async_init(
            DOMAIN, context={"source": source, "entry_id": entry.entry_id}, data=None,
        )

    async def submit(self, flow, code=None, address=None):
        """Send the form and, like the frontend, wait for the progress."""
        result = await self.flows.async_configure(flow["flow_id"], {
            "address": address or self.engine.origin, "code": code or self.engine.code(),
        })
        return await self.follow(result)

    async def follow(self, result):
        if result["type"] is FlowResultType.SHOW_PROGRESS:
            self.assertEqual(result["progress_action"], "pairing")
            await self.hass.async_block_till_done()
            result = await self.flows.async_configure(result["flow_id"])
        await self.hass.async_block_till_done()
        return result

    async def pair(self, entry=None, **more):
        return await self.submit(await self.start(entry), **more)

    async def added(self):
        result = await self.pair()
        self.assertIs(result["type"], CREATED)
        return result["result"]

    def disk(self):
        if not self.path.exists():
            return {"pairings": {}, "attempts": {}}
        return json.loads(self.path.read_text(encoding="utf-8"))["data"]

    def assert_form(self, result, step, errors, *, address=None):
        self.assertEqual((result["type"], result["step_id"], result["errors"]), (FORM, step, errors))
        self.assertIn(step, TEXTS["step"])
        for error in errors.values():
            self.assertIn(error, TEXTS["error"])
        suggested = {
            str(key): (key.description or {}).get("suggested_value") for key in result["data_schema"].schema
        }
        if step != "connect":
            self.assertEqual(suggested, {"address": address or self.engine.origin, "code": None})

    def assert_abort(self, result, reason):
        self.assertEqual((result["type"], result["reason"]), (ABORT, reason))
        self.assertIn(reason, TEXTS["abort"])
        self.assertNotIn("translation_domain", result)

    def assert_leftover(self, name=None):
        """A repair, the mark in the file, and no token."""
        (attempt,) = (one for one, record in self.disk()["attempts"].items() if record["handle"] is None)
        begun = self.disk()["attempts"][attempt]["begun"]
        self.assertLess(abs(time.time() - begun), 60)
        self.issues.leftover.assert_called_once_with(self.hass, attempt, name, begun)

    def assert_clean(self):
        self.issues.leftover.assert_not_called()
        self.assertEqual((self.disk()["pairings"], self.disk()["attempts"]), ({}, {}))

    # Adding

    async def test_add(self):
        flow = await self.start()
        self.assertEqual((flow["type"], flow["step_id"], flow["errors"]), (FORM, "user", {}))
        self.issues.raise_leftovers.assert_awaited_once_with(self.hass)
        result = await self.submit(flow)
        self.assertIs(result["type"], CREATED)
        entry = result["result"]
        self.assertEqual((entry.title, entry.unique_id, dict(entry.options)), (TITLE, self.engine.pin, {}))
        self.assertEqual(entry.data.keys(), {CONF_PAIRING})
        ((seen, pairing, connections),) = self.setups
        self.assertIs(seen, entry)
        self.assertEqual((pairing.watched, connections), (True, 0))
        self.assertEqual((self.engine.pairings, self.engine.upgrades, self.engine.requests), (1, 1, []))
        self.issues.leftover.assert_not_called()
        # After a crash now, the entry proves that the attempt worked.
        self.assertEqual(await PairingFile(self.hass).leftovers({entry.data[CONF_PAIRING]}), [])

    async def test_view_only_player_can_be_added(self):
        self.engine.right = "read"
        self.assertIs((await self.pair())["type"], CREATED)

    async def test_address_without_scheme(self):
        result = await self.pair(address=self.engine.origin.removeprefix("https://") + "/ ")
        self.assertIs(result["type"], CREATED)

    async def test_nothing_is_sent_for_bad_input(self):
        flow = await self.start()
        code = self.engine.code()
        origin = self.engine.origin
        for address, text, errors, shown in (
            ("player example", code, {"address": "invalid_address"}, "player example"),
            ("player example", code[:-9], {"address": "invalid_address", "code": "invalid_code"}, "player example"),
            (origin, code[:-9], {"code": "invalid_code"}, origin),
            ("https://192.0.2.10:8443", code, {"address": "address_mismatch"}, "https://192.0.2.10:8443"),
            ("https://127.0.0.1:1", code, {"address": "address_mismatch"}, "https://127.0.0.1:1"),
            (origin.replace("https://", ""), "x", {"code": "invalid_code"}, origin),
        ):
            with self.subTest(errors):
                self.assert_form(await self.submit(flow, text, address), "user", errors, address=shown)
        self.assertEqual((self.engine.pairings, self.engine.upgrades), (0, 0))
        self.assert_clean()
        # The code is still good.
        self.assertIs((await self.submit(flow, code))["type"], CREATED)

    async def test_code_in_the_address_field_is_not_shown_again(self):
        code = self.engine.code()
        result = await self.pair(code=code, address=code)
        self.assertEqual(result["errors"], {"address": "invalid_address"})
        self.assertFalse(any(key.description for key in result["data_schema"].schema))
        self.assertNotIn(code, repr(result))

    async def test_already_configured(self):
        entry = await self.added()
        self.hass.config_entries.async_update_entry(entry, title="Synthetic name")
        result = await self.pair()
        self.assert_abort(result, "already_configured")
        self.assertEqual(result["description_placeholders"], {"name": "Synthetic name"})
        self.assertEqual(self.engine.pairings, 1)
        self.issues.leftover.assert_not_called()

    async def test_wrong_pin_sends_nothing(self):
        flow = await self.start()
        code = self.engine.code(pin="Z" * 42 + "U")
        for _ in range(2):  # not sent, so it may be tried again
            self.assert_form(await self.submit(flow, code), "user", {"address": "not_confirmed"})
        self.assertEqual(self.engine.pairings, 0)
        self.assert_clean()

    async def test_somebody_who_hangs_up_is_not_called_absent_or_wrong(self):
        """As Cassist does when too many call at once. Nothing was sent, so the code stays good."""
        flow = await self.start()
        code = self.engine.code()
        silent = asyncio.Event()

        async def hang_up(_reader, writer):
            writer.close()

        async def reset(_reader, writer):
            writer.transport.get_extra_info("socket").setsockopt(
                socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
            writer.transport.abort()

        async def after_a_byte(reader, writer):
            await reader.read(1)
            writer.close()

        async def say_nothing(_reader, writer):
            await silent.wait()
            writer.close()

        real = client.open_pinned
        for answer, error in (
            (hang_up, "connection_closed"), (reset, "connection_closed"), (after_a_byte, "connection_closed"),
            (say_nothing, "cannot_reach"),
        ):
            silent.clear()
            server = await asyncio.start_server(answer, "127.0.0.1", 0)
            port = server.sockets[0].getsockname()[1]
            with (
                self.subTest(answer.__name__), patch.object(client, "_IO_TIMEOUT", 0.3),
                patch.object(client, "open_pinned", lambda origin, pin, port=port: real(replace(origin, port=port), pin)),
            ):
                self.assert_form(await self.submit(flow, code), "user", {"address": error})
            silent.set()
            server.close()
        self.assertEqual(self.engine.pairings, 0)
        self.assert_clean()
        self.assertIs((await self.submit(flow, code))["type"], CREATED)

    async def test_no_answer_keeps_the_code_good(self):
        flow = await self.start()
        code = self.engine.code()
        with patch.object(client, "open_pinned", side_effect=OSError):
            self.assert_form(await self.submit(flow, code), "user", {"address": "cannot_reach"})
        self.assert_clean()
        self.assertIs((await self.submit(flow, code))["type"], CREATED)
        self.assertEqual(self.engine.pairings, 1)

    async def test_refused_code_is_not_sent_again(self):
        self.engine.pairing = "refuse"
        flow = await self.start()
        code = self.engine.code()
        for _ in range(2):
            self.assert_form(await self.submit(flow, code), "user", {"code": "code_refused"})
        self.assertEqual(self.engine.pairings, 1)
        self.assert_clean()

    async def test_uncertain_result_is_never_retried(self):
        for number, pairing in enumerate(("lose_reply", "busy"), 1):
            with self.subTest(pairing):
                self.engine.pairing = pairing
                code = self.engine.code()
                self.issues.leftover.reset_mock()
                result = await self.pair(code=code)
                self.assert_abort(result, "pairing_uncertain")
                self.assertEqual(self.engine.pairings, number)
                self.issues.leftover.assert_called_once()
                # Not even by hand, with a player that would accept it.
                self.engine.pairing = "accept"
                self.assert_form(await self.pair(code=code), "user", {"code": "code_refused"})
                self.assertEqual(self.engine.pairings, number)
        self.assertEqual((self.engine.upgrades, self.disk()["pairings"]), (0, {}))
        self.assertEqual(len(self.disk()["attempts"]), 2)

    async def test_same_form_sent_twice_at_once(self):
        flow = await self.start()
        user_input = {"address": self.engine.origin, "code": self.engine.code()}
        results = await asyncio.gather(
            *(self.flows.async_configure(flow["flow_id"], dict(user_input)) for _ in range(2))
        )
        self.assertEqual([one["type"] for one in results], [FlowResultType.SHOW_PROGRESS] * 2)
        self.assertIs((await self.follow(results[0]))["type"], CREATED)
        self.assertEqual(self.engine.pairings, 1)

    async def test_nothing_is_sent_if_the_mark_cannot_be_saved(self):
        flow = await self.start()
        code = self.engine.code()
        with (
            patch(WRITE, side_effect=WriteError("synthetic")), self.assertLogs(level="ERROR"),
            self.assertRaises(StorageFailed),
        ):
            await self.submit(flow, code)
        self.assertEqual(self.engine.pairings, 0)
        self.assertIs((await self.submit(flow, code))["type"], CREATED)

    async def test_token_that_cannot_be_saved_is_uncertain(self):
        with patch.object(PairingFile, "save", side_effect=StorageFailed):
            self.assert_abort(await self.pair(), "pairing_uncertain")
        self.assert_leftover()
        self.assertEqual(self.engine.pairings, 1)

    # The check after pairing

    async def test_paired_but_closed_then_open(self):
        for upgrade in ("503", "429"):
            with self.subTest(upgrade):
                self.engine.upgrade = upgrade
                flow = await self.start()
                self.assert_form(await self.submit(flow), "connect", {})
                sent = self.engine.pairings
                result = await self.flows.async_configure(flow["flow_id"], {})
                self.assert_form(result, "connect", {"base": "still_closed"})
                self.engine.upgrade = "accept"
                result = await self.flows.async_configure(flow["flow_id"], {})
                await self.hass.async_block_till_done()
                self.assertIs(result["type"], CREATED)
                self.assertEqual(self.engine.pairings, sent)
                self.assertTrue(self.setups[-1][1].watched)
                await self.hass.config_entries.async_remove(result["result"].entry_id)
        self.issues.leftover.assert_not_called()

    async def test_failures_after_pairing(self):
        for change, reason in (
            ({"right": "none"}, "update_needed"), ({"upgrade": "no_echo"}, "update_needed"),
            ({"upgrade": "double_echo"}, "update_needed"), ({"upgrade": "401"}, "pairing_uncertain"),
        ):
            with self.subTest(change), patch.multiple(self.engine, **change):
                self.issues.leftover.reset_mock()
                result = await self.pair()
                self.assert_abort(result, reason)
                self.issues.leftover.assert_called_once()
                self.assertEqual((self.disk()["pairings"], self.engine.connections), ({}, 0))
        self.assertEqual(self.setups, [])

    async def test_errors_after_pairing(self):
        for error, reason in (
            (client.ProtocolFailure(), "update_needed"), (IdentityMismatch(), "pairing_uncertain"),
            (StorageFailed(), "pairing_uncertain"), (RuntimeError("synthetic"), "pairing_uncertain"),
        ):
            expected = self.assertLogs if type(error) is RuntimeError else self.assertNoLogs
            with (
                self.subTest(error=error), patch.object(config_flow, "open_router", side_effect=error),
                expected(config_flow._LOGGER, "ERROR"),
            ):
                self.assert_abort(await self.pair(), reason)
                self.assertEqual(self.disk()["pairings"], {})
        self.assertEqual(self.issues.leftover.call_count, 4)

    async def test_a_newer_player_needs_an_update_of_both(self):
        part = self.engine._next_part
        with patch.object(self.engine, "_next_part", lambda: part() | {"changed": "from the future"}):
            self.assert_abort(await self.pair(), "update_needed")
        self.assertEqual((self.disk()["pairings"], self.engine.connections), ({}, 0))
        self.assert_leftover()

    async def test_unexpected_error_while_pairing_is_uncertain(self):
        with (
            patch.object(client, "pair", side_effect=RuntimeError("synthetic detail")),
            self.assertLogs(config_flow._LOGGER, "ERROR") as logs,
        ):
            self.assert_abort(await self.pair(), "pairing_uncertain")
        self.assertNotIn("synthetic detail", "".join(logs.output))
        self.assert_leftover()

    async def test_watch_errors(self):
        for code, step in (
            *((code, "connect") for code in WATCH_RETRY_CODES), ("not_found", "update_needed"),
            *((code, "update_needed") for code in (
                "forbidden", "unsupported_operation", "capability_unsupported", "invalid_request", "cursor_expired",
            )),
        ):
            link = Mock(watch=AsyncMock(side_effect=RequestFailed(code)), close=AsyncMock())
            with self.subTest(code), patch.object(config_flow, "open_router", AsyncMock(return_value=link)):
                flow = await self.start()
                result = await self.submit(flow)
                if step == "connect":
                    self.assert_form(result, "connect", {})
                    self.flows.async_abort(flow["flow_id"])
                    await self.hass.async_block_till_done()
                else:
                    self.assert_abort(result, step)
                link.close.assert_awaited_once()

    async def test_way_out_of_an_unusable_file(self):
        good = {"pairings": {}, "attempts": {}, "sent": {}}

        async def recover(_hass):
            await self.file.recover()

        self.issues.recover = recover
        for name, version, data in (("newer", 2, good), ("shape", 1, {"pairings": {}}), ("broken", 1, None)):
            with self.subTest(name):
                entry = await self.added()
                self.assert_abort(await self.pair(entry), "reconfigure_successful")  # two flows, both ended
                sent = self.engine.pairings
                content = "{" if data is None else json.dumps(
                    {"version": version, "minor_version": 1, "key": "cassist.pairings", "data": data})
                self.path.write_text(content, encoding="utf-8")
                await self.core_saves()
                if name != "broken":  # Core itself sets broken JSON aside
                    flow = await self.start()
                    with self.assertRaises(StorageFailed):  # an entry may still need the file
                        await self.submit(flow, self.engine.code(pin="Z" * 42 + "U"))
                    self.assertEqual((self.path.read_text(), self.engine.pairings), (content, sent))
                    self.flows.async_abort(flow["flow_id"])
                remove = PairingFile.remove

                async def removing(file, *args, remove=remove):
                    with suppress(StorageFailed):  # as the runtime does
                        await remove(file, *args)

                with patch.object(PairingFile, "remove", removing):
                    await self.hass.config_entries.async_remove(entry.entry_id)
                await self.core_saves()
                self.assertIs((await self.pair())["type"], CREATED)
                (entry,) = self.hass.config_entries.async_entries(DOMAIN)
                kept = [path.read_text() for path in self.path.parent.glob("cassist.pairings.*")]
                self.assertEqual(kept, [content] if name == "newer" else [])
                for path in self.path.parent.glob("cassist.pairings.*"):
                    path.unlink()
                await self.hass.config_entries.async_remove(entry.entry_id)
                await self.core_saves()

    async def test_unexpected_error_of_the_recovery_does_not_stop_pairing(self):
        self.issues.recover.side_effect = RuntimeError("synthetic detail")
        with self.assertLogs(config_flow._LOGGER, "ERROR") as logs:
            self.assertIs((await self.pair())["type"], CREATED)
        self.assertEqual(len(logs.output), 2)  # at opening and before sending
        self.assertNotIn("synthetic detail", "".join(logs.output))

    async def test_unusable_file_is_set_aside_at_opening_and_before_sending(self):
        async def recover(_hass):
            await self.file.recover()

        self.issues.recover = recover
        self.path.parent.mkdir(exist_ok=True)
        await self.core_saves()
        flow = None
        for number in (1, 2):
            self.path.write_text('{"version": 2}', encoding="utf-8")
            if flow is None:
                flow = await self.start()
            else:  # the window was open before the file became unusable
                self.assert_form(await self.submit(flow, self.engine.code(pin="Z" * 42 + "U")),
                                 "user", {"address": "not_confirmed"})
            self.assertEqual(len(list(self.path.parent.glob("cassist.pairings.newer.*"))), number)
        self.assertEqual(self.engine.pairings, 0)

    async def test_unreadable_file_does_not_stop_the_form(self):
        self.issues.raise_leftovers.side_effect = self.issues.recover.side_effect = StorageFailed
        self.assert_form_without_address(await self.start(), "user")
        entry = await self.added()
        with patch.object(PairingFile, "pairing", side_effect=StorageFailed):
            self.assert_form_without_address(await self.start(entry), "reconfigure")

    def assert_form_without_address(self, result, step):
        self.assertEqual((result["type"], result["step_id"], result["errors"]), (FORM, step, {}))
        self.assertFalse(any(key.description for key in result["data_schema"].schema))

    async def test_unsent_code_stays_good_if_that_cannot_be_written(self):
        flow = await self.start()
        code = self.engine.code()
        end = PairingFile.end_attempt

        async def failing(file, attempt, **more):
            with patch(WRITE, side_effect=WriteError("synthetic")):
                await end(file, attempt, **more)

        with (
            patch.object(client, "open_pinned", side_effect=OSError),
            patch.object(PairingFile, "end_attempt", failing), self.assertLogs(level="ERROR"),
        ):
            self.assert_form(await self.submit(flow, code), "user", {"address": "cannot_reach"})
        self.assertEqual(len(self.disk()["attempts"]), 1)
        other = await self.start()
        self.flows.async_abort(other["flow_id"])
        await self.hass.async_block_till_done()
        self.assert_clean()  # closing any window writes it
        self.assertIs((await self.submit(flow, code))["type"], CREATED)

    # Finishing twice

    def assert_finished_once(self, results):
        self.assertEqual([type(one) for one in results].count(UnknownFlow), 1)
        (entry,) = self.hass.config_entries.async_entries(DOMAIN)
        self.assertEqual({one[0] for one in self.setups}, {entry})
        self.assertIsNotNone(self.setups[-1][1])
        self.assertEqual(self.disk()["pairings"].keys() & {entry.data[CONF_PAIRING]}, {entry.data[CONF_PAIRING]})
        self.assertEqual(self.flows.async_progress(), [])
        self.assertEqual(self.engine.connections, 0)
        self.issues.leftover.assert_not_called()

    async def twice(self, flow, user_input=None):
        results = await asyncio.gather(
            *(self.flows.async_configure(flow["flow_id"], user_input) for _ in range(2)), return_exceptions=True,
        )
        await self.hass.async_block_till_done()
        return results

    async def test_try_again_sent_twice(self):
        self.delay = 0.05
        for entry in (None, "again"):
            with self.subTest(entry):
                if entry:
                    (entry,) = self.hass.config_entries.async_entries(DOMAIN)
                self.setups.clear()
                self.engine.upgrade = "503"
                flow = await self.start(entry)
                self.assert_form(await self.submit(flow), "connect", {})
                self.engine.upgrade = "accept"
                results = await self.twice(flow, {})
                self.assert_finished_once(results)

    async def test_end_of_the_progress_asked_for_twice(self):
        self.delay = 0.05
        for entry in (None, "again"):
            with self.subTest(entry):
                if entry:
                    (entry,) = self.hass.config_entries.async_entries(DOMAIN)
                self.setups.clear()
                flow = await self.start(entry)
                await self.flows.async_configure(flow["flow_id"], {
                    "address": self.engine.origin, "code": self.engine.code(),
                })
                await self.hass.async_block_till_done()
                self.assert_finished_once(await self.twice(flow))

    async def test_window_closed_during_a_slow_setup(self):
        self.delay = 0.05
        flow = await self.start()
        await self.flows.async_configure(flow["flow_id"], {
            "address": self.engine.origin, "code": self.engine.code(),
        })
        await self.hass.async_block_till_done()
        finishing = asyncio.create_task(self.flows.async_configure(flow["flow_id"]))
        await asyncio.sleep(0.01)
        self.flows.async_abort(flow["flow_id"])
        await asyncio.gather(finishing, return_exceptions=True)
        await self.hass.async_block_till_done()
        self.issues.leftover.assert_not_called()
        self.assertIsNotNone(self.setups[-1][1])

    async def test_browser_disconnects_while_core_sets_up_the_entry(self):
        """If Core never saves the entry, its loss is not silent."""
        self.delay = 3600
        flow = await self.start()
        await self.flows.async_configure(flow["flow_id"], {
            "address": self.engine.origin, "code": self.engine.code(),
        })
        await self.hass.async_block_till_done()
        entries = self.hass.config_entries
        with patch.object(entries, "_async_schedule_save"):
            request = asyncio.create_task(self.flows.async_configure(flow["flow_id"]))
            async with asyncio.timeout(2):
                while not entries.async_entries(DOMAIN):
                    await asyncio.sleep(0)
                await asyncio.sleep(0.01)
            request.cancel()
            with self.assertRaises(asyncio.CancelledError), self.assertLogs(level="ERROR"):
                await request
            (entry,) = entries.async_entries(DOMAIN)
            self.assertIs(entry.state, ConfigEntryState.SETUP_ERROR)
            self.delay = 0
            self.assertTrue(await entries.async_reload(entry.entry_id))
        handle = entry.data[CONF_PAIRING]
        await self.file.tidy({handle})  # as after a live minute
        self.assertEqual(await self.file.leftovers({handle}), [])
        # A crash: another Core on the same files.
        again = HomeAssistant(self.hass.config.config_dir)
        self.addAsyncCleanup(again.async_stop, force=True)
        loader.async_setup(again)
        again.config_entries = ConfigEntries(again, {})
        await again.config_entries.async_initialize()
        self.assertEqual(again.config_entries.async_entries(DOMAIN), [])
        (left,) = await PairingFile.get(again).leftovers(set())
        self.assertIsNone(left.name)
        await PairingFile.get(again).end_attempt(left.attempt)
        self.assertEqual((self.disk()["pairings"], self.disk()["attempts"]), ({}, {}))

    async def another_core(self):
        """A restart: another Core on the same files."""
        again = HomeAssistant(self.hass.config.config_dir)
        self.addAsyncCleanup(again.async_stop, force=True)
        again.config.skip_pip = True
        loader.async_setup(again)
        again.config_entries = ConfigEntries(again, {})
        frame.async_setup(again)
        translation.async_setup(again)
        device_registry.async_setup(again)
        await issue_registry.async_load(again)
        await again.config_entries.async_initialize()
        await device_registry.async_load(again)
        await entity_registry.async_load(again)
        again.data[loader.DATA_INTEGRATIONS][DOMAIN] = self.hass.data[loader.DATA_INTEGRATIONS][DOMAIN]
        again.data[loader.DATA_COMPONENTS].update(self.hass.data[loader.DATA_COMPONENTS])
        self.hass, self.flows, self.file = again, again.config_entries.flow, PairingFile.get(again)

    async def test_key_of_a_player_that_core_removed_without_us(self):
        self.issues.recover = lambda hass: PairingFile.get(hass).recover()
        entry = await self.added()
        await self.tidy({entry.data[CONF_PAIRING]})
        with patch.object(ConfigEntry, "async_remove", AsyncMock()):  # our files are missing
            await self.hass.config_entries.async_remove(entry.entry_id)
        await self.core_saves()
        self.assertEqual(len(self.disk()["pairings"]), 1)
        await self.another_core()
        flow = await self.start()
        self.assertEqual((flow["type"], self.disk()["pairings"]), (FORM, {}))
        self.assertEqual(len(self.disk()["orphaned"]), 1)
        self.assertIs((await self.submit(flow))["type"], CREATED)
        self.assertEqual(len(self.disk()["pairings"]), 1)

    async def test_key_of_a_player_that_does_not_run_stays(self):
        entry = await self.added()
        await self.tidy({entry.data[CONF_PAIRING]})
        for state in ("disabled", "failed"):
            with self.subTest(state):
                if state == "disabled":
                    await self.hass.config_entries.async_set_disabled_by(entry.entry_id, ConfigEntryDisabler.USER)
                else:
                    with patch.object(cassist, "async_setup_entry", side_effect=RuntimeError("synthetic")), \
                            self.assertLogs(level="ERROR"):
                        await self.hass.config_entries.async_set_disabled_by(entry.entry_id, None)
                    self.assertIs(entry.state, ConfigEntryState.SETUP_ERROR)
                # Each proof alone is enough: first Core's list, then its file.
                self.core_forgets()
                self.assertEqual((await self.file.recover()).orphaned, [])
                await self.core_saves()
                with patch.object(self.hass.config_entries, "async_entries", return_value=[]):
                    self.assertEqual((await self.file.recover()).orphaned, [])
                self.assertEqual(self.disk()["pairings"].keys(), {entry.data[CONF_PAIRING]})

    def core_forgets(self):
        self.path.with_name("core.config_entries").write_text('{"data": {"entries": []}}', encoding="utf-8")

    # Closing the window

    async def test_close_the_form(self):
        flow = await self.start()
        self.flows.async_abort(flow["flow_id"])
        self.assert_clean()

    async def test_close_while_the_mark_is_saved(self):
        flow = await self.start()
        sending = asyncio.create_task(self.submit(flow))
        await asyncio.sleep(0)
        self.flows.async_abort(flow["flow_id"])
        with self.assertRaises(UnknownFlow):
            await sending
        await self.hass.async_block_till_done()
        self.assertEqual(self.engine.pairings, 0)
        self.assert_clean()

    async def test_close_while_pairing(self):
        flow = await self.start()
        await self.flows.async_configure(flow["flow_id"], {
            "address": self.engine.origin, "code": self.engine.code(),
        })
        await self.engine.until(lambda: self.engine.pairings == 1)
        self.flows.async_abort(flow["flow_id"])
        await self.hass.async_block_till_done()
        self.assert_leftover()
        self.assertEqual(self.disk()["pairings"], {})

    async def test_close_after_pairing_before_the_end_was_shown(self):
        flow = await self.start()
        await self.flows.async_configure(flow["flow_id"], {
            "address": self.engine.origin, "code": self.engine.code(),
        })
        await self.hass.async_block_till_done()
        self.assertEqual(len(self.disk()["pairings"]), 1)
        self.flows.async_abort(flow["flow_id"])
        await self.hass.async_block_till_done()
        self.assert_leftover()
        self.assertEqual((self.disk()["pairings"], self.setups), ({}, []))

    async def test_close_while_trying_again(self):
        self.engine.upgrade = "503"
        flow = await self.start()
        await self.submit(flow)
        self.engine.upgrade = "accept"
        trying = asyncio.create_task(self.flows.async_configure(flow["flow_id"], {}))
        await self.engine.until(lambda: self.engine.upgrades == 2)
        self.flows.async_abort(flow["flow_id"])
        with self.assertRaises(UnknownFlow):
            await trying
        await self.hass.async_block_till_done()
        self.assert_leftover()
        self.assertEqual((self.disk()["pairings"], self.engine.connections), ({}, 0))

    async def test_window_that_disappeared(self):
        self.engine.upgrade = "503"
        flow = await self.start()
        await self.submit(flow)
        async_fire_time(self.hass, config_flow._ABANDONED_SECONDS - 60)
        self.assertEqual(len(self.flows.async_progress()), 1)
        async_fire_time(self.hass, config_flow._ABANDONED_SECONDS + 1)
        await self.hass.async_block_till_done()
        self.assert_leftover()
        self.assertEqual(self.flows.async_progress(), [])

    async def test_second_window_for_the_same_new_player(self):
        """One after the other. The first one has paired, but could not connect."""
        first, second = await self.start(), await self.start()
        self.engine.upgrade = "503"
        await self.submit(first)
        self.engine.upgrade = "accept"
        self.assertIs((await self.submit(second))["type"], CREATED)
        # Core has closed the first one, which had paired too.
        self.issues.leftover.assert_called_once()
        self.assertEqual(len(self.disk()["pairings"]), 1)
        self.assertEqual(len(self.hass.config_entries.async_entries(DOMAIN)), 1)

    # Pairing again

    async def test_two_windows_that_pair_at_the_same_moment(self):
        """The second one is told, and its code stays good."""
        first, second = await self.start(), await self.start()
        code, go_on, pair = self.engine.code(), asyncio.Event(), client.pair

        async def slow(*arguments):
            await go_on.wait()
            return await pair(*arguments)

        with patch.object(client, "pair", slow):
            progress = await self.flows.async_configure(
                first["flow_id"], {"address": self.engine.origin, "code": self.engine.code()})
            self.assertIs(progress["type"], FlowResultType.SHOW_PROGRESS)
            # Not submit(): it would wait for the first one, too.
            refused = await self.flows.async_configure(second["flow_id"], {"address": self.engine.origin, "code": code})
            self.assert_form(refused, "user", {"base": "being_paired"})
            self.assertEqual(self.engine.pairings, 0)
            # The first one leaves. Then the second one can go on with the same code.
            self.flows.async_abort(first["flow_id"])
            await self.hass.async_block_till_done()
        self.assertIs((await self.submit(second, code))["type"], CREATED)
        self.assertEqual((self.engine.pairings, self.hass.data["cassist_pairing"]), (1, {}))

    async def test_wrong_dates_are_no_stranger(self):
        entry = await self.added()
        flow = await self.start(entry)
        with patch.object(client, "open_pinned", side_effect=DatesOnly):
            result = await self.submit(flow)
        self.assert_form(result, "reconfigure", {"address": "not_confirmed"})
        self.assertEqual(result["description_placeholders"]["page"], "Cassist's web page")  # not proven either
        self.flows.async_abort(flow["flow_id"])
        self.assert_form(await self.start(entry), "reconfigure", {})

    async def test_a_false_device_at_the_saved_address_gets_no_byte_of_the_code(self):
        """The saved address is filled in unchecked. The key in the code decides, before anything is sent."""
        entry = await self.added()
        self.hass.data.pop("cassist_checked")  # as after a restart
        self.engine._server.close()
        key, received, met = standard_key(), [], []
        context = server_context(leaf(key, "127.0.0.1", False), key)
        context.sni_callback = lambda *_: met.append(1)  # each handshake, also one that we end at once

        async def take(reader, writer):
            with suppress(OSError):
                received.append(await reader.read(65536))
            writer.transport.abort()

        port = int(self.engine.origin.rpartition(":")[2])
        async with await asyncio.start_server(take, "127.0.0.1", port, ssl=context):
            flow = await self.start(entry)
            self.assert_form(flow, "reconfigure", {})  # filled in, but not linked or called right
            self.assertEqual(flow["description_placeholders"]["address"], "the one that Cassist showed after the installation")
            self.assertNotIn("127.0.0.1", flow["description_placeholders"]["page"])
            self.assert_form(await self.submit(flow), "reconfigure", {"address": "not_confirmed"})
            await asyncio.sleep(0.05)  # for whatever may still be on the loopback
            self.assertEqual((len(met), b"".join(received)), (1, b""))
            # From now on it is known that a stranger answers there.
            self.flows.async_abort(flow["flow_id"])
            flow = await self.start(entry)
            self.assertEqual((flow["errors"], flow["description_placeholders"]["stranger"]), ({"base": "stranger"}, self.engine.origin))
            # The control: with its own key in the code, the same device does get the request.
            spki = key.public_key().public_bytes(Encoding.DER, PublicFormat.SubjectPublicKeyInfo)
            other = await self.start()
            await self.submit(other, self.engine.code(pin=b64(hashlib.sha256(spki).digest())))
            self.assertIn(b"grant", b"".join(received))

    async def test_another_key_right_after_the_code_was_accepted(self):
        """The page about an uncertain pairing must not lead to whoever answered then."""
        entry = await self.added()
        flow = await self.start(entry)
        self.assertEqual(flow["description_placeholders"]["address"], self.engine.origin)
        with patch.object(config_flow, "open_router", side_effect=IdentityMismatch):
            result = await self.submit(flow)
        self.assert_abort(result, "pairing_uncertain_again")
        shown = result["description_placeholders"]
        self.assertEqual((shown["page"], shown["address"]), (
            "Cassist's web page", "the one that Cassist showed after the installation"))
        await self.hass.async_block_till_done()
        flow = await self.start(entry)
        self.assertEqual(flow["errors"], {"base": "stranger"})

    async def test_an_answer_that_refuses_is_still_from_cassist(self):
        """A stranger was there before. Now Cassist itself says no, so nobody may be sent away from it."""
        entry = await self.added()
        note_check(self.hass, entry, self.engine.pin, self.engine.origin, False)
        flow = await self.start(entry)
        self.assertEqual(flow["errors"], {"base": "stranger"})
        self.engine.pairing = "refuse"
        self.assert_form(await self.submit(flow), "reconfigure", {"code": "code_refused"})
        self.flows.async_abort(flow["flow_id"])
        self.assert_form(await self.start(entry), "reconfigure", {})

    async def test_what_is_known_of_one_address_says_nothing_of_another(self):
        entry = await self.added()
        note_check(self.hass, entry, self.engine.pin, self.engine.origin, False)
        note_check(self.hass, entry, self.engine.pin, "https://127.0.0.1:1", True)
        self.assertEqual((await self.start(entry))["errors"], {"base": "stranger"})

    async def test_reconfigure_keeps_the_entry(self):
        entry = await self.added()
        self.hass.config_entries.async_update_entry(entry, title="Synthetic name")
        old = entry.data[CONF_PAIRING]
        flow = await self.start(entry)
        self.assert_form(flow, "reconfigure", {})
        self.assertEqual(flow["description_placeholders"]["name"], "Synthetic name")
        self.assert_abort(await self.submit(flow), "reconfigure_successful")
        self.assertEqual((entry.title, entry.unique_id), ("Synthetic name", self.engine.pin))
        new = entry.data[CONF_PAIRING]
        self.assertNotEqual(new, old)
        self.assertEqual([one[0] for one in self.setups], [entry, entry])
        self.assertEqual(self.setups[1][2], 0)
        # The old token goes once the entry is surely saved.
        self.assertEqual(self.disk()["pairings"].keys(), {old, new})
        await self.tidy({new})
        self.assertEqual(self.disk()["pairings"].keys(), {new})
        self.assertEqual(self.disk()["attempts"], {})
        self.issues.leftover.assert_not_called()

    async def test_pairing_again_twice_leaves_no_false_repair(self):
        entry = await self.added()
        for _ in range(2):
            self.assert_abort(await self.pair(entry), "reconfigure_successful")
        self.assertEqual(await PairingFile(self.hass).leftovers({entry.data[CONF_PAIRING]}), [])

    async def test_second_window_ends_when_one_has_paired_again(self):
        entry = await self.added()
        self.engine.upgrade = "503"
        waiting, unused = await self.start(entry), await self.start(entry)
        self.assert_form(await self.submit(waiting), "connect", {})
        self.engine.upgrade = "accept"
        self.assert_abort(await self.pair(entry), "reconfigure_successful")
        self.assertEqual(self.flows.async_progress(), [])
        self.issues.leftover.assert_called_once()  # only one of the two had paired
        self.assertNotIn(unused["flow_id"], self.flows._progress)
        await self.tidy({entry.data[CONF_PAIRING]})
        self.assertEqual(self.disk()["pairings"].keys(), {entry.data[CONF_PAIRING]})
        self.assertEqual(len(self.disk()["attempts"]), 1)  # of the closed window

    async def other_player(self):
        entry = ConfigEntry(
            data={CONF_PAIRING: await self.file.save(self.engine.credentials())}, domain=DOMAIN, title="Other",
            discovery_keys=MappingProxyType({}), minor_version=1, options={}, source=SOURCE_USER,
            subentries_data=None, unique_id="Z" * 42 + "U", version=1,
        )
        await self.hass.config_entries.async_add(entry)
        return entry

    async def test_windows_of_other_players_stay_open(self):
        entry = await self.added()
        other, adding = await self.start(await self.other_player()), await self.start()
        same = await self.start(entry)
        self.assert_abort(await self.pair(entry), "reconfigure_successful")
        self.assertEqual(
            {flow["flow_id"] for flow in self.flows.async_progress()}, {other["flow_id"], adding["flow_id"]},
        )
        self.assertNotIn(same["flow_id"], self.flows._progress)
        self.issues.leftover.assert_not_called()

    def after_adopt(self, action):
        """Do something at the one moment between the last write and the change."""
        adopt = PairingFile.adopt

        async def adopting(file, *args):
            await adopt(file, *args)
            await action()

        return patch.object(PairingFile, "adopt", adopting)

    async def test_window_closed_during_the_last_write(self):
        entry = await self.added()
        old = entry.data[CONF_PAIRING]
        flow = await self.start(entry)

        async def close():
            self.flows.async_abort(flow["flow_id"])

        with self.after_adopt(close), self.assertRaises(UnknownFlow):
            await self.submit(flow)
        await self.hass.async_block_till_done()
        self.assertEqual((entry.data[CONF_PAIRING], self.disk()["pairings"].keys()), (old, {old}))
        self.assert_leftover(TITLE)
        self.assertEqual(len(self.setups), 1)

    async def test_entry_removed_during_the_last_write(self):
        entry = await self.added()

        async def remove():
            await self.hass.config_entries.async_remove(entry.entry_id)

        with self.after_adopt(remove):
            self.assert_abort(await self.pair(entry), "pairing_uncertain")
        self.assertEqual((self.disk()["pairings"], self.flows.async_progress()), ({}, []))
        self.assert_leftover()

    async def test_request_cancelled_during_the_last_write_can_be_repeated(self):
        entry = await self.added()
        self.engine.upgrade = "503"
        flow = await self.start(entry)
        self.assert_form(await self.submit(flow), "connect", {})
        self.engine.upgrade = "accept"
        reached = asyncio.Event()

        async def hang():
            reached.set()
            await asyncio.Event().wait()

        with self.after_adopt(hang):
            request = asyncio.create_task(self.flows.async_configure(flow["flow_id"], {}))
            await reached.wait()
            request.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await request
        self.assert_abort(await self.flows.async_configure(flow["flow_id"], {}), "reconfigure_successful")
        await self.hass.async_block_till_done()
        self.assertIsNotNone(await self.file.pairing(entry.data[CONF_PAIRING]))
        self.issues.leftover.assert_not_called()

    async def test_token_follows_the_one_the_entry_has_at_the_end(self):
        entry = await self.added()
        self.engine.upgrade = "503"
        flow = await self.start(entry)
        await self.submit(flow)
        self.engine.upgrade = "accept"
        # The entry gets another token in the meantime.
        attempt = await self.file.begin_attempt(TITLE)
        middle = await self.file.save(self.engine.credentials(), attempt=attempt)
        await self.file.adopt(attempt, middle, entry.data[CONF_PAIRING])
        self.hass.config_entries.async_update_entry(entry, data={CONF_PAIRING: middle})
        self.assert_abort(await self.flows.async_configure(flow["flow_id"], {}), "reconfigure_successful")
        await self.hass.async_block_till_done()
        new = entry.data[CONF_PAIRING]
        self.assertIsNotNone(await self.file.pairing(new))
        self.assertEqual(await PairingFile(self.hass).leftovers({new}), [])
        await self.tidy({new})
        self.assertEqual((self.disk()["pairings"].keys(), self.disk()["attempts"]), ({new}, {}))

    async def test_last_write_fails(self):
        entry = await self.added()
        old = entry.data[CONF_PAIRING]
        with patch.object(PairingFile, "adopt", side_effect=StorageFailed):
            self.assert_abort(await self.pair(entry), "pairing_uncertain_again")
        self.assertEqual((entry.data[CONF_PAIRING], self.disk()["pairings"].keys()), (old, {old}))
        self.issues.leftover.assert_called_once()

    async def test_entry_removed_soon_after_pairing_again_leaves_no_token(self):
        other = await self.file.save(self.engine.credentials())
        entry = await self.added()
        await self.hass.config_entries.async_add(ConfigEntry(
            data={CONF_PAIRING: other}, discovery_keys=MappingProxyType({}), domain=DOMAIN, minor_version=1,
            options={}, source=SOURCE_USER, subentries_data=None, title="Other", unique_id="other", version=1,
            disabled_by=ConfigEntryDisabler.USER,
        ))
        self.assert_abort(await self.pair(entry), "reconfigure_successful")
        self.assertEqual(len(self.disk()["pairings"]), 3)
        await self.hass.config_entries.async_remove(entry.entry_id)
        self.assertEqual((self.disk()["pairings"].keys(), self.disk()["attempts"]), ({other}, {}))

    async def test_reauth(self):
        entry = await self.added()
        step = "reauth_removed"
        entry.async_start_reauth(self.hass)
        await self.hass.async_block_till_done()
        (flow,) = self.flows.async_progress()
        self.assertEqual(flow["step_id"], step)
        shown = await self.flows.async_configure(flow["flow_id"])
        self.assert_form(shown, step, {})
        bad = await self.submit(flow, "x")
        self.assert_form(bad, step, {"code": "invalid_code"})
        self.assert_abort(await self.submit(flow), "reauth_successful")
        self.assertEqual(self.flows.async_progress(), [])
        self.assertEqual(len(self.setups), 2)
        self.issues.leftover.assert_not_called()

    async def test_reauth_without_a_saved_pairing(self):
        entry = await self.added()
        await self.file.delete(entry.data[CONF_PAIRING])
        entry.async_start_reauth(self.hass)
        await self.hass.async_block_till_done()
        (flow,) = self.flows.async_progress()
        self.assertEqual(flow["step_id"], "reauth_removed")
        self.assert_abort(await self.submit(flow), "reauth_successful")

    async def test_code_of_another_player(self):
        entry = ConfigEntry(
            data={CONF_PAIRING: "missing"}, discovery_keys=MappingProxyType({}), domain=DOMAIN, minor_version=1,
            options={}, source=SOURCE_USER, subentries_data=None, title=TITLE, unique_id="Z" * 42 + "U", version=1,
        )
        await self.hass.config_entries.async_add(entry)
        self.assert_form(await self.pair(entry), "reconfigure", {"code": "other_player"})
        self.assertEqual(self.engine.pairings, 0)
        self.assert_clean()

    async def test_failed_pairing_again_keeps_the_old_access(self):
        entry = await self.added()
        old = entry.data[CONF_PAIRING]
        for change, reason in (
            ({"pairing": "lose_reply"}, "pairing_uncertain_again"), ({"right": "none"}, "update_needed"),
            ({"upgrade": "no_echo"}, "update_needed"), ({"upgrade": "401"}, "pairing_uncertain_again"),
        ):
            with self.subTest(change), patch.multiple(self.engine, **change):
                self.issues.leftover.reset_mock()
                self.assert_abort(await self.pair(entry), reason)
                self.assertEqual(self.issues.leftover.call_args.args[2], TITLE)
                self.assertEqual(entry.data, {CONF_PAIRING: old})
                self.assertEqual(self.disk()["pairings"].keys(), {old})
        self.assertEqual(len(self.setups), 1)

    async def test_entry_removed_while_pairing_again(self):
        entry = await self.added()
        self.engine.upgrade = "503"
        flow = await self.start(entry)
        await self.submit(flow)
        await self.hass.config_entries.async_remove(entry.entry_id)
        self.engine.upgrade = "accept"
        result = await self.flows.async_configure(flow["flow_id"], {})
        await self.hass.async_block_till_done()
        self.assert_abort(result, "pairing_uncertain")
        self.assertIsNone(self.issues.leftover.call_args.args[2])

    # Secrets

    async def test_secrets_stay_in_the_file(self):
        code = self.engine.code()
        grant = json.loads(handoff.read_code(code).envelope)["grant"]
        with self.assertLogs(level=logging.DEBUG) as logs:
            flow = await self.start()
            progress = await self.flows.async_configure(
                flow["flow_id"], {"address": self.engine.origin, "code": code}
            )
            inside = self.flows._progress[flow["flow_id"]]
            seen = [repr(progress), repr(vars(inside)), repr(inside.cur_step), repr(inside.context)]
            result = await self.follow(progress)
            seen += [repr(result), json.dumps(result["result"].as_dict(), default=str), repr(self.issues.mock_calls)]
        (record,) = self.disk()["pairings"].values()
        text = "".join(seen + logs.output)
        for secret in (code, grant, record["token"]):
            self.assertNotIn(secret, text)
        self.assertNotIn(grant, self.path.read_text(encoding="utf-8"))


class RealEntryTest(FlowTest):
    """The same flow with the real repairs, entry setup and removal."""

    def mock_entry(self):
        """Only the entities are left out; loading them takes its time."""

        async def forward(*_):
            await asyncio.sleep(0.05)

        for name in ("async_forward_entry_setups", "async_unload_platforms"):
            self.enterContext(patch.object(
                self.hass.config_entries, name, forward if "forward" in name else AsyncMock(return_value=True),
            ))
        self.issues = Mock(wraps=issues, raise_leftovers=AsyncMock(side_effect=issues.raise_leftovers))
        self.enterContext(patch.object(config_flow, "issues", self.issues))

    async def assert_works(self):
        (entry,) = self.hass.config_entries.async_entries(DOMAIN)
        await self.engine.until(lambda: self.engine.connections == 1 and self.engine.watching)
        self.assertIs(entry.state, ConfigEntryState.LOADED)
        self.assertIsNotNone(await self.file.pairing(entry.data[CONF_PAIRING]))
        self.assertEqual(self.flows.async_progress(), [])
        self.assertEqual(self.leftover_issues(), 0)
        return entry

    def leftover_issues(self):
        return sum(key[1].startswith("leftover_") for key in issue_registry.async_get(self.hass).issues)

    async def paired(self, entry=None):
        flow = await self.start(entry)
        await self.flows.async_configure(flow["flow_id"], {
            "address": self.engine.origin, "code": self.engine.code(),
        })
        async with asyncio.timeout(2):
            while not (task := self.flows._progress[flow["flow_id"]]._task).done():
                await asyncio.wait({task})
        return flow

    async def test_finish_twice_then_remove(self):
        for again in (False, True):
            with self.subTest(again=again):
                entry = await self.assert_works() if again else None
                results = await self.twice(await self.paired(entry))
                self.assertEqual([type(one) for one in results].count(UnknownFlow), 1)
                await self.assert_works()
        self.engine.upgrade = "503"
        flow = await self.start(entry)
        await self.submit(flow)
        self.engine.upgrade = "accept"
        results = await self.twice(flow, {})
        self.assertEqual([type(one) for one in results].count(UnknownFlow), 1)
        await self.hass.config_entries.async_remove(entry.entry_id)
        self.assertEqual((self.disk()["pairings"], self.disk()["attempts"]), ({}, {}))
        self.assertEqual(self.leftover_issues(), 0)

    async def test_real_repair_after_closing(self):
        flow = await self.paired()
        self.flows.async_abort(flow["flow_id"])
        await self.hass.async_block_till_done()
        self.assertEqual(self.leftover_issues(), 1)
        self.assertEqual((len(self.disk()["attempts"]), self.disk()["pairings"]), (1, {}))

# Only the cases that need the real entry; FlowTest covers the others.
for _name in dir(FlowTest):
    if _name.startswith("test_"):
        setattr(RealEntryTest, _name, None)


if __name__ == "__main__":
    unittest.main()
