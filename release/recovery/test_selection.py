# SPDX-License-Identifier: Apache-2.0
"""Private selection records only; stage small non-executable synthetic binaries."""
from contextlib import closing
from dataclasses import asdict, replace
import errno
import json
import os
import sqlite3
import stat
import sys
import threading
import time
import unittest
from unittest.mock import patch

from release.inventory import preflight as gate
from release.inventory.test_preflight import digest, encoded
from release.recovery import eligibility, native, selection, state, test_state
from release.recovery.test_native import payload


@unittest.skipUnless(sys.platform == 'linux', 'native Linux staging primitives required')
class SelectionFixture(unittest.TestCase):
    channel = 'stable'
    finish = test_state.Decisions.finish
    reopen = test_state.Decisions.reopen
    candidate = test_state.Decisions.candidate
    admit = test_state.Decisions.admit
    record = staticmethod(test_state.Decisions.record)
    observe = staticmethod(test_state.Decisions.observe)
    child = test_state.Decisions.child
    target = 'engine-linux-amd64'

    def setUp(self):
        test_state.Decisions.setUp(self)
        self.source = self.path / 'source'
        self.source.mkdir(mode=0o700)
        self.root = self.path / 'slots'
        self.root.mkdir(mode=0o700)
        self.directory = self.root / selection._DIR
        self.directory.mkdir(mode=0o700)
        self.slots = native.NativeSlots(self.root, reserve_bytes=4096, reserve_inodes=2)
        self.store_selection = selection._Selection(self.slots)
        self.first = self.release(1)
        self.second = self.release(2)
        self.old = str(self.first[0].version)
        self.new = str(self.second[0].version)

    def release(self, n, channel=None):
        candidate = self.candidate(channel=channel or self.channel, n=n, code=n)
        candidate[2]['targets'][self.target]['artifacts']['binary'] = digest(self.blob(n))
        candidate[3]['manifest_sha256'] = digest(encoded(candidate[2]))
        ordered = tuple(sorted(candidate[-1], key=lambda t: t.name != self.target))
        return (*candidate[:-1], ordered)

    @staticmethod
    def blob(n):
        return payload(62) + bytes([n])

    def stage(self, turn, candidate):
        version = candidate[0].version
        self.admit(turn, candidate)
        op = turn.next_operation(version)
        self.assertEqual((op.target.name, op.phase), (self.target, 'stage'))
        (self.source / f'artifacts.{self.target}.binary').write_bytes(self.blob(candidate[0].version.candidate))
        self.assertIs(turn.dispatch_native_stage(op, self.source, self.slots), state.StageDispatch.SUBMITTED)
        self.assertIs(turn.dispatch_native_stage(op, self.source, self.slots), state.StageDispatch.NO_DISPATCH)
        self.assertTrue((self.root / op.key).is_file())
        return op.key

    def proof(self, turn, *, generation, before, after, direction):
        with self.slots._open() as local, turn._store._transaction('ro') as db:
            return selection._Proof(local.identity(), self.target, self.channel, generation, state._generation(db),
                                    selection._lease_pin(turn), before, after, direction, digest(b'synthetic quiescence fixture'),
                                    digest(b'synthetic compatibility fixture'), int(time.time()) + 60)

    def provision(self, turn):
        old_key = self.stage(turn, self.first)
        # The remaining remote targets are synthetic coordinator observations,
        # not delivery. The selected native stage above followed the real path.
        while op := turn.next_operation(self.first[0].version):
            self.observe(turn, op, state.Result.MATCH)
        turn.complete(self.first[0].version, lambda _: encoded(self.first[3]), self.record)
        proof = self.proof(turn, generation=0, before='', after=self.old, direction='initial')
        self.store_selection.initialize(turn, self.old, self.target, self.channel, proof)
        return old_key

    def prepare(self, turn):
        old_key = self.provision(turn)
        new_key = self.stage(turn, self.second)
        while op := turn.next_operation(self.second[0].version):
            if op.phase == 'activate':
                self.assertEqual(op.target.name, self.target)
                break
            self.observe(turn, op, state.Result.MATCH)
        proof = self.proof(turn, generation=0, before=self.old, after=self.new, direction='select')
        return old_key, new_key, proof

    def _denied_before_authorize(self, turn, reason):
        unexpected = lambda *_: self.fail('outside current coordinator intent')
        with self.assertRaisesRegex(gate.Invalid, reason):
            eligibility._with_eligible(self.store_selection, turn, authorize=unexpected, consume=unexpected)


class SelectionTests(SelectionFixture):
    def test_select_and_rollback_preserve_both_slots_without_checkpoint(self):
        with self.store.delivery() as turn:
            old_key, new_key, proof = self.prepare(turn)
            before = self.store.status(self.second[0].version)
            result = self.store_selection.change(turn, proof)
            self.assertEqual((result.generation, result.current, result.previous), (1, self.new, self.old))
            self.assertEqual(self.store.status(self.second[0].version), before)
        with self.reopen().delivery() as turn:
            self.assertEqual(self.store_selection.inspect(turn), result)
            with self.assertRaises(gate.Invalid):
                self.store_selection.change(turn, proof)
            rollback = self.proof(turn, generation=1, before=self.new, after=self.old, direction='rollback')
            with self.assertRaisesRegex(gate.Invalid, 'rollback'):
                self.store_selection.change(turn, rollback)
            turn.fail(self.second[0].version, digest(b'synthetic failure'))
            rollback = self.proof(turn, generation=1, before=self.new, after=self.old, direction='rollback')
            result = self.store_selection.change(turn, rollback)
            self.assertEqual((result.generation, result.current, result.previous), (2, self.old, self.new))
            self.assertEqual(self.store_selection.inspect(turn), result)
            self.assertIsNotNone(self.store.status(self.second[0].version).pending)
            self.assertEqual(self.store.current('stable').version, self.old)
        self.assertEqual((self.root / old_key).read_bytes(), self.blob(1))
        self.assertEqual((self.root / new_key).read_bytes(), self.blob(2))
        self.assertEqual({p.name for p in self.root.iterdir()}, {old_key, new_key, selection._DIR})

    def test_expired_wrong_scope_and_tampered_slot_refused(self):
        with self.store.delivery() as turn:
            _, new_key, proof = self.prepare(turn)
            for bad in (replace(proof, expires=0), replace(proof, root='1'*64), replace(proof, compatibility='0'*64),
                        replace(proof, generation=1), replace(proof, coordinator_generation=proof.coordinator_generation - 1),
                        replace(proof, after=self.old), replace(proof, after='../foreign')):
                with self.assertRaises((gate.Invalid, ValueError, state.Refused)):
                    self.store_selection.change(turn, bad)
            slot = self.root / new_key
            slot.chmod(0o600)
            slot.write_bytes(b'foreign')
            slot.chmod(0o400)
            with self.assertRaises(gate.Invalid):
                self.store_selection.change(turn, proof)
            self.assertEqual(self.store_selection.inspect(turn).current, self.old)

    def test_late_commit_sync_error_reconciles_exact_new_row(self):
        with self.store.delivery() as turn:
            old_key, new_key, proof = self.prepare(turn)
            sync = os.fsync

            def interrupted(fd):
                if os.path.samestat(os.fstat(fd), self.directory.stat()):
                    raise OSError(errno.EIO, 'synthetic selection sync failure')
                return sync(fd)

            with patch.object(selection.os, 'fsync', side_effect=interrupted):
                with self.assertRaisesRegex(OSError, 'selection sync failure'):
                    self.store_selection.change(turn, proof)
        with self.reopen().delivery() as turn:
            result = self.store_selection.inspect(turn)
            self.assertEqual((result.current, result.previous, result.proof), (self.new, self.old, proof.pin()))
            with self.assertRaises(gate.Invalid):
                self.store_selection.change(turn, proof)
            self.assertEqual(self.store.current('stable').version, self.old)
        self.assertEqual((self.root / old_key).read_bytes(), self.blob(1))
        self.assertEqual((self.root / new_key).read_bytes(), self.blob(2))

    def test_missing_or_foreign_selection_storage_refuses(self):
        with self.store.delivery() as turn:
            with self.assertRaisesRegex(gate.Invalid, 'missing'):
                self.store_selection.inspect(turn)
            self.assertEqual(list(self.directory.iterdir()), [])
            foreign = self.path / 'foreign'
            foreign.write_bytes(b'never open as SQLite')
            db = self.directory / selection._DB
            db.symlink_to(foreign)
            with self.assertRaisesRegex(gate.Invalid, 'unsafe'):
                self.store_selection.inspect(turn)
            self.assertEqual(foreign.read_bytes(), b'never open as SQLite')
            self.assertTrue(db.is_symlink())

    def test_precommit_fault_leaves_baseline_and_exact_retry_writes_once(self):
        with self.store.delivery() as turn:
            _, _, proof = self.prepare(turn)
            baseline = self.store_selection.inspect(turn)
            original = self.store_selection._record

            def interrupted(db, local, delivery):
                result = original(db, local, delivery)
                if result.generation == 1:
                    raise OSError(errno.EIO, 'synthetic precommit failure')
                return result

            with patch.object(self.store_selection, '_record', side_effect=interrupted):
                with self.assertRaisesRegex(OSError, 'precommit failure'):
                    self.store_selection.change(turn, proof)
        with self.reopen().delivery() as turn:
            self.assertEqual(self.store_selection.inspect(turn), baseline)
            with self.assertRaisesRegex(gate.Invalid, 'stale'):
                self.store_selection.change(turn, proof)
            proof = self.proof(turn, generation=0, before=self.old, after=self.new, direction='select')
            self.assertEqual(self.store_selection.change(turn, proof).generation, 1)
            with self.assertRaisesRegex(gate.Invalid, 'CAS'):
                self.store_selection.change(turn, proof)

    def test_future_retry_intent_cannot_select_even_with_fresh_proof(self):
        with self.store.delivery() as turn:
            self.prepare(turn)
            op = turn.next_operation(self.second[0].version)
            self.observe(turn, op, state.Result.PENDING, retry_at=int(time.time()) + 3600)
            proof = self.proof(turn, generation=0, before=self.old, after=self.new, direction='select')
            with self.assertRaisesRegex(gate.Invalid, 'activation intent'):
                self.store_selection.change(turn, proof)
            self.assertEqual(self.store_selection.inspect(turn).current, self.old)

    def test_process_death_leaves_old_or_committed_exact_record(self):
        child = '''
import json, os, sys
from pathlib import Path
from release.android import AndroidLedger
from release.recovery import native, selection, state
root, pin, payload, phase = sys.argv[1:]
path = Path(root)
store = state.Store(path, repository_id=1, authority_id=pin, android=AndroidLedger(path / 'android.sqlite3'))
slots = native.NativeSlots(path / 'slots', reserve_bytes=4096, reserve_inodes=2)
adapter = selection._Selection(slots)
if phase == 'before':
    original = adapter._record
    def interrupted(db, local, turn):
        result = original(db, local, turn)
        if result.generation == 1:
            os._exit(91)
        return result
    adapter._record = interrupted
else:
    original = os.fsync
    def interrupted(fd):
        if os.path.samestat(os.fstat(fd), (path / 'slots' / selection._DIR).stat()):
            os._exit(91)
        return original(fd)
    selection.os.fsync = interrupted
with store.delivery() as turn:
    data = json.loads(payload)
    data.update(lease=selection._lease_pin(turn))
    proof = selection._Proof(**data)
    print(proof.pin(), flush=True)
    adapter.change(turn, proof)
'''
        with self.store.delivery() as turn:
            old_key, new_key, proof = self.prepare(turn)
            initial = self.store_selection.inspect(turn)
        for phase in ('before', 'after'):
            run = self.child(child, json.dumps(asdict(proof)), phase)
            self.assertEqual(run.returncode, 91, run.stderr.decode())
            with self.reopen().delivery() as turn:
                result = self.store_selection.inspect(turn)
                if phase == 'before':
                    self.assertEqual(result, initial)
                else:
                    self.assertEqual((result.current, result.previous, result.proof),
                                     (self.new, self.old, run.stdout.decode().strip()))
                self.assertEqual(self.store.current('stable').version, self.old)
        self.assertEqual((self.root / old_key).read_bytes(), self.blob(1))
        self.assertEqual((self.root / new_key).read_bytes(), self.blob(2))

    def test_exact_eligibility_survives_lease_loss_without_authority(self):
        delivered = []

        def consume(fd, scope):
            delivered.append((fd, scope))
            self.assertFalse(os.get_inheritable(fd))
            self.assertEqual(os.read(fd, 1024), self.blob(1))
            self.assertEqual(stat.S_IMODE(os.fstat(fd).st_mode), 0o500)

        with self.store.delivery() as turn:
            key = self.provision(turn)
            slot = self.root / key
            baseline = slot.stat()
            intent = self.root / ('.eligible-' + key)
            with self.assertRaisesRegex(gate.Invalid, 'authorized'):
                eligibility._with_eligible(self.store_selection, turn, authorize=lambda _: False, consume=consume)
            self.assertFalse(intent.exists())
            eligibility._with_eligible(self.store_selection, turn, authorize=lambda s: s.slot_key == key, consume=consume)
            self.assertEqual(eligibility._identity(slot.stat()), eligibility._identity(baseline))
            self.assertEqual(self.store_selection.inspect(turn).current, self.old)
            with self.assertRaisesRegex(gate.Invalid, 'permissions'):
                with self.slots._open() as local, self.store._transaction('ro') as coordinator:
                    selection._slot(coordinator, local, self.old, self.target, 'stable', verify=native._LocalSlots._verify)
        fd, old_scope = delivered[0]
        with self.assertRaises(OSError) as closed:
            os.fstat(fd)
        self.assertEqual(closed.exception.errno, errno.EBADF)
        with self.reopen().delivery() as turn:
            with self.assertRaisesRegex(gate.Invalid, 'authorized'):
                eligibility._with_eligible(self.store_selection, turn, authorize=lambda s: s == old_scope, consume=consume)
            eligibility._with_eligible(self.store_selection, turn, authorize=lambda s: s.lease != old_scope.lease,
                                       consume=consume)
        self.assertEqual(len(delivered), 2)

    def test_unrecorded_or_replaced_executable_refuses(self):
        with self.store.delivery() as turn:
            key = self.provision(turn)
            slot = self.root / key
            slot.chmod(0o500)
            with self.assertRaisesRegex(gate.Invalid, 'unrecorded'):
                self.store_selection.inspect(turn)
            slot.chmod(0o400)
            eligibility._with_eligible(self.store_selection, turn, authorize=lambda _: True, consume=lambda *_: None)
            # Keep the original inode allocated: replacement has identical bytes and mode.
            old = self.path / 'old-inode'
            slot.rename(old)
            slot.write_bytes(self.blob(1))
            slot.chmod(0o500)
            with self.assertRaisesRegex(gate.Invalid, 'intent mismatch'):
                self.store_selection.inspect(turn)

    def test_intent_sync_failure_and_interrupted_chmod_reconcile(self):
        with self.store.delivery() as turn:
            key = self.provision(turn)
            slot = self.root / key
            initial = slot.stat()
            intent = self.root / ('.eligible-' + key)
            original = os.fsync

            def fail_intent_directory(fd):
                if intent.exists() and os.path.samestat(os.fstat(fd), self.root.stat()):
                    raise OSError(errno.EIO, 'synthetic intent directory sync')
                return original(fd)

            denied = lambda *_: self.fail('handoff without confirmed eligibility')
            with patch.object(eligibility.os, 'fsync', side_effect=fail_intent_directory):
                with self.assertRaisesRegex(OSError, 'intent directory sync'):
                    eligibility._with_eligible(self.store_selection, turn, authorize=lambda _: True, consume=denied)
            self.assertTrue(intent.exists())
            self.assertEqual(stat.S_IMODE(slot.stat().st_mode), 0o400)

            def fail_eligible_inode(fd):
                s = os.fstat(fd)
                if os.path.samestat(s, initial) and stat.S_IMODE(s.st_mode) == 0o500:
                    raise OSError(errno.EIO, 'synthetic eligible inode sync')
                return original(fd)

            with patch.object(eligibility.os, 'fsync', side_effect=fail_eligible_inode):
                with self.assertRaisesRegex(OSError, 'eligible inode sync'):
                    eligibility._with_eligible(self.store_selection, turn, authorize=lambda _: True, consume=denied)
            self.assertEqual(stat.S_IMODE(slot.stat().st_mode), 0o500)
        with self.reopen().delivery() as turn:
            self.assertEqual(self.store_selection.inspect(turn).current, self.old)
            with self.assertRaisesRegex(gate.Invalid, 'authorized'):
                eligibility._with_eligible(self.store_selection, turn, authorize=lambda _: False, consume=denied)
            self.assertEqual(eligibility._with_eligible(self.store_selection, turn, authorize=lambda _: True,
                                                       consume=lambda fd, _: os.read(fd, 1024)), self.blob(1))

    def test_outdated_selected_eligibility_cannot_redispatch(self):
        with self.store.delivery() as turn:
            old, new, select = self.prepare(turn)
            self.store_selection.change(turn, select)
            seen = []
            eligibility._with_eligible(self.store_selection, turn, authorize=lambda s: s.phase == 'activate',
                                       consume=lambda _, scope: seen.append(scope))
            turn.fail(self.second[0].version, digest(b'synthetic failure'))
            restore = self.proof(turn, generation=1, before=self.new, after=self.old, direction='rollback')
            self.store_selection.change(turn, restore)
            self.assertEqual(self.store_selection.inspect(turn).previous_key, new)
            self.assertEqual(stat.S_IMODE((self.root / new).stat().st_mode), 0o500)
            self.assertEqual(stat.S_IMODE((self.root / old).stat().st_mode), 0o400)
            with self.assertRaisesRegex(gate.Invalid, 'undispatched intent'):
                eligibility._with_eligible(self.store_selection, turn, authorize=lambda _: True,
                                           consume=lambda *_: self.fail('rollback has no restore intent'))
            self.assertEqual(len(seen), 1)

    def test_future_retry_dispatched_and_forward_activate_refuse(self):
        with self.store.delivery() as turn:
            self.provision(turn)
            new_key = self.stage(turn, self.second)
            self._denied_before_authorize(turn, 'rollback baseline')  # Wrong running head for current slot.
            while (op := turn.next_operation(self.second[0].version)).phase != 'activate':
                self.observe(turn, op, state.Result.MATCH)
            proof = self.proof(turn, generation=0, before=self.old, after=self.new, direction='select')
            self.store_selection.change(turn, proof)
            deadline = int(time.time()) + 3600
            self.observe(turn, op, state.Result.PENDING, retry_at=deadline)
            self._denied_before_authorize(turn, 'undispatched intent')
            with patch.object(state.time, 'time', return_value=deadline):
                self.assertIsNotNone(self.observe(turn, op, state.Result.ABSENT))
            self._denied_before_authorize(turn, 'undispatched intent')
            turn.fail(self.second[0].version, digest(b'forward fixture'), unsafe_to_restore=True)
            self._denied_before_authorize(turn, 'rollback baseline')
            self.assertEqual(stat.S_IMODE((self.root / new_key).stat().st_mode), 0o400)

    def test_exact_due_restore_binds_failed_release_without_checkpoint(self):
        with self.store.delivery() as turn:
            old_key, new_key, proof = self.prepare(turn)
            self.store_selection.change(turn, proof)
            self.observe(turn, turn.next_operation(self.second[0].version), state.Result.MATCH)
            turn.fail(self.second[0].version, digest(b'synthetic failure'))
            proof = self.proof(turn, generation=1, before=self.new, after=self.old, direction='rollback')
            self.store_selection.change(turn, proof)
            op = turn.next_operation(self.second[0].version)
            self.assertEqual((op.phase, op.target.name), ('restore', self.target))
            deadline = int(time.time()) + 3600
            self.observe(turn, op, state.Result.PENDING, retry_at=deadline)
            self._denied_before_authorize(turn, 'undispatched intent')
            with patch.object(state.time, 'time', return_value=deadline):
                before = self.store.status(self.second[0].version)

                def consume(fd, scope):
                    self.assertEqual((scope.phase, scope.operation_key, scope.slot_key, scope.generation),
                                     ('restore', op.key, old_key, 2))
                    self.assertEqual(os.read(fd, 1024), self.blob(1))

                eligibility._with_eligible(self.store_selection, turn, authorize=lambda _: True, consume=consume)
                self.assertEqual(self.store.status(self.second[0].version), before)
                self.assertIsNotNone(self.observe(turn, op, state.Result.ABSENT))
            self._denied_before_authorize(turn, 'undispatched intent')
            self.assertEqual(stat.S_IMODE((self.root / new_key).stat().st_mode), 0o400)

    def _terminal_no_effect(self, turn):
        old, new, proof = self.prepare(turn)
        self.store_selection.change(turn, proof)
        version = self.second[0].version
        activation = turn.next_operation(version)
        turn.fail(version, digest(b'synthetic failure before health'))
        self.observe(turn, activation, state.Result.QUIESCENT)
        self.assertIsNone(turn.next_operation(version))
        turn.finish_rollback(version)
        return old, new, activation

    def _repair_proof(self, turn, activation):
        proof = self.proof(turn, generation=1, before=self.new, after=self.old, direction='repair')
        return selection._RepairProof(proof, activation.key, test_state.HEX)

    def test_terminal_no_effect_repair_reconstructs_fresh_lease_without_checkpoint(self):
        with self.store.delivery() as turn:
            old, new, activation = self._terminal_no_effect(turn)
            stale = self._repair_proof(turn, activation)
            before = self.store.status(self.second[0].version)
            self.assertEqual(before.decision, 'restored')
            self.assertEqual(self.store_selection.inspect(turn).current, self.new)
            self._denied_before_authorize(turn, 'current delivery phase')
            with self.assertRaisesRegex(gate.Invalid, 'rollback'):
                self.store_selection.change(turn, replace(stale.selection, direction='rollback'))
        snapshots = [(self.root / key).stat() for key in (old, new)]
        with self.reopen().delivery() as turn:
            with self.assertRaisesRegex(gate.Invalid, 'stale'):
                self.store_selection.repair_no_effect(turn, stale)
            fresh = self._repair_proof(turn, activation)
            for bad in (replace(fresh, no_effect='1'*64), replace(fresh, activation_key='1'*64),
                        replace(fresh, selection=replace(fresh.selection, after=self.new)),
                        replace(fresh, selection=replace(fresh.selection, expires=0))):
                with self.assertRaises(gate.Invalid):
                    self.store_selection.repair_no_effect(turn, bad)
            repaired = self.store_selection.repair_no_effect(turn, fresh)
            self.assertEqual((repaired.current_key, repaired.previous_key, repaired.decision, repaired.generation,
                              repaired.proof), (old, new, 'repair', 2, fresh.pin()))
            self.assertEqual(self.store_selection.inspect(turn), repaired)
            with self.assertRaisesRegex(gate.Invalid, 'CAS'):
                self.store_selection.repair_no_effect(turn, fresh)
            self.assertEqual(self.store.status(self.second[0].version), before)
            self.assertEqual(self.store.current('stable').version, self.old)
        for n, key, original in zip((1, 2), (old, new), snapshots):
            slot = self.root / key
            self.assertEqual(slot.read_bytes(), self.blob(n))
            self.assertEqual((slot.stat().st_ino, slot.stat().st_mode, slot.stat().st_ctime_ns),
                             (original.st_ino, original.st_mode, original.st_ctime_ns))

    def test_terminal_no_effect_repair_refuses_new_head_and_allows_later_selection(self):
        with self.store.delivery() as turn:
            _, _, activation = self._terminal_no_effect(turn)
            failed = self.release(3)
            self.admit(turn, failed)
            with self.assertRaisesRegex(gate.Invalid, 'idle coordinator'):
                self.store_selection.repair_no_effect(turn, self._repair_proof(turn, activation))
            turn.fail(failed[0].version, digest(b'synthetic failure before stage'))
            turn.finish_rollback(failed[0].version)
            self.store_selection.repair_no_effect(turn, self._repair_proof(turn, activation))
            successor = self.release(4)
            key = self.stage(turn, successor)
            while (op := turn.next_operation(successor[0].version)).phase != 'activate':
                self.observe(turn, op, state.Result.MATCH)
            proof = self.proof(turn, generation=2, before=self.old, after=str(successor[0].version), direction='select')
            self.assertEqual(self.store_selection.change(turn, proof).current_key, key)

    def test_terminal_no_effect_repair_requires_an_independently_selected_prior(self):
        with self.store.delivery() as turn:
            proof = self.proof(turn, generation=0, before=self.new, after=self.old, direction='repair')
            with self.assertRaisesRegex(gate.Invalid, 'storage missing'):
                self.store_selection.repair_no_effect(turn, selection._RepairProof(proof, '1'*64, test_state.HEX))
            old = self.provision(turn)
            proof = self.proof(turn, generation=0, before=self.old, after=self.new, direction='repair')
            with self.assertRaisesRegex(gate.Invalid, 'CAS'):
                self.store_selection.repair_no_effect(turn, selection._RepairProof(proof, '1'*64, test_state.HEX))
            self.assertEqual(self.store_selection.inspect(turn).current_key, old)
            self.assertEqual(self.store.current('stable').version, self.old)

    def test_terminal_no_effect_repair_does_not_substitute_for_observed_restore(self):
        with self.store.delivery() as turn:
            _, new, proof = self.prepare(turn)
            self.store_selection.change(turn, proof)
            version = self.second[0].version
            activation = turn.next_operation(version)
            self.observe(turn, activation, state.Result.UNHEALTHY)
            restore = turn.next_operation(version)
            self.assertEqual(restore.phase, 'restore')
            self.observe(turn, restore, state.Result.MATCH)
            turn.finish_rollback(version)
            with self.assertRaisesRegex(gate.Invalid, 'terminal staged activation'):
                self.store_selection.repair_no_effect(turn, self._repair_proof(turn, activation))
            self.assertEqual(self.store_selection.inspect(turn).current_key, new)


class PublishedBaselineTests(SelectionFixture):
    """The selection always leads back to the channel's published release."""

    def setUp(self):
        super().setUp()
        self.third = self.release(3)
        self.v2, self.v3 = self.second[0].version, self.third[0].version
        self.last = str(self.v3)

    def record_now(self, turn):
        return self.store_selection.inspect(turn)

    def change(self, turn, after, direction):
        rec = self.record_now(turn)
        proof = self.proof(turn, generation=rec.generation, before=rec.current, after=str(after), direction=direction)
        return self.store_selection.change(turn, proof)

    def repair_proof(self, turn, after=None):
        rec = self.record_now(turn)
        return self.proof(turn, generation=rec.generation, before=rec.current, after=after or self.old, direction='repair')

    def repair(self, turn, after=None):
        return self.store_selection.repair_baseline(turn, self.repair_proof(turn, after))

    def refuse_repair(self, turn, reason):
        before = self.record_now(turn)
        with self.assertRaisesRegex(gate.Invalid, reason):
            self.repair(turn)
        self.assertEqual(self.record_now(turn), before)

    def strand(self, turn):
        """v2 selected, unhealthy, restored and finished; its selection rollback never ran."""
        _, _, proof = self.prepare(turn)
        self.store_selection.change(turn, proof)
        self.observe(turn, turn.next_operation(self.v2), state.Result.UNHEALTHY)
        self.observe(turn, turn.next_operation(self.v2), state.Result.MATCH)
        turn.finish_rollback(self.v2)

    def to_activation(self, turn, candidate, **kwargs):
        version = candidate[0].version
        self.admit(turn, candidate, **kwargs)
        op = turn.next_operation(version)
        (self.source / f'artifacts.{self.target}.binary').write_bytes(self.blob(version.candidate))
        for _ in range(2):
            turn.dispatch_native_stage(op, self.source, self.slots)
        while (op := turn.next_operation(version)).phase != 'activate':
            self.observe(turn, op, state.Result.MATCH)
        self.assertEqual(op.target.name, self.target)
        return op

    def key(self, version):
        with self.store._transaction('ro') as db:
            seq, binding, _, _ = state._release(db, version)
            return state._operation(db, seq, binding, self.target, 'stage').key

    def write_old_record(self, current, previous, decision):
        """Write a row that the older selection rules could commit."""
        with closing(sqlite3.connect(self.directory / selection._DB)) as db, db:
            db.execute('UPDATE selection SET generation=generation+1,current=?,current_key=?,previous=?,previous_key=?,decision=?',
                       (str(current), self.key(current), str(previous), self.key(previous), decision))

    def assert_published(self, turn):
        rec = self.record_now(turn)
        self.assertEqual((rec.current, self.store.current(self.channel).version), (self.old, self.old))
        self.assertIsNone(turn.recovery_head())
        seen = eligibility._with_eligible(self.store_selection, turn, authorize=lambda _: True,
                                          consume=lambda fd, scope: (scope.phase, os.read(fd, 1024)))
        self.assertEqual(seen, ('baseline', self.blob(1)))

    def restore_third(self, turn):
        """The complete ordinary rollback of v3, ending in a v1 restore handoff."""
        restore = turn.next_operation(self.v3)
        self.assertEqual((restore.phase, restore.target.name), ('restore', self.target))
        seen = eligibility._with_eligible(self.store_selection, turn, authorize=lambda _: True,
                                          consume=lambda fd, scope: (scope.phase, scope.operation_key, os.read(fd, 1024)))
        self.assertEqual(seen, ('restore', restore.key, self.blob(1)))
        self.observe(turn, restore, state.Result.MATCH)
        turn.finish_rollback(self.v3, selections=(self.store_selection,))
        self.assert_published(turn)

    def test_three_releases_return_to_published_baseline(self):
        for admit_first in (False, True):
            with self.subTest(admit_first=admit_first):
                if admit_first:
                    self.tmp.cleanup()
                    self.setUp()
                with self.store.delivery() as turn:
                    self.strand(turn)
                    with self.assertRaisesRegex(gate.Invalid, 'rolling back'):
                        self.change(turn, self.old, 'rollback')
                    if not admit_first:
                        repaired = self.repair(turn)
                    activate = self.to_activation(turn, self.third)
                    if admit_first:
                        with self.assertRaisesRegex(gate.Invalid, 'must replace the published release'):
                            self.change(turn, self.v3, 'select')
                        repaired = self.repair(turn)
                    self.assertEqual((repaired.current, repaired.previous, repaired.decision, repaired.generation),
                                     (self.old, self.new, 'repair', 2))
                    self.assertEqual(self.change(turn, self.v3, 'select').previous, self.old)
                    self.observe(turn, activate, state.Result.UNHEALTHY)
                    with self.assertRaisesRegex(gate.Invalid, 'published release'):
                        self.change(turn, self.v2, 'rollback')
                    rolled = self.change(turn, self.old, 'rollback')
                    self.assertEqual((rolled.current, rolled.previous), (self.old, self.last))
                    self.restore_third(turn)

    def test_existing_bad_selection_rolls_back_straight_to_published(self):
        with self.store.delivery() as turn:
            self.strand(turn)
            activate = self.to_activation(turn, self.third)
            self.write_old_record(self.v3, self.v2, 'select')
        with self.reopen().delivery() as turn:
            self.refuse_repair(turn, 'restored or outdated')  # still running: ordinary rules apply
            self.observe(turn, activate, state.Result.UNHEALTHY)
            with self.assertRaisesRegex(gate.Invalid, 'published release'):
                self.change(turn, self.v2, 'rollback')
            rolled = self.change(turn, self.old, 'rollback')
            self.assertEqual((rolled.current, rolled.previous), (self.old, self.last))
            self.restore_third(turn)

    def test_existing_bad_selection_that_becomes_healthy_is_the_new_baseline(self):
        with self.store.delivery() as turn:
            self.strand(turn)
            self.to_activation(turn, self.third)
            self.write_old_record(self.v3, self.v2, 'select')
            self.finish(turn, self.third)
            before = self.record_now(turn)
            self.assertEqual(self.repair(turn, self.last), before)
            fourth = self.release(4)
            self.to_activation(turn, fourth)
            self.assertEqual(self.change(turn, fourth[0].version, 'select').previous, self.last)

    def test_existing_bad_rollback_repairs_and_finishes_interrupted_restore(self):
        with self.store.delivery() as turn:
            self.strand(turn)
            activate = self.to_activation(turn, self.third)
            turn.fail(self.v3, test_state.HEX)
            self.write_old_record(self.v2, self.v3, 'rollback')
            self.refuse_repair(turn, 'resolved activation')  # may already have been handed off
            self.observe(turn, activate, state.Result.MATCH)
            restore = turn.next_operation(self.v3)
            self._denied_before_authorize(turn, 'recorded rollback baseline')
            with self.assertRaisesRegex(gate.Invalid, 'not rolled back'):
                turn.finish_rollback(self.v3, selections=(self.store_selection,))
            deadline = int(time.time()) + 3600
            self.observe(turn, restore, state.Result.PENDING, retry_at=deadline)
            self.refuse_repair(turn, 'undispatched restore')
        with self.reopen().delivery() as turn, patch.object(state.time, 'time', return_value=deadline):
            repaired = self.repair(turn)
            self.assertEqual((repaired.current, repaired.previous, repaired.decision),
                             (self.old, self.last, 'rollback'))
            self.assertEqual(self.repair(turn), repaired)
            self.restore_third(turn)

    def test_existing_bad_rollback_waits_for_a_dispatched_restore(self):
        with self.store.delivery() as turn:
            self.strand(turn)
            self.observe(turn, self.to_activation(turn, self.third), state.Result.UNHEALTHY)
            self.write_old_record(self.v2, self.v3, 'rollback')
            restore = turn.next_operation(self.v3)
            self.assertIsNotNone(self.observe(turn, restore, state.Result.ABSENT))
            self.refuse_repair(turn, 'undispatched restore')
            self.observe(turn, restore, state.Result.MATCH)
            self.assertEqual(self.repair(turn).decision, 'rollback')
            turn.finish_rollback(self.v3, selections=(self.store_selection,))
            self.assert_published(turn)

    def test_existing_bad_record_repairs_after_every_release_is_terminal(self):
        for current, previous, decision in ((2, 3, 'rollback'), (3, 2, 'select')):
            with self.subTest(current=current):
                self.tmp.cleanup()
                self.setUp()
                versions = {2: self.v2, 3: self.v3}
                with self.store.delivery() as turn:
                    self.strand(turn)
                    self.observe(turn, self.to_activation(turn, self.third), state.Result.UNHEALTHY)
                    self.observe(turn, turn.next_operation(self.v3), state.Result.MATCH)
                    turn.finish_rollback(self.v3)
                    self.write_old_record(versions[current], versions[previous], decision)
                    self.assertEqual(self.repair(turn).decision, 'repair')
                    self.assert_published(turn)

    def test_no_effect_activation_repairs_to_published(self):
        for permitted in (False, True):
            with self.subTest(permitted=permitted):
                self.tmp.cleanup()
                self.setUp()
                with self.store.delivery() as turn:
                    _, _, proof = self.prepare(turn)
                    self.store_selection.change(turn, proof)
                    op = turn.next_operation(self.v2)
                    if permitted:
                        self.assertIsNotNone(self.observe(turn, op, state.Result.ABSENT))
                    turn.fail(self.v2, test_state.HEX)
                    self.refuse_repair(turn, 'restored or outdated')
                    self.observe(turn, op, state.Result.QUIESCENT)
                    turn.finish_rollback(self.v2)
                    self.assertEqual(self.repair(turn).current, self.old)
                    self.assert_published(turn)

    def test_uncertain_later_activation_refuses_repair(self):
        for result in (state.Result.ABSENT, state.Result.PENDING, state.Result.CONFLICT, state.Result.MATCH,
                       state.Result.UNHEALTHY):
            with self.subTest(result=result):
                self.tmp.cleanup()
                self.setUp()
                with self.store.delivery() as turn:
                    self.strand(turn)
                    op = self.to_activation(turn, self.third)
                    self.observe(turn, op, result, retry_at=int(time.time()) + 3600
                                 if result is state.Result.PENDING else None)
                    self.refuse_repair(turn, 'may still hold')

    def test_repair_requires_exact_durable_evidence_and_published_target(self):
        with self.store.delivery() as turn:
            self.strand(turn)
            good = self.repair_proof(turn)
            for bad in (replace(good, after=self.new), replace(good, before=self.old), replace(good, generation=0),
                        replace(good, direction='rollback'), replace(good, lease='1'*64), replace(good, expires=0),
                        replace(good, coordinator_generation=good.coordinator_generation - 1), None):
                with self.assertRaises(gate.Invalid):
                    self.store_selection.repair_baseline(turn, bad)
            path = self.path / 'decision.sqlite3'
            with closing(sqlite3.connect(path)) as db, db:
                db.execute("UPDATE audit SET event='pending' WHERE phase='restore' AND event='match'")
            self.refuse_repair(turn, 'may still hold')
            with closing(sqlite3.connect(path)) as db, db:
                db.execute("UPDATE audit SET event='match' WHERE phase='restore' AND event='pending'")
            slot = self.root / self.key(self.first[0].version)
            slot.chmod(0o600)
            data = slot.read_bytes()
            slot.write_bytes(data[:-1] + b'x')
            slot.chmod(0o400)
            before = (self.directory / selection._DB).read_bytes()
            with self.assertRaises(gate.Invalid):
                self.store_selection.repair_baseline(turn, self.proof(
                    turn, generation=1, before=self.new, after=self.old, direction='repair'))
            self.assertEqual((self.directory / selection._DB).read_bytes(), before)

    def test_finish_detects_selection_that_never_rolled_back(self):
        with self.store.delivery() as turn:
            _, _, proof = self.prepare(turn)
            self.store_selection.change(turn, proof)
            self.observe(turn, turn.next_operation(self.v2), state.Result.UNHEALTHY)
            self.observe(turn, turn.next_operation(self.v2), state.Result.MATCH)
            before = self.store.status(self.v2)
            with self.assertRaisesRegex(gate.Invalid, 'not rolled back'):
                turn.finish_rollback(self.v2, selections=(self.store_selection,))
            self.assertEqual(self.store.status(self.v2), before)
            self.change(turn, self.old, 'rollback')
            turn.finish_rollback(self.v2, selections=(self.store_selection,))
            self.assert_published(turn)

    def test_forward_only_successor_may_replace_unpublished_predecessor(self):
        with self.store.delivery() as turn:
            _, _, proof = self.prepare(turn)
            self.store_selection.change(turn, proof)
            self.observe(turn, turn.next_operation(self.v2), state.Result.MATCH)
            turn.fail(self.v2, test_state.HEX, unsafe_to_restore=True)
            with self.assertRaisesRegex(gate.Invalid, 'rolling back'):
                self.change(turn, self.old, 'rollback')
            self.refuse_repair(turn, 'restored or outdated')
            self.to_activation(turn, self.third, successor_of=self.v2, compatibility_sha256=test_state.HEX)
            self.refuse_repair(turn, 'restored or outdated')
            self.assertEqual(self.change(turn, self.v3, 'select').previous, self.new)
            turn.fail(self.v3, test_state.HEX)
            for target in (self.old, self.new):
                with self.assertRaisesRegex(gate.Invalid, 'rolling back'):
                    self.change(turn, target, 'rollback')

    def test_forward_only_chain_skips_an_unselected_successor(self):
        with self.store.delivery() as turn:
            _, _, proof = self.prepare(turn)
            self.store_selection.change(turn, proof)
            self.observe(turn, turn.next_operation(self.v2), state.Result.MATCH)
            turn.fail(self.v2, test_state.HEX, unsafe_to_restore=True)
            self.admit(turn, self.third, successor_of=self.v2, compatibility_sha256=test_state.HEX)
            turn.fail(self.v3, test_state.HEX)
            fourth = self.release(4)
            self.to_activation(turn, fourth, successor_of=self.v3, compatibility_sha256=test_state.HEX)
            self.assertEqual(self.change(turn, fourth[0].version, 'select').previous, self.new)
            self.finish(turn, fourth)
            self.assertEqual(self.repair(turn, str(fourth[0].version)).generation, 2)

    def test_forward_latch_alone_does_not_excuse_a_stranded_selection(self):
        with self.store.delivery() as turn:
            self.strand(turn)
            self.admit(turn, self.third)
            turn.fail(self.v3, test_state.HEX, unsafe_to_restore=True)
            fourth = self.release(4)
            self.to_activation(turn, fourth, successor_of=self.v3, compatibility_sha256=test_state.HEX)
            with self.assertRaisesRegex(gate.Invalid, 'must replace the published release'):
                self.change(turn, fourth[0].version, 'select')
            self.repair(turn)
            self.assertEqual(self.change(turn, fourth[0].version, 'select').previous, self.old)

    def test_failed_unselected_release_must_close_before_repair(self):
        with self.store.delivery() as turn:
            self.strand(turn)
            op = self.to_activation(turn, self.third)
            turn.fail(self.v3, test_state.HEX)
            self.refuse_repair(turn, 'may still hold')
            self.observe(turn, op, state.Result.QUIESCENT)
            turn.finish_rollback(self.v3, selections=(self.store_selection,))
            self.repair(turn)
            self.assert_published(turn)

    def test_outdated_selection_repairs_forward_to_published(self):
        # v2 completed without ever being selected; the next select needs v2.
        with self.store.delivery() as turn:
            self.prepare(turn)
            self.finish(turn, self.second)
            self.to_activation(turn, self.third)
            with self.assertRaisesRegex(gate.Invalid, 'must replace the published release'):
                self.change(turn, self.v3, 'select')
            self.refuse_repair(turn, 'must name the published release')
            self.assertEqual(self.repair(turn, self.new).current, self.new)
            self.assertEqual(self.change(turn, self.v3, 'select').previous, self.new)

    def test_other_channel_never_supplies_the_baseline(self):
        other = 'preview' if self.channel == 'stable' else 'stable'
        with self.store.delivery() as turn:
            self.strand(turn)
            foreign = self.release(3, other)
            self.stage(turn, foreign)
            self.finish(turn, foreign)
            version = str(foreign[0].version)
            self.assertEqual(self.store.current(other).version, version)
            with self.assertRaisesRegex(gate.Invalid, 'must name the published release'):
                self.repair(turn, version)
            self.repair(turn)
            self.assert_published(turn)

    def test_restart_after_every_coordinator_step_converges(self):
        def failure(index, result):
            version = (self.v2, self.v3)[index]
            return lambda turn: self.observe(turn, turn.next_operation(version), result)

        def advance(turn):
            if self.record_now(turn).current != self.old:
                self.repair(turn)
            self.change(turn, self.v3, 'select')

        steps = (
            lambda turn: self.store_selection.change(turn, self.prepare(turn)[2]),
            failure(0, state.Result.UNHEALTHY),
            lambda turn: turn.next_operation(self.v2),
            failure(0, state.Result.ABSENT),
            failure(0, state.Result.MATCH),
            lambda turn: turn.finish_rollback(self.v2),
            lambda turn: self.to_activation(turn, self.third),
            advance,
            failure(1, state.Result.UNHEALTHY),
            lambda turn: self.change(turn, self.old, 'rollback'),
            failure(1, state.Result.MATCH),
            lambda turn: turn.finish_rollback(self.v3),
        )

        def recover():
            """Restart-only recovery: one durable action per lease, no memory between leases."""
            for _ in range(20):
                with self.reopen().delivery() as turn:
                    rec, head = self.record_now(turn), turn.recovery_head()
                    if head is None:
                        if rec.current == self.old:
                            return
                        self.repair(turn)
                        continue
                    version = selection.Version.parse(head.binding.version)
                    if head.decision == 'running':
                        turn.fail(version, test_state.HEX)
                    elif rec.current == str(version):
                        self.change(turn, self.old, 'rollback')
                    elif op := turn.next_operation(version):
                        self.observe(turn, op, state.Result.QUIESCENT if op.phase == 'activate' else state.Result.MATCH)
                    else:
                        turn.finish_rollback(version, selections=(self.store_selection,))
            self.fail('recovery did not converge')

        for stop in range(1, len(steps) + 1):
            with self.subTest(stop=stop):
                self.tmp.cleanup()
                self.setUp()
                for step in steps[:stop]:
                    with self.reopen().delivery() as turn:
                        step(turn)
                recover()
                with self.reopen().delivery() as turn:
                    self.assert_published(turn)

    def test_storage_faults_and_process_death_leave_old_or_new_record(self):
        real_sync, real_record = os.fsync, selection._Selection._record

        def stranded(turn):
            self.strand(turn)
            return lambda turn: self.repair(turn)

        def misdirected(turn):
            self.strand(turn)
            self.observe(turn, self.to_activation(turn, self.third), state.Result.UNHEALTHY)
            self.write_old_record(self.v2, self.v3, 'rollback')
            return lambda turn: self.repair(turn)

        def failed(turn):
            _, _, proof = self.prepare(turn)
            self.store_selection.change(turn, proof)
            self.observe(turn, turn.next_operation(self.v2), state.Result.UNHEALTHY)
            return lambda turn: self.change(turn, self.old, 'rollback')

        for scenario in (stranded, misdirected, failed):
            for point in ('record', 'directory', 'root'):
                for death in (False, True):
                    with self.subTest(scenario=scenario.__name__, point=point, death=death):
                        self.tmp.cleanup()
                        self.setUp()
                        with self.store.delivery() as turn:
                            act = scenario(turn)
                            before = self.record_now(turn)

                        def stop():
                            if death:
                                os._exit(91)
                            raise OSError(errno.EIO, 'synthetic selection interruption')

                        def record(db, local, turn):
                            rec = real_record(db, local, turn)
                            if point == 'record' and rec.generation > before.generation:
                                stop()
                            return rec

                        def sync(fd):
                            path = {'directory': self.directory, 'root': self.root}.get(point)
                            if path and os.path.samestat(os.fstat(fd), path.stat()):
                                with closing(sqlite3.connect(self.directory / selection._DB)) as db:
                                    if db.execute('SELECT generation FROM selection').fetchone()[0] > before.generation:
                                        stop()
                            return real_sync(fd)

                        def interrupted():
                            with patch.object(selection._Selection, '_record', staticmethod(record)), \
                                    patch.object(selection.os, 'fsync', side_effect=sync), \
                                    self.reopen().delivery() as turn:
                                act(turn)

                        if death:
                            pid = os.fork()
                            if not pid:
                                try:
                                    interrupted()
                                finally:
                                    os._exit(92)  # not the injected death
                            self.assertEqual(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]), 91)
                        else:
                            with self.assertRaisesRegex(OSError, 'selection interruption'):
                                interrupted()
                        with self.reopen().delivery() as turn:
                            rec = self.record_now(turn)
                            if point == 'record':
                                self.assertEqual(rec, before)
                                rec = act(turn)
                            self.assertEqual((rec.current, rec.generation), (self.old, before.generation + 1))
                            self.assertEqual(self.repair(turn), rec)

    def test_repeated_and_concurrent_repairs_write_once(self):
        with self.store.delivery() as turn:
            self.strand(turn)
            proof = self.repair_proof(turn)
            repaired = self.store_selection.repair_baseline(turn, proof)
            self.assertEqual(self.store_selection.repair_baseline(turn, proof), repaired)
            with self.assertRaises(state.Busy), self.reopen().delivery():
                self.fail('two delivery leases')
            with self.slots._open(), self.assertRaises(BlockingIOError):
                self.store_selection.repair_baseline(turn, proof)
        self.write_old_record(self.v2, self.first[0].version, 'select')
        barrier, results = threading.Barrier(4), []

        def worker():
            barrier.wait()
            for _ in range(2000):
                try:
                    with self.reopen().delivery() as turn:
                        results.append(self.repair(turn))
                        return
                except state.Busy:
                    time.sleep(0.005)
                except Exception as error:
                    results.append(error)
                    return

        threads = [threading.Thread(target=worker) for _ in range(4)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        self.assertEqual(len(results), 4)
        self.assertEqual(set(results), {results[0]})
        self.assertEqual((results[0].current, results[0].generation), (self.old, repaired.generation + 2))


class PreviewPublishedBaselineTests(PublishedBaselineTests):
    channel = 'preview'
