# SPDX-License-Identifier: Apache-2.0
"""Single-host release coordinator. All external observations are caller supplied."""

from collections.abc import Callable, Sequence
from contextlib import closing, contextmanager, nullcontext
from dataclasses import dataclass
from enum import Enum
import fcntl
import json
import os
from pathlib import Path
import sqlite3
import stat
import threading
import time

from release.android import ANDROID_MAX_CODE, AndroidLedger, ReservationError
from release.authority.policy import VerifiedRelease
from release.inventory import preflight as gate
from release.versions import Version

from .quarantine import ReceiverQuarantine, StageDispatch, TARGET, _StageRequest, _open_source
from .native import NativeSlots, TARGETS as NATIVE_TARGETS, _Request as _NativeRequest

_APPLICATION_ID = 0x43535244  # CSRD: cassist release decision
_SCHEMA = 2
_TERMINAL = ('complete', 'restored', 'superseded')


class Refused(ValueError):
    """A state or input cannot authorize the requested transition."""


class Busy(Refused):
    """Another local worker owns the delivery lease, across both channels."""


class Result(Enum):
    ABSENT = 'absent'  # confirmed safe to issue (not merely a missing HTTP result)
    QUIESCENT = 'quiescent'  # effect absent, prior state intact, no outstanding or late write possible
    PENDING = 'pending'  # includes ambiguous and eventually consistent reads
    MATCH = 'match'  # exact desired state; activation includes healthy service
    UNHEALTHY = 'unhealthy'  # known exposed matching activation, failed health
    CONFLICT = 'conflict'  # mismatched scope, identity, bytes, or unsafe mutation


@dataclass(frozen=True, slots=True)
class Target:
    name: str
    irreversible: bool
    baseline_sha256: str  # trusted, scoped prior-state/recovery evidence


# This store still admits only a release of every target. Narrow this together
# with the parts of `admit` that need them, not on its own.
_EVERY_TARGET = frozenset(gate.REQUIRED)


@dataclass(frozen=True, slots=True)
class Binding:
    repository_id: int
    release_id: int
    publisher_id: int
    version: str
    channel: str
    commit: str
    inventory_sha256: str
    manifest_sha256: str
    plan_sha256: str
    android_code: int


@dataclass(frozen=True, slots=True)
class Operation:
    binding: Binding
    target: Target
    phase: str
    key: str  # stable idempotency key, including across restart and health rechecks


@dataclass(frozen=True, slots=True)
class Observation:
    operation: Operation
    result: Result
    evidence_sha256: str
    retry_at: int | None = None  # UTC Unix seconds, required only if pending


@dataclass(frozen=True, slots=True)
class Permit:
    """One immediate dispatch after reconcile, under this lease only."""

    operation: Operation


@dataclass(frozen=True, slots=True)
class Status:
    binding: Binding
    decision: str
    forward_only: bool
    exposed: tuple[str, ...]
    uncertain_exposure: str | None
    pending: Operation | None
    retry_at: int | None
    conflict: bool


@dataclass(frozen=True, slots=True)
class AdmissionHead:
    """Interrupted admission identity; replay still requires the original inputs."""

    version: Version
    ticket_sha256: str


def _check(test, message):
    if not test:
        raise Refused(message)


def _digest(value):
    _check(gate.match(gate.HEX, value), 'expected a lowercase SHA-256 digest')
    return value


def _document(blob):
    _check(type(blob) is bytes and 0 < len(blob) <= gate.MAX_DOCUMENT_BYTES,
           'expected bounded, nonempty immutable document bytes')
    return blob


def _positive_id(value):
    return type(value) is int and 0 < value <= (1 << 63) - 1


class Store:
    """Use one pre-provisioned directory and authority ID on a durable POSIX host."""

    def __init__(self, directory: str | Path, *, repository_id: int, authority_id: str,
                 android: AndroidLedger):
        _check(_positive_id(repository_id), 'invalid repository ID')
        self._config = (repository_id, _digest(authority_id))
        directory = Path(directory).resolve(strict=True)
        self._lock_path = directory / 'delivery.lock'
        self._uri = (directory / 'decision.sqlite3').as_uri()
        self._android = android

    @contextmanager
    def _lease(self, *, initialize=False):
        flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK
        if initialize:
            flags |= os.O_CREAT
        fd = os.open(self._lock_path, flags, 0o600)
        try:
            _check(stat.S_ISREG(os.fstat(fd).st_mode), 'delivery lock is not a regular file')
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as error:
                raise Busy('a delivery lease is already held') from error
            yield
        finally:
            os.close(fd)

    @contextmanager
    def _transaction(self, mode='rw'):
        with closing(sqlite3.connect(f'{self._uri}?mode={mode}', uri=True,
                                     isolation_level=None, timeout=10)) as db, db:
            db.execute('PRAGMA foreign_keys = ON')
            if mode != 'ro':
                db.execute('PRAGMA synchronous = EXTRA')
            db.execute('BEGIN' if mode == 'ro' else 'BEGIN IMMEDIATE')
            yield db

    def initialize(self):
        """Provision once in an authoritative directory; not a recovery operation."""
        with self._lease(initialize=True), self._transaction('rwc') as db:
            if _schema(db) == (_APPLICATION_ID, _SCHEMA):
                self._validate(db)
                return
            _check(_schema(db) == (0, 0) and not db.execute(
                'SELECT 1 FROM sqlite_schema LIMIT 1').fetchone(), 'not an empty decision database')
            # Execute separately: executescript would implicitly commit the transaction.
            for ddl in _DDL:
                db.execute(ddl)
            db.execute('INSERT INTO configuration (repository, authority) VALUES (?, ?)', self._config)
            db.execute(f'PRAGMA application_id = {_APPLICATION_ID}')
            db.execute(f'PRAGMA user_version = {_SCHEMA}')

    def _validate(self, db):
        _check(_schema(db) == (_APPLICATION_ID, _SCHEMA), 'unsupported decision database')
        _check(db.execute('SELECT repository, authority FROM configuration').fetchall() == [self._config],
               'not the configured release authority')

    @contextmanager
    def delivery(self):
        """Acquire the global, non-expiring lease; always close after one work turn."""
        with self._lease():
            with self._transaction('ro') as db:
                self._validate(db)
            session = _Delivery(self)
            try:
                yield session
            finally:
                session._closed = True

    def current(self, channel: str) -> Binding | None:
        _check(channel in gate.ENVIRONMENTS, 'unknown release channel')
        with self._transaction('ro') as db:
            self._validate(db)
            row = db.execute(f'SELECT {_BINDING} FROM releases WHERE seq = '
                             '(SELECT release FROM pointers WHERE channel = ?)', (channel,)).fetchone()
            return Binding(*row) if row else None

    def status(self, version: Version) -> Status:
        with self._transaction('ro') as db:
            self._validate(db)
            return _status(db, version)

    def pending_admission(self) -> str | None:
        """Expose an interrupted admission even before a release row exists."""
        with self._transaction('ro') as db:
            self._validate(db)
            row = db.execute('SELECT version FROM admission').fetchone()
            return row[0] if row else None


class _Delivery:
    """An exclusive, single-thread delivery turn. Use Store.delivery(), not directly."""

    def __init__(self, store):
        self._store = store
        self._owner = (os.getpid(), threading.get_ident())
        self._closed = False
        self._in_callback = False

    def _live(self):
        _check(not self._closed and not self._in_callback
               and self._owner == (os.getpid(), threading.get_ident()), 'not a live delivery turn')

    def _read(self, callback, *args):
        self._in_callback = True
        try:
            return callback(*args)
        finally:
            self._in_callback = False

    def recovery_head(self) -> AdmissionHead | Status | None:
        """Discover restart work under this lease without creating an intent or permit."""
        self._live()
        with self._store._transaction('ro') as db:
            self._store._validate(db)
            tickets = db.execute('SELECT singleton, version, ticket FROM admission LIMIT 2').fetchall()
            rows = db.execute(f'SELECT seq, {_BINDING}, decision, forward_only '
                              'FROM releases INDEXED BY one_outstanding_release '
                              "WHERE decision IN ('running', 'rollback', 'forward') LIMIT 2").fetchall()
            # `release` is the pending table's integer primary key. Inspect
            # at most two owners, including intents hidden by a bad decision.
            pending = db.execute('SELECT release FROM pending ORDER BY release LIMIT 2').fetchall()
            _check(len(tickets) <= 1 and len(rows) <= 1, 'multiple recovery heads')
            _check(not pending or (not tickets and rows and pending == [(rows[0][0],)]),
                   'pending operation has no matching recovery head')
            if rows:
                seq, *fields, decision, forward = rows[0]
                binding = Binding(*fields)
                active = _head_version(binding.version)
                _check(binding.repository_id == self._store._config[0] and active.channel == binding.channel
                       and forward in (0, 1) and (decision == 'running' or forward == (decision == 'forward')),
                       'invalid unresolved release binding')
            if tickets:
                singleton, text, digest = tickets[0]
                version = _head_version(text)
                latest = db.execute('SELECT version FROM releases ORDER BY seq DESC LIMIT 1').fetchone()
                _check(singleton == 1 and (latest is None or version > _head_version(latest[0])),
                       'invalid or stale admission ticket')
                _check(not db.execute('SELECT 1 FROM releases WHERE version = ?', (text,)).fetchone(),
                       'admission ticket version already exists')
                _check(not rows or (decision == 'forward' and version.channel == active.channel
                                    and version > active),
                       'admission conflicts with unresolved release')
                return AdmissionHead(version, _digest(digest))
            if rows:
                return _release_status(db, seq, binding, decision, bool(forward))
            return None

    def admit(self, authorized: VerifiedRelease, *, manifest: bytes, manifest_pin: str,
              evidence: bytes, targets: Sequence[Target], has_record: Callable,
              successor_of: Version | None = None, compatibility_sha256: str | None = None) -> Binding:
        """Pin a complete candidate and verified preflight; never call a provider."""
        self._live()
        _check(isinstance(authorized, VerifiedRelease) and isinstance(authorized.version, Version)
               and type(authorized.repository_id) is int and authorized.repository_id == self._store._config[0]
               and _positive_id(authorized.release_id) and _positive_id(authorized.publisher_id),
               'expected an authorized release for this repository')
        _document(manifest)
        _document(evidence)
        inventory, exists = gate.candidate(authorized.commit)
        gate.validate(_document(inventory), manifest, evidence, _digest(manifest_pin),
                      authorized.commit, 'preflight', exists,
                      lambda *args: self._read(has_record, *args), released=_EVERY_TARGET)
        man = gate.decode(manifest, 'manifest')
        version = authorized.version
        _check(man['version'] == str(version) and man['channel'] == version.channel,
               'manifest does not bind the authorized CalVer/channel')
        targets = tuple(targets)
        for target in targets:
            _check(isinstance(target, Target) and gate.match(gate.IDENTIFIER, target.name)
                   and type(target.irreversible) is bool, 'invalid recovery target')
            _digest(target.baseline_sha256)
        _check(len(targets) == len(man['targets']) and {t.name for t in targets} == man['targets'].keys(),
               'recovery plan must cover the exact inventory')
        _check(all(t.irreversible for t in targets if t.name in ('android-play', 'release-assets')),
               'published Play and release assets are irreversible')
        plan = gate.sha(json.dumps([(t.name, t.irreversible, t.baseline_sha256) for t in targets],
                                   separators=(',', ':')).encode('ascii'))
        android = man['targets']['android-play']['platform_mappings']
        code_text = android['versionCode']
        _check(android['versionName'] == str(version)
               and android['track'] == ('open-testing' if version.channel == 'preview' else 'production')
               and code_text.isascii() and code_text.isdecimal() and len(code_text) <= 10
               and not code_text.startswith('0'), 'invalid Android manifest mappings')
        binding = Binding(authorized.repository_id, authorized.release_id, authorized.publisher_id,
                          str(version), version.channel, authorized.commit, man['inventory_sha256'],
                          manifest_pin, plan, int(code_text))
        _check(binding.android_code <= ANDROID_MAX_CODE, 'Android versionCode exceeds platform limit')
        if successor_of is None:
            _check(compatibility_sha256 is None, 'compatibility proof needs a predecessor')
        else:
            _check(isinstance(successor_of, Version), 'expected a parsed predecessor CalVer')
            _digest(compatibility_sha256)
        predecessor = str(successor_of) if successor_of else None
        identity = (*_values(binding), predecessor, compatibility_sha256)
        ticket = gate.sha(json.dumps(identity, separators=(',', ':')).encode('ascii'))
        with self._store._transaction() as db:
            prior = db.execute(f'SELECT {_BINDING}, predecessor, compatibility FROM releases '
                               'WHERE version = ?', (binding.version,)).fetchone()
            if prior:
                _check(prior == identity, 'release binding conflict')
                return binding
            _check(not db.execute('SELECT 1 FROM releases WHERE release_id = ?',
                                  (binding.release_id,)).fetchone(), 'release publication ID reused')
            latest = db.execute('SELECT version, android_code FROM releases ORDER BY seq DESC LIMIT 1').fetchone()
            _check(latest is None or (version > Version.parse(latest[0]) and binding.android_code > latest[1]),
                   'stale release identity across channels')
            active = db.execute('SELECT seq, version, channel, decision FROM releases WHERE '
                                "decision IN ('running', 'rollback', 'forward')").fetchone()
            if successor_of is None:
                _check(active is None, 'another release remains unresolved')
            else:
                _check(active is not None and active[1:] == (str(successor_of), binding.channel, 'forward')
                       and not _pending(db, active[0]), 'successor requires a quiescent same-channel forward failure')
            prior_ticket = db.execute('SELECT ticket FROM admission').fetchone()
            _check(prior_ticket in (None, (ticket,)), 'another admission must be reconciled first')
            if prior_ticket is None:
                db.execute('INSERT INTO admission VALUES (1, ?, ?)', (binding.version, ticket))
        # The two stores cannot commit together. Reserve first; a crash can leave a
        # consumed reservation but never an admitted candidate with an unbound code.
        try:
            self._store._android.reserve(version, expected_code=binding.android_code,
                                        commit=binding.commit, manifest_sha256=binding.manifest_sha256)
        except ReservationError:
            # A definite ledger refusal performed no reservation. For ambiguous
            # database errors retain the ticket and require exact reconciliation.
            with self._store._transaction() as db:
                db.execute('DELETE FROM admission')
            raise
        with self._store._transaction() as db:
            if active:
                db.execute("UPDATE releases SET decision = 'superseded' WHERE seq = ?", (active[0],))
                _audit(db, active[0], 'superseded', digest=compatibility_sha256)
            row = db.execute(f'INSERT INTO releases ({_BINDING}, predecessor, compatibility, inventory, manifest, '
                             'forward_only) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)',
                             (*identity, inventory, manifest, int(active is not None)))
            seq = row.lastrowid
            db.executemany('INSERT INTO targets (release, name, position, irreversible, baseline) VALUES (?, ?, ?, ?, ?)',
                           ((seq, t.name, i, t.irreversible, t.baseline_sha256) for i, t in enumerate(targets)))
            _audit(db, seq, 'admitted', digest=gate.sha(evidence))
            db.execute('DELETE FROM admission')
        return binding

    def next_operation(self, version: Version) -> Operation | None:
        """Persist an intent, or return the unfinished intent; neither permits dispatch."""
        self._live()
        with self._store._transaction() as db:
            _require_no_admission(db)
            seq, binding, decision, _ = _release(db, version)
            if decision in _TERMINAL:
                return None
            pending = _pending(db, seq)
            if pending:
                return _operation(db, seq, binding, *pending[:2])
            if decision == 'forward':
                return None  # quiesce until same-byte continuation or a successor is authorized
            if decision == 'rollback':
                target = _target(db, seq, "state IN ('active', 'unhealthy') AND NOT irreversible", 'position DESC')
                phase = 'restore'
            else:
                target = _target(db, seq, "state = 'new'")
                phase = 'stage'
                if not target:
                    target = _target(db, seq, "state IN ('staged', 'unhealthy')", 'irreversible, position')
                    phase = 'activate'
            if not target:
                return None
            db.execute('INSERT INTO pending (release, target, phase) VALUES (?, ?, ?)', (seq, target, phase))
            _audit(db, seq, 'intent', target, phase)
            return _operation(db, seq, binding, target, phase)

    def dispatch_receiver_stage(self, operation: Operation, source: Path | None,
                                quarantine: ReceiverQuarantine) -> StageDispatch:
        """One lease-bound, local-only action for the admitted receiver stage."""
        _check(type(quarantine) is ReceiverQuarantine and isinstance(operation, Operation)
               and operation.phase == 'stage' and operation.target.name == TARGET,
               'only the receiver quarantine stage is supported')
        return self._dispatch_local_stage(operation, source, quarantine, 'receiver')

    def dispatch_native_stage(self, operation: Operation, source: Path | None,
                              slots: NativeSlots) -> StageDispatch:
        """One lease-bound, local-only action for the admitted Linux binary."""
        _check(type(slots) is NativeSlots and isinstance(operation, Operation)
               and operation.phase == 'stage' and operation.target.name in NATIVE_TARGETS,
               'only a Linux native binary stage is supported')
        return self._dispatch_local_stage(operation, source, slots, 'linux-native')

    def _dispatch_local_stage(self, operation, source, sink, adapter):
        self._live()
        version = Version.parse(operation.binding.version)
        with self._store._transaction('ro') as db:
            _require_no_admission(db)
            seq, binding, decision, _ = _release(db, version)
            pending = _pending(db, seq)
            _check(pending and operation == _operation(db, seq, binding, *pending[:2]),
                   'operation is not current')
            manifest, = db.execute('SELECT manifest FROM releases WHERE seq = ?', (seq,)).fetchone()
        _check(gate.sha(manifest) == binding.manifest_sha256, 'admitted manifest digest changed')
        row = gate.decode(manifest, 'manifest')['targets'][operation.target.name]
        if adapter == 'receiver':
            request = _StageRequest(operation, row['artifacts']['receiver-code'],
                                    row['infrastructure_plans']['receiver-registration'])
        else:
            request = _NativeRequest(operation, row['artifacts']['binary'])
        stopped = decision in ('rollback', 'forward')
        _check(stopped or source is not None, 'running stage requires its source')
        with sink._open() as local, (nullcontext(None) if stopped else _open_source(source)) as origin:
            # Pin the sink before reconciliation. Using an empty replacement or
            # a different directory after a crash could otherwise hide an effect.
            with self._store._transaction() as db:
                _require_no_admission(db)
                _check(_release(db, version)[:3] == (seq, binding, decision) and _pending(db, seq) == pending,
                       'decision changed before local stage inspection')
                # Receiver audit names remain intact. Linux stages have separate
                # source/sink pins per target so the two architectures can be staged independently.
                scope = adapter if adapter == 'receiver' else operation.target.name
                roots = [(f'{scope}-sink', local.identity(), 'sink')]
                if origin is not None:
                    roots.append((f'{scope}-source', origin.identity, 'source'))
                for event, pin, label in roots:
                    row = db.execute('SELECT evidence_sha256 FROM audit WHERE release = ? AND event = ?',
                                     (seq, event)).fetchone()
                    _check(row in (None, (pin,)), f'{adapter} {label} root changed')
                    if row is None:
                        _audit(db, seq, event, operation.target.name, operation.phase, pin)
            permit = self._reconcile(operation, lambda _: local.inspect(
                request, origin, stopped=stopped), stopped_local=stopped)
            if permit is None:
                return StageDispatch.NO_DISPATCH
            # Nothing exports this permit or holds it across a lease boundary.
            # A successful submit is intentionally not a checkpoint.
            _check(not stopped, 'stopped local stage cannot dispatch')
            self._read(local.submit, request, origin)
            return StageDispatch.SUBMITTED

    def reconcile(self, operation: Operation, inspect: Callable[[Operation], Observation]) -> Permit | None:
        """Evaluate external observations for phases without a sealed local dispatcher."""
        _check(not (isinstance(operation, Operation) and operation.phase == 'stage'
                    and operation.target.name == TARGET), 'use the verified receiver stage dispatcher')
        _check(not (isinstance(operation, Operation) and operation.phase == 'stage'
                    and operation.target.name in NATIVE_TARGETS), 'use the verified Linux native stage dispatcher')
        return self._reconcile(operation, inspect)

    def _reconcile(self, operation: Operation, inspect: Callable[[Operation], Observation], *,
                   stopped_local=False) -> Permit | None:
        """Read remote state now, then commit its disposition before issuing a permit."""
        self._live()
        _check(isinstance(operation, Operation), 'expected an operation')
        version = Version.parse(operation.binding.version)
        with self._store._transaction('ro') as db:
            _require_no_admission(db)
            seq, binding, decision, _ = _release(db, version)
            pending = _pending(db, seq)
            _check(decision not in _TERMINAL and pending and
                   operation == _operation(db, seq, binding, *pending[:2]), 'operation is not current')
            retry_at = pending[2]
            if retry_at is not None and time.time() < retry_at:
                return None
            generation = _generation(db)
        observation = self._read(inspect, operation)
        _check(isinstance(observation, Observation) and observation.operation == operation
               and isinstance(observation.result, Result), 'observation does not bind the current operation')
        digest = _digest(observation.evidence_sha256)
        result, delay = observation.result, observation.retry_at
        _check((result is Result.PENDING and _positive_id(delay) and delay > time.time()) or
               (result is not Result.PENDING and delay is None), 'invalid retry deadline')
        target, phase, _, dispatched, conflicted = pending
        _check(result is not Result.UNHEALTHY or phase == 'activate', 'unexpected unhealthy observation')
        with self._store._transaction() as db:
            self._store._validate(db)
            _require_no_admission(db)
            _check(_generation(db) == generation, 'decision changed during remote inspection')
            _audit(db, seq, result.value, target, phase, digest, delay)
            db.execute('UPDATE pending SET retry_at = ? WHERE release = ?', (delay, seq))
            if result is Result.PENDING:
                return None
            if result is Result.CONFLICT:
                db.execute('UPDATE pending SET conflict = 1 WHERE release = ?', (seq,))
                _failure(db, seq)
                return None
            if result in (Result.MATCH, Result.UNHEALTHY):
                state = {'stage': 'staged', 'activate': 'active', 'restore': 'restored'}[phase]
                if stopped_local:
                    _check(decision in ('forward', 'rollback') and phase == 'stage'
                           and (target == TARGET or target in NATIVE_TARGETS), 'invalid stopped local accounting')
                    # The receipt proves a committed private effect but absent
                    # source proof cannot satisfy the running stage checkpoint.
                    _audit(db, seq, 'receiver-retained' if target == TARGET else 'linux-native-retained',
                           target, phase, digest)
                    state = 'new'
                if phase == 'activate' and operation.target.irreversible:
                    db.execute('UPDATE releases SET forward_only = 1 WHERE seq = ?', (seq,))
                    if decision == 'rollback':
                        _failure(db, seq)  # discovered irreversible exposure while reconciling
                if result is Result.UNHEALTHY:
                    state = 'unhealthy'
                    _failure(db, seq)
                db.execute('UPDATE targets SET state = ? WHERE release = ? AND name = ?', (state, seq, target))
                db.execute('DELETE FROM pending WHERE release = ?', (seq,))
                return None
            stopped = decision == 'forward' or (decision == 'rollback' and phase != 'restore')
            known_exposure = phase == 'activate' and _target(
                db, seq, "state = 'unhealthy' AND name = ?", params=(target,)
            )
            if result is Result.QUIESCENT:
                # An affirmative no-effect proof is stronger than ABSENT, which
                # can rely only on provider idempotency while work is in flight.
                _check(stopped and not known_exposure and not conflicted,
                       'quiescence cannot resolve this operation')
                db.execute('DELETE FROM pending WHERE release = ?', (seq,))
                return None
            if stopped:
                # Never forget even a possibly issued operation on ABSENT. Only
                # positive MATCH/UNHEALTHY or QUIESCENT proof resolves the intent.
                return None
            if conflicted or known_exposure:
                # Do not overwrite unknown or previously observable provider state.
                db.execute('UPDATE pending SET conflict = 1 WHERE release = ?', (seq,))
                return None
            if phase == 'activate' and operation.target.irreversible:
                # Even if the worker now dies before sending, never assume recall is safe.
                db.execute('UPDATE releases SET forward_only = 1 WHERE seq = ?', (seq,))
            if not dispatched:
                db.execute('UPDATE pending SET dispatched = 1 WHERE release = ?', (seq,))
            _audit(db, seq, 'permit', target, phase, digest)
            return Permit(operation)

    def fail(self, version: Version, evidence_sha256: str, *, unsafe_to_restore: bool = False):
        """Stop rollout for a failed check; preserve unresolved intent for inspection."""
        self._live()
        _check(type(unsafe_to_restore) is bool, 'expected a restore safety decision')
        with self._store._transaction() as db:
            _require_no_admission(db)
            seq, _, decision, _ = _release(db, version)
            _check(decision not in _TERMINAL, 'release decision is already terminal')
            _audit(db, seq, 'unsafe-restore' if unsafe_to_restore else 'failure', digest=_digest(evidence_sha256))
            _failure(db, seq, force_forward=unsafe_to_restore)

    def resume_forward(self, version: Version, evidence_sha256: str):
        """Accept trusted proof that continuing the original immutable rollout is safe."""
        self._live()
        with self._store._transaction() as db:
            _require_no_admission(db)
            seq, _, decision, _ = _release(db, version)
            _check(decision == 'forward' and not _pending(db, seq) and
                   not _target(db, seq, "state = 'restored'"),
                   'forward continuation requires quiescence and no restored targets')
            db.execute("UPDATE releases SET decision = 'running' WHERE seq = ?", (seq,))
            _audit(db, seq, 'resume-forward', digest=_digest(evidence_sha256))

    def finish_rollback(self, version: Version, *, selections: Sequence = ()):
        """Close a failed release only after every exposed reversible target is restored.

        Pass every provisioned native selection so that one still naming the
        failed release is refused here, while its ordinary rollback can run.
        """
        self._live()
        for selected in selections:
            selected.require_rolled_back(self, version)
        with self._store._transaction() as db:
            _require_no_admission(db)
            seq, _, decision, forward = _release(db, version)
            _check(decision == 'rollback' and not forward and not _pending(db, seq) and
                   not _target(db, seq, "state IN ('active', 'unhealthy')"), 'rollback is incomplete or unsafe')
            db.execute("UPDATE releases SET decision = 'restored' WHERE seq = ?", (seq,))
            _audit(db, seq, 'restored')

    def complete(self, version: Version, observe: Callable[[Binding], bytes], has_record: Callable) -> Binding:
        """Reverify the whole release; atomically commit its decision and channel pointer."""
        self._live()
        with self._store._transaction('ro') as db:
            _require_no_admission(db)
            seq, binding, decision, _ = _release(db, version)
            if decision == 'complete':
                return binding  # historical duplicate; never rewrites the pointer
            _check(decision == 'running' and not _pending(db, seq) and
                   not _target(db, seq, "state != 'active'"), 'release does not have a healthy full rollout')
            generation = _generation(db)
            inventory, manifest = db.execute('SELECT inventory, manifest FROM releases WHERE seq = ?', (seq,)).fetchone()
        evidence = _document(self._read(observe, binding))
        # Candidate paths were checked against the authorized tree at admission. The
        # exact inventory and manifest bytes were committed with that admission.
        gate.validate(inventory, manifest, evidence, binding.manifest_sha256, binding.commit,
                      'completion', lambda _: True, lambda *args: self._read(has_record, *args),
                      released=_EVERY_TARGET)
        with self._store._transaction() as db:
            self._store._validate(db)
            _require_no_admission(db)
            _check(_generation(db) == generation and _release(db, version)[:3] == (seq, binding, 'running')
                   and not _pending(db, seq) and not _target(db, seq, "state != 'active'"),
                   'release changed during completion verification')
            db.execute("UPDATE releases SET decision = 'complete' WHERE seq = ?", (seq,))
            db.execute('INSERT INTO pointers VALUES (?, ?) ON CONFLICT(channel) DO UPDATE SET release=excluded.release',
                       (binding.channel, seq))
            _audit(db, seq, 'complete', digest=gate.sha(evidence))
        return binding


_BINDING = ('repository, release_id, publisher, version, channel, commit_oid, inventory_sha256, '
            'manifest_sha256, plan_sha256, android_code')
_DDL = (
    'CREATE TABLE configuration (repository INTEGER NOT NULL, authority TEXT PRIMARY KEY, generation INTEGER NOT NULL DEFAULT 0)',
    'CREATE TABLE admission (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), version TEXT NOT NULL, ticket TEXT NOT NULL)',
    '''CREATE TABLE releases (
        seq INTEGER PRIMARY KEY, repository INTEGER NOT NULL, release_id INTEGER NOT NULL UNIQUE,
        publisher INTEGER NOT NULL, version TEXT NOT NULL UNIQUE, channel TEXT NOT NULL,
        commit_oid TEXT NOT NULL, inventory_sha256 TEXT NOT NULL, manifest_sha256 TEXT NOT NULL,
        plan_sha256 TEXT NOT NULL, android_code INTEGER NOT NULL UNIQUE,
        predecessor TEXT REFERENCES releases(version), compatibility TEXT,
        inventory BLOB NOT NULL, manifest BLOB NOT NULL,
        decision TEXT NOT NULL DEFAULT 'running', forward_only INTEGER NOT NULL DEFAULT 0
    )''',
    """CREATE UNIQUE INDEX one_outstanding_release ON releases ((1))
        WHERE decision IN ('running', 'rollback', 'forward')""",
    '''CREATE TABLE targets (
        release INTEGER NOT NULL REFERENCES releases, name TEXT NOT NULL, position INTEGER NOT NULL,
        irreversible INTEGER NOT NULL, baseline TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'new',
        PRIMARY KEY (release, name), UNIQUE (release, position)
    )''',
    '''CREATE TABLE pending (
        release INTEGER PRIMARY KEY, target TEXT NOT NULL, phase TEXT NOT NULL,
        retry_at INTEGER, dispatched INTEGER NOT NULL DEFAULT 0, conflict INTEGER NOT NULL DEFAULT 0,
        FOREIGN KEY (release, target) REFERENCES targets(release, name)
    )''',
    '''CREATE TABLE audit (
        seq INTEGER PRIMARY KEY, release INTEGER NOT NULL REFERENCES releases, at INTEGER NOT NULL,
        event TEXT NOT NULL, target TEXT, phase TEXT, evidence_sha256 TEXT, retry_at INTEGER
    )''',
    'CREATE TABLE pointers (channel TEXT PRIMARY KEY, release INTEGER NOT NULL REFERENCES releases)',
) + tuple(
    f'CREATE TRIGGER generation_{table}_{event.lower()} AFTER {event} ON {table} '
    'BEGIN UPDATE configuration SET generation = generation + 1; END'
    for table in ('admission', 'releases', 'targets', 'pending', 'audit', 'pointers')
    for event in ('INSERT', 'UPDATE', 'DELETE')
)


def _schema(db):
    return tuple(db.execute(f'PRAGMA {name}').fetchone()[0] for name in ('application_id', 'user_version'))


def _require_no_admission(db):
    _check(not db.execute('SELECT 1 FROM admission').fetchone(), 'reconcile interrupted admission first')


def _generation(db):
    return db.execute('SELECT generation FROM configuration').fetchone()[0]


def _values(b):
    return (b.repository_id, b.release_id, b.publisher_id, b.version, b.channel, b.commit, b.inventory_sha256,
            b.manifest_sha256, b.plan_sha256, b.android_code)


def _release(db, version):
    _check(isinstance(version, Version), 'expected a parsed CalVer')
    row = db.execute(f'SELECT seq, {_BINDING}, decision, forward_only FROM releases WHERE version = ?',
                     (str(version),)).fetchone()
    _check(row is not None, 'release has not been admitted')
    return row[0], Binding(*row[1:-2]), row[-2], bool(row[-1])


def _pending(db, seq):
    return db.execute('SELECT target, phase, retry_at, dispatched, conflict FROM pending WHERE release = ?',
                      (seq,)).fetchone()


def _target(db, seq, condition, order='position', params=()):
    row = db.execute(f'SELECT name FROM targets WHERE release = ? AND ({condition}) ORDER BY {order} LIMIT 1',
                     (seq, *params)).fetchone()
    return row[0] if row else None


def _operation(db, seq, binding, name, phase):
    row = db.execute('SELECT irreversible, baseline FROM targets WHERE release = ? AND name = ?',
                     (seq, name)).fetchone()
    _check(row is not None, 'pending target missing from recovery plan')
    irreversible, baseline = row
    key = gate.sha(f'{binding.repository_id}:{binding.release_id}:{binding.manifest_sha256}:'
                   f'{binding.plan_sha256}:{name}:{phase}'.encode())
    return Operation(binding, Target(name, bool(irreversible), baseline), phase, key)


def _audit(db, seq, event, target=None, phase=None, digest=None, delay=None):
    db.execute('INSERT INTO audit (release, at, event, target, phase, evidence_sha256, retry_at) '
               'VALUES (?, ?, ?, ?, ?, ?, ?)', (seq, int(time.time()), event, target, phase, digest, delay))


def _failure(db, seq, *, force_forward=False):
    db.execute("UPDATE releases SET decision = CASE WHEN forward_only OR ? THEN 'forward' ELSE 'rollback' END, "
               'forward_only = forward_only OR ? WHERE seq = ?', (force_forward, force_forward, seq))


def _status(db, version):
    return _release_status(db, *_release(db, version))


def _head_version(text):
    try:
        version = Version.parse(text)
    except (TypeError, ValueError):
        raise Refused('invalid recovery head version') from None
    _check(str(version) == text, 'invalid recovery head version')
    return version


def _release_status(db, seq, binding, decision, forward):
    pending = _pending(db, seq)
    if pending:
        target, phase, retry_at, dispatched, conflict = pending
        _check(phase in ('stage', 'activate', 'restore') and (retry_at is None or _positive_id(retry_at))
               and dispatched in (0, 1) and conflict in (0, 1), 'invalid pending recovery state')
        if phase == 'stage':
            checkpoint = db.execute('SELECT state FROM targets WHERE release = ? AND name = ?',
                                    (seq, target)).fetchone()
            _check(checkpoint == ('new',), 'pending stage requires a new target')
    exposed = tuple(row[0] for row in db.execute(
        "SELECT name FROM targets WHERE release = ? AND state IN ('active', 'unhealthy') ORDER BY position", (seq,)))
    uncertain = (pending[0] if pending and pending[1] in ('activate', 'restore')
                 and (pending[2] is not None or pending[3] or pending[4]) else None)
    return Status(binding, decision, forward, exposed, uncertain,
                  _operation(db, seq, binding, *pending[:2]) if pending else None,
                  pending[2] if pending else None, bool(pending and pending[4]))
