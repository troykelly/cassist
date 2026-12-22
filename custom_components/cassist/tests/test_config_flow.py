"""The pairing flow on Core's real flow manager, against the fake engine."""

import asyncio
import base64
import importlib.util
import json
import logging
import sys
import tempfile
import unittest
from pathlib import Path
from types import MappingProxyType, ModuleType
from unittest.mock import AsyncMock, Mock, patch

from homeassistant import loader
from homeassistant.config_entries import (
    SOURCE_RECONFIGURE,
    SOURCE_USER,
    ConfigEntries,
    ConfigEntry,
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
from custom_components.cassist import client, handoff
from custom_components.cassist.const import CONF_PAIRING, DOMAIN, TITLE
from custom_components.cassist.storage import PairingFile, StorageFailed
from custom_components.cassist.tests.fake_engine import FakeEngine

if importlib.util.find_spec("custom_components.cassist.issues") is None:
    # Until issues.py is merged. Each test replaces its functions anyway.
    sys.modules["custom_components.cassist.issues"] = cassist.issues = ModuleType("issues")

from custom_components.cassist import config_flow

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
        self.enterContext(patch.object(cassist, "async_setup_entry", self.setup_entry))
        self.enterContext(patch.object(cassist, "async_unload_entry", AsyncMock(return_value=True)))
        self.issues = Mock(raise_leftovers=AsyncMock())
        self.enterContext(patch.object(config_flow, "issues", self.issues))
        self.file = PairingFile.get(hass)
        self.engine = await self.enterAsyncContext(FakeEngine())
        self.flows = hass.config_entries.flow

    async def setup_entry(self, hass, entry):
        """Note what the entry would find: its token, and a free player."""
        pairing = await self.file.pairing(entry.data[CONF_PAIRING])
        self.setups.append((entry, pairing, self.engine.connections))
        return True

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
        (attempt,) = self.disk()["attempts"]
        self.issues.leftover.assert_called_once_with(self.hass, attempt, name)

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
        self.assertEqual((pairing.watched, pairing.settled, connections), (True, True, 0))
        self.assertEqual((self.engine.pairings, self.engine.upgrades, self.engine.commands), (1, 1, []))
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
        result = await self.submit(flow, self.engine.code(pin="Z" * 42 + "U"))
        self.assert_form(result, "user", {"address": "not_confirmed"})
        self.assertEqual(self.engine.pairings, 0)
        self.assert_clean()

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
            ({"right": "none"}, "no_player"), ({"upgrade": "no_echo"}, "update_needed"),
            ({"upgrade": "double_echo"}, "update_needed"), ({"upgrade": "401"}, "pairing_uncertain"),
        ):
            with self.subTest(change), patch.multiple(self.engine, **change):
                self.issues.leftover.reset_mock()
                result = await self.pair()
                self.assert_abort(result, reason)
                self.issues.leftover.assert_called_once()
                self.assertEqual((self.disk()["pairings"], self.engine.connections), ({}, 0))
        self.assertEqual(self.setups, [])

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
        self.flows._progress[flow["flow_id"]]._abandoned(None)
        await self.hass.async_block_till_done()
        self.assert_leftover()
        self.assertEqual(self.flows.async_progress(), [])

    async def test_second_window_for_the_same_new_player(self):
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
        await self.file.tidy({new})
        self.assertEqual(self.disk()["pairings"].keys(), {new})
        self.assertEqual(self.disk()["attempts"], {})
        self.issues.leftover.assert_not_called()

    async def test_pairing_again_twice_leaves_no_false_repair(self):
        entry = await self.added()
        for _ in range(2):
            self.assert_abort(await self.pair(entry), "reconfigure_successful")
        self.assertEqual(await PairingFile(self.hass).leftovers({entry.data[CONF_PAIRING]}), [])

    async def test_reauth(self):
        entry = await self.added()
        expires = (await self.file.pairing(entry.data[CONF_PAIRING])).expires
        for now, step in ((expires, "reauth_expired"), (expires - 1, "reauth_removed")):
            with self.subTest(step):
                with patch.object(config_flow, "time", Mock(time=lambda now=now: now)):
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
        self.assertEqual(len(self.setups), 3)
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
            ({"pairing": "lose_reply"}, "pairing_uncertain_again"), ({"right": "none"}, "no_player_again"),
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


if __name__ == "__main__":
    unittest.main()
