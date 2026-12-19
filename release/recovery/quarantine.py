# SPDX-License-Identifier: Apache-2.0
"""Private local receiver staging. No provider, execution, activation, or restore."""

from contextlib import contextmanager
from dataclasses import asdict, dataclass
from enum import Enum
import fcntl
import json
import os
from pathlib import Path
import stat
from typing import TYPE_CHECKING

from release.inventory import preflight as gate, staged

if TYPE_CHECKING:
    from .state import Operation

TARGET = 'cast-receiver'
_CODE = 'artifacts.cast-receiver.receiver-code'
_PLAN = 'infrastructure_plans.cast-receiver.receiver-registration'
_RECEIPT = 'receipt.json'
_MAX_CODE = 16 * 1024 * 1024
_MAX_PLAN = 1024 * 1024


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


@contextmanager
def _output(parent, name):
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
    fd = os.open(name, flags, 0o600, dir_fd=parent)
    try:
        def write(blob):
            rest = memoryview(blob)
            while rest:
                count = os.write(fd, rest)
                if not count:
                    raise OSError('short quarantine write')
                rest = rest[count:]
        yield write
        os.fchmod(fd, 0o400)
        os.fsync(fd)
    finally:
        os.close(fd)


def _remove_interrupted(parent, name):
    """Remove the exact uncommitted work slot, never an unrelated tree."""
    fd = os.open(name, staged.DIRECTORY, dir_fd=parent)
    try:
        info = os.fstat(fd)
        gate.require(stat.S_IMODE(info.st_mode) in (0o500, 0o700), 'invalid interrupted directory')
        _private(info, stat.S_IMODE(info.st_mode))
        with os.scandir(fd) as entries:
            for entry in entries:
                info = entry.stat(follow_symlinks=False)
                gate.require(entry.name in (_CODE, _RECEIPT) and stat.S_ISREG(info.st_mode)
                             and info.st_nlink == 1 and stat.S_IMODE(info.st_mode) in (0o400, 0o600),
                             'unexpected interrupted quarantine entry')
                _private(info, stat.S_IMODE(info.st_mode))
        os.fchmod(fd, 0o700)
        for entry in (_CODE, _RECEIPT):
            if _present(fd, entry):
                os.unlink(entry, dir_fd=fd)
    finally:
        os.close(fd)
    os.rmdir(name, dir_fd=parent)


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
            yield _LocalStage(root)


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
    def __init__(self, root):
        self._root = root

    def identity(self):
        info = os.fstat(self._root)
        return gate.sha(f'local-receiver-quarantine:{info.st_dev}:{info.st_ino}'.encode('ascii'))

    @staticmethod
    def _work(request):
        return '.work-' + request.operation.key

    def inspect(self, request: _StageRequest, source: _Source | None, *, stopped: bool):
        """Read the receipt, retained code and exact source independently of submit."""
        from .state import Observation, Result

        op = request.operation
        receipt = request.receipt()
        key = op.key
        buffer = memoryview(bytearray(staged.CHUNK_BYTES))
        try:
            if not _present(self._root, key):
                # This local adapter cannot write after returning, dying, or
                # releasing its lock. An uncommitted work slot is not exposure.
                result = Result.QUIESCENT if stopped else Result.ABSENT
                return Observation(op, result, gate.sha(result.value.encode() + b':' + receipt))
            gate.require(not _present(self._root, self._work(request)), 'ambiguous quarantine entry')
            gate.require(stat.S_ISDIR(os.stat(key, dir_fd=self._root, follow_symlinks=False).st_mode),
                         'invalid quarantine entry')
            with _directory(self._root, key, 0o500) as fd:
                stage = staged.Stage(fd)
                for name in (_CODE, _RECEIPT):
                    _private(stage.stat(name), 0o400)
                gate.require(stage.document(_RECEIPT, len(receipt)) == receipt, 'quarantine receipt mismatch')
                stage.payload(_CODE, request.code_sha256, _MAX_CODE, buffer)
                stage.finish()
                # A process could have died after rename but before syncing the
                # root. Reconfirm durability before the coordinator checkpoints.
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
        work = self._work(request)
        gate.require(not _present(self._root, key), 'quarantine already has a committed entry')
        if _present(self._root, work):
            _remove_interrupted(self._root, work)
        os.mkdir(work, mode=0o700, dir_fd=self._root)
        with _directory(self._root, work, 0o700) as dest:
            buffer = memoryview(bytearray(staged.CHUNK_BYTES))
            with _output(dest, _CODE) as write:
                source.verify(request, buffer, write=write)
            with _output(dest, _RECEIPT) as write:
                write(request.receipt())
            source.check_current()
            os.fchmod(dest, 0o500)
            os.fsync(dest)
        # Destination is absent under the cooperating-writer root lock. Rename
        # commits the already-synced files and receipt as one directory entry.
        os.rename(work, key, src_dir_fd=self._root, dst_dir_fd=self._root)
        os.fsync(self._root)
