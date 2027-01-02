"""The pairing file on a real Core Store in a temporary directory."""

import asyncio
import errno
import json
import logging
import stat
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from homeassistant.core import CoreState, HomeAssistant
from homeassistant.util.file import WriteError, write_utf8_file_atomic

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
        self.entries = []
        self.hass.config_entries = Mock(async_entries=lambda domain, *, include_ignore=True: list(self.entries))

    def disk(self):
        return json.loads(self.path.read_text(encoding="utf-8"))["data"]

    def core_saves(self, *handles):
        """Write the entries as Core does, with one of another integration."""
        entries = [{"domain": "other", "data": {"pairing": 1}}, {"domain": "cassist", "data": {}}]
        entries += [{"domain": "cassist", "data": {"pairing": handle}} for handle in handles]
        self.path.parent.mkdir(exist_ok=True)
        self.path.with_name("core.config_entries").write_text(json.dumps({
            "version": 1, "minor_version": 5, "key": "core.config_entries", "data": {"entries": entries},
        }), encoding="utf-8")

    async def tidy(self, used):
        """Tidy with every used entry saved, as it is a minute after setup."""
        self.core_saves(*used)
        await self.file.tidy(used)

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

    async def test_damaged_record_is_still_there(self):
        handle = await self.file.save(credentials())
        self.assertTrue(await self.file.has(handle))
        self.assertFalse(await self.file.has("missing"))
        data = json.loads(self.path.read_text(encoding="utf-8"))
        for damaged in ({**data["data"]["pairings"][handle], "expires": None}, {"token": TOKEN}, TOKEN, None):
            data["data"]["pairings"][handle] = damaged
            self.path.write_text(json.dumps(data), encoding="utf-8")
            with self.subTest(kind=type(damaged).__name__):
                self.assertIsNone(await self.restarted().pairing(handle))
                self.assertTrue(await self.restarted().has(handle))
        with patch("homeassistant.util.json.load_json", side_effect=OSError), self.assertRaises(StorageFailed):
            await self.restarted().has(handle)

    async def test_damaged_record_goes_with_its_entry(self):
        for damaged in ({"token": TOKEN}, TOKEN, None):
            for clear in (False, True):
                handle = await self.file.save(credentials())
                other = await self.file.save(credentials())
                self.core_saves(other)
                data = json.loads(self.path.read_text(encoding="utf-8"))
                data["data"]["pairings"][handle] = damaged
                self.path.write_text(json.dumps(data), encoding="utf-8")
                with self.subTest(kind=type(damaged).__name__, clear=clear):
                    self.file = self.restarted()
                    await self.file.remove(handle, {other} if clear else None)
                    self.assertFalse(await self.file.has(handle))
                    self.assertTrue(await self.file.has(other))
                self.path.write_text(json.dumps(data), encoding="utf-8")
                self.file = self.restarted()
                await self.file.delete(handle)
                self.assertFalse(await self.file.has(handle))
                await self.file.delete(other)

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

    async def test_outage_is_remembered_until_it_is_cleared(self):
        handle = await self.file.save(credentials())
        self.assertIsNone((await self.file.pairing(handle)).silent_since)
        await self.file.set_flags(handle, silent_since=1_900_000_000)
        await self.file.set_flags(handle, settled=False)
        self.assertEqual((await self.restarted().pairing(handle)).silent_since, 1_900_000_000)
        new = await self.replaced(handle)
        self.assertIsNone((await self.file.pairing(new)).silent_since)
        await self.file.set_flags(handle, silent_since=0)
        self.assertIsNone((await self.restarted().pairing(handle)).silent_since)
        with patch(WRITE) as write:
            await self.file.set_flags(handle, silent_since=0)
        write.assert_not_called()

    async def test_damaged_outage_does_not_cost_the_pairing(self):
        handle = await self.file.save(credentials())
        data = json.loads(self.path.read_text(encoding="utf-8"))
        for value in ("yesterday", True, -1, 1.5, None):
            data["data"]["pairings"][handle]["silent_since"] = value
            with self.subTest(value=value), patch("homeassistant.util.json.load_json", return_value=data):
                pairing = await self.restarted().pairing(handle)
                self.assertIsNotNone(pairing)
                self.assertIsNone(pairing.silent_since)

    async def test_new_token_keeps_an_open_block_of_the_old_one(self):
        old = await self.file.save(credentials())
        await self.file.set_flags(old, settled=False)
        attempt = await self.file.begin_attempt("Player")
        new = await self.file.save(credentials(), attempt=attempt)
        self.assertTrue((await self.file.pairing(new)).settled)
        await self.file.adopt(attempt, new, old)
        self.assertFalse((await self.file.pairing(new)).settled)
        await self.file.set_flags(old, settled=True)
        self.assertTrue((await self.file.pairing(new)).settled)
        await self.tidy({new})
        # The old one is gone: what it said at the change counts.
        self.assertFalse((await self.file.pairing(new)).settled)
        await self.file.set_flags(new, settled=True)
        self.assertTrue((await self.file.pairing(new)).settled)

    async def test_replaced_tokens_say_how_the_last_run_ended(self):
        """After a crash Core may still name the token before the last one."""
        first = await self.file.save(credentials())
        await self.file.set_flags(first, watched=True, settled=True, silent_since=5)
        other = await self.file.save(credentials())
        second = await self.replaced(first)
        third = await self.replaced(second)
        for settled in (False, True):  # a run begins, and ends without an open command
            with patch(WRITE, side_effect=write_utf8_file_atomic) as write:
                await self.file.set_flags(third, settled=settled)
            self.assertEqual(write.call_count, 1)
            after = self.restarted()
            for handle in (first, second, third):
                self.assertIs((await after.pairing(handle)).settled, settled)
            self.assertTrue((await after.pairing(other)).settled)
        self.assertEqual((await after.pairing(first)).silent_since, 5)
        with patch(WRITE) as write:
            await self.file.set_flags(third, settled=True)
        write.assert_not_called()
        # What an older token says does not change a newer one that has run.
        await self.file.set_flags(first, settled=False)
        self.assertTrue((await self.file.pairing(third)).settled)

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

    async def test_cancelled_begin_behind_a_slow_change_leaves_nothing(self):
        gate = asyncio.Event()
        read = self.file._read

        async def slow(store):
            await gate.wait()
            return await read(store)

        with patch.object(self.file, "_read", slow):
            other = asyncio.create_task(self.file.set_flags("missing", watched=True))
            await asyncio.sleep(0)
            begin = asyncio.create_task(self.file.begin_attempt(None, "mark"))
            await asyncio.sleep(0)
            begin.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await begin
            gate.set()
            await other
            await self.hass.async_block_till_done()
        self.assertEqual((self.disk()["attempts"], self.disk()["sent"]), ({}, {}))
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
        used = await self.file.save(credentials(), attempt=done)
        await self.file.adopt(done, used, old)
        running = await self.file.begin_attempt(None)
        held = await self.file.save(credentials(), attempt=running)
        failed = await self.file.begin_attempt(None)
        await self.file.release(failed)
        await self.tidy({used})
        self.assertEqual(self.disk()["pairings"].keys(), {used, held})
        self.assertEqual(self.disk()["attempts"].keys(), {running, failed})

    async def test_tidy_with_a_list_from_before_a_flow_finished(self):
        old = await self.file.save(credentials())
        used = {old}
        attempt = await self.file.begin_attempt("Player")
        new = await self.file.save(credentials(), attempt=attempt)
        await self.file.adopt(attempt, new, old)
        await self.tidy(used)  # the entry has moved to the new token by now
        self.assertEqual(self.disk()["pairings"].keys(), {old, new})
        await self.tidy({new})
        self.assertEqual(self.disk(), {"pairings": {new: self.disk()["pairings"][new]}, "attempts": {}, "sent": {}})

    async def test_attempt_stays_until_core_has_saved_the_entry(self):
        attempt = await self.file.begin_attempt(None)
        handle = await self.file.save(credentials(), attempt=attempt)
        self.core_saves()
        await self.file.tidy({handle})
        self.assertEqual((self.disk()["pairings"].keys(), self.disk()["attempts"].keys()), ({handle}, {attempt}))
        self.assertEqual(await self.file.leftovers({handle}), [])
        # Core has lost the entry: the repair is true, and takes the token along.
        (left,) = await self.restarted().leftovers(set())
        self.assertEqual(left.attempt, attempt)
        await self.restarted().end_attempt(left.attempt)
        self.assertEqual((self.disk()["pairings"], self.disk()["attempts"]), ({}, {}))

    async def test_replaced_token_stays_until_core_has_saved_the_new_one(self):
        first = await self.file.begin_attempt(None)
        old = await self.file.save(credentials(), attempt=first)
        second = await self.file.begin_attempt("Player")
        new = await self.file.save(credentials(), attempt=second)
        await self.file.adopt(second, new, old)
        self.assertEqual(await self.restarted().leftovers({new}), [])
        for saved in ((), (old,)):
            with self.subTest(saved=len(saved)):
                self.core_saves(*saved)
                await self.restarted().tidy({new})  # so that no flow is open
                self.assertEqual(self.disk()["pairings"].keys(), {old, new})
                self.assertEqual(self.disk()["attempts"].keys(), {first, second})
                self.assertEqual(await self.restarted().leftovers({new}), [])
        # A crash now brings the old token back. Only the new one is unused.
        after = await self.restarted().leftovers({old})
        self.assertEqual([left.attempt for left in after], [second])
        await self.tidy({new})
        self.assertEqual((self.disk()["pairings"].keys(), self.disk()["attempts"]), ({new}, {}))

    async def test_tidy_ends_nothing_if_cores_file_is_unclear(self):
        attempt = await self.file.begin_attempt(None)
        handle = await self.file.save(credentials(), attempt=attempt)
        stray = await self.file.save(credentials())
        self.core_saves(handle)
        core = self.path.with_name("core.config_entries")
        good = core.read_text(encoding="utf-8")
        before = self.path.read_bytes()
        for bad in ("", "{", "[]", '{"data": {}}', '{"data": {"entries": [1]}}', good.replace(f'"{handle}"', "5"),
                    '{"data": {"entries": [{"domain": "cassist", "data": null}]}}'):
            core.write_text(bad, encoding="utf-8")
            with self.subTest(bad=bad[:40]), self.assertRaises(StorageFailed):
                await self.file.tidy({handle})
        core.write_text(good, encoding="utf-8")
        failure = OSError(errno.EIO, "synthetic")
        for results in ([failure, None], [None, failure]):  # the file, then its folder
            with patch.object(storage.os, "fsync", side_effect=results), self.assertRaises(StorageFailed):
                await self.file.tidy({handle})
        self.assertEqual(self.path.read_bytes(), before)
        await self.file.tidy({handle})
        self.assertEqual(self.disk()["attempts"], {})
        self.assertNotIn(stray, self.disk()["pairings"])

    async def test_cancelled_removal_still_deletes_the_token(self):
        handle = await self.file.save(credentials())
        self.core_saves()
        gate, read = asyncio.Event(), self.file._saved_handles

        async def slow():
            await gate.wait()
            return await read()

        with patch.object(self.file, "_saved_handles", slow):
            removing = asyncio.create_task(self.file.remove(handle, set()))
            await asyncio.sleep(0)
            removing.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await removing
            gate.set()
            await self.hass.async_block_till_done()
        self.assertEqual(self.disk()["pairings"], {})

    async def test_cores_file_is_read_after_earlier_changes(self):
        attempt = await self.file.begin_attempt(None)
        handle = await self.file.save(credentials(), attempt=attempt)
        self.core_saves(handle)
        await self.file._lock.acquire()
        tidying = asyncio.create_task(self.file.tidy({handle}))
        for _ in range(5):
            await asyncio.sleep(0.01)
        self.core_saves()  # the entry is gone by the time it is tidy's turn
        self.file._lock.release()
        await tidying
        self.assertEqual(self.disk()["attempts"].keys(), {attempt})

    async def test_tidy_during_a_removal_leaves_no_false_repair(self):
        first = await self.file.begin_attempt(None)
        old = await self.file.save(credentials(), attempt=first)
        other = await self.file.save(credentials())
        self.file = self.restarted()
        new = await self.replaced(old)
        self.core_saves(new, other)
        # Core has taken the entry off its list, but not yet called remove().
        await self.file.tidy({other})
        self.assertEqual(self.disk()["pairings"].keys(), {old, new, other})
        await self.file.remove(new, {other})
        self.assertEqual((self.disk()["pairings"].keys(), self.disk()["attempts"]), ({other}, {}))
        self.assertEqual(await self.restarted().leftovers({other}), [])

    async def test_remove_takes_only_its_own_if_cores_file_is_unclear(self):
        stray = await self.file.save(credentials())
        new = await self.replaced(await self.file.save(credentials()))
        self.core_saves(new)
        self.path.with_name("core.config_entries").write_text("{", encoding="utf-8")
        await self.file.remove(new, set())
        self.assertEqual((self.disk()["pairings"].keys(), self.disk()["attempts"]), ({stray}, {}))

    async def test_tidy_waits_for_a_save_under_way(self):
        attempt = await self.file.begin_attempt(None)
        handle, _ = await asyncio.gather(
            self.file.save(credentials(), attempt=attempt), self.tidy(set())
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
            await self.tidy(set())
        self.assertEqual(self.path.read_bytes(), before)

    async def test_tidy_after_core_set_a_corrupt_file_aside(self):
        self.path.parent.mkdir(exist_ok=True)
        self.path.write_bytes(b"{synthetic")
        with patch("homeassistant.helpers.issue_registry.async_create_issue"), self.assertLogs(level="ERROR"):
            await self.tidy(set())
        self.assertFalse(self.path.exists())
        kept = [path.read_bytes() for path in self.path.parent.glob("cassist.pairings.corrupt.*")]
        self.assertEqual(kept, [b"{synthetic"])

    async def replaced(self, old, name="Player"):
        attempt = await self.file.begin_attempt(name)
        new = await self.file.save(credentials(), attempt=attempt)
        await self.file.adopt(attempt, new, old)
        return new

    async def test_block_survives_tidy_between_pairing_again_and_the_reload(self):
        for settled in (False, True):
            with self.subTest(settled=settled):
                old = await self.file.save(credentials())
                await self.file.set_flags(old, settled=settled)
                new = await self.replaced(old)
                await self.tidy({new})
                self.assertNotIn(old, self.disk()["pairings"])
                self.assertIs((await self.restarted().pairing(new)).settled, settled)

    async def test_block_survives_removal_of_the_old_token(self):
        old = await self.file.save(credentials())
        await self.file.set_flags(old, settled=False)
        new = await self.replaced(old)
        await self.file.remove(old, {new})
        self.assertEqual(self.disk()["pairings"].keys(), {new})
        self.assertFalse((await self.file.pairing(new)).settled)

    async def test_remove_keeps_a_token_that_another_entry_uses(self):
        shared = await self.file.save(credentials())
        await self.file.remove(shared, {shared})
        self.assertEqual(self.disk()["pairings"].keys(), {shared})

    async def test_block_survives_two_changes_without_a_run(self):
        first = await self.file.save(credentials())
        await self.file.set_flags(first, settled=False)
        third = await self.replaced(await self.replaced(first))
        self.assertFalse((await self.file.pairing(third)).settled)
        await self.tidy({third})
        self.assertFalse((await self.file.pairing(third)).settled)
        self.assertEqual(self.disk()["attempts"], {})

    async def test_token_for_an_entry_without_a_record_starts_blocked(self):
        for current in ("missing", None):
            new = await self.replaced(current)
            self.assertFalse((await self.file.pairing(new)).settled)

    async def test_adopt_needs_an_open_flow_and_its_token(self):
        attempt = await self.file.begin_attempt(None)
        with self.assertRaises(StorageFailed):
            await self.file.adopt(attempt, "missing", None)
        handle = await self.file.save(credentials(), attempt=attempt)
        with self.assertRaises(StorageFailed):  # the token is there, but no flow
            await self.restarted().adopt(attempt, handle, None)
        await self.file.release(attempt)
        with self.assertRaises(StorageFailed):
            await self.file.adopt(attempt, handle, None)

    async def test_remove_takes_all_that_only_this_entry_needed(self):
        other = await self.file.save(credentials())
        old = await self.file.save(credentials())
        new = await self.replaced(old)
        await self.file.set_flags(new, settled=False)  # it has run
        stray = await self.file.save(credentials())
        running = await self.file.begin_attempt(None)
        held = await self.file.save(credentials(), attempt=running)
        lost = await self.file.begin_attempt(None)
        await self.file.release(lost)
        await self.file.remove(new, {other})
        self.assertEqual(self.disk()["pairings"].keys(), {other, held})
        self.assertNotIn(stray, self.disk()["pairings"])
        # The repair of the uncertain one is not saved yet.
        self.assertEqual(self.disk()["attempts"].keys(), {running, lost})

    async def test_remove_when_the_other_entries_are_unclear(self):
        other = await self.file.save(credentials())
        old = await self.file.save(credentials())
        new = await self.replaced(old)
        await self.file.set_flags(new, settled=False)
        await self.file.remove(new, None)
        self.assertEqual(self.disk()["pairings"].keys(), {other})
        self.assertEqual(self.disk()["attempts"], {})

    async def test_remove_is_one_write_and_quiet_if_nothing_is_there(self):
        new = await self.replaced(await self.file.save(credentials()))
        with patch(WRITE, side_effect=write_utf8_file_atomic) as write:
            await self.file.remove(new, set())
            self.assertEqual(write.call_count, 1)
            await self.file.remove(new, set())
            await self.file.remove("missing", None)
            self.assertEqual(write.call_count, 1)

    async def test_ended_attempt_takes_its_unused_token_along(self):
        attempt = await self.file.begin_attempt(None)
        await self.file.save(credentials(), attempt=attempt)
        await self.restarted().end_attempt(attempt)  # "Done" after a crash
        self.assertEqual((self.disk()["pairings"], self.disk()["attempts"]), ({}, {}))

    async def test_end_that_could_not_be_written_counts_and_is_written_later(self):
        attempt = await self.file.begin_attempt(None, "mark")
        with (
            patch(WRITE, side_effect=WriteError("synthetic")), self.assertLogs(level="ERROR"),
            self.assertRaises(StorageFailed),
        ):
            await self.file.end_attempt(attempt, unsent=True)
        self.assertIn(attempt, self.disk()["attempts"])
        self.assertEqual(await self.file.leftovers(set()), [])
        again = await self.file.begin_attempt(None, "mark")
        self.assertEqual(self.disk()["attempts"].keys(), {again})
        self.assertEqual(self.disk()["sent"], {})

    async def test_settle_writes_only_what_is_missing(self):
        with patch(WRITE) as write:
            await self.file.settle()
        write.assert_not_called()
        attempt = await self.file.begin_attempt(None)
        with (
            patch(WRITE, side_effect=WriteError("synthetic")), self.assertLogs(level="ERROR"),
            self.assertRaises(StorageFailed),
        ):
            await self.file.end_attempt(attempt)
        await self.file.settle()
        self.assertEqual(self.disk()["attempts"], {})

    async def test_folder_that_cannot_be_synced(self):
        handle = await self.file.save(credentials())
        with (
            patch.object(storage.os, "fsync", side_effect=OSError(errno.EIO, "synthetic")),
            self.assertRaises(StorageFailed),
        ):
            await self.file.begin_attempt(None, "mark")
        self.assertEqual(await self.file.leftovers(set()), [])
        await self.file.begin_attempt(None, "mark")
        self.assertEqual(len(self.disk()["attempts"]), 1)
        with patch.object(storage.os, "fsync", side_effect=OSError(errno.EINVAL, "synthetic")):
            storage._sync_folder(str(self.path))
        self.assertIsNotNone(await self.file.pairing(handle))

    async def test_read_back_does_not_trust_the_store_that_wrote(self):
        async def pretend(store, data):
            store._data = {"version": 1, "minor_version": 1, "key": store.key, "data": data}

        await self.file.save(credentials())  # so that the folder is there
        with patch.object(storage.Store, "async_save", pretend), self.assertRaises(StorageFailed):
            await self.file.save(credentials())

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

    # Files that cannot be used

    def content(self, **changes):
        return json.dumps({
            "version": 1, "minor_version": 1, "key": storage._KEY,
            "data": {"pairings": {"old": {"token": TOKEN}}, "attempts": {}, "sent": {}}, **changes,
        })

    def put(self, content):
        self.core_saves_none()
        self.path.write_text(content, encoding="utf-8")
        self.path.chmod(0o600)

    def core_saves_none(self):
        self.path.parent.mkdir(exist_ok=True)
        self.path.with_name("core.config_entries").write_text(
            '{"data": {"entries": [{"domain": "other", "data": {}}]}}', encoding="utf-8")

    def others(self):
        return sorted(
            path.name for path in self.path.parent.iterdir()
            if path.name not in ("core.config_entries", "cassist.pairings")
        )

    async def test_unusable_file_makes_way_and_leaves_no_token(self):
        for content in (
            self.content(data={"pairings": {}, "note": TOKEN}), self.content(data=[TOKEN]), self.content(version=0),
            self.content()[:-3], "", "[1]", "[" * 100_000,
        ):
            with self.subTest(content=content[:60]):
                self.put(content)
                file = self.restarted()
                result = await file.recover()
                (name,) = result.untold
                self.assertRegex(name, r"^cassist\.pairings\.unusable\.[0-9a-f]{32}$")
                self.assertEqual((self.others(), result.again_in), ([], None))
                self.assertNotIn(TOKEN, self.path.read_text(encoding="utf-8"))
                self.assertEqual((await self.restarted().recover()).untold, [name])  # not told yet
                await file.told(name)
                self.assertEqual(await self.restarted().recover(), storage.Recovery([], None))
                self.assertEqual(self.disk()["aside"], {})
                await file.end_attempt(await file.begin_attempt(None))
                self.path.unlink()

    async def test_newer_file_is_kept_for_ninety_days_of_running(self):
        content = self.content(version=2)
        self.put(content)
        day = 86400
        with patch.object(storage, "time") as clock:
            clock.time.return_value, clock.monotonic.return_value = 1_000, 50.0
            result = await self.file.recover()
            (name,) = result.untold
            kept = self.path.with_name(name)
            self.assertTrue(name.startswith("cassist.pairings.newer."))
            self.assertEqual(result.again_in, 6 * 3600)
            self.assertEqual((kept.read_text(), stat.S_IMODE(kept.stat().st_mode)), (content, 0o600))
            await self.file.told(name)
            clock.time.return_value = 4_000_000_000  # a wrong clock proves nothing
            self.assertEqual((await self.file.recover()).again_in, 6 * 3600)
            for days in (10, 79):  # each step counts once
                clock.monotonic.return_value += days * day
                await self.file.recover()
            clock.monotonic.return_value = 7.0  # after a restart it starts anew
            again = self.restarted()
            await again.recover()
            self.assertEqual(self.disk()["aside"][name]["age"], 89 * day)
            clock.monotonic.return_value += day - 100
            self.assertEqual((await again.recover()).again_in, 100)
            self.assertTrue(kept.exists())
            clock.monotonic.return_value += 100
            self.assertEqual(await again.recover(), storage.Recovery([], None))
            self.assertFalse(kept.exists())
            await again.recover()
        self.assertEqual(self.disk()["aside"], {})

    async def test_nothing_is_touched_while_an_entry_may_need_it(self):
        content = self.content(version=2)
        core = self.path.with_name("core.config_entries")
        entry = '{"data": {"entries": [{"domain": "cassist", "data": {}}]}}'
        for name, saved in (("saved", entry), ("damaged", "{"), ("missing", None)):
            self.put(content)
            if saved is None:
                core.unlink()
            else:
                core.write_text(saved)
            with self.subTest(name), self.assertRaises(StorageFailed):
                await self.restarted().recover()
            self.assertEqual((self.path.read_text(), self.others()), (content, []))
        self.put(content)
        self.entries.append("in memory")
        with self.assertRaises(StorageFailed):
            await self.restarted().recover()
        self.assertEqual((self.path.read_text(), self.others()), (content, []))

    async def test_disk_errors_touch_nothing(self):
        self.put("{")
        real = open

        def failing(path, *args, **more):
            if str(path) == str(self.path):
                raise OSError(errno.EIO, "synthetic")
            return real(path, *args, **more)

        for change in (
            patch.object(storage, "open", failing, create=True),
            patch.object(storage.os, "rename", side_effect=OSError(errno.EROFS, "synthetic")),
            patch.object(storage.os, "scandir", side_effect=OSError(errno.EIO, "synthetic")),
        ):
            self.path.write_text("{" if "scandir" not in repr(change.attribute) else self.content())
            before = self.path.read_bytes()
            with change, self.assertRaises(StorageFailed):
                await self.restarted().recover()
            self.assertEqual((self.path.read_bytes(), self.others()), (before, []))

    async def test_folder_or_link_in_place_of_the_file_is_only_moved(self):
        self.core_saves_none()
        target = self.config / "elsewhere"
        content = self.content(version=2)  # what a link leads to does not matter
        target.write_text(content)
        self.path.mkdir()
        (self.path / "inside").write_text("synthetic")
        folder, = (await self.file.recover()).untold
        self.path.unlink(missing_ok=True)
        self.path.symlink_to(target)
        result = await self.restarted().recover()
        self.assertIsNone(result.again_in)
        self.assertEqual((self.path.with_name(folder) / "inside").read_text(), "synthetic")
        link, = (name for name in self.others() if name != folder)
        self.assertTrue(self.path.with_name(link).is_symlink())
        self.assertTrue(link.startswith("cassist.pairings.unusable."))
        self.assertEqual(target.read_text(), content)
        await self.file.begin_attempt(None)

    async def test_nothing_is_touched_while_a_code_may_be_on_its_way(self):
        attempt = await self.file.begin_attempt(None)
        content = self.content(version=2)
        self.put(content)
        with self.assertRaises(StorageFailed):
            await self.file.recover()
        self.assertEqual((self.path.read_text(), self.others()), (content, []))
        with self.assertRaises(StorageFailed):  # the window closes
            await self.file.release(attempt)
        self.assertEqual(len((await self.file.recover()).untold), 1)

    async def test_no_new_file_until_the_rename_is_on_disk(self):
        self.put("{")
        failure = OSError(errno.EIO, "synthetic")
        with (
            patch.object(storage.os, "fsync", side_effect=[None, None, failure]), self.assertNoLogs(level="ERROR"),
            self.assertRaises(StorageFailed),
        ):
            await self.file.recover()
        self.assertFalse(self.path.exists())
        self.assertEqual(len((await self.file.recover()).untold), 1)

    async def test_only_cores_copies_of_this_file_are_deleted(self):
        self.core_saves_none()
        time = "2026-12-22T19:38:17.400837+00:00"
        ours = f"cassist.pairings.corrupt.{time}"
        foreign = [
            f"cassist.pairings2.corrupt.{time}", f"other.cassist.pairings.corrupt.{time}", "cassist.pairings.corrupt.mine",
            f"{ours}.bak", "cassist.pairings.backup", "cassist.pairings.newer.mine",
            f"cassist.pairings.newer.{'0' * 32}.bak", f"cassist.pairings.unusable.{'0' * 32}.bak",
            ours.replace("2026", "\u0662\u0660\u0662\u0666"),  # digits, but not Core's
        ]
        for name in (ours, *foreign):
            self.path.with_name(name).write_text(TOKEN)
        folder = "cassist.pairings.corrupt.2026-12-22T19:38:18+00:00"
        self.path.with_name(folder).mkdir()
        self.entries.append("in memory")
        self.assertEqual((await self.file.recover()).untold, [])
        self.assertIn(ours, self.others())
        self.entries.clear()
        with patch.object(storage.os, "geteuid", return_value=storage.os.geteuid() + 1):
            await self.file.recover()
        self.assertIn(ours, self.others())
        self.assertEqual((await self.file.recover()).untold, [ours])
        self.assertEqual(self.others(), sorted([*foreign, folder]))

    async def test_crash_between_the_steps(self):
        for step in ("rename", "note", "delete"):
            with self.subTest(step):
                self.put("{")
                if step == "rename":  # moved, but not noted
                    storage._move_unusable(str(self.path))
                elif step == "note":  # the note could not be written
                    with (
                        patch(WRITE, side_effect=WriteError("synthetic")), self.assertLogs(level="ERROR"),
                        self.assertRaises(StorageFailed),
                    ):
                        await self.restarted().recover()
                else:  # noted, but not deleted
                    with patch.object(storage.os, "unlink", side_effect=OSError(errno.EIO, "synthetic")):
                        result = await self.restarted().recover()
                    self.assertEqual((len(result.untold), result.again_in), (1, 60))
                self.assertEqual(len(self.others()), 1)
                after = self.restarted()
                result = await after.recover()
                self.assertEqual((len(result.untold), result.again_in, self.others()), (1, None, []))
                await after.told(result.untold[0])
                self.path.unlink()

    async def test_normal_file_is_neither_written_nor_moved(self):
        self.assertEqual(await self.file.recover(), storage.Recovery([], None))
        self.assertFalse(self.path.exists())
        self.core_saves_none()
        handle = await self.file.save(credentials())
        self.core_saves(handle)
        with patch(WRITE) as write:
            self.assertEqual(await self.file.recover(), storage.Recovery([], None))
            await self.file.told("missing")
        write.assert_not_called()
        self.assertIsNotNone(await self.file.pairing(handle))
        self.hass.set_state(CoreState.stopping)
        with self.assertRaises(StorageFailed):
            await self.file.recover()
        self.hass.set_state(CoreState.running)

    # Keys that were left without a player

    async def orphan(self, count=1):
        """Core has removed the players, and nothing of ours was there to run."""
        handles = [await self.file.save(credentials()) for _ in range(count)]
        self.core_saves_none()
        self.file = self.restarted()
        return handles

    async def test_orphaned_keys_go_with_one_note_in_one_write(self):
        await self.orphan(2)
        with patch(WRITE, side_effect=write_utf8_file_atomic) as write:
            result = await self.file.recover()
            self.assertEqual(write.call_count, 1)
            (note,) = result.orphaned
            self.assertEqual((result.untold, result.again_in), ([], None))
            for file in (self.file, self.restarted()):  # until told
                self.assertEqual((await file.recover()).orphaned, [note])
            self.assertEqual(write.call_count, 1)
        self.assertNotIn(TOKEN, self.path.read_text(encoding="utf-8"))
        await self.orphan()  # more of them, before the owner knows of the first
        (other,) = (await self.file.recover()).orphaned
        self.assertNotEqual(other, note)
        self.assertEqual(self.disk()["pairings"], {})
        await self.file.told(note)  # late, for the first one: that ends nothing
        self.assertEqual((await self.restarted().recover()).orphaned, [other])
        await self.file.told(other)
        self.assertEqual(await self.restarted().recover(), storage.Recovery([], None))

    async def test_damaged_keys_are_orphaned_too(self):
        (handle,) = await self.orphan()
        data = json.loads(self.path.read_text(encoding="utf-8"))
        data["data"]["pairings"][handle] = TOKEN
        self.path.write_text(json.dumps(data), encoding="utf-8")
        self.assertEqual(len((await self.file.recover()).orphaned), 1)
        self.assertNotIn(TOKEN, self.path.read_text(encoding="utf-8"))

    async def test_keys_stay_while_it_is_unclear(self):
        (handle,) = await self.orphan()
        core = self.path.with_name("core.config_entries")
        none = core.read_text(encoding="utf-8")
        before = self.path.read_bytes()
        for name, content in (
            ("another player", '{"data": {"entries": [{"domain": "cassist", "data": {"pairing": "other"}}]}}'),
            ("older kind of entry", '{"data": {"entries": [{"domain": "cassist", "data": {}}]}}'),
            ("not loaded yet", none.replace('"other", "data": {}', f'"cassist", "data": {{"pairing": "{handle}"}}')),
            ("damaged", "{"), ("missing", None),
        ):
            core.unlink(missing_ok=True)
            if content is not None:
                core.write_text(content, encoding="utf-8")
            with self.subTest(name):
                self.assertEqual((await self.restarted().recover()).orphaned, [])
                self.assertEqual(self.path.read_bytes(), before)
        core.write_text(none, encoding="utf-8")
        self.entries.append("in memory")
        self.assertEqual((await self.restarted().recover()).orphaned, [])
        self.assertEqual(self.path.read_bytes(), before)

    async def test_keys_stay_while_core_has_a_damaged_list(self):
        (handle,) = await self.orphan()
        whole = json.dumps({"data": {"entries": [{"domain": "cassist", "data": {"pairing": handle}}]}}).encode()
        copy = self.path.with_name("core.config_entries.corrupt.2026-12-22T19:38:17+00:00")
        before = self.path.read_bytes()
        at = whole.index(handle.encode())
        for name, content in (
            ("empty", b""), ("zero bytes", bytes(len(whole))), ("cut before the key", whole[:at]),
            ("cut inside the key", whole[:at + 5]), ("names the key", whole[:-3]), ("complete", whole),
        ):
            copy.write_bytes(content)
            with self.subTest(name):
                self.assertEqual(await self.restarted().recover(), storage.Recovery([], None))
                self.assertEqual(self.path.read_bytes(), before)
        copy.unlink()
        self.path.with_name("core.config_entries2.corrupt.other").touch()  # not Core's list
        self.assertEqual(len((await self.restarted().recover()).orphaned), 1)
        self.assertEqual(self.disk()["pairings"], {})

    async def test_tidy_keeps_every_key_while_core_has_a_damaged_list(self):
        lost = await self.file.save(credentials())
        old = await self.file.save(credentials())
        attempt = await self.file.begin_attempt("Player")
        new = await self.file.save(credentials(), attempt=attempt)
        await self.file.adopt(attempt, new, old)
        self.core_saves(new)
        copy = self.path.with_name("core.config_entries.corrupt.2026-12-22T19:38:17+00:00")
        copy.touch()
        self.file = self.restarted()
        await self.file.tidy({new})
        self.assertEqual(self.disk()["pairings"].keys(), {lost, old, new})
        self.assertEqual(self.disk()["attempts"], {})  # the entry is saved, so this is settled
        with patch(WRITE) as write:
            await self.file.tidy({new})
        write.assert_not_called()
        copy.unlink()
        await self.file.tidy({new})
        self.assertEqual(self.disk()["pairings"].keys(), {new})

    async def test_damaged_list_that_comes_or_goes_during_tidy_keeps_every_key(self):
        lost, used = [await self.file.save(credentials()) for _ in range(2)]
        self.core_saves(used)
        copy = self.path.with_name("core.config_entries.corrupt.2026-12-22T19:38:17+00:00")
        read = self.file._saved_handles
        for change in (copy.touch, copy.unlink):  # first it appears, then it goes
            async def reading(change=change):
                saved = await read()
                change()
                return saved

            with self.subTest(change.__name__), patch.object(self.file, "_saved_handles", reading):
                await self.file.tidy({used})
                self.assertEqual(self.disk()["pairings"].keys(), {lost, used})
        await self.file.tidy({used})
        self.assertEqual(self.disk()["pairings"].keys(), {used})

    async def test_removal_takes_only_its_own_keys_while_core_has_a_damaged_list(self):
        lost, other = [await self.file.save(credentials()) for _ in range(2)]
        new = await self.replaced(await self.file.save(credentials()))
        self.core_saves(new, other)
        self.path.with_name("core.config_entries.corrupt.2026-12-22T19:38:17+00:00").touch()
        self.file = self.restarted()
        await self.file.remove(new, {other})
        self.assertEqual((self.disk()["pairings"].keys(), self.disk()["attempts"]), ({lost, other}, {}))

    async def test_unreadable_folder_is_no_proof(self):
        with patch.object(storage.os, "scandir", side_effect=OSError(errno.EIO, "synthetic")):
            self.assertTrue(storage._list_was_lost(str(self.path.with_name("core.config_entries"))))

    async def test_keys_stay_while_a_window_needs_one(self):
        (old,) = await self.orphan()
        attempt = await self.file.begin_attempt(None)
        new = await self.file.save(credentials(), attempt=attempt)
        self.assertEqual((await self.file.recover()).orphaned, [])
        self.assertEqual(self.disk()["pairings"].keys(), {old, new})

    async def test_key_of_an_unfinished_attempt_has_its_own_repair(self):
        attempt = await self.file.begin_attempt(None)
        await self.file.save(credentials(), attempt=attempt)
        self.core_saves_none()
        self.file = self.restarted()
        self.assertEqual((await self.file.recover()).orphaned, [])
        self.assertEqual(self.disk()["pairings"], {})
        (left,) = await self.file.leftovers(set())
        self.assertEqual(left.attempt, attempt)
        self.assertIsNone(self.disk()["attempts"][attempt]["handle"])
        await self.orphan()  # another key has no attempt to speak for it
        self.assertEqual(len((await self.file.recover()).orphaned), 1)
        self.assertEqual(self.disk()["attempts"].keys(), {attempt})

    async def test_two_windows_at_once_leave_one_note(self):
        await self.orphan()
        first, second = await asyncio.gather(self.file.recover(), self.file.recover())
        self.assertEqual(len(first.orphaned), 1)
        self.assertEqual(first, second)

    async def test_pairing_begun_during_the_clean_up_keeps_its_key(self):
        await self.orphan()
        reached, gate, save = asyncio.Event(), asyncio.Event(), self.file._save

        async def slow(data):
            reached.set()
            await gate.wait()
            await save(data)

        async def pair():
            attempt = await self.file.begin_attempt(None)
            return await self.file.save(credentials(), attempt=attempt)

        with patch.object(self.file, "_save", slow):
            cleaning = asyncio.create_task(self.file.recover())
            async with asyncio.timeout(5):
                await reached.wait()
            pairing = asyncio.create_task(pair())
            await asyncio.sleep(0)
            gate.set()
            result, new = await asyncio.gather(cleaning, pairing)
        self.assertEqual(len(result.orphaned), 1)
        self.assertEqual(self.disk()["pairings"].keys(), {new})

    async def test_failed_clean_up_loses_neither_key_nor_message(self):
        await self.orphan()
        before = self.path.read_bytes()
        with (
            patch(WRITE, side_effect=WriteError("synthetic")), self.assertLogs(level="ERROR"),
            self.assertRaises(StorageFailed),
        ):
            await self.file.recover()
        self.assertEqual(self.path.read_bytes(), before)
        # Written, but the process ends before it can say so.
        with patch.object(storage, "_sync_folder", side_effect=[None, StorageFailed]), self.assertRaises(StorageFailed):
            await self.file.recover()
        self.assertEqual(self.disk()["pairings"], {})
        self.assertEqual(len((await self.restarted().recover()).orphaned), 1)

    async def test_cancelled_clean_up_is_finished(self):
        await self.orphan()
        cleaning = asyncio.create_task(self.file.recover())
        await asyncio.sleep(0)
        cleaning.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await cleaning
        await self.hass.async_block_till_done()
        self.assertEqual((self.disk()["pairings"], len(self.disk()["orphaned"])), ({}, 1))

    async def test_foreign_shape_is_refused(self):
        self.path.parent.mkdir(exist_ok=True)
        for data in ([], {"pairings": {}}, {"pairings": {}, "attempts": {}},
                     {"pairings": {}, "attempts": {"a": 1}, "sent": {}}, {"pairings": {}, "attempts": {}, "sent": {"a": "b"}},
                     {"pairings": {}, "attempts": {}, "sent": {}, "orphaned": {}},
                     {"pairings": {}, "attempts": {}, "sent": {}, "orphaned": [1]}):
            with self.subTest(data=data):
                self.path.write_text(json.dumps({
                    "version": 1, "minor_version": 1, "key": storage._KEY, "data": data,
                }))
                with self.assertRaises(StorageFailed):
                    await self.restarted().leftovers(set())


if __name__ == "__main__":
    unittest.main()
