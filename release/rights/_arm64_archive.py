# SPDX-License-Identifier: Apache-2.0
"""Transient, non-exportable ustar witness for the same-job ARM64 link."""

import hashlib
import os
import stat
import tarfile
from contextlib import contextmanager


FORMAT = "private-linux-arm64-ustar-v1"
MEMBER = "cassist-engine"
MODE = 0o755
BLOCK = 512
CHUNK = 1024 * 1024
MAX_BINARY = 64 * 1024 * 1024


class Refused(ValueError):
    pass


def require(ok):
    if not ok:
        raise Refused()


def padding(size):
    return (-size) % BLOCK


def write_archive(source, output, size, binary_digest):
    require(0 < size <= MAX_BINARY)
    member = tarfile.TarInfo(MEMBER)
    member.size, member.mode = size, MODE
    member.uid = member.gid = member.mtime = 0
    member.uname = member.gname = member.linkname = ""
    member.type = tarfile.REGTYPE

    def write(data):
        require(output.write(data) == len(data))

    write(member.tobuf(format=tarfile.USTAR_FORMAT, encoding="ascii", errors="strict"))
    source.seek(0)
    digest = hashlib.sha256()
    remaining = size
    while remaining:
        data = source.read(min(remaining, CHUNK))
        require(0 < len(data) <= remaining)
        digest.update(data)
        write(data)
        remaining -= len(data)
    require(not source.read(1) and digest.hexdigest() == binary_digest)
    write(bytes(padding(size) + 2 * BLOCK))


def readback(archive, size, binary_digest):
    """Independently check the exact raw layout, without tar parsing/extraction."""
    require(0 < size <= MAX_BINARY)
    archive_digest = hashlib.sha256()

    def read_exact(length):
        data = archive.read(length)
        require(len(data) == length)
        archive_digest.update(data)
        return data

    header = read_exact(BLOCK)
    require(header[:100] == MEMBER.encode("ascii").ljust(100, b"\0")
            and header[100:124] == b"0000755\0" + b"0000000\0" * 2
            and header[124:136] == f"{size:011o}\0".encode("ascii")
            and header[136:148] == b"00000000000\0"
            and header[156:257] == b"0" + bytes(100)
            and header[257:265] == b"ustar\x0000"
            and header[265:] == bytes(247))
    checksum = sum(header[:148]) + 8 * ord(" ") + sum(header[156:])
    require(header[148:156] == f"{checksum:06o}\0 ".encode("ascii"))
    digest = hashlib.sha256()
    remaining = size
    while remaining:
        data = read_exact(min(remaining, CHUNK))
        digest.update(data)
        remaining -= len(data)
    require(digest.hexdigest() == binary_digest)
    end = padding(size) + 2 * BLOCK
    require(read_exact(end) == bytes(end) and not archive.read(1))
    return BLOCK + size + end, archive_digest.hexdigest()


def verify_private_archive(directory, source, size, binary_digest):
    """Write once on a nameless, unlinkable inode; reopen read-only to verify."""
    require(0 < size <= MAX_BINARY)
    expected_size = BLOCK + size + padding(size) + 2 * BLOCK
    with directory_fd(directory) as root:
        fd = os.open(".", os.O_WRONLY | os.O_TMPFILE | os.O_EXCL | os.O_CLOEXEC, 0o600, dir_fd=root)
        reader = None
        try:
            try:
                with os.fdopen(fd, "wb", closefd=False) as writer:
                    write_archive(source, writer, size, binary_digest)
                os.fchmod(fd, 0o400)
                os.fsync(fd)
                info = os.fstat(fd)
                require(stat.S_ISREG(info.st_mode) and stat.S_IMODE(info.st_mode) == 0o400
                        and info.st_nlink == 0 and info.st_uid == os.geteuid()
                        and info.st_size == expected_size)
                reader = os.open(f"/proc/self/fd/{fd}", os.O_RDONLY | os.O_CLOEXEC)
            finally:
                os.close(fd)
            # No writable descriptor remains. The held private build directory
            # and procfs are trusted like the rest of the existing link job.
            require(identity(os.fstat(reader)) == identity(info))
            with os.fdopen(reader, "rb", closefd=False) as archive:
                result = readback(archive, size, binary_digest)
            require(result[0] == expected_size and identity(os.fstat(reader)) == identity(info))
            return result
        finally:
            if reader is not None:
                os.close(reader)


def identity(info):
    return (info.st_dev, info.st_ino, info.st_mode, info.st_nlink, info.st_uid,
            info.st_size, info.st_mtime_ns, info.st_ctime_ns)


@contextmanager
def directory_fd(path):
    """Open the already-private build root; never accept an output filename."""
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        info = os.fstat(fd)
        require(stat.S_IMODE(info.st_mode) == 0o700 and info.st_uid == os.geteuid())
        yield fd
    finally:
        os.close(fd)
