# SPDX-License-Identifier: Apache-2.0
"""Private Linux version slots; no execution, selection or release authority."""

from contextlib import contextmanager
from dataclasses import dataclass
import fcntl
import hashlib
import os
from pathlib import Path
import stat
import struct
import sys
from typing import TYPE_CHECKING

from release.inventory import preflight as gate, staged
from .quarantine import _private

if TYPE_CHECKING:
    from .state import Operation

TARGETS = {'engine-linux-amd64': 62, 'engine-linux-arm64': 183}
_MAX_BINARY = 128 * 1024**2


@dataclass(frozen=True, slots=True)
class _Request:
    operation: 'Operation'
    binary_sha256: str

    @property
    def target(self):
        return self.operation.target.name

    @property
    def key(self):
        return self.operation.key

    @property
    def name(self):
        return f'artifacts.{self.target}.binary'

    def evidence(self, state):
        return gate.sha(f'linux-native-stage:{state}:{self.key}:{self.binary_sha256}'.encode('ascii'))


def _consume(stage, name, request, *, reserve=None, write=None, sync=False):
    digest = hashlib.sha256()
    with stage.payload_reader(name, request.binary_sha256, _MAX_BINARY) as (stream, size):
        header = stream.read(64)
        gate.require(len(header) == 64 and header[:7] == b'\x7fELF\x02\x01\x01', 'not Linux ELF64')
        kind, machine, version = struct.unpack_from('<HHI', header, 16)
        gate.require(kind in (2, 3) and machine == TARGETS[request.target] and version == 1,
                     'wrong Linux binary header')
        if reserve is not None:
            reserve(size)
        digest.update(header)
        if write is not None:
            write(header)
        remaining = size - len(header)
        buffer = memoryview(bytearray(min(staged.CHUNK_BYTES, remaining)))
        while remaining:
            count = stream.readinto(buffer[:remaining])
            gate.require(count, 'short Linux binary')
            chunk = buffer[:count]
            digest.update(chunk)
            if write is not None:
                write(chunk)
            remaining -= count
        gate.require(digest.hexdigest() == request.binary_sha256, 'wrong Linux binary digest')
        if sync:
            os.fsync(stream.fileno())


class NativeSlots:
    """Pre-provisioned protected Linux directory, used only by the delivery lease."""

    def __init__(self, root: Path, *, reserve_bytes: int, reserve_inodes: int):
        gate.require(type(reserve_bytes) is int and reserve_bytes > 0 and
                     type(reserve_inodes) is int and reserve_inodes > 0, 'invalid native slot reserve')
        self._path = Path(root).absolute()
        self._reserve_bytes = reserve_bytes
        self._reserve_inodes = reserve_inodes

    @contextmanager
    def _open(self):
        gate.require(sys.platform == 'linux', 'Linux native slots require Linux')
        with staged.open_stage(self._path) as root:
            _private(os.fstat(root), 0o700)
            fcntl.flock(root, fcntl.LOCK_EX | fcntl.LOCK_NB)
            yield _LocalSlots(self, root)


class _LocalSlots:
    def __init__(self, config, root):
        self.config = config
        self.root = root

    def identity(self):
        info = os.fstat(self.root)
        return gate.sha(f'linux-native-root:{info.st_dev}:{info.st_ino}'.encode('ascii'))

    def _check_root(self):
        with staged.open_stage(self.config._path) as current:
            info = os.fstat(current)
            held = os.fstat(self.root)
            _private(info, 0o700)
            gate.require((info.st_dev, info.st_ino) == (held.st_dev, held.st_ino), 'native slots root replaced')

    def _verify(self, request, *, identity=None):
        stage = staged.Stage(self.root)
        info = stage.stat(request.key)
        _private(info, 0o400)
        if identity is not None:
            gate.require((info.st_dev, info.st_ino) == identity, 'native slot inode changed')
        _consume(stage, request.key, request, sync=True)
        gate.require(stage.files[request.key] == staged.fingerprint(info), 'native slot changed before read')
        self._check_root()
        os.fsync(self.root)

    def inspect(self, request, source, *, stopped):
        from .state import Observation, Result

        self._check_root()
        try:
            os.stat(request.key, dir_fd=self.root, follow_symlinks=False)
        except FileNotFoundError:
            result = Result.QUIESCENT if stopped else Result.ABSENT
        else:
            try:
                self._verify(request)
            except (gate.Invalid, FileNotFoundError):
                result = Result.CONFLICT
            else:
                if not stopped:
                    _consume(source.stage, request.name, request)
                    source.check_current()
                result = Result.MATCH
        return Observation(request.operation, result, request.evidence(result.value))

    def submit(self, request, source):
        # No named pending state, nor cleanup of unfamiliar paths. The last
        # reference disposes the unlinked inode even on process death.
        writer = os.open('.', os.O_WRONLY | os.O_TMPFILE, 0o600, dir_fd=self.root)
        reader = None
        try:
            try:
                def reserve(size):
                    info = os.fstatvfs(self.root)
                    rounded = ((size + info.f_frsize - 1) // info.f_frsize) * info.f_frsize
                    gate.require(info.f_bavail * info.f_frsize >= rounded + self.config._reserve_bytes and
                                 info.f_favail >= self.config._reserve_inodes, 'insufficient native slot capacity')
                    os.posix_fallocate(writer, 0, size)

                def write(blob):
                    rest = memoryview(blob)
                    while rest:
                        count = os.write(writer, rest)
                        if not count:
                            raise OSError('short native slot write')
                        rest = rest[count:]

                _consume(source.stage, request.name, request, reserve=reserve, write=write)
                source.check_current()
                os.fchmod(writer, 0o400)
                os.fsync(writer)
                info = os.fstat(writer)
                reader = os.open(f'/proc/self/fd/{writer}', os.O_RDONLY)
                gate.require(staged.fingerprint(os.fstat(reader)) == staged.fingerprint(info) and
                             stat.S_ISREG(info.st_mode) and info.st_nlink == 0, 'invalid native temporary inode')
                _private(info, 0o400)
            finally:
                os.close(writer)
            self._check_root()
            # Linux linkat(AT_SYMLINK_FOLLOW), anchored at the held root and
            # guaranteed no-replace. No chmod/rename/unlink of any pre-existing slot.
            os.link(f'/proc/self/fd/{reader}', request.key, dst_dir_fd=self.root, follow_symlinks=True)
            self._verify(request, identity=(info.st_dev, info.st_ino))
        finally:
            if reader is not None:
                os.close(reader)
