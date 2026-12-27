# SPDX-License-Identifier: Apache-2.0
"""Private offline native selection experiment, deliberately not a dispatcher.

Only a trusted, synchronous caller holding the release delivery and native
root leases may use this module. A digest names independent proof; it is not
proof of service quiescence or compatibility. No qualified producer of those
proofs or consumer of this record exists yet. Never use this as activation or
restore evidence, a launch path, or an authorization decision.
"""

from contextlib import closing, contextmanager, nullcontext
from dataclasses import asdict, dataclass
import json
import os
import secrets
import sqlite3
import stat
import time

from release.inventory import preflight as gate, staged
from release.versions import Version
from . import native, state

_DIR = '.selection'
_DB = 'selection.sqlite3'
_LIMIT = 64 * 1024
_APP = 0x43415350
_SCHEMA = '''CREATE TABLE selection (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), root TEXT NOT NULL,
    target TEXT NOT NULL, channel TEXT NOT NULL, generation INTEGER NOT NULL,
    authority TEXT NOT NULL, current TEXT NOT NULL, current_key TEXT NOT NULL,
    previous TEXT, previous_key TEXT, decision TEXT NOT NULL,
    proof TEXT NOT NULL)'''


@dataclass(frozen=True, slots=True)
class _Proof:
    """Trusted observation, scoped to one direction, record and release turn.

    quiescence/compatibility are externally verified evidence digests, not
    caller flags. The trusted producer must fence service admission through
    the complete write. Expiry alone cannot provide that fence.
    """

    root: str
    target: str
    channel: str
    generation: int
    coordinator_generation: int
    lease: str
    before: str
    after: str
    direction: str
    quiescence: str
    compatibility: str
    expires: int

    def pin(self):
        return gate.sha(json.dumps(asdict(self), sort_keys=True, separators=(',', ':')).encode('ascii'))


@dataclass(frozen=True, slots=True)
class _RepairProof:
    """Fresh repair authorization bound to the failed activation's no-effect receipt."""

    selection: _Proof
    activation_key: str
    no_effect: str

    def pin(self):
        return gate.sha(f'native-no-effect-v1:{self.selection.pin()}:{self.activation_key}:{self.no_effect}'.encode('ascii'))


@dataclass(frozen=True, slots=True)
class _Record:
    root: str
    target: str
    channel: str
    generation: int
    authority: str
    current: str
    current_key: str
    previous: str | None
    previous_key: str | None
    decision: str
    proof: str


def _require(proof, message):
    if not proof:
        raise gate.Invalid(message)


def _digest(value):
    return gate.match(gate.HEX, value)


def _authority(turn):
    repository, authority = turn._store._config
    return gate.sha(f'{repository}:{authority}'.encode('ascii'))


def _lease_pin(turn):
    turn._live()
    if not hasattr(turn, '_selection_nonce'):
        turn._selection_nonce = secrets.token_hex(32)
    return turn._selection_nonce


def _slot(db, local, version, target, channel, *, verify):
    """Derive the slot from admitted immutable bytes and actual stage checkpoint."""
    seq, binding, decision, forward = state._release(db, Version.parse(version))
    _require(binding.channel == channel and target in native.TARGETS, 'selection scope mismatch')
    manifest, = db.execute('SELECT manifest FROM releases WHERE seq = ?', (seq,)).fetchone()
    _require(gate.sha(manifest) == binding.manifest_sha256, 'selection manifest mismatch')
    op = state._operation(db, seq, binding, target, 'stage')
    request = native._Request(op, gate.decode(manifest, 'manifest')['targets'][target]['artifacts']['binary'])
    row = db.execute('SELECT state FROM targets WHERE release = ? AND name = ?', (seq, target)).fetchone()
    _require(row in (('staged',), ('active',), ('unhealthy',), ('restored',)), 'slot lacks staged checkpoint')
    roots = db.execute('SELECT evidence_sha256 FROM audit WHERE release=? AND event=?',
                       (seq, f'{target}-sink')).fetchall()
    _require(roots == [(local.identity(),)], 'slot root binding mismatch')
    witness = db.execute("SELECT 1 FROM audit WHERE release=? AND target=? AND phase='stage' AND event='match' AND evidence_sha256=? LIMIT 1",
                         (seq, target, request.evidence('match'))).fetchone()
    _require(witness is not None, 'slot lacks exact stage observation')
    verify(local, request)
    return seq, request, decision, forward


def _published(db, channel):
    row = db.execute('SELECT r.seq, r.version FROM pointers p JOIN releases r ON r.seq=p.release WHERE p.channel=?',
                     (channel,)).fetchone()
    _require(row is not None, 'channel has no published release')
    return row


def _require_unheld(db, published, target, channel, *, failed=None):
    """Prove from the coordinator that no release after `published` holds the target.

    Each later release of this channel must be restored after exposure,
    positively quiescent after an issued or observed activation, or never
    issued one. `failed` is the one release the caller is rolling back now.
    Anything else is uncertain and refuses. A digest here is still only a
    trusted observer's report, not a fresh look at the host.
    """
    seen = {}
    for release, phase, event in db.execute(
            "SELECT release, phase, event FROM audit WHERE target=? AND release>? "
            "AND phase IN ('activate', 'restore') ORDER BY seq", (target, published)):
        issued, exposed, _ = seen.get(release, (False, False, None))
        seen[release] = (issued or event != 'intent',
                         exposed or phase == 'restore' or event in ('match', 'unhealthy'), (phase, event))
    for seq, decision, condition in db.execute(
            'SELECT r.seq, r.decision, t.state FROM releases r JOIN targets t ON t.release=r.seq '
            'WHERE t.name=? AND r.channel=? AND r.seq>? ORDER BY r.seq', (target, channel, published)):
        if seq == failed:
            continue
        issued, exposed, last = seen.get(seq, (False, False, None))
        if exposed:
            proven = (decision, condition, last) == ('restored', 'restored', ('restore', 'match'))
        elif issued:
            # QUIESCENT cleared the intent and excludes a late write. Whatever
            # was decided later, another activation records a new intent first.
            proven = (condition, last) == ('staged', ('activate', 'quiescent'))
        else:
            # An eligibility handoff can precede its permit. It needs the slot
            # selected, and a selected release is only left through rollback or
            # a terminal decision, so an open rollback/forward stays uncertain.
            proven = decision in ('restored', 'superseded', 'running') and condition in ('new', 'staged')
        _require(proven, 'a later release may still hold the selected target')


def _private_file(parent, name):
    s = os.stat(name, dir_fd=parent, follow_symlinks=False)
    _require(stat.S_ISREG(s.st_mode) and s.st_uid == os.geteuid() and s.st_nlink == 1 and
             stat.S_IMODE(s.st_mode) == 0o600 and 0 <= s.st_size <= _LIMIT,
             'unsafe selection storage')
    return s


class _Selection:
    """Single bounded row, no historical log, no executable selector.

    Explicit provisioning only into a pre-existing empty private child of the
    pinned native root. Once initialized, missing or interrupted provisioning
    is a refusal, never an implicit reset. Directory must be protected from
    non-cooperating writers and stale disk images. The SQLite rollback journal
    is private, bounded by the page budget, and recovered by SQLite itself.
    """

    def __init__(self, slots):
        _require(type(slots) is native.NativeSlots, 'expected native slots')
        self.slots = slots

    @contextmanager
    def _open(self, turn, *, provision=None, expires=None, held=None):
        _require(type(turn) is state._Delivery, 'expected live delivery turn')
        turn._live()
        with (self.slots._open() if held is None else nullcontext(held)) as local:
            child = os.open(_DIR, staged.DIRECTORY, dir_fd=local.root)
            try:
                s = os.fstat(child)
                _require(s.st_uid == os.geteuid() and stat.S_IMODE(s.st_mode) == 0o700 and
                         s.st_dev == os.fstat(local.root).st_dev, 'unsafe selection directory')
                # No caller-supplied DB/file leaf and no traversal. SQLite uses
                # the child descriptor through trusted Linux procfs. The VFS
                # may canonicalize this into a pathname, so the tree must stay
                # protected and stationary; these checks are not sandboxing.
                with os.scandir(child) as entries:
                    names = set()
                    for entry in entries:
                        _require(entry.name in (_DB, _DB + '-journal'), 'foreign selection entry')
                        names.add(entry.name)
                        _private_file(child, entry.name)
                if provision is not None:
                    _require(not names, 'selection storage already exists')
                    provision(local)
                    fd = os.open(_DB, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=child)
                    os.close(fd)
                else:
                    _require(_DB in names, 'selection storage missing')
                original = _private_file(child, _DB)
                uri = f'file:/proc/self/fd/{child}/{_DB}?mode=rw'
                with closing(sqlite3.connect(uri, uri=True, timeout=0, isolation_level=None)) as db:
                    db.execute('PRAGMA trusted_schema=OFF')
                    db.execute('PRAGMA synchronous=EXTRA')
                    if provision is not None:
                        db.execute('PRAGMA page_size=4096')
                    _require(db.execute('PRAGMA journal_mode').fetchone() == ('delete',), 'selection requires rollback journal')
                    _require(db.execute('PRAGMA page_size').fetchone() == (4096,), 'selection page size mismatch')
                    _require(db.execute('PRAGMA max_page_count=4').fetchone() == (4,), 'selection database too large')
                    db.execute('BEGIN IMMEDIATE')
                    try:
                        yield local, db
                        turn._live()
                        local._check_root()
                        _require(os.path.samestat(s, os.stat(_DIR, dir_fd=local.root, follow_symlinks=False)) and
                                 os.path.samestat(original, _private_file(child, _DB)), 'selection storage replaced')
                        _require(expires is None or int(time.time()) < expires, 'selection proof expired before commit')
                        db.commit()
                        os.fsync(child)
                        local._check_root()
                        os.fsync(local.root)
                    except BaseException:
                        db.rollback()
                        raise
            finally:
                os.close(child)

    @staticmethod
    def _record(db, local, turn):
        _require(db.execute('PRAGMA application_id').fetchone() == (_APP,) and
                 db.execute('PRAGMA user_version').fetchone() == (1,), 'selection schema mismatch')
        _require(db.execute('SELECT name, sql FROM sqlite_schema').fetchall() == [('selection', _SCHEMA)],
                 'selection schema changed')
        rows = db.execute('SELECT * FROM selection').fetchmany(2)
        _require(len(rows) == 1 and rows[0][0] == 1, 'invalid selection row')
        result = _Record(*rows[0][1:])
        _require(result.root == local.identity() and result.authority == _authority(turn) and result.target in native.TARGETS and
                 result.channel in gate.ENVIRONMENTS and type(result.generation) is int and 0 <= result.generation < (1 << 63)-1 and
                 result.decision in ('initial', 'select', 'rollback', 'repair') and _digest(result.proof), 'invalid selection binding')
        for version in (result.current, result.previous):
            if version is not None:
                _require(isinstance(version, str) and len(version) <= 80 and Version.parse(version).channel == result.channel,
                         'invalid selection version')
        _require(result.current is not None and _digest(result.current_key) and
                 ((result.generation == 0 and result.previous is None and result.previous_key is None and result.decision == 'initial') or
                 (result.generation > 0 and result.previous is not None and _digest(result.previous_key) and
                  result.current != result.previous and result.current_key != result.previous_key and result.decision != 'initial')),
                 'invalid selection history')
        return result

    @staticmethod
    def _proof(proof, *, turn, local, coordinator, target, channel, generation, before, after, direction):
        now = int(time.time())
        _require(type(proof) is _Proof and all(_digest(p) and p != '0'*64 for p in (proof.quiescence, proof.compatibility)) and
                 type(proof.expires) is int and now < proof.expires <= now + 60 and
                 (proof.root, proof.target, proof.channel, proof.generation, proof.coordinator_generation, proof.lease,
                  proof.before, proof.after, proof.direction) == (local.identity(), target, channel, generation,
                  state._generation(coordinator), _lease_pin(turn), before, after, direction), 'stale or unscoped selection proof')

    def initialize(self, turn, version, target, channel, proof):
        # Only explicit private baseline provisioning. No launchable pointer;
        # caller must independently know the baseline selection is appropriate.
        key = None

        def validate(local):
            nonlocal key
            with turn._store._transaction('ro') as coordinator:
                state._require_no_admission(coordinator)
                _, request, decision, _ = _slot(coordinator, local, version, target, channel,
                                                verify=native._LocalSlots._verify)
                key = request.key
                pointer = turn._store.current(channel)
                _require(decision == 'complete' and pointer == request.operation.binding,
                         'initial selection requires current completed baseline')
                self._proof(proof, turn=turn, local=local, coordinator=coordinator, target=target, channel=channel,
                            generation=0, before='', after=version, direction='initial')
        with self._open(turn, provision=validate, expires=proof.expires if type(proof) is _Proof else None) as (local, db):
            db.execute(_SCHEMA)
            db.execute(f'PRAGMA application_id={_APP}')
            db.execute('PRAGMA user_version=1')
            db.execute('INSERT INTO selection VALUES (1,?,?,?,?,?,?,?,?,?,?,?)',
                       (local.identity(), target, channel, 0, _authority(turn), version, key, None, None, 'initial', proof.pin()))
            return self._record(db, local, turn)

    def inspect(self, turn):
        # Never infer a release checkpoint from this row; prove both staged
        # bytes independently before returning the private selection record.
        from .eligibility import _verify_retained

        with self._open(turn) as (local, db), turn._store._transaction('ro') as coordinator:
            state._require_no_admission(coordinator)
            rec = self._record(db, local, turn)
            for version, key in ((rec.current, rec.current_key), (rec.previous, rec.previous_key)):
                if version is not None:
                    _, request, _, _ = _slot(coordinator, local, version, rec.target, rec.channel,
                                             verify=_verify_retained)
                    _require(request.key == key, 'selection slot binding changed')
            return rec

    def repair_no_effect(self, turn, approval):
        """Repoint the private record after terminal, positively unexposed activation.

        The old audit belongs to the immutable activation, not this delivery
        lease. The trusted caller must independently authorize the exact repair
        under a fresh lease and fence; neither the audit nor published baseline
        proves any service is running, healthy or safe to launch.
        """
        from .eligibility import _verify_retained

        _require(type(approval) is _RepairProof and type(approval.selection) is _Proof and
                 _digest(approval.activation_key) and _digest(approval.no_effect) and approval.no_effect != '0'*64,
                 'expected independent no-effect repair proof')
        proof = approval.selection
        with self._open(turn, expires=proof.expires) as (local, db), turn._store._transaction('ro') as coordinator:
            state._require_no_admission(coordinator)
            rec = self._record(db, local, turn)
            _require(rec.decision == 'select' and rec.previous is not None and
                     proof.before == rec.current and proof.after == rec.previous, 'no-effect repair CAS mismatch')
            self._proof(proof, turn=turn, local=local, coordinator=coordinator, target=rec.target, channel=rec.channel,
                        generation=rec.generation, before=rec.current, after=rec.previous, direction='repair')
            _require(turn.recovery_head() is None, 'no-effect repair requires an idle coordinator')
            seq, failed, decision, forward = _slot(coordinator, local, rec.current, rec.target, rec.channel,
                                                   verify=_verify_retained)
            activation = state._operation(coordinator, seq, failed.operation.binding, rec.target, 'activate')
            target_state = coordinator.execute('SELECT state FROM targets WHERE release=? AND name=?',
                                               (seq, rec.target)).fetchone()
            _require(decision == 'restored' and not forward and not activation.target.irreversible and
                     target_state == ('staged',) and failed.key == rec.current_key and
                     activation.key == approval.activation_key, 'no-effect repair requires a terminal staged activation')
            # Audit is history, not authority. Bind the last observation to the
            # last exact activation intent of this immutable release and target.
            intent = coordinator.execute("SELECT max(seq) FROM audit WHERE release=? AND target=? "
                                         "AND phase='activate' AND event='intent'", (seq, rec.target)).fetchone()[0]
            witness = coordinator.execute("SELECT event, evidence_sha256 FROM audit WHERE release=? AND target=? "
                                          "AND phase='activate' AND seq>? ORDER BY seq DESC LIMIT 1",
                                          (seq, rec.target, intent)).fetchone()
            exposure = coordinator.execute("SELECT 1 FROM audit WHERE release=? AND target=? AND "
                                           "((phase='activate' AND event IN ('match', 'unhealthy')) OR phase='restore') LIMIT 1",
                                           (seq, rec.target)).fetchone()
            _require(intent is not None and witness == (state.Result.QUIESCENT.value, approval.no_effect) and
                     exposure is None, 'no-effect repair lacks exact activation quiescence')
            _, retained, prior_decision, _ = _slot(coordinator, local, rec.previous, rec.target, rec.channel,
                                                   verify=_verify_retained)
            _require(prior_decision == 'complete' and retained.key == rec.previous_key and
                     turn._store.current(rec.channel) == retained.operation.binding,
                     'no-effect repair requires exact published prior slot')
            return self._swap(db, local, turn, retained, proof, approval.pin())

    def repair_baseline(self, turn, proof):
        """Repoint a stranded private record to the channel's published release.

        Needed when a failed release was restored but the selection never
        moved, or an older version moved it to an unpublished release. Uses
        the coordinator's durable evidence, a fresh proof and compare-and-set.
        Repeating it once the record is right verifies and changes nothing.
        It never launches, checkpoints or proves anything about a service.
        """
        from .eligibility import _verify_retained

        _require(type(proof) is _Proof and proof.direction == 'repair', 'expected independent baseline repair proof')
        with self._open(turn, expires=proof.expires) as (local, db), turn._store._transaction('ro') as coordinator:
            state._require_no_admission(coordinator)
            rec = self._record(db, local, turn)
            published, version = _published(coordinator, rec.channel)
            _require(proof.after == version, 'baseline repair must name the published release')
            seq, request, decision, _ = _slot(coordinator, local, version, rec.target, rec.channel,
                                              verify=_verify_retained)
            _require(seq == published and decision == 'complete', 'published release is not complete')
            if rec.current == version:
                _require(request.key == rec.current_key, 'selection slot binding changed')
                return rec
            _require(proof.before == rec.current, 'baseline repair CAS mismatch')
            self._proof(proof, turn=turn, local=local, coordinator=coordinator, target=rec.target, channel=rec.channel,
                        generation=rec.generation, before=rec.current, after=version, direction='repair')
            old_seq, old, old_decision, _ = _slot(coordinator, local, rec.current, rec.target, rec.channel,
                                                  verify=_verify_retained)
            _require(old.key == rec.current_key, 'selection slot binding changed')
            _require(old_decision == 'restored' or old_seq < published,
                     'baseline repair requires a restored or outdated selection')
            head = turn.recovery_head()
            if self._misdirected(rec, head, version):
                # Finish the interrupted rollback, not a new selection: keep the
                # failed release as `previous`, which the restore handoff binds.
                failed, _, _, _ = _slot(coordinator, local, rec.previous, rec.target, rec.channel,
                                        verify=_verify_retained)
                pending = state._pending(coordinator, failed)
                # An unresolved activation may have been handed off before its
                # permit was recorded, so only an undispatched restore is safe.
                _require(pending is None or pending[0] != rec.target or
                         (pending[1] == 'restore' and not pending[3] and not pending[4] and
                          (pending[2] is None or time.time() >= pending[2])),
                         'baseline repair requires a resolved activation and undispatched restore')
                _require_unheld(coordinator, published, rec.target, rec.channel, failed=failed)
                db.execute("UPDATE selection SET generation=generation+1,current=?,current_key=?,decision='rollback',"
                           'proof=? WHERE singleton=1', (version, request.key, proof.pin()))
                return self._record(db, local, turn)
            _require_unheld(coordinator, published, rec.target, rec.channel)
            return self._swap(db, local, turn, request, proof, proof.pin())

    @staticmethod
    def _misdirected(rec, head, published):
        """An unfinished rollback of `head` was recorded, but not to the published release."""
        return (rec.decision == 'rollback' and rec.current != published and isinstance(head, state.Status) and
                head.binding.version == rec.previous and head.decision == 'rollback')

    def require_rolled_back(self, turn, version):
        """Refuse to close a failed release that this record still depends on. Read only."""
        with self._open(turn) as (local, db), turn._store._transaction('ro') as coordinator:
            rec = self._record(db, local, turn)
            _, published = _published(coordinator, rec.channel)
            _require(rec.current != str(version) and not
                     (rec.previous == str(version) and self._misdirected(rec, turn.recovery_head(), published)),
                     'selection has not rolled back to the published release')

    def _swap(self, db, local, turn, request, proof, pin):
        db.execute('UPDATE selection SET generation=generation+1,previous=current,previous_key=current_key,'
                   'current=?,current_key=?,decision=?,proof=? WHERE singleton=1',
                   (proof.after, request.key, proof.direction, pin))
        return self._record(db, local, turn)

    def change(self, turn, proof):
        from .eligibility import _verify_retained

        _require(type(proof) is _Proof, 'expected independent selection proof')
        with self._open(turn, expires=proof.expires) as (local, db), turn._store._transaction('ro') as coordinator:
            state._require_no_admission(coordinator)
            rec = self._record(db, local, turn)
            _require(proof.direction in ('select', 'rollback') and
                     proof.before == rec.current and proof.after != rec.current, 'selection CAS mismatch')
            old_seq, old_request, old_decision, old_forward = _slot(coordinator, local, rec.current, rec.target,
                                                                    rec.channel, verify=_verify_retained)
            _require(old_request.key == rec.current_key, 'selection slot binding changed')
            new_seq, new_request, new_decision, new_forward = _slot(coordinator, local, proof.after, rec.target,
                                                                    rec.channel, verify=_verify_retained)
            published, _ = _published(coordinator, rec.channel)
            if proof.direction == 'rollback':
                _require(rec.decision == 'select' and old_decision == 'rollback' and not old_forward,
                         'rollback requires a selected release that is rolling back')
                # `previous` is normally the published release. A record made
                # before this rule can name a restored one; never return to it.
                _require(new_seq == published and new_decision == 'complete' and
                         (proof.after != rec.previous or new_request.key == rec.previous_key),
                         'rollback is not bound to the published release')
                _require_unheld(coordinator, published, rec.target, rec.channel, failed=old_seq)
            else:
                pending = state._pending(coordinator, new_seq)
                _require(Version.parse(rec.current) < Version.parse(proof.after) and new_decision == 'running' and
                         pending is not None and pending[:2] == (rec.target, 'activate') and not pending[4] and
                         (pending[2] is None or time.time() >= pending[2]),
                         'selection requires newer current activation intent')
                # Forward-only is never cleared and a failed forward-only release
                # cannot enter rollback, so nothing can return to the slot that
                # it replaces. That also frees a stranded or misdirected row.
                _require((old_seq == published and old_decision == 'complete') or new_forward,
                         'selection must replace the published release')
            self._proof(proof, turn=turn, local=local, coordinator=coordinator, target=rec.target, channel=rec.channel,
                        generation=rec.generation, before=rec.current, after=proof.after, direction=proof.direction)
            return self._swap(db, local, turn, new_request, proof, proof.pin())
