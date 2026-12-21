# SPDX-License-Identifier: Apache-2.0
"""Local Linux private inode creation; callers validate bytes and own the lease."""

import os
import stat
import sys

from release.inventory import preflight as gate, staged


def source_size(stage, name, limit):
    """Size for reservation only; the caller must still validate the opened input."""
    info = stage.stat(name)
    gate.require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, 'unsafe stage file')
    gate.require(0 <= info.st_size <= limit, 'source stage byte limit exceeded')
    return info.st_size


def publish(root, key, populate, check_root, *, size, reserve_bytes, reserve_inodes):
    """Populate one anonymous inode and link it without replacing any entry."""
    gate.require(sys.platform == 'linux', 'private slot writes require Linux')
    info = os.fstatvfs(root)
    gate.require(info.f_frsize > 0, 'invalid private slot block size')
    rounded = ((size + info.f_frsize - 1) // info.f_frsize) * info.f_frsize
    gate.require(info.f_bavail * info.f_frsize >= rounded + reserve_bytes
                 and info.f_favail > reserve_inodes, 'insufficient private slot capacity')
    writer = os.open('.', os.O_WRONLY | os.O_TMPFILE, 0o600, dir_fd=root)
    reader = None
    remaining = size
    try:
        try:
            os.posix_fallocate(writer, 0, size)

            def write(blob):
                nonlocal remaining
                gate.require(len(blob) <= remaining, 'private slot input size changed')
                rest = memoryview(blob)
                while rest:
                    count = os.write(writer, rest)
                    if not count:
                        raise OSError('short private slot write')
                    remaining -= count
                    rest = rest[count:]

            populate(write)
            gate.require(remaining == 0, 'short private slot input')
            os.fchmod(writer, 0o400)
            os.fsync(writer)
            inode = os.fstat(writer)
            reader = os.open(f'/proc/self/fd/{writer}', os.O_RDONLY)
            gate.require(staged.fingerprint(os.fstat(reader)) == staged.fingerprint(inode)
                         and stat.S_ISREG(inode.st_mode) and inode.st_nlink == 0
                         and inode.st_uid == os.geteuid() and stat.S_IMODE(inode.st_mode) == 0o400,
                         'invalid temporary private slot inode')
        finally:
            os.close(writer)
        check_root()
        # Linux linkat(AT_SYMLINK_FOLLOW), with an anchored, no-replace destination.
        os.link(f'/proc/self/fd/{reader}', key, dst_dir_fd=root, follow_symlinks=True)
        return inode.st_dev, inode.st_ino
    finally:
        if reader is not None:
            os.close(reader)
