# SPDX-License-Identifier: Apache-2.0
"""Private Linux stages with bounded synthetic, never runnable payloads."""

from contextlib import closing
import errno
import fcntl
import os
import sqlite3
import stat
import struct
import sys
import unittest
from unittest.mock import patch

from release.inventory import preflight as gate
from release.inventory.test_preflight import digest, encoded
from release.recovery import native, state, test_state


def payload(machine):
    header = bytearray(64)
    header[:7] = b'\x7fELF\x02\x01\x01'
    struct.pack_into('<HHI', header, 16, 3, machine, 1)
    return bytes(header) + b'not executable: no program table'


@unittest.skipUnless(sys.platform == 'linux', 'Linux filesystem primitives required')
class NativeTests(unittest.TestCase):
    reopen = test_state.Decisions.reopen
    candidate = test_state.Decisions.candidate
    admit = test_state.Decisions.admit
    record = staticmethod(test_state.Decisions.record)
    child = test_state.Decisions.child
    targets = tuple(native.TARGETS)

    def setUp(self):
        test_state.Decisions.setUp(self)
        self.source = self.path / 'source'
        self.root = self.path / 'slots'
        self.source.mkdir(mode=0o700)
        self.root.mkdir(mode=0o700)
        self.adapter = native.NativeSlots(self.root, reserve_bytes=4096, reserve_inodes=2)
        self.release = self.candidate()
        self.rel = self.release[0].version
        for target, machine in native.TARGETS.items():
            blob = payload(machine)
            self.release[2]['targets'][target]['artifacts']['binary'] = digest(blob)
            self.input(target).write_bytes(blob)
        self.repin()
        self.release = (*self.release[:-1], tuple(sorted(self.release[-1], key=lambda t: t.name not in self.targets)))

    def input(self, target):
        return self.source / f'artifacts.{target}.binary'

    def repin(self):
        self.release[3]['manifest_sha256'] = digest(encoded(self.release[2]))

    def begin(self, turn):
        self.admit(turn, self.release)
        return turn.next_operation(self.rel)

    def test_exact_retry_both_targets_no_early_checkpoint(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            keys = []
            for target in self.targets:
                self.assertEqual(op.target.name, target)
                with self.assertRaisesRegex(state.Refused, 'verified Linux native'):
                    turn.reconcile(op, self.fail)
                self.assertIs(turn.dispatch_native_stage(op, self.source, self.adapter), state.StageDispatch.SUBMITTED)
                self.assertEqual(self.store.status(self.rel).pending, op)
                slot = self.root / op.key
                keys.append(op.key)
                actual = slot.stat()
                self.assertEqual((stat.S_IMODE(actual.st_mode), actual.st_uid, actual.st_nlink), (0o400, os.geteuid(), 1))
                self.assertEqual(slot.read_bytes(), self.input(target).read_bytes())
                with patch.object(native._LocalSlots, 'submit', side_effect=self.fail):
                    self.assertIs(turn.dispatch_native_stage(op, self.source, self.adapter), state.StageDispatch.NO_DISPATCH)
                self.assertEqual(slot.stat().st_ino, actual.st_ino)
                op = turn.next_operation(self.rel)
            self.assertEqual({p.name for p in self.root.iterdir()}, set(keys))
            self.assertNotIn(op.target.name, self.targets)
        self.assertIsNone(self.store.current('stable'))

    def test_no_clobber_race_and_foreign_file_retained(self):
        old = b'foreign bytes'
        real_link = os.link
        with self.store.delivery() as turn:
            op = self.begin(turn)
            slot = self.root / op.key

            def conflict(*args, **kwargs):
                slot.write_bytes(old)
                slot.chmod(0o400)
                real_link(*args, **kwargs)

            with patch.object(native.os, 'link', side_effect=conflict):
                with self.assertRaises(FileExistsError):
                    turn.dispatch_native_stage(op, self.source, self.adapter)
            inode = slot.stat().st_ino
            self.assertIs(turn.dispatch_native_stage(op, self.source, self.adapter), state.StageDispatch.NO_DISPATCH)
            self.assertTrue(self.store.status(self.rel).conflict)
            self.assertEqual((slot.stat().st_ino, slot.read_bytes()), (inode, old))
            self.assertEqual(list(self.root.iterdir()), [slot])

    def test_capacity_and_wrong_digest_leave_prior_slot_untouched(self):
        old = self.root / 'previous'
        old.write_bytes(b'prior bytes')
        scarce = native.NativeSlots(self.root, reserve_bytes=1 << 100, reserve_inodes=2)
        with self.store.delivery() as turn:
            op = self.begin(turn)
            with self.assertRaisesRegex(gate.Invalid, 'capacity'):
                turn.dispatch_native_stage(op, self.source, scarce)
            self.input(op.target.name).write_bytes(payload(native.TARGETS[op.target.name]) + b'tampered')
            with self.assertRaisesRegex(gate.Invalid, 'digest'):
                turn.dispatch_native_stage(op, self.source, self.adapter)
            self.assertEqual(list(self.root.iterdir()), [old])
            self.assertEqual(old.read_bytes(), b'prior bytes')

    def test_even_admitted_wrong_arch_and_unsafe_inputs_refuse(self):
        target = self.targets[0]
        initial = self.input(target)
        blob = payload(183)
        self.release[2]['targets'][target]['artifacts']['binary'] = digest(blob)
        self.repin()
        initial.write_bytes(blob)
        with self.store.delivery() as turn:
            op = self.begin(turn)
            with self.assertRaisesRegex(gate.Invalid, 'header'):
                turn.dispatch_native_stage(op, self.source, self.adapter)
            moved = self.source / 'foreign'
            initial.rename(moved)
            for create in (lambda: initial.symlink_to(moved), lambda: os.link(moved, initial), lambda: os.mkfifo(initial)):
                create()
                with self.assertRaisesRegex(gate.Invalid, 'unsafe'):
                    turn.dispatch_native_stage(op, self.source, self.adapter)
                initial.unlink()
            self.assertEqual(list(self.root.iterdir()), [])

    def test_contention_and_root_replacement_refuse(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
            fd = os.open(self.root, os.O_DIRECTORY | os.O_RDONLY)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX)
                with self.assertRaises(BlockingIOError):
                    turn.dispatch_native_stage(op, self.source, self.adapter)
            finally:
                os.close(fd)
            turn.dispatch_native_stage(op, self.source, self.adapter)
        old = self.path / 'prior-slots'
        self.root.rename(old)
        self.root.mkdir(mode=0o700)
        with self.reopen().delivery() as turn:
            with self.assertRaisesRegex(state.Refused, 'sink root changed'):
                turn.dispatch_native_stage(op, self.source, self.adapter)
        self.assertTrue((old / op.key).is_file())
        self.assertEqual(list(self.root.iterdir()), [])

    def interrupted(self, phase):
        child = '''
import os, sys
from pathlib import Path
from release import versions
from release.android import AndroidLedger
from release.recovery import native, state
root, pin, version, phase = sys.argv[1:]
path = Path(root)
store = state.Store(path, repository_id=1, authority_id=pin, android=AndroidLedger(path / 'android.sqlite3'))
real = os.link
def interrupted(*args, **kwargs):
    if phase == 'after':
        real(*args, **kwargs)
    os._exit(91)
native.os.link = interrupted
with store.delivery() as turn:
    op = turn.next_operation(versions.Version.parse(version))
    turn.dispatch_native_stage(op, path / 'source', native.NativeSlots(path / 'slots', reserve_bytes=4096, reserve_inodes=2))
'''
        run = self.child(child, str(self.rel), phase)
        self.assertEqual(run.returncode, 91, run.stderr.decode())

    def checkpoint(self, op):
        with closing(sqlite3.connect(self.path / 'decision.sqlite3')) as db:
            target, = db.execute('SELECT state FROM targets WHERE name = ?', (op.target.name,)).fetchone()
            events = tuple(row[0] for row in db.execute('SELECT event FROM audit WHERE target = ? ORDER BY rowid',
                                                       (op.target.name,)))
        return target, events

    def test_process_death_before_and_after_link(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
        slot = self.root / op.key
        for phase, present in [('before', False), ('after', True)]:
            self.interrupted(phase)
            self.assertEqual(list(self.root.iterdir()), [slot] if present else [])
            self.assertEqual(self.store.status(self.rel).pending, op)
        with self.reopen().delivery() as turn, patch.object(native._LocalSlots, 'submit', side_effect=self.fail):
            self.assertIs(turn.dispatch_native_stage(op, self.source, self.adapter), state.StageDispatch.NO_DISPATCH)
        self.assertEqual(slot.read_bytes(), self.input(op.target.name).read_bytes())

    def test_late_sync_failure_never_checkpoints_until_verified_retry(self):
        prior = self.root / 'prior'
        prior.write_bytes(b'previous private slot')
        original = prior.stat().st_ino
        real_sync = os.fsync
        with self.store.delivery() as turn:
            op = self.begin(turn)
            slot = self.root / op.key

            def fail_after_link(fd):
                if slot.exists() and os.path.samestat(os.fstat(fd), slot.stat()):
                    raise OSError(errno.EIO, 'synthetic late file sync failure')
                return real_sync(fd)

            with patch.object(native.os, 'fsync', side_effect=fail_after_link):
                with self.assertRaisesRegex(OSError, 'late file sync'):
                    turn.dispatch_native_stage(op, self.source, self.adapter)
            inode = slot.stat().st_ino
            self.assertEqual(self.checkpoint(op)[0], 'new')
            self.assertNotIn('match', self.checkpoint(op)[1])
            self.assertEqual(self.store.status(self.rel).pending, op)

        # A restart retries the same committed inode. A second late failure
        # still cannot checkpoint, even though the exact bytes are present.
        def fail_root_sync(fd):
            if os.path.samestat(os.fstat(fd), self.root.stat()):
                raise OSError(errno.EIO, 'synthetic late root sync failure')
            return real_sync(fd)

        with self.reopen().delivery() as turn, patch.object(native._LocalSlots, 'submit', side_effect=self.fail):
            with patch.object(native.os, 'fsync', side_effect=fail_root_sync):
                with self.assertRaisesRegex(OSError, 'late root sync'):
                    turn.dispatch_native_stage(op, self.source, self.adapter)
            self.assertEqual(self.checkpoint(op)[0], 'new')
            self.assertNotIn('match', self.checkpoint(op)[1])
            self.assertEqual(self.store.status(self.rel).pending, op)
            self.assertIs(turn.dispatch_native_stage(op, self.source, self.adapter), state.StageDispatch.NO_DISPATCH)
            self.assertEqual(self.checkpoint(op)[0], 'staged')
            self.assertIn('match', self.checkpoint(op)[1])
            self.assertIsNone(self.store.status(self.rel).pending)
        self.assertEqual((slot.stat().st_ino, slot.read_bytes()), (inode, self.input(op.target.name).read_bytes()))
        self.assertEqual((prior.stat().st_ino, prior.read_bytes()), (original, b'previous private slot'))
        self.assertIsNone(self.store.current('stable'))

    def test_stopped_forward_retains_exact_killed_stage_without_checkpoint(self):
        prior = self.root / 'prior'
        prior.write_bytes(b'previous private slot')
        with self.store.delivery() as turn:
            op = self.begin(turn)
        self.interrupted('after')
        slot = self.root / op.key
        inode = slot.stat().st_ino
        with self.reopen().delivery() as turn:
            turn.fail(self.rel, digest(b'failed release'), unsafe_to_restore=True)
            with self.assertRaisesRegex(state.Refused, 'quiescence'):
                turn.resume_forward(self.rel, digest(b'compatibility'))
        source = self.input(op.target.name)
        blob = source.read_bytes()
        source.unlink()
        with self.reopen().delivery() as turn, patch.object(native._LocalSlots, 'submit', side_effect=self.fail):
            self.assertEqual(turn.recovery_head().pending, op)
            self.assertIs(turn.dispatch_native_stage(op, None, self.adapter), state.StageDispatch.NO_DISPATCH)
            self.assertEqual(self.checkpoint(op)[0], 'new')
            self.assertIn('linux-native-retained', self.checkpoint(op)[1])
            self.assertIsNone(self.store.status(self.rel).pending)
            self.assertIsNone(turn.next_operation(self.rel))
            turn.resume_forward(self.rel, digest(b'compatibility'))
            self.assertEqual(turn.next_operation(self.rel), op)
            with self.assertRaises(FileNotFoundError):
                turn.dispatch_native_stage(op, self.source, self.adapter)
            self.assertEqual(self.checkpoint(op)[0], 'new')
            source.write_bytes(blob)
            self.assertIs(turn.dispatch_native_stage(op, self.source, self.adapter), state.StageDispatch.NO_DISPATCH)
            self.assertEqual(self.checkpoint(op)[0], 'staged')
        self.assertEqual((slot.stat().st_ino, slot.read_bytes()), (inode, blob))
        self.assertEqual(prior.read_bytes(), b'previous private slot')
        self.assertIsNone(self.store.current('stable'))

    def test_stopped_rollback_quiescent_after_prelink_death(self):
        prior = self.root / 'prior'
        prior.write_bytes(b'previous private slot')
        with self.store.delivery() as turn:
            op = self.begin(turn)
        self.interrupted('before')
        with self.reopen().delivery() as turn, patch.object(native._LocalSlots, 'submit', side_effect=self.fail):
            turn.fail(self.rel, digest(b'failed release'))
            with self.assertRaisesRegex(state.Refused, 'rollback is incomplete'):
                turn.finish_rollback(self.rel)
            self.assertIs(turn.dispatch_native_stage(op, None, self.adapter), state.StageDispatch.NO_DISPATCH)
            self.assertEqual(self.checkpoint(op)[0], 'new')
            self.assertIn('quiescent', self.checkpoint(op)[1])
            self.assertNotIn('match', self.checkpoint(op)[1])
            self.assertIsNone(self.store.status(self.rel).pending)
            turn.finish_rollback(self.rel)
        self.assertEqual(self.store.status(self.rel).decision, 'restored')
        self.assertEqual(list(self.root.iterdir()), [prior])
        self.assertEqual(prior.read_bytes(), b'previous private slot')
        self.assertIsNone(self.store.current('stable'))

    def test_stopped_rollback_retains_linked_slot_only_after_durable_inspection(self):
        with self.store.delivery() as turn:
            op = self.begin(turn)
        self.interrupted('after')
        slot = self.root / op.key
        inode = slot.stat().st_ino
        blob = self.input(op.target.name).read_bytes()
        self.input(op.target.name).unlink()
        real_sync = os.fsync

        def fail_root_sync(fd):
            if os.path.samestat(os.fstat(fd), self.root.stat()):
                raise OSError(errno.EIO, 'synthetic stopped root sync failure')
            return real_sync(fd)

        with self.reopen().delivery() as turn, patch.object(native._LocalSlots, 'submit', side_effect=self.fail):
            turn.fail(self.rel, digest(b'failed release'))
            with patch.object(native.os, 'fsync', side_effect=fail_root_sync):
                with self.assertRaisesRegex(OSError, 'stopped root sync'):
                    turn.dispatch_native_stage(op, None, self.adapter)
            self.assertEqual(self.checkpoint(op)[0], 'new')
            self.assertNotIn('linux-native-retained', self.checkpoint(op)[1])
            self.assertEqual(self.store.status(self.rel).pending, op)
            with self.assertRaisesRegex(state.Refused, 'rollback is incomplete'):
                turn.finish_rollback(self.rel)
            self.assertIs(turn.dispatch_native_stage(op, None, self.adapter), state.StageDispatch.NO_DISPATCH)
            self.assertEqual(self.checkpoint(op)[0], 'new')
            self.assertIn('linux-native-retained', self.checkpoint(op)[1])
            self.assertIsNone(self.store.status(self.rel).pending)
            turn.finish_rollback(self.rel)
        self.assertEqual(self.store.status(self.rel).decision, 'restored')
        self.assertEqual((slot.stat().st_ino, slot.read_bytes()), (inode, blob))
        self.assertIsNone(self.store.current('stable'))
