# SPDX-License-Identifier: Apache-2.0
"""Private Linux version slots; no execution, selection or release authority."""

from contextlib import contextmanager
from dataclasses import dataclass
import fcntl
import hashlib
import os
from pathlib import Path
import struct
import sys
from typing import TYPE_CHECKING

from release.inventory import preflight as gate, staged
from .quarantine import _private
from .sealed import publish, source_size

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


def _consume(stage, name, request, *, write=None, sync=False):
    with stage.payload_reader(name, request.binary_sha256, _MAX_BINARY) as (stream, size):
        _consume_stream(stream, size, request, write=write)
        if sync:
            os.fsync(stream.fileno())


def _consume_stream(stream, size, request, *, write=None):
    digest = hashlib.sha256()
    header = stream.read(64)
    gate.require(64 <= size <= _MAX_BINARY and len(header) == 64 and
                 header[:7] == b'\x7fELF\x02\x01\x01', 'not bounded Linux ELF64')
    kind, machine, version = struct.unpack_from('<HHI', header, 16)
    gate.require(kind in (2, 3) and machine == TARGETS[request.target] and version == 1,
                 'wrong Linux binary header')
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
        size = source_size(source.stage, request.name, _MAX_BINARY)
        gate.require(size >= 64, 'not Linux ELF64')

        def populate(write):
            _consume(source.stage, request.name, request, write=write)
            source.check_current()

        def before_link():
            source.check_current()
            self._check_root()

        identity = publish(self.root, request.key, populate, before_link, size=size,
                           reserve_bytes=self.config._reserve_bytes, reserve_inodes=self.config._reserve_inodes)
        self._verify(request, identity=identity)
