#!/usr/bin/python3 -IB
# SPDX-License-Identifier: Apache-2.0
"""Does the player's protection work on this computer? About a minute, no root, no sound. See docs/first-install.md.

check_computer.py check   changes nothing
check_computer.py run     makes two units named cassist-probe, tests them and removes them
check_computer.py undo    removes them if "run" was cut off

The service file is the one of private_install.py beside this script, for a copy of this script in the
player's place. So everything is measured in the running main process.
"""
import ctypes, errno, importlib.util, json, os, platform, pty, re, resource, shutil
import signal, socket, stat, struct, subprocess, sys, time
from pathlib import Path

MARK = '# Made by check_computer.py. Safe to delete.'
UNITS = ('cassist-probe.socket', 'cassist-probe.service')
RUNTIME = Path(os.environ.get('XDG_RUNTIME_DIR') or '/nonexistent')
FOLDER = RUNTIME / 'systemd/user'
OWN = RUNTIME / 'cassist'  # The player's runtime folder, the only place where the service can leave its report.
REPORT = OWN / 'cassist-probe.json'
WORK = Path.home() / '.cassist-probe'
# Beside each other, as in a real install. With network control, the service sees only these three.
INSTALL, MUSIC, STATE = WORK / 'install', WORK / 'music', WORK / 'state'
PLAYER = INSTALL / 'current/cassist-engine'
OUTSIDE = INSTALL / 'outside'
TRACK = MUSIC / 'album/track'
SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
NAMESPACES = ('net', 'mnt', 'user')


# Inside the service

def attempt(action):
    try:
        action()
        return 'allowed'
    except OSError as error:
        return errno.errorcode.get(error.errno, str(error))


def connect(address):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        client.connect(address)


def attach(number):
    """Attach System V shared memory of this user, which has no file."""
    libc = ctypes.CDLL(None, use_errno=True)
    libc.shmat.restype = ctypes.c_void_p
    address = libc.shmat(number, None, 0)
    if address == ctypes.c_void_p(-1).value:
        raise OSError(ctypes.get_errno(), 'shmat')
    libc.shmdt(ctypes.c_void_p(address))


# How the protection refuses. Any other error, such as that of a busy program, proves nothing.
REFUSED = {'a socket without a file': 'ECONNREFUSED', 'your systemd': 'ENOENT', 'the system services': 'ENOENT',
           'your terminals': 'ENOENT', 'shared memory': 'EPERM'}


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


def open_music():
    """Open a file below the music folder with the one call that the player uses for it."""
    libc = ctypes.CDLL(None, use_errno=True)
    folder = os.open(MUSIC, os.O_RDONLY | os.O_DIRECTORY)
    how = struct.pack('=QQQ', os.O_RDONLY | os.O_CLOEXEC | os.O_NONBLOCK, 0, 0x02 | 0x04 | 0x08)
    file = libc.syscall(437, folder, b'album/track', ctypes.create_string_buffer(how, len(how)), len(how))  # openat2
    code = ctypes.get_errno()
    os.close(folder)
    if file < 0:
        raise OSError(code, 'openat2')
    os.close(file)


def reach(targets):
    """What of other programs can be reached from here."""
    return {'a socket without a file': attempt(lambda: connect('\0' + targets['unnamed'])),
            'your systemd': attempt(lambda: connect(str(RUNTIME / 'systemd/private'))),
            'the system services': attempt(lambda: connect('/run/dbus/system_bus_socket')),
            'your terminals': attempt(lambda: os.close(os.open(targets['terminal'], os.O_RDWR | os.O_NOCTTY))),
            'shared memory': attempt(lambda: attach(targets['memory']))}


def namespaces():
    return {name: os.stat(f'/proc/self/ns/{name}').st_ino for name in NAMESPACES}


def process(child):
    """What a running helper holds, and whether the filter applies to it."""
    held = Path(f'/proc/{child.pid}/fd')
    try:
        sockets = sum(os.readlink(name).startswith('socket:') for name in held.iterdir())
        filtered = 'Seccomp:\t2' in held.with_name('status').read_text()
    except OSError:  # It ended.
        sockets = filtered = None
    return {'running': child.poll() is None, 'sockets': sockets, 'filtered': filtered}


def player(words):
    """Called like the player: serve --library ... --ffmpeg ... --aplay ..."""
    for number in (signal.SIGTERM, signal.SIGALRM):
        signal.signal(number, lambda *_: os._exit(0))
    signal.alarm(180)  # Ends by itself, whatever happens to the test.
    given = dict(zip(words[1::2], words[2::2]))
    ffmpeg, aplay = given['--ffmpeg'], given['--aplay']
    outside = json.loads(OUTSIDE.read_text())
    passed = int(os.environ.get('LISTEN_FDS', 0)) if os.environ.get('LISTEN_PID') == str(os.getpid()) else 0
    listener = None
    if passed:  # As the player does it: a copy that no child gets, and the original closed.
        listener = socket.socket(fileno=os.dup(3))
        os.close(3)
    helpers = {'stderr': subprocess.DEVNULL, 'close_fds': False, 'env': {}}
    decoder = subprocess.Popen([ffmpeg, '-nostdin', '-loglevel', 'quiet', '-re', '-t', '180', '-f', 'lavfi', '-i',
                                'anullsrc=r=48000:cl=stereo', '-f', 's16le', 'pipe:1'],
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, **helpers)
    output = subprocess.Popen([aplay, '-q', '-D', 'null', '-t', 'raw', '-f', 'S16_LE', '-r', '48000', '-c', '2'],
                              stdin=decoder.stdout, stdout=subprocess.DEVNULL, **helpers)
    decoder.stdout.close()
    time.sleep(1.5)
    network = subprocess.run([ffmpeg, '-nostdin', '-loglevel', 'error', '-rw_timeout', '2000000', '-f', 's16le', '-i',
                              f'tcp://127.0.0.1:{outside["port"]}', '-f', 'null', '-'],
                             stdin=subprocess.DEVNULL, capture_output=True, text=True, env={})
    libc = ctypes.CDLL(None, use_errno=True)
    ring = libc.syscall(425, 1, ctypes.create_string_buffer(120))  # io_uring_setup
    REPORT.with_suffix('.new').write_text(json.dumps({
        'pid': os.getpid(), 'passed': passed, 'name': os.environ.get('LISTEN_FDNAMES'), 'namespaces': namespaces(),
        'network': [attempt(lambda: socket.socket(family, socket.SOCK_STREAM).close())
                    for family in (socket.AF_INET, socket.AF_INET6)],
        'io_uring': 'allowed' if ring >= 0 else errno.errorcode[ctypes.get_errno()],
        'music': [attempt(open_music), attempt(lambda: (MUSIC / 'tried').touch())],
        'home': attempt(lambda: (INSTALL / 'tried').touch()), 'private': attempt((WORK / 'mark').read_text),
        'core': resource.getrlimit(resource.RLIMIT_CORE), 'limits': attempt(limit_itself),
        'reach': reach(outside),
        'ffmpeg_refused': 'Address family not supported' in network.stderr,
        'ffmpeg': process(decoder), 'aplay': process(output)}))
    REPORT.with_suffix('.new').rename(REPORT)
    while listener:
        peer, _ = listener.accept()
        peer.sendall(str(os.getpid()).encode())
        peer.close()
    while True:
        signal.pause()


# Outside

def say(*words):
    """A lost terminal must not stop the removal."""
    try:
        print(*words, flush=True)
    except OSError:
        pass


def systemctl(*words):
    """What systemd answers, or nothing."""
    try:
        return subprocess.run(['systemctl', '--user', *words], capture_output=True, text=True,
                              timeout=60).stdout.strip()
    except subprocess.TimeoutExpired:
        return ''


def shown(unit, name):
    return systemctl('show', '-p', name, '--value', unit)


def installer():
    """The installer beside this script. It then speaks of this test's service, never of a real player."""
    found = importlib.util.spec_from_file_location('private_install', Path(__file__).with_name('private_install.py'))
    module = importlib.util.module_from_spec(found)
    sys.modules[module.__name__] = module
    found.loader.exec_module(module)
    module.SOCKET, module.UNIT = UNITS
    return module


def settings(lan=None):
    """What the installer records for a player, here for this test."""
    return {'library': str(MUSIC), 'mount': '', 'place': '', 'device': 'plughw:0', 'sound': 'direct',
            'ffmpeg': shutil.which('ffmpeg'), 'aplay': shutil.which('aplay'), 'lan': lan}


def service_text(module, entry):
    """The installer's own service file, with or without network control."""
    return f'''{MARK}
{module.unit_text(PLAYER, entry)}
# Added for this test.
[Service]
RestartSec=2
'''


def runtime_problem():
    """Without the right folder, nothing could be found or removed."""
    if not RUNTIME.is_absolute() or not own(RUNTIME, stat.S_ISDIR):
        return ['XDG_RUNTIME_DIR is missing or not yours. Log in normally, for example through SSH.']
    return []


def check():
    """Print what matters about this machine and return the reasons not to run. Changes nothing."""
    # A 64-bit kernel can carry a 32-bit system.
    if sys.maxsize < 2 ** 32 or platform.machine() not in ('aarch64', 'arm64', 'x86_64'):
        return ['This system is not 64-bit, or not of a kind that the player supports. The player cannot run here.']
    problems = runtime_problem()
    try:
        say('system:  ', platform.freedesktop_os_release()['PRETTY_NAME'], platform.machine(), platform.release())
        say('systemd: ',
              subprocess.run(['systemctl', '--version'], capture_output=True, text=True).stdout.split('\n')[0])
        manager = systemctl('is-system-running')
    except (OSError, KeyError) as error:
        return [f'This is not a system with systemd ({type(error).__name__}).']
    say('manager: ', manager or 'no answer')
    if os.geteuid() == 0:
        problems.append('Run this as the ordinary user, not as root.')
    if manager not in ('running', 'degraded'):
        problems.append('The systemd user manager is not ready. Log in normally, for example through SSH.')
    try:
        module = installer()
        version = subprocess.run(['systemctl', '--version'], capture_output=True, text=True).stdout.split()[1]
        if int(re.match('[0-9]*', version)[0] or 0) < module.OLDEST_SYSTEMD:
            problems.append(f'systemd {version} is too old. The player needs {module.OLDEST_SYSTEMD} or later.')
    except (OSError, ValueError):
        problems.append('private_install.py is not beside this script.')
    for tool in ('ffmpeg', 'aplay'):
        say(f'{tool + ":":9}', shutil.which(tool) or 'missing')
        found = shutil.which(tool)
        if not found:
            problems.append(f'{tool} is not installed.')
        elif any(Path('/home') in Path(path).parents for path in (found, os.path.realpath(found))):
            problems.append(f'{tool} is in a home folder, which is hidden from the player with network control on.')
    if not Path('/dev/snd').is_dir():
        problems.append('No sound card was found.')
    limit = Path('/proc/sys/kernel/apparmor_restrict_unprivileged_userns')
    if limit.exists() and limit.read_text().strip() == '1':
        problems.append('AppArmor limits user namespaces here, so the service cannot start. Do not change that.')
    if not problems:
        say('player:  ', shown('cassist-player.service', 'ActiveState'), '(never touched)')
        if shown('cassist-player.service', 'NeedDaemonReload') == 'yes':
            problems.append('The service file of the player has changes that systemd has not read. The test would '
                            'make it read them.')
        for item in (*filter(unit_remains, UNITS), *filter(os.path.lexists, (WORK, REPORT))):
            problems.append(f'{item} already exists. If an earlier test was cut off, use "undo".')
    return problems


def unit_remains(unit):
    """Whether a file or anything loaded or running is there. No answer from systemd counts as yes."""
    return (os.path.lexists(FOLDER / unit) or shown(unit, 'LoadState') != 'not-found'
            or shown(unit, 'ActiveState') not in ('inactive', 'failed'))


def own(path, kind):
    """Whether this is a real file or folder of this user, not a link."""
    try:
        found = path.lstat()
    except OSError:
        return False
    return kind(found.st_mode) and found.st_uid == os.getuid()


def read(path):
    try:
        return path.read_text() if own(path, stat.S_ISREG) else None
    except (OSError, ValueError):
        return None


def undo():
    """Remove what is ours, by its exact name, and return what is left. It can be cut off and repeated anywhere.

    WORK is made first and removed last. Its mark says which other folders were made for this test.
    """
    mark = (read(WORK / 'mark') or '').split('\n') if own(WORK, stat.S_ISDIR) else ['']
    started = mark[0] == MARK
    # Cut off before its text was written, our own unit file is empty.
    ours = [unit for unit in UNITS if (text := read(FOLDER / unit)) is not None
            and (text.startswith(MARK + '\n') or started and not text)]
    if ours:
        systemctl('stop', *ours)
        until(lambda: all(shown(unit, 'ActiveState') in ('inactive', 'failed') for unit in ours), 15)
        running = [unit for unit in ours if shown(unit, 'ActiveState') not in ('inactive', 'failed')]
        if running:  # Without its file, it could no longer be found.
            return [f'{unit} (did not stop)' for unit in running]
        for unit in ours:
            (FOLDER / unit).unlink()
    if ours or started:
        systemctl('daemon-reload')
        systemctl('reset-failed', *UNITS)
    left = [unit for unit in UNITS if unit_remains(unit)]
    if own(WORK, stat.S_ISDIR) and not left:
        files = (REPORT.with_suffix('.new'), REPORT, INSTALL / 'tried', MUSIC / 'tried', TRACK, OUTSIDE,
                 PLAYER) if started else ()
        folders = (PLAYER.parent, INSTALL, TRACK.parent, MUSIC, STATE) if started else ()
        for file in files:
            if own(file.parent, stat.S_ISDIR) and own(file, stat.S_ISREG):
                file.unlink()
        for folder in (*folders, *(path for path in (OWN, FOLDER, FOLDER.parent) if str(path) in mark[1:])):
            remove_empty(folder)
        if (started or read(WORK / 'mark') == '') and os.listdir(WORK) == ['mark']:
            (WORK / 'mark').unlink()
        remove_empty(WORK)
    return left + [str(path) for path in (REPORT, WORK) if os.path.lexists(path)]


def remove_empty(folder):
    try:
        folder.rmdir()
    except OSError:
        pass  # Gone, or something in it is not ours.


def until(what, limit=25):
    end = time.monotonic() + limit
    while time.monotonic() < end:
        value = what()
        if value:
            return value
        time.sleep(.1)
    return None


def create(path, text, mode=0o600):
    """Never write over anything or through a link."""
    with open(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, mode), 'w') as file:
        file.write(text)


def test():
    results = []

    def expect(text, value, wanted=True):
        good = value == wanted
        results.append(good)
        say('PASS' if good else 'FAIL', text, '' if good else f'(got {value!r}, expected {wanted!r})')

    # What other programs of this user have. It ends with this process.
    unnamed = f'cassist-probe-{os.getpid()}'
    other = socket.socket(socket.AF_UNIX)
    other.bind('\0' + unnamed)
    other.listen()
    terminal = os.ttyname(pty.openpty()[1])
    with socket.create_server(('127.0.0.1', 0)) as free:
        port = free.getsockname()[1]

    libc = ctypes.CDLL(None, use_errno=True)
    memory = libc.shmget(0, 4096, 0o1600)  # A new private segment, which goes away with this process:
    libc.shmat.restype = ctypes.c_void_p
    libc.shmat(memory, None, 0)
    libc.shmctl(memory, 0, None)  # removed as soon as nobody holds it, and until then it can be attached.
    targets = {'unnamed': unnamed, 'terminal': terminal, 'memory': memory, 'port': port}
    missing = [f'{name} ({result})' for name, result in reach(targets).items() if result != 'allowed']
    if missing:  # Then a refusal inside the service would prove nothing.
        raise RuntimeError('not reachable even without the protection: ' + ', '.join(missing))

    module = installer()
    for folder in (INSTALL, PLAYER.parent, MUSIC, TRACK.parent, STATE):
        folder.mkdir()
    create(TRACK, '')
    create(OUTSIDE, json.dumps(targets))
    create(PLAYER, Path(__file__).read_text(), 0o700)
    lan = {'address': '127.0.0.1', 'port': port, 'state': str(STATE)}
    entry = settings()

    def service(lan):
        entry['lan'] = lan
        systemctl('stop', *UNITS)
        if own(FOLDER / UNITS[1], stat.S_ISREG):
            (FOLDER / UNITS[1]).unlink()
        create(FOLDER / UNITS[1], service_text(module, entry))
        systemctl('daemon-reload')

    def report(start):
        REPORT.unlink(missing_ok=True)
        systemctl(*start)
        if not until(REPORT.exists):
            reason = module.Installer('/').start_failure() or 'see: journalctl --user -n 50'
            raise RuntimeError(f'the service did not start: {reason}')
        return json.loads(REPORT.read_text())

    def ask():
        try:
            with socket.create_connection(('127.0.0.1', port), 10) as client:
                return int(client.recv(32) or 0)
        except OSError as error:
            return type(error).__name__

    helper = {'running': True, 'sockets': 0, 'filtered': True}
    installer_view = module.Installer('/')
    installer_view.root = INSTALL

    def protection(seen, lan):
        shared = [name for name, number in namespaces().items() if number == seen['namespaces'][name]]
        expect('it has its own network, files and users', shared, [])
        expect('it cannot open network connections', seen['network'], ['EAFNOSUPPORT'] * 2)
        expect('ffmpeg cannot either', seen['ffmpeg_refused'])
        expect('io_uring is closed', seen['io_uring'] in ('EPERM', 'ENOSYS'))
        expect('the install folder is read-only', seen['home'], 'EROFS')
        expect('it can open music, and not write there', seen['music'], ['allowed', 'EROFS'])
        expect('a crash writes no memory to disk', seen['core'], [0, 0])
        if lan:
            expect('your other files are hidden', seen['private'], 'ENOENT')
            expect('it can limit ffmpeg', seen['limits'], 'allowed')
        for name, result in seen['reach'].items():
            if result in ('allowed', REFUSED[name]):
                expect(f'it cannot reach {name}', result, REFUSED[name])
            else:
                results.append(None)
                say(f'COULD NOT TELL whether it can reach {name} (got {result!r}, expected {REFUSED[name]!r})')
        expect('the installer finds no protection missing', installer_view.running_weakness(entry), [])

    say('1a. The protection, with network control off')
    service(None)
    protection(report(('restart', UNITS[1])), False)
    say('1b. The protection, with network control on')
    create(FOLDER / UNITS[0], f'{MARK}\n{module.socket_text(INSTALL, lan)}')
    service(lan)
    first = report(('restart', UNITS[1]))
    protection(first, True)

    say('2. With the listener')
    expect('systemd passes one listener with its name', (first['passed'], first['name']), (1, 'cassist-lan'))
    expect('a client is answered through it', ask(), first['pid'])
    expect('ffmpeg runs, without the listener, with the filter', first['ffmpeg'], helper)
    expect('aplay runs, without the listener, with the filter', first['aplay'], helper)

    say('3. Without the listener')
    systemctl('stop', *UNITS)  # Frees the port, so that something else can take it.
    with socket.create_server(('127.0.0.1', port)):
        without = report(('restart', UNITS[1]))
        expect('the service starts all the same', (without['passed'], shown(UNITS[1], 'ActiveState')), (0, 'active'))
        expect('ffmpeg and aplay run', (without['ffmpeg'], without['aplay']), (helper, helper))
    expect('an ordinary restart brings it back', report(('restart', UNITS[1]))['passed'], 1)

    say('4. After a crash')
    old = int(shown(UNITS[1], 'MainPID') or 0)
    new = report(('kill', '--kill-who=main', '--signal=SIGKILL', UNITS[1]))['pid']
    expect('systemd starts it again', new != old)
    expect('a client is answered by the new process', ask(), new)

    say('5. After a stop')
    systemctl('stop', UNITS[1])
    until(lambda: shown(UNITS[0], 'ActiveState') == 'inactive', 10)
    expect('service and socket are both off', [shown(unit, 'ActiveState') for unit in UNITS], ['inactive'] * 2)
    expect('a client is refused and does not start it again', (ask(), shown(UNITS[1], 'ActiveState')),
           ('ConnectionRefusedError', 'inactive'))
    return False if False in results else None if None in results else True


def main():
    mode = sys.argv[1] if len(sys.argv) > 1 else ''
    if mode == 'player':
        return player(sys.argv[2:])
    if mode not in ('check', 'run', 'undo') or len(sys.argv) != 2:
        sys.exit(__doc__)
    if not sys.flags.isolated:
        sys.exit('Nothing was done. Start it as in docs/first-install.md, or with: python3 -I -B')
    if mode == 'undo':
        for number in SIGNALS:
            signal.signal(number, signal.SIG_IGN)
        problems = runtime_problem()
        if problems:
            sys.exit(f'NOT CHECKED, nothing removed. {problems[0]} Then use "undo" again. These may be left:\n'
                     f'  {WORK}\n  in /run/user/{os.getuid()}: cassist/{REPORT.name}, systemd/user/{UNITS[0]}, '
                     f'systemd/user/{UNITS[1]}')
        return finish(undo())
    problems = check()
    if problems:
        sys.exit('NOT READY\n- ' + '\n- '.join(problems))
    say('READY')
    if mode == 'check':
        return

    def ignore():
        for number in SIGNALS:
            signal.signal(number, signal.SIG_IGN)

    def interrupted(*_):
        ignore()  # Nothing may cut the removal short.
        raise KeyboardInterrupt

    good = False
    try:
        for number in SIGNALS:
            signal.signal(number, interrupted)
        good = prepared_test()
        ignore()
    except KeyboardInterrupt:
        good = False
        say('Interrupted.')
    finally:
        ignore()
        left = undo()
    say('RESULT:', 'FAIL' if left or good is False else 'PASS' if good else 'COULD NOT TELL')
    finish(left)
    sys.exit(0 if good else 1)


def prepared_test():
    try:
        made = [str(folder) for folder in (OWN, FOLDER, FOLDER.parent) if not folder.exists()]
        WORK.mkdir(0o700)
        create(WORK / 'mark', '\n'.join([MARK, *made]))
        FOLDER.mkdir(parents=True, exist_ok=True)
        return test()
    except Exception as error:
        say(f'FAIL the test could not go on: {type(error).__name__}: {error}')
        return False


def finish(left):
    if left:
        sys.exit('STILL THERE: ' + ', '.join(left))
    say('REMOVED: nothing is left.')


if __name__ == '__main__':
    main()
