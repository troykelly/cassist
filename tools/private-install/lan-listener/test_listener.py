#!/usr/bin/python3
# SPDX-License-Identifier: Apache-2.0
"""A listener passed by a real systemd user manager, in the installer's own sandbox.

Usage: test_listener.py Stock      what the installer says on this system as it is
       test_listener.py Listener   the listener, where the sandbox can be applied

Runs only on a throwaway GitHub runner. Apart from the installer's own short check it
touches only units named cassist-probe-*. docs/development.md says what this proves.
"""
import importlib.util, json, os, platform, signal, socket, subprocess, sys, tempfile, time, unittest
from pathlib import Path

PAYLOAD = Path(__file__).with_name('probe_payload.py').resolve()
NAME = f'cassist-probe-{os.getpid()}'
UNITS = Path(os.environ.get('XDG_RUNTIME_DIR', '/nonexistent')) / 'systemd/user'


def load_installer():
    path = Path(__file__).resolve().parents[1] / 'private_install.py'
    spec = importlib.util.spec_from_file_location('private_install', path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


private_install = load_installer()
SANDBOX = private_install.SANDBOX


def installer_check():
    """Run the check that the installer makes before a build. Return its refusal, or ''."""
    said = []

    class Installer(private_install.Installer):
        def say(self, message):
            said.append(message)

    with tempfile.TemporaryDirectory(dir=Path.home()) as folder:
        library = Path(folder, 'music')
        library.mkdir()
        entry = {'library': str(library), 'mount': '', 'ffmpeg': '/bin/true', 'aplay': '/bin/true'}
        environment = {**os.environ, 'XDG_DATA_HOME': f'{folder}/data'}
        installer = Installer(Path(__file__).resolve().parents[3], environment)
        installer.root.mkdir(parents=True)  # As in a real install. The check says nothing about a missing one.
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
        refusal = installer_check()
        if restricted():
            self.assertIn('AppArmor on Ubuntu', refusal, 'The limit is on, but the installer did not name it.')
            self.assertIn('were not weakened', refusal)
            self.assertRegex(refusal, r'\(exit (217|226)\)', 'Not the exit of a refused user namespace.')
            note('warning', f'The player cannot be installed on this system as it is. The installer says: {refusal}')
        else:
            self.assertEqual(refusal, '')
            note('notice', 'The sandbox of the player works on this system as it is.')


class Listener(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        refusal = installer_check()
        if refusal:
            raise AssertionError(refusal)

    def setUp(self):
        self.folder = tempfile.TemporaryDirectory(dir='/tmp')
        self.addCleanup(self.folder.cleanup)
        self.report_path = Path(self.folder.name) / 'report'
        with socket.create_server(('127.0.0.1', 0)) as free:
            self.port = free.getsockname()[1]
        self.addCleanup(self.remove)

    def remove(self):
        for kind in ('socket', 'service'):
            systemctl('stop', f'{NAME}.{kind}', check=False)
            (UNITS / f'{NAME}.{kind}').unlink(missing_ok=True)
        systemctl('daemon-reload')
        systemctl('reset-failed', f'{NAME}.*', check=False)

    def units(self, address='127.0.0.1', part_of=True, stdin='null', with_socket=True, wants=True):
        UNITS.mkdir(parents=True, exist_ok=True)
        if with_socket:
            (UNITS / f'{NAME}.socket').write_text('\n'.join((
                '[Unit]', f'PartOf={NAME}.service' if part_of else '',
                '[Socket]', f'ListenStream={address}:{self.port}', 'FreeBind=yes', 'Accept=no', 'Backlog=32',
                'FileDescriptorName=cassist-lan', '')))
        (UNITS / f'{NAME}.service').write_text('\n'.join((
            '[Unit]', 'StartLimitIntervalSec=0', f'Wants={NAME}.socket' if wants else '', f'After={NAME}.socket',
            '[Service]', 'Type=exec', 'ExecStartPre=/bin/true', f'ExecStart=/usr/bin/python3 {PAYLOAD} {self.report_path}',
            'Restart=on-failure', 'RestartSec=2', f'StandardInput={stdin}', 'StandardOutput=journal', *SANDBOX, '')))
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

    def test_passed_and_sandboxed(self):
        self.units()
        report = self.start()
        self.assertEqual((report['listen_fds'], report['names'], report['listening']), (1, 'cassist-lan', 1))
        self.assertEqual(report['socket'], {'AF_UNIX': 'ok', 'AF_INET': 'EAFNOSUPPORT', 'AF_INET6': 'EAFNOSUPPORT'})
        self.assertEqual((report['seccomp'], report['write_home']), ('2', 'EROFS'))
        self.assertNotEqual(report['uid_map'], ['0', '0', '4294967295'])  # A user namespace of its own.
        self.assertEqual(report['child_after'], [])
        self.assertEqual(self.ask(), report['pid'])
        accepted = json.loads(self.report_path.read_text())['accepted']
        self.assertTrue(accepted.pop('cloexec'))
        self.assertEqual(set(accepted.values()), {'ok'})
        if any('io_uring' in line for line in SANDBOX):
            self.assertEqual(report['uring_inet'], 'EPERM')
            limit = Path('/proc/sys/kernel/io_uring_disabled')  # Not 0: the kernel may be the reason for EPERM.
            print('kernel.io_uring_disabled:', limit.read_text().strip() if limit.exists() else 'not known')
        else:
            note('warning', f'The installer does not deny io_uring yet. TCP through it: {report["uring_inet"]}')

    def test_starts_without_a_usable_socket(self):
        self.units()
        with socket.create_server(('127.0.0.1', self.port)):
            self.assertEqual(self.start()['listen_fds'], 0)
            self.assertEqual((state('service'), state('socket')), ('active', 'failed'))
        self.assertEqual(self.start()['listen_fds'], 1)  # An ordinary restart repairs it.

    def test_starts_without_a_socket_unit(self):
        self.units(with_socket=False)
        self.assertEqual(self.start()['listen_fds'], 0)

    def test_foreign_address_gives_no_error(self):
        self.units(address='192.0.2.77')
        self.assertEqual(self.start()['address'][0], '192.0.2.77')

    def test_stop_with_part_of_also_closes_the_port(self):
        self.units()
        self.start()
        systemctl('stop', f'{NAME}.service')
        until(lambda: state('socket') == 'inactive')
        self.refused()
        self.assertEqual(state('service'), 'inactive')

    def test_without_part_of_a_connection_starts_a_stopped_player(self):
        self.units(part_of=False)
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
        self.units(stdin='socket', with_socket=False, wants=False)
        systemctl('start', f'{NAME}.service', check=False)
        time.sleep(3)
        self.assertFalse(self.report_path.exists())
        self.assertNotEqual(state('service'), 'active')
        print('no socket:', systemctl('show', '-p', 'ActiveState,SubState,Result,NRestarts', f'{NAME}.service'))
        self.units(stdin='socket')  # The same service starts once there is one.
        self.assertTrue(self.start()['stdin_is_socket'])


if __name__ == '__main__':
    if os.environ.get('GITHUB_ACTIONS') != 'true' or os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted':
        sys.exit('Runs only on a GitHub-hosted runner.')
    print(subprocess.run(['systemctl', '--version'], capture_output=True, text=True).stdout.splitlines()[0])
    if systemctl('is-system-running', '--wait', check=False) not in ('running', 'degraded'):
        sys.exit('No systemd user manager. This is a failure, not a skip.')
    unittest.main(verbosity=2)
