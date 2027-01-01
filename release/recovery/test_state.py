# SPDX-License-Identifier: Apache-2.0
"""Crash/retry and decision tests using only synthetic local evidence."""

from contextlib import closing
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from release.android import AndroidLedger
from release.authority.policy import VerifiedRelease
from release.inventory import preflight as gate
from release.inventory.test_preflight import COMMIT, HEX, digest, encoded, fixture
from release.recovery import state
from release.versions import Version


class Decisions(unittest.TestCase):
    def setUp(self):
        self.tmp = TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = Path(self.tmp.name)
        self.android = AndroidLedger(self.path / 'android.sqlite3')
        self.android.initialize()
        self.store = self.reopen()
        self.store.initialize()

    def reopen(self):
        return state.Store(self.path, repository_id=1, authority_id=HEX, android=self.android)

    def candidate(self, *, channel='stable', n=1, code=1, release_id=None, inventory=None):
        inv, man, evidence = fixture(channel)
        if inventory is not None:
            inv = inventory
        version = Version(2026, 12, 17, n, 1 if channel == 'preview' else None)
        man.update(version=str(version), inventory_sha256=digest(encoded(inv)))
        man['targets']['android-play']['platform_mappings'].update(
            versionName=str(version), versionCode=str(code), track='open-testing' if version.preview else 'production')
        evidence['manifest_sha256'] = digest(encoded(man))
        targets = tuple(state.Target(name, name in ('android-play', 'release-assets'), HEX) for name in inv['targets'])
        return VerifiedRelease(1, release_id if release_id is not None else code, 2, version, COMMIT), inv, man, evidence, targets

    def admit(self, turn, candidate, **kwargs):
        auth, inv, man, evidence, targets = candidate
        with patch.object(gate, 'candidate', return_value=(encoded(inv), lambda _: True)):
            return turn.admit(auth, manifest=encoded(man), manifest_pin=digest(encoded(man)), evidence=encoded(evidence),
                              targets=targets, has_record=self.record, **kwargs)

    @staticmethod
    def record(*_):
        return True

    @staticmethod
    def observe(turn, operation, result, *, retry_at=None):
        # These tests exercise the coordinator's state machine in isolation;
        # test_quarantine covers the public receiver dispatch boundary.
        return turn._reconcile(operation, lambda op: state.Observation(op, result, HEX, retry_at))

    def finish(self, turn, candidate):
        version = candidate[0].version
        while operation := turn.next_operation(version):
            self.assertIsNone(self.observe(turn, operation, state.Result.MATCH))
        return turn.complete(version, lambda _: encoded(candidate[3]), self.record)

    def to_first_irreversible(self, turn, version):
        phases = []
        while operation := turn.next_operation(version):
            if operation.phase == 'activate' and operation.target.irreversible:
                break
            phases.append(operation.phase)
            self.observe(turn, operation, state.Result.MATCH)
        self.assertEqual(phases, ['stage'] * len(gate.REQUIRED) + ['activate'] * (len(gate.REQUIRED) - 2))
        return operation

    def child(self, code, *args):
        return subprocess.run([sys.executable, '-B', '-c', code, str(self.path), HEX, *args],
                              capture_output=True, timeout=10)

    def test_complete_and_duplicate_history_do_not_repoint_other_channels(self):
        preview = self.candidate(channel='preview')
        stable = self.candidate(code=2)
        latest = self.candidate(n=2, code=3)
        with self.store.delivery() as turn:
            self.assertIsNone(turn.recovery_head())
            a = self.admit(turn, preview)
            self.assertEqual(turn.recovery_head().binding, a)
            self.assertIsNone(turn.recovery_head().pending)
            with self.assertRaisesRegex(state.Refused, 'unresolved'):
                self.admit(turn, stable)
            self.assertIsNone(self.store.current('preview'))
            self.assertEqual(a, self.finish(turn, preview))
            self.assertIsNone(self.store.current('stable'))
            b = self.admit(turn, stable)
            self.assertEqual(turn.recovery_head().binding, b)
            self.assertEqual(a, self.store.current('preview'))
            self.finish(turn, stable)
            c = self.admit(turn, latest)
            self.finish(turn, latest)
            self.assertEqual(b, turn.complete(stable[0].version, None, None))
            self.assertEqual(a, self.admit(turn, preview))
            self.assertEqual(a, self.store.current('preview'))
            self.assertEqual(c, self.store.current('stable'))
            self.assertIsNone(turn.recovery_head())
            with self.assertRaisesRegex(state.Refused, 'stale'):
                self.admit(turn, self.candidate(channel='preview', n=2, code=4))

    def test_rejects_policy_floor_incomplete_candidate_and_plan_conflict(self):
        ready = self.candidate()
        planned = gate.decode((Path(gate.__file__).parent / 'targets.json').read_bytes(), 'inventory')
        with self.store.delivery() as turn:
            with self.assertRaisesRegex(gate.Invalid, 'not ready'):
                self.admit(turn, self.candidate(inventory=planned))
            with self.assertRaisesRegex(state.Refused, 'exact inventory'):
                self.admit(turn, (*ready[:-1], ready[-1][1:]))
            with self.assertRaisesRegex(state.Refused, 'irreversible'):
                self.admit(turn, (*ready[:-1], tuple(state.Target(t.name, False, HEX) for t in ready[-1])))
            self.admit(turn, ready)
            with self.assertRaisesRegex(state.Refused, 'binding conflict'):
                self.admit(turn, (*ready[:-1], ready[-1][::-1]))
            ready[2]['targets']['engine-linux-amd64']['artifacts']['binary'] = 'b' * 64
            ready[3]['manifest_sha256'] = digest(encoded(ready[2]))
            with self.assertRaisesRegex(state.Refused, 'binding conflict'):
                self.admit(turn, ready)

    def test_process_lease_and_crash_after_permit_reconciles_without_duplication(self):
        candidate = self.candidate()
        version = candidate[0].version
        code = '''
from pathlib import Path
import os, sys
from release.android import AndroidLedger
from release.recovery.state import Store, Busy, Observation, Result
from release.versions import Version
path, pin, version = Path(sys.argv[1]), sys.argv[2], Version.parse(sys.argv[3])
store = Store(path, repository_id=1, authority_id=pin, android=AndroidLedger(path/'android.sqlite3'))
try:
    with store.delivery() as turn:
        op = turn.next_operation(version)
        permit = turn.reconcile(op, lambda op: Observation(op, Result.ABSENT, pin))
        assert permit and permit.operation == op
        os._exit(76)
except Busy:
    sys.exit(77)
'''
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            op = turn.next_operation(version)  # crash before any remote call is safe too
            contender = self.child(code, str(version))
            self.assertEqual(contender.returncode, 77, contender.stderr)
        with self.assertRaisesRegex(state.Refused, 'live'):
            turn.next_operation(version)
        with self.assertRaisesRegex(state.Refused, 'live'):
            turn.recovery_head()
        crashed = self.child(code, str(version))
        self.assertEqual(crashed.returncode, 76, crashed.stderr)
        self.assertEqual(op, self.reopen().status(version).pending)
        with self.reopen().delivery() as turn:
            self.assertEqual(turn.recovery_head().pending, op)
            self.assertIsNone(self.observe(turn, op, state.Result.MATCH))  # provider wrote before checkpoint
            self.assertNotEqual(op, turn.next_operation(version))

    def test_delay_and_retry_afford_same_key_only_after_inspection(self):
        candidate = self.candidate()
        version = candidate[0].version
        with self.store.delivery() as turn, patch.object(state.time, 'time', return_value=100):
            self.admit(turn, candidate)
            op = turn.next_operation(version)
            self.assertEqual(op, self.observe(turn, op, state.Result.ABSENT).operation)
            self.observe(turn, op, state.Result.PENDING, retry_at=200)
        self.assertEqual(self.reopen().status(version).retry_at, 200)
        with self.reopen().delivery() as turn, patch.object(state.time, 'time', return_value=199):
            self.assertEqual((turn.recovery_head().pending, turn.recovery_head().retry_at), (op, 200))
            self.assertIsNone(turn.reconcile(op, self.fail))
        with self.reopen().delivery() as turn, patch.object(state.time, 'time', return_value=200):
            self.assertEqual(op.key, self.observe(turn, op, state.Result.ABSENT).operation.key)
            with self.assertRaisesRegex(state.Refused, 'does not bind'):
                turn.reconcile(op, lambda _: state.Observation(None, state.Result.MATCH, HEX))
            self.observe(turn, op, state.Result.CONFLICT)
            self.assertIsNone(self.observe(turn, op, state.Result.ABSENT))
            self.assertTrue(self.store.status(version).conflict)
            with self.assertRaisesRegex(state.Refused, 'incomplete'):
                turn.finish_rollback(version)

    def test_failed_reversible_health_restores_in_reverse_without_pointer(self):
        candidate = self.candidate()
        version = candidate[0].version
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            while (op := turn.next_operation(version)).phase == 'stage':
                self.observe(turn, op, state.Result.MATCH)
            first = op.target
            self.observe(turn, op, state.Result.MATCH)
            second = turn.next_operation(version)
            self.observe(turn, second, state.Result.UNHEALTHY)
            self.assertEqual(self.store.status(version).decision, 'rollback')
            self.assertEqual(turn.recovery_head(), self.store.status(version))
            for expected in (second.target, first):
                op = turn.next_operation(version)
                self.assertEqual((op.phase, op.target), ('restore', expected))
                self.assertIsNotNone(self.observe(turn, op, state.Result.ABSENT))
                self.observe(turn, op, state.Result.MATCH)
            turn.finish_rollback(version)
            self.assertIsNone(turn.recovery_head())
        status = self.reopen().status(version)
        self.assertEqual((status.decision, status.exposed), ('restored', ()))
        self.assertIsNone(self.store.current('stable'))

    def test_reopen_mid_rollback_reconciles_only_remaining_restore(self):
        # The store is closed cleanly and opened again in one process. This is no crash or power loss.
        previous = self.candidate()
        candidate = self.candidate(n=2, code=2)
        version = candidate[0].version
        with self.store.delivery() as turn:
            self.admit(turn, previous)
            stable = self.finish(turn, previous)
            self.admit(turn, candidate)
            while (first := turn.next_operation(version)).phase == 'stage':
                self.observe(turn, first, state.Result.MATCH)
            self.observe(turn, first, state.Result.MATCH)
            second = turn.next_operation(version)
            self.observe(turn, second, state.Result.UNHEALTHY)

            restored = turn.next_operation(version)
            self.assertEqual((restored.phase, restored.target), ('restore', second.target))
            self.assertEqual(self.observe(turn, restored, state.Result.ABSENT).operation, restored)
            self.assertIsNone(self.observe(turn, restored, state.Result.MATCH))
            outstanding = turn.next_operation(version)
            self.assertEqual((outstanding.phase, outstanding.target), ('restore', first.target))
            self.assertEqual(self.observe(turn, outstanding, state.Result.ABSENT).operation, outstanding)
            # The provider applied this restore, but its answer was lost before checkpointing.
            self.assertEqual(self.store.current('stable'), stable)

        reopened = self.reopen()
        with reopened.delivery() as turn:
            self.assertEqual(turn.recovery_head().pending, outstanding)
            with self.assertRaisesRegex(state.Refused, 'rollback is incomplete'):
                turn.finish_rollback(version)
            self.assertEqual(turn.next_operation(version), outstanding)
            self.assertIsNone(self.observe(turn, outstanding, state.Result.MATCH))  # No new write permit.
            self.assertIsNone(turn.next_operation(version))  # Neither restore is repeated.
            self.assertEqual(reopened.current('stable'), stable)
            turn.finish_rollback(version)
            self.assertIsNone(turn.recovery_head())
        status = reopened.status(version)
        self.assertEqual((status.decision, status.exposed), ('restored', ()))
        self.assertEqual(reopened.current('stable'), stable)

    def test_issued_activation_requires_positive_resolution_after_failure(self):
        candidate = self.candidate()
        version = candidate[0].version
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            while (op := turn.next_operation(version)).phase == 'stage':
                self.observe(turn, op, state.Result.MATCH)
            self.assertFalse(op.target.irreversible)
            self.assertIsNotNone(self.observe(turn, op, state.Result.ABSENT))
            turn.fail(version, HEX)
        with self.reopen().delivery() as turn:
            self.assertIsNone(self.observe(turn, op, state.Result.ABSENT))
            self.assertEqual(self.store.status(version).uncertain_exposure, op.target.name)
            self.assertEqual(turn.next_operation(version), op)
            with self.assertRaisesRegex(state.Refused, 'incomplete'):
                turn.finish_rollback(version)
            with self.assertRaisesRegex(state.Refused, 'unresolved'):
                self.admit(turn, self.candidate(n=2, code=2))
            self.observe(turn, op, state.Result.QUIESCENT)
            self.assertIsNone(self.store.status(version).uncertain_exposure)
            turn.finish_rollback(version)

    def test_issued_activation_late_match_requires_restore(self):
        candidate = self.candidate()
        version = candidate[0].version
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            while (op := turn.next_operation(version)).phase == 'stage':
                self.observe(turn, op, state.Result.MATCH)
            self.observe(turn, op, state.Result.ABSENT)
            turn.fail(version, HEX)
            self.observe(turn, op, state.Result.ABSENT)
            self.observe(turn, op, state.Result.MATCH)
            self.assertIn(op.target.name, self.store.status(version).exposed)
            restore = turn.next_operation(version)
            self.assertEqual((restore.target, restore.phase), (op.target, 'restore'))
            self.observe(turn, restore, state.Result.MATCH)
            turn.finish_rollback(version)

    def test_partial_irreversible_blocks_rollback_and_can_recover_forward(self):
        candidate = self.candidate()
        version = candidate[0].version
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            op = self.to_first_irreversible(turn, version)
            self.assertIsNotNone(self.observe(turn, op, state.Result.ABSENT))
        status = self.reopen().status(version)
        self.assertTrue(status.forward_only)
        self.assertEqual(status.uncertain_exposure, op.target.name)
        with self.reopen().delivery() as turn:
            self.observe(turn, op, state.Result.UNHEALTHY)
            status = self.store.status(version)
            self.assertEqual(status.decision, 'forward')
            self.assertIn(op.target.name, status.exposed)
            self.assertIsNone(turn.next_operation(version))
            self.assertIsNone(self.store.current('stable'))
            with self.assertRaisesRegex(state.Refused, 'unsafe'):
                turn.finish_rollback(version)
            wrong = self.candidate(channel='preview', n=2, code=2)
            with self.assertRaisesRegex(state.Refused, 'same-channel'):
                self.admit(turn, wrong, successor_of=version, compatibility_sha256=HEX)
            turn.resume_forward(version, HEX)
            self.assertEqual(op, turn.next_operation(version))
            self.observe(turn, op, state.Result.MATCH)
            self.finish(turn, candidate)
        self.assertEqual(self.store.current('stable').version, str(version))

    def test_successor_preserves_partial_exposure_and_requires_quiescence(self):
        candidate = self.candidate()
        version = candidate[0].version
        successor = self.candidate(n=2, code=2)
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            op = self.to_first_irreversible(turn, version)
            self.observe(turn, op, state.Result.ABSENT)
            turn.fail(version, HEX)
            with self.assertRaisesRegex(state.Refused, 'quiescent'):
                self.admit(turn, successor, successor_of=version, compatibility_sha256=HEX)
            self.observe(turn, op, state.Result.MATCH)
            self.assertEqual(turn.recovery_head().decision, 'forward')
            with patch.object(self.android, 'reserve', side_effect=OSError('synthetic successor interruption')):
                with self.assertRaisesRegex(OSError, 'successor interruption'):
                    self.admit(turn, successor, successor_of=version, compatibility_sha256=HEX)
        with self.reopen().delivery() as turn:
            head = turn.recovery_head()
            self.assertIsInstance(head, state.AdmissionHead)
            self.assertEqual(head.version, successor[0].version)
            self.assertEqual(turn.recovery_head().ticket_sha256, head.ticket_sha256)
            with self.assertRaisesRegex(state.Refused, 'interrupted admission'):
                turn.next_operation(version)
            self.assertEqual(turn.recovery_head(), head)
            self.admit(turn, successor, successor_of=version, compatibility_sha256=HEX)
            self.assertEqual(turn.recovery_head().binding.version, str(head.version))
            self.assertTrue(self.store.status(successor[0].version).forward_only)
            status = self.store.status(version)
            self.assertEqual(status.decision, 'superseded')
            self.assertIn(op.target.name, status.exposed)
            self.assertIsNone(self.store.current('stable'))
            self.finish(turn, successor)

    def test_completion_validates_all_targets_and_pointer_transaction_rolls_back(self):
        candidate = self.candidate()
        version = candidate[0].version
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            while op := turn.next_operation(version):
                self.observe(turn, op, state.Result.MATCH)
            evidence = candidate[3]
            with self.assertRaises(gate.Invalid):
                turn.complete(version, lambda _: encoded(evidence),
                              lambda _digest, _manifest, target, step: (target, step) != ('android-play', 'verification'))
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                db.execute('''CREATE TRIGGER interrupt_pointer BEFORE INSERT ON pointers
                              BEGIN SELECT RAISE(ABORT, 'injected interruption'); END''')
            with self.assertRaisesRegex(sqlite3.IntegrityError, 'interruption'):
                turn.complete(version, lambda _: encoded(evidence), self.record)
            self.assertEqual(self.reopen().status(version).decision, 'running')
            self.assertIsNone(self.store.current('stable'))
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                db.execute('DROP TRIGGER interrupt_pointer')
            turn.complete(version, lambda _: encoded(evidence), self.record)
        self.assertEqual(self.reopen().status(version).decision, 'complete')
        self.assertEqual(self.reopen().current('stable').version, str(version))

    def test_completion_rejects_concurrent_health_change_and_aba_generation(self):
        candidate = self.candidate()
        version = candidate[0].version
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            while op := turn.next_operation(version):
                self.observe(turn, op, state.Result.MATCH)

            def observe(_, *, aba=False):
                # Simulates a writer changing coordinator state while remote
                # verification runs (outside a SQLite write transaction).
                with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                    db.execute("UPDATE targets SET state = 'unhealthy' WHERE name = 'cloud-backend'")
                    if aba:
                        db.execute("UPDATE targets SET state = 'active' WHERE name = 'cloud-backend'")
                return encoded(candidate[3])

            with self.assertRaisesRegex(state.Refused, 'changed during completion'):
                turn.complete(version, lambda b: observe(b, aba=True), self.record)
            with self.assertRaisesRegex(state.Refused, 'changed during completion'):
                turn.complete(version, observe, self.record)
            self.assertIsNone(self.store.current('stable'))
            self.assertEqual(self.store.status(version).decision, 'running')
            with self.assertRaisesRegex(state.Refused, 'healthy full rollout'):
                turn.complete(version, observe, self.record)

    def test_inspection_rejects_changed_intent(self):
        candidate = self.candidate()
        version = candidate[0].version
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            op = turn.next_operation(version)

            def observe(operation):
                with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                    db.execute('UPDATE pending SET conflict = 1')
                return state.Observation(operation, state.Result.ABSENT, HEX)

            with self.assertRaisesRegex(state.Refused, 'changed during remote inspection'):
                turn.reconcile(op, observe)
            self.assertTrue(self.store.status(version).conflict)

    def test_reservation_preceding_admission_can_be_replayed(self):
        candidate = self.candidate()
        version = candidate[0].version
        original = self.android.reserve

        def interrupt(*args, **kwargs):
            original(*args, **kwargs)
            raise OSError('synthetic crash between databases')

        with self.store.delivery() as turn, patch.object(self.android, 'reserve', side_effect=interrupt):
            with self.assertRaisesRegex(OSError, 'between databases'):
                self.admit(turn, candidate)
        self.assertEqual(self.reopen().pending_admission(), str(version))
        with self.reopen().delivery() as turn:
            head = turn.recovery_head()
            self.assertIsInstance(head, state.AdmissionHead)
            self.assertEqual(head.version, version)
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db:
                self.assertEqual(db.execute('SELECT ticket FROM admission').fetchone(), (head.ticket_sha256,))
            with self.assertRaisesRegex(state.Refused, 'admission must be reconciled'):
                self.admit(turn, self.candidate(n=2, code=2))
        with self.store.delivery() as turn:
            self.assertEqual(self.admit(turn, candidate).android_code, 1)
            self.assertEqual(turn.recovery_head(), self.store.status(version))
        self.assertIsNone(self.reopen().pending_admission())

    def test_recovery_head_reads_one_snapshot_without_mutation(self):
        with self.store.delivery() as turn:
            candidate = self.candidate()
            binding = self.admit(turn, candidate)
            version = candidate[0].version
            with patch.object(self.store, '_transaction', wraps=self.store._transaction) as transaction:
                self.assertEqual(turn.recovery_head().binding, binding)
                transaction.assert_called_once_with('ro')
            self.assertIsNone(self.store.status(version).pending)
            op = turn.next_operation(version)
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db:
                before = db.execute('SELECT generation FROM configuration').fetchone()
                self.assertEqual(turn.recovery_head().pending, op)
                self.assertEqual(db.execute('SELECT generation FROM configuration').fetchone(), before)

    def test_recovery_head_refuses_inconsistent_restart_state(self):
        candidate = self.candidate()
        version = candidate[0].version
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                db.execute('INSERT INTO admission VALUES (1, ?, ?)', (str(Version(2026, 12, 17, 2)), HEX))
            with self.assertRaisesRegex(state.Refused, 'conflicts with unresolved release'):
                turn.recovery_head()
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                db.execute('DELETE FROM admission')
            turn.next_operation(version)
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                db.execute('INSERT INTO admission VALUES (1, ?, ?)', (str(Version(2026, 12, 17, 2)), HEX))
            with self.assertRaisesRegex(state.Refused, 'no matching recovery head'):
                turn.recovery_head()
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                db.execute('DELETE FROM admission')
                db.execute("UPDATE pending SET phase = 'unknown'")
            with self.assertRaisesRegex(state.Refused, 'invalid pending recovery state'):
                turn.recovery_head()
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                db.execute("UPDATE pending SET phase = 'stage'")
            for decision in ('complete', 'unknown'):
                with self.subTest(decision=decision):
                    with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                        db.execute('UPDATE releases SET decision = ?', (decision,))
                    with self.assertRaisesRegex(state.Refused, 'no matching recovery head'):
                        turn.recovery_head()
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                db.execute('DELETE FROM releases')  # synthesize an orphan, with SQLite foreign keys off
            with self.assertRaisesRegex(state.Refused, 'no matching recovery head'):
                turn.recovery_head()

    def test_recovery_head_refuses_stage_for_checkpointed_target(self):
        candidate = self.candidate()
        version = candidate[0].version
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            op = turn.next_operation(version)
            self.assertEqual(op.phase, 'stage')
        with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
            # A legal stage checkpoint would also remove the intent.
            updated = db.execute("UPDATE targets SET state = 'staged' "
                                 'WHERE release = (SELECT release FROM pending) AND name = ?',
                                 (op.target.name,))
            self.assertEqual(updated.rowcount, 1)
            before = db.execute('SELECT generation FROM configuration').fetchone()
        with self.reopen().delivery() as turn:
            with self.assertRaisesRegex(state.Refused, 'pending stage requires a new target'):
                turn.recovery_head()
        with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db:
            self.assertEqual(db.execute('SELECT generation FROM configuration').fetchone(), before)

    def test_recovery_head_refuses_ticket_older_than_completed_history(self):
        candidate = self.candidate()
        stale = Version(2026, 12, 16, 1)
        with self.store.delivery() as turn:
            self.admit(turn, candidate)
            self.finish(turn, candidate)
            self.assertIsNone(turn.recovery_head())
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db, db:
                db.execute('INSERT INTO admission VALUES (1, ?, ?)', (str(stale), HEX))
            with self.assertRaisesRegex(state.Refused, 'stale admission ticket'):
                turn.recovery_head()

    def test_wrong_authority_fails_closed(self):
        other = state.Store(self.path, repository_id=1, authority_id='b' * 64, android=self.android)
        with self.assertRaisesRegex(state.Refused, 'configured'):
            with other.delivery():
                self.fail('unexpected lease')


if __name__ == '__main__':
    unittest.main()
