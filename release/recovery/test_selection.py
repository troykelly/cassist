# SPDX-License-Identifier: Apache-2.0
"""Private selection records only; stage small non-executable synthetic binaries."""
from dataclasses import asdict, replace
import errno
import json
import os
import stat
import sys
import time
import unittest
from unittest.mock import patch

from release.inventory import preflight as gate
from release.inventory.test_preflight import digest, encoded
from release.recovery import eligibility, native, selection, state, test_state
from release.recovery.test_native import payload


@unittest.skipUnless(sys.platform == 'linux', 'native Linux staging primitives required')
class SelectionTests(unittest.TestCase):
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

    def release(self, n):
        candidate = self.candidate(n=n, code=n)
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
            return selection._Proof(local.identity(), self.target, 'stable', generation, state._generation(db),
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
        self.store_selection.initialize(turn, self.old, self.target, 'stable', proof)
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

    def _denied_before_authorize(self, turn, reason):
        unexpected = lambda *_: self.fail('outside current coordinator intent')
        with self.assertRaisesRegex(gate.Invalid, reason):
            eligibility._with_eligible(self.store_selection, turn, authorize=unexpected, consume=unexpected)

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
