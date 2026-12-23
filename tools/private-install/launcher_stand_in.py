#!PYTHON -IS
# SPDX-License-Identifier: Apache-2.0
# For the tests: stands in for the engine's launcher, engine/src/local_player/confine.rs.
# The same words, list of allowed calls and exit codes, so it shows what the installer
# makes of them. It proves nothing about the engine itself.
import ctypes
import os
import sys

CALLS = '''brk clock_getres clock_gettime clock_nanosleep dup execve exit exit_group faccessat fstat futex
getegid geteuid getgid getpid getrandom getrusage gettid getuid lseek madvise mmap mprotect mremap munmap newfstatat
ppoll pread64 read readlinkat readv restart_syscall rseq rt_sigaction rt_sigprocmask rt_sigreturn sched_getaffinity
sched_yield set_robust_list set_tid_address sigaltstack statfs uname write writev close
access arch_prctl poll readlink stat'''.split()  # The last line: older calls, on x86-64 only.
if sys.argv[1:] == ['player', 'capabilities']:
    print('{"schema":2,"lanListener":true,"helperLimits":{"decoder":true,"output":true}}')
    sys.exit()
if sys.argv[1:3] != ['player', 'confined-helper'] or sys.argv[5] != 'no-lifeline':
    os._exit(125)
KIND = sys.argv[3]
if KIND not in ('decoder', 'output'):
    os._exit(125)
if os.getppid() != int(sys.argv[4]):
    os._exit(125)
for n in os.listdir('/proc/self/fd'):
    try:
        if int(n) > 2:
            os.close(int(n))
    except OSError:
        pass


class Arg(ctypes.Structure):
    _fields_ = [('number', ctypes.c_uint), ('compare', ctypes.c_int), ('a', ctypes.c_uint64), ('b', ctypes.c_uint64)]


EQUAL, ABOVE, MASKED = 4, 6, 7
# aplay may neither close nor copy its outputs, so that no other file ever has their numbers.
FILES = [[Arg(0, EQUAL, 0, 0)], [Arg(0, ABOVE, 2, 0)]] if KIND == 'output' else [[]]
s = ctypes.CDLL('libseccomp.so.2')
s.seccomp_init.restype = ctypes.c_void_p
c = ctypes.c_void_p(s.seccomp_init(0x00050000 | 38))  # Everything else: ENOSYS.


def rule(name, *args):
    number = s.seccomp_syscall_resolve_name(name.encode())
    failed = s.seccomp_rule_add_array(c, ctypes.c_uint(0x7fff0000), number, len(args),
                                      (Arg * max(1, len(args)))(*args))
    if failed and number >= 0:  # Below 0: a call that this processor does not have.
        sys.exit(f'the rule for {name} was refused: {failed}')


for name in CALLS:
    if KIND == 'decoder' or name not in ('write', 'writev', 'close'):
        rule(name)
if KIND == 'output':  # Without the requests to a sound card, which no trial makes.
    for name in ('write', 'writev'):
        for n in (1, 2):
            rule(name, Arg(0, EQUAL, n, 0))
    rule('getdents64')
    for files in FILES:
        rule('close', *files)
writing = os.O_ACCMODE | os.O_CREAT | os.O_TRUNC | os.O_TMPFILE & ~os.O_DIRECTORY
rule('openat', Arg(2, MASKED, writing, 0))
if KIND == 'output':
    rule('openat', Arg(2, MASKED, writing, os.O_RDWR))
rule('clone', Arg(0, MASKED, 0x7e020080 | 0x10000, 0x10000))  # Threads, no processes or namespaces.
rule('prlimit64', Arg(0, EQUAL, 0, 0))
rule('tgkill', Arg(0, EQUAL, os.getpid(), 0))
for n in (23, 16, 15):
    rule('prctl', Arg(0, EQUAL, n, 0))
rule('ioctl', Arg(1, EQUAL, 0x5401, 0))
for n in (0, 1030, 1, 3, 2, 4):
    for files in FILES:
        rule('fcntl', *files, Arg(1, EQUAL, n, 0))
# more
# As the engine: only with seccomp(). seccomp_load() would also try prctl(), which can
# work where the service does not allow seccomp().
memory = os.memfd_create('filter')
s.seccomp_export_bpf(c, memory)
size = os.lseek(memory, 0, os.SEEK_CUR)
lines = ctypes.create_string_buffer(os.pread(memory, size, 0), size)
os.close(memory)


class Program(ctypes.Structure):
    _fields_ = [('count', ctypes.c_ushort), ('lines', ctypes.c_void_p)]


program = Program(size // 8, ctypes.addressof(lines))
kernel = ctypes.CDLL(None)
if kernel.prctl(38, 1, 0, 0, 0) or kernel.syscall(
        s.seccomp_syscall_resolve_name(b'seccomp'), 1, 0, ctypes.byref(program)):
    os._exit(124)
try:
    os.execv(sys.argv[6], sys.argv[6:])
except OSError:
    os._exit(126)
