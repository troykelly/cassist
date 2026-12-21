# SPDX-License-Identifier: Apache-2.0
"""Private Linux slot eligibility; no execution, authority producer, or checkpoint."""

from contextlib import ExitStack, contextmanager
import os
import secrets
import stat
import time
from typing import NamedTuple

from release.inventory import staged
from release.versions import Version
from . import native, selection, state
from .quarantine import _private
from .sealed import publish


_require = selection._require
_INTENT_LIMIT = 512


class _Scope(NamedTuple):
    root: str
    authority: str
    target: str
    channel: str
    version: str
    generation: int
    coordinator_generation: int
    lease: str
    selection_proof: str
    slot_key: str
    binary_sha256: str
    stage_match: str
    inode: tuple
    phase: str
    operation_key: str | None
    challenge: str
    expires_ns: int


def _identity(info):
    # Mode and ctime are checked against a live snapshot; chmod changes both.
    return (info.st_dev, info.st_ino, info.st_uid, info.st_gid, info.st_nlink,
            info.st_size, info.st_mtime_ns)


def _intent(local, request, info):
    # Fixed format and leaf; no authority token and no executable bytes.
    body = (f'native-eligibility-v1:{local.identity()}:{request.key}:{request.binary_sha256}:{request.evidence("match")}:'
            + ':'.join(map(str, _identity(info))) + '\n').encode('ascii')
    _require(len(body) <= _INTENT_LIMIT, 'native eligibility intent exceeds limit')
    return '.eligible-' + request.key, body


def _read_intent(local, name, expected, *, identity=None):
    stage = staged.Stage(local.root)
    try:
        info = stage.stat(name)
    except FileNotFoundError:
        return False
    _private(info, 0o400)
    _require(identity is None or (info.st_dev, info.st_ino) == identity, 'native eligibility intent replaced')
    with stage.file(name, _INTENT_LIMIT) as (stream, size):
        _require(size == len(expected) and stream.read(size) == expected, 'native eligibility intent mismatch')
        os.fsync(stream.fileno())
    _require(staged.fingerprint(info) == stage.files[name] == staged.fingerprint(stage.stat(name)),
             'native eligibility intent changed')
    return True


def _check_slot(local, request, fd, info):
    current = os.fstat(fd)
    named = os.stat(request.key, dir_fd=local.root, follow_symlinks=False)
    _private(current, stat.S_IMODE(info.st_mode))
    _private(named, stat.S_IMODE(info.st_mode))
    _require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and
             staged.fingerprint(info) == staged.fingerprint(current) == staged.fingerprint(named) and
             _identity(info) == _identity(current) == _identity(named), 'native eligibility slot changed')
    local._check_root()


def _verify_bytes(local, request, fd, info):
    os.lseek(fd, 0, os.SEEK_SET)
    with os.fdopen(fd, 'rb', buffering=0, closefd=False) as stream:
        native._consume_stream(stream, info.st_size, request)
        _require(not stream.read(1), 'native eligibility slot grew')
    _check_slot(local, request, fd, info)


@contextmanager
def _open_slot(local, request):
    info = os.stat(request.key, dir_fd=local.root, follow_symlinks=False)
    mode = stat.S_IMODE(info.st_mode)
    _require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and mode in (0o400, 0o500),
             'unsafe native eligibility slot metadata')
    _private(info, mode)
    fd = os.open(request.key, staged.LEAF | os.O_CLOEXEC, dir_fd=local.root)
    try:
        _check_slot(local, request, fd, info)
        name, body = _intent(local, request, info)
        recorded = _read_intent(local, name, body)
        _require(mode != 0o500 or recorded, 'unrecorded executable native slot')
        _verify_bytes(local, request, fd, info)
        os.fsync(fd)
        _check_slot(local, request, fd, info)
        os.fsync(local.root)
        yield fd, info, name, body, recorded
    finally:
        os.close(fd)


def _verify_retained(local, request):
    # Recognition is for private selection/rollback only, never a stage MATCH.
    with _open_slot(local, request):
        pass


def _phase(turn, coordinator, rec, request, seq, decision):
    head = turn.recovery_head()
    if head is None and decision == 'complete':
        _require(turn._store.current(rec.channel) == request.operation.binding,
                 'eligibility is not the published baseline')
        return 'baseline', None
    _require(isinstance(head, state.Status) and head.binding.channel == rec.channel,
             'eligibility requires a current delivery phase')
    if head.decision == 'running' and head.binding == request.operation.binding:
        phase = 'activate'
    else:
        _require(rec.decision == 'rollback' and head.decision == 'rollback' and not head.forward_only and
                 head.binding.version == rec.previous and decision == 'complete' and
                 turn._store.current(rec.channel) == request.operation.binding,
                 'eligibility is not the recorded rollback baseline')
        failed_seq, _, _, _ = state._release(coordinator, Version.parse(rec.previous))
        seq, phase = failed_seq, 'restore'
    pending = state._pending(coordinator, seq)
    _require(pending is not None and pending[:2] == (rec.target, phase) and not pending[3] and not pending[4]
             and (pending[2] is None or time.time() >= pending[2]) and head.pending is not None,
             'eligibility requires due undispatched intent')
    return phase, head.pending.key


def _with_eligible(selector, turn, *, authorize, consume):
    """Use a borrowed CLOEXEC read-only fd once, synchronously, under both locks.

    No default producer or consumer. The trusted verifier must authenticate the
    exact _Scope and maintain independent admission/quiescence through consume.
    A bare digest, the intent, or a callback that only compares caller input is
    not authority. Callbacks must not hold or close the borrowed descriptor.
    """
    _require(type(selector) is selection._Selection and type(turn) is state._Delivery and
             callable(authorize) and callable(consume), 'expected trusted native eligibility context')
    turn._live()
    with selector.slots._open() as local, ExitStack() as stack:
        with selector._open(turn, held=local) as (_, db), turn._store._transaction('ro') as coordinator:
            state._require_no_admission(coordinator)
            rec = selector._record(db, local, turn)

            def hold(root, request):
                nonlocal opened
                opened = stack.enter_context(_open_slot(root, request))

            opened = None
            seq, request, decision, _ = selection._slot(coordinator, local, rec.current, rec.target,
                                                        rec.channel, verify=hold)
            _require(request.key == rec.current_key, 'native eligibility selection changed')
            fd, info, name, body, recorded = opened
            phase, key = _phase(turn, coordinator, rec, request, seq, decision)
            _require(not (os.fstatvfs(fd).f_flag & os.ST_NOEXEC), 'native eligibility mount is noexec')
            scope = _Scope(rec.root, rec.authority, rec.target, rec.channel, rec.current, rec.generation,
                           state._generation(coordinator), selection._lease_pin(turn), rec.proof, request.key,
                           request.binary_sha256, request.evidence('match'), _identity(info), phase, key,
                           secrets.token_hex(32), time.monotonic_ns() + 30_000_000_000)

            def check_authority():
                _require(time.monotonic_ns() < scope.expires_ns and turn._read(authorize, scope) is True and
                         time.monotonic_ns() < scope.expires_ns, 'native eligibility not freshly authorized')

            check_authority()
            if not recorded:
                config = local.config
                identity = publish(local.root, name, lambda write: write(body),
                                   lambda: _check_slot(local, request, fd, info), size=len(body),
                                   reserve_bytes=config._reserve_bytes, reserve_inodes=config._reserve_inodes)
                _require(_read_intent(local, name, body, identity=identity), 'native eligibility intent missing')
            # Intent and directory must be durable before touching the held inode.
            os.fsync(local.root)
            check_authority()
            _check_slot(local, request, fd, info)
            _require(time.monotonic_ns() < scope.expires_ns, 'native eligibility expired')
            if stat.S_IMODE(info.st_mode) == 0o400:
                os.fchmod(fd, 0o500)
            final = os.fstat(fd)
            _private(final, 0o500)
            _require(_identity(final) == scope.inode, 'native eligibility inode changed')
            _verify_bytes(local, request, fd, final)
            os.fsync(fd)
            os.fsync(local.root)
        _require(_read_intent(local, name, body), 'native eligibility intent missing before handoff')
        _check_slot(local, request, fd, final)
        os.lseek(fd, 0, os.SEEK_SET)
        check_authority()
        _check_slot(local, request, fd, final)
        _require(time.monotonic_ns() < scope.expires_ns, 'native eligibility expired before handoff')
        return turn._read(consume, fd, scope)
