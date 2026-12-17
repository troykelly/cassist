# SPDX-License-Identifier: Apache-2.0
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import sqlite3
import tempfile
from threading import Barrier
import unittest

from release.android import ANDROID_MAX_CODE, AndroidLedger, ReservationError
from release.versions import Version

COMMIT = '1' * 40
MANIFEST = 'a' * 64
PREVIEW = '2026.12.17.1-preview.1'
STABLE = '2026.12.17.1'


class AndroidLedgerTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / 'release state #1.sqlite3'
        self.ledger = AndroidLedger(self.path)

    def reserve(self, text, commit=COMMIT, manifest_sha256=MANIFEST):
        version = Version.parse(text)
        return self.ledger.reserve(version, expected_code=self.ledger.proposed_code(version),
                                   commit=commit, manifest_sha256=manifest_sha256)

    def test_retry_preserves_exact_identity_even_after_newer_reservations(self):
        self.ledger.initialize()
        preview = self.reserve(PREVIEW)
        stable = self.reserve(STABLE)
        self.assertEqual((preview.version_code, stable.version_code), (1, 2))
        self.assertEqual(preview.version_name, PREVIEW)
        self.assertEqual(stable.version_name, STABLE)
        self.ledger = AndroidLedger(self.path)
        self.ledger.initialize()  # Does not reset the existing ledger.
        self.assertEqual(self.reserve(PREVIEW), preview)
        self.assertEqual(self.reserve(STABLE), stable)
        for commit, digest in (('2' * 40, MANIFEST), (COMMIT, 'b' * 64)):
            with self.subTest(commit=commit, digest=digest), self.assertRaisesRegex(ReservationError, 'conflict'):
                self.reserve(PREVIEW, commit, digest)
        self.assertEqual(self.reserve('2026.12.18.1').version_code, 3)

    def test_daily_candidate_and_preview_sequences_and_stale_rejection(self):
        self.ledger.initialize()
        with self.assertRaisesRegex(ReservationError, 'sequence'):
            self.reserve('2026.12.17.2')
        with self.assertRaisesRegex(ReservationError, 'sequence'):
            self.reserve('2026.12.17.1-preview.2')
        self.assertEqual(self.reserve(PREVIEW).version_code, 1)
        with self.assertRaisesRegex(ReservationError, 'sequence'):
            self.reserve('2026.12.17.1-preview.3')
        self.assertEqual(self.reserve('2026.12.17.1-preview.2').version_code, 2)
        self.assertEqual(self.reserve(STABLE).version_code, 3)
        with self.assertRaisesRegex(ReservationError, 'stale'):
            self.reserve('2026.12.17.1-preview.3')
        with self.assertRaisesRegex(ReservationError, 'sequence'):
            self.reserve('2026.12.17.3')
        self.assertEqual(self.reserve('2026.12.17.2-preview.1').version_code, 4)
        self.assertEqual(self.reserve('2026.12.18.1').version_code, 5)
        with self.assertRaisesRegex(ReservationError, 'stale'):
            self.reserve('2026.12.17.2')

    def test_first_code_can_follow_external_high_water_mark_and_limit_is_inclusive(self):
        self.ledger.initialize(previous_code=ANDROID_MAX_CODE - 1)
        first = self.reserve(STABLE)
        self.assertEqual(first.version_code, 2_100_000_000)
        with self.assertRaisesRegex(ReservationError, 'exhausted'):
            self.reserve('2026.12.17.2')
        self.assertEqual(self.reserve(STABLE), first)
        with self.assertRaisesRegex(ReservationError, 'baseline'):
            self.ledger.initialize(previous_code=0)

    def test_missing_or_foreign_ledger_fails_closed(self):
        with self.assertRaises(sqlite3.OperationalError):
            self.reserve(STABLE)
        self.assertFalse(self.path.exists())
        with sqlite3.connect(self.path) as connection:
            connection.execute('CREATE TABLE unrelated (id INTEGER)')
        with self.assertRaises(ReservationError):
            self.ledger.initialize()
        with self.assertRaises(ReservationError):
            self.reserve(STABLE)

    def test_invalid_binding_is_not_reserved(self):
        self.ledger.initialize()
        for commit, digest in (('123abc', MANIFEST), ('0' * 40, MANIFEST), (COMMIT, MANIFEST.upper()), (COMMIT, 'a' * 65)):
            with self.subTest(commit=commit, digest=digest), self.assertRaises(ValueError):
                self.reserve(STABLE, commit, digest)
        self.assertEqual(self.reserve(STABLE, '1' * 64).version_code, 1)

    def test_failed_insert_does_not_consume_code(self):
        self.ledger.initialize()
        with sqlite3.connect(self.path) as connection:
            connection.execute("CREATE TRIGGER fail_insert BEFORE INSERT ON reservations "
                               "BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END")
        with self.assertRaisesRegex(sqlite3.IntegrityError, 'synthetic failure'):
            self.reserve(PREVIEW)
        with sqlite3.connect(self.path) as connection:
            connection.execute('DROP TRIGGER fail_insert')
        self.assertEqual(self.reserve(PREVIEW).version_code, 1)

    def test_stale_manifest_code_cannot_bind_or_consume_a_reservation(self):
        self.ledger.initialize()
        stable = Version.parse(STABLE)
        code = self.ledger.proposed_code(stable)
        self.assertEqual(code, 1)
        self.assertEqual(self.reserve(PREVIEW).version_code, 1)
        with self.assertRaisesRegex(ReservationError, 'versionCode changed'):
            self.ledger.reserve(stable, expected_code=code, commit=COMMIT, manifest_sha256=MANIFEST)
        reservation = self.reserve(STABLE, manifest_sha256='b' * 64)
        self.assertEqual(reservation.version_code, 2)
        self.assertEqual(self.ledger.proposed_code(stable), 2)
        with self.assertRaisesRegex(ReservationError, 'conflict'):
            self.ledger.reserve(stable, expected_code=code, commit=COMMIT, manifest_sha256='b' * 64)

    def test_concurrent_duplicates_recover_one_mapping_and_conflicts_fail(self):
        self.ledger.initialize()
        barrier = Barrier(8, timeout=10)
        version = Version.parse(PREVIEW)

        def attempt(index):
            code = self.ledger.proposed_code(version)
            barrier.wait()
            try:
                return self.ledger.reserve(version, expected_code=code, manifest_sha256=MANIFEST,
                                           commit='1' * 40 if index < 4 else '2' * 40)
            except ReservationError as exc:
                self.assertIn('conflict', str(exc))
                return None

        with ThreadPoolExecutor(max_workers=8) as executor:
            results = list(executor.map(attempt, range(8)))
        winners = [result for result in results if result is not None]
        self.assertEqual(len(winners), 4)
        self.assertEqual(set(winners), {winners[0]})
        self.assertEqual(winners[0].version_code, 1)
        self.assertEqual(self.reserve(STABLE).version_code, 2)
