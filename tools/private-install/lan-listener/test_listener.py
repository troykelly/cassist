#!/usr/bin/python3
# SPDX-License-Identifier: Apache-2.0
"""A listener passed by a real systemd user manager to the service file that the installer writes.

Usage: test_listener.py Stock      what the installer says on this system as it is
       test_listener.py Listener   the listener, where the sandbox can be applied
       test_listener.py Launcher   the engine in CASSIST_ENGINE limits ffmpeg in the service

The service file is the installer's own text with its own commands. A small program lies where the
installer puts the player, so everything it reports was measured in the running main process. With network
control, the socket unit is the installer's too. A drop-in shortens the pause before a restart.

Runs only on a throwaway GitHub runner. Apart from the installer's own short check it touches
only units named cassist-probe-* and the player's runtime folder. docs/development.md says what
this proves.
"""
import ctypes, importlib.util, json, os, platform, pty, re, shlex, shutil
import signal, socket, subprocess, sys, tempfile, time, unittest, unittest.mock
from pathlib import Path

PAYLOAD = Path(__file__).with_name('probe_payload.py').resolve()
SAMPLE = PAYLOAD.parents[3] / 'engine/src/local_player/audio/silence/silence.flac'
NAME = f'cassist-probe-{os.getpid()}'
RUN = Path(os.environ.get('XDG_RUNTIME_DIR', '/nonexistent'))
UNITS = RUN / 'systemd/user'


def load(path):
    spec = importlib.util.spec_from_file_location(path.stem, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


private_install = load(Path(__file__).resolve().parents[1] / 'private_install.py')
probe = load(PAYLOAD)
quote = private_install.quote
OWN = RUN / private_install.RUNTIME  # The only place where the service can leave its report.
# With network control, the installer allows only a sound card that is used directly. Runners have
# none, so the workflow makes an empty /dev/snd. That is all the service looks for: nothing is played.
CARDS = Path('/dev/snd')
# A file system of its own, where desktops mount a stick. The workflow makes it.
DRIVE = Path('/run/media/cassist-test')


def seen(sound):
    """What the service may see in the runtime folder."""
    return {private_install.RUNTIME, *private_install.SOUND[sound][1]}


# The service runs both. The workflow installs them; elsewhere one that is missing gets a stand-in.
TOOLS = {name: path if os.path.exists(path) else '/bin/true' for name, path in (
    ('ffmpeg', '/usr/bin/ffmpeg'), ('aplay', '/usr/bin/aplay'))}


def without(name, *words):
    """Drop-in lines that take away the installer's lines of this name that contain one of the words."""
    lines = [line for line in private_install.SANDBOX if line.startswith(name + '=')]
    kept = [line for line in lines if not any(word in line for word in words)]
    assert len(kept) < len(lines), f'{name} has no such line any more'
    return [f'{name}=', *kept]


def installer_check(network_control, engine=None, missing=0):
    """Run the check that the installer makes before a change. Return its refusal, or ''.

    missing: how many of the last folders on the way to the player's state are not there yet.
    """
    said = []

    class Installer(private_install.Installer):
        def say(self, message):
            said.append(message)

    with tempfile.TemporaryDirectory(dir=Path.home()) as folder:
        library = Path(folder, 'music')
        library.mkdir()
        state_folder = Path(folder, '.local/state/cassist-player')  # As in a real install.
        [state_folder, *state_folder.parents][missing].mkdir(parents=True, exist_ok=True)
        # Without a built engine, as before a first install, the player's launcher is not tried.
        entry = {'commit': '0' * 40, 'library': str(library), 'mount': '', 'place': '', 'lan': None,
                 'sound': 'direct' if network_control else 'pulse', **TOOLS}
        if network_control:
            entry['lan'] = {'address': '192.0.2.77', 'port': 8443, 'state': str(state_folder)}
        environment = {**os.environ, 'XDG_DATA_HOME': f'{folder}/data'}
        installer = Installer(Path(__file__).resolve().parents[3], environment)
        installer.root.mkdir(parents=True)  # As in a real install. The check says nothing about a missing one.
        if engine:
            (installer.versions / entry['commit']).mkdir(parents=True)
            shutil.copy(engine, installer.versions / entry['commit'] / private_install.BINARY)
        try:
            installer.rehearse(entry)
        except private_install.Refused as error:
            return str(error)
    if said:  # It could not test the service. That is no answer.
        raise AssertionError(said)
    return ''


def restricted():
    """Whether AppArmor keeps an ordinary user from using user namespaces, as Ubuntu does since 24.04."""
    try:
        return Path('/proc/sys/kernel/apparmor_restrict_unprivileged_userns').read_text().strip() == '1'
    except FileNotFoundError:
        return False


def note(kind, text):
    """Show it on the page of the workflow run, not only in the log."""
    system = platform.freedesktop_os_release()['PRETTY_NAME']
    print(f'::{kind} title={system}::{text}', flush=True)


def systemctl(*words, check=True):
    return subprocess.run(['systemctl', '--user', *words], check=check, capture_output=True, text=True,
                          timeout=60).stdout.strip()


def state(kind):
    return systemctl('show', '-p', 'ActiveState', '--value', f'{NAME}.{kind}')


def until(what, limit=20):
    end = time.monotonic() + limit
    while time.monotonic() < end:
        value = what()
        if value:
            return value
        time.sleep(.1)
    raise AssertionError(f'not within {limit} s: {systemctl("status", NAME + ".*", check=False)}')


class Stock(unittest.TestCase):
    """Before the workflow changes the system.

    The installer uses one text for several causes, so this alone does not prove that AppArmor is
    the reason. Listener starts with the same check, after only that limit was lifted.
    """

    def test_the_installer_says_clearly_whether_its_sandbox_works_here(self):
        for network_control in (False, True):
            with self.subTest(network_control=network_control):
                self.check(installer_check(network_control))

    def check(self, refusal):
        if restricted():
            self.assertIn('AppArmor limits user namespaces', refusal,
                          'The limit is on, but the installer did not name it.')
            self.assertIn('were not weakened', refusal)
            reasons = [private_install.CHECK_FAILURES[code].format(code) for code in private_install.NEED_NAMESPACES]
            self.assertTrue(any(reason in refusal for reason in reasons), refusal)
            note('warning', f'The player cannot be installed on this system as it is. The installer says: {refusal}')
        else:
            self.assertEqual(refusal, '')
            note('notice', 'The sandbox of the player works on this system as it is.')


class Service(unittest.TestCase):
    """Runs the installer's service with a small program in the player's place."""

    @classmethod
    def setUpClass(cls):
        if not CARDS.is_dir():
            raise AssertionError(f'{CARDS} is missing. The workflow makes an empty one.')
        if not os.path.ismount(DRIVE) or not os.access(DRIVE, os.W_OK):
            raise AssertionError(f'{DRIVE} is not a drive of this user. The workflow makes one.')
        for network_control in (False, True):
            refusal = installer_check(network_control)
            if refusal:
                raise AssertionError(f'Network control {"on" if network_control else "off"}: {refusal}')

    def setUp(self):
        self.outside = tempfile.TemporaryDirectory(dir='/tmp')  # Must not be visible in the service.
        self.addCleanup(self.outside.cleanup)
        # Like ~/.local with its share and state. The player's own folders lie below, beside those of others.
        local = tempfile.TemporaryDirectory(dir=Path.home())
        self.addCleanup(local.cleanup)
        self.local = Path(local.name)
        self.share, self.states = self.local / 'share', self.local / 'state'
        self.share.mkdir()
        self.states.mkdir()
        self.install = tempfile.TemporaryDirectory(dir=self.share)  # Stands in for the install folder.
        self.addCleanup(self.install.cleanup)
        # Not in the install folder: with network control, the service sees it only if the unit names it.
        music = tempfile.TemporaryDirectory(dir=Path.home())
        self.addCleanup(music.cleanup)
        self.library = Path(music.name)
        Path(self.library, 'track.flac').touch()
        state_folder = tempfile.TemporaryDirectory(dir=self.states)
        self.addCleanup(state_folder.cleanup)
        self.state_folder = state_folder.name
        for name, kind in (('UNIT', 'service'), ('SOCKET', 'socket')):  # Never the names of a real player.
            patch = unittest.mock.patch.object(private_install, name, f'{NAME}.{kind}')
            patch.start()
            self.addCleanup(patch.stop)
        self.report_path = OWN / f'{NAME}.json'
        self.given = {'write': [], 'connect': [], 'open': [], 'memory': -1, 'read': [], 'list': [], 'launch': {}}
        with socket.create_server(('127.0.0.1', 0)) as free:
            self.port = free.getsockname()[1]
        self.addCleanup(self.remove)

    def remove(self):
        for kind in ('socket', 'service'):
            systemctl('stop', f'{NAME}.{kind}', check=False)
            (UNITS / f'{NAME}.{kind}').unlink(missing_ok=True)
        shutil.rmtree(UNITS / f'{NAME}.service.d', ignore_errors=True)
        systemctl('daemon-reload')
        systemctl('reset-failed', f'{NAME}.*', check=False)
        self.report_path.unlink(missing_ok=True)

    def units(self, lan=True, address='127.0.0.1', socket_unit=lambda text: text, stdin='null', changes=(),
              library=None, sound='direct'):
        """Write the installer's own units, with or without network control, and a drop-in for this test."""
        folder = UNITS / f'{NAME}.service.d'
        folder.mkdir(parents=True, exist_ok=True)
        self.entry = entry = {'library': library or str(self.library), 'mount': '', 'place': '', 'device': 'default',
                 'sound': sound, **TOOLS,
                 'lan': {'address': address, 'port': self.port, 'state': self.state_folder} if lan else None}
        installer = private_install.Installer('/')
        entry['mount'] = installer.drive(entry['library'])  # As install records it.
        entry['place'] = installer.music_place(entry)
        binary = Path(self.install.name, 'current', private_install.BINARY)
        binary.parent.mkdir(exist_ok=True)
        payload = binary.with_name(PAYLOAD.name)  # The checkout may be hidden with the home folder.
        shutil.copy(PAYLOAD, payload)
        words = ('/usr/bin/python3', '-B', str(payload), str(self.report_path), json.dumps(self.given))
        binary.write_text(f'#!/bin/sh\nexec {shlex.join(words)} "$@"\n')  # With the player's own words behind.
        binary.chmod(0o700)
        (UNITS / f'{NAME}.service').write_text(private_install.unit_text(binary, entry))
        if lan and socket_unit:
            text = private_install.socket_text(binary.parents[1], entry['lan'])
            (UNITS / f'{NAME}.socket').write_text(socket_unit(text))
        (folder / 'test.conf').write_text('\n'.join((
            '[Service]', 'RestartSec=2', f'StandardInput={stdin}', *changes, '')))
        systemctl('daemon-reload')

    def start(self):
        self.report_path.unlink(missing_ok=True)
        systemctl('restart', f'{NAME}.service')
        return self.report()

    def report(self):
        until(self.report_path.exists)
        return json.loads(self.report_path.read_text())

    def ask(self, limit=20):
        """The process that answers. A connection closed without an answer is an error."""
        with socket.create_connection(('127.0.0.1', self.port), limit) as client:
            answer = client.recv(32)
        self.assertRegex(answer, rb'^[1-9][0-9]*\n$')
        return int(answer)

    def refused(self):
        with self.assertRaises(ConnectionRefusedError):
            self.ask(2)


class Listener(Service):
    def test_passed_to_the_player(self):
        self.units()
        report = self.start()
        self.assertEqual((report['listen_fds'], report['names'], report['listening']), (1, 'cassist-lan', 1))
        self.assertEqual(report['child_after'], [])
        self.assertEqual(self.ask(), report['pid'])
        self.assertEqual(str(report['pid']), systemctl('show', '-p', 'MainPID', '--value', f'{NAME}.service'))
        accepted = json.loads(self.report_path.read_text())['accepted']
        self.assertTrue(accepted.pop('cloexec'))
        self.assertEqual(set(accepted.values()), {'ok'})

    def outside_sockets(self, sound):
        """Sockets of other programs that answer this user, by the way they would be reached."""
        found = {'in /tmp': [f'{self.outside.name}/other'], 'without a file': [f'@{NAME}']}
        for (address,) in found.values():
            other = socket.socket(socket.AF_UNIX)
            self.addCleanup(other.close)
            other.bind(address.replace('@', '\0', 1))
            other.listen()
        rows = [line.split() for line in Path('/proc/net/unix').read_text().splitlines()[1:]]
        # Flag 10000: it listens. Other kinds, such as the log's, are not connected to.
        paths = sorted({row[7] for row in rows
                        if len(row) == 8 and row[3] == '00010000' and row[7].startswith('/run/')})
        own = f'{RUN}/'
        found['in the runtime folder'] = [path for path in paths if path.startswith(own)
                                          and path[len(own):].partition('/')[0] not in seen(sound)]
        found['in /run'] = [path for path in paths if not path.startswith(own)]
        found = {place: [path for path in items if probe.attempt(lambda: probe.connect(path)) == 'ok']
                 for place, items in found.items()}
        for place, items in found.items():
            self.assertTrue(items, f'Nothing answers {place}, so nothing would be proven.')
        return found

    def shared_memory(self):
        """A System V segment of this user, as other programs have."""
        libc = ctypes.CDLL(None, use_errno=True)
        number = libc.shmget(0, 4096, 0o1600)  # A new private one.
        self.assertGreaterEqual(number, 0)
        self.addCleanup(libc.shmctl, number, 0, None)  # Removes it.
        self.assertEqual(probe.attempt(lambda: probe.attach(number)), 'ok')
        return number

    def test_the_running_player_is_protected(self):
        self.protected(lan=False, sound='direct')

    def test_the_running_player_is_protected_with_a_sound_server(self):
        self.protected(lan=False, sound='pulse')

    def test_the_running_player_is_protected_with_network_control(self):
        self.protected(lan=True, sound='direct')

    def protected(self, lan, sound):
        """Everything here is measured in the main process. That the check at the start passed is not enough."""
        sockets = self.outside_sockets(sound)
        read_only = [str(Path.home()), self.install.name, str(self.library), str(RUN)]
        for folder in read_only:
            self.assertEqual(probe.attempt(lambda: probe.create_in(folder)), 'ok', folder)
        terminal, device = pty.openpty()  # Like a terminal in which the owner works.
        self.addCleanup(os.close, terminal)
        self.addCleanup(os.close, device)
        terminals = [os.ttyname(device), '/dev/ptmx']
        for path in terminals:
            self.assertEqual(probe.attempt(lambda: probe.open_device(path)), 'ok', path)
        private = []  # Like any other files of the owner, also right beside the player's own folders.
        for folder in (Path.home(), self.local, self.share, self.states):
            file = tempfile.NamedTemporaryFile(dir=folder)
            self.addCleanup(file.close)
            self.assertEqual(probe.attempt(lambda: probe.read_file(file.name)), 'ok')
            private.append(file.name)
        homes = [str(folder) for folder in ('/home', Path.home(), self.local, self.share, self.states)
                 if lan and os.path.isdir(folder)]
        self.given |= {'write': [*read_only, str(OWN), self.state_folder], 'connect': sum(sockets.values(), []),
                       'open': terminals, 'memory': self.shared_memory(), 'read': private,
                       'list': [*homes, str(self.library)]}
        self.units(lan=lan, sound=sound)
        report = self.start()

        mode = f'network control {"on" if lan else "off"}, {sound}'

        def claim(name, value, good):
            with self.subTest(name):
                print('PASS' if good else 'FAIL', f'{mode}: {name}: {value}', flush=True)
                self.assertTrue(good, value)

        for name, number in report['namespaces'].items():  # Not ipc: what matters there is tested below.
            claim(f'own {name} namespace', number, number != os.stat(f'/proc/self/ns/{name}').st_ino)
        for place, paths in sockets.items():
            results = {path: report['connect'][path] for path in paths}
            # Any other error, such as a busy program, proves nothing.
            refusal = 'ECONNREFUSED' if place == 'without a file' else 'ENOENT'
            claim(f'no socket {place}', results, set(results.values()) == {refusal})
        claim('no terminals', report['open'], set(report['open'].values()) == {'ENOENT'})
        claim('no shared memory of others', report['memory'], report['memory'] == 'EPERM')
        claim('read-only home, install, music and runtime folders', report['write'],
              report['write'] == {**dict.fromkeys(read_only, 'EROFS'), str(OWN): 'ok',
                                  self.state_folder: 'ok' if lan else 'EROFS'})
        music = report['list'].pop(str(self.library))
        claim('the music is there', music, music == ['track.flac'])
        claim('no core files', report['core'], report['core'] == [0, 0])
        if lan:
            claim('no other file of the home folder', report['read'],
                  report['read'] == dict.fromkeys(private, 'ENOENT'))
            wanted = {str(Path.home()): {self.local.name, self.library.name}, str(self.local): {'share', 'state'},
                      str(self.share): {Path(self.install.name).name},
                      str(self.states): {Path(self.state_folder).name}}
            if Path('/home') in Path.home().parents:
                wanted['/home'] = {Path.home().relative_to('/home').parts[0]}
            claim('home folders with only its own', report['list'],
                  {folder: set(names) for folder, names in report['list'].items()} == wanted)
            claim('can limit ffmpeg', report['limit_itself'], report['limit_itself'] == 'ok')
        else:  # Known and documented: without network control it can read, but not send.
            claim('home folder can be read', report['read'], report['read'] == dict.fromkeys(private, 'ok'))
        names = set(report['runtime_folder'])
        claim('runtime folder with only what is needed', sorted(names),
              {private_install.RUNTIME} <= names <= seen(sound))
        for folder, (identity, names) in report['temporary'].items():
            claim(f'own empty {folder}', names, not names and identity != probe.folder_identity(folder))
        claim('only local sockets', report['socket'], report['socket'] == {
            'AF_UNIX': 'ok', 'AF_INET': 'EAFNOSUPPORT', 'AF_INET6': 'EAFNOSUPPORT'})
        claim('system call filter', report['seccomp'], report['seccomp'] == '2')
        limit = Path('/proc/sys/kernel/io_uring_disabled')  # Not 0: the kernel may be the reason for EPERM.
        print('kernel.io_uring_disabled:', limit.read_text().strip() if limit.exists() else 'not known')
        claim('no io_uring', report['uring_inet'], report['uring_inet'] == 'EPERM')
        if 'ffmpeg_tcp' in report:
            claim('no network for ffmpeg', report['ffmpeg_tcp'],
                  'Address family not supported' in report['ffmpeg_tcp'][1])

    def test_the_installer_can_read_what_is_in_force(self):
        """It judges other files by what systemd reports, and each version words that itself."""
        for lan in (False, True):
            self.units(lan=lan)
            self.start()
            for name in (*private_install.RELIED_ON, 'SystemCallFilter'):
                with self.subTest(name, lan=lan):
                    value = systemctl('show', '--all', '-p', name, '--value', f'{NAME}.service')
                    self.assertIs(private_install.in_place(name, value, str(RUN)), True, value[:300])

    def test_a_missing_protection_stops_the_start(self):
        """The check in the service file refuses, and the installer gives the right reason.

        Not here: 84. systemd makes a user namespace by itself for the other lines.
        """
        installer = private_install.Installer('/')
        other = Path(tempfile.mkdtemp(dir=Path.home()))  # Any other folder of the owner.
        self.addCleanup(other.rmdir)
        beside = self.share / 'other'
        beside.mkdir()
        cases = [
            (70, ['ProtectHome=no'], {}),
            (71, ['SystemCallFilter=', 'SystemCallFilter=~' + ' '.join(
                (*private_install.IO_URING, *private_install.IPC))], {}),
            (71, ['LockPersonality=no'], {}),
            (72, [], {'library': f'{self.library}/gone'}),
            (75, without('SystemCallFilter', 'io_uring_setup'), {}),
            (76, ['ReadOnlyPaths=', 'ReadWritePaths=' + quote(str(self.library))], {}),
            (77, ['BindReadOnlyPaths=%t/systemd'], {}),
            (78, without('TemporaryFileSystem', '=/tmp:'), {}),
            (79, ['PrivateNetwork=no'], {}),
            (80, ['BindPaths=', *(line for line in private_install.SANDBOX if line.startswith('BindPaths='))], {}),
            (81, without('TemporaryFileSystem', '=/dev:'), {}),
            (82, ['BindReadOnlyPaths=/run/systemd'], {}),
            (83, ['ProtectSystem=no'], {}),
            (98, ['RestrictSUIDSGID=yes'], {}),  # It blocks openat2(), with which the player opens music.
            (98, ['RestrictSUIDSGID=yes'], {'lan': True}),
            (86, ['RestrictAddressFamilies='], {}),
            (87, ['RestrictNamespaces=no'], {}),
            (88, without('SystemCallFilter', 'shmget'), {}),
            (89, ['SystemCallErrorNumber='], {}),
            (90, ['BindPaths='], {}),
            (91, ['LimitCORE=infinity'], {}),
            (91, ['LimitCORE=infinity'], {'lan': True}),
            (92, ['ProtectHome=read-only'], {'lan': True}),
            (92, ['BindReadOnlyPaths=' + quote(str(other))], {'lan': True}),
            (92, ['BindReadOnlyPaths=' + quote(str(self.local))], {'lan': True}),
            (92, ['BindReadOnlyPaths=' + quote(str(self.share))], {'lan': True}),
            (92, ['BindReadOnlyPaths=' + quote(str(beside))], {'lan': True})]
        for code, changes, entry in cases:
            with self.subTest(code, changes=changes, **entry):
                self.fails_to_start(['Restart=no', *changes], **{'lan': False, **entry})
                self.assertIn(private_install.CHECK_FAILURES[code], installer.start_failure())

    def fails_to_start(self, changes, **entry):
        self.units(changes=changes, **entry)
        self.report_path.unlink(missing_ok=True)
        systemctl('restart', f'{NAME}.service', check=False)
        until(lambda: state('service') == 'failed')
        self.assertFalse(self.report_path.exists())

    def test_why_the_unit_names_seccomp(self):
        """Without that line, a service of an older systemd cannot limit ffmpeg.

        The player starts all the same: it keeps network control off then, and the music goes on.
        """
        lines = [line for line in private_install.SANDBOX if line.startswith('SystemCallFilter=')]
        self.assertNotIn('SystemCallFilter=seccomp', lines)  # Only with network control.
        self.units(changes=['SystemCallFilter=~seccomp'])
        self.assertEqual(self.start()['limit_itself'], 'EPERM')  # So the test can tell.
        self.units(changes=['SystemCallFilter=', *lines])
        # What systemd made of the lines. Its groups contain others, so their names alone do not tell.
        listed = 'seccomp' in systemctl('show', '-p', 'SystemCallFilter', '--value', f'{NAME}.service').split()
        self.assertEqual(self.start()['limit_itself'], 'ok' if listed else 'EPERM')
        note('notice', 'This systemd allows seccomp to services by itself, so the line is not needed here.' if listed
             else 'This systemd does not allow seccomp to services by itself. The line is needed here.')

    def from_outside(self):
        """What the installer, looking at the running player, finds missing of its protection."""
        installer = private_install.Installer('/')
        installer.root = Path(self.install.name)
        weak = installer.running_weakness(self.entry)
        if weak:  # Name the mounts, so that one run is enough to find the cause.
            table = Path('/proc', installer.service()['MainPID'], 'mountinfo').read_text().splitlines()
            for fields in map(str.split, table):
                if fields[4] == '/' or Path(fields[4]).parts[1] in ('home', 'root', 'run', 'dev', 'tmp', 'var', 'mnt'):
                    print('MOUNT', *fields[:6], fields[fields.index('-') + 1], file=sys.stderr)
        return weak

    def test_the_installer_sees_the_protection_from_outside(self):
        for lan, sound in ((False, 'pulse'), (False, 'direct'), (True, 'direct')):
            with self.subTest(lan=lan, sound=sound):
                self.units(lan=lan, sound=sound)
                self.start()
                self.assertEqual(self.from_outside(), [])
                # The check at the start does not look there, so this service runs.
                self.units(lan=lan, sound=sound, changes=['BindReadOnlyPaths=/usr/share:/mnt'])
                self.start()
                self.assertEqual(self.from_outside(), ['ProtectSystem'])

    def test_music_on_a_drive(self):
        """In a folder below the drive, on the drive itself, and through a link to it."""
        folder = Path(tempfile.mkdtemp(dir=DRIVE))
        self.addCleanup(shutil.rmtree, folder)
        (folder / 'Music').mkdir()
        (folder / 'Music/track.flac').touch()
        link = self.local / 'link'
        link.symlink_to(folder / 'Music')
        for library in (folder / 'Music', DRIVE, link):
            for lan in (False, True):
                with self.subTest(library=str(library), lan=lan):
                    self.given |= {'list': [str(library)], 'write': [str(library)]}
                    self.units(lan=lan, library=str(library))
                    self.assertEqual(self.entry['mount'], str(DRIVE))
                    report = self.start()
                    self.assertEqual(report['list'], {str(library): sorted(os.listdir(library))})
                    self.assertEqual(report['write'], {str(library): 'EROFS'})
                    self.assertEqual(self.from_outside(), [])

    def test_music_outside_the_home_folders(self):
        library = '/usr/share'  # There on every system, and like a drive in /mnt or /media it is not hidden.
        self.given['list'] = [library]
        for lan in (False, True):
            with self.subTest(lan=lan):
                self.units(lan=lan, library=library)
                self.assertEqual(self.start()['list'], {library: sorted(os.listdir(library))})

    def test_network_control_can_be_turned_on_for_the_first_time(self):
        """Before that, nobody has made the folder for the player's state, perhaps not even ~/.local."""
        for missing in (1, 2, 3):
            with self.subTest(missing=missing):
                self.assertEqual(installer_check(True, missing=missing), '')

    def test_starts_without_a_usable_socket(self):
        self.units()
        with socket.create_server(('127.0.0.1', self.port)):
            self.assertEqual(self.start()['listen_fds'], 0)
            self.assertEqual((state('service'), state('socket')), ('active', 'failed'))
        self.assertEqual(self.start()['listen_fds'], 1)  # An ordinary restart repairs it.

    def test_starts_without_a_socket_unit(self):
        for lan in (False, True):  # Network control is off, or its unit is missing.
            with self.subTest(lan=lan):
                self.units(lan=lan, socket_unit=None)
                self.assertEqual(self.start()['listen_fds'], 0)

    def test_foreign_address_gives_no_error(self):
        self.units(address='192.0.2.77')
        self.assertEqual(self.start()['address'][0], '192.0.2.77')

    def test_a_stop_also_closes_the_port(self):
        self.units()
        self.start()
        systemctl('stop', f'{NAME}.service')
        until(lambda: state('socket') == 'inactive')
        self.refused()
        self.assertEqual(state('service'), 'inactive')

    def test_without_its_ties_a_connection_starts_a_stopped_player(self):
        """Records why the socket unit has PartOf= and BindsTo=."""
        self.units(socket_unit=lambda text: re.sub(r'(?m)^(PartOf|BindsTo)=.*\n', '', text))
        first = self.start()['pid']
        systemctl('stop', f'{NAME}.service')
        self.report_path.unlink()
        answered = self.ask()
        self.assertNotEqual(answered, first)
        self.assertEqual(answered, self.report()['pid'])

    def test_crash(self):
        """The pause before a restart is not cut short, and the port works again afterwards."""
        self.units()
        first = self.start()['pid']
        self.report_path.unlink()
        os.kill(first, signal.SIGKILL)
        began = time.monotonic()
        until(lambda: state('service') == 'activating')
        try:
            print('waiting client got', self.ask())
        except (ConnectionError, AssertionError) as error:  # Any of these is allowed. What follows is not.
            print('waiting client got no answer:', type(error).__name__)
        until(lambda: state('service') == 'active')
        self.assertGreater(time.monotonic() - began, 1.5)
        answered = self.ask()
        self.assertNotEqual(answered, first)
        self.assertEqual(answered, self.report()['pid'])

    def test_stdin_socket_depends_on_the_socket(self):
        """Records why StandardInput=socket was not chosen."""
        self.units(stdin='socket', socket_unit=None)
        systemctl('start', f'{NAME}.service', check=False)
        time.sleep(3)
        self.assertFalse(self.report_path.exists())
        self.assertNotEqual(state('service'), 'active')
        print('no socket:', systemctl('show', '-p', 'ActiveState,SubState,Result,NRestarts', f'{NAME}.service'))
        self.units(stdin='socket')  # The same service starts once there is one.
        self.assertTrue(self.start()['stdin_is_socket'])



class Launcher(Service):
    """The engine's real launcher, which the player uses for ffmpeg with network control on.

    Its exit codes: 126 if it set the limits and then found no program to start, 124 if this system
    can never set them. The unit names seccomp for this; without that line the result depends on systemd.
    """

    def setUp(self):
        super().setUp()
        self.engine = Path(os.environ['CASSIST_ENGINE'])
        self.assertEqual(TOOLS['ffmpeg'], '/usr/bin/ffmpeg', 'Not with a stand-in.')

    def results(self, changes=()):
        folder = Path(self.install.name)
        shutil.copy(self.engine, folder / 'engine')
        shutil.copy(SAMPLE, folder / 'silence.flac')
        self.given |= {'launcher': str(folder / 'engine'), 'launch': {
            'nothing': [None, ['/']],
            # As decoder_command() in engine/src/local_player/audio/process.rs does it.
            'ffmpeg': [str(folder / 'silence.flac'), [
                '/usr/bin/ffmpeg', '-nostdin', '-hide_banner', '-loglevel', 'quiet', '-filter_threads', '1',
                '-threads', '1', '-protocol_whitelist', 'file', '-codec_whitelist', 'flac', '-vn', '-sn', '-dn',
                '-f', 'flac', '-i', 'file:/proc/self/fd/0', '-map', '0:a:0', '-ac', '2', '-ar', '48000',
                '-c:a', 'pcm_f32le', '-f', 'f32le', 'pipe:1']]}}
        self.units(changes=changes)
        return self.start()['launch']

    def allowed_without_the_line(self):
        """Whether this systemd allows seccomp to services by itself. Leaves the unit without the line."""
        lines = [line for line in private_install.SANDBOX if line.startswith('SystemCallFilter=')]
        changes = ['SystemCallFilter=', *lines]
        self.units(changes=changes)
        return changes, 'seccomp' in systemctl(
            'show', '-p', 'SystemCallFilter', '--value', f'{NAME}.service').split()

    def test_limits_ffmpeg_in_the_service(self):
        results = self.results()
        self.assertEqual(results['nothing'], [126, 0])
        code, decoded = results['ffmpeg']
        self.assertEqual(code, 0)
        self.assertGreater(decoded, 0)

    def test_needs_the_line_in_the_unit(self):
        self.assertEqual(self.results(['SystemCallFilter=~seccomp'])['nothing'], [124, 0])  # So it can tell.
        changes, allowed = self.allowed_without_the_line()
        self.assertEqual(self.results(changes)['nothing'], [126 if allowed else 124, 0])
        note('notice', 'The engine can limit ffmpeg here ' + (
            'even without the seccomp line in the unit.' if allowed else 'only with the seccomp line in the unit.'))

    def test_the_installer_tries_it_before_network_control(self):
        _, allowed = self.allowed_without_the_line()
        for line, works in ((private_install.LAN_SANDBOX[1], True), ('SystemCallFilter=~seccomp', False),
                            ('SystemCallFilter=read', allowed)):  # The last one changes nothing.
            with self.subTest(line), unittest.mock.patch.object(
                    private_install, 'LAN_SANDBOX', (private_install.LAN_SANDBOX[0], line)):
                refusal = installer_check(True, self.engine)
                self.assertEqual(refusal, '') if works else self.assertIn(private_install.CHECK_FAILURES[93], refusal)


if __name__ == '__main__':
    if os.environ.get('GITHUB_ACTIONS') != 'true' or os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted':
        sys.exit('Runs only on a GitHub-hosted runner.')
    print(subprocess.run(['systemctl', '--version'], capture_output=True, text=True).stdout.splitlines()[0])
    if systemctl('is-system-running', '--wait', check=False) not in ('running', 'degraded'):
        sys.exit('No systemd user manager. This is a failure, not a skip.')
    if 'Listener' in sys.argv:
        note('notice', 'Tested with an empty /dev/snd. No sound is played.')
        for tool, path in TOOLS.items():
            if path == '/bin/true':
                note('warning', f'NOT TESTED: {tool} in the protected service. It is not installed here.')
    unittest.main(verbosity=2)
