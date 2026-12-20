# SPDX-License-Identifier: Apache-2.0
"""Private local receiver staging. No provider, execution, activation, or restore."""

from contextlib import contextmanager
from dataclasses import asdict, dataclass
from enum import Enum
import fcntl
import hashlib
import json
import os
from pathlib import Path
import stat
from typing import TYPE_CHECKING

from release.inventory import preflight as gate, staged
from .sealed import publish, source_size

if TYPE_CHECKING:
    from .state import Operation

TARGET = 'cast-receiver'
_CODE = 'artifacts.cast-receiver.receiver-code'
_PLAN = 'infrastructure_plans.cast-receiver.receiver-registration'
_RECEIPT = 'receipt.json'
_MAX_CODE = 16 * 1024 * 1024
_MAX_PLAN = 1024 * 1024
_MAGIC = b'cassist-receiver-slot:1\n'
_RESERVE_BYTES = 1024 * 1024
_RESERVE_INODES = 1


class StageDispatch(Enum):
    SUBMITTED = 'submitted'  # write returned, intent still open
    NO_DISPATCH = 'no-dispatch'  # inspect coordinator status for checkpoint/failure


@dataclass(frozen=True, slots=True)
class _StageRequest:
    operation: 'Operation'
    code_sha256: str
    plan_sha256: str

    def receipt(self):
        operation = self.operation
        scope = gate.sha(json.dumps(asdict(operation), sort_keys=True, separators=(',', ':')).encode('ascii'))
        return json.dumps({'schema': 1, 'scope_sha256': scope, 'code_sha256': self.code_sha256,
                           'plan_sha256': self.plan_sha256}, sort_keys=True, separators=(',', ':')).encode('ascii')


def _private(info, mode):
    gate.require(info.st_uid == os.geteuid() and stat.S_IMODE(info.st_mode) == mode,
                 'quarantine permissions or owner invalid')


@contextmanager
def _directory(parent, name, mode):
    fd = os.open(name, staged.DIRECTORY, dir_fd=parent)
    try:
        _private(os.fstat(fd), mode)
        yield fd
    finally:
        os.close(fd)


def _present(parent, name):
    try:
        os.stat(name, dir_fd=parent, follow_symlinks=False)
    except FileNotFoundError:
        return False
    return True


class ReceiverQuarantine:
    """Typed local stage adapter, called only within the coordinator's live lease."""

    def __init__(self, directory: Path):
        self._path = Path(directory).absolute()

    @contextmanager
    def _open(self):
        with staged.open_stage(self._path) as root:
            _private(os.fstat(root), 0o700)
            # Serialize cooperating callers even if they accidentally share this
            # quarantine root across Store objects. No lock file to replace.
            fcntl.flock(root, fcntl.LOCK_EX | fcntl.LOCK_NB)
            yield _LocalStage(root, self._path)


@contextmanager
def _open_source(path: Path):
    with staged.open_stage(path) as fd:
        info = os.fstat(fd)
        mode = stat.S_IMODE(info.st_mode)
        gate.require(mode in (0o500, 0o700), 'receiver source permissions invalid')
        _private(info, mode)
        yield _Source(path, fd)


class _Source:
    def __init__(self, path: Path, fd: int):
        self.path = path
        self.stage = staged.Stage(fd)
        info = os.fstat(fd)
        self.identity = gate.sha(f'local-receiver-source:{info.st_dev}:{info.st_ino}'.encode('ascii'))

    def verify(self, request: _StageRequest, buffer, *, write=None):
        # Verify the exact descriptors whenever we assert MATCH, not merely
        # the digest embedded in the receipt. Never copy or interpret the plan.
        self.stage.payload(_PLAN, request.plan_sha256, _MAX_PLAN, buffer)
        self.stage.payload(_CODE, request.code_sha256, _MAX_CODE, buffer, write=write)

    def check_current(self):
        stage = self.stage
        gate.require(stage.root == staged.fingerprint(os.fstat(stage.fd)), 'source stage changed during dispatch')
        for name, identity in stage.files.items():
            gate.require(staged.fingerprint(stage.stat(name)) == identity, 'source payload changed before commit')
        with staged.open_stage(self.path) as current:
            gate.require(stage.root == staged.fingerprint(os.fstat(current)), 'source stage replaced')


class _LocalStage:
    def __init__(self, root, path):
        self._root = root
        self._path = path

    def identity(self):
        info = os.fstat(self._root)
        return gate.sha(f'local-receiver-quarantine:{info.st_dev}:{info.st_ino}'.encode('ascii'))

    def _check_root(self):
        with staged.open_stage(self._path) as current:
            info = os.fstat(current)
            held = os.fstat(self._root)
            _private(info, 0o700)
            gate.require((info.st_dev, info.st_ino) == (held.st_dev, held.st_ino),
                         'quarantine root replaced')

    def _sealed(self, key, request, receipt, buffer, info, *, identity=None):
        _private(info, 0o400)
        if identity is not None:
            gate.require((info.st_dev, info.st_ino) == identity, 'quarantine slot inode changed')
        stage = staged.Stage(self._root)
        prefix = _MAGIC + receipt
        digest = hashlib.sha256()
        with stage.file(key, len(prefix) + _MAX_CODE) as (stream, size):
            gate.require(stream.read(len(prefix)) == prefix, 'quarantine receipt mismatch')
            remaining = size - len(prefix)
            while remaining:
                count = stream.readinto(buffer[:remaining])
                gate.require(count, 'short quarantine code')
                digest.update(buffer[:count])
                remaining -= count
            gate.require(digest.hexdigest() == request.code_sha256, 'quarantine code digest mismatch')
            os.fsync(stream.fileno())
        gate.require(stage.files[key] == staged.fingerprint(info)
                     == staged.fingerprint(stage.stat(key)), 'quarantine slot changed')

    def _legacy(self, key, request, receipt, buffer, info):
        # A committed legacy directory plus legacy work for the same operation
        # is ambiguous. Neither path may be touched by this adapter.
        gate.require(not _present(self._root, '.work-' + key), 'ambiguous quarantine entry')
        with _directory(self._root, key, 0o500) as fd:
            stage = staged.Stage(fd)
            gate.require(stage.root == staged.fingerprint(info), 'quarantine directory changed')
            leaves = {name: staged.fingerprint(stage.stat(name)) for name in (_CODE, _RECEIPT)}
            for name in leaves:
                _private(stage.stat(name), 0o400)
            gate.require(stage.document(_RECEIPT, len(receipt)) == receipt, 'quarantine receipt mismatch')
            stage.payload(_CODE, request.code_sha256, _MAX_CODE, buffer)
            stage.finish()
            gate.require(stage.files == leaves and stage.root == staged.fingerprint(
                os.stat(key, dir_fd=self._root, follow_symlinks=False)), 'quarantine directory changed')

    def inspect(self, request: _StageRequest, source: _Source | None, *, stopped: bool):
        """Read the receipt, retained code and exact source independently of submit."""
        from .state import Observation, Result

        op = request.operation
        receipt = request.receipt()
        key = op.key
        buffer = memoryview(bytearray(staged.CHUNK_BYTES))
        try:
            self._check_root()
            if not _present(self._root, key):
                # This local adapter cannot write after returning, dying, or
                # releasing its lock. Legacy work is inert and preserved.
                result = Result.QUIESCENT if stopped else Result.ABSENT
                return Observation(op, result, gate.sha(result.value.encode() + b':' + receipt))
            info = os.stat(key, dir_fd=self._root, follow_symlinks=False)
            if stat.S_ISDIR(info.st_mode):
                self._legacy(key, request, receipt, buffer, info)
            else:
                gate.require(stat.S_ISREG(info.st_mode), 'invalid quarantine entry')
                self._sealed(key, request, receipt, buffer, info)
            self._check_root()
            # A process could have died before syncing the parent entry.
            os.fsync(self._root)
        except (gate.Invalid, FileNotFoundError, NotADirectoryError):
            return Observation(op, Result.CONFLICT, gate.sha(b'conflict:' + receipt))
        # Bad or unavailable source is independently retryable with the same
        # binding. It is not proof that the immutable committed copy conflicts.
        if not stopped:
            gate.require(source is not None, 'running stage requires exact source')
            source.verify(request, buffer)
            source.check_current()
        return Observation(op, Result.MATCH, gate.sha(receipt))

    def submit(self, request: _StageRequest, source: _Source):
        key = request.operation.key
        gate.require(not _present(self._root, key), 'quarantine already has a committed entry')
        receipt = request.receipt()
        prefix = _MAGIC + receipt
        size = source_size(source.stage, _CODE, _MAX_CODE)
        buffer = memoryview(bytearray(staged.CHUNK_BYTES))

        def populate(write):
            write(prefix)
            source.verify(request, buffer, write=write)
            source.check_current()

        def before_link():
            source.check_current()
            self._check_root()

        identity = publish(self._root, key, populate, before_link, size=len(prefix) + size,
                           reserve_bytes=_RESERVE_BYTES, reserve_inodes=_RESERVE_INODES)
        info = os.stat(key, dir_fd=self._root, follow_symlinks=False)
        self._sealed(key, request, receipt, buffer, info, identity=identity)
        self._check_root()
        os.fsync(self._root)
