"""The pairing file on a real Core Store in a temporary directory."""

import asyncio
import json
import logging
import stat
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from homeassistant.core import CoreState, HomeAssistant
from homeassistant.util.file import WriteError

from custom_components.cassist import client, storage
from custom_components.cassist.client import _b64 as decode
from custom_components.cassist.storage import CodeUsed, PairingFile, StorageFailed

ADDRESS = "https://192.0.2.10:8443"
TOKEN = "dHR0dHR0dHR0dHR0dHR0dHR0dHR0dHR0dHR0dHR0dHQ"
INSTANCE = "aWlpaWlpaWlpaWlpaWlpaQ"
WRITE = "homeassistant.helpers.storage.write_utf8_file_atomic"


def credentials(expires=2_000_000_000):
    return client.Credentials(client._origin(ADDRESS), b"p" * 32, TOKEN, INSTANCE, expires)


class StorageTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.config = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.path = self.config / ".storage" / "cassist.pairings"
        self.hass = HomeAssistant(str(self.config))
        self.addAsyncCleanup(self.hass.async_stop, force=True)
        self.file = PairingFile.get(self.hass)

    def disk(self):
        return json.loads(self.path.read_text(encoding="utf-8"))["data"]

    def restarted(self):
        """What a new process would know: only the file."""
        return PairingFile(self.hass)

    def test_fixture_is_valid(self):
        self.assertEqual(decode(TOKEN, 32), b"t" * 32)

    async def test_one_file_per_core(self):
        self.assertIs(PairingFile.get(self.hass), self.file)

    async def test_round_trip_private_and_without_secrets_in_text(self):
        with self.assertLogs(level=logging.DEBUG) as logs:
            handle = await self.file.save(credentials())
            pairing = await self.restarted().pairing(handle)
            logging.getLogger().debug("%r", pairing)
        self.assertEqual(pairing.credentials, credentials())
        self.assertEqual(await self.file.load(handle), credentials())
        self.assertEqual(
            (pairing.expires, pairing.watched, pairing.settled, pairing.address),
            (2_000_000_000, False, True, ADDRESS),
        )
        self.assertEqual(stat.S_IMODE(self.path.stat().st_mode), 0o600)
        self.assertNotIn(TOKEN, "".join(logs.output))
        self.assertNotIn(TOKEN, handle)

    async def test_missing_and_damaged_records(self):
        self.assertIsNone(await self.file.pairing("missing"))
        handle = await self.file.save(credentials())
        for key, value in (
            ("token", "short"), ("address", "http://192.0.2.10"), ("pin", 5),
            ("expires", True), ("instance", None),
        ):
            data = json.loads(self.path.read_text(encoding="utf-8"))
            data["data"]["pairings"][handle][key] = value
            with (
                self.subTest(key),
                patch("homeassistant.util.json.load_json", return_value=data),
            ):
                self.assertIsNone(await self.restarted().pairing(handle))

    async def test_failed_write_is_noticed_and_leaves_the_old_file(self):
        first = await self.file.save(credentials())
        before = self.path.read_bytes()
        with patch(WRITE, side_effect=WriteError("synthetic")), self.assertLogs(level="ERROR") as logs:
            with self.assertRaises(StorageFailed):
                await self.file.save(credentials(2_000_000_001))
            with self.assertRaises(StorageFailed):
                await self.file.begin_attempt(None, "mark")
            with self.assertRaises(StorageFailed):
                await self.file.set_flags(first, settled=False)
        self.assertEqual(self.path.read_bytes(), before)
        self.assertNotIn(TOKEN, "".join(logs.output))
        # Nothing was sent, so the code is still good.
        await self.file.begin_attempt(None, "mark")

    async def test_unreadable_file_is_not_an_empty_one(self):
        handle = await self.file.save(credentials())
        before = self.path.read_bytes()
        with patch("homeassistant.util.json.load_json", side_effect=OSError(TOKEN)):
            for call in (
                self.file.pairing(handle), self.file.leftovers(set()),
                self.file.save(credentials()),
            ):
                with self.assertRaises(StorageFailed) as failure:
                    await call
                self.assertEqual(str(failure.exception), "")
        self.assertEqual(self.path.read_bytes(), before)

    async def test_flags(self):
        handle = await self.file.save(credentials())
        await self.file.set_flags(handle, watched=True)
        await self.file.set_flags(handle, settled=False)
        pairing = await self.restarted().pairing(handle)
        self.assertEqual((pairing.watched, pairing.settled), (True, False))
        with patch(WRITE) as write:
            await self.file.set_flags(handle, watched=True, settled=False)
            await self.file.set_flags("missing", watched=True)
            await self.file.delete("missing")
            await self.file.end_attempt("missing")
        write.assert_not_called()

    async def test_new_token_keeps_an_open_block_of_the_old_one(self):
        old = await self.file.save(credentials())
        await self.file.set_flags(old, settled=False)
        attempt = await self.file.begin_attempt("Player")
        new = await self.file.save(credentials(), attempt=attempt, replaces=old)
        self.assertFalse((await self.file.pairing(new)).settled)
        await self.file.set_flags(old, settled=True)
        self.assertTrue((await self.file.pairing(new)).settled)
        await self.file.tidy({new})
        # The old one is gone: unknown means blocked, not "removed".
        self.assertFalse((await self.file.pairing(new)).settled)
        await self.file.set_flags(new, settled=True)
        self.assertTrue((await self.file.pairing(new)).settled)

    async def test_attempt_is_a_leftover_only_without_flow_and_entry(self):
        attempt = await self.file.begin_attempt("Player")
        self.assertEqual(await self.file.leftovers(set()), [])
        found = await self.restarted().leftovers(set())
        self.assertEqual([(one.attempt, one.name) for one in found], [(attempt, "Player")])
        self.assertNotIn("Player", repr(found))
        handle = await self.file.save(credentials(), attempt=attempt)
        self.assertEqual(await self.restarted().leftovers({handle}), [])
        self.assertEqual(len(await self.restarted().leftovers(set())), 1)
        await self.file.end_attempt(attempt)
        self.assertEqual(await self.restarted().leftovers(set()), [])

    async def test_release_deletes_the_token_and_keeps_the_attempt(self):
        attempt = await self.file.begin_attempt(None)
        handle = await self.file.save(credentials(), attempt=attempt)
        await self.file.release(attempt)
        self.assertIsNone(await self.file.pairing(handle))
        self.assertNotIn(TOKEN, self.path.read_text(encoding="utf-8"))
        self.assertEqual(len(await self.file.leftovers(set())), 1)

    async def test_no_token_is_stored_after_the_flow_ended(self):
        attempt = await self.file.begin_attempt(None)
        saving = asyncio.create_task(self.file.save(credentials(), attempt=attempt))
        await asyncio.sleep(0)
        saving.cancel()
        await self.file.release(attempt)
        await self.hass.async_block_till_done()
        self.assertEqual(self.disk()["pairings"], {})
        with self.assertRaises(StorageFailed):
            await self.file.save(credentials(), attempt=attempt)

    async def test_cancelled_begin_leaves_nothing(self):
        begin = asyncio.create_task(self.file.begin_attempt(None, "mark"))
        await asyncio.sleep(0)
        begin.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await begin
        await self.hass.async_block_till_done()
        self.assertEqual(self.disk()["attempts"], {})
        await self.file.begin_attempt(None, "mark")

    async def test_code_is_never_used_twice(self):
        attempt = await self.file.begin_attempt(None, "mark")
        for file in (self.file, self.restarted()):
            with self.assertRaises(CodeUsed):
                await file.begin_attempt(None, "mark")
        await self.file.end_attempt(attempt)
        self.assertEqual(self.disk()["attempts"], {})
        for file in (self.file, self.restarted()):
            with self.assertRaises(CodeUsed):
                await file.begin_attempt(None, "mark")

    async def test_used_codes_are_forgotten_after_a_day(self):
        with patch.object(storage, "time") as clock:
            for now, mark in ((1_000_000, "old"), (1_000_000 + 86401, "new")):
                clock.time.return_value = now
                await self.file.end_attempt(await self.file.begin_attempt(None, mark))
        self.assertEqual(self.disk()["sent"].keys(), {"new"})

    async def test_unsent_code_can_be_used_again(self):
        attempt = await self.file.begin_attempt(None, "mark")
        await self.file.end_attempt(attempt, unsent=True)
        self.assertEqual(self.disk()["sent"], {})
        await self.file.begin_attempt(None, "mark")

    async def test_same_code_in_two_windows(self):
        results = await asyncio.gather(
            *(self.file.begin_attempt(None, "mark") for _ in range(2)), return_exceptions=True
        )
        self.assertEqual([type(one) for one in results], [str, CodeUsed])

    async def test_tidy(self):
        old = await self.file.save(credentials())
        done = await self.file.begin_attempt("Player")
        used = await self.file.save(credentials(), attempt=done, replaces=old)
        running = await self.file.begin_attempt(None)
        held = await self.file.save(credentials(), attempt=running)
        failed = await self.file.begin_attempt(None)
        await self.file.release(failed)
        await self.file.tidy({used})
        self.assertEqual(self.disk()["pairings"].keys(), {used, held})
        self.assertEqual(self.disk()["attempts"].keys(), {running, failed})

    async def test_tidy_with_a_list_from_before_a_flow_finished(self):
        old = await self.file.save(credentials())
        used = {old}
        attempt = await self.file.begin_attempt("Player")
        new = await self.file.save(credentials(), attempt=attempt, replaces=old)
        await self.file.tidy(used)  # the entry has moved to the new token by now
        self.assertEqual(self.disk()["pairings"].keys(), {old, new})
        await self.file.tidy({new})
        self.assertEqual(self.disk(), {"pairings": {new: self.disk()["pairings"][new]}, "attempts": {}, "sent": {}})

    async def test_tidy_waits_for_a_save_under_way(self):
        attempt = await self.file.begin_attempt(None)
        handle, _ = await asyncio.gather(
            self.file.save(credentials(), attempt=attempt), self.file.tidy(set())
        )
        self.assertEqual(self.disk()["pairings"].keys(), {handle})

    async def test_tidy_keeps_the_token_of_every_entry_it_is_given(self):
        # The caller lists loaded, failed and disabled entries alike.
        loaded, disabled, unused = [await self.file.save(credentials()) for _ in range(3)]
        await self.restarted().tidy({loaded, disabled})
        self.assertEqual(self.disk()["pairings"].keys(), {loaded, disabled})
        self.assertNotIn(unused, self.disk()["pairings"])

    async def test_tidy_never_rewrites_an_unreadable_file(self):
        await self.file.save(credentials())
        before = self.path.read_bytes()
        with patch("homeassistant.util.json.load_json", side_effect=OSError), self.assertRaises(StorageFailed):
            await self.file.tidy(set())
        self.assertEqual(self.path.read_bytes(), before)

    async def test_tidy_after_core_set_a_corrupt_file_aside(self):
        self.path.parent.mkdir(exist_ok=True)
        self.path.write_bytes(b"{synthetic")
        with patch("homeassistant.helpers.issue_registry.async_create_issue"), self.assertLogs(level="ERROR"):
            await self.file.tidy(set())
        self.assertFalse(self.path.exists())
        kept = [path.read_bytes() for path in self.path.parent.glob("cassist.pairings.corrupt.*")]
        self.assertEqual(kept, [b"{synthetic"])

    async def test_delete_ends_the_attempt_of_a_removed_entry(self):
        attempt = await self.file.begin_attempt(None)
        handle = await self.file.save(credentials(), attempt=attempt)
        await self.file.delete(handle)
        self.assertEqual(self.disk(), {"pairings": {}, "attempts": {}, "sent": {}})

    async def test_changes_at_once_do_not_overwrite_each_other(self):
        handles = await asyncio.gather(*(self.file.save(credentials()) for _ in range(5)))
        self.assertEqual(self.disk()["pairings"].keys(), set(handles))

    async def test_while_core_stops(self):
        handle = await self.file.save(credentials())
        self.hass.set_state(CoreState.stopping)
        await self.file.set_flags(handle, settled=False)
        self.assertTrue(self.disk()["pairings"][handle]["settled"])
        self.assertFalse((await self.file.pairing(handle)).settled)
        with self.assertRaises(StorageFailed):
            await self.file.begin_attempt(None)
        self.hass.set_state(CoreState.running)
        await self.hass.async_stop(force=True)
        self.assertFalse(self.disk()["pairings"][handle]["settled"])

    async def test_foreign_shape_is_refused(self):
        self.path.parent.mkdir(exist_ok=True)
        for data in ([], {"pairings": {}}, {"pairings": {}, "attempts": {}},
                     {"pairings": {}, "attempts": {"a": 1}, "sent": {}}, {"pairings": {}, "attempts": {}, "sent": {"a": "b"}}):
            with self.subTest(data=data):
                self.path.write_text(json.dumps({
                    "version": 1, "minor_version": 1, "key": storage._KEY, "data": data,
                }))
                with self.assertRaises(StorageFailed):
                    await self.restarted().leftovers(set())


if __name__ == "__main__":
    unittest.main()
