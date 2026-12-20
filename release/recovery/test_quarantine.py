# SPDX-License-Identifier: Apache-2.0
"""Real local adapter and process-death tests, with synthetic bytes only."""

from dataclasses import replace
import errno
import fcntl
import os
from pathlib import Path
import sqlite3
from contextlib import closing
import stat
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from release.inventory import preflight as gate
from release.inventory.test_preflight import HEX, digest, encoded
from release.recovery import quarantine as q, sealed, state, test_state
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

    def require_linux(self):
        if sys.platform != 'linux':
            self.skipTest('new receiver slots require Linux')

    def test_one_dispatch_no_early_checkpoint_exact_match_and_private_receipt(self):
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            with self.assertRaisesRegex(state.Refused, 'verified receiver stage'):
                turn.reconcile(op, self.fail)
            self.assertIs(self.submit(turn, op), q.StageDispatch.SUBMITTED)
            self.assertEqual(self.store.status(self.rel).pending, op)
            entry = self.root / op.key
            receipt = q._StageRequest(op, digest(CODE), digest(PLAN)).receipt()
            self.assertEqual(stat.S_IMODE(entry.stat().st_mode), 0o400)
            self.assertEqual(entry.read_bytes(), q._MAGIC + receipt + CODE)
            self.assertNotIn(PLAN, entry.read_bytes())
        with self.assertRaisesRegex(state.Refused, 'live'):
            self.submit(turn, op)
        # Reconciliation must read original inputs and retained bytes, and
        # must not call submit or rely on its prior return value.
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

    def test_restart_refuses_changed_or_missing_original_inputs_then_recovers_exact_bytes(self):
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            self.assertIs(self.submit(turn, op), q.StageDispatch.SUBMITTED)
        entry = self.root / op.key
        original = (entry.read_bytes(), entry.stat().st_ino)
        for name, blob in ((q._PLAN, PLAN), (q._CODE, CODE)):
            path = self.source / name
            for remove in (False, True):
                with self.subTest(name=name, remove=remove):
                    if remove:
                        path.unlink()
                    else:
                        path.write_bytes(b'changed after submit')
                    with self.reopen().delivery() as turn, patch.object(q._LocalStage, 'submit', side_effect=self.fail):
                        with self.assertRaises(FileNotFoundError if remove else gate.Invalid):
                            self.submit(turn, op)
                        self.assertEqual(turn.next_operation(self.rel), op)
                        self.assertIsNone(self.store.current('stable'))
                    path.write_bytes(blob)
        with self.reopen().delivery() as turn, patch.object(q._LocalStage, 'submit', side_effect=self.fail):
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertNotEqual(turn.next_operation(self.rel).target.name, q.TARGET)
        self.assertEqual((entry.read_bytes(), entry.stat().st_ino), original)
        self.assertNotIn(PLAN, entry.read_bytes())

    def test_restart_refuses_same_bytes_under_replacement_source_root(self):
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            self.submit(turn, op)
        prior = self.path / 'original-source'
        self.source.rename(prior)
        self.source.mkdir(mode=0o700)
        (self.source / q._CODE).write_bytes(CODE)
        (self.source / q._PLAN).write_bytes(PLAN)
        with self.reopen().delivery() as turn, patch.object(q._LocalStage, 'submit', side_effect=self.fail):
            with self.assertRaisesRegex(state.Refused, 'source root changed'):
                self.submit(turn, op)
            self.assertEqual(turn.next_operation(self.rel), op)
            # An alternate path to the original descriptor identity is allowed.
            self.assertIs(turn.dispatch_receiver_stage(op, prior, self.adapter), q.StageDispatch.NO_DISPATCH)

    def test_restart_requires_exact_receipt_even_with_exact_source(self):
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            self.submit(turn, op)
        receipt = self.root / op.key
        exact = receipt.read_bytes()
        receipt.chmod(0o600)
        receipt.write_bytes(exact.replace(b'"schema":1', b'"schema":2'))
        receipt.chmod(0o400)
        with self.reopen().delivery() as turn, patch.object(q._LocalStage, 'submit', side_effect=self.fail):
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertTrue(self.store.status(self.rel).conflict)
            self.assertEqual(turn.next_operation(self.rel), op)
        self.assertNotEqual(receipt.read_bytes(), exact)

    def test_pre_admission_activation_other_target_and_foreign_binding_refused(self):
        # Construct an operation from a separately admitted fixture, then use
        # it against an initialized but empty Store, not the admitted fixture.
        with self.store.delivery() as turn:
            op = self.begin(turn)
            for wrong in (replace(op, phase='activate'), replace(op, phase='restore'),
                          replace(op, target=replace(op.target, name='cloud-infrastructure')),
                          replace(op, binding=replace(op.binding, channel='preview')),
                          replace(op, binding=replace(op.binding, version=str(Version(2026, 12, 17, 1, 1))))):
                with self.assertRaises(state.Refused):
                    self.submit(turn, wrong)
            self.assertFalse(tuple(self.root.iterdir()))
        from release.android import AndroidLedger
        with TemporaryDirectory(dir=self.path) as directory:
            path = Path(directory)
            android = AndroidLedger(path/'android.sqlite3')
            android.initialize()
            empty = state.Store(path, repository_id=1, authority_id=HEX, android=android)
            empty.initialize()
            with empty.delivery() as turn, self.assertRaisesRegex(state.Refused, 'not been admitted'):
                self.submit(turn, op)
            self.assertFalse(tuple(self.root.iterdir()))

    def test_abort_from_bad_source_never_commits_and_can_retry_original_bytes(self):
        self.require_linux()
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
        self.require_linux()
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
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            self.submit(turn, op)
            receipt = self.root / op.key
            receipt.chmod(0o600)  # permission drift alone is a conflict
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertTrue(self.store.status(self.rel).conflict)
            self.assertEqual(self.store.status(self.rel).pending, op)
            self.assertEqual(stat.S_IMODE(receipt.stat().st_mode), 0o600)

    def test_corrupt_or_foreign_committed_entry_is_not_rewritten(self):
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            self.submit(turn, op)
            payload = self.root / op.key
            payload.chmod(0o600)
            wrong = payload.read_bytes()[:-len(CODE)] + b'wrong'
            payload.write_bytes(wrong)
            payload.chmod(0o400)
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertTrue(self.store.status(self.rel).conflict)
            self.assertEqual(payload.read_bytes(), wrong)

    def test_refuses_root_replacement_after_dispatch(self):
        self.require_linux()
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

    def test_stopped_committed_effect_accounting_without_source_does_not_enable_forward(self):
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            self.submit(turn, op)
            turn.fail(self.rel, HEX, unsafe_to_restore=True)
        (self.source / q._PLAN).unlink()
        (self.source / q._CODE).unlink()
        self.source.rmdir()
        with self.reopen().delivery() as turn, patch.object(q._LocalStage, 'submit', side_effect=self.fail):
            self.assertIs(turn.dispatch_receiver_stage(op, None, self.adapter), q.StageDispatch.NO_DISPATCH)
            self.assertIsNone(self.store.status(self.rel).pending)
            self.assertIsNone(turn.next_operation(self.rel))
            with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db:
                self.assertEqual(db.execute("SELECT event FROM audit WHERE event='receiver-retained'").fetchone(),
                                 ('receiver-retained',))
            turn.resume_forward(self.rel, HEX)
            self.assertEqual(turn.next_operation(self.rel), op)
            with self.assertRaises(FileNotFoundError):
                self.submit(turn, op)
            self.assertEqual(self.store.status(self.rel).pending, op)

    def test_quarantine_contention_refuses_without_dispatch(self):
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            fd = os.open(self.root, os.O_RDONLY | os.O_DIRECTORY)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                with self.assertRaises(BlockingIOError):
                    self.submit(turn, op)
                self.assertFalse(tuple(self.root.iterdir()))
                self.assertEqual(self.store.status(self.rel).pending, op)
            finally:
                os.close(fd)
            self.assertIs(self.submit(turn, op), q.StageDispatch.SUBMITTED)

    def test_source_links_and_caps_refused_and_restart_plan_mutation(self):
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            plan = self.source / q._PLAN
            outside = self.path / 'untrusted-plan'
            plan.rename(outside)
            plan.symlink_to(outside)
            with self.assertRaisesRegex(gate.Invalid, 'unsafe stage file'):
                self.submit(turn, op)
            plan.unlink()
            os.link(outside, plan)
            with self.assertRaisesRegex(gate.Invalid, 'unsafe stage file'):
                self.submit(turn, op)
            outside.unlink()
            with patch.object(q, '_MAX_PLAN', len(PLAN)-1), self.assertRaisesRegex(gate.Invalid, 'byte limit'):
                self.submit(turn, op)
            with patch.object(q, '_MAX_CODE', len(CODE)-1), self.assertRaisesRegex(gate.Invalid, 'byte limit'):
                self.submit(turn, op)
            self.assertFalse((self.root / op.key).exists())
            self.assertIs(self.submit(turn, op), q.StageDispatch.SUBMITTED)
        with self.reopen().delivery() as turn:
            original = q.staged.Stage.payload

            def change(stage, name, expected, limit, buffer, *, write=None):
                original(stage, name, expected, limit, buffer, write=write)
                if name == q._PLAN:
                    plan.unlink()

            with patch.object(q.staged.Stage, 'payload', change), self.assertRaisesRegex(gate.Invalid, 'source stage changed'):
                self.submit(turn, op)
            self.assertEqual(turn.next_operation(self.rel), op)
            plan.write_bytes(PLAN)
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)

    def test_legacy_committed_read_only_and_ambiguous_work_refused(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            entry = self.root / op.key
            entry.mkdir(mode=0o700)
            code, receipt = entry / q._CODE, entry / q._RECEIPT
            code.write_bytes(CODE)
            receipt.write_bytes(q._StageRequest(op, digest(CODE), digest(PLAN)).receipt())
            for path in (code, receipt):
                path.chmod(0o400)
            entry.chmod(0o500)
            identities = [(path.stat().st_ino, path.read_bytes()) for path in (code, receipt)]
            work = self.root / ('.work-' + op.key)
            work.mkdir(mode=0o700)
            with patch.object(q, 'publish', side_effect=self.fail):
                self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
                self.assertTrue(self.store.status(self.rel).conflict)
                self.assertEqual(self.store.status(self.rel).pending, op)
                self.assertTrue(work.is_dir())
                # Simulate the old ambiguity clearing independently; the new
                # adapter itself never deletes or renames legacy work.
                work.rename(self.path / 'preserved-work')
                self.assertIs(turn.dispatch_receiver_stage(op, None, self.adapter), q.StageDispatch.NO_DISPATCH)
            self.assertIsNone(self.store.status(self.rel).pending)
            self.assertEqual([(path.stat().st_ino, path.read_bytes()) for path in (code, receipt)], identities)

    def test_unsupported_host_cannot_write_but_can_reconcile_legacy(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            entry = self.root / op.key
            with patch.object(sealed.sys, 'platform', 'darwin'):
                with self.assertRaisesRegex(gate.Invalid, 'require Linux'):
                    self.submit(turn, op)
                self.assertFalse(tuple(self.root.iterdir()))
                self.assertEqual(self.store.status(self.rel).pending, op)
                entry.mkdir(mode=0o700)
                code, receipt = entry / q._CODE, entry / q._RECEIPT
                code.write_bytes(CODE)
                receipt.write_bytes(q._StageRequest(op, digest(CODE), digest(PLAN)).receipt())
                for path in (code, receipt):
                    path.chmod(0o400)
                entry.chmod(0o500)
                self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
                self.assertIsNone(self.store.status(self.rel).pending)

    def test_legacy_work_with_foreign_lookalike_is_preserved_through_retry(self):
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            work = self.root / ('.work-' + op.key)
            work.mkdir(mode=0o700)
            sentinel = work / q._CODE
            sentinel.write_bytes(b'foreign bytes in expected legacy shape')
            sentinel.chmod(0o600)
            old = (sentinel.stat().st_ino, sentinel.read_bytes())
            self.assertIs(self.submit(turn, op), q.StageDispatch.SUBMITTED)
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertEqual((sentinel.stat().st_ino, sentinel.read_bytes()), old)
            self.assertEqual({p.name for p in self.root.iterdir()}, {op.key, work.name})

    def test_stopped_legacy_work_only_is_inert_and_not_removed(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            work = self.root / ('.work-' + op.key)
            work.mkdir(mode=0o700)
            (work / 'sentinel').write_bytes(b'unknown')
            turn.fail(self.rel, HEX)
            self.assertIs(turn.dispatch_receiver_stage(op, None, self.adapter), q.StageDispatch.NO_DISPATCH)
            turn.finish_rollback(self.rel)
            self.assertEqual((work / 'sentinel').read_bytes(), b'unknown')
            self.assertEqual(tuple(self.root.iterdir()), (work,))

    def test_link_never_clobbers_racing_foreign_slot(self):
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            entry = self.root / op.key
            link = os.link

            def compete(*args, **kwargs):
                entry.write_bytes(b'foreign bytes')
                return link(*args, **kwargs)

            with patch.object(os, 'link', side_effect=compete), self.assertRaises(FileExistsError):
                self.submit(turn, op)
            inode = entry.stat().st_ino
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertTrue(self.store.status(self.rel).conflict)
            self.assertEqual((entry.stat().st_ino, entry.read_bytes()), (inode, b'foreign bytes'))
            self.assertEqual(tuple(self.root.iterdir()), (entry,))

    def test_capacity_and_enospc_leave_no_named_work(self):
        self.require_linux()
        with self.store.delivery() as turn:
            op = self.begin(turn)
            with patch.object(q, '_RESERVE_BYTES', 1 << 80), self.assertRaisesRegex(gate.Invalid, 'capacity'):
                self.submit(turn, op)
            with patch.object(q, '_RESERVE_INODES', 1 << 80), self.assertRaisesRegex(gate.Invalid, 'capacity'):
                self.submit(turn, op)
            with patch.object(os, 'posix_fallocate', side_effect=OSError(errno.ENOSPC, 'synthetic allocation')):
                with self.assertRaisesRegex(OSError, 'synthetic allocation'):
                    self.submit(turn, op)
            self.assertFalse(tuple(self.root.iterdir()))
            self.assertEqual(self.store.status(self.rel).pending, op)
            self.assertIs(self.submit(turn, op), q.StageDispatch.SUBMITTED)

    def test_late_sync_failure_keeps_intent_and_same_slot_until_reverified(self):
        self.require_linux()
        sync = os.fsync

        def fail_root_sync(fd):
            if os.path.samestat(os.fstat(fd), self.root.stat()):
                raise OSError(errno.EIO, 'synthetic late root sync')
            return sync(fd)

        with self.store.delivery() as turn:
            op = self.begin(turn)
            with patch.object(os, 'fsync', side_effect=fail_root_sync):
                with self.assertRaisesRegex(OSError, 'late root sync'):
                    self.submit(turn, op)
            entry = self.root / op.key
            original = (entry.stat().st_ino, entry.read_bytes())
        with self.reopen().delivery() as turn, patch.object(q._LocalStage, 'submit', side_effect=self.fail):
            with patch.object(os, 'fsync', side_effect=fail_root_sync):
                with self.assertRaisesRegex(OSError, 'late root sync'):
                    self.submit(turn, op)
            self.assertEqual(self.store.status(self.rel).pending, op)
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertIsNone(self.store.status(self.rel).pending)
            self.assertEqual((entry.stat().st_ino, entry.read_bytes()), original)

    def test_process_death_before_and_after_commit_marker(self):
        self.require_linux()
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
link = os.link
def interrupt(*args, **kwargs):
    if when == 'after':
        link(*args, **kwargs)
    os._exit(86)
os.link = interrupt
with store.delivery() as turn:
    turn.dispatch_receiver_stage(turn.next_operation(Version.parse(calver)), root/'source',
                                 q.ReceiverQuarantine(root/'quarantine'))
'''
        for when in ('before', 'after'):
            attempt = self.child(child, str(self.rel), when)
            self.assertEqual(attempt.returncode, 86, attempt.stderr)
            self.assertEqual(self.reopen().status(self.rel).pending, op)
            self.assertEqual((self.root / op.key).is_file(), when == 'after')
            self.assertEqual(len(tuple(self.root.iterdir())), int(when == 'after'))
        with self.reopen().delivery() as turn, patch.object(q._LocalStage, 'submit', side_effect=self.fail):
            self.assertIs(self.submit(turn, op), q.StageDispatch.NO_DISPATCH)
            self.assertIsNone(self.store.status(self.rel).pending)
            self.assertEqual(tuple(p.name for p in self.root.iterdir()), (op.key,))
