# SPDX-License-Identifier: Apache-2.0
"""Real local adapter and process-death tests, with synthetic bytes only."""

from dataclasses import replace
from pathlib import Path
import stat
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from release.inventory import preflight as gate
from release.inventory.test_preflight import HEX, digest, encoded
from release.recovery import quarantine as q, state, test_state
from release.versions import Version

CODE = b'synthetic private code payload\n'
PLAN = b'synthetic unexecuted plan payload\n'


class QuarantineTests(unittest.TestCase):
    reopen = test_state.Decisions.reopen
    candidate = test_state.Decisions.candidate
    admit = test_state.Decisions.admit
    record = staticmethod(test_state.Decisions.record)
    child = test_state.Decisions.child

    def setUp(self):
        test_state.Decisions.setUp(self)
        self.source = self.path / 'source'
        self.source.mkdir(mode=0o700)
        self.root = self.path / 'quarantine'
        self.root.mkdir(mode=0o700)
        self.adapter = q.ReceiverQuarantine(self.root)
        (self.source / q._CODE).write_bytes(CODE)
        (self.source / q._PLAN).write_bytes(PLAN)
        self.release = self.candidate()
        self.rel = self.release[0].version
        target = self.release[2]['targets'][q.TARGET]
        target['artifacts']['receiver-code'] = digest(CODE)
        target['infrastructure_plans']['receiver-registration'] = digest(PLAN)
        self.release[3]['manifest_sha256'] = digest(encoded(self.release[2]))
        ordered = tuple(sorted(self.release[-1], key=lambda t: t.name != q.TARGET))
        self.release = (*self.release[:-1], ordered)

    def begin(self, turn):
        self.admit(turn, self.release)
        return turn.next_operation(self.rel)

    def submit(self, turn, op):
        return turn.dispatch_receiver_stage(op, self.source, self.adapter)

    def test_one_dispatch_no_early_checkpoint_exact_match_and_private_receipt(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            with self.assertRaisesRegex(state.Refused, 'verified receiver stage'):
                turn.reconcile(op, self.fail)
            self.assertIs(self.submit(turn, op), q.StageDispatch.SUBMITTED)
            self.assertEqual(self.store.status(self.rel).pending, op)
            entry = self.root / op.key
            self.assertEqual(set(p.name for p in entry.iterdir()), {q._RECEIPT, q._CODE})
            self.assertEqual(stat.S_IMODE(entry.stat().st_mode), 0o500)
            for name in (q._RECEIPT, q._CODE):
                self.assertEqual(stat.S_IMODE((entry / name).stat().st_mode), 0o400)
            self.assertEqual((entry / q._CODE).read_bytes(), CODE)
            self.assertNotIn(PLAN, (entry / q._RECEIPT).read_bytes())
        with self.assertRaisesRegex(state.Refused, 'live'):
            self.submit(turn, op)
        # Reconciliation must be independent of source and must not call submit.
        (self.source / q._CODE).unlink()
        with self.reopen().delivery() as turn, patch.object(q._LocalStage, 'submit', side_effect=self.fail):
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            with self.assertRaisesRegex(state.Refused, 'not current'):
                self.submit(turn, op)
            self.assertIsNone(self.store.status(self.rel).pending)
            self.assertNotEqual(turn.next_operation(self.rel).target.name, q.TARGET)
            with self.assertRaisesRegex(state.Refused, 'healthy full rollout'):
                turn.complete(self.rel, self.fail, self.fail)
        self.assertIsNone(self.store.current('stable'))
        self.assertIsNone(self.store.current('preview'))

    def test_pre_admission_activation_other_target_and_foreign_binding_refused(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            for wrong in (replace(op, phase='activate'), replace(op, phase='restore'),
                          replace(op, target=replace(op.target, name='cloud-infrastructure')),
                          replace(op, binding=replace(op.binding, channel='preview')),
                          replace(op, binding=replace(op.binding, version=str(Version(2026, 12, 17, 1, 1))))):
                with self.assertRaises(state.Refused):
                    self.submit(turn, wrong)
            self.assertFalse(tuple(self.root.iterdir()))

    def test_abort_from_bad_source_never_commits_and_can_retry_original_bytes(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            plan = self.source / q._PLAN
            plan.write_bytes(b'wrong plan')
            with self.assertRaisesRegex(gate.Invalid, 'digest mismatch'):
                self.submit(turn, op)
            self.assertFalse((self.root / op.key).exists())
            plan.write_bytes(PLAN)
            code = self.source / q._CODE
            code.write_bytes(b'wrong code')
            with self.assertRaisesRegex(gate.Invalid, 'digest mismatch'):
                self.submit(turn, op)
            self.assertFalse((self.root / op.key).exists())
            code.write_bytes(CODE)
            self.assertIs(self.submit(turn, op), q.StageDispatch.SUBMITTED)

    def test_source_switch_during_descriptor_consumption_refused(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            original = q.staged.Stage.payload

            def swap(stage, name, expected, limit, buffer, *, write=None):
                if write is not None:
                    prior = write

                    def write(chunk):
                        prior(chunk)
                        (self.source / q._CODE).rename(self.source / 'removed')
                        (self.source / q._CODE).write_bytes(CODE)
                original(stage, name, expected, limit, buffer, write=write)

            with patch.object(q.staged.Stage, 'payload', swap), self.assertRaisesRegex(gate.Invalid, 'changed|replaced'):
                self.submit(turn, op)
            self.assertFalse((self.root / op.key).exists())
            self.assertEqual(self.store.status(self.rel).pending, op)

    def test_committed_receipt_conflict_is_never_replaced(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            self.submit(turn, op)
            receipt = self.root / op.key / q._RECEIPT
            receipt.chmod(0o600)  # permission drift alone is a conflict
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertTrue(self.store.status(self.rel).conflict)
            self.assertEqual(self.store.status(self.rel).pending, op)
            self.assertEqual(stat.S_IMODE(receipt.stat().st_mode), 0o600)

    def test_corrupt_or_foreign_committed_entry_is_not_rewritten(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            self.submit(turn, op)
            payload = self.root / op.key / q._CODE
            payload.chmod(0o600)
            payload.write_bytes(b'wrong')
            payload.chmod(0o400)
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertTrue(self.store.status(self.rel).conflict)
            self.assertEqual(payload.read_bytes(), b'wrong')

    def test_refuses_root_replacement_after_dispatch(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            self.submit(turn, op)
            self.root.rename(self.path / 'original')
            self.root.mkdir(mode=0o700)
            with self.assertRaisesRegex(state.Refused, 'root changed'):
                self.submit(turn, op)
            self.assertFalse(tuple(self.root.iterdir()))
            self.assertEqual(self.store.status(self.rel).pending, op)

    def test_private_root_required_and_rollback_distinguishes_no_effect(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            self.root.chmod(0o755)
            with self.assertRaisesRegex(gate.Invalid, 'permissions'):
                self.submit(turn, op)
            self.root.chmod(0o700)
            turn.fail(self.rel, HEX)
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertFalse(tuple(self.root.iterdir()))
            turn.finish_rollback(self.rel)

    def test_process_death_before_and_after_commit_marker(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
        child = '''
import os, sys
from pathlib import Path
from release.android import AndroidLedger
from release.recovery import quarantine as q, state
from release.versions import Version
root, authority, calver, when = Path(sys.argv[1]), *sys.argv[2:]
store = state.Store(root, repository_id=1, authority_id=authority, android=AndroidLedger(root/'android.sqlite3'))
rename = os.rename
def interrupt(*args, **kwargs):
    if when == 'after':
        rename(*args, **kwargs)
    os._exit(86)
os.rename = interrupt
with store.delivery() as turn:
    turn.dispatch_receiver_stage(turn.next_operation(Version.parse(calver)), root/'source',
                                 q.ReceiverQuarantine(root/'quarantine'))
'''
        for when in ('before', 'after'):
            attempt = self.child(child, str(self.rel), when)
            self.assertEqual(attempt.returncode, 86, attempt.stderr)
            self.assertEqual(self.reopen().status(self.rel).pending, op)
            self.assertEqual((self.root / op.key).is_dir(), when == 'after')
        with self.reopen().delivery() as turn, patch.object(q._LocalStage, 'submit', side_effect=self.fail):
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertIsNone(self.store.status(self.rel).pending)
            self.assertEqual(tuple(p.name for p in self.root.iterdir()), (op.key,))
