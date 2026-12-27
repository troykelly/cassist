#!/usr/bin/python3
# SPDX-License-Identifier: Apache-2.0
"""Stands in for the player: reports what systemd passed and what its sandbox allows. Synthetic, no secrets.

Usage: probe_payload.py REPORT INPUT
INPUT is JSON: {"write": folders to try to write to, "connect": Unix sockets to try, "@" for an abstract one,
"open": devices to try to open, "memory": the number of a shared memory segment to try to attach,
"read": files to try to read, "list": folders to list,
"launcher": the engine, "launch": {name: [input file or null, command]} to start with its limits for ffmpeg}.
"""
import ctypes, errno, fcntl, json, mmap, os, resource, select, signal, socket, stat, struct, subprocess, sys


def attempt(action):
    try:
        action()
        return 'ok'
    except OSError as error:
        return errno.errorcode.get(error.errno, str(error))


def create_in(folder):
    """Try to create a file where this user may, so that only a read-only mount can refuse."""
    path = os.path.join(folder, f'.cassist-probe-{os.getpid()}')
    os.close(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600))
    os.unlink(path)


def connect(address):
    """Try to connect to a Unix socket. "@" starts the name of one that has no file."""
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        client.connect(address.replace('@', '\0', 1) if address.startswith('@') else address)


def open_device(path):
    os.close(os.open(path, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK))


def attach(number):
    """Attach System V shared memory of this user, which has no file."""
    libc = ctypes.CDLL(None, use_errno=True)
    libc.shmat.restype = ctypes.c_void_p
    address = libc.shmat(number, None, 0)
    if address == ctypes.c_void_p(-1).value:
        raise OSError(ctypes.get_errno(), 'shmat')
    libc.shmdt(ctypes.c_void_p(address))


def read_file(path):
    with open(path, 'rb') as file:
        file.read(1)


def limit_itself():
    """In a child, load a system call filter that allows everything, as the player does for ffmpeg."""
    child = os.fork()
    if not child:
        code = 255
        try:
            line = ctypes.create_string_buffer(struct.pack('=HBBI', 6, 0, 0, 0x7fff0000))
            lines = ctypes.create_string_buffer(struct.pack('@HP', 1, ctypes.addressof(line)))
            libc = ctypes.CDLL(None, use_errno=True)
            number = {'aarch64': 277, 'x86_64': 317}[os.uname().machine]
            code = 0 if libc.syscall(number, 1, 0, lines) == 0 else ctypes.get_errno()
        finally:
            os._exit(code)
    code = os.waitstatus_to_exitcode(os.waitpid(child, 0)[1])
    if code:
        raise OSError(code, 'seccomp')


def launch(launcher, source, words):
    """Start a program as the player starts ffmpeg: [exit code, bytes written]."""
    first = [launcher, 'player', 'confined-helper', 'decoder', str(os.getpid()), 'no-lifeline']
    with open(source or os.devnull, 'rb') as given:
        done = subprocess.run([*first, *words], stdin=given, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                              env={}, cwd='/', timeout=30)
    return [done.returncode, len(done.stdout)]


def folder_identity(path):
    found = os.stat(path)
    return [found.st_dev, found.st_ino]


def descriptors(pid='self'):
    found = {}
    for name in os.listdir(f'/proc/{pid}/fd'):
        try:
            found[name] = os.readlink(f'/proc/{pid}/fd/{name}').split('[')[0]
        except OSError:
            pass  # The one used for listing.
    return found


def child_descriptors():
    """What a helper started like the engine starts ffmpeg would hold: nothing is closed for it."""
    child = subprocess.Popen(['/bin/cat'], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                             stderr=subprocess.DEVNULL, close_fds=False, env={})
    try:
        # Only sockets: the child may still be loading its libraries.
        return [name for name, target in descriptors(child.pid).items() if target.startswith('socket')]
    finally:
        child.stdin.close()
        child.wait()


def uring_socket(family, port):
    """Create a socket through io_uring, which RestrictAddressFamilies does not cover, and connect it."""
    libc = ctypes.CDLL(None, use_errno=True)
    parameters = ctypes.create_string_buffer(120)
    ring = libc.syscall(425, 1, parameters)  # io_uring_setup, the same number on x86-64 and arm64
    if ring < 0:
        return errno.errorcode[ctypes.get_errno()]
    try:
        entries = struct.unpack_from('10I', parameters)
        sq = struct.unpack_from('8I', parameters, 40)
        cq = struct.unpack_from('8I', parameters, 80)
        submit = mmap.mmap(ring, sq[6] + entries[0] * 4, offset=0)
        complete = mmap.mmap(ring, cq[5] + entries[1] * 16, offset=0x8000000)
        requests = mmap.mmap(ring, 64, offset=0x10000000)
        requests[:64] = struct.pack('<BBHiQQIIQ', 45, 0, 0, family, socket.SOCK_STREAM, 0, 0, 0, 1).ljust(64, b'\0')
        struct.pack_into('I', submit, sq[6], 0)
        struct.pack_into('I', submit, sq[1], 1)
        if libc.syscall(426, ring, 1, 1, 1, None, 0) < 0:
            return errno.errorcode[ctypes.get_errno()]
        result = struct.unpack_from('<Qi', complete, cq[5])[1]
        if result < 0:
            return errno.errorcode[-result]
        made = socket.socket(fileno=result)
        connected = attempt(lambda: made.connect(('127.0.0.1', port)))
        made.close()
        return f'created, connect: {connected}'
    finally:
        os.close(ring)


def main():
    path, given = sys.argv[1], json.loads(sys.argv[2])
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    passed = int(os.environ.get('LISTEN_FDS', 0)) if os.environ.get('LISTEN_PID') == str(os.getpid()) else 0
    report = {
        'pid': os.getpid(), 'listen_fds': passed, 'names': os.environ.get('LISTEN_FDNAMES'),
        'stdin_is_socket': stat.S_ISSOCK(os.fstat(0).st_mode), 'descriptors': descriptors(),
        'seccomp': [line.split()[1] for line in open('/proc/self/status') if line.startswith('Seccomp:')][0],
        'write': {folder: attempt(lambda: create_in(folder)) for folder in given['write']},
        'connect': {address: attempt(lambda: connect(address)) for address in given['connect']},
        'open': {path: attempt(lambda: open_device(path)) for path in given['open']},
        'read': {path: attempt(lambda: read_file(path)) for path in given['read']},
        'list': {folder: sorted(os.listdir(folder)) for folder in given['list']},
        'core': resource.getrlimit(resource.RLIMIT_CORE), 'limit_itself': attempt(limit_itself),
        'launch': {name: launch(given['launcher'], *what) for name, what in given['launch'].items()},
        'memory': attempt(lambda: attach(given['memory'])),
        'temporary': {folder: [folder_identity(folder), os.listdir(folder)] for folder in ('/tmp', '/var/tmp', '/dev/shm')},
        'runtime_folder': sorted(os.listdir(os.environ['XDG_RUNTIME_DIR'])),
        'namespaces': {name: os.stat(f'/proc/self/ns/{name}').st_ino for name in ('net', 'mnt', 'user')},
        'uid_map': open('/proc/self/uid_map').read().split(),
        'socket': {name: attempt(lambda: socket.socket(getattr(socket, name), socket.SOCK_STREAM).close())
                   for name in ('AF_UNIX', 'AF_INET', 'AF_INET6')},
        'netlink': attempt(lambda: socket.socket(socket.AF_NETLINK, socket.SOCK_RAW).close()),
    }
    number = 3 if passed else 0 if report['stdin_is_socket'] else None
    listener = None
    if number is not None:
        report['cloexec_as_passed'] = bool(fcntl.fcntl(number, fcntl.F_GETFD) & fcntl.FD_CLOEXEC)
        report['child_before'] = child_descriptors()
        listener = socket.socket(fileno=fcntl.fcntl(number, fcntl.F_DUPFD_CLOEXEC, 5))
        if number:
            os.close(number)
        else:
            null = os.open('/dev/null', os.O_RDONLY)
            os.dup2(null, 0)
            os.close(null)
        report['child_after'] = child_descriptors()
        report['nonblocking'] = attempt(lambda: listener.setblocking(False))
        report['address'] = listener.getsockname()
        report['listening'] = listener.getsockopt(socket.SOL_SOCKET, socket.SO_ACCEPTCONN)
    report['uring_inet'] = uring_socket(socket.AF_INET, report.get('address', [0, 9])[1])
    ffmpeg = '/usr/bin/ffmpeg'
    if os.path.exists(ffmpeg):
        port = report.get('address', [0, 9])[1]
        # Without the filter it connects and waits for data, so its own limit ends it.
        run = subprocess.run([ffmpeg, '-nostdin', '-hide_banner', '-loglevel', 'error', '-rw_timeout', '3000000', '-f', 's16le',
                              '-i', f'tcp://127.0.0.1:{port}', '-f', 'null', '-'],
                             stdin=subprocess.DEVNULL, capture_output=True, text=True, env={})
        report['ffmpeg_tcp'] = [run.returncode, run.stderr.strip()[-160:]]

    def save():
        with open(path + '.tmp', 'w') as file:
            json.dump(report, file, indent=1)
        os.rename(path + '.tmp', path)

    save()
    if listener is None:
        while True:
            signal.pause()
    poll = select.epoll()
    poll.register(listener, select.EPOLLIN)
    while True:
        for _ in poll.poll():
            peer, _ = listener.accept()  # accept4 with SOCK_CLOEXEC
            tcp = socket.IPPROTO_TCP
            report['accepted'] = {'cloexec': not peer.get_inheritable(), **{name: attempt(
                lambda: peer.setsockopt(level, option, value)) for name, level, option, value in (
                    ('nodelay', tcp, socket.TCP_NODELAY, 1), ('keepalive', socket.SOL_SOCKET, socket.SO_KEEPALIVE, 1),
                    ('idle', tcp, socket.TCP_KEEPIDLE, 15), ('interval', tcp, socket.TCP_KEEPINTVL, 5),
                    ('probes', tcp, socket.TCP_KEEPCNT, 3), ('user_timeout', tcp, socket.TCP_USER_TIMEOUT, 30000))}}
            save()
            report['sent'] = attempt(lambda: peer.sendall(f'{os.getpid()}\n'.encode()))
            peer.close()
            save()


if __name__ == '__main__':
    main()
