# SPDX-License-Identifier: Apache-2.0
"""Offline tests with a stub engine, stub system commands and a temporary home.

Manager and the stub systemd-run only answer questions; they protect nothing. So
every test here says what the tool does with an answer, not that systemd gives it.
Only RealProtectionTest runs our service's settings through a real systemd program.
Nothing here covers a real user manager, a sound card, or an install.
"""

from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stderr, redirect_stdout
import ast
import contextlib
import ctypes
import errno
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path
import re
import resource
import select
import shlex
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import time
import types
import unittest
import unittest.mock
import warnings

import private_install
from private_install import Failed, Installer, Refused, UNIT, quote, unit_text

TOOLS = ('git', 'sh', 'cat', 'cp', 'rm', 'mkdir', 'grep', 'chmod', 'sleep', 'timeout')
LIMIT = 60  # Seconds. Bounds a broken test; no passing test depends on it.
STUBS = {
    'systemd-run': r'''
for word; do printf '%s\0' "$word"; done >> "$S/rehearsal"
exit "$(cat "$S/rehearsal-exit" 2>/dev/null || echo 0)"''',
    'cargo': r'''
if [ "$1" = --version ]; then echo "cargo 1.2.3 (stub)"; exit; fi
echo "$* toolchain=$RUSTUP_TOOLCHAIN flags=${RUSTFLAGS-unset} home=$CARGO_HOME in=$(pwd)" >> "$S/cargo"
if [ -e "$S/leave-process" ]; then sleep 60 & echo $! > "$S/left"; fi
if [ -e "$S/fail-cargo-$1" ]; then echo "synthetic cargo failure" >&2; exit 101; fi
if [ -e "$S/slow-cargo" ]; then
  # Bounded here too, in case the test run itself is killed. --foreground keeps
  # these in cargo's process group.
  timeout --foreground 60 sh -c 'echo > "$1"' sh "$S/started" || exit 1
  timeout --foreground 60 cat "$S/gate" > /dev/null || exit 1
fi
if [ "$1" = build ]; then
  while [ $# -gt 0 ]; do
    case $1 in --manifest-path) m=${2%/*} ;; --target) t=$2 ;; --target-dir) d=$2 ;; esac
    shift
  done
  mkdir -p "$d/$t/release"
  cp "$m/engine.sh" "$d/$t/release/cassist-engine"
  chmod 755 "$d/$t/release/cassist-engine"
fi''',
    'rustc': r'''echo "release: $(cat "$S/rust")"; echo "host: aarch64-unknown-linux-gnu"''',
    'cc': 'exit 0',
    'ffmpeg': 'exit 0',
    'aplay': r'''
if [ "$1" = -L ]; then cat "$S/devices" 2>/dev/null; exit; fi
echo "$*" >> "$S/aplay"
cat > "$S/aplay-input"
[ "$3" != missing ] || { echo "Unknown PCM missing" >&2; exit 1; }
[ "$3" != busy ] || { echo "Device or resource busy" >&2; exit 1; }
case $3 in plughw:*) echo "Hardware PCM card 0 'Synthetic' device 0" >&2 ;;
*) cat "$S/sound" >&2 2>/dev/null || echo "Hardware PCM card 0 'Synthetic' device 0" >&2 ;; esac''',
}
# Every error name in the player's source must be in one of these or in the tool's
# BUSY. For a new one, decide: could a healthy player answer "status" with it?
# Yes: add it to BUSY. No: add it to ERRORS.
ERRORS = set('''
already_running client_io decoder_failed decoder_unavailable identity_clock_wrong identity_failed identity_in_use
identity_key_damaged identity_key_missing identity_no_space identity_unavailable identity_unsafe_directory
identity_unsafe_file internal invalid_arguments invalid_position invalid_response lan_address_invalid
lan_address_not_private lan_listener_ambiguous lan_listener_invalid lan_listener_missing lan_listener_not_passed
lan_listener_unknown lan_port_refused
announce_card_unknown announce_failed announce_needs_ipv4 announce_needs_lan_address announce_not_on_loopback announce_several_addresses
lan_player_not_offered
lan_no_thread pairing_authority_unavailable pairing_right_not_storable
lan_unavailable library_io library_unavailable malformed_request not_a_regular_file not_active not_configured not_found not_running
not_playing nothing_playable output_failed output_unavailable path_refused permission_denied player_unavailable request_too_large
runtime_directory_missing runtime_directory_refused server_io shutdown_incomplete shutting_down sleep_refused sleep_stale socket_refused
socket_unavailable state_directory_missing state_directory_refused state_option_missing track_changed
unsupported_device unsupported_kernel unsupported_type user_unavailable wrong_user
lan_address_missing lan_storage_slow lan_listener_failed lan_port_in_use lan_process_not_protected lan_service_ended
lan_failed lan_off lan_starting
pairing_store_damaged pairing_store_in_use pairing_store_invalid_identity pairing_store_other_identity pairing_store_too_large
pairing_store_unavailable pairing_store_unsafe_directory pairing_store_unsafe_file pairing_store_unsupported_version pairing_store_old_version
pairing_capacity pairing_failed pairing_no_place pairing_save_failed
pairing_save_invalid pairing_save_no_space pairing_save_too_large pairing_save_unknown
no_private_address home_networks_lost home_network_unknown network_card_unclear no_home_network restart_needed save_failed storage_full
storage_slow unsaved_removal owner_not_confirmed state_directory_not_closed lan_helpers_not_protected state_directory_entered state_directory_opened state_directory_unclear state_directory_check_slow state_directory_not_ready not_first_setup pairing_now lan_sound_not_direct
confirmation_unavailable lan_lock_unavailable
decoder_limits output_limits lan_helpers_slow lan_helpers_unclear lan_key_unprotected
restore_key_exists restore_other_begun restore_pairings_present restore_unfinished
backup_spool_failed backup_spool_not_in_memory
restore_folder_not_empty
address_changed identity_key_created lan_service_failed pairing_directory_in_use pairing_save_unconfirmed
speakers_address_refused speakers_or_device speakers_unavailable
source_cache_unavailable source_user_refused source_other_version source_unavailable source_no_space
'''.split())
# Found by the same search, but not error names: states, a warning from "list", an
# instruction to serde, two words in the list of pairings, and the two kinds of helper.
NOT_ERRORS = {'stopped', 'playing', 'paused', 'failed', 'list_truncated', 'snake_case', 'ended', 's', 'decoder', 'output',
              # Words of "player source".
              'audiobookshelf', 'books', 'podcasts', 'source',
              # A command, and a field of the status.
              'volume',
              # How the player repeats.
              'off', 'all', 'one',
              # The list of pairings: two rights, and one that nobody has used.
              'control', 'setup', 'never',
              # Why Home Assistant's page made a code, and a user's id that is not written.
              'first', 'lost', 'unknown',
              # What "status" found in place of a home network.
              'virtual', 'tunnel', 'mobile', 'public_address',
              # A format of ffmpeg.
              'pcm_f32le'}
ENGINE = r'''#!/bin/sh
# {label}
[ "$*" = "player capabilities" ] && {{ echo '{{"schema":2}}'; exit 0; }}
[ "$*" = "player status" ] || [ "$*" = "player list" ] || exit 64
[ -e {active} ] || {{ echo not_running >&2; exit 1; }}
if [ "$2" = list ]; then
  if [ -e {active}-list ]; then cat {active}-list >&2; exit 1; fi
  [ -e {active}-empty ] || echo song.flac
  exit 0
fi
busy=$(cat {active}-busy 2>/dev/null)
if [ "${{busy:-0}}" -gt 0 ]; then
  echo $((busy - 1)) > {active}-busy
  printf 'player_busy\nError: synthetic\n' >&2; exit 1
fi
lan=; [ -e {held} ] && lan=',"lan":{{"state":"running"}}'
echo '{{"state":"{state}","track":null,"renderedPositionMs":0,"error":null,"presentation":null'"$lan"'}}'
exit {code}
'''


def command_words(text):
    """The words of ExecStart= in a unit that this tool wrote, as systemd reads them."""
    line = re.search(r'^ExecStart=:?(.*)', text, re.M)
    return [quoted and re.sub(r'\\(x..|.)', lambda match: chr(int(match[1][1:], 16)) if len(match[1]) > 1 else match[1],
                              quoted[1:-1]).replace('%%', '%') or plain
            for quoted, plain in re.findall(r'("(?:[^"\\]|\\.)*")|([^\s"]+)', line[1])] if line else []


class Manager:
    """A user manager reduced to files: loaded unit, enabling link, active, pid.

    It answers in this process, because the tests ask it thousands of times.
    """

    def __init__(self, test):
        self.state, self.root, self.unit, self.link = test.state, test.root, test.unit, test.link
        self.socket = self.unit.with_name(private_install.SOCKET)

    def text(self, name, default=''):
        try:
            return (self.state / name).read_text()
        except FileNotFoundError:
            return default

    def systemctl(self, user, verb='', *args):
        if user == '--version':
            return 0, self.text('systemd', 'systemd 257 (257.13-1)\n+PAM\n'), ''
        if user != '--user':
            return 64, '', 'not the user manager'
        with (self.state / 'calls').open('a') as stream:
            print(user, verb, *args, file=stream)
        if (self.state / f'fail-{verb}').exists():
            return 1, '', f'synthetic {verb} failure\n'
        result = getattr(self, verb.replace('-', '_'))(*args) or 0
        return result if isinstance(result, tuple) else (result, '', '')

    def busctl(self, *args):
        if args[-1] == 'UnitPath':
            return 0, self.text('unit-path'), ''
        if (self.state / 'fail-show').exists():
            return 1, '', 'synthetic failure'
        if 'LoadUnit' in args:
            return 0, json.dumps({'type': 'o', 'data': ['/unit']}), ''
        words = command_words(self.text('loaded'))
        return 0, json.dumps({'type': 'a(sasbttttuii)', 'data': [[words[0], words, False, 0]] if words else []}), ''

    def loginctl(self, *_args):
        return 0, self.text('linger'), ''

    def is_system_running(self):
        return 0, self.text('manager'), ''

    def daemon_reload(self):
        for unit, loaded in ((self.unit, 'loaded'), (self.socket, 'socket-loaded')):
            (self.state / loaded).unlink(missing_ok=True)
            if unit.exists():
                shutil.copy(unit, self.state / loaded)

    def enable(self, _unit):
        if not self.unit.exists():
            return 1
        self.link.parent.mkdir(exist_ok=True)
        self.link.unlink(missing_ok=True)
        self.link.symlink_to(self.unit)

    def stop(self, unit):
        if unit == private_install.SOCKET:
            if not (self.state / 'stuck-socket').exists():
                (self.state / 'socket-active').unlink(missing_ok=True)
        elif not (self.state / 'stuck').exists():
            for name in ('active', 'port-held', 'socket-active'):  # BindsTo= in the socket.
                (self.state / name).unlink(missing_ok=True)

    def reset_failed(self, _unit):
        pass

    def is_enabled(self, _unit):
        return int(not self.link.is_symlink())

    def restart(self, _unit):
        if not (self.state / 'loaded').exists():
            return 5
        (self.state / 'pid').write_text(str(int(self.text('pid')) + 1))
        for name in ('active', 'port-held', 'socket-active'):
            (self.state / name).unlink(missing_ok=True)
        if (self.state / 'check-exit').exists():
            return 0  # As in reality: the shell was started, and what it finds comes later.
        if not os.access(self.root / 'current/cassist-engine', os.X_OK):
            return 1, '', 'cannot execute'
        (self.state / 'active').touch()
        if (self.state / 'socket-loaded').exists():  # Wants=: if it fails, the player starts all the same.
            if not (self.state / 'fail-socket').exists():
                (self.state / 'socket-active').touch()
                (self.state / 'port-held').touch()  # The player's own copy: it outlives the socket.

    def show_socket(self):
        fragment = self.text('socket-fragment') or (str(self.socket) if (self.state / 'socket-loaded').exists() else '')
        return 0, ''.join(f'{name}={value}\n' for name, value in {
            'DropInPaths': self.text('socket-drop-ins'), 'LoadState': 'loaded' if fragment else 'not-found',
            'FragmentPath': fragment,
            'Result': self.text('socket-result', 'success'),
            'ActiveState': 'active' if (self.state / 'socket-active').exists() else
            'failed' if (self.state / 'socket-result').exists() else 'inactive'}.items()), ''

    def show(self, _option, first, *_rest):
        if _rest and _rest[-1] == private_install.SOCKET:
            asked = {first, *_rest}
            code, out, err = self.show_socket()  # As systemctl: only what was asked for.
            return code, ''.join(line for line in out.splitlines(True) if line.partition('=')[0] in asked), err
        if first == 'NoNewPrivileges':
            return 0, self.text('in-force'), ''
        if first == 'ExecStartPre':
            status = self.text('check-exit')
            return 0, f'ExecStart={{ path=/bin/sh ; code=exited ; status={status} }}\n' if status else '', ''
        loaded = self.text('loaded', None)
        active, pid = (self.state / 'active').exists(), self.text('pid').strip()
        engine = self.root / 'current/cassist-engine'
        if active and engine.is_file() and b'crashloop' in engine.read_bytes():
            (self.state / 'pid').write_text(str(int(pid) + 1))
        fragment = self.text('fragment') or (str(self.unit) if loaded is not None else '')
        return 0, ''.join(f'{name}={value}\n' for name, value in {
            'DropInPaths': self.text('drop-ins'),
            'ControlGroup': '/unit' if (self.state / 'cgroup').exists() else '',
            'LoadState': 'loaded' if fragment else 'not-found', 'FragmentPath': fragment,
            'ExecMainCode': '1' if self.text('ended') else '0', 'ExecMainStatus': self.text('ended') or '0',
            'ActiveState': 'active' if active else 'inactive', 'MainPID': pid if active else '0',
            'NeedDaemonReload': 'yes' if self.unit.exists() and self.unit.read_text() != loaded else 'no',
        }.items()), ''


class Interrupted(KeyboardInterrupt):
    pass


def needs_core_files(test):
    """Core files must be possible for a case that forbids them. A hard limit of 0 cannot be raised again."""
    if resource.getrlimit(resource.RLIMIT_CORE)[1] != 0:
        return True
    reason = 'COULD NOT TEST that core files are noticed: the hard limit is already 0 here'
    if os.environ.get('GITHUB_ACTIONS'):
        test.fail(reason)  # There it must run.
    with test.subTest('core files'):  # Shown as skipped, while the other cases go on.
        test.skipTest(reason)
    return False


class PrivateInstallTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        """Commit a synthetic checkout once; each test copies the whole world."""
        if not (sys.platform == 'linux' and hasattr(os, 'pidfd_open') and Path('/proc/self/environ').exists()):
            raise unittest.SkipTest('the private installer and its tests need Linux with pidfd and /proc')
        temporary = tempfile.TemporaryDirectory(prefix='cassist-private-install-')
        cls.addClassCleanup(temporary.cleanup)
        cls.top = Path(temporary.name)
        cls.addClassCleanup(lambda: cls.unlock())
        cls.addClassCleanup(cls.end_processes)
        # A real sync is slow and proves nothing here; test_replacing_a_file_is_durable checks the order.
        sync = unittest.mock.patch('os.fsync')
        sync.start()
        cls.addClassCleanup(sync.stop)
        cls.world = cls.top / 'world'
        cls.home = cls.world / 'home $x %h'
        cls.checkout = cls.world / 'checkout'
        cls.music = cls.world / 'my music'
        cls.stubs = cls.world / 'bin'
        cls.state = cls.world / 'state'
        for path in (cls.home, cls.checkout / '.github/workflows', cls.music, cls.stubs, cls.state,
                     cls.world / 'run'):
            path.mkdir(parents=True)
        cls.data = cls.home / '.local/share'
        cls.root = cls.data / 'cassist-private-player'
        cls.unit = cls.home / '.config/systemd/user' / UNIT
        cls.link = cls.unit.parent / 'default.target.wants' / UNIT
        cls.command = cls.home / '.local/bin/cassist-engine'
        cls.env = {'HOME': str(cls.home), 'PATH': f'{cls.stubs}:{cls.command.parent}',
                   'XDG_RUNTIME_DIR': str(cls.world / 'run'),
                   'XDG_CONFIG_HOME': str(cls.home / '.config'), 'RUSTFLAGS': '--bad', 'GIT_DIR': '/nonexistent'}
        for tool in TOOLS:
            (cls.stubs / tool).symlink_to(shutil.which(tool))
        for name, body in STUBS.items():
            path = cls.stubs / name
            path.write_text(f'#!/bin/sh\nS={shlex.quote(str(cls.state))}\n{body}\n')
            path.chmod(0o755)
        for name, text in {'pid': '100', 'manager': 'running', 'linger': 'yes', 'rust': '1.2.3',
                           'mountinfo': '1 0 0:1 / / rw - synthetic none rw',
                           'meminfo': 'MemAvailable: 8000000 kB\nSwapFree: 0 kB',
                           'unit-path': json.dumps({'type': 'as', 'data': ['/etc/systemd/user', str(cls.unit.parent)]}),
                           }.items():
            (cls.state / name).write_text(text + '\n')
        (cls.music / 'song.flac').write_bytes(b'synthetic music')
        cls.git('init', '--quiet', '--template=')
        (cls.checkout / '.github/workflows/scaffold.yml').write_text("env:\n  RUSTUP_TOOLCHAIN: '1.2.3'\n")
        cls.commits = {}
        for label, state, code in (('one', 'stopped', 0), ('two', 'stopped', 0), ('three', 'stopped', 0),
                                   ('four', 'stopped', 0),
                                   ('five', 'stopped', 0), ('unhealthy', 'error', 1), ('crashloop', 'stopped', 0),
                                   ('failing', 'failed', 0)):
            (cls.checkout / 'engine.sh').write_text(ENGINE.format(
                label=label, state=state, code=code, active=shlex.quote(str(cls.state / 'active')),
                held=shlex.quote(str(cls.state / 'port-held'))))
            cls.git('add', '.')
            cls.git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                    '-c', 'commit.gpgsign=false', 'commit', '--quiet', '-m', label)
            cls.commits[label] = cls.git('rev-parse', 'HEAD').strip()
        cls.git('checkout', '--quiet', '--detach', cls.commits['one'])
        cls.git('repack', '-a', '-d', '--quiet')  # Fewer files to copy for each test.
        cls.save_world('fresh')

    @classmethod
    def end_processes(cls):
        """Kill whatever still runs with this run's unique folder in its environment."""
        mark, deadline = os.fsencode(cls.top), time.monotonic() + LIMIT
        while time.monotonic() < deadline:
            found = False
            for entry in Path('/proc').iterdir():
                if not entry.name.isdigit() or int(entry.name) == os.getpid():
                    continue
                try:
                    fd = os.pidfd_open(int(entry.name))  # First, so that its number cannot be reused.
                except OSError:
                    continue
                try:
                    if mark in (entry / 'environ').read_bytes():
                        signal.pidfd_send_signal(fd, signal.SIGKILL)
                        found = True
                except OSError:
                    pass
                finally:
                    os.close(fd)
            if not found:
                return
            time.sleep(0.01)
        raise AssertionError('A process started by these tests could not be ended.')

    @classmethod
    def git(cls, *args):
        env = {'PATH': os.environ['PATH'], 'HOME': str(cls.top), 'GIT_CONFIG_NOSYSTEM': '1'}
        # Automatic maintenance would detach and outlive the command.
        return subprocess.check_output(['git', '-c', 'maintenance.auto=false', '-c', 'gc.auto=0',
                                        '-C', str(cls.checkout), *args], env=env, text=True, timeout=LIMIT)

    @classmethod
    def unlock(cls):
        """The player, or uninstall, leaves its folder closed: open it so that it can be deleted."""
        folder = cls.home / '.local/state/cassist-player'
        if folder.is_dir() and not folder.is_symlink():
            folder.chmod(0o700)

    @classmethod
    def save_world(cls, name):
        shutil.copytree(cls.world, cls.top / name, symlinks=True)

    @classmethod
    def load_world(cls, name):
        cls.unlock()
        if cls.world.exists():
            shutil.rmtree(cls.world)
        shutil.copytree(cls.top / name, cls.world, symlinks=True)

    def setUp(self):
        self.load_world('fresh')
        self.children = {}
        self.addCleanup(self.end_processes)

    def installer(self, at=None, action=None, **options):
        tool = Installer(self.checkout, **{'env': self.env, 'system': 'Linux', 'machine': 'aarch64',
                                           'uid': 1000, 'bits': 64, **options})
        # No test waits for, or depends on, real time.
        now = [0.0]
        tool.now, tool.clock = now, lambda: now[0]
        tool.sleep = lambda seconds: now.__setitem__(0, now[0] + seconds)
        tool.stable_seconds, tool.health_seconds = 2, 5
        tool.build_seconds = LIMIT * 2
        tool.cgroups, tool.cargo_config = self.state / 'cgroup', self.state / 'cargo-config'
        tool.mountinfo = self.state / 'mountinfo'
        # The stub's player started when the stub last wrote this file.
        active = self.state / 'active'
        tool.process_start = lambda _pid: active.stat().st_mtime if active.exists() else None
        tool.processes, tool.card_folder = self.state / 'proc', self.state / 'snd'
        tool.home_folders = (self.home,)
        tool.kernel, tool.cards = self.state / 'kernel', self.state / 'cards'
        tool.hidden_folders = (self.world / 'hidden',)  # The tests themselves live in /tmp.
        tool.meminfo, tool.build_disk = self.state / 'meminfo', 0  # Ignore this machine's own room.
        tool.output, tool.steps = [], []
        manager, start = Manager(self), tool.run

        def run(argv, *args, **options):
            answer = getattr(manager, argv[0], None) if argv[0] in ('systemctl', 'busctl', 'loginctl') else None
            return answer(*argv[1:]) if answer else start(argv, *args, **options)
        tool.run = run

        def step(name):
            tool.steps.append(name)
            if len(tool.steps) - 1 == at:
                action()
        tool.say, tool.step = tool.output.append, step
        return tool

    def install(self, tool=None, **settings):
        tool = tool or self.installer()
        tool.install(**{'library': str(self.music), 'device': 'default', **settings})
        return tool

    def use(self, label):
        self.git('checkout', '--quiet', '--detach', self.commits[label])

    def upgrade_to(self, label):
        self.use(label)
        tool = self.installer()
        tool.upgrade()
        return tool

    def record(self):
        return json.loads((self.root / 'state.json').read_text())

    def tree(self, path=None):
        """Every path with its kind, mode and contents, to prove nothing changed."""
        result = {}
        path = path or self.home
        for item in sorted(path.rglob('*')):
            info = item.lstat()
            result[str(item.relative_to(path))] = (
                info.st_mode, os.readlink(item) if item.is_symlink()
                else item.read_bytes() if item.is_file() else None)
        return result

    def assert_music(self):
        self.assertEqual({path.name: path.read_bytes() for path in self.music.iterdir()},
                         {'song.flac': b'synthetic music'})

    def assert_running(self, active, previous=None):
        state = self.record()
        self.assertEqual((state['active']['commit'], (state['previous'] or {}).get('commit'), state['pending']),
                         (self.commits[active], self.commits[previous] if previous else None, None))
        self.assertEqual(os.readlink(self.root / 'current'), 'versions/' + self.commits[active])
        self.assertEqual(self.unit.read_text(),
                         unit_text(self.root / 'current/cassist-engine', state['active']))
        self.assertEqual((self.state / 'loaded').read_text(), self.unit.read_text())
        self.assertTrue((self.state / 'active').exists() and self.link.is_symlink())
        self.assertTrue(self.installer().status())
        self.assert_music()

    def assert_removed(self):
        self.assertFalse(self.root.exists() or self.unit.exists())
        self.assertFalse((self.state / 'active').exists() or self.link.is_symlink())
        self.assertEqual([path for path in self.tree() if 'cassist' in path], [])
        self.assert_music()

    def refuse(self, pattern, call, untouched=True):
        before = self.tree()
        with self.assertRaisesRegex(Refused, pattern) as caught:
            call()
        if untouched:
            self.assertEqual(self.tree(), before)
        return caught.exception.problems

    # Ordinary use

    def test_install_builds_the_locked_commit_and_starts_it(self):
        tool = self.install()
        self.assert_running('one')
        folder = self.root / 'versions' / self.commits['one']
        manifest = json.loads((folder / 'manifest.json').read_text())
        self.assertEqual(manifest['sha256'], private_install.digest(folder / 'cassist-engine'))
        self.assertEqual(stat.S_IMODE((folder / 'cassist-engine').stat().st_mode), 0o500)
        fetch, build = (self.state / 'cargo').read_text().splitlines()
        build_dir = self.root / 'build'
        self.assertEqual(fetch, f'fetch --locked --manifest-path {build_dir}/source/Cargo.toml --target '
                                f'aarch64-unknown-linux-gnu toolchain=1.2.3 flags=unset '
                                f'home={build_dir}/cargo-home in=/')
        for word in ('--locked', '--offline', '--release', 'toolchain=1.2.3', 'flags=unset'):
            self.assertIn(word, build.split())
        self.assertFalse((self.root / 'build').exists())
        self.assertEqual((self.state / 'aplay-input').read_bytes().strip(b'\0'), b'')  # Silence only.
        self.assertNotIn('linger', '\n'.join(tool.output))

    def test_repeat_does_not_rebuild_or_restart(self):
        self.install()
        before = self.tree(), (self.state / 'pid').read_text(), (self.state / 'cargo').read_text()
        tool = self.install()
        self.assertIn('Nothing to do', '\n'.join(tool.output))
        self.assertEqual((self.tree(), (self.state / 'pid').read_text(), (self.state / 'cargo').read_text()), before)

    def test_repeat_repairs_a_damaged_install(self):
        def stopped():
            (self.state / 'active').unlink()

        def edited():
            self.unit.write_text(self.unit.read_text().replace('strict', 'no'))

        def corrupt():
            binary = self.root / 'versions' / self.commits['one'] / 'cassist-engine'
            binary.chmod(0o700)
            binary.write_text('#!/bin/sh\nexit 1\n')

        self.install()
        for damage in (stopped, edited, corrupt, lambda: (self.root / 'current').unlink()):
            damage()
            self.install()
            self.assert_running('one')

    def test_changed_settings_can_be_rolled_back(self):
        self.install()
        self.install(device='plughw:CARD=Other')
        self.assertEqual(self.record()['active']['device'], 'plughw:CARD=Other')
        self.installer().rollback()
        self.assertEqual(self.record()['active']['device'], 'default')
        self.assert_running('one', 'one')

    def test_upgrade_then_manual_rollback_and_back(self):
        self.install()
        self.upgrade_to('two')
        self.assert_running('two', 'one')
        self.installer().rollback()
        self.assert_running('one', 'two')
        self.installer().rollback()
        self.assert_running('two', 'one')

    def test_old_versions_are_bounded_and_rollback_is_kept(self):
        self.install()
        for age, label in enumerate(('one', 'two', 'three', 'four', 'five')):
            if label != 'one':
                self.upgrade_to(label)
            os.utime(self.root / 'versions' / self.commits[label] / 'manifest.json', (age, age))
        self.assert_running('five', 'four')
        self.assertEqual({path.name for path in (self.root / 'versions').iterdir()},
                         {self.commits[label] for label in ('three', 'four', 'five')})

    def test_failed_upgrade_goes_back_automatically(self):
        self.install()
        self.upgrade_to('two')
        for label in ('unhealthy', 'crashloop'):
            with self.subTest(label), self.assertRaisesRegex(Failed, 'was put back and is healthy'):
                self.upgrade_to(label)
            self.assert_running('two', 'one')
        for failure in ('fail-cargo-fetch', 'fail-cargo-build'):
            (self.state / failure).touch()
            with self.subTest(failure), self.assertRaisesRegex(Failed, 'cargo'):
                self.upgrade_to('three')
            (self.state / failure).unlink()
            self.assert_running('two', 'one')

    def test_failed_first_install_leaves_no_service(self):
        self.use('unhealthy')
        with self.assertRaisesRegex(Failed, 'no earlier version'):
            self.install()
        self.assertFalse(self.unit.exists() or (self.root / 'current').is_symlink())
        self.assertFalse((self.state / 'active').exists() or self.link.is_symlink())
        self.use('one')
        self.install()
        self.assert_running('one')

    def test_failed_recovery_is_reported_then_repaired_by_a_repeat(self):
        self.install()
        (self.state / 'fail-restart').touch()
        with self.assertRaisesRegex(Failed, 'also failed'):
            self.upgrade_to('two')
        self.assertFalse(self.installer().status())
        self.assertEqual(self.record()['pending']['commit'], self.commits['two'])
        (self.state / 'fail-restart').unlink()
        self.upgrade_to('two')
        self.assert_running('two', 'one')

    def test_lost_terminal_does_not_stop_the_restore(self):
        class Gone(io.StringIO):
            def write(self, _text):
                raise OSError(5, 'Input/output error')

        self.install()
        self.use('unhealthy')
        tool = self.installer()
        del tool.say
        with redirect_stdout(Gone()), self.assertRaisesRegex(Failed, 'was put back and is healthy'):
            tool.upgrade()
        self.assert_running('one')

    def test_damaged_active_version_does_not_block_its_replacement(self):
        self.install()
        (self.state / 'fail-restart').touch()
        with self.assertRaises(Failed):
            self.upgrade_to('two')
        (self.state / 'fail-restart').unlink()
        (self.root / 'versions' / self.commits['one'] / 'cassist-engine').unlink()
        self.upgrade_to('two')
        self.assert_running('two', 'one')

    def test_uninstall_leaves_music_and_other_files(self):
        self.unit.parent.mkdir(parents=True)
        (self.unit.parent / 'other.service').write_text('[Service]\n')
        self.install()
        self.upgrade_to('two')
        self.installer().uninstall()
        self.assert_removed()
        self.assertTrue((self.unit.parent / 'other.service').exists())
        self.assertIn('Nothing to remove', self.uninstall_output())
        self.assertFalse(self.installer().status())

    def uninstall_output(self):
        tool = self.installer()
        tool.uninstall()
        return '\n'.join(tool.output)

    def test_uninstall_keeps_files_it_did_not_create(self):
        self.install()
        notes = self.root / 'versions' / self.commits['one'] / 'notes.txt'
        notes.write_text('mine')
        self.assertIn('did not create', self.uninstall_output())
        self.assertEqual(notes.read_text(), 'mine')
        self.assertFalse(self.unit.exists() or (self.state / 'active').exists())

    def test_lingering_is_explained_and_never_changed(self):
        (self.state / 'linger').write_text('no\n')
        self.assertIn('did not change it', '\n'.join(self.install().output))
        self.assertEqual((self.state / 'linger').read_text(), 'no\n')
        source = Path(private_install.__file__).read_text()
        self.assertNotRegex(source, r"\[[^\]]*'(sudo|enable-linger)'")

    # The command

    def assert_command(self, label):
        """The link leads to the program of this version, and works when started through it."""
        self.assertEqual(os.readlink(self.command), str(self.root / 'current/cassist-engine'))
        self.assertIn(f'# {label}\n', self.command.read_text())
        for program in (str(self.command), 'cassist-engine'):
            answer = subprocess.run([program, 'player', 'status'], env=self.env, cwd='/', capture_output=True,
                                    timeout=LIMIT)
            self.assertEqual((answer.returncode, json.loads(answer.stdout)['state']), (0, 'stopped'))

    def test_the_command_follows_the_current_version(self):
        text = '\n'.join(self.install().output)
        self.assertIn('To control the player, run: cassist-engine player status', text)
        self.assert_command('one')
        before = self.command.lstat()
        self.upgrade_to('two')
        self.assert_command('two')
        self.installer().rollback()
        self.assert_command('one')
        self.assertEqual(self.command.lstat(), before)  # Never replaced.
        self.command.unlink()
        self.assertIn('There is no command', '\n'.join(self.healthy_output()))
        self.use('one')
        self.install()  # Puts it back, though there is nothing else to do.
        self.assert_command('one')
        self.command.unlink()
        self.installer().rollback()
        self.assert_command('two')

    def test_a_foreign_command_is_never_touched(self):
        def file():
            self.command.write_text('mine')

        def link(target):
            return lambda: self.command.symlink_to(target)
        self.save_world('no command')
        current = 'cassist-private-player/current/cassist-engine'
        for make in (file, self.command.mkdir, link('/bin/true'), link('/nonexistent'), link(self.command.name),
                     link(f'/elsewhere/{current}'), link(f'../share/{current}'),
                     link(self.root / 'versions/x/cassist-engine')):
            self.load_world('no command')
            self.command.parent.mkdir(parents=True)
            make()
            before = self.tree(self.command.parent)
            tool = self.install()
            text = '\n'.join(tool.output)
            with self.subTest(before):
                self.assertIn(f'{self.command} already exists and was not created by this tool', text)
                self.assertIn(f"use the full path: '{self.root}/current/cassist-engine' player status", text)
                self.assert_running('one')
                self.upgrade_to('two')
                self.installer().rollback()
                self.assertIn('already exists', '\n'.join(self.healthy_output()))
                self.assertIn(f'Left {self.command}: this tool did not create it.', self.uninstall_output())
                self.assertEqual(self.tree(self.command.parent), before)
                self.assertFalse(self.root.exists() or self.unit.exists())

    def test_a_relative_link_is_foreign_from_every_folder(self):
        self.install()
        self.command.unlink()
        self.command.symlink_to('../share/cassist-private-player/current/cassist-engine')
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(self.command.parent)  # Where the link would lead to the program.
        self.assertIs(self.installer().our_command(), False)

    def test_a_command_made_or_changed_meanwhile_is_left(self):
        def replace():
            self.command.unlink(missing_ok=True)
            self.command.parent.mkdir(exist_ok=True)
            self.command.write_text('mine')
        tool = self.at('add command', replace)
        self.install(tool)
        self.assertIn('already exists', '\n'.join(tool.output))
        self.assertEqual(self.command.read_text(), 'mine')
        self.command.unlink()
        self.install()
        self.assert_command('one')
        tool = self.at('remove command', replace)
        tool.uninstall()
        self.assertIn(f'Left {self.command}', '\n'.join(tool.output))
        self.assertEqual(self.command.read_text(), 'mine')

    def test_a_failed_first_install_leaves_no_command(self):
        self.use('unhealthy')
        self.command.parent.mkdir(parents=True)
        self.command.symlink_to(self.root / 'current/cassist-engine')  # Left when the data was deleted by hand.
        with self.assertRaisesRegex(Failed, 'no earlier version'):
            self.install()
        self.assertFalse(self.command.is_symlink())
        self.command.write_text('mine')
        with self.assertRaisesRegex(Failed, 'no earlier version'):
            self.install()
        self.assertEqual(self.command.read_text(), 'mine')

    @unittest.skipIf(os.geteuid() == 0, 'root can write everywhere')
    def test_a_link_that_cannot_be_removed_does_not_block_the_next_install(self):
        self.command.parent.mkdir(parents=True)
        self.command.symlink_to(self.root / 'current/cassist-engine')
        self.command.parent.chmod(0o500)
        try:
            self.use('unhealthy')
            with self.assertRaisesRegex(Failed, 'so the service was removed'):
                self.install()
            self.use('one')
            self.install()
        finally:
            self.command.parent.chmod(0o700)
        self.assert_running('one')
        self.assert_command('one')

    def test_the_full_path_is_given_when_the_command_is_not_on_path(self):
        env = {**self.env, 'PATH': str(self.stubs)}
        profile = self.home / '.profile'
        profile.write_text('mine')
        for tool in (self.install(self.installer(env=env)), self.installer(env=env)):
            if not tool.output:
                tool.status()
            text = '\n'.join(tool.output)
            self.assertIn(f'{self.command.parent} is not on your PATH, so cassist-engine alone is not found.', text)
            self.assertIn(f"use the full path: '{self.command}' player status", text)
        self.assertEqual(profile.read_text(), 'mine')
        other = self.stubs / 'cassist-engine'  # Found first.
        other.symlink_to(shutil.which('true'))
        text = '\n'.join(self.healthy_output())
        self.assertIn(f'runs another program, {other}', text)
        self.assertIn(f"use the full path: '{self.command}'", text)

    @unittest.skipIf(os.geteuid() == 0, 'root can write everywhere')
    def test_an_install_works_without_a_place_for_the_command(self):
        folder = self.command.parent
        folder.mkdir(parents=True)
        folder.chmod(0o500)
        try:
            text = '\n'.join(self.install().output)
        finally:
            folder.chmod(0o700)
        self.assertIn(f'The command was not added. {self.command} could not be changed', text)
        self.assertIn(f"use the full path: '{self.root}/current/cassist-engine'", text)
        self.assert_running('one')
        folder.rmdir()
        folder.write_text('a file')
        self.assertIn('The command was not added', '\n'.join(self.install().output))
        folder.unlink()
        folder.symlink_to(self.music)  # Nothing is ever written to the music folder.
        self.assertIn('is in the music folder', '\n'.join(self.install().output))
        self.assert_running('one')
        folder.unlink()
        self.install()
        self.assert_command('one')
        folder.chmod(0o500)
        try:
            with self.assertRaisesRegex(Failed, 'uninstall is not finished.*chmod'):
                self.installer().uninstall()
        finally:
            folder.chmod(0o700)
        self.installer().uninstall()
        self.assert_removed()

    def test_a_command_left_alone_is_reported_and_removed(self):
        self.command.parent.mkdir(parents=True)
        self.command.symlink_to(self.root / 'current/cassist-engine')
        self.assertIn(f'the command {self.command} is still there. Run uninstall', self.status_output())
        self.installer().uninstall()
        self.assert_removed()
        self.assertIn('Nothing to remove', self.uninstall_output())

    @unittest.skipIf(os.geteuid() == 0, 'root can read every folder')
    def test_uninstall_finishes_when_the_command_cannot_be_checked(self):
        self.install()
        folder = self.command.parent
        folder.chmod(0)
        try:
            text = self.uninstall_output()
        finally:
            folder.chmod(0o700)
        self.assertIn('not known whether', text)
        self.assertIn(f'chmod u+rwx -- {shlex.quote(str(folder))}\n', text)  # Nothing after it, for copying.
        for step in ('ls -l', 'rm'):
            self.assertIn(f'{step} -- {shlex.quote(str(self.command))}', text)
        self.assertIn('The player was removed.', text)
        self.assertFalse(self.root.exists() or self.unit.exists())
        self.installer().uninstall()  # The other way to finish, once it can be read.
        self.assert_removed()

    def test_a_command_that_becomes_unreadable_does_not_stop_the_uninstall(self):
        self.install()
        tool, answers = self.installer(), [True, OSError(5, 'Input/output error', str(self.command))]
        with unittest.mock.patch.object(tool, 'left_command', return_value=[]), \
                unittest.mock.patch.object(tool, 'our_command', side_effect=answers):
            tool.uninstall()
        self.assertIn('Input/output error.\nSo it is not known whether', '\n'.join(tool.output))
        self.assertFalse(self.root.exists())
        self.assertTrue(self.command.is_symlink())

    def test_a_command_known_to_remain_stops_the_uninstall_with_a_next_step(self):
        self.install()
        unlink = os.unlink

        def fail(path, *args, **options):
            if str(path) == str(self.command):
                raise OSError(30, 'Read-only file system', str(path))
            return unlink(path, *args, **options)
        tool = self.installer()
        with unittest.mock.patch('os.unlink', fail), self.assertRaises(Failed) as caught:
            tool.uninstall()
        self.assertRegex(str(caught.exception),
                         'not finished.*still there.*Read-only file system.\nWhen that is solved, run uninstall again')
        self.assertNotIn('was removed', '\n'.join(tool.output))
        self.installer().uninstall()
        self.assert_removed()

    @unittest.skipIf(os.geteuid() == 0, 'root can write everywhere')
    def test_another_owner_of_the_folder_is_named(self):
        self.install()
        folder = self.command.parent
        tool = self.installer()
        tool.removing = True
        folder.chmod(0o500)
        try:
            with unittest.mock.patch('os.geteuid', return_value=os.geteuid() + 1), \
                    self.assertRaises(Failed) as caught:
                tool.remove_command()
        finally:
            folder.chmod(0o700)
        self.assertIn(f'It belongs to user {os.geteuid()}: ask that user or an administrator', str(caught.exception))
        self.assertIn('run uninstall again', str(caught.exception))
        self.assertNotIn('chmod', str(caught.exception))

    @unittest.skipIf(os.geteuid() == 0, 'root can read every folder')
    def test_a_folder_that_cannot_be_listed_is_good_enough(self):
        folder = self.command.parent
        folder.mkdir(parents=True)
        folder.chmod(0o300)  # Links can be made and removed, but the folder cannot be opened to sync it.
        try:
            self.assertNotIn('not added', '\n'.join(self.install().output))
            self.assertTrue(self.command.is_symlink())
            self.installer().uninstall()
            self.assertFalse(self.command.is_symlink())
        finally:
            folder.chmod(0o700)
        self.assert_removed()

    def test_a_folder_link_that_leads_nowhere_is_named(self):
        folder = self.command.parent
        folder.parent.mkdir(parents=True)
        folder.symlink_to('/nonexistent/bin')
        text = '\n'.join(self.install().output)
        self.assertIn(f'The folder {folder} is a link that leads nowhere (/nonexistent/bin). Create that folder', text)
        self.assertIn(f"use the full path: '{self.root}/current/cassist-engine'", text)
        self.assert_running('one')
        self.installer().uninstall()
        self.assertTrue(folder.is_symlink())
        folder.unlink()
        self.assert_removed()

    def other_home(self):
        """The same install, run with another HOME."""
        home = self.world / 'other home'
        home.mkdir(exist_ok=True)
        return self.installer(env={**self.env, 'HOME': str(home), 'XDG_DATA_HOME': str(self.data)}), home

    def edit_record(self, **changes):
        record = {**self.record(), **changes}
        (self.root / 'state.json').write_text(json.dumps(
            {name: value for name, value in record.items() if value is not ...}))

    def test_uninstall_with_another_home_finds_the_command(self):
        self.install()
        self.assertEqual(self.record()['command'], str(self.command))
        self.save_world('recorded command')
        tool, home = self.other_home()
        tool.uninstall()
        self.assert_removed()
        self.assertEqual(list(home.iterdir()), [])
        # What is there now is not ours.
        self.load_world('recorded command')
        self.command.unlink()
        self.command.write_text('mine')
        tool, _ = self.other_home()
        tool.uninstall()
        self.assertEqual(self.command.read_text(), 'mine')
        self.assertIn(f'Left {self.command}: this tool did not create it.', tool.output)

    def test_a_record_without_the_command_still_works(self):
        self.install()
        self.edit_record(command=...)
        self.assertTrue(self.installer().status())
        self.save_world('older record')
        self.installer().uninstall()
        self.assert_removed()
        self.load_world('older record')
        self.install()  # Nothing to do, but it is recorded now.
        self.assertEqual(self.record()['command'], str(self.command))
        for wrong in ('relative/cassist-engine', 5):
            self.edit_record(command=wrong)
            self.refuse('is damaged', lambda: self.installer().status())

    LAN = {'address': '192.168.1.20', 'port': 8443, 'state': '/home/u/.local/state/cassist-player'}

    def test_the_record_of_network_control(self):
        self.install()
        self.assertIsNone(self.record()['active']['lan'])  # Off by default.
        active = self.record()['active']
        self.save_world('off')
        for change, damaged in (
                ({}, False), ({'address': 'fd12::5'}, False), ({'port': 1024}, False), ({'port': 65535}, False),
                ({'address': '8.8.8.8'}, True), ({'address': '0.0.0.0'}, True), ({'address': '100.64.0.1'}, True),
                ({'address': '192.168.001.20'}, True), ({'address': 'FD12::5'}, True), ({'address': 'fe80::1'}, True),
                ({'address': 'fd12::5%eth0'}, True), ({'address': 'host'}, True), ({'address': 5}, True),
                ({'port': 1023}, True), ({'port': 65536}, True), ({'port': '8443'}, True), ({'port': True}, True),
                ({'state': 'relative'}, True), ({'state': '/a\0b'}, True), ({'state': None}, True)):
            self.load_world('off')
            self.edit_record(active={**active, 'lan': {**self.LAN, **change}})
            with self.subTest(change):
                if damaged:
                    self.refuse('is damaged', lambda: self.installer().load())
                else:
                    self.assertEqual(self.installer().load()['active']['lan'], {**self.LAN, **change})
        self.edit_record(active={**active, 'lan': {**self.LAN, 'future': 1}})
        self.refuse('was written by a newer version', lambda: self.installer().status())

    def knows_lan(self, *labels):
        for label in labels:
            path = self.root / 'versions' / self.commits[label] / 'manifest.json'
            path.write_text(json.dumps({**json.loads(path.read_text()), 'network_control': private_install.KNOWS_LAN}))

    def port_as_held(self, lan):
        return 'open' if (self.state / 'port-held').exists() else 'closed'

    def offer_lan(self):
        """As if network control were offered. The port answers while the stub player holds it."""
        test = self
        for patch in (unittest.mock.patch.object(private_install, 'LAN_OFFERED', True),
                      unittest.mock.patch.object(Installer, 'port_state', lambda _, lan: test.port_as_held(lan))):
            patch.start()
            self.addCleanup(patch.stop)
        # The stub player closes neither its memory nor its folder.
        self.key = unittest.mock.patch.object(Installer, 'key_is_open', return_value=[])
        self.key.start()
        self.addCleanup(self.key.stop)
        self.running = unittest.mock.patch.object(Installer, 'running_weakness', return_value=[])
        self.weakness = self.running.start()
        self.addCleanup(self.running.stop)

    def with_lan(self):
        """An install with network control, made by editing the record."""
        self.offer_lan()
        self.install()
        self.upgrade_to('two')
        self.knows_lan('two')
        folder = self.home / '.local/state/cassist-player'
        (folder / 'identity').mkdir(parents=True, mode=0o700)
        folder.chmod(0o700)
        (folder / 'identity/key.der').write_text('key')
        lan = {**self.LAN, 'state': str(folder)}
        self.edit_record(active={**self.record()['active'], 'lan': lan})
        self.install()
        if not (self.top / 'with lan').exists():
            self.save_world('with lan')
        self.socket = self.unit.with_name(private_install.SOCKET)
        return folder, lan

    def test_the_socket_belongs_to_the_install(self):
        folder, lan = self.with_lan()
        text = self.socket.read_text()
        self.assertEqual(text, private_install.socket_text(self.root, lan))
        self.assertTrue(text.startswith(private_install.unit_header(self.root)))
        for line in ('PartOf=cassist-player.service', 'BindsTo=cassist-player.service',
                     'ListenStream=192.168.1.20:8443', 'FreeBind=yes', 'Accept=no',
                     'FileDescriptorName=cassist-lan'):
            self.assertIn(line, text.splitlines())
        self.assertNotIn('[Install]', text)
        self.assertIn('ListenStream=[fd12::5]:8443', private_install.socket_text(
            self.root, {**lan, 'address': 'fd12::5'}).splitlines())
        service = self.unit.read_text().splitlines()
        self.assertIn(f'Wants={private_install.SOCKET}', service)
        self.assertIn(f'BindPaths={quote(f"-{folder}")}', service)
        for path in (self.root, self.music):
            self.assertIn(f'BindReadOnlyPaths={quote(f"-{path}")}', service)
        self.assertIn('ProtectHome=tmpfs', service)
        self.assertNotIn('ProtectHome=read-only', service)
        words = command_words(self.unit.read_text())
        self.assertEqual(words[-4:], ['--state', str(folder), '--lan-listener', 'systemd'])
        self.healthy_output()
        self.assertIn('Nothing to do', '\n'.join(self.install().output))
        for harm in (lambda: self.socket.write_text(text + '# edited\n'), self.socket.unlink):
            harm()
            self.assertIn('was changed since it was installed', self.status_output())
            self.install()
            self.assertEqual(self.socket.read_text(), text)
        (self.state / 'socket-drop-ins').write_text('/x/extra.conf')
        self.assertIn('could not be confirmed (/x/extra.conf)', '\n'.join(self.healthy_output()))

    def test_other_files_for_the_socket(self):
        self.with_lan()
        path = self.state / 'extra.conf'
        (self.state / 'socket-drop-ins').write_text(str(path))
        path.write_text('[Socket]\nBacklog=8\n')
        self.assertIn('All of their settings are known to be harmless', '\n'.join(self.healthy_output()))
        path.write_text('[Socket]\nMark=1\n')
        self.assertIn('could not be confirmed (Mark)', '\n'.join(self.healthy_output()))
        for line in ('ExecStartPre=/bin/true', 'ExecStartPost=-/bin/true', 'ExecStopPre=/bin/true',
                     'ExecStopPost=/bin/true', 'ListenStream=0.0.0.0:8443', 'ListenStream=', 'Accept=yes',
                     'Service=other.service'):
            path.write_text(f'[Socket]\n{line}\n')
            with self.subTest(line):
                self.assertIn(f'outside the protection of the player ({line.partition("=")[0]})', self.status_output())
                calls = (self.state / 'calls').read_text()
                for call in (self.install, self.installer().rollback, lambda: self.upgrade_to('three')):
                    with self.assertRaisesRegex((Refused, Failed), 'run programs outside the protection'):
                        call()
                self.assertNotRegex((self.state / 'calls').read_text()[len(calls):], r' (re)?start ')
        self.in_force()
        self.drop_in('Nice=5', name='service.conf')  # A harmless file for the service does not hide it.
        changed, doubt = self.installer().drop_ins()
        self.assertIn('outside the protection of the player (Service)', changed)
        self.assertEqual(doubt, 'removed')  # status_output() alone would not show it: a restart is due by now.
        self.use('two')
        self.installer().lan('off')  # The way out always works.
        self.assertFalse((self.state / 'socket-active').exists())

    def test_a_file_for_the_socket_that_was_there_first(self):
        """systemd names it only once the socket is known, and that is before the port opens."""
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')
        path = self.state / 'extra.conf'
        path.write_text('[Socket]\nExecStartPre=/bin/true\n')
        (self.state / 'socket-drop-ins').write_text(str(path))
        with self.assertRaisesRegex(Failed, 'run programs outside the protection'):
            self.turn_on()
        self.assertIsNone(self.record()['active']['lan'])
        self.assertFalse(self.socket_file().exists() or (self.state / 'socket-active').exists())

    def test_files_that_wait_for_the_socket_are_found_before_any_change(self):
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')
        other = self.world / 'other units'
        (self.state / 'unit-path').write_text(json.dumps({'type': 'as', 'data': [str(other), str(self.unit.parent)]}))
        calls = (self.state / 'calls').read_text()
        for folder in (self.unit.parent, other):
            for name in ('cassist-player.socket.d', 'cassist-.socket.d', 'socket.d'):
                place = folder / name
                place.mkdir(parents=True)
                with self.subTest(str(place)):
                    (place / 'extra.conf').write_text('[Socket]\nExecStartPre=/bin/true\n')
                    self.refuse(r'outside the protection of the player \(ExecStartPre\)', self.turn_on)
                    (place / 'extra.conf').write_text('[Socket]\nMark=1\n')
                    self.refuse('could not be confirmed .Mark', self.turn_on)
                shutil.rmtree(place)
        (other / 'socket.d').mkdir()
        (other / 'socket.d/closed.conf').symlink_to('/nonexistent')
        self.refuse('could not be confirmed', self.turn_on)
        (other / 'socket.d/closed.conf').unlink()
        self.assertNotRegex((self.state / 'calls').read_text()[len(calls):], r' (re)?start | stop |daemon-reload')
        # None of these changes our socket: another unit, not a .conf file, a harmless setting, a masked file.
        (other / 'other.socket.d').mkdir()
        (other / 'other.socket.d/extra.conf').write_text('[Socket]\nExecStartPre=/bin/true\n')
        (other / 'socket.d/extra.txt').write_text('[Socket]\nExecStartPre=/bin/true\n')
        (other / 'socket.d/more.conf').write_text('[Socket]\nBacklog=8\n')
        (other / 'socket.d/masked.conf').symlink_to('/dev/null')
        self.turn_on()
        self.assertTrue((self.state / 'socket-active').exists())

    def socket_file(self):
        return self.unit.with_name(private_install.SOCKET)

    def test_without_network_control_there_is_no_socket(self):
        self.install()
        self.assertFalse(self.unit.with_name(private_install.SOCKET).exists())
        self.assertNotRegex(self.unit.read_text(), r'cassist-player\.socket|--state|ReadWritePaths')

    def test_going_back_to_a_version_without_it_closes_the_port(self):
        folder, _ = self.with_lan()
        self.assertTrue((self.state / 'socket-active').exists())
        self.installer().rollback()  # The earlier version was installed without network control.
        self.assertFalse(self.socket.exists() or (self.state / 'socket-active').exists())
        self.assertIn('It was last on at 192.168.1.20 port 8443. Neither rollback nor upgrade turns it on again.',
                      '\n'.join(self.healthy_output()))
        self.assertNotIn('--state', self.unit.read_text())
        self.assertEqual((folder / 'identity/key.der').read_text(), 'key')
        # Going forward again never opens a port by itself.
        self.installer().rollback()
        self.assertFalse(self.socket.exists() or (self.state / 'socket-active').exists())
        self.assertIsNone(self.record()['active']['lan'])
        self.upgrade_to('three')
        self.assertIsNone(self.record()['active']['lan'])
        self.assertIn('Network control: off', '\n'.join(self.healthy_output()))
        self.allow_lan()
        self.assertIn('To turn it on: lan on --address', '\n'.join(self.healthy_output()))
        self.assertEqual((folder / 'identity/key.der').read_text(), 'key')

    def test_going_back_keeps_network_control_if_both_versions_have_it(self):
        self.with_lan()
        self.knows_lan('one')
        self.installer().rollback()
        self.assert_running('one', 'two')
        self.assertTrue(self.record()['active']['lan'] and (self.state / 'socket-active').exists())
        # Turned off in between: it stays off.
        self.installer().lan('off')
        self.installer().rollback()
        self.assertIsNone(self.record()['active']['lan'])

    def allow_lan(self):
        """As if the player were ready for it, the owner had allowed it, and this machine had the address."""
        self.offer_lan()
        patch = unittest.mock.patch.object(Installer, 'address_problems', return_value=[])
        patch.start()
        self.addCleanup(patch.stop)

    def answer_lan(self, **lan):
        """What the stub player says of its network control."""
        self.replace_answer({'state': 'stopped', 'lan': lan})
        self.knows_lan('one')

    def turn_on(self, address='192.168.1.20', port=8443):
        tool = self.installer()
        tool.lan('on', address, port)
        return tool

    def test_network_control_is_offered_and_off_by_default(self):
        self.install()
        self.assertTrue(private_install.LAN_OFFERED)
        self.assertIn('Network control: off', '\n'.join(self.healthy_output()))
        with unittest.mock.patch.object(private_install, 'LAN_OFFERED', False):
            self.refuse('does not offer network control', self.turn_on)

    def test_the_record_of_a_key_that_is_kept(self):
        self.install()
        active = {**self.record()['active'], 'sound': 'direct'}
        key = '/home/u/.local/state/cassist-player'
        self.save_world('no key')
        for change, damaged in (
                ({'key': key}, False), ({'key': None}, False), ({'key': 'relative'}, True), ({'key': '/a\0b'}, True),
                ({'key': {'state': key}}, True), ({'key': key, 'lan': self.LAN}, True),
                ({'key': key, 'sound': 'pulse'}, False)):
            self.load_world('no key')
            self.edit_record(active={**active, **change})
            with self.subTest(change):
                if damaged:
                    self.refuse('is damaged', lambda: self.installer().load())
                else:
                    self.assertEqual(self.installer().load()['active']['key'], change['key'])
        for schema in (5, 4):  # An older record has no key to name.
            self.load_world('no key')
            older = {name: value for name, value in active.items() if name != 'key'}
            self.edit_record(active=older, schema=schema)
            self.assertIsNone(self.installer().load()['active']['key'])
        self.edit_record(schema=6)
        self.refuse('is damaged', lambda: self.installer().load())

    def test_only_the_unit_with_a_kept_key_differs(self):
        entry = {'commit': 'a' * 40, 'version': '', 'library': '/m', 'mount': '', 'place': '', 'device': 'plughw:0',
                 'sound': 'direct', 'ffmpeg': '/f', 'aplay': '/a', 'lan': None}
        engine = Path('/root/x/current/cassist-engine')
        plain = unit_text(engine, {**entry, 'key': None}).splitlines()
        self.assertEqual(plain, unit_text(engine, entry).splitlines())
        kept = unit_text(engine, {**entry, 'key': '/home/u/a b'}).splitlines()
        self.assertEqual([line for line in kept if line not in plain and not line.startswith('ExecStart=')],
                         ['SystemCallFilter=seccomp', 'BindPaths="-/home/u/a b"'])
        self.assertEqual([line for line in plain if line not in kept and not line.startswith('ExecStart=')], [])
        self.assertEqual(kept.index('SystemCallFilter=seccomp'), kept.index('SystemCallFilter=@system-service') + 1)
        words = command_words('\n'.join(kept))
        self.assertEqual(words[:-4], command_words('\n'.join(plain)))
        self.assertEqual(words[-4:], ['--state', '/home/u/a b', '--lan-listener', 'none'])
        self.assertFalse(private_install.listens(words))
        self.assertTrue(private_install.listens([*words[:-1], 'systemd']))
        self.assertNotIn('Wants=', '\n'.join(kept))

    def test_the_port_is_kept_if_none_is_given(self):
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')

        def ports():
            return self.record()['active']['lan']['port']
        self.turn_on(port=None)
        self.assertEqual(ports(), 8443)
        self.turn_on(port=9443)
        self.turn_on(address='192.168.1.21', port=None)
        self.assertEqual((ports(), self.record()['active']['lan']['address']), (9443, '192.168.1.21'))
        self.installer().lan('off')
        self.turn_on(port=None)
        self.assertEqual(ports(), 9443)
        self.turn_on(port=8443)
        self.assertEqual(ports(), 8443)
        self.assertIsNone(vars(private_install.parser().parse_args(['lan', 'on', '--address', 'x']))['port'])

    def guards(self, folder):
        words = command_words(self.unit.read_text())
        return words[-4:] == ['--state', str(folder), '--lan-listener', 'none'] and not self.socket.exists()

    def test_after_lan_off_the_player_guards_the_key(self):
        folder, _ = self.with_lan()
        self.both_know_lan()
        said = '\n'.join(self.off_tool().output)
        self.assertIn('The key and the paired devices were kept.', said)
        self.assertNotIn('exposed', said)
        self.assertTrue(self.guards(folder))
        self.assertEqual((self.record()['active']['lan'], self.record()['active']['key']), (None, str(folder)))
        self.healthy_output()
        self.assertIn('Nothing to do', '\n'.join(self.install().output))
        self.installer().rollback()
        self.assertTrue(self.guards(folder))
        self.upgrade_to('three')  # That version does not know the option, and would not start with it.
        self.assertNotIn('--state', self.unit.read_text())
        self.healthy_output()
        self.load_world('both know')
        self.off_tool()
        manifest = self.root / 'versions' / self.commits['one'] / 'manifest.json'  # From before that option.
        manifest.write_text(json.dumps({**json.loads(manifest.read_text()), 'network_control': True}))
        self.installer().rollback()
        self.assertNotIn('--state', self.unit.read_text())
        self.load_world('both know')
        self.off_tool()
        folder.rename(folder.with_name('set aside'))  # For a new key, as the guide says.
        with unittest.mock.patch.object(Installer, 'address_problems', return_value=[]), \
                unittest.mock.patch.object(Installer, 'lan_failure', return_value=''):
            self.turn_on()
        self.assertEqual((self.record()['active']['key'], self.record()['active']['lan']['state']), (None, str(folder)))
        self.assertTrue(folder.is_dir())
        self.installer().uninstall(delete_pairings=True)
        self.assertFalse(folder.exists())

    def off_tool(self):
        tool = self.installer()
        tool.lan('off')
        return tool

    def test_a_player_that_cannot_guard_the_key_says_so(self):
        folder, _ = self.with_lan()
        real_probe = Installer.probe
        for lan, text in (({'state': 'off', 'reason': 'lan_helpers_not_protected'}, 'lan_helpers_not_protected'),
                          ({}, 'no reason given'), ('x', 'no reason given')):
            self.load_world('with lan')

            def probe(tool, entry, timeout, lan=lan):
                good, said, report = real_probe(tool, entry, timeout)
                return good, said, {**report, 'lan': lan}
            with self.subTest(lan), unittest.mock.patch.object(Installer, 'probe', probe):
                said = '\n'.join(self.off_tool().output)
                self.assertIn(f'Treat the key as exposed: the player could not show that ffmpeg and aplay are kept away '
                              f'from it ({text}).', said)
                self.assertFalse((self.state / 'port-held').exists())
                self.assertIn('Treat the key as exposed', '\n'.join(self.healthy_output()))
        self.assertTrue(self.guards(folder))

    def test_the_players_own_words_are_shown_with_network_control(self):
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')
        self.turn_on()
        for state in ('starting', 'failed', 'off'):
            self.replace_answer({'state': 'stopped', 'lan': {'state': state, 'reason': 'x'}}, 'Do this and that.')
            with self.subTest(state):
                self.assertIn('Do this and that.', self.status_output())

    def test_limits_that_could_not_be_set_are_explained(self):
        self.install()
        for error, program in (('decoder_limits', 'ffmpeg'), ('output_limits', 'aplay')):
            self.replace_answer({'state': 'failed', 'error': error})
            with self.subTest(error):
                said = self.status_output()
                self.assertIn(f'could not limit what {program} may do, so it did not start it', said)
                self.assertNotIn('If there is no sound', said)

    def test_turning_network_control_on_and_off(self):
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')
        folder = self.home / '.local/state/cassist-player'
        socket = self.unit.with_name(private_install.SOCKET)
        tool = self.turn_on()
        self.assertIn('Network control is on at https://192.168.1.20:8443.', tool.output[-1])
        self.assertEqual(self.record()['active']['lan'],
                         {'address': '192.168.1.20', 'port': 8443, 'state': str(folder)})
        self.assertIsNone(self.record()['previous'])  # Not another version: rollback is unchanged.
        self.assertEqual(stat.S_IMODE(folder.stat().st_mode), 0o700)
        self.assertTrue((self.state / 'socket-active').exists())
        self.assertIn('Network control: on, https://192.168.1.20:8443', '\n'.join(self.healthy_output()))
        self.assertIn('Nothing to do', self.turn_on().output[-1])
        (folder / 'pairings').mkdir()
        folder.chmod(0o400)  # As the running player leaves it, also after a crash.
        self.turn_on(address='192.168.1.21')  # A new address: the pairings stay.
        self.assertIn('ListenStream=192.168.1.21:8443', socket.read_text())
        self.assertTrue(folder.exists())
        self.installer().lan('off')
        self.assertFalse(socket.exists() or (self.state / 'socket-active').exists())
        self.assertIsNone(self.record()['active']['lan'])
        self.assertTrue((self.state / 'active').exists() and folder.exists())
        self.assertIn('already off', self.off_output())
        self.turn_on()  # It finds the same folder again.
        self.assertEqual(self.record()['active']['lan']['state'], str(folder))

    def off_output(self):
        tool = self.installer()
        tool.lan('off')
        return '\n'.join(tool.output)

    def test_network_control_that_does_not_run_is_put_back(self):
        self.install()
        self.allow_lan()
        for answer, reason in (({'state': 'failed', 'reason': 'lan_port_in_use'}, 'lan_port_in_use'),
                               ({'state': 'starting'}, 'does not run'), ({}, 'no answer yet')):
            self.answer_lan(**answer)
            with self.subTest(answer), self.assertRaisesRegex(Failed, f'{reason}.*was put back and is healthy'):
                self.turn_on()
            self.assertIsNone(self.record()['active']['lan'])
            self.assertFalse((self.state / 'socket-active').exists())
            self.assertTrue((self.state / 'active').exists())

    def test_the_wait_for_network_control_covers_one_slow_trial(self):
        source = (Path(private_install.__file__).resolve().parents[2] / 'engine/src/guard/lan.rs').read_text()
        limits = [re.findall(rf'(?m)^{words} Duration::from_secs\((\d+)\)[;,]$', source) for words in (
            '    first_pause:', 'const LATER_CHECK_LIMIT: Duration =', '    patience:')]
        self.assertEqual([len(found) for found in limits], [1, 1, 1])
        needed = sum(int(found[0]) for found in limits) - Installer.stable_seconds
        self.assertGreaterEqual(Installer.lan_seconds, needed)

    def test_a_busy_computer_gets_time_for_network_control(self):
        self.install()
        self.allow_lan()
        slow = {'state': 'failed', 'reason': 'lan_helpers_slow'}
        waits = lambda tool: tool.lan_failure(self.record()['active'])
        # Another failure is told at once, and this one only at the deadline.
        for answer, waited in (({'state': 'failed', 'reason': 'lan_port_in_use'}, False), (slow, True)):
            self.answer_lan(**answer)
            tool = self.installer()
            began = tool.clock()
            with self.subTest(answer):
                self.assertIn(answer['reason'], waits(tool))
                self.assertEqual(tool.clock() - began >= tool.lan_seconds, waited)
        with self.assertRaisesRegex(Failed, 'lan_helpers_slow.*was put back and is healthy'):
            self.turn_on()
        self.answer_lan(**slow)
        tool = self.installer()
        sleep = tool.sleep

        def later(seconds):
            sleep(seconds)
            if tool.clock() > 10:
                self.answer_lan(state='running')
        tool.sleep = later
        tool.lan('on', '192.168.1.20', 8443)
        self.assertIsNotNone(self.record()['active']['lan'])

    def test_turning_off_closes_the_port_even_if_the_player_fails(self):
        folder, _ = self.with_lan()
        (self.state / 'fail-restart').touch()
        with self.assertRaisesRegex(Failed, 'off and its port is closed, but the player did not start'):
            self.installer().lan('off')
        self.assertFalse((self.state / 'socket-active').exists() or (self.state / 'port-held').exists())
        self.assertIsNone(self.record()['active']['lan'])
        (self.state / 'fail-restart').unlink()
        self.assertIn('Run install again', self.status_output())
        self.assertTrue(folder.exists())

    def test_network_control_needs_direct_sound(self):
        self.sounds('ALSA <-> PulseAudio PCM I/O Plugin')
        (self.state / 'devices').write_text('plughw:CARD=DAC,DEV=0\n')
        self.install(allow_sound_server=True)
        self.allow_lan()
        self.answer_lan(state='running')
        problem, = self.refuse('needs a sound card that the player uses directly', self.turn_on)
        self.assertIn('plughw:CARD=DAC,DEV=0', problem)
        self.install(device='plughw:CARD=DAC,DEV=0')
        self.answer_lan(state='running')
        self.turn_on()
        before = self.record()
        self.refuse('not possible with a sound server', lambda: self.install(allow_sound_server=True))
        self.assertEqual(self.record(), before)
        self.edit_record(active={**before['active'], 'sound': 'pulse'})
        self.refuse('is damaged', lambda: self.installer().load())  # Never in one record.

    def test_going_back_to_a_sound_server_turns_network_control_off(self):
        self.sounds('ALSA <-> PulseAudio PCM I/O Plugin')
        self.install(allow_sound_server=True)
        self.install(device='plughw:CARD=DAC,DEV=0')
        self.allow_lan()
        self.answer_lan(state='running')
        self.turn_on()
        tool = self.installer()
        tool.rollback()
        self.assertEqual((self.record()['active']['sound'], self.record()['active']['lan']), ('pulse', None))
        self.assertFalse((self.state / 'socket-active').exists())
        self.assertIn('or its sound device, does not allow it', tool.output[0])

    def test_network_control_needs_the_full_protection(self):
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')
        self.in_force()
        for weak, text in ((['TemporaryFileSystem'], 'lacks protection .TemporaryFileSystem'),
                           (None, 'could not be examined')):
            self.weakness.return_value = weak
            self.refuse(text, self.turn_on)
        self.weakness.return_value = []
        self.drop_in('PrivateMounts=no')  # Not known to be harmless: enough to refuse here.
        self.refuse('could not be confirmed .PrivateMounts', self.turn_on)
        (self.state / 'drop-ins').unlink()
        text = self.unit.read_text()
        self.unit.write_text(text.replace('TemporaryFileSystem=/run:mode=0755,ro\n', ''))
        self.refuse('installed service lacks some protection', self.turn_on)
        self.unit.write_text(text)
        self.weakness.side_effect = [[], ['PrivateNetwork'], ['PrivateNetwork'], []]  # Only afterwards.
        with self.assertRaisesRegex(Failed, r'could not be confirmed \(PrivateNetwork\)'):
            self.turn_on()
        self.weakness.side_effect = None
        self.assertIsNone(self.record()['active']['lan'])
        self.assertFalse((self.state / 'socket-active').exists())

    def test_a_version_without_network_control_cannot_get_it(self):
        self.install()
        self.allow_lan()
        self.refuse('installed version has no network control. Run upgrade', self.turn_on)
        self.answer_lan(state='running')
        self.turn_on()
        self.commit_all()  # A new commit, whose player does not have it.
        with self.assertRaisesRegex(Failed, 'no network control, which is on now. Run lan off first'):
            self.installer().upgrade()
        self.assertTrue(self.record()['active']['lan'] and (self.state / 'socket-active').exists())

    def test_addresses_ports_and_folders_that_cannot_be_used(self):
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')
        for address, port in (('8.8.8.8', 8443), ('0.0.0.0', 8443), ('host', 8443), ('192.168.1.20', 80)):
            self.refuse('cannot be used. Give one private address', lambda: self.turn_on(address, port))
        for address, text in (('127.0.0.1', 'only this machine'), ('127.9.9.9', 'only this machine'),
                              ('::1', 'only this machine'), ('169.254.3.4', 'can change at any time'),
                              ('fe80::1', 'fe80 change'), ('fe80::1%eth0', 'fe80 change')):
            self.refuse(text, lambda: self.turn_on(address))
        with unittest.mock.patch.object(Installer, 'address_problems', return_value=['synthetic address problem']):
            self.refuse('synthetic address problem', self.turn_on)
        folder = self.home / '.local/state/cassist-player'
        folder.mkdir(parents=True, mode=0o755)
        folder.chmod(0o755)
        self.refuse('not a private folder of yours', self.turn_on)
        folder.chmod(0o700)
        (folder / 'notes').touch()
        self.refuse('holds files that are not from the player', self.turn_on)
        (folder / 'notes').unlink()
        folder.rmdir()
        folder.symlink_to(self.music)
        self.refuse('overlaps the music folder', self.turn_on)

    def test_the_address_must_be_one_of_this_machine(self):
        tool = self.installer()
        lan = {'address': '192.168.1.20', 'port': 8443}

        def bound(error):
            fake = unittest.mock.MagicMock()
            fake.__enter__.return_value.bind.side_effect = error
            return unittest.mock.patch('socket.socket', return_value=fake)
        for error, text in ((OSError(errno.EADDRNOTAVAIL, 'x'), 'does not have the address'),
                            ([None, OSError(errno.EADDRINUSE, 'x')], 'Another program uses port 8443'),
                            (OSError(errno.EPERM, 'no'), 'cannot be used: no')):
            with bound(error):
                self.assertIn(text, tool.address_problems(lan, None)[0])
        with bound([None]):  # The port that is our own already is not tried.
            self.assertEqual(tool.address_problems(lan, lan), [])

    def test_a_port_is_only_closed_when_it_refuses(self):
        tool = self.installer()
        with socket.create_server(('127.0.0.1', 0)) as server:
            lan = {'address': '127.0.0.1', 'port': server.getsockname()[1]}
            self.assertIn('Something still answers at 127.0.0.1', tool.port_doubt(lan))
            client = socket.create_connection(server.getsockname())
            ours, _ = server.accept()
            ours.close()  # What is left of a finished connection is no open port.
            client.close()
        self.assertEqual(tool.port_doubt(lan), '')
        tool.processes = Path('/proc')
        self.assertEqual(tool.port_doubt({**lan, 'address': '192.0.2.1'}), '')  # Not an address of this machine now.
        self.assertEqual(tool.port_state({**lan, 'address': '192.0.2.1'}), 'no address')
        with unittest.mock.patch('socket.socket.connect', side_effect=TimeoutError('timed out')):
            self.assertIn('could not be tested whether 127.0.0.1', tool.port_doubt(lan))
        self.with_lan()
        with unittest.mock.patch.object(Installer, 'port_doubt', return_value='Something still answers.'):
            with self.assertRaisesRegex(Failed, 'Network control is off. Something still answers.'):
                self.installer().lan('off')
        self.assertIsNone(self.record()['active']['lan'])
        self.assertTrue((self.state / 'active').exists())

    def lan_said(self, port, healthy=True):
        """What status says of network control, with a given answer from the port."""
        tool = self.installer()
        with unittest.mock.patch.object(Installer, 'port_state', return_value=port):
            self.assertEqual(tool.status(), healthy, tool.output)
        return '\n'.join(tool.output)

    def test_status_of_the_port(self):
        self.with_lan()
        self.answer_lan(state='running')
        text = self.lan_said('open')
        self.assertIn('192.168.1.20 port 8443 is open.\nNetwork control runs.', text)
        text = self.lan_said('closed', healthy=False)
        self.assertIn('port 8443 is closed.\n', text)
        self.assertIn('The player says that network control runs, but it cannot be reached', text)
        self.assertIn('unknown state: timed out.', self.lan_said('timed out', healthy=False))
        text = self.lan_said('no address', healthy=False)
        for part in ('does not have the address 192.168.1.20 now', 'lan on --address NEW', 'pairings stay valid',
                     'Home Assistant, choose Reconfigure'):
            self.assertIn(part, text)
        self.assertNotIn('Network control runs', text)
        (self.state / 'socket-active').unlink()
        for result, port, part in (('resources', 'open', 'something else answers there'),
                                   ('trigger-limit-hit', 'closed', 'too many attempts'),
                                   ('start-limit-hit', 'closed', 'too many attempts'),
                                   ('resources', 'closed', 'cause is not known (resources)')):
            (self.state / 'socket-result').write_text(result)
            with self.subTest(result, port=port):
                text = self.lan_said(port, healthy=False)
                self.assertRegex(text, f'could not keep that port open for the player: .*{re.escape(part)}')
                self.assertIn('reset-failed cassist-player.socket; systemctl --user restart cassist-player.service',
                              text)
                self.assertNotIn('Network control runs', text)
        (self.state / 'socket-result').unlink()
        (self.state / 'active').unlink()
        self.assertIn('opens again together with the player', self.lan_said('closed', healthy=False))

    def test_status_passes_on_the_words_of_the_player(self):
        self.with_lan()
        self.answer_lan(state='failed', reason='lan_storage_slow')
        self.assertIn('did not say that network control runs (lan_storage_slow)', self.lan_said('open', healthy=False))
        engine = self.root / 'current/cassist-engine'
        words = 'Network control of this player is not running.\nThe disk is slow.\x1b[1m\n'
        engine.write_text(engine.read_text() + f'printf %s {shlex.quote(words)} >&2\n')
        manifest = engine.with_name('manifest.json')
        manifest.write_text(json.dumps({**json.loads(manifest.read_text()), 'sha256': private_install.digest(engine)}))
        text = self.lan_said('open', healthy=False)
        self.assertIn('Network control of this player is not running.\n', text)
        self.assertIn('The disk is slow.', text)
        self.assertNotIn('\x1b', text)
        self.answer_lan()
        self.assertIn('did not say that network control runs (no answer)', self.lan_said('open', healthy=False))

    def test_a_port_can_be_used_again_at_once(self):
        """After lan off, which ends the connections, the system keeps traces of them for a minute."""
        tool = self.installer()
        with socket.create_server(('127.0.0.1', 0)) as server:
            lan = {'address': '127.0.0.1', 'port': server.getsockname()[1]}
            with socket.create_connection(server.getsockname()) as client:
                server.accept()[0].close()
                client.recv(1)
            self.assertIn('Another program uses port', tool.address_problems(lan, None)[0])
        self.assertEqual(tool.address_problems(lan, None), [])

    # What install-adversary found in the first version: each sequence once gave a wrong answer.

    def held_by_another(self):
        """As if another program had the port."""
        patch = unittest.mock.patch.object(Installer, 'port_state', return_value='open')
        patch.start()
        return patch

    def both_know_lan(self):
        self.knows_lan('one', 'two')
        if not (self.top / 'both know').exists():
            self.save_world('both know')

    def test_every_lan_off_tries_the_port(self):
        self.with_lan()
        for hinder in (None, 'fail-restart'):
            self.load_world('with lan')
            if hinder:
                (self.state / hinder).touch()
            other = self.held_by_another()
            for _ in range(3):  # Never "closed" or "already off", however often it is repeated.
                with self.subTest(hinder), self.assertRaisesRegex(Failed, 'Something still answers') as caught:
                    self.installer().lan('off')
                self.assertNotIn('closed', str(caught.exception))
                self.assertFalse(self.record()['lan_off']['proven'])
            self.assertIn('Its port is open', self.status_output())
            other.stop()
            (self.state / 'fail-restart').unlink(missing_ok=True)
            self.assertIn('a connection was refused just now', self.off_output())
            self.assertTrue(self.record()['lan_off']['proven'])
            self.assertIn('already off and its port is closed: a connection was refused', self.off_output())
            self.healthy_output()
            other = self.held_by_another()  # Also long afterwards.
            with self.assertRaisesRegex(Failed, 'Something still answers'):
                self.installer().lan('off')
            other.stop()

    def test_a_port_that_cannot_be_tested_is_not_called_closed(self):
        self.with_lan()
        with unittest.mock.patch.object(Installer, 'port_state', return_value='timed out'):
            with self.assertRaisesRegex(Failed, 'could not be tested whether 192.168.1.20 port 8443 is closed: timed'):
                self.installer().lan('off')

    def test_an_interrupted_lan_off_is_finished_by_any_command(self):
        folder, _ = self.with_lan()
        self.both_know_lan()
        probe = self.installer()
        probe.lan('off')
        steps = len(probe.steps)
        first = probe.steps.index('replace state.json') + 1  # From here on the wish is recorded.
        for name, command in (('install', self.install), ('upgrade', lambda tool: tool.upgrade()),
                              ('rollback', lambda tool: tool.rollback()), ('lan off', lambda tool: tool.lan('off'))):
            for step in range(first, steps):
                self.load_world('both know')
                pid = self.forked(lambda: self.installer(step, lambda: os._exit(9)).lan('off'))
                self.assertEqual(self.finish(pid), 9)
                with self.subTest(name, step=probe.steps[step]):
                    self.use('two')
                    command(self.installer())
                    self.assertFalse((self.state / 'port-held').exists() or self.socket.exists())
                    self.assertIsNone(self.record()['active']['lan'])
                    self.assertTrue(self.record()['lan_off']['proven'])
                    self.assertTrue((self.state / 'active').exists() and folder.exists())
                    self.assertEqual(self.record()['active']['commit'],
                                     self.commits['one' if name == 'rollback' else 'two'])

    def test_what_is_not_offered_is_closed_by_every_command(self):
        folder, _ = self.with_lan()
        self.both_know_lan()
        with unittest.mock.patch.object(private_install, 'LAN_OFFERED', False):
            for name, command in (('install', self.install), ('upgrade', lambda: self.installer().upgrade()),
                                  ('rollback', lambda: self.installer().rollback())):
                for running in (True, False):  # Also if only the record says so.
                    self.load_world('both know')
                    if not running:
                        self.socket.unlink()
                        for left in ('socket-active', 'socket-loaded', 'port-held'):
                            (self.state / left).unlink()
                    calls = len((self.state / 'calls').read_text())
                    with self.subTest(name, running=running):
                        self.assertIn('must be off, because this version does not offer it', self.status_output())
                        self.assertEqual((self.state / 'port-held').exists(), running)  # Status changed nothing.
                        command()
                        self.assertFalse(self.socket.exists() or (self.state / 'port-held').exists())
                        self.assertNotIn(f'start {private_install.SOCKET}', (self.state / 'calls').read_text()[calls:])
                        self.assertTrue(self.guards(folder))
                        self.assertTrue((self.state / 'active').exists() and (folder / 'identity/key.der').exists())

    def test_repairing_an_interrupted_run_opens_no_port(self):
        self.with_lan()
        self.both_know_lan()
        self.edit_record(pending=self.record()['previous'])
        with unittest.mock.patch.object(private_install, 'LAN_OFFERED', False):
            tool = self.installer()
            self.install(tool)
            self.assertNotIn(f'write {private_install.SOCKET}', tool.steps)  # Not even for a moment.
        said = [line for line in tool.output if 'network control' in line.lower()]
        self.assertIn('starts without network control, because this version does not offer it', said[0])
        self.assertIn('a connection was refused just now', '\n'.join(said))
        self.assertFalse(self.socket.exists() or (self.state / 'port-held').exists())

    def test_an_unfinished_lan_off_counts_in_a_repair_too(self):
        self.with_lan()
        self.both_know_lan()
        self.edit_record(pending=self.record()['previous'],
                         lan_off={'address': '192.168.1.20', 'port': 8443, 'proven': False})
        tool = self.installer()
        self.install(tool)
        self.assertNotIn(f'write {private_install.SOCKET}', tool.steps)
        self.assertTrue(self.record()['lan_off']['proven'])

    def test_an_address_that_is_gone_proves_nothing_alone(self):
        tool, lan = self.installer(), {'address': '192.168.1.20', 'port': 8443}
        with unittest.mock.patch.object(Installer, 'port_state', return_value='no address'):
            for users, text in (([], ''), (['other'], 'still answers at 192.168.1.20 port 8443: other.'),
                                ([''], 'still answers at 192.168.1.20 port 8443. '), (None, 'could not be tested')):
                with self.subTest(users), unittest.mock.patch.object(Installer, 'port_users', return_value=users):
                    self.assertIn(text, tool.port_doubt(lan))
                    self.assertEqual(bool(tool.port_doubt(lan)), users != [])

    def test_the_limits_are_tried_before_the_player_is_changed(self):
        """With the program that will run: for a new version only after it was built."""
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')

        def tried():
            words = (self.state / 'rehearsal').read_text().replace('$$', '$').split('\0')
            (self.state / 'rehearsal').unlink()
            return [words[number + 1] for number, word in enumerate(words) if word == private_install.LIMITS]

        def engine(label):
            return str(self.root / 'versions' / self.commits[label] / 'cassist-engine')
        self.assertEqual(tried(), [])  # Not without network control.
        self.turn_on()
        self.assertEqual(tried(), [engine('one')])
        self.use('two')
        tool, pid = self.installer(), (self.state / 'pid').read_text()
        real = tool.sandboxed

        def refuses(place, entry, *words):
            return (95, '') if private_install.LIMITS in words else real(place, entry, *words)
        tool.sandboxed, tool.knows_lan = refuses, lambda commit: True
        with self.assertRaisesRegex(Failed, 'ffmpeg or aplay could reach the key.*run lan off first'):
            tool.upgrade()
        self.assertEqual((self.state / 'pid').read_text(), pid)  # The music did not even stop.
        self.assertEqual(self.record()['active']['commit'], self.commits['one'])
        self.assertFalse((self.root / 'versions' / self.commits['two']).exists())
        (self.state / 'rehearsal').unlink(missing_ok=True)
        tool = self.installer()
        tool.knows_lan = lambda commit: True
        tool.upgrade()
        self.assertEqual(tried(), [engine('two')])

    def test_limits_that_do_not_work_are_explained(self):
        tool = self.installer()
        for code, text in ((93, 'can never limit ffmpeg and aplay'), (94, 'busy: try again'),
                           (95, 'in spite of its limits'), (99, 'does not have the network control')):
            self.assertIn(text, tool.explain(code))
            self.assertNotIn('The cause is not known', tool.explain(code))  # The service itself is protected.

    def test_a_key_that_other_programs_can_reach(self):
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')
        for unshut, text in ((['the memory of the player'],
                              'not closed to programs in the service .the memory of the player'),
                             (None, 'not closed to programs in the service .no answer')):
            with unittest.mock.patch.object(Installer, 'key_is_open', return_value=unshut):
                with self.assertRaisesRegex(Failed, text):
                    self.turn_on()
            self.assertIsNone(self.record()['active']['lan'])
        self.turn_on()
        with unittest.mock.patch.object(Installer, 'key_is_open', return_value=['the folder with its key']):
            self.assertIn('not closed to programs in the service (the folder with its key). Run lan off.',
                          self.status_output())
        self.healthy_output()

    def test_what_closes_the_key_is_seen_from_outside(self):
        folder, lan = self.with_lan()
        tool = self.installer()
        tool.service = lambda: {'MainPID': '7'}
        process = self.state / 'proc/7'
        self.key.stop()
        self.assertIsNone(tool.key_is_open(lan))
        process.mkdir(parents=True)
        (process / 'environ').touch()
        for mode, mine, expected in (
                (0o700, True, ['the memory of the player', 'the folder with its key']),
                (0o400, True, ['the memory of the player']), (0o400, False, []),
                (0o700, False, ['the folder with its key']), (0o100, False, ['the folder with its key'])):
            folder.chmod(mode)
            tool.uid = os.geteuid() if mine else os.geteuid() + 1  # As if it belonged to root.
            self.assertEqual(tool.key_is_open(lan), expected)
        folder.chmod(0o700)
        self.assertEqual(tool.key_is_open({**lan, 'state': str(folder / 'gone')}), [])
        # Renamed while the player runs: it still has the old one.
        seen = process / 'root' / folder.relative_to('/')
        seen.mkdir(parents=True)
        folder.rename(folder.with_name('renamed'))
        for mode, expected in ((0o700, ['the folder with its key']), (0o400, [])):
            seen.chmod(mode)
            self.assertEqual(tool.key_is_open(lan), expected)
        seen.chmod(0o700)
        folder.with_name('renamed').rename(folder)

    def test_music_that_was_removed_or_replaced(self):
        self.install()
        old = 'still uses the old one'
        self.player_sees(self.state / 'snd')
        process = self.state / 'proc' / (self.state / 'pid').read_text().strip()
        self.healthy_output()
        self.assertIn('Nothing to do', '\n'.join(self.install().output))
        (process / 'fd').mkdir()
        (process / 'fd/7').symlink_to(self.music)  # As the player keeps it.
        self.healthy_output()
        # Removed: named, and not called old.
        away = self.music.with_name('away')
        self.music.rename(away)
        said = self.status_output()
        self.assertIn('The music folder is not there now', said)
        self.assertNotIn(old, said)
        # Another one: the path leads to it, but the player has the old one open.
        shutil.copytree(away, self.music)
        (process / 'fd/7').unlink()
        (process / 'fd/7').symlink_to(away)
        said = self.status_output()
        self.assertIn(old, said)
        self.assertIn(f'systemctl --user restart {UNIT}', said)
        pid = (self.state / 'pid').read_text()
        self.assertNotIn('Nothing to do', '\n'.join(self.install().output))
        self.assertNotEqual((self.state / 'pid').read_text(), pid)  # Restarted.
        # With network control the list of open files is closed, but the service has a mount of its own.
        shutil.rmtree(self.state / 'proc')
        root = self.player_sees(self.state / 'snd')
        self.healthy_output()
        shown = root / self.music.relative_to('/')
        shown.unlink()
        shown.mkdir()  # Another folder than the one of the machine.
        self.assertIn(old, self.status_output())
        shutil.rmtree(root)
        (root / 'x').mkdir(parents=True)  # Not to be seen at all.
        self.assertIn(old, self.status_output())
        # Other open folders alone say nothing.
        shutil.rmtree(self.state / 'proc')
        self.player_sees(self.state / 'snd')
        process = self.state / 'proc' / (self.state / 'pid').read_text().strip()
        (process / 'fd').mkdir()
        (self.world / 'run/cassist').mkdir(exist_ok=True)
        (process / 'fd/5').symlink_to(self.world / 'run/cassist')
        self.healthy_output()

    def test_what_a_taken_over_player_could_leave_is_named(self):
        folder, _ = self.with_lan()
        runtime = self.world / 'run/cassist'
        runtime.mkdir(exist_ok=True)
        self.healthy_output()
        for place in (runtime, folder / 'identity'):
            left = place / 'x y'
            left.touch()
            self.healthy_output()
            for mode in (0o4755, 0o2755):
                left.chmod(mode)
                said = self.status_output()
                self.assertIn(f'{left} is a program that runs with your rights for whoever starts it', said)
            left.unlink()
        folder.chmod(0o755)
        self.assertIn('is open to other accounts of this computer. Close it: chmod 400 ', self.status_output())
        for mode in (0o450, 0o050):  # Opened to a group while the player kept it closed.
            folder.chmod(mode)
            self.assertIn('Close it: chmod 400 ', self.status_output())
        folder.chmod(0o755)
        (folder / 'identity').rename(self.world / 'identity')
        self.assertIn('Close it: chmod 700 ', self.status_output())
        (self.world / 'identity').rename(folder / 'identity')
        for mode in (0o700, 0o400):  # As this tool makes it, and as the player keeps it.
            folder.chmod(mode)
            self.healthy_output()
        folder.chmod(0o700)

    def test_a_drive_that_is_not_there_is_named(self):
        self.install()
        self.edit_record(active={**self.record()['active'], 'mount': str(self.music)})
        said = self.status_output()
        self.assertIn('The drive with the music is not there now. Connect it.', said)
        self.assertNotIn('still uses the old one', said)
        with unittest.mock.patch.object(Installer, 'is_drive', return_value=True):
            self.assertNotIn('drive with the music', '\n'.join(self.installer_output()))

    def test_a_drive_that_was_pulled_out_but_is_still_shown(self):
        (self.music / 'Artist').mkdir()
        (self.music / 'Artist/song.flac').write_bytes(b'x' * 5000)
        self.install()
        self.healthy_output()
        with unittest.mock.patch.object(Installer, 'dead_music', return_value=('It is dead.', False)):
            said = self.status_output()
            self.assertIn('It is dead.', said)
            self.assertNotIn('Until then', said)
            self.refuse('It is dead.', lambda: self.installer().upgrade())
        with unittest.mock.patch.object(Installer, 'dead_music', return_value=('No answer.', True)), \
                unittest.mock.patch.object(Installer, 'running_weakness', side_effect=AssertionError('would wait')), \
                unittest.mock.patch.object(Installer, 'drop_ins', side_effect=AssertionError('would wait')), \
                unittest.mock.patch.object(Installer, 'music_place', side_effect=AssertionError('would wait')), \
                unittest.mock.patch.object(Installer, 'hidden_problems', side_effect=AssertionError('would wait')), \
                unittest.mock.patch.object(Installer, 'is_drive', side_effect=AssertionError('would wait')):
            self.assertIn('No answer. Until then, status cannot check', self.status_output())
            self.refuse('No answer.', lambda: self.installer().upgrade())
            self.refuse('No answer.', self.install)
        self.upgrade_to('two')
        with unittest.mock.patch.object(Installer, 'dead_music', return_value=('No answer.', True)), \
                unittest.mock.patch.object(Installer, 'music_place', side_effect=AssertionError('would wait')):
            self.refuse('No answer.', lambda: self.installer().rollback())

    def never_touched(self):
        """The music's drive gives no answer, and whatever else touches it fails the test."""
        def guarded(call):
            def ask(path, *words, **more):
                if isinstance(path, (str, bytes, os.PathLike)) and os.fsdecode(path).startswith(str(self.music)):
                    raise AssertionError(f'{call.__name__} would wait for {path}')
                return call(path, *words, **more)
            return ask
        both = contextlib.ExitStack()
        both.enter_context(unittest.mock.patch.object(Installer, 'dead_music', return_value=('No answer.', True)))
        for name in ('stat', 'lstat', 'scandir', 'open', 'access', 'listdir', 'readlink'):
            both.enter_context(unittest.mock.patch.object(os, name, guarded(getattr(os, name))))
        return both

    def test_no_command_waits_for_a_drive_that_hangs(self):
        folder, _ = self.with_lan()
        self.both_know_lan()
        commands = (('install', self.install), ('upgrade', lambda: self.installer().upgrade()),
                    ('rollback', lambda: self.installer().rollback()))
        for interrupted in (False, True):
            for name, command in commands:
                with self.subTest(name, interrupted=interrupted):
                    self.load_world('both know')
                    if interrupted:
                        self.edit_record(pending=self.record()['previous'])
                    before, unit = self.record(), self.unit.read_bytes()
                    with self.never_touched():
                        self.refuse('No answer.', command)
                        self.assertIn('No answer.', self.status_output())
                    self.assertEqual((self.record(), self.unit.read_bytes()), (before, unit))
            with self.subTest('lan off', interrupted=interrupted):  # The port is closed in any case.
                self.load_world('both know')
                if interrupted:
                    self.edit_record(pending=self.record()['previous'])
                with self.never_touched(), self.assertRaisesRegex(Failed, 'properly: No answer. The service was not restarted.'):
                    self.installer().lan('off')
                self.assertFalse(self.socket.exists() or (self.state / 'port-held').exists())
                self.assertTrue(self.record()['lan_off']['proven'])
                self.assertIsNone(self.record()['active']['lan'])
                self.install()  # Once the drive answers again.
                self.healthy_output()
        self.load_world('both know')
        with self.never_touched():
            self.refuse('No answer.', self.turn_on)
            self.installer().uninstall()
        self.assertFalse(self.unit.exists())
        self.assertTrue(folder.exists())

    def test_what_is_said_about_a_drive_that_does_not_answer(self):
        tool, entry = self.installer(), {'library': str(self.music)}
        for code, text in ((3, 'was pulled out or switched off'), (4, 'cannot be read')):
            with unittest.mock.patch.object(tool, 'run', return_value=(code, '', '')) as asked:
                said, silent = tool.dead_music(entry)
            self.assertTrue(asked.call_args.kwargs['leave'])
            self.assertIn(text, said)
            self.assertIn('systemctl --user stop cassist-player.service', said)
            self.assertFalse(silent)
        for code in (0, 1, 127, -9):  # A check that failed itself is no fault of the drive.
            with unittest.mock.patch.object(tool, 'run', return_value=(code, '', '')):
                self.assertEqual(tool.dead_music(entry), ('', False))
        tool.music_seconds = 0.2
        with unittest.mock.patch.object(private_install, 'READ_MUSIC', 'import time; time.sleep(60)'):
            said, silent = tool.dead_music(entry)
        self.assertIn('gave no answer within 0.2 seconds', said)
        self.assertTrue(silent)

    def test_the_real_answers_reach_the_owner(self):
        """The question and what is made of it together, with a real folder. Only the calls are made to fail."""
        (self.music / 'song.flac').write_bytes(b'x' * 5000)
        tool = self.installer()
        tool.block_devices = self.state / 'devices'
        tool.block_devices.mkdir()
        (tool.block_devices / '8:1').touch()
        entry = {'library': str(self.music)}
        begin = 'import os\nos.major = lambda device: {}\nos.minor = lambda device: {}\n'
        broken = 'def broken(*words):\n    raise OSError(5, "x")\nos.readv = broken\n'
        for before, text in ((begin.format(8, 1), ''), (begin.format(8, 17), 'was pulled out or switched off'),
                             (begin.format(8, 1) + broken, 'cannot be read. It may have been pulled out')):
            with self.subTest(text), unittest.mock.patch.object(
                    private_install, 'READ_MUSIC', before + private_install.READ_MUSIC):
                said, silent = tool.dead_music(entry)
                self.assertFalse(silent)
                self.assertIn(text, said) if text else self.assertEqual(said, '')

    def test_a_drive_that_is_mounted_on_demand_is_opened_first(self):
        """Only opening its folder mounts such a drive again. A stand-in: no automount can be made here."""
        self.install()
        self.player_sees(self.music)
        empty, real_stat = os.stat(self.stubs), os.stat
        opened = []

        def look(path, *words, **more):
            return empty if str(path) == str(self.music) and not opened else real_stat(path, *words, **more)
        real_open = os.open

        def note(path, *words, **more):
            if str(path) == str(self.music):
                opened.append(path)
            return real_open(path, *words, **more)
        entry = self.record()['active']
        with unittest.mock.patch.object(os, 'stat', look), unittest.mock.patch.object(os, 'open', note):
            self.assertFalse(self.installer().stale_music(entry))
        self.assertTrue(opened)

    def test_a_process_that_waits_for_a_drive_is_left(self):
        tool = self.installer()
        waited = []

        def wait(child, timeout=None):
            waited.append(timeout)
            if timeout is None:
                return real_wait(child)
            raise subprocess.TimeoutExpired('x', timeout)
        real_wait = subprocess.Popen.wait
        with unittest.mock.patch.object(subprocess.Popen, 'wait', wait), warnings.catch_warnings():
            warnings.simplefilter('ignore', ResourceWarning)
            self.assertIsNone(tool.run(['sleep', '60'], 0.1, leave=True)[0])
            self.assertEqual(waited, [1])
            self.assertIsNone(tool.run(['sleep', '60'], 0.1)[0])
        self.assertEqual(waited, [1, None])

    def test_the_drive_itself_is_asked(self):
        """The real check, with a wrapper that makes calls fail as a dead drive does. No real drive is pulled out."""
        folder = self.music / 'Artist/Album'
        folder.mkdir(parents=True)
        for number in range(3):
            (folder / f'{number}.flac').write_bytes(b'x' * 5000)
        devices = self.state / 'devices'
        devices.mkdir()

        table = self.state / 'mountinfo'

        def ask(before='', library=self.music):
            script = 'import errno, os\n' + before + '\n' + private_install.READ_MUSIC
            done = subprocess.run([sys.executable, '-I', '-S', '-c', script, str(library), str(devices),
                                   str(table)],
                                  capture_output=True, text=True, timeout=LIMIT)
            self.assertEqual(done.stderr, '')
            return done.returncode
        major = 'os.major = lambda device: {}\nos.minor = lambda device: 17'
        self.assertEqual(ask(major.format(8)), 0)  # An empty list of devices tells nothing.
        (devices / '8:1').touch()
        self.assertEqual(ask(major.format(8)), 3)
        self.assertEqual(ask(major.format(0)), 0)  # A network drive has no device.
        (devices / '8:17').symlink_to('../somewhere')
        self.assertEqual(ask(major.format(8)), 0)
        number = major.format(0) + '\n'
        fail = '''
def broken(*words, real=os.{0}, **more):
    if {1}:
        raise OSError(errno.{2}, 'x')
    return real(*words, **more)
os.{0} = broken
'''
        dead = ('EIO', 'ENXIO', 'ENODEV', 'ESHUTDOWN', 'ESTALE', 'ENOTCONN', 'ENOMEDIUM', 'ETIMEDOUT', 'EHOSTDOWN',
                'EREMOTEIO')
        for error, code in (*((name, 4) for name in dead), ('EACCES', 0), ('ENOENT', 0)):
            for call in ('fstat', 'scandir', 'open', 'readv') if error in ('EIO', 'EACCES', 'ENOENT') else ('readv',):
                with self.subTest(call=call, error=error):
                    self.assertEqual(ask(number + fail.format(call, 'True', error)), code)
        # A song on another drive, mounted inside the music, is no sign of life. The folder itself is asked first.
        other = ('import types\nasked = []\nreal_fstat = os.fstat\ndef other(fd):\n    info = real_fstat(fd)\n'
                 '    asked.append(1)\n    return types.SimpleNamespace(st_mode=info.st_mode, st_size=info.st_size, '
                 'st_dev=info.st_dev + (1 < len(asked) < 4))\nos.fstat = other\n')
        self.assertEqual(ask(number + other + fail.format('readv', 'True', 'EIO')), 4)
        self.assertEqual(ask(number + other.replace('< 4', '< 40') + fail.format('readv', 'True', 'EIO')), 0)
        # Another drive inside the music is not even looked at, whatever its name and wherever a link leads.
        (self.music / 'usb é 1').mkdir()
        listed = table.read_bytes()
        table.write_bytes(listed + b'9 1 0:9 / ' + os.fsencode(self.music).replace(b' ', b'\\040')
                          + b'/usb\\040\\303\\251\\0401 rw - x x rw\n')
        touched = '"usb" in str(words[0])'
        self.assertEqual(ask(number + fail.format('scandir', touched, 'EIO') + fail.format('readv', 'True', 'EACCES')),
                         0)
        link = self.world / 'link to the music'
        link.symlink_to(self.music)  # The list of mounts has the folder that it leads to.
        self.assertEqual(ask(number + fail.format('scandir', touched, 'EIO') + fail.format('readv', 'True', 'EACCES'),
                             link), 0)
        table.write_bytes(listed)
        self.assertEqual(ask(number + fail.format('scandir', touched, 'EIO') + fail.format('readv', 'True', 'EACCES')),
                         4)
        # One bad song is not a dead drive, and not every file system can read past the memory.
        self.assertEqual(ask(number + 'calls = []\n' + fail.format('readv', 'not calls.append(1) and len(calls) < 2',
                                                                   'EIO')), 0)
        direct = fail.format('open', 'words[1] & os.O_DIRECT', 'EINVAL')
        self.assertEqual(ask(number + direct), 0)
        self.assertEqual(ask(number + direct + fail.format('readv', 'True', 'EIO')), 4)
        # The first read must go past the memory.
        self.assertEqual(ask(number + fail.format('open', 'words[1] & os.O_DIRECT', 'EIO')), 4)
        # A long list of folders must not keep it from reaching a song.
        shutil.rmtree(self.music)
        self.music.mkdir()
        for name in range(1200):
            (self.music / f'x{name}').mkdir()
            (self.music / f'x{name}/song.flac').write_bytes(b'x' * 5000)
        self.assertEqual(ask(number + fail.format('readv', 'True', 'EIO')), 4)
        shutil.rmtree(self.music)
        self.music.mkdir()
        self.assertEqual(ask(number), 0)  # No music is no dead drive.

    def installer_output(self):
        tool = self.installer()
        tool.status()
        return tool.output

    def test_another_folder_in_the_place_of_the_music(self):
        self.install()
        with unittest.mock.patch.object(Installer, 'running_weakness', return_value=[private_install.MUSIC]):
            said = self.status_output()
            self.assertIn('or another systemd file showed something else there. Run install again', said)
            self.assertNotIn('without all of its protection', said)
            self.assertNotIn('Nothing to do', '\n'.join(self.install().output))

    def test_lan_off_says_what_it_has_really_seen(self):
        self.with_lan()
        with unittest.mock.patch.object(Installer, 'port_state', return_value='no address'), \
                unittest.mock.patch.object(Installer, 'port_users', return_value=[]):
            text = self.off_output()
        self.assertIn('does not have that address now, and nothing waits for connections there', text)
        self.assertNotIn('refused', text)

    def test_no_lan_on_before_the_old_port_is_closed(self):
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')
        self.turn_on()
        other = self.held_by_another()
        with self.assertRaises(Failed):
            self.installer().lan('off')
        with self.assertRaisesRegex(Refused, 'its last port is not known to be closed. Something still answers'):
            self.turn_on()
        other.stop()
        self.installer().lan('off')
        self.turn_on()  # At once.
        self.assertIsNone(self.record()['lan_off'])
        self.healthy_output()

    def test_a_long_list_of_mounts_is_read_quickly(self):
        rows = ['1 0 0:1 / / rw - ext4 x rw', *(f'{number} 1 0:{number} / /m/{number} rw - tmpfs x rw'
                                                for number in range(2, 4000))]
        (self.state / 'mountinfo').write_text('\n'.join(rows) + '\n')
        tool, started = self.installer(), time.monotonic()
        mounts = tool.mounts()
        for number in range(2, 4000):
            self.assertEqual(tool.visible(Path(f'/m/{number}/x'), mounts).number, str(number).encode())
        self.assertLess(time.monotonic() - started, 10)  # Once 60 s and more: each look read the whole list.

    def test_what_a_hidden_home_folder_does_not_allow(self):
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')
        self.turn_on()
        before = self.record()
        inside = self.home / 'bin/ffmpeg'
        inside.parent.mkdir()
        shutil.copy(self.stubs / 'ffmpeg', inside)
        link = self.world / 'link to ffmpeg'
        link.symlink_to(inside)
        quoted = self.world / 'my "music"'
        quoted.mkdir()
        (quoted / 'song.flac').touch()
        for settings, text in (({'ffmpeg': str(inside)},
                                'ffmpeg at .* is in a home folder, .*--ffmpeg /usr/bin/ffmpeg'),
                               ({'ffmpeg': str(link)}, 'ffmpeg at .* is in a home folder'),
                               ({'library': str(quoted)}, 'has a quote, a backslash, a line break')):
            with self.subTest(text):
                self.refuse(text, lambda: self.install(**settings))
                self.assertEqual(self.record(), before)
        tool = self.installer()
        self.assertIn('contains your whole home folder', tool.home_problems(
            {**before['active'], 'library': str(self.home)})[0])
        lan = {**before['active']['lan'], 'state': '/home/u/a\nb'}
        self.assertIn('The folder for the key', ' '.join(tool.home_problems({**before['active'], 'lan': lan})))
        tool.home_folders = (Path('/nonexistent'),)
        self.assertIn('is not below /home', tool.home_problems(before['active'])[0])
        linked = self.world / 'home link'
        linked.symlink_to(self.home)
        tool = self.installer()
        tool.home, tool.home_folders = str(linked), (self.world,)
        self.assertIn('is a link to', tool.home_problems({**before['active'], 'ffmpeg': '', 'aplay': ''})[0])
        self.installer().lan('off')
        self.install(ffmpeg=str(inside))  # Without network control it works as before.

    def test_the_place_of_the_music_on_its_drive(self):
        tool = self.installer()
        music = self.music / 'a b\\c'
        music.mkdir()
        def escaped(path):
            return str(path).replace('\\', '\\134').replace(' ', '\\040')
        entry = {'library': str(music), 'mount': str(self.music)}
        for base, place in (('/', '/a\\040b\\134c'), ('/@music', '/@music/a\\040b\\134c')):  # As with btrfs.
            (self.state / 'mountinfo').write_text(
                f'1 0 0:1 / / rw - synthetic none rw\n2 1 0:2 {base} {escaped(self.music)} rw - synthetic none rw\n')
            self.assertEqual(tool.music_place(entry), place)
        self.assertEqual(tool.music_place({**entry, 'mount': ''}), '')

    def test_other_files_that_show_the_home_folder(self):
        self.with_lan()
        for value, line, doubt in (('read-only', 'ProtectHome=read-only', 'removed'),
                                   ('yes', 'ProtectHome=yes', 'removed'),
                                   ('tmpfs', f'BindReadOnlyPaths={self.home}/.ssh', 'removed'),
                                   ('tmpfs', 'BindPaths=/home', 'removed'), ('tmpfs', 'Nice=5', '')):
            self.in_force(ProtectHome=value)
            self.drop_in(line)
            with self.subTest(line), unittest.mock.patch.object(private_install, 'HOMES', (str(self.home), '/home')):
                self.assertEqual(self.installer().drop_ins()[1], doubt)
        self.installer().lan('off')
        self.in_force(ProtectHome='read-only')
        self.drop_in('ProtectHome=read-only')
        self.assertEqual(self.installer().drop_ins()[1], '')  # As before, without network control.

    def test_going_back_finds_the_place_on_the_drive(self):
        """A version from before this was recorded has none, and with network control it would not start."""
        self.with_lan()
        self.both_know_lan()
        with unittest.mock.patch.object(Installer, 'music_place', return_value='/found'):
            self.installer().rollback()
        self.assertEqual(self.record()['active']['place'], '/found')
        self.assertIn('"/found"', self.unit.read_text())

    def test_a_running_player_is_compared_with_all_that_its_unit_gives(self):
        _, lan = self.with_lan()
        self.running.stop()
        home, run = private_install.real(self.home), private_install.real(self.world / 'run')
        words = ('player', '--library', str(self.music), '--state', lan['state'], '--lan-listener', 'systemd')
        entry = {**self.record()['active'], 'sound': 'direct'}

        def escaped(path):
            return str(path).replace(' ', '\\040')

        def weakness(*rows, words=words, entry=entry, drop=(), sees=(), before=()):
            """rows: (point, base, options, kind). Those of the unit come first."""
            unit = [(place, '/', 'ro', 'tmpfs') for place in (
                '/run', '/dev', '/dev/shm', '/tmp', '/var/tmp', '/run/user', str(home), str(run))]
            unit += [(path, path, 'rw', 'ext4') for path in ('/dev/null', '/dev/snd', lan['state'], f'{run}/cassist')]
            unit += [(path, path, 'ro', 'ext4') for path in (str(self.root), str(self.music))]
            table = ['1 0 0:1 / / ro - ext4 x rw']
            if str(home) not in drop:  # Covered by the empty home folder.
                table.append(f'2 1 0:1 /secret {escaped(home)}/.ssh ro - ext4 x rw')
            points = {'/': 1}
            for number, (point, base, options, kind) in enumerate(
                    [*before, *(row for row in unit if row[0] not in drop), *rows], 3):
                above = max((place for place in points if place != point and (str(point) + '/').startswith(
                    place.rstrip('/') + '/')), key=len)
                parent = points.get(str(point)) or points[above]
                kind, _, device = kind.partition(' ')
                device = device or (number if kind == 'tmpfs' else 1)
                table.append(f'{number} {parent} 0:{device} {escaped(base)} {escaped(point)} '
                             f'{options} - {kind} x rw')
                points[str(point)] = number
            self.player_runs(words=words)
            (self.state / 'proc' / (self.state / 'pid').read_text().strip() / 'mountinfo').write_text(
                '\n'.join(table) + '\n')
            with unittest.mock.patch.object(Installer, 'sees', lambda _, process, path: path in sees):
                return self.installer().running_weakness(entry)

        def bound(path, base=None, options='ro'):
            return str(path), str(base or path), options, 'ext4'
        # These folders are wherever the tests put their files, usually in /tmp.
        temporary = {Path('/tmp'), Path('/var/tmp')} & set(private_install.real(self.music).parents)
        elsewhere = 'TemporaryFileSystem' if temporary else 'ProtectSystem'
        self.assertEqual(weakness(), [])
        self.assertEqual(weakness(bound('/mnt/other')), [])  # What the machine has there, read-only.
        self.assertEqual(weakness(('/opt', '/', 'rw', 'tmpfs')), [])  # A new empty folder.
        for row, name in (
                *((bound(home / more), 'ProtectHome') for more in (
                    '.local', '.local/share', '.local/share/keyrings', '.ssh', 'x')),
                (bound(Path(lan['state']) / 'inside', home / '.ssh'), 'ProtectHome'),  # In a shown folder.
                (bound(self.music, home / '.ssh'), private_install.MUSIC),  # In the place of one.
                (bound(self.music / 'usb', options='rw'), None),  # Not on the machine: see below.
                (bound(lan['state'], home / '.ssh'), 'ProtectHome'), (bound(home), 'ProtectHome'),
                (bound('/opt', '/run/lower'), 'ProtectSystem'), (bound('/etc', options='rw'), 'ProtectSystem'),
                (bound('/opt/s', '/run/docker.sock'), 'ProtectSystem'),
                (bound('/run/docker.sock'), 'TemporaryFileSystem'), (bound('/run/user/1/bus'), 'TemporaryFileSystem'),
                (bound(run / 'bus'), 'TemporaryFileSystem'), (bound(run / 'pulse'), 'TemporaryFileSystem'),
                (bound(run / 'pipewire-0'), 'TemporaryFileSystem'), (bound('/dev/pts'), 'TemporaryFileSystem'),
                (bound('/dev/shm'), 'TemporaryFileSystem'), (bound('/tmp', home / '.ssh'), 'TemporaryFileSystem'),
                (bound('/var/tmp'), 'TemporaryFileSystem'), (bound('/tmp/.X11-unix'), 'TemporaryFileSystem')):
            with self.subTest(row):
                self.assertEqual(weakness(row), [name or elsewhere])
        for place, name in (('/tmp', 'TemporaryFileSystem'), (home, 'ProtectHome')):  # Of the machine, also in memory.
            with self.subTest(place), unittest.mock.patch.object(Installer, 'mounts', lambda tool, table=None, real=(
                    Installer.mounts): real(tool, table) if table else [*real(tool), real(tool)[0]._replace(
                        number=b'9', parent=b'1', device=b'0:77', point=Path('/run'), kind=b'tmpfs')]):
                self.assertEqual(weakness((str(place), '/', 'ro', 'tmpfs 77')), [name])
        self.assertEqual(weakness(('/tmp', '/', 'rw', 'ext4 88')), ['TemporaryFileSystem'])  # Another drive there.
        self.assertEqual(weakness(drop=(str(home),), sees=(home,)), ['ProtectHome'])  # No line for it at all.
        # What is no weakness: a sound server made anew, a drive that was removed, and what the machine has there too.
        sound = {**entry, 'sound': 'pulse'}
        self.assertEqual(weakness(bound(run / 'pulse', f'{run}/pulse//deleted'), entry=sound), [])
        drive = {**entry, 'mount': str(self.music), 'place': '/album'}  # It was removed.
        self.assertEqual(weakness(bound(self.music, '/album'), entry=drive), [])
        self.assertEqual(weakness(bound(self.music, home / '.ssh'), entry=drive), [private_install.MUSIC])
        with unittest.mock.patch.object(Installer, 'is_drive', return_value=True):  # Back, as another device.
            (self.state / 'mountinfo').write_text(
                f'1 0 0:1 / / rw - ext4 x rw\n2 1 0:99 /album {escaped(self.music)} rw - ext4 x rw\n')
            self.assertEqual(weakness(bound(self.music, '/album'), entry=drive), [])
            self.assertEqual(weakness(bound(self.music, '/other'), entry=drive), [private_install.MUSIC])
        (self.state / 'mountinfo').write_text(
            f'1 0 0:1 / / rw - ext4 x rw\n2 1 0:1 /nested {escaped(self.music)}/nested rw - ext4 x rw\n')
        self.assertEqual(weakness(bound(self.music / 'nested', '/nested')), [])
        # Music below a drive in /run/media, which some desktops use: systemd mounts it once more, read-only.
        media = '/run/media/u/D'
        (self.state / 'mountinfo').write_text(f'1 0 0:1 / / rw - ext4 x rw\n2 1 0:98 / {media} rw - ext4 x rw\n')
        plain = {**entry, 'lan': None, 'mount': media, 'place': '/Music', 'library': f'{media}/Music'}
        none = (str(home), '/run/user', str(self.root), str(self.music), lan['state'])
        rows = (media, '/', 'ro', 'ext4 98'), (f'{media}/Music', '/Music', 'ro', 'ext4 98')
        listed = ('player', '--library', f'{media}/Music')
        with unittest.mock.patch.object(Installer, 'is_drive', return_value=True):
            self.assertEqual(weakness(*rows, words=listed, entry=plain, drop=none), [])
            self.assertEqual(weakness(*rows, (f'{media}/Music', '/Other', 'ro', 'ext4 98'), words=listed, entry=plain,
                                      drop=none), [private_install.MUSIC])
        # A drive that was removed, while its device is still mounted elsewhere: the service keeps both mounts.
        media = '/media/u/D'
        (self.state / 'mountinfo').write_text('1 0 0:1 / / rw - ext4 x rw\n2 1 0:98 / /mnt/same rw - ext4 x rw\n')
        gone = {**entry, 'mount': media, 'place': '/Music', 'library': f'{media}/Music'}
        listed = (*words[:2], f'{media}/Music', *words[3:])
        kept = f'{media}/Music', '/Music', 'ro', 'ext4 98'
        for drive_row, weak in (((media, '/', 'ro', 'ext4 98'), []),
                                ((media, '/x', 'ro', 'ext4 98'), ['ProtectSystem']),
                                ((media, '/', 'rw', 'ext4 98'), ['ProtectSystem'])):
            self.assertEqual(weakness(drive_row, kept, words=listed, entry=gone, drop=(str(self.music),)), weak)
        # The music folder is a link: systemd mounts it there, not where the link leads.
        (self.state / 'mountinfo').write_text('1 0 0:1 / / rw - ext4 x rw\n')
        link = self.home / 'Music link'
        link.symlink_to(self.music)
        linked = (*words[:2], str(link), *words[3:])
        self.assertEqual(weakness(bound(link, self.music), words=linked, drop=(str(self.music),)), [])
        self.assertEqual(weakness(bound(link, home / '.ssh'), words=linked, drop=(str(self.music),)),
                         [private_install.MUSIC])
        # The empty folders themselves: read-only, but for those that the player may write to.
        for place in (*private_install.HIDDEN, str(run), '/run/user', str(home)):
            with self.subTest(writable=place):
                name = 'ProtectHome' if place == str(home) else 'TemporaryFileSystem'
                self.assertEqual(weakness((place, '/', 'rw', 'tmpfs')),
                                 [] if place in private_install.WRITABLE_HIDDEN else [name])
        # What systemd 252 to 254 adds without network control: a part of our empty /run once more, at its own
        # place. The rows are as measured in a service in which its two mount calls were repeated.
        again = '/run/user', '/user', 'ro', 'tmpfs 50'
        ours = '/run', '/', 'ro', 'tmpfs 50'
        off = {**entry, 'lan': None}
        gone = ('/run', '/run/user', str(home), str(self.root), str(self.music), lan['state'])
        rows = [(str(run), '/', 'ro', 'tmpfs 51'), (f'{run}/cassist', f'{run}/cassist', 'rw', 'ext4')]
        self.assertEqual(weakness(ours, *rows, again, *rows, words=words[:3], entry=off, drop=gone), [])
        for name, other in (('writable', (*again[:2], 'rw', again[3])),
                            ('another part', ('/run/user', '/x', 'ro', again[3])),
                            ('another place', ('/run/lower', '/user', 'ro', again[3])),
                            ('of the machine', ('/run/user', '/user', 'ro', 'tmpfs 77'))):
            with self.subTest(name), unittest.mock.patch.object(Installer, 'mounts', lambda tool, table=None, real=(
                    Installer.mounts): real(tool, table) if table else [*real(tool), real(tool)[0]._replace(
                        number=b'9', parent=b'1', device=b'0:77', point=Path('/run'), kind=b'tmpfs')]):
                self.assertEqual(weakness(ours, *rows, other, *rows, words=words[:3], entry=off, drop=gone),
                                 ['TemporaryFileSystem'])
        # So can /dev/shm be.
        shm = str(self.world / 'shm')
        with unittest.mock.patch.multiple(
                private_install, HIDDEN=(*private_install.HIDDEN, shm), WRITABLE_HIDDEN=(shm,)):
            (self.world / 'shm').symlink_to('/run/for shared memory')
            self.assertEqual(weakness(('/run/for shared memory', '/', 'rw', 'tmpfs')), [])
            self.assertEqual(weakness((str(self.world / 'shm'), '/', 'rw', 'tmpfs')), [])
        # An empty folder of the unit that comes last. Not /tmp: that would cover the files of this test.
        last = '/dev/shm', '/', 'rw', 'tmpfs'
        # The install folder and the music themselves, made writable. The state folder has to be.
        rw = {str(place): (str(place), str(place), 'rw', 'ext4') for place in (self.root, self.music, lan['state'])}
        (self.state / 'mountinfo').write_text('1 0 0:1 / / rw - ext4 x rw\n')
        for place, name in ((str(self.root), 'ProtectHome'), (str(self.music), private_install.MUSIC),
                            (lan['state'], None)):
            with self.subTest(writable=place):
                self.assertEqual(weakness(before=[('/run/user', '/', 'ro', 'tmpfs')], drop=(place,)), [])
                early = weakness(rw[place], last, drop=(place,))
                self.assertEqual(early, [name] if name else [])
        # A drive inside the music folder, or inside the music's drive: the same.
        for inner, options in ((self.music / 'usb', {}), (Path('/run/media/u/D/usb'), {
                'words': ('player', '--library', '/run/media/u/D/Music'), 'drop': none, 'entry': {
                    **entry, 'lan': None, 'mount': '/run/media/u/D', 'place': '/Music'}})):
            (self.state / 'mountinfo').write_text(
                f'1 0 0:1 / / rw - ext4 x rw\n2 1 0:98 / /run/media/u/D rw - ext4 x rw\n'
                f'3 {2 if options else 1} 0:1 /usb {escaped(inner)} rw - ext4 x rw\n')
            outer = [('/run/media/u/D', '/', 'ro', 'ext4 98')] if options else []
            row = str(inner), '/usb', 'rw', 'ext4'
            with self.subTest(inner=inner), unittest.mock.patch.object(Installer, 'is_drive', return_value=True):
                # Before the empty folders of the unit, so from the start; and after them, so later.
                early = weakness(*outer, row, last, **options)
                self.assertEqual(early, ['TemporaryFileSystem' if options else elsewhere])
                closed = *row[:2], 'ro', 'ext4'
                self.assertEqual(weakness(*outer, closed, last, **options), [])
                self.assertEqual(weakness(*outer, row, **options), [])
        # Shown several times by the service, but once on the machine: later is fine, from the start is not.
        (self.state / 'mountinfo').write_text(
            '1 0 0:1 / / rw - ext4 x rw\n2 1 0:98 / /run/media/u/D rw - ext4 x rw\n'
            '3 2 0:97 / /run/media/u/D/Music/usb rw - ext4 x rw\n')
        several = {'words': ('player', '--library', '/run/media/u/D/Music'), 'drop': none, 'entry': {
            **entry, 'lan': None, 'mount': '/run/media/u/D', 'place': '/Music'}}
        outer = [('/run/media/u/D', '/', 'ro', 'ext4 98'), ('/run/media/u/D/Music', '/Music', 'ro', 'ext4 98')]
        usb = '/run/media/u/D/Music/usb', '/', 'rw', 'ext4 97'
        with unittest.mock.patch.object(Installer, 'is_drive', return_value=True):
            self.assertEqual(weakness(*outer, last, usb, usb, usb, **several), [])
            self.assertEqual(weakness(*outer, usb, usb, last, usb, **several), [])  # Only the one on top counts.
            self.assertEqual(weakness(*outer, usb, last, **several), ['TemporaryFileSystem'])
        # The home folders are a drive of their own, so the music and the state folder are on the same one.
        (self.state / 'mountinfo').write_text(
            f'1 0 0:1 / / rw - ext4 x rw\n2 1 0:98 / {escaped(home)} rw - ext4 x rw\n'
            f'3 2 0:98 /in {escaped(lan["state"])}/in rw - ext4 x rw\n')
        inside = {str(place): '/' + str(Path(place).relative_to(home)) for place in (lan['state'], self.root)}
        parts = [(place, base, 'rw' if place == lan['state'] else 'ro', 'ext4 98') for place, base in inside.items()]
        shared = {'entry': {**entry, 'mount': str(home), 'place': '/Music', 'library': f'{home}/Music'},
                  'words': (*words[:2], f'{home}/Music', *words[3:]), 'drop': (*inside, str(self.music))}
        parts.append((f'{home}/Music', '/Music', 'ro', 'ext4 98'))
        with unittest.mock.patch.object(Installer, 'is_drive', return_value=True):
            self.assertEqual(weakness(*parts, last, **shared), [])
            self.assertEqual(weakness(*parts, (f'{lan["state"]}/in', '/in', 'rw', 'ext4 98'), last, **shared), [])
            opened = [(*part[:2], 'rw', part[3]) for part in parts]
            self.assertEqual(weakness(parts[0], opened[1], parts[2], last, **shared), ['ProtectHome'])
        # Also with the state folder on a drive of its own there.
        table = self.state / 'mountinfo'
        table.write_text(table.read_text() + f'4 2 0:97 / {escaped(lan["state"])} rw - ext4 x rw\n')
        parts[0] = lan['state'], '/', 'rw', 'ext4 97'
        with unittest.mock.patch.object(Installer, 'is_drive', return_value=True):
            self.assertEqual(weakness(*parts, last, **shared), [])
            self.assertEqual(weakness((lan['state'], '/.ssh', 'rw', 'ext4 98'), *parts[1:], last, **shared),
                             ['ProtectHome'])
        # The state folder is there to be written to, also where something is mounted in it.
        (self.state / 'mountinfo').write_text(
            f'1 0 0:1 / / rw - ext4 x rw\n2 1 0:1 /in {escaped(lan["state"])}/in rw - ext4 x rw\n')
        self.assertEqual(weakness(bound(lan['state'] + '/in', '/in', 'rw'), last), [])
        # A drive that was mounted later is writable. One that was so from the start was made so by another file.
        (self.state / 'mountinfo').write_text(
            '1 0 0:1 / / rw - ext4 x rw\n2 1 0:1 /disk /mnt/disk rw - ext4 x rw\n3 1 0:1 /proc /proc rw - proc x rw\n'
            '4 1 0:1 /auto /mnt/auto rw - autofs x rw\n')
        disk = '/mnt/disk', '/disk', 'rw', 'ext4'
        self.assertEqual(weakness(disk), [])
        self.assertEqual(weakness(before=[disk]), ['ProtectSystem'])
        self.assertEqual(weakness(disk, disk), ['ProtectSystem'])  # Twice, but once on the machine.
        self.assertEqual(weakness(before=[
            ('/proc', '/proc', 'rw', 'proc'), ('/mnt/auto', '/auto', 'rw', 'autofs')]), [])
        (self.state / 'mountinfo').write_text('1 0 0:1 / / rw - ext4 x rw\n')
        # Without network control the home folder can be read, but not changed.
        plain, off = words[:3], {**entry, 'lan': None}
        none = (str(home), '/run/user', str(self.root), str(self.music), lan['state'])
        self.assertEqual(weakness(bound(home / 'x'), words=plain, entry=off, drop=none), [])
        self.assertEqual(weakness(bound(home / 'x', options='rw'), words=plain, entry=off, drop=none), ['ProtectHome'])

    def test_a_new_version_with_an_open_key_is_put_back(self):
        folder, _ = self.with_lan()
        self.both_know_lan()
        for name, command in (('upgrade', lambda: self.upgrade_to('three')),
                              ('rollback', lambda: self.installer().rollback())):
            self.load_world('both know')
            with self.subTest(name), unittest.mock.patch.object(Installer, 'knows_lan', return_value=True), \
                    unittest.mock.patch.object(Installer, 'key_is_open', return_value=['the memory of the player']):
                with self.assertRaisesRegex(Failed, 'not closed to programs in the service .the memory of the player'):
                    command()
            self.assertEqual(self.record()['active']['commit'], self.commits['two'])
            self.assertTrue((self.state / 'active').exists())
        self.load_world('both know')
        (self.state / 'fail-socket').touch()  # Only without network control: no reason to go back.
        tool = self.installer()
        with unittest.mock.patch.object(Installer, 'running_weakness', return_value=[]):
            tool.rollback()
        self.assertEqual(self.record()['active']['commit'], self.commits['one'])
        self.assertIn('runs, but without network control', '\n'.join(tool.output))

    def with_old_list(self, **changes):
        """Before an update from a version with an old list of paired devices. The new player only refuses it."""
        folder, _ = self.with_lan()
        self.both_know_lan()
        (folder / 'pairings').mkdir(mode=0o700)
        (folder / 'pairings/controllers.json').write_text('{"version":3,"body":{"records":["Kitchen"]}}\n')
        folder.chmod(0o400)
        real, test = Installer.probe, self

        def probe(tool, entry, timeout):
            good, text, report = real(tool, entry, timeout)
            if entry['commit'] == test.commits['three'] and entry['lan'] and report:
                with tool.opened(folder) as fd:
                    is_old = os.path.exists(f'/proc/self/fd/{fd}/pairings/controllers.json')
                report = {**report, 'lan': {'state': 'failed', 'reason': 'pairing_store_old_version'} if is_old else
                          changes or {'state': 'running'}}
            return good, text, report
        for patch in (unittest.mock.patch.object(Installer, 'probe', probe),
                      unittest.mock.patch.object(Installer, 'knows_lan', return_value=True)):
            patch.start()
            self.addCleanup(patch.stop)
        return folder

    def lists(self, folder):
        """The names in the state folder, and what the old list says, wherever it is. The folder is closed again."""
        self.assertEqual(stat.S_IMODE(folder.stat().st_mode), 0o400)
        with self.installer().opened(folder) as fd:
            place = Path(f'/proc/self/fd/{fd}')
            found = [path.read_text() for path in place.glob('pairings*/controllers.json')]
            self.assertEqual((place / 'identity/key.der').read_text(), 'key')
            return sorted(path.name for path in place.iterdir()), found

    @staticmethod
    def once(name, wanted, error):
        """This function of the system does its work, and then the first wanted call fails."""
        real, left = getattr(os, name), [1]

        def call(*args, **options):
            is_it = left and wanted(*args, **options)
            answer = real(*args, **options)
            if is_it:
                left.clear()
                raise error
            return answer
        return unittest.mock.patch.object(os, name, call)

    def not_begun_anew(self, folder):
        before = self.lists(folder), self.record(), (self.state / 'pid').read_text()
        with self.assertRaisesRegex(Refused, 'not from an earlier version'):
            self.installer().begin_anew()
        self.assertEqual((self.lists(folder), self.record(), (self.state / 'pid').read_text()), before)

    OLD_ONE = ['{"version":3,"body":{"records":["Kitchen"]}}\n']

    def test_an_update_that_cannot_read_the_old_list_stays_and_names_one_command(self):
        folder = self.with_old_list()
        said = '\n'.join(self.upgrade_to('three').output)
        self.assertEqual(self.record()['active']['commit'], self.commits['three'])
        self.assertTrue(self.record()['active']['lan'])
        self.assertIn('this one cannot read it. It was not changed, and the music plays. To begin a new list, run '
                      'begin-anew. Then pair every device again.', said)
        self.assertEqual(self.lists(folder), (['identity', 'pairings'], self.OLD_ONE))
        tool = self.installer()
        self.assertFalse(tool.status())
        self.assertIn('run begin-anew.', '\n'.join(tool.output))
        with unittest.mock.patch.object(Installer, 'address_problems', return_value=[]):
            with self.assertRaisesRegex(Failed, 'run begin-anew.* After that, run this command again'):
                self.turn_on(port=9443)

        tool = self.installer()
        self.assertIsNone(tool.begin_anew())
        day = time.strftime('%Y%m%d', time.gmtime())
        aside = f'pairings-old-{day}-1'
        self.assertEqual(self.lists(folder), (['identity', aside], self.OLD_ONE))
        said = '\n'.join(tool.output)
        self.assertIn(f'put aside as {folder}/{aside}. Nothing in it was changed. Do not put it back', said)
        self.assertIn('no device is paired. To pair one, run: cassist-engine player pair', said)
        self.assertEqual((self.record()['pending'], self.record()['active']['commit']), (None, self.commits['three']))
        self.assertTrue(self.installer().status())
        # Not a second time: this list is good.
        self.not_begun_anew(folder)
        # What it has made is in the way of nothing, whether it is from this command or from the player's own steps.
        with self.installer().opened(folder) as fd:
            os.mkdir('pairings-old', dir_fd=fd)
        with unittest.mock.patch.object(Installer, 'address_problems', return_value=[]):
            self.turn_on(port=9443)
        self.assertEqual(self.record()['active']['lan']['port'], 9443)
        tool = self.installer()
        tool.uninstall(delete_pairings=True)
        self.assertFalse(folder.exists())
        self.assertIn('Deleted the key and the paired devices of network control.', tool.output)

    def test_begin_anew_without_network_control(self):
        folder = self.with_old_list()
        self.installer().lan('off')
        self.upgrade_to('three')
        real, state = Installer.opened, self.state

        def opened(tool, place):
            self.assertFalse((state / 'active').exists(), 'the folder with the key was opened while the player runs')
            return real(tool, place)
        guard = unittest.mock.patch.object(Installer, 'opened', opened)
        engine = self.root / 'current/cassist-engine'
        self.not_begun_anew(folder)  # This player reads it.
        engine.chmod(0o700)
        with engine.open('a') as stream:
            stream.write('# pairing_store_old_version\n')
        manifest = engine.with_name('manifest.json')
        manifest.write_text(json.dumps({**json.loads(manifest.read_text()), 'sha256': private_install.digest(engine)}))
        folder.chmod(0o700)
        self.save_world('off, old list')
        for text in ('{"version":4}', '{"version":true}', '[]', 'x', '{"version":0}'):
            self.load_world('off, old list')
            folder.chmod(0o400)
            with self.installer().opened(folder) as fd:
                Path(f'/proc/self/fd/{fd}/pairings/controllers.json').write_text(text)
            before = self.lists(folder)
            with self.subTest(text), guard:
                tool = self.installer()
                with self.assertRaisesRegex(Failed, 'No new list was begun: .* not from an earlier version'):
                    tool.begin_anew()
                self.assertIn('The player runs as before.', tool.output[-1])
            self.assertEqual((self.lists(folder), self.record()['pending']), (before, None))
            folder.chmod(0o700)
        self.load_world('off, old list')
        folder.chmod(0o400)
        tool = self.installer()
        with guard:
            tool.begin_anew()
        self.assertEqual(self.lists(folder)[1], self.OLD_ONE)
        self.assertNotIn('pairings', self.lists(folder)[0])
        self.assertIn('Network control is off. To turn it on', tool.output[-1])
        self.assertIsNone(self.record()['active']['lan'])

    def test_begin_anew_checks_the_stopped_list_even_with_network_control(self):
        folder = self.with_old_list()
        self.upgrade_to('three')

        def update_list():
            with self.installer().opened(folder) as fd:
                Path(f'/proc/self/fd/{fd}/pairings/controllers.json').write_text('{"version":4}')

        with self.assertRaisesRegex(Failed, 'not from an earlier version'):
            self.at('begin-anew started', update_list).begin_anew()
        self.assertEqual(self.lists(folder), (['identity', 'pairings'], ['{"version":4}']))
        self.assertIsNone(self.record()['pending'])

    def test_begin_anew_recovers_even_if_it_cannot_record_the_restart(self):
        folder = self.with_old_list(state='failed', reason='lan_port_in_use')
        self.upgrade_to('three')
        tool = self.installer()
        save = tool.save
        writes = 0

        def record(**changes):
            nonlocal writes
            if changes.get('pending'):
                writes += 1
                if writes == 2:
                    raise OSError(errno.EIO, 'Input/output error')
            save(**changes)

        tool.save = record
        with self.assertRaisesRegex(Failed, 'No new list was begun'):
            tool.begin_anew()
        self.assertIn('Could not record the need to restart', '\n'.join(tool.output))
        self.assertEqual(self.lists(folder), (['identity', 'pairings'], self.OLD_ONE))
        self.assertTrue((self.state / 'active').exists() and (self.state / 'socket-active').exists())
        self.assertIsNone(self.record()['pending'])

    def test_begin_anew_that_fails_puts_everything_back(self):
        folder = self.with_old_list(state='failed', reason='lan_port_in_use')
        self.upgrade_to('three')
        folder.chmod(0o700)
        self.save_world('to begin')

        def stop():
            raise KeyboardInterrupt
        for name, at, action, error in (
                ('network control does not run', None, None, Failed),
                ('stopped by its owner before', 'begin-anew started', stop, KeyboardInterrupt),
                ('stopped by its owner after', 'list put aside', stop, KeyboardInterrupt),
                ('while it waits for network control', None, 'lan_failure', KeyboardInterrupt),
                ('right after the renaming', None, 'rename', KeyboardInterrupt),
                ('the disk fails after the renaming', None, 'fsync', Failed),
                ('the player does not start', 'list put aside',
                 lambda: setattr(tool, 'healthy', unittest.mock.Mock(side_effect=['it hangs', ''])), Failed)):
            with self.subTest(name):
                self.load_world('to begin')
                folder.chmod(0o400)
                tool = self.at(at, action)
                patch = contextlib.nullcontext()
                if action == 'lan_failure':
                    tool.lan_failure = unittest.mock.Mock(side_effect=KeyboardInterrupt)
                elif action == 'rename':
                    patch = self.once('rename', lambda *names, **_: names[0] == 'pairings', KeyboardInterrupt)
                elif action == 'fsync':
                    patch = self.once('fsync', lambda fd: any(
                        name.startswith('pairings-old') for name in os.listdir(fd)) if os.path.isdir(
                            f'/proc/self/fd/{fd}') else False, OSError(errno.EIO, 'Input/output error'))
                with patch, self.assertRaises(error):
                    tool.begin_anew()
                self.assertEqual(self.lists(folder), (['identity', 'pairings'], self.OLD_ONE))
                self.assertIn('was undone. The old list is where it was. The player runs as before.', tool.output[-1])
                self.assertIsNone(self.record()['pending'])
                self.assertTrue((self.state / 'active').exists() and (self.state / 'socket-active').exists())
        # It cannot be undone: something foreign is in the new list. Then it says where the old one is.
        self.load_world('to begin')
        folder.chmod(0o400)

        def foreign():
            with self.installer().opened(folder) as fd:
                os.mkdir('pairings', dir_fd=fd)
                os.mkdir('pairings/mine', dir_fd=fd)
        tool = self.at('list put aside', foreign)
        with self.assertRaises(Failed):
            tool.begin_anew()
        aside = f'pairings-old-{time.strftime("%Y%m%d", time.gmtime())}-1'
        self.assertEqual(self.lists(folder), (['identity', 'pairings', aside], self.OLD_ONE))
        self.assertIn('could not be undone: The new list holds something that is not from the player.', tool.output[-1])
        self.assertIn(f'still at {folder}/{aside}. Its name was "pairings". The player runs.', tool.output[-1])
        self.assertTrue((self.state / 'active').exists())  # The music goes on.
        self.assertIsNone(self.record()['pending'])
        # The new player has made a list of its own meanwhile, and nobody is in it.
        self.load_world('to begin')
        folder.chmod(0o400)

        def made():
            with self.installer().opened(folder) as fd:
                os.mkdir('pairings', dir_fd=fd)
        with self.assertRaisesRegex(Failed, 'No new list was begun: network control does not run .lan_port_in_use'):
            self.at('list put aside', made).begin_anew()
        self.assertEqual(self.lists(folder), (['identity', 'pairings'], self.OLD_ONE))

    def test_begin_anew_that_was_killed_goes_on(self):
        folder = self.with_old_list()
        self.upgrade_to('three')
        folder.chmod(0o700)
        self.save_world('to be killed')
        for at in ('begin-anew started', 'list put aside', 'systemctl restart', 'check health'):
            with self.subTest(at):
                self.load_world('to be killed')
                folder.chmod(0o400)
                child = os.fork()
                if not child:  # Nothing of this run is tidied up, as after kill -9 or a power cut.
                    try:
                        self.at(at, lambda: os._exit(9)).begin_anew()
                    finally:
                        os._exit(1)
                self.assertEqual(os.waitstatus_to_exitcode(os.waitpid(child, 0)[1]), 9)
                self.assertEqual(self.lists(folder)[1], self.OLD_ONE)
                tool = self.installer()
                self.assertFalse(tool.status())
                self.assertIn('was interrupted', '\n'.join(tool.output))
                tool = self.installer()
                tool.begin_anew()
                self.assertIn('To pair', tool.output[-1])
                names, found = self.lists(folder)
                self.assertEqual((len(names), 'pairings' in names, found), (2, False, self.OLD_ONE))
                self.assertIsNone(self.record()['pending'])
                self.assertTrue(self.installer().status())

    def test_begin_anew_that_was_killed_while_it_put_things_back_goes_on(self):
        folder = self.with_old_list(state='failed', reason='lan_port_in_use')
        self.upgrade_to('three')
        child = os.fork()
        if not child:
            try:
                self.at('list goes back', lambda: os._exit(9)).begin_anew()
            finally:
                os._exit(1)
        self.assertEqual(os.waitstatus_to_exitcode(os.waitpid(child, 0)[1]), 9)
        self.assertFalse((self.state / 'active').exists())  # The player is stopped, and the record says so.
        tool = self.installer()
        self.assertFalse(tool.status())
        self.assertIn('was interrupted', '\n'.join(tool.output))
        tool = self.installer()
        tool.begin_anew()
        self.assertTrue((self.state / 'active').exists())
        self.assertIsNone(self.record()['pending'])
        self.assertEqual(self.lists(folder)[1], self.OLD_ONE)
        self.assertRegex(tool.output[-1], f'put aside already, as {re.escape(str(folder))}/pairings-old-[0-9]+-1[.] '
                         'Run status to see whether network control runs')

    def test_the_state_folder_is_never_opened_while_somebody_uses_it(self):
        folder = self.with_old_list()
        fd = os.open(folder, os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_SH)
            with self.assertRaisesRegex(Failed, 'is in use'), self.installer().opened(folder):
                self.fail('opened')
            self.assertEqual(stat.S_IMODE(folder.stat().st_mode), 0o400)
        finally:
            os.close(fd)

    def test_an_update_that_fails_goes_back_to_the_old_list_as_it_was(self):
        folder = self.with_old_list()
        self.use('unhealthy')
        with self.assertRaises(Failed):
            self.installer().upgrade()
        self.assertEqual(self.record()['active']['commit'], self.commits['two'])
        self.assertEqual(self.lists(folder), (['identity', 'pairings'], self.OLD_ONE))

    def test_only_a_version_that_knows_the_options_gets_them(self):
        folder = self.checkout / 'engine/src/local_player'
        folder.mkdir(parents=True)
        for text, known in (('', False), ('"--lan-listener"', False), ('"--lan-listener" "none"', True)):
            (folder / 'mod.rs').write_text(text)
            self.commit_all()
            self.install()
            self.assertEqual(self.installer().knows_lan(self.record()['active']['commit']), known)
        source = (Path(private_install.__file__).parents[2] / 'engine/src/local_player/mod.rs').read_text()
        self.assertTrue('"--lan-listener"' in source and '"none"' in source)

    def test_lan_on_again_makes_a_lost_state_folder(self):
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')
        self.turn_on()
        folder = Path(self.record()['active']['lan']['state'])
        self.assertIn('Nothing to do', self.turn_on().output[-1])
        folder.rmdir()
        self.assertNotIn('Nothing to do', self.turn_on().output[-1])
        self.assertEqual(stat.S_IMODE(folder.stat().st_mode), 0o700)

    def test_a_unit_without_the_read_only_lines_is_renewed(self):
        """As an earlier version of this tool would have written it for network control."""
        self.with_lan()
        self.healthy_output()
        text = self.unit.read_text()
        for line in private_install.LAN_HOMES:
            self.assertIn(line + '\n', text)
            text = text.replace(line + '\n', '')
        self.unit.write_text(text)
        said = self.status_output()
        self.assertIn('without some protection that this version of the tool adds '
                      f'({", ".join(private_install.LAN_HOMES)}). Run upgrade to add it.', said)
        self.assertIn('will be restarted, so the music stops', self.install().output[0])
        self.assertIn(private_install.LAN_HOMES[0], self.unit.read_text())
        self.healthy_output()

    def test_a_home_folder_or_install_folder_that_is_writable_is_named(self):
        for code, text in ((96, 'an empty folder that takes the place of the home folders'),
                           (97, 'the install folder,')):
            said = self.installer().explain(code)
            self.assertIn(text, said)
            self.assertIn('The protections were not weakened', said)
            self.assertNotIn(str(self.home), said)  # These texts reach public logs.

    def test_a_restart_is_announced(self):
        self.assertNotIn('will be restarted', '\n'.join(self.install().output))
        self.assertNotIn('will be restarted', '\n'.join(self.install().output))  # Nothing to do.
        self.unit.write_text(self.unit.read_text().replace('LimitCORE=0\n', ''))
        self.assertIn('will be restarted, so the music stops', self.install().output[0])

    def test_a_test_run_without_a_commit_has_no_program_to_try(self):
        _, lan = self.with_lan()
        entry = {name: value for name, value in self.record()['active'].items() if name != 'commit'}
        (self.state / 'rehearsal').unlink()
        self.installer().rehearse(entry)
        self.assertNotIn(private_install.LIMITS, (self.state / 'rehearsal').read_text())

    def test_the_words_for_the_launcher_are_those_of_the_player(self):
        """The stand-in and LIMITS copy them. This says only that the copy is right, not that the player works."""
        source = (Path(private_install.__file__).parents[2] / 'engine/src/guard/confine.rs').read_text()

        def value(name):
            found, = re.findall(rf'^(?:pub\((?:super|crate)\) )?const {name}: [^=]+= "?([^";]+)"?;$', source, re.M)
            return found
        self.assertEqual([value(name) for name in (
            'MODE', 'DECODER', 'OUTPUT', 'NO_LIFELINE', 'NOT_POSSIBLE', 'NOT_CONFINED', 'NOT_STARTED')],
                         ['confined-helper', 'decoder', 'output', 'no-lifeline', '124', '125', '126'])
        function = source[source.index('fn arguments(kind'):]
        order = re.search(r'^    \[(.*?)\]\n\}', function, re.M | re.S)[1]
        self.assertEqual(re.sub(r'\.into\(\)|\s', '', order), '"player",MODE,kind,player,lifelines')
        for text in ('"player", "confined-helper", limited, str(os.getpid()), "no-lifeline"', '== 124: sys.exit(93)',
                     'kinds = "decoder", "output"'):
            self.assertIn(text, private_install.LIMITS)
        self.assertIn('getppid() != player', source)
        calls = set()
        for name in ('PLAIN', 'OLDER'):
            listed, = re.findall(rf'^const {name}: &\[libc::c_long\] = &\[\n(.*?)^\];', source, re.M | re.S)
            calls |= set(re.findall(r'libc::SYS_(\w+)', listed))
        copied, = re.findall(r"CALLS = '''(.*?)'''", LAUNCHER, re.S)
        self.assertEqual(calls | {'close'}, set(copied.split()))  # The player allows that one by a rule.

    def commit_all(self):
        self.git('add', '-A', '.')
        self.git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', '-c', 'commit.gpgsign=false',
                 'commit', '--quiet', '--allow-empty', '-m', 'change')

    def test_only_one_place_decides_about_network_control(self):
        source = Path(private_install.__file__).read_text()
        readers = {}
        for function in (node for node in ast.walk(ast.parse(source)) if isinstance(node, ast.FunctionDef)):
            text = ast.get_source_segment(source, function)
            for word in ("['lan']", ".get('lan')", 'LAN_OFFERED', 'recorded_lan(', "network=True"):
                if word in text:
                    readers.setdefault(word, set()).add(function.name)
        self.assertEqual(readers["['lan']"], {'recorded_lan', 'valid_entry', 'newer'})
        # But for the first: the player's.
        self.assertEqual(readers[".get('lan')"], {'newer', 'lan_report', 'say_key', 'lan_failure',
                                                      'may_be_old'})
        self.assertEqual(readers['LAN_OFFERED'], {'lan_verdict', 'lan_on', 'status'})
        self.assertIn('lan, why = self.lan_verdict(entry)', ast.get_source_segment(source, next(
            node for node in ast.walk(ast.parse(source)) if getattr(node, 'name', '') == 'apply')))
        # Only apply() writes the socket, and nothing starts it by name.
        self.assertEqual(source.count('self.write(self.socket'), 1)
        self.assertNotRegex(source, r"systemctl\('(re)?start', SOCKET|manage\('(re)?start', SOCKET")

    def test_turning_off_does_not_start_a_damaged_version(self):
        self.with_lan()
        engine = self.root / 'current/cassist-engine'
        engine.chmod(0o700)
        engine.write_text(engine.read_text() + '# changed\n')
        with self.assertRaisesRegex(Failed, 'its port is closed, but .* missing or damaged.*will not start it'):
            self.installer().lan('off')
        self.assertFalse((self.state / 'active').exists() or (self.state / 'port-held').exists())
        self.assertFalse(self.socket.exists())

    def test_a_wish_to_delete_pairings_survives_an_interruption(self):
        folder, _ = self.with_lan()
        probe = self.installer()
        probe.uninstall(delete_pairings=True)
        first = probe.steps.index('replace state.json') + 1
        for name, command in (('install', self.install), ('uninstall', lambda tool: tool.uninstall())):
            for step in range(first, len(probe.steps)):
                self.load_world('with lan')
                pid = self.forked(lambda: self.installer(step, lambda: os._exit(9)).uninstall(delete_pairings=True))
                self.assertEqual(self.finish(pid), 9)
                recorded = (self.root / 'state.json').exists()
                with self.subTest(name, step=probe.steps[step]):
                    command(self.installer())
                    if recorded:
                        self.assertFalse(folder.exists())
        self.load_world('with lan')
        pid = self.forked(lambda: self.installer(first, lambda: os._exit(9)).uninstall())
        self.finish(pid)
        self.assertIn(f'Kept {folder}', '\n'.join(self.install().output))  # Not asked for: kept, and said.

    def test_a_link_in_the_folder_is_named(self):
        folder, _ = self.with_lan()
        shutil.rmtree(folder / 'identity')
        (folder / 'pairings').mkdir()
        (folder / 'identity').symlink_to(self.music)
        with self.assertRaisesRegex(Failed, f'{re.escape(str(folder))}/identity is a link.*Nothing was deleted'):
            self.installer().uninstall(delete_pairings=True)
        self.assertTrue((folder / 'pairings').exists())
        self.assert_music()

    def test_addresses_in_an_unusual_form(self):
        for address in ('::ffff:127.0.0.1', '::ffff:192.168.1.20', '::ffff:c0a8:114'):
            self.assertIsNone(private_install.lan_address(address, 8443))
        self.install()
        self.allow_lan()
        self.answer_lan(state='running')
        self.refuse('Write the address in its usual form: fd12::5', lambda: self.turn_on('FD12:0::5'))
        tool = self.installer()
        unittest.mock.patch.stopall()
        with unittest.mock.patch('socket.socket') as made:
            made.return_value.__enter__.return_value.connect.side_effect = PermissionError(errno.EACCES, 'x')
            self.assertIn('address for all devices', Installer.address_problems(tool, {
                'address': '192.168.1.255', 'port': 8443}, None)[0])

    def test_the_program_that_still_answers_is_named(self):
        tool = self.installer()
        tool.processes = Path('/proc')
        for family, address in ((socket.AF_INET, '127.0.0.1'), (socket.AF_INET6, '::1')):
            for bound in (address, '0.0.0.0' if family == socket.AF_INET else '::'):
                try:
                    server = socket.create_server((bound, 0), family=family)
                except OSError:
                    self.skipTest('no IPv6 here')
                with server, self.subTest(bound):
                    lan = {'address': address, 'port': server.getsockname()[1]}
                    self.assertEqual(tool.port_users(lan), [Path('/proc/self/comm').read_text().strip()])
                    self.assertIn(': python', tool.port_doubt(lan))
                self.assertEqual(tool.port_users(lan), [])

    def test_uninstall_deletes_pairings_only_when_told(self):
        folder, _ = self.with_lan()
        folder.chmod(0o400)  # Closed by the player.
        self.assertIn('uninstall --delete-pairings', self.uninstall_output())
        self.assertTrue(folder.exists())
        tool = self.installer()  # Later, when nothing else is left.
        tool.uninstall(delete_pairings=True)
        self.assertIn('Deleted the key and the paired devices', '\n'.join(tool.output))
        self.assertFalse(folder.exists())
        self.load_world('with lan')
        (folder / 'notes').write_text('mine')
        tool = self.installer()
        tool.uninstall(delete_pairings=True)
        self.assertIn(f'Left {folder}', '\n'.join(tool.output))
        self.assertEqual([path.name for path in folder.iterdir()], ['notes'])
        self.assertFalse(self.root.exists())

    def test_only_the_files_of_the_player_are_deleted_with_the_pairings(self):
        folder, _ = self.with_lan()
        for name, files in private_install.LAN_FILES.items():
            (folder / name).mkdir(exist_ok=True)
            for file in files:
                (folder / name / file).write_text('ours')
        mine = folder / 'identity/holiday'
        mine.mkdir()
        (mine / 'key.der').write_text('mine')
        (folder / 'identity/new.tmp').unlink()
        (folder / 'identity/new.tmp').symlink_to(mine / 'key.der')  # The player never makes a link.
        tool = self.installer()
        tool.uninstall(delete_pairings=True)
        self.assertEqual(sorted(str(path.relative_to(folder)) for path in folder.rglob('*')),
                         ['identity', 'identity/holiday', 'identity/holiday/key.der', 'identity/new.tmp'])
        said = '\n'.join(tool.output)
        self.assertIn(f'    {folder}/identity/holiday/key.der\n    {folder}/identity/new.tmp\n', said + '\n')
        self.assertIn('may still be there', said)  # A file of the player's name is left.
        self.assertNotIn('Deleted the key', said)
        self.assertNotIn('Kept', said)

    def test_what_is_said_after_deleting_the_pairings_is_true(self):
        folder, _ = self.with_lan()

        def words():
            tool = self.installer()
            tool.uninstall(delete_pairings=True)
            said = '\n'.join(tool.output)
            self.assertNotIn('Kept', said)
            self.load_world('with lan')
            return said, 'Deleted the key' in said, 'may still be there' in said
        self.assertEqual(words()[1:], (True, False))
        for number in range(25):
            (folder / f'identity/photo{number:02}').write_text('mine')
        said, *truth = words()
        self.assertEqual(truth, [True, False])
        self.assertIn(f'    {folder}/identity/photo00', said)
        self.assertIn('    and 5 more', said)
        self.assertNotIn('photo20', said)
        # It stops counting in the middle of a huge folder, and gives no number then.
        with unittest.mock.patch.object(private_install.Installer, 'list_limit', 30):
            for number in range(40):
                (folder / f'identity/photo{number:02}').write_text('mine')
            self.assertEqual((len(self.installer().lowest(folder)[0]), self.installer().lowest(folder)[1]), (30, False))
            said, *truth = words()
            self.assertEqual(truth, [False, True])  # It has not looked at all of it.
            self.assertIn('    and many more', said)
            # A link for the key among so many.
            for number in range(40):
                (folder / f'identity/photo{number:02}').write_text('mine')
            (folder / 'identity/key.der').rename(folder / 'identity/zzz')
            (folder / 'identity/key.der').symlink_to('zzz')
            self.assertEqual(words()[1:], (False, True))
        # An owner's own copy, under a name of his.
        shutil.copytree(folder / 'identity', folder / 'identity-mine')
        self.assertEqual(words()[1:], (False, True))
        (folder / 'identity/key.der').rename(folder / 'identity/old')
        (folder / 'identity/key.der').symlink_to('old')
        said, *truth = words()
        self.assertEqual(truth, [False, True])
        self.assertIn(f'    {folder}/identity/key.der\n    {folder}/identity/old', said)
        # A list for information never stops the uninstall.
        shut = folder / 'identity/shut'
        shut.mkdir(mode=0)
        try:
            tool = self.installer()
            tool.uninstall(delete_pairings=True)
        finally:
            shut.chmod(0o700)
        self.assertIn(f'    {shut}', '\n'.join(tool.output))
        self.assertIn('The player was removed.', tool.output[-1])
        # Nor one that can be listed but not entered, nor folders in each other without end.
        self.load_world('with lan')
        (shut / 'inner').mkdir(parents=True)
        shut.chmod(0o400)
        name = 'deep' * 60
        deep = os.open(folder / 'identity', os.O_RDONLY)
        for _ in range(20):  # Too long for one path. Not deeper: deleting it needs an open file for each level.
            os.mkdir(name, dir_fd=deep)
            deep, above = os.open(name, os.O_RDONLY, dir_fd=deep), deep
            os.close(above)
        os.close(deep)
        with self.assertRaisesRegex(OSError, 'File name too long'):
            os.stat(folder / 'identity' / '/'.join([name] * 20))
        try:
            tool = self.installer()
            tool.uninstall(delete_pairings=True)
        finally:
            shut.chmod(0o700)
        self.assertIn(f'    {shut}/inner', '\n'.join(tool.output))
        self.assertIn('The player was removed.', tool.output[-1])

    def test_every_file_of_the_player_is_known(self):
        engine = Path(private_install.__file__).resolve().parents[2] / 'engine/src'
        for folder, sources in (('identity', ('guard/identity.rs', 'acme/store.rs', 'sendspin/store.rs')),
                                ('pairings', ('guard/identity/restore.rs',))):
            found = {name for path in sources for name in
                     re.findall(r'(?m)^const \w+: &str = "([a-z][a-z.-]*)";', (engine / path).read_text())}
            self.assertEqual(found, set(private_install.LAN_FILES[folder]), folder)

    def test_nothing_is_deleted_where_something_is_mounted(self):
        """With the kernel's own mounts, also a folder of the same disk that is mounted at another place."""
        script = '''import os, subprocess, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import private_install as tool
world = Path(sys.argv[2])
one = tool.Installer.__new__(tool.Installer)
one.root, one.env, one.uid = world / 'root', {'XDG_RUNTIME_DIR': str(world / 'run')}, os.getuid()
one.step, one.say, one.hand_started = lambda *_: None, print, lambda: False
one.build_dir = one.root / 'build'
state, mine = world / 'state', world / 'mine'
def fresh():
    subprocess.run(['rm', '-rf', state, one.root], check=True)
    for name, files in tool.LAN_FILES.items():
        (state / name / 'deep').mkdir(parents=True)
        for file in files: (state / name / file).write_text('ours')
    state.chmod(0o700)
    (one.build_dir / 'target').mkdir(parents=True)
    (one.build_dir / tool.SCRATCH).touch()
mine.mkdir()
for name in ('photo', 'key.der', tool.SCRATCH): (mine / name).write_text('mine')
def state_folder(): one.delete_state_folder(state)
for place, delete in ((state, state_folder), (state / 'identity', state_folder), (state / 'pairings', state_folder),
                      (state / 'identity/deep', state_folder), (one.build_dir, one.clear_build),
                      (one.build_dir / 'target', one.clear_build)):
    fresh()
    subprocess.run(['mount', '--bind', mine, place], check=True)
    try:
        delete()
        sys.exit(f'{place}: not refused')
    except tool.Refused as error:
        assert f'Something is mounted at {place}' in str(error), error
    finally:
        subprocess.run(['umount', place], check=True)
    assert all((mine / name).read_text() == 'mine' for name in ('photo', 'key.der')), place
fresh()
for name in tool.LAN_FILES: (state / name / 'deep').rmdir()
state_folder()
one.clear_build()
assert not state.exists() and not one.build_dir.exists()
print('all as expected')'''
        enter = ['unshare', '--user', '--map-root-user', '--mount']
        if subprocess.run([*enter, 'true'], capture_output=True).returncode:
            self.skipTest('no mount namespace here')
        with tempfile.TemporaryDirectory() as world:
            tool = Path(private_install.__file__).parent
            done = subprocess.run([*enter, sys.executable, '-B', '-c', script, tool, world], capture_output=True,
                                  text=True)
        self.assertEqual((done.returncode, done.stdout.splitlines()[-1:]), (0, ['all as expected']), done.stderr)

    def test_pairings_are_not_deleted_while_they_are_in_use(self):
        folder, _ = self.with_lan()
        fd = os.open(folder, os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(Failed, 'is in use'):
                self.installer().uninstall(delete_pairings=True)
        finally:
            os.close(fd)
        self.assertEqual((folder / 'identity/key.der').read_text(), 'key')
        self.installer().uninstall(delete_pairings=True)  # The record still named the folder.
        self.assertFalse(folder.exists() or self.root.exists())

    def test_pairings_are_only_deleted_from_the_folder_that_was_checked(self):
        folder, _ = self.with_lan()
        tool = self.installer()
        tool.hand_started = lambda: True
        with self.assertRaisesRegex(Failed, 'did not start is running'):
            tool.delete_state_folder(folder)
        moved = folder.with_name('moved')

        def swap():
            folder.rename(moved)
            folder.symlink_to(moved)
            return False
        tool.hand_started = swap
        with self.assertRaises(OSError):
            tool.delete_state_folder(folder)
        self.assertEqual((moved / 'identity/key.der').read_text(), 'key')

    def test_a_port_that_does_not_close_is_never_called_closed(self):
        self.with_lan()
        before = self.record()
        (self.state / 'stuck-socket').touch()
        with self.assertRaisesRegex(Failed, 'port for network control may still be open'):
            self.installer().lan('off')
        wanted = {**before, 'lan_off': {'address': '192.168.1.20', 'port': 8443, 'proven': False}}
        self.assertEqual(self.record(), wanted)  # The wish is recorded, so that the next command goes on with it.
        (self.state / 'stuck-socket').unlink()
        (self.state / 'stuck').touch()  # The socket stops, but the player that still answers does not.
        with self.assertRaisesRegex(Failed, 'port for network control may still be open'):
            self.installer().lan('off')
        self.assertEqual(self.record(), wanted)
        (self.state / 'stuck').unlink()
        self.installer().lan('off')
        self.assertFalse((self.state / 'port-held').exists())

    def test_turning_on_checks_the_settings_and_stops_at_a_failure(self):
        self.install()
        self.allow_lan()
        self.answer_lan(state='failed', reason='lan_port_in_use')
        tool = self.installer()
        tool.sleep = lambda _: self.fail('It waits for an answer that it already has.')
        self.assertIn('lan_port_in_use', tool.lan_failure(self.record()['active']))
        (self.stubs / 'aplay').unlink()
        self.refuse('aplay', self.turn_on)

    def test_interrupted_changes_of_network_control(self):
        folder, _ = self.with_lan()

        def port():
            return self.socket.exists(), any((self.state / name).exists() for name in ('socket-active', 'port-held'))

        def off():
            self.assertEqual((self.record()['active']['lan'], port()), (None, (False, False)))
            self.assertNotEqual(self.record()['unit_digest'], private_install.RESTART_DUE)
            self.assertEqual((self.state / 'loaded').read_text(), self.unit.read_text())
            self.assertTrue((self.state / 'active').exists() and folder.exists())
        self.each_step('with lan', lambda tool: tool.lan('off'), off, lambda: None)

        def deleted():
            self.assertFalse(folder.exists() or self.root.exists() or any(port()))
        self.each_step('with lan', lambda tool: tool.uninstall(delete_pairings=True), deleted, lambda: None)

    def test_a_socket_that_fails_does_not_stop_the_music(self):
        self.with_lan()
        (self.state / 'fail-socket').touch()
        (self.state / 'socket-active').unlink()
        (self.state / 'port-held').unlink()
        self.assertIn('did not say that network control runs', self.status_output())
        self.assertNotIn('Nothing to do', '\n'.join(self.install().output))  # It tries to open the port again.
        self.assertTrue((self.state / 'active').exists())

    def test_uninstall_stops_the_socket_first_and_keeps_the_key(self):
        folder, _ = self.with_lan()
        (self.state / 'calls').unlink()
        output = self.uninstall_output()
        stops = [line.split()[2] for line in (self.state / 'calls').read_text().splitlines() if ' stop ' in line]
        self.assertEqual(stops[:2], [private_install.SOCKET, UNIT])
        self.assertIn(f'Kept {folder}: it holds the key and the paired devices', output)
        self.assertEqual((folder / 'identity/key.der').read_text(), 'key')
        self.assertFalse(self.socket.exists() or self.unit.exists() or self.root.exists())
        self.load_world('with lan')
        (self.state / 'stuck-socket').touch()
        with self.assertRaisesRegex(Failed, 'port for network control may still be open'):
            self.installer().uninstall()
        self.assertTrue(self.unit.exists() and self.socket.exists())
        (self.state / 'stuck-socket').unlink()
        self.installer().uninstall()
        self.assertFalse(self.socket.exists())

    def test_interrupted_changes_with_a_socket(self):
        folder, _ = self.with_lan()

        def kept():
            self.assertEqual((folder / 'identity/key.der').read_text(), 'key')

        def gone():
            kept()
            self.assertFalse(self.root.exists() or self.unit.exists() or self.socket.exists())
            self.assertFalse((self.state / 'active').exists() or (self.state / 'socket-active').exists())
        self.each_step('with lan', lambda tool: tool.uninstall(), gone, kept)

        def back(tool):
            if self.record()['active']['commit'] == self.commits['two']:
                tool.rollback()

        def went_back():
            kept()
            self.assert_running('one', 'two')
            self.assertFalse(self.socket.exists() or (self.state / 'socket-active').exists())
        self.each_step('with lan', back, went_back, kept)

    def test_a_foreign_socket_is_never_touched(self):
        self.with_lan()
        foreign = '[Socket]\nListenStream=1234\n'
        self.socket.write_text(foreign)
        for call in (self.install, lambda: self.installer().rollback(), lambda: self.installer().uninstall()):
            self.refuse('cassist-player.socket already exists and was not created', call)
        self.assertEqual(self.socket.read_text(), foreign)
        self.load_world('with lan')
        (self.state / 'socket-fragment').write_text(f'/etc/systemd/user/{private_install.SOCKET}')
        self.refuse('already has cassist-player.socket from /etc', self.install)
        self.refuse('already has cassist-player.socket from /etc', lambda: self.installer().uninstall())
        # Another install folder's socket, or a running one without a file and without our service.
        self.load_world('with lan')
        self.socket.write_text(private_install.socket_text(self.world / 'other', self.record()['active']['lan']))
        self.refuse('cassist-player.socket belongs to the install in', lambda: self.installer().uninstall())
        self.load_world('fresh')
        (self.state / 'socket-active').touch()
        self.refuse('has a cassist-player.socket that this tool cannot identify', self.install)

    def test_a_socket_left_alone_is_reported_and_removed(self):
        self.with_lan()
        shutil.rmtree(self.root)
        for path in (self.unit, self.link):
            path.unlink()
        for name in ('loaded', 'active', 'socket-loaded', 'socket-active'):
            (self.state / name).unlink()
        self.assertIn('a service is still there', self.status_output())
        self.installer().uninstall()
        self.assertFalse(self.socket.exists())

    def test_an_install_from_before_network_control_has_it_off(self):
        self.install()
        self.upgrade_to('two')
        record = self.record()
        for name in ('active', 'previous'):
            del record[name]['lan']
        for schema in (1, 2, 3):
            (self.root / 'state.json').write_text(json.dumps({**record, 'schema': schema}))
            self.assertIsNone(self.installer().load()['active']['lan'])
        self.installer().rollback()
        self.assertEqual((self.record()['schema'], self.record()['active']['lan']), (6, None))
        (self.root / 'state.json').write_text(json.dumps({**record, 'schema': 4}))
        self.refuse('is damaged', lambda: self.installer().status())  # Schema 4 always has it.

    def test_addresses_are_judged_as_the_player_does(self):
        source = (Path(private_install.__file__).parents[2] / 'engine/src/local_player/mod.rs').read_text()
        rule = source[source.index('fn private_address'):]
        rule = rule[:rule.index('\n}\n')]
        for part in ('ip.is_private() || ip.is_loopback() || ip.is_link_local()',
                     'ip.is_unique_local() || ip.is_loopback()', 'scope_id() != 0', 'port() < 1024'):
            self.assertIn(part, rule, 'the rule changed: see lan_address()')

    def test_a_record_from_a_newer_version_is_named(self):
        self.install()
        self.upgrade_to('two')
        self.save_world('two versions')
        active = self.record()['active']
        for change in ({'future': None}, {'schema': 7},  {'active': {**active, 'future': 'x'}},
                       {'pending': {**active, 'future': 'x'}}):
            self.load_world('two versions')
            self.edit_record(**change)
            for name, call in self.commands().items():
                if name != 'uninstall':
                    with self.subTest(change=list(change), name=name):
                        problem, = self.refuse('was written by a newer version of this tool', call)
                        self.assertIn('Use the tool from the checkout or release that made it, or a newer one.',
                                      problem)
                        self.assertNotIn('damaged', problem)
            text = self.uninstall_output()
            self.assertIn('may leave things that only the newer one knows about', text)
            self.assertNotIn('damaged', text)
            self.assert_removed()
        self.load_world('two versions')
        for schema in (0, True, '2', None):  # Not a newer version, just wrong.
            self.edit_record(schema=schema)
            if schema is not True:  # Equal to 1.
                self.refuse('is damaged', lambda: self.installer().status())

    NEWER = {'future': {'ratio': 'R', 'name': 'é'}}

    def newer_record(self, **changes):
        """An install whose record a newer version wrote, in its own layout. Returns the bytes."""
        self.edit_record(**self.NEWER, **changes)
        path = self.root / 'state.json'
        text = json.dumps(json.loads(path.read_text()), ensure_ascii=False, indent=3).replace('"R"', '1.10')
        path.write_text(f' {text}\n\n', encoding='utf-8')
        return path.read_bytes()

    def newer_tool(self):
        """The version that knows the extra field."""
        return unittest.mock.patch.dict(private_install.EMPTY, {'future': None})

    def test_an_unfinished_uninstall_keeps_a_newer_record(self):
        def offline():
            (self.state / 'manager').write_text('offline\n')
        self.install()
        self.upgrade_to('two')
        before = self.newer_record()
        self.save_world('newer record')
        path = self.root / 'state.json'
        for hinder in (offline, (self.state / 'stuck').touch):
            self.load_world('newer record')
            hinder()
            for _ in range(2):  # A repeat warns again and changes nothing more.
                tool = self.installer()
                with self.assertRaises(Failed):
                    tool.uninstall()
                self.assertIn('may leave things that only the newer one knows about', '\n'.join(tool.output))
                self.assertEqual(path.read_bytes(), before.replace(b'"pending": null', b'"pending": "uninstall"'))
            self.refuse('was written by a newer version', self.install)
            (self.state / 'manager').write_text('running\n')
            (self.state / 'stuck').unlink(missing_ok=True)
            with self.newer_tool():
                self.assertIn('An uninstall was interrupted. Run uninstall to finish it.', self.status_output())
                self.installer().uninstall()
            self.assert_removed()

    def test_a_newer_record_says_where_its_files_are(self):
        self.install()
        elsewhere = self.world / 'elsewhere'
        command = elsewhere / 'bin/cassist-engine'
        moved = elsewhere / 'systemd/user'
        command.parent.mkdir(parents=True)
        os.rename(self.command, command)
        os.rename(self.home / '.config/systemd', elsewhere / 'systemd')
        (moved / 'default.target.wants' / UNIT).unlink()
        (moved / 'default.target.wants' / UNIT).symlink_to(moved / UNIT)
        (self.state / 'fragment').write_text(str(moved / UNIT))
        self.save_world('moved newer')
        for pending in (None, 'uninstall'):
            for loaded in (True, False):
                self.load_world('moved newer')
                self.newer_record(unit=str(moved / UNIT), command=str(command), pending=pending)
                if not loaded:  # systemd does not know it any more, so only the record says where it is.
                    for name in ('fragment', 'loaded', 'active'):
                        (self.state / name).unlink()
                with self.subTest(pending=pending, loaded=loaded):
                    self.installer().uninstall()
                    self.assertEqual([path for path in elsewhere.rglob('*') if 'cassist' in path.name], [])
                    self.assertFalse(self.root.exists() or (self.state / 'active').exists())
        # What is there now is not ours, or the paths cannot be used: nothing there is touched.
        self.load_world('moved newer')
        self.newer_record(unit=str(moved / UNIT), command=str(command))
        (moved / UNIT).write_text('[Service]\nExecStart=/bin/true\n')
        self.refuse('not created by this tool', lambda: self.installer().uninstall())
        self.assertTrue(command.is_symlink() and (moved / UNIT).exists())
        self.load_world('moved newer')
        self.newer_record(unit='relative', command='/a\0b')
        for name in ('fragment', 'loaded', 'active'):
            (self.state / name).unlink()
        self.refuse('No service file proves', lambda: self.installer().uninstall())

    def test_interrupted_uninstall_of_a_newer_record(self):
        self.install()
        self.newer_record()
        self.save_world('interrupt newer')

        def kept():
            if (self.root / 'state.json').exists():
                self.assertEqual(self.record()['future'], {'ratio': 1.1, 'name': 'é'})

        def uninstall(tool):
            kept()
            tool.uninstall()
        self.each_step('interrupt newer', uninstall, self.assert_removed, kept)

    def test_a_newer_record_that_cannot_be_changed_safely_is_not_written(self):
        self.install()
        active = self.record()['active']
        self.save_world('current record')
        path = self.root / 'state.json'
        cases = [{'pending': 'a-new-word'}, {'pending': {**active, 'future': 1}}, {'pending': ...}]
        texts = [lambda data: data.replace(b'"pending"', b'"pending": null, "pending"'),
                 lambda data: b'\xef\xbb\xbf' + data, lambda data: data.decode().encode('utf-16')]
        for changes, alter in [(case, bytes) for case in cases] + [({}, text) for text in texts]:
            self.load_world('current record')
            before = alter(self.newer_record(**changes))
            path.write_bytes(before)
            (self.state / 'stuck').touch()
            tool = self.installer()
            with self.subTest(before), self.assertRaisesRegex(Failed, 'did not stop'):
                tool.uninstall()
            self.assertEqual(path.read_bytes(), before)
            self.assertIn('The install record was left unchanged', '\n'.join(tool.output))
            (self.state / 'stuck').unlink()
            self.installer().uninstall()
            self.assert_removed()

    def test_only_a_started_uninstall_replaces_the_service_file_as_proof(self):
        self.install()
        self.newer_record()
        self.unit.unlink()
        self.link.unlink()
        self.refuse('No service file proves', lambda: self.installer().uninstall())
        self.newer_record(pending='uninstall')
        self.save_world('started')
        self.unit.write_text('[Service]\nExecStart=/bin/true\n')  # A foreign service still stops it.
        self.refuse('not created by this tool', lambda: self.installer().uninstall())
        self.load_world('started')
        self.assertIn('An uninstall had already started', self.uninstall_output())
        self.assert_removed()

    def test_an_unusable_path_in_the_record_is_damage(self):
        self.install()
        self.upgrade_to('two')
        self.save_world('good paths')
        record = self.record()
        for bad in ('/a\0b', '/a\ud800'):
            changes = [{name: bad} for name in ('unit', 'command')]
            changes += [{key: {**record[key], name: bad}} for key in ('active', 'previous')
                        for name in ('library', 'ffmpeg', 'aplay', 'mount', 'device')]
            for change in changes:
                self.load_world('good paths')
                self.edit_record(**change)
                with self.subTest(ascii(change)):
                    for name in ('status', 'rollback'):
                        self.refuse('is damaged.*run uninstall', self.commands()[name])
                    self.installer().uninstall()
                    self.assert_removed()
        self.load_world('good paths')
        self.edit_record(command=os.fsdecode(b'/a\xff'))  # Unusual, but a real path.
        self.assertTrue(self.installer().status())

    def test_an_unusable_path_in_the_service_file_is_foreign(self):
        self.install()
        lines = self.unit.read_text().split('\n')
        for bad in ('/a\0b', '/a\ud800', 'relative'):
            lines[1] = f'# Install folder: {json.dumps(bad)}'
            self.unit.write_text('\n'.join(lines))
            with self.subTest(ascii(bad)):
                self.refuse('belongs to the install in', lambda: self.installer().uninstall())

    def test_older_checkouts_are_warned_about(self):
        self.install()
        self.upgrade_to('two')
        tool = self.installer()
        tool.rollback()
        self.assertIn('older ones cannot manage this install', '\n'.join(tool.output))
        (self.root / 'versions' / self.commits['two'] / 'cassist-engine').unlink()
        problem, = self.refuse('install that version again', lambda: self.installer().rollback())
        self.assertIn('run uninstall with this one first', problem)

    def test_a_record_of_the_first_schema_is_read_and_renewed(self):
        self.install()
        self.upgrade_to('two')
        self.assertEqual(self.record()['schema'], 6)  # So that older tools say that it is newer.
        self.edit_record(schema=1)
        self.save_world('first schema')
        for name, active, previous in (('install', 'two', 'one'), ('rollback', 'one', 'two')):
            self.load_world('first schema')
            self.assertTrue(self.installer().status())
            self.assertEqual(self.record()['schema'], 1)
            (self.state / 'active').unlink()  # So that install has something to do.
            self.commands()[name]()
            self.assertEqual(self.record()['schema'], 6)
            self.assert_running(active, previous)
        self.load_world('first schema')
        self.installer().uninstall()
        self.assert_removed()

    def test_an_install_with_another_home_moves_the_command(self):
        self.install()
        tool, home = self.other_home()
        self.install(tool)
        moved = home / '.local/bin/cassist-engine'
        self.assertEqual((self.record()['command'], moved.is_symlink(), self.command.is_symlink()),
                         (str(moved), True, False))
        self.save_world('moved command')
        self.installer().uninstall()
        self.assertFalse(moved.is_symlink())
        self.assert_removed()
        # If the earlier one cannot be removed, it stays the recorded one.
        self.load_world('moved command')
        tool, unlink = self.installer(), os.unlink

        def fail(path, *args, **options):
            if str(path) == str(moved):
                raise OSError(30, 'Read-only file system', str(path))
            return unlink(path, *args, **options)
        with unittest.mock.patch('os.unlink', fail):
            self.install(tool)
        self.assertIn('has to go first', '\n'.join(tool.output))
        self.assertEqual((self.record()['command'], self.command.is_symlink()), (str(moved), False))

    def test_a_finished_install_never_says_not_done(self):
        table, output, errors = self.state / 'mountinfo', io.StringIO(), io.StringIO()
        tool = self.at('committed', lambda: table.write_text(''))
        tool.say = lambda text: print(text, file=output)
        with redirect_stderr(errors):
            code = private_install.main(['install', '--library', str(self.music), '--device', 'default'], tool)
        self.assertEqual((code, errors.getvalue()), (0, ''))
        self.assertIn('The command was not added. The list of mounted drives could not be read', output.getvalue())
        self.assertIn(f"use the full path: '{self.root}/current/cassist-engine'", output.getvalue())
        self.assertFalse(self.command.is_symlink())
        table.write_text('1 0 0:1 / / rw - synthetic none rw\n')
        self.assert_running('one')

    def test_adding_and_removing_the_command_is_durable(self):
        order, symlink, unlink = [], os.symlink, os.unlink
        self.command.parent.mkdir(parents=True)
        folder = self.command.parent.stat()

        def sync(fd):
            if os.path.samestat(os.fstat(fd), folder):
                order.append('sync')

        def note(name, call):
            def noted(*args, **options):
                call(*args, **options)
                if str(args[-1]) == str(self.command):
                    order.append(name)
            return noted
        with unittest.mock.patch('os.fsync', sync), unittest.mock.patch('os.symlink', note('add', symlink)), \
                unittest.mock.patch('os.unlink', note('remove', unlink)):
            self.install()
            self.installer().uninstall()
        self.assertEqual(order, ['add', 'sync', 'remove', 'sync'])

    def test_uninstall_without_systemd_names_the_command(self):
        self.install()
        (self.state / 'manager').write_text('offline\n')
        for tool in (self.installer(), self.other_home()[0]):
            with self.assertRaises(Failed) as caught:
                tool.uninstall()
            self.assertIn(str(self.command), str(caught.exception).partition('Still there: ')[2])
            self.assertTrue(self.command.is_symlink())
        (self.state / 'manager').write_text('running\n')
        self.installer().uninstall()
        self.assert_removed()

    # Interrupted work

    def stopped_during_upgrade(self):
        """Version three was being tried when the tool died; two is active and one is for rollback."""
        self.install()
        self.upgrade_to('two')
        self.use('three')
        pid = self.forked(lambda: self.at('check health', lambda: os._exit(9)).upgrade())
        self.assertEqual(self.finish(pid), 9)

    def at(self, name, action):
        tool = self.installer()

        def step(now):
            if now == name:
                action()
        tool.step = step
        return tool

    def test_a_damaged_version_is_never_called_healthy(self):
        self.stopped_during_upgrade()
        binary = self.root / 'versions' / self.commits['two'] / 'cassist-engine'
        binary.chmod(0o700)
        binary.write_text(binary.read_text() + '# damaged, but it still answers\n')
        restarts = (self.state / 'calls').read_text().count('--user restart')
        engine = self.root / 'versions' / self.commits['one'] / 'cassist-engine'
        self.assertIn('Run rollback to use version ' + self.commits['one'][:12], self.status_output())
        engine.rename(engine.with_name('away'))
        self.assertNotIn('Run rollback', self.status_output())
        tool = self.installer()
        with self.assertRaisesRegex(Failed, 'could not be undone.*missing or damaged, so this tool will not start it'):
            tool.rollback()
        self.assertNotIn('healthy', '\n'.join(tool.output))
        self.assertEqual((self.state / 'calls').read_text().count('--user restart'), restarts)
        self.assertEqual(self.record()['pending']['commit'], self.commits['three'])
        engine.with_name('away').rename(engine)
        self.use('two')  # What the message says to do.
        self.install()
        self.assert_running('two', 'one')

    def test_rollback_replaces_a_damaged_active_version(self):
        def damage():
            (self.root / 'versions' / self.commits['two'] / 'cassist-engine').unlink()
            shutil.rmtree(self.checkout / '.git')  # Git is not needed.
        self.install()
        self.upgrade_to('two')
        damage()
        self.assertIn('Run rollback to use version', self.status_output())
        tool = self.installer()
        tool.rollback()
        self.assert_running('one', 'two')
        self.assertIn('rollback cannot undo this', '\n'.join(tool.output))
        self.refuse('install that version again', lambda: self.installer().rollback())
        self.load_world('fresh')
        self.stopped_during_upgrade()
        damage()
        tool = self.installer()
        tool.rollback()
        self.assert_running('one', 'two')
        self.assertIn('because the active one is damaged', '\n'.join(tool.output))

    def test_status_reports_an_interrupted_change(self):
        self.stopped_during_upgrade()
        tool = self.installer()
        self.assertFalse(tool.status())
        text = '\n'.join(tool.output)
        self.assertIn(self.commits['three'][:12] + ' was interrupted', text)
        self.assertIn('Run rollback to put version ' + self.commits['two'][:12], text)
        fd = os.open(self.root / 'lock', os.O_RDWR)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            tool = self.installer()
            self.assertFalse(tool.status())
            self.assertIn('Another run is changing the install now.', tool.output)
        finally:
            os.close(fd)

    def test_rollback_only_undoes_an_interrupted_upgrade(self):
        self.stopped_during_upgrade()
        tool = self.installer()
        tool.rollback()
        self.assertIn('The interrupted change was undone', '\n'.join(tool.output))
        self.assert_running('two', 'one')

    def test_recovery_comes_before_source_checks(self):
        self.stopped_during_upgrade()
        (self.checkout / 'stray').touch()
        self.refuse('uncommitted', lambda: self.installer().upgrade(), untouched=False)
        self.assert_running('two', 'one')

    def test_an_interrupted_uninstall_is_reported(self):
        self.install()
        pid = self.forked(lambda: self.at('remove current', lambda: os._exit(9)).uninstall())
        self.assertEqual(self.finish(pid), 9)
        tool = self.installer()
        self.assertFalse(tool.status())
        self.assertIn('An uninstall was interrupted. Run uninstall to finish it.', tool.output)
        self.installer().uninstall()
        self.assert_removed()

    def test_an_interrupted_rollback_says_to_check_first(self):
        self.install()
        self.upgrade_to('two')
        tool = self.at('committed', lambda: os.kill(os.getpid(), signal.SIGTERM))
        errors = io.StringIO()
        with redirect_stdout(io.StringIO()), redirect_stderr(errors):
            self.assertEqual(private_install.main(['rollback'], tool), 130)
        self.assertIn('Run status first', errors.getvalue())
        self.assertIn('repeating it would undo it', errors.getvalue())
        self.assertNotIn('same command again', errors.getvalue())
        self.assert_running('one', 'two')

    # Health

    def test_health_needs_ten_stable_seconds_from_one_process(self):
        self.install()
        entry = self.record()['active']
        self.assertEqual((Installer.stable_seconds, Installer.health_seconds), (10, 75))
        for restart_at, expected in ((None, 10), (9, 19), (40, None)):
            tool = self.installer()
            tool.stable_seconds, tool.health_seconds = 10, 75
            tool.service = lambda: {'ActiveState': 'active', 'MainPID':
                                    '2' if restart_at is not None and tool.now[0] >= restart_at else '1'}
            if restart_at == 40:  # Every process stays up for nine seconds.
                tool.service = lambda: {'ActiveState': 'active', 'MainPID': str(int(tool.now[0]) // 9)}
            with self.subTest(restart_at=restart_at):
                reason = tool.healthy(entry)
                self.assertEqual(reason, '' if expected else 'the player did not stay healthy for 10 seconds')
                self.assertEqual(tool.now[0], expected or 75)

    def test_busy_is_neither_healthy_nor_failed(self):
        self.install()
        entry, busy = self.record()['active'], self.state / 'active-busy'
        busy.write_text('3')
        self.assertEqual(self.installer().healthy(entry), '')
        busy.write_text('1000')
        self.assertIn('too busy to answer', self.installer().healthy(entry))
        tool = self.installer()
        self.assertFalse(tool.status())
        self.assertIn('its health is unknown', '\n'.join(tool.output))
        busy.write_text('3')
        self.assertTrue(self.installer().status())

    def test_unconfigured_is_not_a_busy_or_healthy_private_player(self):
        self.install()
        entry = self.record()['active']
        tool = self.installer()
        tool.run = lambda command, timeout: (1, '', 'not_configured\n')
        self.assertEqual(tool.probe(entry, 1), (False, 'not_configured', {}))

    def test_busy_answers_match_the_player(self):
        source = Path(private_install.__file__).parents[2] / 'engine/src'
        names = set()
        for path in [*(source / 'local_player').rglob('*.rs'), *(source / 'guard').rglob('*.rs')]:
            # Those of a backup are no part of the program yet: see `local_player/backup.rs`.
            if path.name == 'tests.rs' or (path.parent.name == 'backup' and path.name != 'spool.rs'):
                continue
            text = re.sub(r'(?ms)^#\[cfg\(test\)\]\nmod \w+ \{$.*?^\}$', '', path.read_text())
            names.update(re.findall(r'"([a-z]+(?:_[a-z0-9]+)+)"', text))
            # A single word counts only where an error is made.
            names.update(re.findall(r'(?:=>|\|_\||Err\(|ok_or\(|&str =|else \{)\s*"([a-z]+)"', text))
        self.assertLessEqual(private_install.BUSY | {'internal', 'not_running'}, names)  # The search works.
        self.assertEqual(names - private_install.BUSY - ERRORS - NOT_ERRORS, set(),
                         'new in the player: see the comment at ERRORS')
        self.assertFalse(private_install.BUSY & (ERRORS | NOT_ERRORS))

    def replace_answer(self, answer, words=''):
        engine = self.root / 'current/cassist-engine'
        engine.chmod(0o700)
        engine.write_text(f'#!/bin/sh\necho {shlex.quote(words)} >&2\necho {shlex.quote(json.dumps(answer))}\n')
        manifest = engine.with_name('manifest.json')
        manifest.write_text(json.dumps({**json.loads(manifest.read_text()), 'sha256': private_install.digest(engine)}))
        return self.record()['active']

    def test_the_real_way_of_asking_systemd(self):
        """Every other test replaces this step, so check it with real programs."""
        tool = self.installer()
        del tool.run  # Back to the tool's own.
        asked = self.state / 'asked'

        def program(name, output, code):
            path = self.stubs / name
            path.write_text(f'#!/bin/sh\nprintf "%s\\n" {name} "$@" "$HOME" "$XDG_RUNTIME_DIR" "$LC_ALL" '
                            f'"${{GIT_DIR-unset}}" > {shlex.quote(str(asked))}\n'
                            f'echo {shlex.quote(output)}\necho problem >&2\nexit {code}\n')
            path.chmod(0o755)

        def assert_asked(*words):
            self.assertEqual(asked.read_text().splitlines(),
                             [*words, str(self.home), str(self.world / 'run'), 'C', 'unset'])
        for code in (0, 3):
            program('systemctl', 'ActiveState=active', code)
            self.assertEqual(tool.systemctl('show', 'a b', '$x'), (code, 'ActiveState=active\n', 'problem\n'))
            assert_asked('systemctl', '--user', 'show', 'a b', '$x')
            self.assertEqual(tool.service(), {} if code else {'ActiveState': 'active'})
        answer = json.dumps({'data': [str(self.unit.parent)]})
        program('busctl', answer, 0)
        tool.require_unit_path()
        assert_asked('busctl', '--user', '--json=short', 'get-property', 'org.freedesktop.systemd1',
                     '/org/freedesktop/systemd1', 'org.freedesktop.systemd1.Manager', 'UnitPath')
        program('busctl', answer, 1)
        self.refuse('did not say', tool.require_unit_path)
        program('loginctl', 'yes', 0)
        tool.explain_linger()
        assert_asked('loginctl', 'show-user', '1000', '--property=Linger', '--value')
        self.assertEqual(tool.output, [])
        program('loginctl', 'yes', 1)
        tool.explain_linger()
        self.assertIn('unclear', tool.output[0])

    def test_extra_status_fields_are_ignored(self):
        self.install()
        answer = {'state': 'playing', 'track': 'a', 'renderedPositionMs': 1, 'error': None, 'presentation': 'unknown',
                  'queue': [{'track': 'output_failed', 'state': 'failed'}], 'album': {'error': 'output_failed'}}
        self.assertEqual(self.installer().healthy(self.replace_answer(answer)), '')
        self.healthy_output()
        self.replace_answer({**answer, 'state': 'failed'})  # Only the player's own error field counts.
        self.assertNotIn('works with aplay in a terminal', self.status_output())
        self.replace_answer({**answer, 'state': 'failed', 'error': 'output_failed'})
        self.assertIn('works with aplay in a terminal', self.status_output())
        for wrong in ({}, [], None, 'playing', {'state': ['playing']}, {'state': 'new'}):
            with self.subTest(wrong):
                self.assertIn('not healthy', self.installer().healthy(self.replace_answer(wrong)))

    def test_failed_playback_right_after_a_start_is_unhealthy(self):
        self.install()
        with self.assertRaisesRegex(Failed, 'reports a failure right after starting.* put back and is healthy'):
            self.upgrade_to('failing')
        self.assert_running('one')

    def test_a_blocked_sandbox_is_explained_and_not_weakened(self):
        for status, reason in ((70, 'not weakened'), (217, 'cause is not known'), (226, 'not weakened'), (72, 'drive'),
                               (73, 'ffmpeg cannot run'), (74, 'aplay cannot run')):
            (self.state / 'check-exit').write_text(str(status))
            with self.subTest(status), self.assertRaisesRegex(Failed, reason):
                self.install()
            self.assertFalse(self.unit.exists() or (self.state / 'active').exists())

    @unittest.skipIf(os.geteuid() == 0, 'root can write everywhere')
    def test_the_check_inside_the_service(self):
        status = self.state / 'status'
        good, bad = shutil.which('true'), shutil.which('false')
        self.assertTrue(os.access(self.home, os.W_OK))  # So a refusal below comes from the check.

        def check(root='/proc', library='/proc', mount='/proc', ffmpeg=good, aplay=good, home='/proc',
                  run=str(self.world / 'run'), sound='pulse pipewire-0', core=0):
            script = f'ulimit -c {core}; {private_install.CHECK}'
            for real, stand_in, times in (
                    ('/proc/self/status', status, 2), ('/proc/self/net/unix', sockets, 2),
                    ('/proc/self/mountinfo', mounts, 2), ('/proc/self/uid_map', users, 1),
                    ('/tmp /var/tmp /dev/shm', ' '.join(map(str, empty)), 1), ('-w /tmp', f'-w {empty[0]}', 1),
                    ('/run/* /run/.[!.]*', f'{system}/* {system}/.[!.]*', 1), (' /run/user)', f' {system}/user)', 1),
                    ('/dev/*', f'{devices}/*', 1), ('/dev/snd', f'{devices}/snd', 1),
                    ('-c /dev/null', f'-c {devices}/null', 1), ('-c /dev/urandom', f'-c {devices}/urandom', 1),
                    ('PATH=/usr/bin:/bin', f'PATH={shlex.quote(str(tools))}:/usr/bin:/bin', 1)):
                self.assertEqual(script.count(real), times, real)
                script = script.replace(real, str(stand_in))
            return subprocess.run(['/bin/sh', '-c', script, 'x', root, library, mount, ffmpeg, aplay,
                                   f'cassist {sound}'.strip(), ''],
                                  env={'HOME': home, 'MARK': str(self.top), 'XDG_RUNTIME_DIR': run, 'PATH': '/bin'},
                                  timeout=LIMIT).returncode
        sockets, mounts, users, tools, system, devices = (self.state / name for name in (
            'sockets', 'mounts', 'users', 'tools', 'system', 'devices'))
        empty = tuple(self.state / name for name in ('tmp', 'var-tmp', 'shm'))
        for folder in (*empty, tools, system, system / 'user', devices, devices / 'snd'):
            folder.mkdir()
        for name in ('null', 'urandom'):
            (devices / name).symlink_to(f'/dev/{name}')
        python = tools / 'python3'

        def answers(code):
            python.write_text(f'#!/bin/sh\nexit {code}\n')
            python.chmod(0o755)
        answers(0)
        mounts.write_text('31 1 8:1 /@rootfs / ro,relatime shared:1 - btrfs /dev/sda1 rw\n')
        users.write_text('      1000       1000          1\n')
        sockets.write_text('Num RefCount Protocol Flags Type St Inode Path\n0: 2 0 0 1 1 5\n')
        status.write_text('NoNewPrivs:\t1\nSeccomp:\t2\n')
        self.assertEqual(check(), 0)
        self.assertEqual(check(mount=''), 0)
        self.assertEqual(check(library=str(self.world / 'gone')), 72)
        self.assertEqual(check(mount=str(self.music)), 72)
        self.assertEqual(check(root=str(self.home)), 70)
        self.assertEqual(check(home=str(self.home)), 70)
        self.assertEqual(check(home=''), 70)
        self.assertEqual(check(library=str(self.music)), 76)
        for name in ('cassist', 'pulse', 'pipewire-0'):
            (self.world / 'run' / name).mkdir()
        self.assertEqual(check(), 0)
        for name in ('bus', 'systemd', 'pipewire-0-manager', '.hidden'):
            (self.world / 'run' / name).mkdir()
            self.assertEqual(check(), 77, name)
            (self.world / 'run' / name).rmdir()
        self.assertEqual(check(run=''), 77)
        for folder in empty:
            for name in ('tmux-1000', '.X11-unix'):
                (folder / name).mkdir()
                self.assertEqual(check(), 78)
                (folder / name).rmdir()
        for line in ('0: 2 0 0 1 1 5 /run/dbus/system_bus_socket', '0: 2 0 0 1 1 5 @/tmp/.X11-unix/X0'):
            sockets.write_text(f'Num RefCount Protocol Flags Type St Inode Path\n{line}\n')
            self.assertEqual(check(), 79)
        for text in ('', None):  # Nothing to judge by.
            sockets.write_text(text) if text is not None else sockets.unlink()
            self.assertEqual(check(), 79)
        sockets.write_text('Num RefCount Protocol Flags Type St Inode Path\n')
        self.assertEqual(check(ffmpeg=bad), 73)
        self.assertEqual(check(aplay=bad), 74)
        if needs_core_files(self):
            self.assertEqual(check(core='-S 0'), 91)  # The hard limit counts: the player could raise the other.
        self.assertEqual(check(sound='pulse'), 77)  # What this device does not need must not be there.
        for name in ('pulse', 'pipewire-0'):
            (self.world / 'run' / name).rmdir()
        self.assertEqual(check(sound=''), 0)
        (devices / 'snd').rmdir()
        self.assertEqual((check(sound=''), check()), (80, 0))
        (devices / 'null').unlink()
        self.assertEqual(check(), 90)
        (devices / 'null').symlink_to('/dev/null')
        (devices / 'pts').mkdir()
        self.assertEqual(check(), 81)
        (devices / 'pts').rmdir()
        for name in ('docker.sock', '.hidden'):
            (system / name).touch()
            self.assertEqual(check(), 82)
            (system / name).unlink()
        (system / 'media/drive').mkdir(parents=True)  # The drive with the music is expected there.
        self.assertEqual((check(), check(mount=str(system / 'media/drive'))), (82, 72))  # 72: not a real drive here.
        shutil.rmtree(system / 'media')
        for path, wrong, code in (
                (mounts, '31 1 8:1 / / rw,relatime - ext4 /dev/sda1 ro\n32 31 8:1 / /home ro - ext4 x rw\n', 83),
                (users, '         0          0 4294967295\n', 84), (status, 'NoNewPrivs:\t0\nSeccomp:\t2\n', 85),
                (status, 'NoNewPrivs:\t1\nSeccomp:\t0\n', 71)):
            text = path.read_text()
            path.write_text(wrong)
            self.assertEqual(check(), code)
            path.write_text(text)
        for answer in (71, 75, 86, 87, 88, 98):
            answers(answer)
            self.assertEqual(check(), answer)
        for answer in (1, 79, 124, 127):  # Python itself failed or hung: no answer is not a good one.
            answers(answer)
            self.assertEqual(check(), 89)
        answers(0)
        (tools / 'stat').write_text('#!/bin/sh\n[ "$1" != -f ] || { echo tmpfs; exit; }\nexec /usr/bin/stat "$@"\n')
        (tools / 'stat').chmod(0o755)
        leftover = subprocess.run(['/bin/sh', '-c', 'case "$3" in /run/*) [ "$(stat -f -c %T "$3")" != tmpfs ] || '
                                   'exit 72 ;; esac', 'x', '', '', '/run/media/drive'],
                                  env={'PATH': f'{tools}:/bin'}, timeout=LIMIT).returncode
        self.assertEqual(leftover, 72)  # A folder without its drive.
        self.assertIn('case "$3" in /run/*) [ "$(stat -f -c %T "$3")" != tmpfs ] || exit 72 ;; esac',
                      private_install.CHECK)
        # A drive that does not answer: only the first look at it, which has a limit, hangs.
        (tools / 'stat').write_text('#!/bin/sh\n[ "$2" != /proc/self ] || exit 124\nexec /usr/bin/stat "$@"\n')
        (tools / 'stat').chmod(0o755)
        self.assertEqual(check(), 72)

    def test_every_attempt_of_the_probe_would_succeed_without_protection(self):
        """Otherwise a refusal would prove nothing. Each attempt is tried alone, outside any service."""
        lines = private_install.PROBE.split('\n')
        attempts = {'personality': 71, 'shmget': 88, 'AF_INET': 86}
        for word, code in attempts.items():
            first = next(number for number, line in enumerate(lines) if word in line)
            if word == 'AF_INET':
                block = lines[first:first + 3]
            else:
                block = [lines[first], *([lines[first + 1]] if word == 'shmget' else [])]
            script = '\n'.join([*lines[:2], *block])
            with self.subTest(word):
                self.assertEqual(subprocess.run([sys.executable, '-I', '-S', '-c', script], env={},
                                                timeout=LIMIT).returncode, code)

    def test_every_answer_of_the_probe_counts(self):
        codes = set(re.findall(r'sys\.exit\((\d+)\)', private_install.PROBE))
        self.assertEqual(codes, {'71', '75', '79', '86', '87', '88', '98'})
        codes |= set(re.findall(r'sys\.exit\((\d+)\)', private_install.LIMITS))
        self.assertLessEqual(set(map(int, codes)), set(private_install.CHECK_FAILURES))
        exits = set(map(int, re.findall(r'exit (\d+)', private_install.CHECK + private_install.LAN_CHECK)))
        self.assertEqual(exits | set(map(int, codes)), {code for code in private_install.CHECK_FAILURES if code < 100})

    def test_the_service_waits_for_a_late_drive_without_giving_up(self):
        tool = self.installer()
        tool.is_drive = lambda place: str(place) == str(self.music)
        table = self.state / 'mountinfo'
        table.write_text(table.read_text() + f'2 1 0:2 / {str(self.music).replace(" ", chr(92) + "040")} rw - x x rw\n')
        self.install(tool)
        self.assertEqual(self.record()['active']['mount'], str(self.music))
        lines = self.unit.read_text().splitlines()
        for line in ('StartLimitIntervalSec=0', 'Restart=on-failure', 'RestartSec=15', 'KillMode=control-group'):
            self.assertIn(line, lines)
        self.refuse('drive with the music is not mounted', lambda: self.installer().upgrade())

    def test_sound_is_never_claimed_to_work(self):
        self.assertIn('Sound from the service was not tested', '\n'.join(self.install().output))

    # Removal

    def test_removed_is_never_said_while_something_remains(self):
        self.install()
        (self.state / 'stuck').touch()
        tool = self.installer()
        with self.assertRaisesRegex(Failed, 'did not stop'):
            tool.uninstall()
        self.assertNotIn('was removed', '\n'.join(tool.output))
        self.assertTrue(self.unit.exists() and (self.root / 'state.json').exists())
        (self.state / 'stuck').unlink()
        events = self.state / 'cgroup/unit/cgroup.events'
        events.parent.mkdir(parents=True)
        events.write_text('populated 1\nfrozen 0\n')
        with self.assertRaisesRegex(Failed, 'still stuck'):
            self.installer().uninstall()
        events.write_text('populated 0\nfrozen 0\n')
        self.installer().uninstall()
        self.assert_removed()

    def test_a_player_that_returns_during_removal_is_noticed(self):
        self.install()
        tool = self.at('systemctl daemon-reload', (self.state / 'active').touch)
        with self.assertRaisesRegex(Failed, 'did not stop'):
            tool.uninstall()
        self.assertNotIn('was removed', '\n'.join(tool.output))
        self.assertEqual(self.record()['pending'], 'uninstall')
        (self.state / 'active').unlink()
        self.installer().uninstall()
        self.assert_removed()

    def test_a_dangling_enablement_link_is_removed(self):
        link = self.unit.parent / 'default.target.wants' / UNIT
        self.install()
        self.unit.unlink()
        shutil.rmtree(self.root)
        tool = self.installer()
        self.assertFalse(tool.status())
        self.assertEqual(tool.output, ['Not installed, but a service is still there. Run uninstall to remove it.'])
        (self.state / 'active').unlink()
        (self.state / 'loaded').unlink()
        self.installer().uninstall()
        self.assertFalse(link.is_symlink())
        self.assert_removed()
        link.symlink_to(self.unit)  # Left alone after everything else has gone.
        self.installer().uninstall()
        self.assertFalse(link.is_symlink())
        link.symlink_to('/etc/systemd/user/other.service')
        self.refuse('enables another', lambda: self.installer().uninstall())
        self.refuse('enables another', self.install)

    # Source

    def test_an_altered_export_is_never_built(self):
        info = self.checkout / '.git/info/attributes'
        info.parent.mkdir(exist_ok=True)
        with (self.checkout / 'engine.sh').open('a') as stream:
            stream.write('# $Format:%H$\n')
        self.git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', '-c', 'commit.gpgsign=false',
                 'commit', '--quiet', '-am', 'format')
        for attribute in ('export-ignore', 'export-subst', 'text eol=crlf'):
            info.write_text(f'engine.sh {attribute}\n')
            self.git('update-index', '--refresh')
            with self.subTest(attribute), self.assertRaisesRegex(Failed, r'differs from the commit .*engine\.sh'):
                self.install()
            self.assertFalse((self.state / 'cargo').exists() or self.unit.exists())

    def test_git_leaves_no_maintenance_behind_in_a_partial_clone(self):
        trace, clone = self.state / 'trace', self.world / 'partial'
        self.git('config', 'uploadpack.allowFilter', 'true')
        self.git('clone', '--quiet', '--filter=blob:none', '--no-checkout', f'file://{self.checkout}', str(clone))
        git = self.stubs / 'git'
        real = os.readlink(git)
        git.unlink()
        git.write_text(f'#!/bin/sh\nexport GIT_TRACE={shlex.quote(str(trace))}\nexec {shlex.quote(real)} "$@"\n')
        git.chmod(0o755)
        tool = self.installer()
        tool.checkout = str(clone)
        self.assertIn('# one', tool.git('show', self.commits['one'] + ':engine.sh')[1])
        self.assertIn('fetch', trace.read_text())  # The case that starts maintenance.
        self.assertNotIn('maintenance run', trace.read_text())

    def test_outside_cargo_configuration_is_refused(self):
        (self.state / 'cargo-config').mkdir()
        (self.state / 'cargo-config/config.toml').touch()
        with self.assertRaisesRegex(Failed, 'would change the build'):
            self.install()
        self.assertFalse((self.state / 'cargo').exists())

    # Refusals

    def test_everything_missing_is_reported_at_once(self):
        for name in ('ffmpeg', 'aplay', 'cc'):
            (self.stubs / name).unlink()
        (self.state / 'manager').write_text('offline\n')
        (self.state / 'rust').write_text('1.0.0\n')
        (self.checkout / 'stray').touch()
        problems = self.refuse('', lambda: self.install(self.installer(machine='armv7l'), library='/nonexistent'))
        for word in ('armv7l', 'user manager', 'ffmpeg', 'aplay', 'music folder', 'uncommitted', 'cc was', 'Rust 1.2.3'):
            self.assertEqual(sum(word in problem for problem in problems), 1, (word, problems))
        self.assertFalse(self.root.exists() or (self.state / 'cargo').exists())

    def test_each_refusal_happens_before_any_change(self):
        for options in ({'system': 'Darwin'}, {'machine': 'riscv64'}, {'bits': 32}, {'uid': 0}):
            with self.subTest(options):
                self.refuse('64-bit Linux|not as root', lambda: self.install(self.installer(**options)))
        plain = self.world / 'plain'
        plain.touch()
        for pattern, settings in (('cannot be read', {'library': str(plain)}), ('cannot be read', {'library': ''}),
                                  ('overlaps', {'library': str(self.home)}), ('overlaps', {'library': '/'}),
                                  ('could not be opened', {'device': 'missing'}), ('device name', {'device': '-x'}),
                                  ('raw audio', {'device': 'hw'}),
                                  ('raw audio', {'device': 'hw:0,0'}), ('cannot be run', {'ffmpeg': str(plain)}),
                                  ('cannot be run', {'aplay': '/nonexistent/aplay'})):
            with self.subTest(settings):
                self.refuse(pattern, lambda: self.install(**settings))
        (self.checkout / 'engine.sh').write_text('changed')
        self.refuse('uncommitted', self.install)
        self.assertFalse(self.root.exists())

    @unittest.skipIf(os.geteuid() == 0, 'root can read every folder')
    def test_unreadable_library_is_refused(self):
        self.music.chmod(0)
        try:
            self.refuse('Permission denied', self.install)
        finally:
            self.music.chmod(0o755)

    def test_refused_upgrade_leaves_the_running_version(self):
        self.install()
        (self.checkout / 'stray').touch()
        self.refuse('uncommitted', lambda: self.installer().upgrade())
        self.assert_running('one')
        self.refuse('no earlier version', lambda: self.installer().rollback())

    def sounds(self, text):
        (self.state / 'sound').write_text(text + '\n')

    def test_a_sound_server_needs_the_owners_permission(self):
        (self.state / 'devices').write_text('null\n    Discard\nplughw:CARD=DAC,DEV=0\n    A DAC\nhw:CARD=DAC\n')
        for name, text, kind in (('PulseAudio', 'ALSA <-> PulseAudio PCM I/O Plugin', 'pulse'),
                                 ('PipeWire', 'ALSA <-> PipeWire PCM I/O Plugin', 'pipewire')):
            self.load_world('fresh')
            (self.state / 'devices').write_text('plughw:CARD=DAC,DEV=0\n')
            self.sounds(text)
            problem, = self.refuse(f'plays through a sound server, {name}', self.install)
            self.assertIn('run programs as you', problem)
            self.assertIn('These work now: plughw:CARD=DAC,DEV=0.', problem)
            self.assertIn('--allow-sound-server', problem)
            self.install(allow_sound_server=True)
            self.assertEqual(self.record()['active']['sound'], kind)
            text = self.unit.read_text().splitlines()
            others = {line for other, (lines, _) in private_install.SOUND.items() if other not in (kind, 'any')
                      for line in lines}
            self.assertTrue(set(private_install.SOUND[kind][0]) <= set(text))
            self.assertFalse(others & set(text))
            self.assertIn('can reach a sound server. That is a risk', '\n'.join(self.healthy_output()))
            self.upgrade_to('two')  # The owner has already decided.
            self.assertEqual(self.record()['active']['sound'], kind)
            self.install(device='plughw:CARD=DAC,DEV=0')
            self.assertEqual(self.record()['active']['sound'], 'direct')
            self.assertNotIn('sound server', '\n'.join(self.healthy_output()))
        guide = (Path(private_install.__file__).parents[2] / 'docs/private-install.md').read_text()
        self.assertIn('### Sound\n', guide)

    def test_a_device_that_changed_to_a_sound_server_is_asked_about(self):
        self.install()
        self.sounds('ALSA <-> PulseAudio PCM I/O Plugin')
        self.refuse('plays through a sound server', lambda: self.upgrade_to('two'))
        self.assert_running('one')

    def test_shared_or_unknown_devices_are_refused(self):
        self.sounds('Plug PCM: x\nDirect Stream Mixing PCM')
        self.refuse('dmix.*Recommended.*None was found', self.install)
        self.refuse('dmix', lambda: self.install(allow_sound_server=True))
        self.sounds("Direct Share PCM\nHardware PCM card 0 'Synthetic' device 0")
        self.refuse('dshare', self.install)
        self.sounds('Null PCM')
        self.refuse('could not be told how', self.install)

    def test_an_install_from_before_sound_was_recorded_keeps_what_it_has(self):
        self.install()
        self.upgrade_to('two')
        record = self.record()
        for name in ('active', 'previous'):
            del record[name]['sound']
        for schema in (1, 2):
            (self.root / 'state.json').write_text(json.dumps({**record, 'schema': schema}))
            self.save_world(f'schema {schema}')
        for schema in (1, 2):
            self.load_world(f'schema {schema}')
            self.healthy_output()
            self.installer().rollback()
            self.assertEqual((self.record()['active']['sound'], self.record()['schema']), ('any', 6))
            self.assertTrue(set(private_install.SOUND['any'][0]) <= set(self.unit.read_text().splitlines()))
            self.assertIn('can reach a sound server', '\n'.join(self.healthy_output()))
            self.sounds('ALSA <-> PulseAudio PCM I/O Plugin')
            self.refuse('--allow-sound-server', self.install)  # Asked at the next change, not switched silently.
        self.edit_record(active={name: value for name, value in self.record()['active'].items() if name != 'sound'})
        self.refuse('is damaged', lambda: self.installer().status())  # Schema 3 always has it.

    def player_sees(self, *paths):
        """What the running stub player sees: these, as they are now, and nothing else."""
        root = self.state / 'proc' / (self.state / 'pid').read_text().strip() / 'root'
        shutil.rmtree(root, ignore_errors=True)
        root.mkdir(parents=True)
        for path in paths:
            seen = root / path.relative_to('/')
            seen.parent.mkdir(parents=True, exist_ok=True)
            seen.symlink_to(path)
        self.shows_music(root)
        return root

    def shows_music(self, root):
        """As the player always does: the folder of the machine, by a link."""
        seen = root / self.music.relative_to('/')
        seen.parent.mkdir(parents=True, exist_ok=True)
        if not os.path.lexists(seen):
            seen.symlink_to(self.music)

    def test_sound_that_came_back_later_is_noticed(self):
        run, cards = self.world / 'run', self.state / 'snd'
        came_back, unknown = 'came back after the player started', 'could not be told whether the player still'
        for kind, text, paths in (('direct', '', [cards]), ('pulse', 'ALSA <-> PulseAudio PCM', [run / 'pulse']),
                                  ('pipewire', 'ALSA <-> PipeWire PCM', [run / 'pipewire-0'])):
            with self.subTest(kind):
                self.load_world('fresh')
                if text:
                    self.sounds(text)
                self.install(allow_sound_server=True)
                self.player_sees()
                self.assertNotRegex('\n'.join(self.healthy_output()), f'{came_back}|{unknown}')  # Nothing is there.
                for path in (cards, run / 'pulse', run / 'pipewire-0'):
                    path.mkdir()
                text = '\n'.join(self.healthy_output())  # Said, but the player itself is healthy.
                self.assertIn(f'{came_back} ({paths[0]})', text)  # Only what this device needs.
                self.assertIn(f'systemctl --user restart {UNIT}', text)
                pid = (self.state / 'pid').read_text()
                self.assertNotIn('Nothing to do', '\n'.join(self.install(allow_sound_server=True).output))
                self.assertNotEqual((self.state / 'pid').read_text(), pid)  # Restarted.
                root = self.player_sees(*paths)
                self.assertNotRegex('\n'.join(self.healthy_output()), f'{came_back}|{unknown}')
                self.assertIn('Nothing to do', '\n'.join(self.install(allow_sound_server=True).output))
                shutil.rmtree(root)  # It cannot be told: say so, and do not stop the music on a guess.
                self.assertIn(unknown, '\n'.join(self.healthy_output()))
                self.assertIn('Nothing to do', '\n'.join(self.install(allow_sound_server=True).output))

    def player_runs(self, status='NoNewPrivs:\t1\nSeccomp:\t2\n', users='1000 1000 1\n', network='own', root='ro',
                    bare=(), words=('player',), core='0                    0                    bytes'):
        """What /proc says of the running stub player."""
        process = self.state / 'proc' / (self.state / 'pid').read_text().strip()
        shutil.rmtree(process, ignore_errors=True)
        (process / 'ns').mkdir(parents=True)
        (process / 'status').write_text(status)
        (process / 'uid_map').write_text(users)
        (process / 'cmdline').write_text('\0'.join(words) + '\0')
        (process / 'limits').write_text(f'Limit  Soft Limit  Hard Limit  Units\nMax core file size        {core}\n')
        if network == 'own':
            (process / 'ns/net').touch()
        else:
            (process / 'ns/net').symlink_to('/proc/self/ns/net')
        (process / 'mountinfo').write_text(f'1 0 0:1 / / rw,nosuid shared:1 - ext4 x rw\n'
                                           f'2 1 0:1 / / {root},nosuid shared:1 - ext4 x rw\n')
        for place in (Path('/run'), Path('/dev'), self.world / 'run'):
            seen = process / 'root' / place.relative_to('/')
            seen.parent.mkdir(parents=True, exist_ok=True)
            seen.symlink_to(place if str(place) in bare else '/proc')  # /proc: another device than all of these.
        self.shows_music(process / 'root')

    def test_a_running_player_without_its_protection_is_noticed(self):
        # This test's own world is in /tmp, so the stand-in cannot hide that. RealProtectionTest does.
        hidden = unittest.mock.patch.object(private_install, 'HIDDEN', ('/run', '/dev'))
        self.install()
        hidden.start()
        self.addCleanup(hidden.stop)
        self.assertIsNone(self.installer().running_weakness())  # Nothing known: nothing said, no restart.
        self.assertIn('Nothing to do', '\n'.join(self.install().output))
        self.player_runs()
        self.assertEqual(self.installer().running_weakness(), [])
        self.healthy_output()
        self.assertIn('Nothing to do', '\n'.join(self.install().output))
        for name, how in (('NoNewPrivileges', {'status': 'NoNewPrivs:\t0\nSeccomp:\t2\n'}),
                          ('SystemCallFilter', {'status': 'NoNewPrivs:\t1\nSeccomp:\t0\n'}),
                          ('PrivateUsers', {'users': '0 0 4294967295\n'}), ('PrivateNetwork', {'network': 'outside'}),
                          ('LimitCORE', {'core': '0                    unlimited            bytes'}),
                          ('ProtectSystem', {'root': 'rw'}), ('TemporaryFileSystem', {'bare': ('/run',)}),
                          ('TemporaryFileSystem', {'bare': ('/dev',)}),
                          ('TemporaryFileSystem', {'bare': (str(self.world / 'run'),)})):
            self.player_runs(**how)
            with self.subTest(name):
                self.assertIn(f'started without all of its protection ({name})', self.status_output())
                pid = (self.state / 'pid').read_text()
                self.assertNotIn('Nothing to do', '\n'.join(self.install().output))
                self.assertNotEqual((self.state / 'pid').read_text(), pid)

    def test_a_refused_rollback_also_leaves_a_restart_due(self):
        self.install()
        self.upgrade_to('two')
        self.in_force(PrivateNetwork='no')
        self.drop_in('PrivateNetwork=no')
        self.refuse('The version was not changed', lambda: self.installer().rollback(), untouched=False)
        self.assertEqual(self.record()['active']['commit'], self.commits['two'])
        (self.state / 'drop-ins').unlink()
        self.assertIn('Run install again', self.status_output())

    def test_a_device_in_use_is_not_waited_for(self):
        self.install()
        aplay = self.stubs / 'aplay'
        # Like the real one, it waits for the device unless told not to.
        aplay.write_text('#!/bin/sh\ncase "$*" in *--nonblock*) echo "Device or resource busy" >&2; exit 1 ;; esac\n'
                         'exec sleep 60\n')
        self.assertIn('in use, so it was not tested', '\n'.join(self.upgrade_to('two').output))
        self.assertIn('in use, so it was not tested', '\n'.join(self.install(device='plughw:0').output))
        self.refuse('cannot be told whether it plays directly', lambda: self.install(device='other'))
        self.assertEqual(self.record()['active']['device'], 'plughw:0')

    def test_a_missing_user_bus_is_named(self):
        (self.state / 'unit-path').write_text('')
        self.refuse('did not say.*dbus-user-session', self.install)
        for env in ({**self.env, 'DBUS_SESSION_BUS_ADDRESS': 'unix:path=/x'}, None):
            if env is None:  # It is there, so something else is wrong.
                (self.world / 'run/bus').touch()
            problem = self.refuse('did not say', lambda: self.install(self.installer(env=env or self.env)))
            self.assertNotIn('dbus-user-session', '\n'.join(problem))
        guide = (Path(private_install.__file__).parents[2] / 'docs/private-install.md').read_text()
        self.assertIn('`dbus-user-session`', guide)

    def test_old_systemd_is_refused(self):
        for text in ('systemd 251 (251.4)\n', 'systemd 247 (247.3-7)\n', 'something else\n'):
            (self.state / 'systemd').write_text(text)
            self.refuse('needs systemd 252 or newer', self.install)
        (self.state / 'systemd').write_text('systemd 252 (252.39-1~deb12u1)\n')
        self.install()
        (self.state / 'rehearsal-exit').write_text('77')
        self.refuse(r'cause is not known. This machine has systemd 252 \(252.39.*only shown to work with systemd 257',
                    lambda: self.upgrade_to('two'))

    def test_a_full_runtime_folder_is_named(self):
        (self.state / 'rehearsal-exit').write_text('1')
        with unittest.mock.patch.object(Installer, 'runtime_full', return_value=True):
            self.refuse('is full, so systemd cannot start', self.install)
        self.assertFalse(self.installer().runtime_full())

    def test_a_player_that_ends_by_itself_is_explained(self):
        self.install()
        entry = self.record()['active']
        tool = self.installer()
        tool.service = lambda: {'ActiveState': 'activating', 'MainPID': '0', 'ExecMainCode': '1', 'ExecMainStatus': '1'}
        self.assertIn('ended by itself with exit 1', tool.healthy(entry))

    def test_music_on_a_drive_below_run_is_shown_to_the_service(self):
        entry = {'library': '/run/media/u/my %h "drive"/Music', 'mount': '/run/media/u/my %h "drive"', 'device': 'x',
                 'ffmpeg': '/f', 'aplay': '/a', 'commit': 'a' * 40, 'sound': 'direct', 'lan': None}
        self.assertIn(r'BindReadOnlyPaths="-/run/media/u/my %%h \"drive\""',
                      unit_text(self.root / 'current/cassist-engine', entry).splitlines())
        tool = self.installer()
        tool.hidden_folders = Installer.hidden_folders
        self.assertFalse([text for text in tool.hidden_problems(entry) if 'music folder' in text])
        for mount in ('', '/run/media/u/a:b'):
            self.assertTrue([text for text in tool.hidden_problems({**entry, 'mount': mount})
                             if 'music folder' in text])

    def test_a_program_that_holds_the_sound_card_is_named(self):
        status = self.state / 'cards/card0/pcm0p/sub0/status'
        status.parent.mkdir(parents=True)
        (self.stubs / 'aplay').write_text('#!/bin/sh\necho "audio open error: Device or resource busy" >&2\nexit 1\n')
        name = Path('/proc/self/comm').read_text().strip()
        for text, expected in (('closed\n', None), ('state: RUNNING\nowner_pid   : 0\n', None),
                               (f'state: RUNNING\nowner_pid   : {os.getpid()}\n', name)):
            status.write_text(text)
            output = '\n'.join(self.install(device='plughw:0').output)
            self.assertIn('in use, so it was not tested', output)
            self.assertEqual(f'in use by {name}.' in output, bool(expected))
            self.assertIn('only one program at a time', output)
        self.replace_answer({'state': 'failed', 'error': 'output_failed'})
        text = self.status_output()
        self.assertIn(f'A sound output is in use by {name}. Usually only one program', text)
        self.assertIn('use PipeWire or PulseAudio, which share it, if you accept the risk', text)

    def test_nothing_the_service_needs_may_be_in_its_empty_folders(self):
        self.assertEqual(Installer.hidden_folders, tuple(map(Path, ('/tmp', '/var/tmp', '/run', '/dev', '/dev/shm'))))
        hidden, link = self.world / 'hidden', self.world / 'link to hidden'
        (hidden / 'music').mkdir(parents=True)
        shutil.copy2(self.stubs / 'ffmpeg', hidden / 'ffmpeg')
        link.symlink_to(hidden)
        for place in (hidden, link):
            self.refuse('music folder at .* files are temporary', lambda: self.install(library=str(place / 'music')))
            self.refuse('ffmpeg at .* files are temporary', lambda: self.install(ffmpeg=str(place / 'ffmpeg')))
        env = {**self.env, 'XDG_DATA_HOME': str(hidden / 'data')}
        self.refuse('install folder at .* files are temporary', lambda: self.install(self.installer(env=env)))

    def test_an_unplugged_device_does_not_block_going_back(self):
        self.stopped_during_upgrade()
        aplay = self.stubs / 'aplay'
        aplay.write_text('#!/bin/sh\necho "No such device" >&2\nexit 1\n')
        self.installer().rollback()  # Undoes the interrupted upgrade.
        self.assert_running('two', 'one')
        self.installer().rollback()
        self.assert_running('one', 'two')
        self.refuse('could not be opened', lambda: self.installer().upgrade())

    def test_files_from_someone_else_are_refused(self):
        self.unit.parent.mkdir(parents=True)
        self.unit.write_text('[Service]\nExecStart=/bin/true\n')
        for call in (self.install, lambda: self.installer().uninstall(), lambda: self.installer().status()):
            self.refuse('not created by this tool', call)
        self.assertTrue(self.unit.exists())
        self.unit.unlink()
        self.root.mkdir(parents=True)
        (self.root / 'mine').touch()
        self.refuse('no install record', self.install)
        self.refuse('no install record', lambda: self.installer().uninstall())
        (self.root / 'state.json').write_text('{}')
        self.refuse('damaged', self.install)

    def commands(self, **options):
        return {'install': lambda: self.install(self.installer(**options)),
                **{name: (lambda name=name: getattr(self.installer(**options), name)())
                   for name in ('upgrade', 'rollback', 'status', 'uninstall')}}

    def test_another_data_folder_cannot_touch_the_service(self):
        self.install()
        self.upgrade_to('two')
        other = self.world / 'other data'
        self.use('unhealthy')  # A failed install would once have removed the working service.
        calls = (self.state / 'calls').read_text()
        for name, call in self.commands(env={**self.env, 'XDG_DATA_HOME': str(other)}).items():
            with self.subTest(name):
                self.refuse('belongs to the install in|not installed', call)
                self.assertFalse(other.exists())
        self.assertNotRegex((self.state / 'calls').read_text()[len(calls):], 'stop|disable|restart|reload|enable')
        self.assert_running('two', 'one')
        # The same folder under another name is still the same install.
        other.symlink_to(self.data)
        self.assertTrue(self.installer(env={**self.env, 'XDG_DATA_HOME': str(other)}).status())

    def test_a_loaded_service_from_another_install_is_not_stopped(self):
        self.install()
        self.unit.unlink()  # systemd still runs it, but the file no longer says whose it is.
        env = {**self.env, 'XDG_DATA_HOME': str(self.world / 'other')}
        for call in (lambda: self.install(self.installer(env=env)), lambda: self.installer(env=env).uninstall()):
            self.refuse('loaded service .* belongs to', call)
        (self.state / 'loaded').unlink()
        self.refuse('cannot identify', lambda: self.installer().uninstall())
        self.assertTrue((self.state / 'active').exists())
        (self.state / 'fragment').write_text('/etc/systemd/user/' + UNIT)
        self.refuse('did not create', lambda: self.installer().uninstall())
        self.assertTrue((self.state / 'active').exists())

    def test_runs_with_different_data_folders_exclude_each_other(self):
        self.unit.parent.mkdir(parents=True)
        fd = os.open(self.unit.parent, os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.data.mkdir(parents=True)
            self.refuse('another data folder', self.install)
        finally:
            os.close(fd)

    def test_another_config_folder_is_refused_and_does_not_block_uninstall(self):
        env = {**self.env, 'XDG_CONFIG_HOME': str(self.world / 'other config')}
        self.refuse('does not look for services', lambda: self.install(self.installer(env=env)))
        self.install()
        self.upgrade_to('two')
        for name, call in self.commands(env=env).items():
            if name != 'uninstall':
                with self.subTest(name):
                    self.refuse('XDG_CONFIG_HOME used to install', call)
        self.assert_running('two', 'one')
        (self.state / 'unit-path').write_text('not JSON')
        self.refuse('did not say', self.install)
        self.installer(env=env).uninstall()  # The record says where the service is.
        self.assert_removed()
        self.assertFalse((self.world / 'other config').exists())

    def test_uninstall_works_when_systemd_looks_elsewhere(self):
        self.install()
        self.save_world('installed')
        for answer in ('not JSON', '{"data": ["/elsewhere"]}'):
            for loaded in (True, False):
                self.load_world('installed')
                (self.state / 'unit-path').write_text(answer)
                if not loaded:  # systemd has forgotten the service; its files remain.
                    (self.state / 'loaded').unlink()
                    (self.state / 'active').unlink()
                with self.subTest(answer=answer, loaded=loaded):
                    self.installer().uninstall()
                    self.assert_removed()

    def test_uninstall_finds_a_moved_service_file(self):
        self.install()
        moved = self.world / 'moved'
        (self.home / '.config').rename(moved)
        (self.state / 'fragment').write_text(str(moved / 'systemd/user' / UNIT))
        self.installer().uninstall()
        self.assertEqual([path for path in moved.rglob('*') if UNIT in path.name], [])
        self.assertFalse(self.root.exists() or (self.state / 'active').exists())
        self.assertFalse((self.home / '.config').exists())
        self.assert_music()

    def test_uninstall_without_systemd_or_a_start_link(self):
        self.install()
        self.link.unlink()
        (self.state / 'manager').write_text('offline\n')
        with self.assertRaisesRegex(Failed, 'No link that starts the player by itself was found') as caught:
            self.installer().uninstall()
        self.assertNotIn('will not start by itself', str(caught.exception))

    def test_uninstall_checks_again_just_before_removing(self):
        self.install()
        self.save_world('before removal')
        foreign = '[Service]\nExecStart=/bin/true\n'
        with self.assertRaisesRegex(Refused, 'not created by this tool'):
            self.at('remove unit', lambda: self.unit.write_text(foreign)).uninstall()
        self.assertEqual(self.unit.read_text(), foreign)
        self.assertEqual(self.record()['pending'], 'uninstall')

        def relink():
            self.link.unlink()
            self.link.symlink_to('/etc/systemd/user/other.service')
        self.load_world('before removal')
        with self.assertRaisesRegex(Refused, 'enables another'):
            self.at('remove link', relink).uninstall()
        self.assertEqual(os.readlink(self.link), '/etc/systemd/user/other.service')

    def test_uninstall_locks_a_folder_that_appears_later(self):
        self.install()
        text = self.unit.read_text()
        shutil.rmtree(self.home / '.config')
        held = []

        def appear():
            self.unit.parent.mkdir(parents=True)
            self.unit.write_text(text)
            held.append(os.open(self.unit.parent, os.O_RDONLY))
            fcntl.flock(held[0], fcntl.LOCK_EX | fcntl.LOCK_NB)
        try:
            with self.assertRaisesRegex(Refused, 'another data folder'):
                self.at('systemctl stop', appear).uninstall()
            self.assertEqual(self.unit.read_text(), text)
        finally:
            os.close(held[0])
        self.installer().uninstall()
        self.assert_removed()

    def test_uninstall_without_a_usable_record(self):
        self.install()
        self.save_world('good record')
        record = self.root / 'state.json'
        for harm in (lambda: record.write_text('{'), record.unlink, lambda: record.write_text('[]')):
            self.load_world('good record')
            harm()
            self.refuse('run uninstall: it removes what it can prove', self.install)
            self.refuse('run uninstall', lambda: self.installer().status())
            self.installer().uninstall()
            self.assert_removed()
        # Interrupted, it leaves a good record behind.
        self.load_world('good record')
        record.unlink()
        pid = self.forked(lambda: self.at('remove current', lambda: os._exit(9)).uninstall())
        self.assertEqual(self.finish(pid), 9)
        self.installer().uninstall()
        self.assert_removed()
        # Without systemd, it can still prevent the next start.
        self.load_world('good record')
        record.write_text('{')
        (self.state / 'manager').write_text('offline\n')
        with self.assertRaisesRegex(Failed, 'not finished.*Its start link was removed'):
            self.installer().uninstall()

    def test_uninstall_without_proof_gives_steps_and_changes_nothing(self):
        self.install()
        record = self.root / 'state.json'
        record.write_text('{')
        self.save_world('bad record')
        quoted = shlex.quote(str(self.root))
        self.unit.unlink()
        steps = self.refuse('No service file proves', lambda: self.installer().uninstall())[-1]
        for step in (f'systemctl --user stop {UNIT}', f'rm -- {shlex.quote(str(self.link))}',
                     f'rm -- {shlex.quote(str(self.command))}',
                     f'rm -r --one-file-system -- {quoted}'):
            self.assertIn(f'\n    {step}', steps)
        self.assertTrue((self.state / 'active').exists())
        # Another service has our name: only the folder is ours to talk about.
        self.load_world('bad record')
        self.unit.write_text('[Service]\nExecStart=/bin/true\n')
        steps = self.refuse('not created by this tool', lambda: self.installer().uninstall())[-1]
        self.assertIn(f'rm -r --one-file-system -- {quoted}', steps)
        self.assertNotIn('systemctl --user stop', steps)
        # A drive inside the folder: never suggest deleting it.
        self.load_world('bad record')
        self.unit.unlink()
        table = self.state / 'mountinfo'
        place = str(self.root / 'x').replace(' ', '\\040')
        table.write_text(table.read_text() + f'2 1 0:2 / {place} rw - synthetic none rw\n')
        for problem in self.refuse('Something is mounted', lambda: self.installer().uninstall()):
            self.assertNotIn('rm -r', problem)

    def test_uninstall_without_an_answer_suggests_no_deletion(self):
        self.install()
        (self.root / 'state.json').write_text('{')
        self.save_world('no answer')

        def offline():
            (self.state / 'manager').write_text('offline\n')
        for silence in (offline, (self.state / 'fail-show').touch):
            self.load_world('no answer')
            self.unit.unlink()
            silence()
            problems = self.refuse('may still be running', lambda: self.installer().uninstall())
            self.assertIn('run uninstall again', problems[-1])
            self.assertNotRegex('\n'.join(problems), r'\brm\b')

    def test_uninstall_says_to_check_a_service_it_cannot_identify(self):
        self.install()
        (self.root / 'state.json').write_text('{')
        self.unit.unlink()
        (self.state / 'loaded').unlink()  # It runs, but systemd no longer says what it is.
        problems = self.refuse('cannot identify', lambda: self.installer().uninstall())
        self.assertIn('may still be running from this folder. Check first', '\n'.join(problems))
        steps = problems[-1].split('\n    ')[1:]
        self.assertEqual(steps[0], f'systemctl --user --no-pager status {UNIT}')
        self.assertNotIn('stop', problems[-1])

    # The build folder

    def test_only_a_marked_build_folder_is_deleted(self):
        build = self.root / 'build'
        self.install()
        build.mkdir()
        (build / 'mine').write_text('mine')
        with self.assertRaisesRegex(Failed, "in the way.*Move it away"):
            self.upgrade_to('two')
        self.assertEqual((build / 'mine').read_text(), 'mine')
        self.assert_running('one')
        self.assertIn(f'Left {build}: this tool did not create it.', self.uninstall_output())
        self.assertEqual((build / 'mine').read_text(), 'mine')
        shutil.rmtree(self.root)
        self.install()
        elsewhere = self.world / 'elsewhere'
        elsewhere.mkdir()
        for name in ('mine', private_install.SCRATCH):
            (elsewhere / name).touch()
        build.symlink_to(elsewhere)  # A link is never followed, even to a marked folder.
        self.assertIn(f'Left {build}', self.uninstall_output())
        self.assertTrue((elsewhere / 'mine').exists())

    def test_a_marked_or_empty_build_folder_is_cleared(self):
        self.install()
        build = self.root / 'build'
        build.mkdir()
        self.upgrade_to('two')
        self.assertFalse(build.exists())
        (build / 'source/deep').mkdir(parents=True)
        (build / private_install.SCRATCH).touch()
        (build / 'link').symlink_to(self.music)
        self.installer().uninstall()
        self.assert_removed()

    @unittest.skipIf(os.geteuid() == 0, 'root can open every folder')
    def test_a_folder_that_cannot_be_examined_gives_the_plain_message(self):
        locked, link = self.world / 'locked', self.world / 'link'
        (locked / 'data').mkdir(parents=True)
        link.symlink_to(locked / 'data')
        locked.chmod(0)
        try:
            text = self.installer().blocked(PermissionError(13, 'Permission denied', str(link / 'x')))
        finally:
            locked.chmod(0o700)
        self.assertEqual(text, f'{link}/x could not be changed or removed: Permission denied.')

    @unittest.skipIf(os.geteuid() == 0, 'root can write everywhere')
    def test_a_read_only_build_folder_is_named(self):
        self.install()
        deep = self.root / 'build/source/deep'
        deep.mkdir(parents=True)
        (self.root / 'build' / private_install.SCRATCH).touch()
        (deep / 'file').touch()
        deep.chmod(0o500)
        try:
            with self.assertRaises(Failed) as caught:
                self.installer().uninstall()
            self.assertIn(f'chmod u+rwx -- {shlex.quote(str(deep))}\n', str(caught.exception))
            self.assertTrue((self.root / 'build' / private_install.SCRATCH).exists())
        finally:
            deep.chmod(0o700)
        self.installer().uninstall()
        self.assert_removed()

    def test_chmod_is_suggested_only_for_permission(self):
        self.install()
        rmdir = os.rmdir

        def fail(path, *args, **options):
            if Path(path).name == self.commits['one']:
                raise OSError(5, 'Input/output error', str(path))
            return rmdir(path, *args, **options)
        with unittest.mock.patch('os.rmdir', fail), self.assertRaises(Failed) as caught:
            self.installer().uninstall()
        self.assertIn('Input/output error', str(caught.exception))
        self.assertIn(self.commits['one'], str(caught.exception))
        self.assertNotIn('chmod', str(caught.exception))
        self.installer().uninstall()
        self.assert_removed()

    def test_replacing_a_file_is_durable(self):
        order, replace = [], os.replace
        path = self.world / 'durable'

        def sync(fd):
            order.append('folder' if stat.S_ISDIR(os.fstat(fd).st_mode) else path.with_name('.durable.tmp').read_text())
        with unittest.mock.patch('os.fsync', sync), \
                unittest.mock.patch('os.replace', lambda *args: (order.append('replace'), replace(*args))):
            self.installer().write(path, b'data')
        self.assertEqual(order, ['data', 'replace', 'folder'])

    def test_switching_versions_is_durable(self):
        self.install()
        order, replace = [], os.replace
        folder = self.root.stat()
        with unittest.mock.patch('os.fsync', lambda fd: order.append(os.path.samestat(os.fstat(fd), folder))), \
                unittest.mock.patch('os.replace', lambda *args: (order.append('replace'), replace(*args))):
            self.installer().switch(self.commits['two'])
        self.assertEqual(order, ['replace', True])

    def test_uninstall_reports_a_file_named_current(self):
        self.install()
        current = self.root / 'current'
        current.unlink()
        current.write_text('mine')
        self.assertIn(f'Left {current}: this tool did not create it.', self.uninstall_output())
        self.assertEqual(current.read_text(), 'mine')

    @unittest.skipIf(os.geteuid() == 0, 'root can write everywhere')
    def test_a_read_only_version_folder_is_named(self):
        self.install()
        for folder in (self.root / 'versions' / self.commits['one'], self.root / 'versions'):
            folder.chmod(0o500)
            try:
                with self.assertRaises(Failed) as caught:
                    self.installer().uninstall()
            finally:
                folder.chmod(0o700)
            self.assertIn(f'chmod u+rwx -- {shlex.quote(str(folder))}\nThen run uninstall again.',
                          str(caught.exception))
        self.installer().uninstall()
        self.assert_removed()

    def test_an_unfinished_foreign_file_is_left(self):
        self.install()
        temporary = self.unit.with_name(f'.{UNIT}.tmp')
        temporary.write_text('mine')
        self.assertIn('Left ', self.uninstall_output())
        self.assertEqual(temporary.read_text(), 'mine')

    def test_uninstall_without_systemd_only_prevents_the_next_start(self):
        self.install()
        (self.state / 'manager').write_text('offline\n')
        tool = self.installer()
        with self.assertRaisesRegex(Failed, 'not finished.*not stopped.*Still there: .*run uninstall again') as caught:
            tool.uninstall()
        for path in (self.unit, self.root):
            self.assertTrue(path.exists() and str(path) in str(caught.exception))
        self.assertFalse((self.unit.parent / 'default.target.wants' / UNIT).is_symlink())
        self.assertTrue((self.state / 'active').exists())
        self.assertNotIn('was removed', '\n'.join(tool.output))
        self.assertIn('An uninstall was interrupted. Run uninstall to finish it.', self.status_output())
        (self.state / 'manager').write_text('running\n')
        self.installer().uninstall()
        self.assert_removed()

    def status_output(self):
        tool = self.installer()
        self.assertFalse(tool.status())
        return '\n'.join(tool.output)

    def drop_in(self, *lines, name='extra.conf'):
        path = self.state / name
        path.write_text('\n'.join(('[Service]', *lines, '')))
        (self.state / 'drop-ins').write_text(str(path))

    def in_force(self, **changes):
        (self.state / 'in-force').write_text(''.join(
            f'{name}={value}\n' for name, value in
            {**{name: values[0] for name, values in private_install.RELIED_ON.items() if values},
             'TemporaryFileSystem': ' '.join((*private_install.HIDDEN, f'{self.world}/run:mode=0700,ro')),
             'SystemCallFilter': 'accept4 read write',
             **changes}.items()))

    def test_files_that_remove_protection_fail_status(self):
        self.install()
        self.in_force(ProtectSystem='no')
        self.drop_in('ProtectSystem=no')
        self.assertIn('remove protection that this service needs (ProtectSystem)', self.status_output())
        for call in (self.install, lambda: self.upgrade_to('two')):
            self.refuse('extra.conf.*(ProtectSystem).*The new version was not installed', call, untouched=False)
            self.assertEqual(len((self.state / 'cargo').read_text().splitlines()), 2)  # Only the first install.
        self.use('one')
        self.in_force()
        for line in ('ReadOnlyPaths=', 'ReadOnlyDirectories=', 'ExecStart=', 'ExecStartPre=/x', 'ExecCondition=/x', 'SystemCallFilter=', 'ReadWritePaths=/',
                     'BindPaths=%t/bus', 'BindReadOnlyPaths=-%t',
                     'BindPaths=/tmp', 'BindPaths=/run/docker.sock', 'BindPaths=/dev/pts', 'BindReadOnlyPaths=/srv:/var/tmp /tmp/.X11-unix',
                     f'BindPaths="{self.world}/run/systemd:/x"', f'BindPaths={self.world}',
                     'SystemCallArchitectures=', 'ExecStart=-+/bin/true', f'ReadWritePaths=/srv "{self.music}"',
                     f'ReadWriteDirectories="{self.music}/new"', f'ReadWritePaths={self.world}',
                     '\ufeff[Service]\nReadOnlyPaths='):
            with self.subTest(line):
                self.drop_in(line)
                if line.startswith('\ufeff'):
                    (self.state / 'extra.conf').write_text(line)
                self.assertIn('remove protection', self.status_output())

    def test_a_runtime_folder_that_is_no_longer_hidden_is_reported(self):
        self.install()
        self.drop_in('TimeoutStopSec=30')
        run = f'{self.world}/run'
        every = [*private_install.HIDDEN, run]
        for place in every:
            others = ' '.join(word for word in every if word != place)
            for value in (others, f'{others} {place}2'):
                self.in_force(TemporaryFileSystem=value)
                self.assertIn('needs (TemporaryFileSystem)', self.status_output())
        self.in_force(PrivateNetwork='no')
        self.assertIn('needs (PrivateNetwork)', self.status_output())
        self.in_force(TemporaryFileSystem=' '.join(f'{place}:ro' for place in (*reversed(every), '/var')))
        self.assertIn('known not to weaken', '\n'.join(self.healthy_output()))

    def test_unknown_changes_are_never_called_safe(self):
        self.install()
        self.in_force()
        for line in ('PrivateMounts=no', 'ReadWritePaths=/srv', 'BindPaths=/srv', 'Environment=LD_PRELOAD=/x', 'User=x',
                     'SystemCallFilter=@mount', 'SystemCallArchitectures=x86', 'ReadWritePaths=%h', '[Unit]\nExecStart=x',
                     'ReadWritePaths="', 'TimeoutStopSec=1\\ \nPrivateMounts=no', 'Description=x\\\\\nPrivateMounts=no',
                     'no equals sign'):
            with self.subTest(line):
                self.drop_in(line)
                text = '\n'.join(self.healthy_output())
                self.assertIn('could not be confirmed', text)
                self.assertNotIn('known not to weaken', text)
        self.assertNotIn('Nothing to do', '\n'.join(self.install().output))
        self.drop_in('KillMode=none')
        (self.state / 'in-force').write_text('')  # systemd does not say.
        self.assertIn('could not be confirmed (KillMode)', '\n'.join(self.healthy_output()))
        (self.state / 'drop-ins').write_text('/nonexistent/x.conf')
        self.assertIn('could not be confirmed (/nonexistent/x.conf)', '\n'.join(self.healthy_output()))
        self.assertIn('Left /nonexistent/x.conf', self.uninstall_output())

    def test_allowing_io_uring_again_removes_protection(self):
        self.install()
        allowed = 'accept4 io_uring_enter io_uring_register io_uring_setup read write'
        lines = ('SystemCallFilter=@system-service', 'SystemCallFilter=@aio', 'SystemCallFilter=io_uring_setup read')
        for line in lines:
            self.drop_in(line)
            self.in_force(SystemCallFilter=allowed)
            with self.subTest(line):
                self.assertIn('remove protection that this service needs (SystemCallFilter)', self.status_output())
                (self.state / 'in-force').write_text('')  # systemd does not say, so the file decides.
                self.assertIn('remove protection', self.status_output())
                self.in_force()  # Denied again by a later line.
                self.assertIn('could not be confirmed (SystemCallFilter)', '\n'.join(self.healthy_output()))
        self.drop_in('TimeoutStopSec=30')  # What is in force counts, wherever it comes from.
        for value in (allowed, 'io_uring_enter', '~', '~io_uring_setup io_uring_enter io_uring_register'):
            self.in_force(SystemCallFilter=value)
            with self.subTest(value):
                self.assertIn('(SystemCallFilter)', self.status_output())
        self.in_force(SystemCallFilter='io_uring_setup:EPERM read')  # Denied with its own error.
        self.assertIn('known not to weaken', '\n'.join(self.healthy_output()))

    def without_io_uring_line(self):
        """The service as the tool wrote it before it denied io_uring."""
        before = tuple(line for line in private_install.SANDBOX if 'io_uring' not in line)
        self.assertEqual(len(before), len(private_install.SANDBOX) - 1)
        return unittest.mock.patch.object(private_install, 'SANDBOX', before)

    def test_an_older_install_gets_new_protection(self):
        line = 'SystemCallFilter=~io_uring_setup io_uring_enter io_uring_register'
        with self.without_io_uring_line():
            self.install()
            self.upgrade_to('two')
        self.assertNotIn(line, self.unit.read_text())
        self.save_world('older protection')
        text = '\n'.join(self.healthy_output())
        self.assertIn(f'without some protection that this version of the tool adds ({line}). Run upgrade', text)
        self.drop_in('TimeoutStopSec=30')  # Not to blame for what the older service file allows.
        self.in_force(SystemCallFilter='io_uring_enter io_uring_register io_uring_setup read')
        self.assertIn('known not to weaken', '\n'.join(self.healthy_output()))
        self.use('two')
        for name, active, previous in (('install', 'two', 'one'), ('upgrade', 'two', 'one'),
                                       ('rollback', 'one', 'two')):
            self.load_world('older protection')
            self.use('two')
            self.commands()[name]()
            with self.subTest(name):
                self.assertIn(line, self.unit.read_text().splitlines())
                self.assertNotIn('without some protection', '\n'.join(self.healthy_output()))
                self.assert_running(active, previous)
        # If the new version fails, the old one comes back, with the protection.
        self.load_world('older protection')
        with self.assertRaisesRegex(Failed, 'was put back and is healthy'):
            self.upgrade_to('unhealthy')
        self.assertIn(line, self.unit.read_text().splitlines())
        self.assert_running('two', 'one')

    def test_a_player_from_before_a_failed_restart_is_noticed(self):
        with self.without_io_uring_line():
            self.install()
        self.save_world('old process')
        for verb in ('daemon-reload', 'enable', 'restart'):
            self.load_world('old process')
            pid = (self.state / 'pid').read_text()
            (self.state / f'fail-{verb}').touch()
            with self.subTest(verb):
                with self.assertRaises(Failed):
                    self.install()
                (self.state / f'fail-{verb}').unlink()
                self.assertEqual((self.state / 'pid').read_text(), pid)  # The old process still runs.
                self.assertIn('may still run with older settings or protection', self.status_output())
                self.assertNotIn('Nothing to do', '\n'.join(self.install().output))
                self.assertNotEqual((self.state / 'pid').read_text(), pid)
                self.assert_running('one')

    def test_a_player_started_before_files_changed_is_restarted(self):
        self.install()
        pid = (self.state / 'pid').read_text()
        later = (self.state / 'active').stat().st_mtime + 100
        extra = self.unit.with_name(f'{UNIT}.d')
        extra.mkdir()
        os.utime(extra, (1, 1))
        os.utime(self.unit.parent, (later, later))  # Another service was added: not about the player.
        (self.unit.parent / 'other.service').touch()
        self.assertNotIn('after the player started', '\n'.join(self.healthy_output()))
        self.assertIn('Nothing to do', '\n'.join(self.install().output))
        os.utime(extra, (later, later))
        self.assertIn('after the player started', '\n'.join(self.healthy_output()))
        self.assertNotIn('Nothing to do', '\n'.join(self.install().output))
        self.assertNotEqual((self.state / 'pid').read_text(), pid)

    def test_a_harmless_system_file_does_not_block_a_first_install(self):
        self.in_force(NoNewPrivileges='no', PrivateUsers='no', ProtectSystem='no')  # systemd's defaults.
        self.drop_in('TimeoutStopSec=30')
        self.assertEqual(self.installer().drop_ins()[1], '')
        self.drop_in('ExecStartPre=/x')
        self.refuse('extra.conf.*The new version was not installed', self.install)

    def test_a_player_is_restarted_after_a_harmful_file_is_gone(self):
        self.install()
        self.in_force(PrivateNetwork='no')
        self.drop_in('PrivateNetwork=no')
        pid = (self.state / 'pid').read_text()
        self.refuse('The new version was not installed', self.install, untouched=False)
        (self.state / 'drop-ins').unlink()
        self.assertIn('Run install again', self.status_output())
        self.install()
        self.assertNotEqual((self.state / 'pid').read_text(), pid)
        self.assert_running('one')

    def test_the_start_of_a_process_is_on_the_clock_of_files(self):
        marker = self.world / 'marker'
        with subprocess.Popen(['sleep', '60'], env=self.env) as child:
            try:
                marker.touch()
                started = Installer(self.checkout, env=self.env).process_start(str(child.pid))
            finally:
                child.kill()
        self.assertLess(abs(marker.stat().st_mtime - started), 5)
        for pid in ('0', '', 'x'):
            self.assertIsNone(Installer(self.checkout, env=self.env).process_start(pid))

    def test_a_filter_that_is_gone_is_reported_for_an_older_install(self):
        with self.without_io_uring_line():
            self.install()
        (self.state / 'drop-ins').write_text('/nonexistent/x.conf')
        for value in ('~', '~io_uring_setup'):
            self.in_force(SystemCallFilter=value)
            self.assertIn('remove protection that this service needs (SystemCallFilter)', self.status_output())

    def test_the_filter_lines_are_in_the_order_that_denies(self):
        self.install()
        lines = [line for line in self.unit.read_text().splitlines() if line.startswith('SystemCallFilter')]
        self.assertEqual(lines, ['SystemCallFilter=@system-service',
                                 'SystemCallFilter=~io_uring_setup io_uring_enter io_uring_register',
                                 'SystemCallFilter=~' + ' '.join(private_install.IPC)])
        words = (self.state / 'rehearsal').read_text().split('\0')
        self.assertEqual([word for word in words if word.startswith('SystemCallFilter')], lines)

    def test_known_harmless_changes_are_reported(self):
        self.install()
        self.in_force()
        for line in ('TimeoutStopSec=30', 'ReadOnlyPaths=/srv', 'ProtectSystem=strict', '# ProtectSystem=no',
                     'SystemCallFilter=~@chown', 'ReadWritePaths=/tmp', 'ReadWriteDirectories=-/tmp',
                     'ProtectSystem=no\nProtectSystem=strict', '[Unit]\nDescription=Mine'):
            with self.subTest(line):
                self.drop_in(line)
                self.assertIn('known not to weaken its protection', '\n'.join(self.healthy_output()))
        self.assertIn('Nothing to do', '\n'.join(self.install().output))

    def test_a_new_template_is_not_mistaken_for_an_edit(self):
        self.install()
        old = private_install.unit_text
        state = self.root / 'state.json'
        with unittest.mock.patch.object(private_install, 'unit_text', lambda *args: old(*args) + '# new template\n'):
            tool = self.installer()
            self.assertTrue(tool.status(), tool.output)
            self.unit.write_text(self.unit.read_text() + '# edited\n')
            self.assertIn('was changed since it was installed', self.status_output())
            self.install()  # Writes the new template and records it.
            self.assertTrue(self.installer().status())
            self.assertTrue(self.unit.read_text().endswith('# new template\n'))
            record = self.record()
            del record['unit_digest']  # As an earlier version of the tool left it.
            state.write_text(json.dumps(record))
            self.assertNotIn('did not record', '\n'.join(self.healthy_output()))
        text = '\n'.join(self.healthy_output())
        self.assertIn('did not record its service file', text)
        self.assertNotIn('was changed since', text)
        self.install()
        self.assertTrue(self.record()['unit_digest'])
        self.assert_running('one')

    def healthy_output(self):
        tool = self.installer()
        self.assertTrue(tool.status(), tool.output)
        return tool.output

    def test_status_reports_an_edited_service_file(self):
        self.install()
        self.unit.write_text(self.unit.read_text().replace('ProtectSystem=strict', 'ProtectSystem=no'))
        self.assertIn('was changed since it was installed', self.status_output())
        self.install()
        self.assert_running('one')

    def test_library_may_not_overlap_anything_that_is_removed(self):
        runtime = self.world / 'run'
        link = self.world / 'link'
        self.install()
        for folder in (runtime, runtime / 'cassist', runtime / 'cassist/albums', self.root, self.root / 'versions',
                       self.unit.parent, self.unit.parent / 'music', self.home / '.config', self.world):
            folder.mkdir(parents=True, exist_ok=True)
            link.unlink(missing_ok=True)
            link.symlink_to(folder)
            for library in (folder, link):
                with self.subTest(library):
                    self.refuse('overlaps', lambda: self.install(library=str(library)))
        self.assert_running('one')

    def test_library_may_not_overlap_through_a_bind_mount(self):
        table = self.state / 'mountinfo'
        base = table.read_text()
        for source in (self.root / 'versions', self.world / 'run/cassist', self.home):
            with self.subTest(source):
                escaped = [str(path).replace(' ', '\\040') for path in (source, self.music)]
                table.write_text(f'{base}2 1 0:1 {escaped[0]} {escaped[1]} rw - synthetic none rw\n')
                self.refuse('overlaps', self.install)
        ours = str(self.root / 'versions').replace(' ', '\\040')
        for number, parent in ((3, 2), (3, 1)):  # Stacked on the same folder: only the last one shows.
            table.write_text(f'{base}2 1 0:2 / {escaped[1]} rw - synthetic none rw\n'
                             f'{number} {parent} 0:1 {ours} {escaped[1]} rw - synthetic none rw\n')
            self.refuse('overlaps', self.install)
        # A mount below one that was later covered is not visible either.
        above = str(self.world).replace(' ', '\\040')
        table.write_text(f'{base}2 1 0:2 / {escaped[1]} rw - synthetic none rw\n'
                         f'3 1 0:3 / {above} rw - synthetic none rw\n')
        tool = self.installer()
        self.assertEqual(tool.visible(self.music, tool.mounts()).device, b'0:3')
        table.write_text(f'{base}2 1 0:2 / {escaped[1]} rw - synthetic none rw\n')
        self.install()
        table.write_text('')
        self.refuse('mounted drives could not be read', self.install)

    def test_library_with_the_same_inode_overlaps(self):
        tool, real_stat = self.installer(), os.stat
        same = {str(self.music): str(self.world / 'run')}
        with unittest.mock.patch('os.stat', lambda path, *a, **k: real_stat(same.get(str(path), path), *a, **k)):
            self.assertTrue(tool.within(self.music, self.world / 'run', tool.mounts()))
        self.assertFalse(tool.within(self.music, self.world / 'run', tool.mounts()))

    def test_a_mount_inside_a_managed_folder_blocks_every_change(self):
        self.install()
        self.upgrade_to('two')
        table = self.state / 'mountinfo'
        base = table.read_text()
        for place in (self.root / 'build', self.world / 'run/cassist'):
            table.write_text(f'{base}2 1 0:2 / {str(place).replace(" ", chr(92) + "040")} rw - synthetic none rw\n')
            for name in ('install', 'upgrade', 'rollback', 'uninstall'):
                with self.subTest(place=place, name=name):
                    self.refuse('Something is mounted', self.commands()[name])
        table.write_text(base)
        self.assert_running('two', 'one')

    def test_a_hand_started_player_is_left_alone(self):
        folder = self.world / 'run/cassist'
        folder.mkdir(mode=0o700)
        (folder / 'player.sock').touch()
        fd = os.open(folder, os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.refuse('did not start is running', self.install)
        finally:
            os.close(fd)
        self.install()  # The lock went with its player.
        self.assertIn('RuntimeDirectoryPreserve=yes', self.unit.read_text().splitlines())
        self.installer().uninstall()
        self.assertTrue((folder / 'player.sock').exists())

    def test_a_player_that_cannot_read_its_music_is_not_healthy(self):
        lists = self.state / 'active-list'
        lists.write_text('unsupported_kernel\nError: synthetic\n')
        with self.assertRaisesRegex(Failed, 'cannot read the music folder: .*RestrictSUIDSGID=yes'):
            self.install()
        self.assertFalse(self.unit.exists())
        lists.unlink()
        self.install()
        for error, text in (('unsupported_kernel', 'RestrictSUIDSGID=yes'), ('permission_denied', 'may not read it'),
                            ('library_io', 'reports an error'), ('something_new', 'the player says something_new')):
            lists.write_text(f'{error}\nError: synthetic\n')
            with self.subTest(error):
                self.assertRegex(self.status_output(), f'The player runs, but cannot read the music folder: .*{text}')
        lists.unlink()
        self.assertNotIn('music folder is empty', '\n'.join(self.healthy_output()))
        # No fault of the version: said, and nothing is undone.
        (self.state / 'active-empty').touch()
        self.assertIn('The music folder is empty', '\n'.join(self.healthy_output()))
        self.assertIn('The music folder is empty', '\n'.join(self.upgrade_to('two').output))
        self.assert_running('two', 'one')
        (self.state / 'active-empty').unlink()
        lists.write_text('library_busy\nError: synthetic\n')
        self.assertIn('not known whether it can', '\n'.join(self.upgrade_to('three').output))
        self.assertEqual(self.record()['active']['commit'], self.commits['three'])
        lists.write_text('library_io\nError: synthetic\n')
        tool = self.installer()
        self.assertEqual(tool.music_failure({**self.record()['active'], 'mount': str(self.music)}), '')
        self.assertIn('drive with the music is not there now', tool.output[-1])

    def test_one_error_of_a_waking_drive_undoes_nothing(self):
        self.install()
        lists = self.state / 'active-list'
        for error, calls in (('library_io', 2), ('server_io', 2), ('unsupported_kernel', 1), ('permission_denied', 1)):
            tool, asked = self.installer(), []
            real = tool.run

            def run(argv, *args, **options):
                if argv[1:] == ['player', 'list']:
                    asked.append(1)
                    if len(asked) == 1:
                        return 1, '', f'{error}\nError: synthetic\n'
                return real(argv, *args, **options)
            tool.run = run
            with self.subTest(error):
                failure = tool.music_failure(self.record()['active'], tool.clock() + 30)
                self.assertEqual((bool(failure), len(asked)), (calls == 1, calls))
        self.assertFalse(lists.exists())

    def test_a_file_that_would_keep_the_player_from_starting_is_named(self):
        self.install()
        self.in_force(RestrictSUIDSGID='yes')
        self.drop_in('RestrictSUIDSGID=yes')
        self.assertIn('set RestrictSUIDSGID=yes, which keeps the player from opening music. It will not start the next '
                      'time. Move them away', self.status_output())
        self.refuse('It will not start the next time', lambda: self.upgrade_to('two'), untouched=False)
        self.in_force(RestrictSUIDSGID='no')
        self.drop_in('RestrictSUIDSGID=no')
        self.install()
        self.assertNotIn('will not start', '\n'.join(self.healthy_output()))

    def test_an_install_that_could_never_play_is_repaired(self):
        """As main's tool installed it. Its unit kept the player from opening any music file."""
        lists = self.state / 'active-list'

        def broken(label):
            self.use(label)
            self.install()
            text = self.unit.read_text().replace('LockPersonality=yes\n', 'LockPersonality=yes\nRestrictSUIDSGID=yes\n')
            self.unit.write_text(text)
            (self.state / 'loaded').write_text(text)
            self.edit_record(unit_digest=self.installer().units_digest())
            lists.write_text('unsupported_kernel\nError: synthetic\n')

        def starts(tool):
            """The real player can read music once the setting is gone."""
            real = tool.systemctl

            def systemctl(verb, *args, **options):
                if verb == 'restart' and private_install.BLOCKS_MUSIC not in self.unit.read_text().splitlines():
                    lists.unlink(missing_ok=True)
                return real(verb, *args, **options)
            tool.systemctl = systemctl
            return tool
        for name, label, command in (
                ('install', 'one', lambda: self.install(starts(self.installer()))),
                ('upgrade', 'two', lambda: starts(self.installer()).upgrade())):
            self.load_world('fresh')
            broken('one')
            said = self.status_output()
            self.assertIn('keeps the player from opening any music file (RestrictSUIDSGID=yes). Run upgrade', said)
            self.use(label)
            with self.subTest(name):
                command()
                self.assertNotIn('RestrictSUIDSGID', self.unit.read_text())
                self.assertEqual(self.record()['active']['commit'], self.commits[label])
                self.healthy_output()
        starts(self.installer()).rollback()  # The version from before gets the new unit too.
        self.assert_running('one', 'two')
        # An upgrade that fails for another reason also leaves a player that can play.
        self.load_world('fresh')
        broken('one')
        self.use('unhealthy')
        with self.assertRaisesRegex(Failed, 'was put back and is healthy'):
            starts(self.installer()).upgrade()
        self.assertNotIn('RestrictSUIDSGID', self.unit.read_text())
        self.assert_running('one')

    RELEASE = '2026.12.24.1-preview.1'

    def release_folder(self, version=RELEASE, label='mine', commit='c' * 64, **changes):
        """As release-interface.md describes the unpacked archive, with the stub player."""
        folder = self.world / f'cassist-engine-{version}-linux-arm64'
        folder.mkdir()
        engine, installer = folder / 'cassist-engine', folder / 'install'
        engine.write_text(ENGINE.format(
            label=label, state='stopped', code=0, active=shlex.quote(str(self.state / 'active')),
            held=shlex.quote(str(self.state / 'port-held'))))
        shutil.copy(private_install.__file__, installer)
        for path in (engine, installer):
            path.chmod(0o755)
        for name in private_install.RELEASE_PAPERS:
            (folder / name).write_text('synthetic')
        about = {'schema': 1, 'version': version, 'commit': commit, 'target': 'aarch64-unknown-linux-gnu',
                 'sha256': private_install.digest(engine), 'network_control': False,
                 'installer_sha256': private_install.digest(installer), **changes}
        (folder / 'release.json').write_text(json.dumps({
            name: value for name, value in about.items() if value is not ...}))
        return folder

    def from_release(self, folder, at=None, action=None, **options):
        tool = self.installer(at, action, **options)
        tool.checkout, tool.from_release = str(folder), True
        return tool

    def test_a_release_is_installed_without_git_or_a_compiler(self):
        for name in ('git', 'cargo', 'rustc', 'cc'):
            (self.stubs / name).unlink()
        shutil.rmtree(self.checkout)
        preview = self.release_folder()
        tool = self.install(self.from_release(preview))
        self.assertIn(f'Version {self.RELEASE} is installed and healthy', '\n'.join(tool.output))
        self.assertIn(f'Keep this folder: {preview}', tool.output[-1])
        self.assertIn(f'/blob/{self.RELEASE}/docs/private-install.md', tool.output[-1])
        self.assertFalse((self.state / 'cargo').exists() or (self.root / 'build').exists())
        active = self.record()['active']
        self.assertEqual((active['version'], active['commit'], self.record()['schema']), (self.RELEASE, 'c' * 64, 6))
        self.assertEqual(os.readlink(self.root / 'current'), f'versions/{self.RELEASE}-{"c" * 64}')
        said = '\n'.join(self.healthy_output())
        self.assertIn(f'Active version: {self.RELEASE}, commit {"c" * 64}', said)
        self.assertIn('Nothing to do', '\n'.join(self.install(self.from_release(preview)).output))
        # The stable release of the same commit is another version.
        stable = self.release_folder('2026.12.24.1', label='stable')
        self.from_release(stable).upgrade()
        self.assertEqual(self.record()['active']['version'], '2026.12.24.1')
        self.assertEqual(self.record()['previous']['version'], self.RELEASE)
        self.assertEqual(len(list((self.root / 'versions').iterdir())), 2)
        shutil.rmtree(preview)
        tool = self.from_release(stable)
        tool.rollback()  # Needs only what is stored.
        self.assertIn(f'Went back to version {self.RELEASE}.', '\n'.join(tool.output))
        self.assertIn('# mine', (self.root / 'current/cassist-engine').read_text())
        self.healthy_output()
        self.from_release(stable).uninstall()
        self.assert_removed()

    def test_checkout_and_release_replace_each_other(self):
        self.install()
        self.from_release(self.release_folder()).upgrade()
        self.assertEqual(self.record()['previous'], {**self.record()['previous'], 'version': '',
                                                     'commit': self.commits['one']})
        self.upgrade_to('two')
        self.assertEqual((self.record()['active']['version'], self.record()['previous']['version']), ('', self.RELEASE))
        self.installer().rollback()
        self.assertIn('# mine', (self.root / 'current/cassist-engine').read_text())
        self.healthy_output()

    def test_a_release_that_does_not_fit_is_refused_before_any_change(self):
        damaged = 'release.json in this folder is missing, damaged or incomplete. Download the release again'
        for number, (change, text) in enumerate((
                ({'target': 'x86_64-unknown-linux-gnu'}, 'Download the other archive'),
                ({'sha256': '0' * 64}, 'cassist-engine in this folder is missing, or is not the one of this release'),
                ({'installer_sha256': '0' * 64}, 'install in this folder is missing, or is not the one'),
                ({'installer_sha256': None}, damaged), ({'installer_sha256': ...}, damaged), ({'more': 1}, damaged),
                ({'network_control': 'false'}, damaged), ({'commit': 'c' * 40}, damaged),
                ({'commit': 'C' * 64}, damaged),
                ({'schema': 0}, damaged), ({'schema': True}, damaged), ({'schema': 2}, 'made for a newer installer'),
                *(({'version': version}, damaged) for version in (
                    '2026.12.24', '2026.13.01.1', '2026.02.30.1', '2026.1.9.1', '2026.12.24.0',
                    '2026.12.24.1-preview.0',
                    '2026.12.24.1/../x', '2026.12.24.1\n', '')))):
            folder = (self.odd_release(change, number) if 'version' in change else
                      self.release_folder(f'2026.01.01.{number + 1}', **change))
            with self.subTest(change):
                self.refuse(re.escape(text), lambda: self.install(self.from_release(folder)))
        folder = self.release_folder('2026.02.01.1')
        for harm in (lambda: (folder / 'cassist-engine').write_text('x'), (folder / 'cassist-engine').unlink,
                     lambda: (folder / 'cassist-engine').symlink_to(self.stubs / 'aplay')):
            harm()
            self.refuse('cassist-engine in this folder is missing, or is not', lambda: self.install(
                self.from_release(folder)))
        # A link is refused even if it leads to the right bytes: the archive has none.
        linked = self.release_folder('2026.02.01.2')
        for name in ('cassist-engine', 'install'):
            (linked / name).rename(linked / f'{name}-moved')
            (linked / name).symlink_to(f'{name}-moved')
            self.refuse(f'{name} in this folder is missing, or is not', lambda: self.install(self.from_release(linked)))
            (linked / name).unlink()
            (linked / f'{name}-moved').rename(linked / name)
        self.install(self.from_release(linked))
        self.installer().uninstall()
        (folder / 'release.json').write_text('{')
        self.refuse(damaged, lambda: self.install(self.from_release(folder)))

    def odd_release(self, change, number):
        folder = self.release_folder(f'2026.01.01.{number + 1}')
        path = folder / 'release.json'
        path.write_text(json.dumps({**json.loads(path.read_text()), **change}))
        return folder

    def test_a_c_library_that_is_too_old_is_named(self):
        folder = self.release_folder()
        engine = folder / 'cassist-engine'
        engine.write_text("#!/bin/sh\necho \"$0: /lib/libc.so.6: version 'GLIBC_2.36' not found\" >&2; exit 1\n")
        about = json.loads((folder / 'release.json').read_text())
        (folder / 'release.json').write_text(json.dumps({**about, 'sha256': private_install.digest(engine)}))
        self.refuse('The C library of this system is too old for this release', lambda: self.install(
            self.from_release(folder)))

    def test_an_older_python_is_named_before_anything_else(self):
        for version, refused in (((3, 10, 12), True), ((3, 11, 0), False), ((3, 14, 0), False)):
            output, tool = io.StringIO(), unittest.mock.Mock()
            tool.status.return_value = True
            with self.subTest(version), unittest.mock.patch.object(sys, 'version_info', version), \
                    redirect_stderr(output):
                self.assertEqual(private_install.main(['status'], tool), 2 if refused else 0)
            self.assertEqual('This needs Python 3.11 or newer' in output.getvalue(), refused)
            self.assertEqual(tool.status.called, not refused)
        # An older one must get as far as saying so.
        ast.parse(Path(private_install.__file__).read_text(), feature_version=(3, 8))

    def test_versions_are_those_of_the_release_tools(self):
        with unittest.mock.patch.object(sys, 'path', [str(Path(private_install.__file__).parents[2]), *sys.path]):
            from release.versions import Version
        largest = (1 << 64) - 1
        for parts in ((2026, 1, 9, 1), (2026, 10, 9, 1), (2026, 1, 1, 10), (2026, 9, 30, 12, 3), (2028, 2, 29, 1),
                      (2026, 12, 24, 1, 1), (2026, 12, 24, 100, 25), (2026, 12, 31, largest, largest)):
            text = str(Version(*parts))
            with self.subTest(text):
                self.assertTrue(private_install.valid_version(text))
                name = private_install.stored_name({'version': text, 'commit': 'c' * 64})
                (self.root / 'versions' / name).mkdir(parents=True)
                self.assertEqual([path.name for path in self.installer().stored()], [name])
                shutil.rmtree(self.root)
        self.assertEqual(str(Version(2026, 1, 9, 1)), '2026.01.09.1')
        for text in ('2026.1.9.1', '2026.01.9.1', '2026.13.01.1', '2026.02.29.1', '2026.00.01.1', '2026.01.09.0',
                     '2026.01.09.01', '2026.01.09.1-preview.0', '2026.01.09.1-preview.01', '2026.01.09.1-rc.1',
                     f'2026.01.09.{largest + 1}', '2026.01.09', '2026.01.09.1\n', ' 2026.01.09.1', '2026.01.09.1/x', '',
                     '0000.01.01.1', '\u0662\u0660\u0662\u0666.01.09.1'):
            with self.subTest(text):
                self.assertFalse(private_install.valid_version(text))
                with self.assertRaises(ValueError):
                    Version.parse(text)
        self.install(self.from_release(self.release_folder('2026.01.09.1')))
        self.assertIn('Active version: 2026.01.09.1, commit', '\n'.join(self.healthy_output()))

    def test_a_release_folder_can_be_checked_without_installing(self):
        folder = self.release_folder('2026.01.09.1')

        def check():
            return subprocess.run(
                [sys.executable, str(folder / 'install'), 'check'], capture_output=True, text=True, timeout=LIMIT,
                env={**self.env, 'PATH': os.environ['PATH']})
        about = json.loads((folder / 'release.json').read_text())
        native = private_install.TARGETS.get(os.uname().machine, 'none')
        (folder / 'release.json').write_text(json.dumps({**about, 'target': native}))
        before = self.tree()
        said = check()
        self.assertEqual((said.returncode, said.stderr), (0, ''))
        self.assertIn('Release 2026.01.09.1 is complete and fits this computer: the player starts here.', said.stdout)
        for change, text in (({'target': 'x'}, 'other archive'), ({'installer_sha256': None}, 'incomplete'),
                             ({'sha256': '0' * 64}, 'cassist-engine in this folder'),
                             ({'installer_sha256': '0' * 64}, 'install in this folder'),
                             ({'version': '2026.1.9.1'}, 'incomplete')):
            (folder / 'release.json').write_text(json.dumps({**about, 'target': native, **change}))
            said = check()
            with self.subTest(change):
                self.assertEqual((said.returncode, said.stdout), (2, ''))
                self.assertIn(text, said.stderr)
        self.assertEqual(self.tree(), before)  # Nothing was installed or left behind.
        self.refuse('this is not a release folder', lambda: self.installer().check())

    def test_a_stored_version_with_an_odd_manifest_is_damaged(self):
        self.install()
        self.upgrade_to('two')
        self.save_world('two are there')
        for content in ('[]', 'null', '1', '"x"', '{', '{}'):
            self.load_world('two are there')
            manifest = self.root / 'versions' / self.commits['two'] / 'manifest.json'
            manifest.chmod(0o600)
            manifest.write_text(content)
            with self.subTest(content):
                self.assertIn('missing or damaged', self.status_output())
                self.install()  # Builds it again.
                self.assert_running('two', 'one')
                (self.root / 'versions' / self.commits['one'] / 'manifest.json').write_text(content)
                self.refuse('missing or damaged', lambda: self.installer().rollback())

    def test_status_works_in_a_damaged_release_folder(self):
        self.sounds('ALSA <-> PulseAudio PCM I/O Plugin')
        folder = self.release_folder()
        self.install(self.from_release(folder), allow_sound_server=True)
        (folder / 'release.json').write_text('{')
        tool = self.from_release(folder)
        self.assertTrue(tool.status(), tool.output)
        self.assertIn('see "Sound" in https://github.com/troykelly/cassist/blob/main/docs/private-install.md',
                      '\n'.join(tool.output))

    def test_the_same_version_with_another_player_is_refused(self):
        """There is no such genuine release, and the stored player works."""
        folder = self.release_folder()
        for before in ((), ('one',)):
            with self.subTest(before=before):
                if before:
                    self.install()
                self.install(self.from_release(folder))
                state, tree, pid = self.record(), self.tree(), (self.state / 'pid').read_text()
                calls = (self.state / 'calls').read_text()
                shutil.move(folder, self.world / 'genuine')
                other = self.release_folder(label='other bytes')
                for command in (lambda: self.install(self.from_release(other)),
                                lambda: self.install(self.from_release(other), device='plughw:CARD=Other'),
                                lambda: self.from_release(other).upgrade()):
                    self.refuse('with another player than the one in this folder.*The installed version was not replaced', command)
                self.assertEqual((self.record(), self.tree(), (self.state / 'pid').read_text()), (state, tree, pid))
                self.assertNotIn('restart', (self.state / 'calls').read_text()[len(calls):])
                self.healthy_output()
                # The way out that is named, for the case that the stored one is the wrong one.
                self.from_release(other).uninstall()
                self.install(self.from_release(other))
                self.assertIn('# other bytes', (self.root / 'current/cassist-engine').read_text())
                self.healthy_output()
                self.installer().uninstall()
                shutil.rmtree(other)
                shutil.move(self.world / 'genuine', folder)

    def test_another_player_stored_by_a_run_in_between_is_refused_too(self):
        self.install()
        before = self.record()
        other = self.release_folder(label='other bytes')
        tool, real_locked = self.from_release(other), Installer.locked

        def locked(this):
            stored = self.root / 'versions' / f'{self.RELEASE}-{"c" * 64}'
            stored.mkdir(parents=True)
            (stored / 'cassist-engine').write_text('stored in between')
            (stored / 'manifest.json').write_text(json.dumps({
                'commit': 'c' * 64, 'version': self.RELEASE,
                'sha256': private_install.digest(stored / 'cassist-engine')}))
            return real_locked(this)
        with unittest.mock.patch.object(Installer, 'locked', locked):
            with self.assertRaisesRegex(Refused, 'with another player than the one in this folder'):
                self.install(tool)
        self.assertEqual(self.record(), before)
        self.assertEqual((self.root / 'versions' / f'{self.RELEASE}-{"c" * 64}/cassist-engine').read_text(),
                         'stored in between')
        self.healthy_output()

    def test_a_damaged_version_is_replaced_from_its_release(self):
        folder = self.release_folder()
        self.install(self.from_release(folder))
        name = os.readlink(self.root / 'current')
        engine, manifest = self.root / name / 'cassist-engine', self.root / name / 'manifest.json'
        good = engine.read_bytes()
        for number, harm in enumerate((lambda: engine.write_bytes(good + b'# damaged\n'),
                                       lambda: manifest.write_text('{'))):
            for path in (engine, manifest):
                path.chmod(0o700)
            harm()
            self.save_world(f'damaged {number}')
            probe = self.from_release(folder)
            self.install(probe)
            self.assertEqual(engine.read_bytes(), good)
            self.healthy_output()
            for step, title in enumerate(probe.steps):
                self.load_world(f'damaged {number}')
                pid = self.forked(lambda: self.install(self.from_release(
                    folder, step, lambda: os._exit(9))))
                self.assertEqual(self.finish(pid), 9)
                with self.subTest(title, number=number):
                    self.assertTrue(engine.read_bytes().startswith(good))  # Never gone or cut short.
                    self.install(self.from_release(folder))
                    self.assertEqual(engine.read_bytes(), good)
                    self.healthy_output()

    def test_a_player_that_changes_while_it_is_copied_is_not_stored(self):
        """Checked at first, and other bytes a moment later: only what release.json names is stored."""
        self.install()
        before, steps = self.record(), self.steps_of_a_release()
        copying = steps.index('create version')
        for number, step in enumerate((copying - 1, copying)):  # Before the copy is asked for, and just before it.
            folder = self.release_folder(f'2026.04.01.{number + 1}')
            engine = folder / 'cassist-engine'

            def swap(engine=engine):
                engine.write_text(engine.read_text() + '# swapped\n')
            with self.subTest(steps[step]):
                with self.assertRaisesRegex(Failed, 'does not match the one it was copied from'):
                    self.install(self.from_release(folder, step, swap))
                self.assertIn('# swapped', engine.read_text())
                self.assertEqual({**self.record(), 'unit_digest': None}, {**before, 'unit_digest': None})
                self.assertEqual([path.name for path in (self.root / 'versions').iterdir()], [self.commits['one']])
                self.healthy_output()

    def steps_of_a_release(self):
        self.save_world('before the release')
        tool = self.install(self.from_release(self.release_folder('2026.03.01.1')))
        self.load_world('before the release')
        return tool.steps

    def test_a_link_in_the_place_of_a_file_of_the_release(self):
        folder = self.release_folder()
        for name in ('release.json', *private_install.RELEASE_PAPERS):
            (folder / name).rename(self.world / 'moved')
            for there in (False, True):
                if there:
                    (folder / name).symlink_to(self.world / 'moved')
                with self.subTest(name, link=there):
                    self.refuse(f'{re.escape(name)} in this folder is missing', self.from_release(folder).check)
                    self.refuse(f'{re.escape(name)} in this folder is missing',
                                lambda: self.install(self.from_release(folder)))
            (folder / name).unlink()
            (self.world / 'moved').rename(folder / name)
        self.from_release(folder).check()

    def test_a_player_that_does_not_start_here_is_named(self):
        folder = self.release_folder()
        engine, about = folder / 'cassist-engine', json.loads((folder / 'release.json').read_text())
        good = engine.read_bytes()
        library = b"#!/bin/sh\necho 'error while loading shared libraries: libx.so.1' >&2; exit 127\n"
        for name, content, mode, text in (
                ('not executable', good, 0o644, 'Permission denied'), ('garbage', b'\x00\x01garbage', 0o755, 'does not'),
                ('a missing library', library, 0o755, 'libx.so.1'), ('empty', b'', 0o755, 'does not start'),
                ('says nothing', b'#!/bin/sh\n', 0o755, 'no answer'),
                ('fails', b'#!/bin/sh\necho \'{"schema":2}\'; exit 1\n', 0o755, 'exit 1'),
                ('says something else', b'#!/bin/sh\necho 1\n', 0o755, 'no answer')):
            engine.write_bytes(content)
            engine.chmod(mode)
            (folder / 'release.json').write_text(json.dumps({**about, 'sha256': private_install.digest(engine)}))
            with self.subTest(name):
                self.refuse(f'does not start on this computer: .*{text}' if text not in ('does not', 'does not start')
                            else 'does not start on this computer', self.from_release(folder).check)

    def test_a_release_folder_that_others_can_change_is_named(self):
        folder = self.release_folder()
        for path in (folder, *folder.iterdir()):  # As unpacked, whatever umask this runs with.
            path.chmod(path.stat().st_mode & ~0o022)
        folder.chmod(0o755)
        self.assertNotIn('Warning', '\n'.join(self.install(self.from_release(folder)).output))
        for path, mode in ((folder, 0o777), (folder / 'cassist-engine', 0o775), (folder / 'install', 0o757)):
            path.chmod(mode)
            tool = self.from_release(folder)
            tool.check()
            with self.subTest(path.name):
                self.assertIn(f'Warning: other accounts of this computer may change {path},', '\n'.join(tool.output))
            path.chmod(0o755)

    def test_a_folder_without_release_json_is_not_taken_for_a_checkout(self):
        folder = self.release_folder()
        (folder / 'release.json').unlink()
        shallow = Path('/install')
        for place in (folder / 'install', shallow):
            with self.subTest(place), unittest.mock.patch.object(private_install, '__file__', str(place)):
                with self.assertRaisesRegex(Refused, 'release.json is missing beside this tool'):
                    private_install.home_of_this_tool()
        said = subprocess.run([sys.executable, str(folder / 'install'), 'status'], capture_output=True, text=True,
                              env={**self.env, 'PATH': os.environ['PATH']}, timeout=LIMIT)
        self.assertEqual((said.returncode, said.stdout), (2, ''))
        self.assertIn('this release folder is not complete', said.stderr)

    def test_the_tool_finds_its_own_release(self):
        folder = self.release_folder()
        self.assertEqual(private_install.home_of_this_tool(), Path(private_install.__file__).resolve().parents[2])
        with unittest.mock.patch.object(private_install, '__file__', str(folder / 'install')):
            self.assertEqual(private_install.home_of_this_tool(), private_install.real(folder))
            self.assertTrue(Installer(private_install.home_of_this_tool(), env=self.env).from_release)
        # As the owner runs it: one file, nothing beside it but the release.
        said = subprocess.run([sys.executable, str(folder / 'install'), 'status'], capture_output=True, text=True,
                              env={**self.env, 'PATH': os.environ['PATH']}, timeout=LIMIT)
        self.assertIn('Not installed', said.stdout + said.stderr)

    def test_a_record_from_before_releases_is_still_read(self):
        self.install()
        self.upgrade_to('two')
        record = self.record()
        for name in ('active', 'previous'):
            del record[name]['version']
        (self.root / 'state.json').write_text(json.dumps({**record, 'schema': 4}))
        self.healthy_output()
        self.installer().rollback()
        self.assertEqual((self.record()['schema'], self.record()['active']['version']), (6, ''))
        (self.root / 'state.json').write_text(json.dumps({**record, 'schema': 5}))
        self.refuse('is damaged', lambda: self.installer().status())  # Schema 5 always has it.

    def test_any_clean_commit_can_be_installed(self):
        """Also one that exists only here, on no branch and without any remote."""
        self.assertEqual(self.git('remote') + self.git('for-each-ref', 'refs/remotes'), '')
        (self.checkout / 'engine.sh').write_text(ENGINE.format(
            label='mine', state='stopped', code=0, active=shlex.quote(str(self.state / 'active')),
            held=shlex.quote(str(self.state / 'port-held'))))
        self.refuse('1 uncommitted or untracked file', self.install)
        self.commit_all()
        mine = self.git('rev-parse', 'HEAD').strip()
        self.assertNotIn(mine, self.commits.values())
        self.install()
        self.assertEqual(self.record()['active']['commit'], mine)
        self.assertIn('# mine', (self.root / 'current/cassist-engine').read_text())
        self.upgrade_to('two')
        self.installer().rollback()
        self.assertEqual(self.record()['active']['commit'], mine)
        self.healthy_output()
        self.installer().uninstall()
        self.assert_removed()

    def test_recovery_and_rollback_need_no_git(self):
        self.stopped_during_upgrade()
        shutil.rmtree(self.checkout)
        (self.stubs / 'git').unlink()
        self.save_world('no git')
        for name in ('install', 'upgrade'):  # The new version is refused, but the old one is repaired first.
            self.load_world('no git')
            with self.subTest(name):
                self.refuse('git was not found', self.commands()[name], untouched=False)
                self.assert_running('two', 'one')
        self.load_world('no git')
        self.installer().rollback()
        self.assert_running('two', 'one')
        self.installer().rollback()
        self.assert_running('one', 'two')

    def test_only_the_commit_that_was_checked_is_built(self):
        tool = self.installer()
        read = tool.head

        def move_on():
            commit = read()
            self.use('two')
            return commit
        tool.head = move_on
        self.install(tool)
        self.assertEqual(self.record()['active']['commit'], self.commits['one'])
        self.assertIn('# one', (self.root / 'current/cassist-engine').read_text())

    def test_overlap_is_checked_again_just_before_starting(self):
        table = self.state / 'mountinfo'
        base = table.read_text()
        tool = self.installer()

        def step(name):
            if name == 'systemctl enable':
                ours, music = (str(path).replace(' ', '\\040') for path in (self.root / 'versions', self.music))
                table.write_text(f'{base}2 1 0:1 {ours} {music} rw - synthetic none rw\n')
        tool.step = step
        with self.assertRaisesRegex(Failed, 'overlaps'):
            self.install(tool)
        self.assertFalse((self.state / 'active').exists())
        self.assertNotIn('--user restart', (self.state / 'calls').read_text())

    # Before and after a long build

    def test_blocked_protection_is_found_before_the_build(self):
        self.install()
        words = [word.replace('$$', '$') for word in (self.state / 'rehearsal').read_text().split('\0')[:-1]]
        for line in private_install.SANDBOX:
            self.assertIn(line.replace('%t', str(self.world / 'run')), words)  # systemd-run does not expand it.
            self.assertIn(line, self.unit.read_text().splitlines())
        # The install folder did not exist yet, so the nearest one above it was checked. The
        # check and what stands in for the player are one command, as in the unit.
        self.assertEqual(words[words.index('--') + 1:], [
            '/bin/sh', '-c', private_install.START,
            *private_install.check_words(self.home, self.record()['active'])[1:],
            sys.executable, '-I', '-S', '-c', private_install.PROBE, str(os.stat('/proc/self/ns/net').st_ino)])
        (self.state / 'cargo').unlink()
        for status, reason in ((217, 'user namespace'), (226, 'not weakened'), (73, 'ffmpeg cannot run'),
                               (75, 'may use io_uring'), (79, 'shares the network'),
                               (1, 'nothing is known .*systemd-run: 1')):
            (self.state / 'rehearsal-exit').write_text(str(status))
            with self.subTest(status):
                self.refuse(f'(?si){reason}', lambda: self.upgrade_to('two'))
        (self.state / 'rehearsal-exit').unlink()
        (self.stubs / 'systemd-run').unlink()
        self.refuse('nothing is known .*No such file', lambda: self.upgrade_to('two'))
        self.assertFalse((self.state / 'cargo').exists())
        self.assert_running('one')

    def test_the_check_and_the_player_are_one_command(self):
        """In a user manager, only the first command of a unit gets the separate network."""
        self.install()
        commands = [line for line in self.unit.read_text().splitlines() if line.startswith('Exec')]
        self.assertEqual(len(commands), 1)
        entry = self.record()['active']
        self.assertEqual(command_words(commands[0]), [
            '/bin/sh', '-c', private_install.START, *private_install.check_words(self.root, entry)[1:],
            f'{self.root}/current/cassist-engine', 'player', 'serve', '--library', entry['library'],
            '--device', 'default', '--ffmpeg', entry['ffmpeg'], '--aplay', entry['aplay']])
        self.assertEqual(self.installer().loaded_program(), f'{self.root}/current/cassist-engine')

    def test_an_install_with_a_separate_check_is_still_ours(self):
        """Before, the check was ExecStartPre= and the program of ExecStart= was the player."""
        self.install()
        self.upgrade_to('two')
        text = re.sub(r'(?m)^ExecStart=.*$', lambda _: 'ExecStart=:' + quote(f'{self.root}/current/cassist-engine')
                      + ' player serve', self.unit.read_text())
        self.unit.write_text(text)
        (self.state / 'loaded').write_text(text)
        self.edit_record(unit_digest=private_install.digest(self.unit))
        self.save_world('separate check')
        for name, active, previous in (('install', 'two', 'one'), ('rollback', 'one', 'two')):
            self.load_world('separate check')
            self.assertIn('gets no separate network', '\n'.join(self.healthy_output()))
            self.commands()[name]()
            self.assert_running(active, previous)
        self.load_world('separate check')
        self.installer().uninstall()
        self.assert_removed()

    def test_another_command_in_the_loaded_service_is_foreign(self):
        self.install()
        good = command_words((self.state / 'loaded').read_text())
        engine = good.index(f'{self.root}/current/cassist-engine')
        for words in (['/bin/sh', '-c', 'true'], [*good[:3], 'other-name', *good[4:]],
                      [*good[:engine], '/bin/true', *good[engine + 1:]], ['/bin/true', *good[1:]]):
            (self.state / 'loaded').write_text('ExecStart=:' + ' '.join(map(quote, words)) + '\n')
            self.refuse('is not this install', lambda: self.installer().uninstall())
        (self.state / 'loaded').write_text('[Service]\n')  # It has none.
        self.assertIsNone(self.installer().loaded_program())

    def test_the_player_never_ends_with_an_exit_code_of_the_check(self):
        source = (Path(private_install.__file__).parents[2] / 'engine/src/main.rs').read_text()
        codes = re.findall(r'ExitCode::from\((\w+)\)', source)
        self.assertEqual(sorted(codes), ['1', '2'])
        self.assertNotRegex(source, r'process::exit')
        self.assertFalse({0, 1, 2} & set(private_install.CHECK_FAILURES))

    def test_a_blocked_first_install_leaves_nothing(self):
        (self.state / 'rehearsal-exit').write_text('217')
        self.refuse('so nothing was changed', self.install)
        self.assert_removed()

    def limit_namespaces(self, name, value):
        path = self.state / 'kernel' / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f'{value}\n')

    def test_the_owner_is_told_what_to_choose_where_it_is_not_possible(self):
        apparmor = 'kernel/apparmor_restrict_unprivileged_userns'
        choices = 'not possible on this machine as it is. The owner can choose .* administrator'
        (self.state / 'rehearsal-exit').write_text('226')
        self.limit_namespaces(apparmor, 1)
        self.refuse(f'AppArmor limits user namespaces on this machine.*{choices}', self.install)
        guide = (Path(private_install.__file__).parents[2] / 'docs/private-install.md').read_text()
        self.assertIn('## Where the install is not possible', guide)  # Named in the message.
        # An administrator allowed it for systemd: only the test decides.
        (self.state / 'rehearsal-exit').unlink()
        self.install()
        self.assert_running('one')
        # And if a system upgrade brings the limit later.
        (self.state / 'active').unlink()
        (self.state / 'check-exit').write_text('226')
        self.assertRegex(self.status_output(), f'not running: .*AppArmor limits.*{choices}')

    def test_only_the_true_cause_is_named(self):
        limits = (('kernel/apparmor_restrict_unprivileged_userns', 1, 'AppArmor limits'),
                  ('kernel/unprivileged_userns_clone', 0, 'turned off for ordinary accounts'),
                  ('user/max_user_namespaces', 0, 'User namespaces are turned off on this machine'),
                  ('user/max_net_namespaces', 0, 'Network namespaces are turned off'))
        for limit in (None, *limits):
            shutil.rmtree(self.state / 'kernel', ignore_errors=True)
            for name, value, _ in limits:  # The others are there, but do not limit anything.
                self.limit_namespaces(name, value if limit and name == limit[0] else 1 - value)
            for code in private_install.CHECK_FAILURES:
                (self.state / 'rehearsal-exit').write_text(str(code))
                with self.subTest(limit=limit, code=code):
                    problem, = self.refuse('so nothing was changed', self.install)
                    self.assertNotIn('{', problem)
                    named = limit and code in private_install.NEED_NAMESPACES
                    for _, _, text in limits:
                        self.assertEqual(text in problem, bool(named and text == limit[2]))
                    self.assertEqual('AppArmor' in problem, bool(named and limit == limits[0]))
                    self.assertEqual('The owner can choose' in problem, bool(named))
                    self.assertEqual('cause is not known' in problem,
                                     code in private_install.NOT_PROTECTED and not named)

    @unittest.skipIf(os.geteuid() == 0, 'root can write everywhere')
    def test_protection_is_only_tested_on_folders_that_are_writable(self):
        self.home.chmod(0o500)
        try:
            self.refuse('You cannot write to', self.install)
        finally:
            self.home.chmod(0o755)
        self.assertFalse((self.state / 'rehearsal').exists())

    def test_the_io_uring_probe(self):
        """Runs the probe for real, alone and with a filter like the service's."""
        try:
            seccomp = ctypes.CDLL('libseccomp.so.2')
        except OSError:
            self.skipTest('needs libseccomp')
        filtered = (
            'import ctypes, sys; s = ctypes.CDLL("libseccomp.so.2"); s.seccomp_init.restype = ctypes.c_void_p; '
            'c = ctypes.c_void_p(s.seccomp_init(ctypes.c_uint32(0x7fff0000))); '
            '[s.seccomp_rule_add_exact(c, ctypes.c_uint32(0x00050000 + int(sys.argv[1])), '
            's.seccomp_syscall_resolve_name(n.encode()), 0) for n in sys.argv[2:]]; '
            'assert s.seccomp_load(c) == 0; exec(' + repr(private_install.PROBE) + ')')

        def probe(*words):
            return subprocess.run([sys.executable, '-I', '-S', '-c', *words], env={}, timeout=LIMIT).returncode
        if seccomp.seccomp_syscall_resolve_name(b'io_uring_setup') < 0:
            self.skipTest('libseccomp does not know io_uring')
        # Asked separately, so that a broken probe fails here instead of skipping its own test.
        call = ctypes.CDLL(None, use_errno=True).syscall
        if call(425, 1, None) < 0 and ctypes.get_errno() in (errno.EPERM, errno.EACCES, errno.ENOSYS):
            self.skipTest('this kernel or container already blocks io_uring')
        self.assertEqual(probe(private_install.PROBE), 75)
        for error in (errno.EPERM, errno.ENOSYS):
            # 86: here, outside the service, the next attempt is what succeeds.
            self.assertEqual(probe(filtered, str(error), *private_install.IO_URING), 86)

    def test_a_build_that_does_not_start_is_not_kept(self):
        self.install()
        with self.assertRaises(Failed):
            self.upgrade_to('unhealthy')
        self.assertEqual([path.name for path in (self.root / 'versions').iterdir()], [self.commits['one']])
        # A failed rebuild of the active version keeps its folder.
        binary = self.root / 'versions' / self.commits['one'] / 'cassist-engine'
        binary.chmod(0o700)
        binary.write_text('damaged')
        (self.state / 'fail-restart').touch()
        self.use('one')
        with self.assertRaises(Failed):
            self.install()
        self.assertTrue(binary.exists())

    def test_a_small_machine_is_warned_before_the_build(self):
        (self.state / 'meminfo').write_text('MemAvailable: 200000 kB\nSwapFree: 100000 kB\n')
        tool = self.installer()
        tool.build_disk = 1 << 60
        text = '\n'.join(self.install(tool).output)
        self.assertLess(text.index('of disk space is free'), text.index('Building'))
        self.assertLess(text.index('0.3 GB of memory and swap'), text.index('Building'))
        self.assertNotIn('Warning', '\n'.join(self.upgrade_with_room('two').output))

    def upgrade_with_room(self, label):
        (self.state / 'meminfo').write_text('MemAvailable: 8000000 kB\nSwapFree: 0 kB\n')
        return self.upgrade_to(label)

    def sound_group(self, shell=(29,), manager='Gid:\t1000 1000 1000 1000\nGroups:\t24 1000', mode=0o660, owner=0,
                    acl=None, pid='77'):
        """A sound card of group 29, as on Debian. shell, manager: the groups of the owner's shell and systemd."""
        card = self.state / 'snd/pcmC0D0p'
        card.parent.mkdir(exist_ok=True)
        card.touch()
        process = self.state / 'proc/77'
        process.mkdir(parents=True, exist_ok=True)
        (process / 'status').write_text(f'Name:\tsystemd\n{manager}\n')
        real_stat = os.stat

        def look(path, *words, **more):
            info = real_stat(path, *words, **more)
            if str(path) != str(card):
                return info
            return types.SimpleNamespace(st_mode=stat.S_IFCHR | mode, st_uid=owner, st_gid=29)

        def attribute(path, name, *words, **more):
            if acl is None:
                raise OSError(errno.ENODATA, 'No data available')
            return struct.pack('<I', 2) + b''.join(struct.pack('<HHI', *entry) for entry in acl)
        with contextlib.ExitStack() as stack:
            for target, name, value in ((os, 'stat', look), (os, 'getxattr', attribute),
                                        (os, 'getgroups', lambda: [1000, *shell]), (os, 'getegid', lambda: 1000)):
                stack.enter_context(unittest.mock.patch.object(target, name, value))
            self.undo_sound = stack.pop_all().close
        self.addCleanup(self.undo_sound)
        real_installer = self.installer

        def installer(*words, **more):
            tool = real_installer(*words, **more)
            run = tool.run
            asked = ['systemctl', 'show', '--property=MainPID', '--value', 'user@1000.service']
            tool.run = lambda argv, *rest, **options: (
                ((0, f'{pid}\n', '') if pid else (1, '', 'x')) if list(argv) == asked else run(argv, *rest, **options))
            return tool
        self.installer = installer

    def test_a_sound_card_that_the_player_may_not_use_yet(self):
        """The owner has just joined its group. The shell has it, but systemd, and so the player, does not."""
        self.install(device='plughw:0')  # Installed before.
        self.sound_group()
        self.refuse('only since a short time.*Restart the computer, then run this again',
                    lambda: self.install(device='plughw:0'))
        self.use('two')
        self.refuse('Restart the computer', lambda: self.installer().upgrade())
        self.replace_answer({'state': 'failed', 'error': 'output_failed'})
        said = self.status_output()
        self.assertIn('Restart the computer.', said)
        for wrong in ('Usually only one program', 'works with aplay in a terminal'):
            self.assertNotIn(wrong, said)

    def test_no_wrong_alarm_about_the_rights_for_a_sound_card(self):
        for name, options in (
                ('systemd has the group', {'manager': 'Gid:\t1000 1000 1000 1000\nGroups:\t24 29'}),
                ('as its first group', {'manager': 'Gid:\t29 29 29 29\nGroups:\t24'}),
                ('the shell does not have it', {'shell': ()}), ('open to all', {'mode': 0o666}),
                ('not for the group', {'mode': 0o600}), ('own card', {'owner': 1000}),
                ('allowed as a person', {'acl': ((1, 6, 0xffffffff), (2, 6, 1000))}),
                ('systemd does not say', {'pid': ''}), ('no process', {'pid': '0'}), ('odd answer', {'pid': 'x'}),
                ('no groups are shown', {'manager': 'Name:\tx'})):
            with self.subTest(name):
                installer = self.installer
                self.sound_group(**options)
                self.assertFalse(self.installer().card_is_new())
                self.undo_sound()
                self.installer = installer
        self.sound_group(acl=((2, 4, 1000), (2, 6, 1001)))  # Only reading, and another person.
        self.assertTrue(self.installer().card_is_new())

    def test_failed_sound_is_explained(self):
        self.install()
        self.replace_answer({'state': 'failed', 'error': 'output_failed'})
        text = self.status_output()
        self.assertIn('last playback failed', text)
        self.assertIn('works with aplay in a terminal', text)

    def test_a_reaped_child_is_never_signalled_again(self):
        pid = self.forked(lambda: None)
        self.assertEqual(self.finish(pid), 0)
        with unittest.mock.patch('os.pidfd_open', side_effect=AssertionError), \
                unittest.mock.patch('signal.pidfd_send_signal', side_effect=AssertionError):
            self.assertIsNone(self.finish(pid, 0))

    # Awkward paths

    def test_quoting(self):
        self.assertEqual(quote('a b'), '"a b"')
        self.assertEqual(quote('%h $HOME ${X} \' ; é'), '"%%h $HOME ${X} \' ; é"')
        self.assertEqual(quote('q" b\\ n\n t\t d\x7f'), '"q\\" b\\\\ n\\x0a t\\x09 d\\x7f"')
        for value in ('nul\0', os.fsdecode(b'\xff'), '\ufffe', '\ufdd0'):
            with self.subTest(ascii(value)), self.assertRaises(ValueError):
                quote(value)

    def test_awkward_library_and_tool_paths(self):
        library = self.world / 'a %h "b" \'c\' \\d $HOME'
        library.mkdir()
        ffmpeg = library.with_name('ff "mpeg" %n\nExecStart=x')
        shutil.copy2(self.stubs / 'ffmpeg', ffmpeg)
        self.install(library=str(library), ffmpeg=str(ffmpeg))
        self.assert_running('one')
        lines = [line for line in self.unit.read_text().splitlines() if line.startswith('ExecStart=')]
        self.assertEqual(len(lines), 1)
        self.assertTrue(lines[0].startswith('ExecStart=:/bin/sh -c "'))
        self.assertIn('ReadOnlyPaths=' + quote(f'-{library}'), self.unit.read_text().splitlines())
        words = command_words(lines[0])
        self.assertEqual((words[words.index('--library') + 1], words[words.index('--ffmpeg') + 1]),
                         (str(library), str(ffmpeg)))

    def test_unrepresentable_paths_are_refused(self):
        self.refuse('not valid UTF-8', lambda: self.install(library=os.fsdecode(b'/music/\xff')))
        library = self.world / 'music\nReadWritePaths=x'
        library.mkdir()
        self.refuse('line break', lambda: self.install(library=str(library)))
        for name in ('with"quote', "with'quote", 'back\\slash', 'new\nline'):
            with self.subTest(name):
                env = {**self.env, 'XDG_DATA_HOME': str(self.world / name)}
                self.refuse('cannot start a program', lambda: self.install(self.installer(env=env)))

    # Interruption and concurrency

    def forked(self, call):
        """Run call in a child process; returns its pid. Exit 0 means it returned."""
        pid = os.fork()
        if pid == 0:
            code = 1
            try:
                call()
                code = 0
            finally:
                os._exit(code)
        # Opened before anything can reap the child, so it can never name another process.
        self.children[pid] = os.pidfd_open(pid)
        self.addCleanup(self.finish, pid, 0)
        return pid

    def finish(self, pid, limit=LIMIT):
        """Reap a forked child, ending it at the limit; returns its exit code, or None if already reaped."""
        fd = self.children.pop(pid, None)
        if fd is None:
            return None
        try:
            waiting = select.poll()
            waiting.register(fd, select.POLLIN)
            if not waiting.poll(limit * 1000):
                signal.pidfd_send_signal(fd, signal.SIGKILL)
            return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
        finally:
            os.close(fd)

    def read_within(self, fd):
        waiting = select.poll()
        waiting.register(fd, select.POLLIN)
        self.assertTrue(waiting.poll(LIMIT * 1000), 'nothing arrived in time')
        return os.read(fd, 100)

    def each_step(self, before, command, check, settled):
        """Interrupt command at each step, by signal and by sudden death, then repeat it."""
        self.load_world(before)
        probe = self.installer()
        command(probe)
        self.assertGreater(len(probe.steps), 5)

        def interrupt():
            raise Interrupted

        for index, name in enumerate(probe.steps):
            for kind in ('signal', 'kill'):
                with self.subTest(step=f'{index} {name}', kind=kind):
                    self.load_world(before)
                    if kind == 'signal':
                        with self.assertRaises(Interrupted):
                            command(self.installer(index, interrupt))
                        settled()
                    else:
                        pid = self.forked(lambda: command(self.installer(index, lambda: os._exit(9))))
                        self.assertEqual(self.finish(pid), 9)
                    self.assert_music()
                    command(self.installer())
                    check()
                    self.assertFalse((self.root / 'build').exists())
                    self.assertEqual([path for path in self.tree() if path.endswith('.tmp')], [])

    def test_interrupted_install(self):
        def settled():
            if (self.root / 'state.json').exists() and self.record()['active']:
                self.assert_running('one')
            else:
                self.assertFalse(self.unit.exists() or (self.state / 'active').exists())

        def check():
            self.assert_running('one')
            self.assert_command('one')
        self.each_step('fresh', self.install, check, settled)

    def test_interrupted_upgrade(self):
        self.install()
        self.use('two')
        self.save_world('upgrade')

        def settled():
            done = self.record()['active']['commit'] == self.commits['two']
            self.assert_running(*(('two', 'one') if done else ('one',)))
        self.each_step('upgrade', lambda tool: tool.upgrade(), lambda: self.assert_running('two', 'one'), settled)

    def test_interrupted_rollback(self):
        self.install()
        self.upgrade_to('two')
        self.save_world('rollback')

        def rollback(tool):
            # Repeating a finished rollback would undo it, as documented.
            if self.record()['active']['commit'] == self.commits['two']:
                tool.rollback()

        def settled():
            done = self.record()['active']['commit'] == self.commits['one']
            self.assert_running(*(('one', 'two') if done else ('two', 'one')))
        self.each_step('rollback', rollback, lambda: self.assert_running('one', 'two'), settled)

    def test_interrupted_uninstall(self):
        self.install()
        self.save_world('uninstall')
        self.each_step('uninstall', lambda tool: tool.uninstall(), self.assert_removed, lambda: None)

    def test_install_finishes_an_interrupted_uninstall_first(self):
        self.install()
        probe = self.installer()
        self.save_world('half-uninstalled')
        probe.uninstall()
        self.load_world('half-uninstalled')
        pid = self.forked(lambda: self.installer(probe.steps.index('remove current'),
                                                 lambda: os._exit(9)).uninstall())
        self.assertEqual(self.finish(pid), 9)
        self.refuse('not installed', lambda: self.installer().upgrade())
        self.install()
        self.assert_running('one')

    def test_concurrent_runs(self):
        waiting, release = os.pipe(), os.pipe()

        def hold():
            os.write(waiting[1], b'x')
            os.close(release[1])
            os.read(release[0], 1)
        pid = self.forked(lambda: self.install(self.installer(3, hold)))
        try:
            os.close(waiting[1])
            self.assertEqual(self.read_within(waiting[0]), b'x')
            for call in (self.install, lambda: self.installer().uninstall()):
                self.refuse('Another run', call)
        finally:
            os.close(release[1])
            code = self.finish(pid)
            os.close(waiting[0])
            os.close(release[0])
        self.assertEqual(code, 0)
        self.assert_running('one')

    def test_a_change_made_during_preflight_is_noticed(self):
        self.install()
        self.use('two')
        tool = self.installer()
        check = tool.preflight

        def preflight(*args, **options):
            check(*args, **options)
            self.installer().upgrade()
        tool.preflight = preflight
        self.refuse('Another run changed', tool.upgrade, untouched=False)
        self.assert_running('two', 'one')

    def test_orphaned_build_keeps_the_lock(self):
        (self.state / 'slow-cargo').touch()
        ends = {}
        for name in ('started', 'gate'):
            os.mkfifo(self.state / name)
            # Both ways, so that neither opening nor writing can block here.
            ends[name] = os.open(self.state / name, os.O_RDWR | os.O_NONBLOCK)
        try:
            pid = self.forked(self.install)
            self.assertEqual(self.read_within(ends['started']), b'\n')
            os.kill(pid, signal.SIGKILL)
            self.assertEqual(self.finish(pid), -signal.SIGKILL)
            (self.state / 'slow-cargo').unlink()
            self.refuse('Another run', self.install)
            os.write(ends['gate'], b'go\n')
            os.close(ends.pop('gate'))  # Ends the stub's input.
            self.wait_for_lock()
        finally:
            for fd in ends.values():
                os.close(fd)
            self.end_processes()
        for name in ('started', 'gate'):
            (self.state / name).unlink()
        self.install()
        self.assert_running('one')

    def wait_for_lock(self):
        fd = os.open(self.root / 'lock', os.O_RDWR)
        deadline = time.monotonic() + LIMIT / 2
        try:
            while True:
                try:
                    return fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    self.assertLess(time.monotonic(), deadline, 'the lock is still held')
                    time.sleep(0.01)
        finally:
            os.close(fd)

    def test_a_process_left_by_cargo_is_ended(self):
        (self.state / 'leave-process').touch()
        self.install()
        left = Path('/proc') / (self.state / 'left').read_text().strip() / 'stat'
        self.wait_for_lock()  # Gives up long before the process would end by itself.
        try:
            self.assertEqual(left.read_text().rsplit(')', 1)[1].split()[0], 'Z')
        except FileNotFoundError:
            pass
        self.assert_running('one')

    def test_more_signals_do_not_stop_the_old_version_being_put_back(self):
        self.install()
        self.use('unhealthy')
        restarts, errors = [], io.StringIO()

        def again():
            restarts.append(1)
            if len(restarts) == 2:  # The first was the new version.
                for number in private_install.SIGNALS:
                    os.kill(os.getpid(), number)
        with redirect_stdout(io.StringIO()), redirect_stderr(errors):
            self.assertEqual(private_install.main(['upgrade'], self.at('systemctl restart', again)), 1)
        self.assertEqual(len(restarts), 2)
        self.assertIn('was put back and is healthy', errors.getvalue())
        self.assert_running('one')

    def test_command_line_exit_codes_and_a_real_signal(self):
        def main(*argv, tool=None):
            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                return private_install.main(list(argv), tool or self.installer())
        arguments = ['install', '--library', str(self.music), '--device', 'default']
        self.assertEqual(main('status'), 1)
        self.assertEqual(main('upgrade'), 2)
        self.assertEqual(main(*arguments), 0)
        self.assertEqual(main('status'), 0)
        self.use('two')
        probe = self.installer()
        self.save_world('signal')
        probe.upgrade()
        self.load_world('signal')
        tool = self.installer(probe.steps.index('check health'), lambda: os.kill(os.getpid(), signal.SIGTERM))
        self.assertEqual(main('upgrade', tool=tool), 130)
        self.assert_running('one')
        self.use('unhealthy')
        self.assertEqual(main('upgrade'), 1)
        self.assert_running('one')


EXECUTOR = Path('/usr/lib/systemd/systemd-executor')
# Starts systemd's program in a place of its own, after preparing the folders.
START = '''
import os, socket, subprocess, sys
here, home, run = sys.argv[1], os.environ["HOME"], os.environ["XDG_RUNTIME_DIR"]
root = home + "/.local/share/cassist-private-player"
for path in (root, home + "/Music/sub", home + "/.local/state/cassist-player", home + "/.ssh", home + "/Other",
             run + "/pulse",
             home + "/.local/share/keyrings",
             "/home/other"):
    os.makedirs(path, exist_ok=True)
with open(home + "/shows-open-files", "w") as stream:
    stream.write('#!/bin/sh\\nls -l /proc/self/fd > "$XDG_RUNTIME_DIR/cassist/seen-$1"\\n')
os.chmod(home + "/shows-open-files", 0o755)
os.chmod(run, 0o700)
os.chmod(run + "/pulse", 0o755)
others = []
os.mkdir("/run/podman")
os.mkdir(run + "/systemd")
for path in ("/run/docker.sock", "/run/podman/podman.sock", "/run/system-bus", "/tmp/tmux", "/var/tmp/other",
             "/dev/shm/other", "\\0cassist-test"):
    others.append(socket.socket(socket.AF_UNIX))
    others[-1].bind(path)
    others[-1].listen()
for path in (run + "/pulse/native", run + "/pipewire-0", run + "/bus", run + "/systemd/private"):
    others.append(socket.socket(socket.AF_UNIX))
    others[-1].bind(path)
    others[-1].listen()
network = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM)  # Where systemd keeps the service's network.
passed = [end.fileno() for end in network]
with open(here + "/settings", "r+") as stream:
    text = stream.read().replace("@NETWORK@", "%d %d" % tuple(passed))
    stream.seek(0)
    stream.write(text)
import threading
threading.Timer(0.5, lambda: open("/dev/snd/pcmC1D0p", "x").close()).start()  # A sound card that is plugged in later.
if os.path.exists(here + "/no-state"):
    os.removedirs(home + "/.local/state/cassist-player")  # Before the first "lan on", ~/.local/state is missing too.
if os.path.exists(here + "/watch"):
    exec(open(here + "/watch").read())
for _ in range(int(sys.argv[3])):  # On the same network store, as for the commands of one unit.
    open(here + "/output", "w").close()
    settings = os.open(here + "/settings", os.O_RDONLY)
    code = subprocess.run([sys.argv[2], "--deserialize", str(settings), "--log-target=console"],
                          pass_fds=[settings, *passed], stdin=subprocess.DEVNULL).returncode
open(here + "/ended", "w").close()  # Without this, systemd's program was not run to its end.
os._exit(code)
'''
WITH_PORT = '''
import os, socket, sys
ours, _ = socket.socketpair()
os.dup2(ours.fileno(), 3)
os.set_inheritable(3, True)
os.execv(sys.argv[1], sys.argv[1:])
'''
LAUNCHER = Path(__file__).with_name('launcher_stand_in.py').read_text()
# Asks the tool, from outside, what the running service lacks and what it still sees.
WATCH = '''
import json, shutil, time
from pathlib import Path
sys.path.insert(0, here)
import private_install
settings = os.open(here + "/settings", os.O_RDONLY)
service = subprocess.Popen([sys.argv[2], "--deserialize", str(settings), "--log-target=console"],
                           pass_fds=[settings, *passed], stdin=subprocess.DEVNULL)
tool = private_install.Installer("/")
tool.service = lambda: {"MainPID": str(service.pid)}
entry = {"sound": "any"}
answers = []
try:
    until = time.monotonic() + 30
    while not os.path.getsize(here + "/output") and time.monotonic() < until:
        if service.poll() is not None:
            sys.exit("The service ended before it could be watched, with %d." % service.returncode)
        time.sleep(0.01)
    answers += [tool.running_weakness(), tool.stale_sound(entry)]
    os.unlink(run + "/pipewire-0")
    answers.append(tool.stale_sound(entry))
    others.append(socket.socket(socket.AF_UNIX))
    others[-1].bind(run + "/pipewire-0")
    answers.append(tool.stale_sound(entry))
    shutil.rmtree(run + "/pulse")
    os.mkdir(run + "/pulse")
    answers.append(tool.stale_sound(entry))
finally:
    service.kill()
    service.wait()
answers += [tool.running_weakness(), tool.stale_sound(entry)]
with open(here + "/output", "a") as stream:
    stream.write(json.dumps(answers))
sys.stdout.flush()
open(here + "/ended", "w").close()
os._exit(0)
'''
# Runs as the service: reports what it can do there.
INSIDE = '''
import ctypes, errno, json, os, socket, time
home, run = os.environ["HOME"], os.environ["XDG_RUNTIME_DIR"]
def attempt(call):
    try:
        call()
        return "ok"
    except OSError as error:
        return errno.errorcode[error.errno]
def create(folder):
    return attempt(lambda: open(folder + "/new", "x").close())
def connect(path):
    return attempt(lambda: socket.socket(socket.AF_UNIX).connect(path))
def listen():
    server = socket.socket(socket.AF_UNIX)
    server.bind(run + "/cassist/player.sock")
    server.listen()
    socket.socket(socket.AF_UNIX).connect(run + "/cassist/player.sock")
def shared():
    library = ctypes.CDLL(None, use_errno=True)
    if library.shmget(0, 1, 0o600) < 0:
        raise OSError(ctypes.get_errno(), "")
def later():
    until = time.monotonic() + 20
    while not os.path.exists("/dev/snd/pcmC1D0p") and time.monotonic() < until:
        time.sleep(0.02)
    return os.path.exists("/dev/snd/pcmC1D0p")
print(json.dumps({
    "write": {name: create(path) for name, path in {
        "home": home, "install": home + "/.local/share/cassist-private-player", "music": home + "/Music",
        "run": run, "own": run + "/cassist", "tmp": "/tmp", "usr": "/usr"}.items()},
    "pulse mode": attempt(lambda: os.chmod(run + "/pulse", 0o700)), "pulse": connect(run + "/pulse/native"),
    "pipewire": connect(run + "/pipewire-0"), "own socket": attempt(listen),
    "bus": connect(run + "/bus"), "systemd": connect(run + "/systemd/private"),
    "docker": connect("/run/docker.sock"), "podman": connect("/run/podman/podman.sock"),
    "system bus": connect("/run/system-bus"), "tmux": connect("/tmp/tmux"), "no file": connect("\\0cassist-test"),
    "shared memory folder": connect("/dev/shm/other"), "devices": sorted(os.listdir("/dev")),
    "shared memory": attempt(shared), "run": os.listdir("/run"), "random": len(open("/dev/urandom", "rb").read(4)),
    "null": attempt(lambda: open("/dev/null", "w").write("x")), "card": sorted(os.listdir("/dev/snd")),
    "card opens": attempt(lambda: open("/dev/snd/pcmC0D0p", "r+b", 0).write(b"x")), "later card": later(),
    "temporary files": sorted(os.listdir("/var/tmp")),
    "in the runtime folder": sorted(os.listdir(run)),
    "runtime folder accepted by the player": os.stat(run).st_uid == os.getuid() and not os.stat(run).st_mode & 0o022,
    "network": attempt(lambda: socket.socket(socket.AF_INET)), "read": attempt(lambda: os.listdir(home + "/Music"))}))
'''


class RealProtectionTest(unittest.TestCase):
    """Runs our service's settings and check through the real program that systemd uses to start services.

    It gets an empty /home and /run/user of its own, so it touches no real ones. The
    settings are read from our unit text here, not by systemd itself, so this does
    not cover how systemd reads a unit, starts, stops or restarts one.
    """

    @classmethod
    def setUpClass(cls):
        def answer(*words):
            try:
                return subprocess.run(words, capture_output=True, text=True, timeout=LIMIT)
            except OSError:
                return subprocess.CompletedProcess(words, 127, '', '')
        # The program's input format is private to each systemd version.
        if not re.match(r'systemd 257\b', answer(str(EXECUTOR), '--version').stdout):
            raise unittest.SkipTest('NOT COVERED: the real protection needs systemd-executor 257')
        try:
            cls.seccomp = ctypes.CDLL('libseccomp.so.2')
        except OSError:
            raise unittest.SkipTest('NOT COVERED: the real protection needs libseccomp') from None
        if answer('bwrap', '--ro-bind', '/', '/', '--tmpfs', '/home', '--unshare-user', 'true').returncode:
            raise unittest.SkipTest('NOT COVERED: the real protection needs bwrap and user namespaces')
        cls.groups, group = {}, None
        for line in answer('systemd-analyze', 'syscall-filter').stdout.splitlines():
            if line.startswith('@'):
                group = cls.groups.setdefault(line.strip(), [])
            elif group is not None and line.strip() and not line.strip().startswith('#'):
                group.append(line.strip())
        if '@system-service' not in cls.groups:
            raise unittest.SkipTest('NOT COVERED: the real protection needs systemd-analyze')

    def calls(self, words):
        return {call for word in words for call in (
            self.calls(self.groups[word]) if word.startswith('@') else (word,))}

    def context(self, settings):
        """Our [Service] settings as the program's input. An unknown one fails, so that none is left out silently."""
        same = {'NoNewPrivileges': 'no-new-privileges', 'ProtectSystem': 'protect-system',
                'ProtectHome': 'protect-home', 'LockPersonality': 'lock-personality', 'UMask': 'umask',
                'RestrictSUIDSGID': 'restrict-suid-sgid', 'RuntimeDirectoryPreserve': 'runtime-directory-preserve-mode'}
        fixed = {('PrivateUsers', 'yes'): ['private-users=self'],
                 ('RestrictNamespaces', 'yes'): ['restrict-namespaces=0'],
                 ('PrivateNetwork', 'yes'): ['private-network=yes'],
                 ('RestrictAddressFamilies', 'AF_UNIX'): ['address-families=1', 'address-families-allow-list=yes'],
                 ('SystemCallArchitectures', 'native'): ['syscall-archs=0'],
                 ('SystemCallErrorNumber', 'EPERM'): ['syscall-errno=1'], ('LimitCORE', '0'): ['limit-CORE=0'],
                 ('RuntimeDirectory', 'cassist'): ['directories-RuntimeDirectory=0700 cassist:no:no']}
        elsewhere = {'Type', 'ExecStart', 'Restart', 'RestartSec', 'TimeoutStartSec', 'TimeoutStopSec',
                     'KillMode', 'RuntimeDirectoryMode', 'TasksMax'}  # For the manager, or used above.
        lines, allowed = [], None
        for name, value in settings:
            if name in same:
                lines.append(f'{same[name]}={value}')
            elif name in ('ReadOnlyPaths', 'ReadWritePaths'):
                kind = 'read-only-paths' if name == 'ReadOnlyPaths' else 'read-write-paths'
                lines += [f'{kind}={word}' for word in shlex.split(value.replace('%%', '%'))]
            elif name in ('TemporaryFileSystem', 'BindPaths', 'BindReadOnlyPaths'):
                value = value.replace('%t', f'/run/user/{os.getuid()}')
                kind = {'BindPaths': 'bind-path', 'BindReadOnlyPaths': 'bind-read-only-path'}.get(name)
                for word in shlex.split(value):
                    pair = word if ':' in word else f'{word}:{word.lstrip("-")}'
                    lines.append(f'{kind}={pair}:rbind' if kind else f'temporary-filesystems={word}')
            elif name == 'SystemCallFilter':
                if value.startswith('~'):
                    allowed -= self.calls(value[1:].split())  # Fails if it comes first.
                else:
                    allowed = (allowed or self.calls(['@default'])) | self.calls(value.split())
            elif name not in elsewhere:
                lines += fixed[name, value]
        numbers = {self.seccomp.seccomp_syscall_resolve_name(call.encode()) for call in allowed} - {-1}
        return [*lines, 'syscall-allow-list=yes', *(f'syscall-filter={number} -1' for number in sorted(numbers))]

    def start(self, *words, change=lambda settings: settings, network=True, times=1, sound='any', watch='', check=True,
              lan=False, key=False, port=False, name='', drive='', music='', mount='', place='', home='/home/player',
              disk=False):
        """Run the unit's own command with other words in place of the player. Returns the last exit code and output.

        If systemd's program was not run to its end, that is a failure, never an exit code. It shows no more than
        that: a failure of that program itself, such as 226, looks like one of the service.
        """
        run = f'/run/user/{os.getuid()}'
        root = Path(home, '.local/share/cassist-private-player')
        entry = {'commit': 'a' * 40, 'library': music or f'{home}/Music', 'mount': mount, 'place': place,
                 'device': 'default',
                 'sound': sound, 'ffmpeg': '/bin/true', 'aplay': '/bin/true'}
        entry['lan'] = {'address': '192.168.1.20', 'port': 8443, 'state': f'{home}/.local/state/cassist-player'
                        } if lan else None
        entry['key'] = f'{home}/.local/state/cassist-player' if key else None
        if port:
            entry['ffmpeg'] = entry['aplay'] = f'{home}/shows-open-files'
        engine = root / 'current/cassist-engine'
        text = unit_text(engine, entry)
        settings = [item[1:] for item in private_install.unit_settings(text) if item[0] == '[Service]']
        self.assertEqual([value[0] for name, value in settings if name.startswith('Exec')], [':'])  # Flag 16: leaves $.
        command = command_words(text)
        words = [*(command[:command.index(str(engine))] if check else ()), *(words or ('/bin/true',))]
        if port:  # An open socket as number 3, as systemd passes the port to the unit's first program.
            words = [sys.executable, '-I', '-S', '-c', WITH_PORT, *words]
        env = {'HOME': home, 'XDG_RUNTIME_DIR': run, 'PATH': '/usr/bin:/bin'}
        with tempfile.TemporaryDirectory(prefix='cassist-private-install-') as here:
            # A socket name without a file is shared by the whole machine, so each start has its own.
            name = name or f'cassist-test-{os.urandom(16).hex()}'
            words = [word.replace('cassist-test', name) for word in words]
            output = Path(here, 'output')
            output.touch()
            Path(here, 'disk').mkdir()
            if lan == 'missing':
                Path(here, 'no-state').touch()
            if watch:
                Path(here, 'watch').write_text(watch)
                shutil.copy(private_install.__file__, here)
            folders = [f'{kind}Directory' for kind in ('Runtime', 'State', 'Cache', 'Logs', 'Configuration')]
            parts = (
                [f'exec-context-{line}' for line in (
                    'std-input=null', 'std-output=file', f'std-output-file={output}', 'std-error=null',
                    *self.context(change(settings)))],
                [f'exec-command-path={words[0]}', 'exec-command-flags=16',
                 *('exec-command-argv=' + word.replace('\\', r'\\').replace('\n', r'\n') for word in words)],
                [f'exec-parameters-{line}' for line in (
                    'runtime-scope=user', 'flags=2051', 'unit-id=test.service',
                    *(f'environment={name}={value}' for name, value in env.items()),
                    *(f'prefix-directories-{name}={run}' for name in folders))],
                ['exec-runtime-id=test', *(['exec-runtime-netns-storage-socket=@NETWORK@'] if network else [])])
            Path(here, 'settings').write_text('\n\n'.join('\n'.join(part) for part in parts) + '\n\n\n')
            with open(Path(here, 'said'), 'w+b') as said:
                try:
                    code = subprocess.run(
                        ['bwrap', '--ro-bind', '/', '/',
                         *(('--bind', f'{here}/disk', '/home') if disk else ('--tmpfs', '/home')),
                         '--tmpfs', '/run', '--dir', '/run/systemd', '--tmpfs', '/tmp', '--tmpfs', '/var/tmp',
                         '--bind', here, here, '--dev', '/dev',
                         *(('--tmpfs', '/media') if drive.startswith('/media/') else ()),
                         *(('--dir', drive, '--tmpfs', drive) if drive else ()),
                         '--dev-bind', '/dev/zero', '/dev/snd/pcmC0D0p', '--bind', '/proc', '/proc',
                         '--unshare-user', '--die-with-parent', '--clearenv',
                         *(word for key, value in env.items() for word in ('--setenv', key, value)),
                         sys.executable, '-I', '-S', '-c', START.replace('cassist-test', name), here,
                         str(EXECUTOR), str(times)], stdout=said, stderr=said, timeout=LIMIT).returncode
                except subprocess.TimeoutExpired:
                    code = f'none within {LIMIT} s'
                said.seek(0)
                self.said = f'exit code: {code}. Output of the start:\n' + said.read().decode(errors='replace')[-4000:]
            if not Path(here, 'ended').exists():
                self.fail('COULD NOT TEST: the service was not run to its end. This says nothing about it. '
                          + self.said)
            return code, output.read_text()

    def ends(self, code, *words, **options):
        ended, _ = self.start(*words, **options)
        self.assertEqual(ended, code, self.said)

    def test_the_check_passes_for_an_ordinary_install_in_a_home_folder(self):
        self.assertEqual(self.start(), (0, ''))

    def test_a_start_that_did_not_happen_is_no_answer(self):
        with unittest.mock.patch.object(sys.modules[__name__], 'EXECUTOR', Path('/nonexistent')):
            with self.assertRaisesRegex(AssertionError, r'(?s)COULD NOT TEST.*exit code: 1\..*FileNotFoundError'):
                self.start()
        name = f'cassist-test-{os.urandom(16).hex()}'
        with socket.socket(socket.AF_UNIX) as held:
            held.bind(f'\0{name}')
            with self.assertRaisesRegex(AssertionError, r'(?s)COULD NOT TEST.*exit code: 1\..*Address already in use'):
                self.start(name=name)

    def test_a_service_that_ends_too_early_is_no_answer(self):
        started = time.monotonic()
        with self.assertRaisesRegex(AssertionError, r'(?s)COULD NOT TEST.*ended before it could be watched, with 3\.'):
            self.start('/bin/sh', '-c', 'exit 3', watch=WATCH)
        self.assertLess(time.monotonic() - started, 20)

    def test_two_copies_can_run_at_once(self):
        """Gates run side by side here. A socket name that both used once looked like a missing protection."""
        with ThreadPoolExecutor(2) as pool:
            for result in [pool.submit(self.start, '/bin/sh', '-c', 'sleep 1') for _ in range(2)]:
                self.assertEqual(result.result(), (0, ''))

    def test_the_check_notices_missing_protection(self):
        def without(*names):
            return lambda settings: [item for item in settings if item[0] not in names]
        self.ends(70, change=without('ProtectHome'))  # As it was once released for review.
        self.ends(70, change=without('ProtectHome', 'ProtectSystem', 'ReadOnlyPaths'))
        def without_line(name, start):
            return lambda settings: [item for item in settings if item[0] != name or not item[1].startswith(start)]
        for name, start, code in (
                ('TemporaryFileSystem', '/tmp', 78), ('TemporaryFileSystem', '/var/tmp', 78),
                ('BindPaths', '/dev/null', 90), ('SystemCallErrorNumber', '', 89),
                ('TemporaryFileSystem', '/run', 82), ('TemporaryFileSystem', '/dev:', 81),
                ('RestrictAddressFamilies', '', 86), ('RestrictNamespaces', '', 87),
                ('LockPersonality', '', 71),
                *([('LimitCORE', '', 91)] if needs_core_files(self) else ()),
                ('SystemCallFilter', '~io_uring', 75), ('SystemCallFilter', '~shmget', 88)):
            with self.subTest(name=name, start=start):
                self.ends(code, change=without_line(name, start))
        for sound, code in (('any', 0), ('direct', 0), ('pulse', 0), ('pipewire', 0)):
            self.ends(code, sound=sound)
        self.ends(77, sound='direct', change=lambda settings: [*settings, ('BindPaths', '-%t/pulse')])
        self.ends(80, sound='direct', change=without_line('BindPaths', '-/dev/snd'))
        self.ends(79, change=without('PrivateNetwork'))
        self.ends(79, network=False)  # The setting is there, but could not be followed.
        # As it was once released: openat2(), with which the player opens music, was blocked.
        self.assertNotIn('RestrictSUIDSGID', ' '.join(private_install.SANDBOX))
        self.ends(98, change=lambda settings: [*settings, ('RestrictSUIDSGID', 'yes')])

    def test_music_can_be_opened_as_the_player_does(self):
        source = (Path(private_install.__file__).parents[2] / 'engine/src/local_player/library.rs').read_text()
        self.assertIn('openat2(&self.root, path, how)', source)
        for flag in ('RESOLVE_BENEATH', 'RESOLVE_NO_SYMLINKS', 'RESOLVE_NO_MAGICLINKS'):  # 8, 4 and 2.
            self.assertIn(flag, source)
        opens = (sys.executable, '-I', '-S', '-c', (
            'import ctypes, os; c = ctypes.CDLL(None, use_errno=True)\n'
            'how = (ctypes.c_uint64 * 3)(os.O_CLOEXEC, 0, 14)\n'
            'folder = os.open(os.environ["HOME"] + "/Music", os.O_RDONLY)\n'
            'done = c.syscall(437, folder, b"sub", how, 24)\n'
            'print("ok" if done >= 0 else os.strerror(ctypes.get_errno()))'))
        for lan in (False, True):
            self.assertEqual(self.start(*opens, lan=lan), (0, 'ok\n'))
            self.assertEqual(self.start(*opens, lan=lan, check=False, change=lambda settings: [
                *settings, ('RestrictSUIDSGID', 'yes')]), (0, 'Function not implemented\n'))

    def test_a_second_command_would_not_get_the_separate_network(self):
        """Why the check and the player are one command. systemd itself only logs this and goes on."""
        self.ends(0, times=1)
        self.ends(79, times=2)

    def test_the_player_replaces_the_check(self):
        code, output = self.start('/bin/sh', '-c', 'echo $$; printf "%s|" "$@"', 'player',
                                  'a b', '$x %h "q" \\', "'", ';')
        self.assertEqual((code, output.splitlines()[1]), (0, 'a b|$x %h "q" \\|\'|;|'))

    def test_the_separate_network_is_compared_with_the_one_outside(self):
        inside = self.start('/bin/sh', '-c', 'stat -Lc %i /proc/self/ns/net')[1].strip()
        probe = (sys.executable, '-I', '-S', '-c', private_install.PROBE)
        self.ends(0, *probe, str(os.stat('/proc/self/ns/net').st_ino))
        self.assertNotEqual(int(inside), os.stat('/proc/self/ns/net').st_ino)

    def test_with_network_control_the_home_folder_is_hidden(self):
        show = ('cd "$HOME"; ls -A . .local .local/state .local/share /home | tr "\\n" " "; '
                'for f in .local/state/cassist-player Music .local/share/cassist-private-player .local/state .; do '
                '[ -r "$f" ] || echo "no $f"; [ -w "$f" ] && echo "writes $f"; done; true')
        self.assertEqual(self.start('/bin/sh', '-c', show, lan=True),
                         (0, '.: .local Music  .local: share state  .local/share: cassist-private-player  '
                             '.local/state: cassist-player  /home: player writes .local/state/cassist-player\n'))
        code, output = self.start('/bin/sh', '-c', show)
        self.assertEqual(code, 0)
        self.assertIn('.ssh', output)  # Without network control, as before: it can read, but not write.
        self.assertNotIn('writes', output)

    PLACES = ('/home', '/root', '/run/user')

    def before_257(self, settings):
        """What systemd up to 256 makes of ProtectHome=tmpfs, by its source: empty folders that are writable."""
        found = [item for line in settings for item in (
            [('TemporaryFileSystem', f'{place}:mode=1777') for place in self.PLACES]
            if line == ('ProtectHome', 'tmpfs') else [line])]
        self.assertNotEqual(found, settings)
        return found

    def test_the_empty_home_folders_are_read_only_with_older_systemd(self):
        """An imitation with 257. Only a run on those versions can prove it."""
        def less(place):
            return lambda settings: self.before_257([
                item for item in settings if not item[1].startswith(f'{place}:mode=07')])
        for change in (lambda settings: settings, self.before_257):
            self.ends(0, lan=True, change=change)
            code, output = self.start(sys.executable, '-I', '-S', '-c', (
                'import os\nhome, run = os.environ["HOME"], os.environ["XDG_RUNTIME_DIR"]\n'
                'for folder in (home, "/home", "/root", "/run/user", run, home + "/.local"):\n'
                '    try: open(folder + "/new", "x")\n'
                '    except OSError as error: print(os.strerror(error.errno))\n'
                '    else: print("wrote in", folder)'), lan=True, change=change)
            self.assertEqual((code, set(output.splitlines())), (0, {'Read-only file system'}))
            # The player's private socket is in its own folder, which stays writable.
            code, output = self.start(sys.executable, '-I', '-S', '-c', (
                'import os, socket; path = os.environ["XDG_RUNTIME_DIR"] + "/cassist/player.sock"\n'
                'server = socket.socket(socket.AF_UNIX); server.bind(path); server.listen()\n'
                'socket.socket(socket.AF_UNIX).connect(path); print("answers")'), lan=True, change=change)
            self.assertEqual((code, output), (0, 'answers\n'))
        for place in self.PLACES:  # Without its own line, each of them is noticed.
            with self.subTest(place):
                self.ends(96, lan=True, change=less(place))
        self.ends(0, lan=True, change=lambda settings: [
            item for item in settings if not item[1].startswith(tuple(f'{place}:mode=07' for place in self.PLACES))])
        self.ends(97, lan=True, change=lambda settings: [
            ('BindPaths', value) if name == 'BindReadOnlyPaths' and 'cassist-private-player' in value else (name, value)
            for name, value in settings])

    def test_writable_empty_folders_are_seen_from_outside(self):
        wait = 'import time; print("up", flush=True); time.sleep(60)'
        words = ('--library', '/home/player/Music', '--state', '/home/player/.local/state/cassist-player',
                 '--lan-listener')
        for place, weak in (('/home', ['ProtectHome']), ('/root', ['ProtectHome']),
                            ('/run/user', ['TemporaryFileSystem']), ('/nothing', [])):
            _, output = self.start(
                sys.executable, '-I', '-S', '-c', wait, *words, watch=WATCH, lan=True, check=False,
                change=lambda settings, place=place: self.before_257([
                    item for item in settings if not item[1].startswith(f'{place}:mode=07')]))
            with self.subTest(place):
                self.assertEqual(json.loads(output.split('\n')[1])[0], weak)

    def test_the_check_notices_a_home_folder_that_is_not_hidden(self):
        def instead(old, *new):
            return lambda settings: [item for line in settings for item in (new if line == old else (line,))]
        hidden = ('ProtectHome', 'tmpfs')
        self.ends(92, lan=True, change=instead(hidden, ('ProtectHome', 'read-only')))
        for shown in ('/home/player/.ssh', '/home/other', '/home/player/.local', '/home/player/.local/share',
                      '/home/player/.local/share/keyrings'):
            self.ends(92, lan=True, change=lambda settings, shown=shown: [*settings, ('BindReadOnlyPaths', shown)])
        # An empty folder beside one on the way to a shown folder, and one of root.
        for more in ('/home/player/.local/more', '/root/more'):
            self.ends(92, lan=True, change=lambda settings, more=more: [*settings, ('TemporaryFileSystem', more)])
        # Also while there is nothing else in it: files that come later would be seen.
        bare = START
        for old, new in (('home + "/.ssh", home + "/Other",', ''), ('home + "/.local/share/keyrings",', ''),
                         ('"/home/other"', 'run'), ('home + "/shows-open-files"', 'run + "/pulse/x"')):
            self.assertIn(old, bare)  # Or this would test nothing.
            bare = bare.replace(old, new)
        with unittest.mock.patch.object(sys.modules[__name__], 'START', bare):
            self.ends(0, lan=True, disk=True)
            self.ends(92, lan=True, disk=True, change=instead(hidden, ('ProtectHome', 'read-only')))

    def tries_limits(self, launcher=None, change=lambda settings: settings):
        """What the tool runs before a change with network control, with a stand-in of the engine's launcher."""
        path = '/home/player/launcher'
        text = (launcher or LAUNCHER).replace('PYTHON', sys.executable)
        begin = START.replace('others = []\n', f'others = []\nopen({path!r}, "w").write({text!r})\n'
                              f'os.chmod({path!r}, 0o755)\n', 1)
        with unittest.mock.patch.object(sys.modules[__name__], 'START', begin):
            # Without the check, which would rightly notice one more file in the home folder.
            return self.start(sys.executable, '-I', '-S', '-c', private_install.LIMITS, path, '-c', 'print("probe")',
                              lan=True, check=False,
                              change=lambda settings: [*change(settings), ('BindReadOnlyPaths', path)])

    def test_the_limits_for_both_programs_are_tried_inside_the_service(self):
        self.assertEqual(self.tries_limits(), (0, 'probe\n'), self.said)
        load = 'if kernel.prctl(38, 1, 0, 0, 0) or kernel.syscall('
        apply = LAUNCHER[LAUNCHER.index(load):LAUNCHER.index('try:\n    os.execv')]
        sockets = ('socket', 'connect', 'sendto', 'sendmsg', 'setsockopt', 'getsockopt')
        for name, text, code in (
                ('never possible', LAUNCHER.replace(apply, 'os._exit(124)\n'), 93),
                ('not this time', LAUNCHER.replace('for n in os.listdir', 'os._exit(125)\nfor n in os.listdir'), 94),
                ('another program', '#!/bin/sh\nexit 1\n', 99), ('no program', '', 99),
                ('runs nothing', LAUNCHER.replace('os.execv(sys.argv[6], sys.argv[6:])', 'os._exit(126)'), 94),
                ('no limits', LAUNCHER.replace(apply, ''), 95),
                ('changes modes', LAUNCHER.replace('# more\n', "rule('fchmodat'); rule('fchmodat2')\n"), 95),
                ('uses sockets', LAUNCHER.replace('# more\n', f'for name in {sockets}: rule(name)\n'), 95)):
            with self.subTest(name):
                self.assertNotEqual(text, LAUNCHER)
                self.assertEqual(self.tries_limits(text or ' ')[0], code, self.said)

    def test_the_exit_code_of_an_attack_proves_nothing(self):
        """With the limits for aplay, chmod and cat fail at their end whatever they did: they may not close output."""
        opens = LAUNCHER.replace('# more\n', "if KIND == 'output': rule('fchmodat'); rule('fchmodat2')\n")
        script = ('import os, subprocess, sys, tempfile\n'
                  'with tempfile.TemporaryDirectory() as d:\n'
                  '    os.mkdir(d + "/shut", 0o400)\n'
                  '    def run(*words):\n'
                  '        return subprocess.run([sys.argv[1], "player", "confined-helper", "output", str(os.getpid()),\n'
                  '                               "no-lifeline", *words], capture_output=True).returncode\n'
                  '    print(run("/bin/true"), run("/bin/cat", "/dev/null"), run("/bin/chmod", "0700", d + "/shut"),\n'
                  '          oct(os.stat(d + "/shut").st_mode & 0o777))\n')
        with unittest.mock.patch.object(private_install, 'LIMITS', script):
            self.assertEqual(self.tries_limits(opens), (0, '0 1 1 0o700\n'), self.said)
        self.assertEqual(self.tries_limits(opens)[0], 95, self.said)

    def test_a_fault_in_the_limits_of_one_program_is_noticed(self):
        for kind in ('decoder', 'output'):
            for name, more, code in (
                    ('changes modes', "rule('fchmodat'); rule('fchmodat2')", 95),
                    ('uses sockets', "[rule(n) for n in ('socket', 'connect', 'sendto', 'sendmsg', 'setsockopt', "
                                     "'getsockopt')]", 95),
                    ('never possible', 'os._exit(124)', 93), ('not this time', 'os._exit(125)', 94)):
                with self.subTest(name, kind=kind):
                    text = LAUNCHER.replace('# more\n', f'if KIND == {kind!r}: {more}\n')
                    self.assertNotEqual(text, LAUNCHER)
                    self.assertEqual(self.tries_limits(text)[0], code, self.said)

    def test_only_the_exact_answer_of_the_player_counts(self):
        answer = {'schema': 2, 'lanListener': True, 'helperLimits': {'decoder': True, 'output': True}}
        limits = answer['helperLimits']
        line = '''print('{"schema":2,"lanListener":true,"helperLimits":{"decoder":true,"output":true}}')'''
        self.assertIn(line, LAUNCHER)
        for found, code in (
                (answer, 0), ({**answer, 'schema': 1}, 99), ({**answer, 'schema': 3}, 99),
                ({**answer, 'schema': 2.0}, 99), ({**answer, 'lanListener': False}, 99),
                ({**answer, 'lanListener': 1}, 99), ({**answer, 'more': True}, 99),
                ({'schema': 2, 'helperLimits': limits}, 99), ({'schema': 2, 'lanListener': True}, 99),
                ({**answer, 'helperLimits': {'decoder': True}}, 99),
                ({**answer, 'helperLimits': {**limits, 'more': True}}, 99),
                ({**answer, 'helperLimits': {**limits, 'output': 1}}, 99), ({**answer, 'helperLimits': None}, 99),
                ([], 99), (None, 99),
                # It says no, and the trial would have worked: perhaps only this time.
                ({**answer, 'helperLimits': {**limits, 'decoder': False}}, 94),
                ({**answer, 'helperLimits': {**limits, 'output': False}}, 94)):
            with self.subTest(found):
                self.assertEqual(self.tries_limits(LAUNCHER.replace(line, f'print({json.dumps(found)!r})'))[0], code,
                                 self.said)
        for name, text, code in (('no JSON', "print('x')", 99), ('fails', f'{line}; sys.exit(1)', 99),
                                 ('an engine from before', "print('invalid_arguments', file=sys.stderr); os._exit(1)", 99)):
            with self.subTest(name):
                self.assertEqual(self.tries_limits(LAUNCHER.replace(line, text))[0], code, self.said)

    def test_an_attempt_that_never_works_is_no_answer(self):
        for word in ('/usr/bin/logger', '/bin/chmod'):
            with unittest.mock.patch.object(private_install, 'LIMITS',
                                            private_install.LIMITS.replace(word, '/usr/bin/missing')):
                self.assertEqual(self.tries_limits()[0], 94, self.said)

    def test_a_launcher_that_hangs_is_no_answer(self):
        """Its own 124 means never. That of a time limit must not look like it."""
        short = private_install.LIMITS.replace('timeout=15', 'timeout=1').replace('timeout=10', 'timeout=1')
        self.assertEqual(short.count('timeout=1,') + short.count('timeout=1)'), 2)
        hangs = LAUNCHER.replace('KIND = sys.argv[3]\n', 'KIND = sys.argv[3]\nimport time; time.sleep(30)\n')
        self.assertNotEqual(hangs, LAUNCHER)
        with unittest.mock.patch.object(private_install, 'LIMITS', short):
            for text in ('#!/bin/sh\nexec sleep 30\n', hangs):  # At the question, and at the limits.
                self.assertEqual(self.tries_limits(text)[0], 94, self.said)

    def test_systemd_that_does_not_count_seccomp_to_its_group(self):
        """As the list of systemd 252 and 255. This shows the effect of the list, not those versions."""
        older = {name: [call for call in calls if call != 'seccomp'] for name, calls in self.groups.items()}
        with unittest.mock.patch.object(type(self), 'groups', older):
            self.assertEqual(self.tries_limits()[0], 0, self.said)
            self.assertEqual(self.tries_limits(change=lambda settings: [
                item for item in settings if item != ('SystemCallFilter', 'seccomp')])[0], 93, self.said)

    def test_the_music_starts_also_where_nothing_can_be_limited(self):
        self.ends(0, lan=True, change=lambda settings: [*settings, ('SystemCallFilter', '~seccomp')])

    def test_a_missing_drive_is_noticed(self):
        """Also in a hidden home folder, where the plain folder that is left is a mount of its own."""
        music = '/home/player/Music'
        for lan in (False, True):
            for folder, place in ((music, '/'), (f'{music}/sub', '/sub')):
                with self.subTest(folder, lan=lan):
                    self.ends(0, lan=lan, drive=music, music=folder, mount=music, place=place)
                    self.ends(72, lan=lan, music=folder, mount=music, place=place)
        self.ends(72, lan=True, drive=music, music=f'{music}/sub', mount=music, place='/')  # Another folder of it.
        self.ends(72, lan=True, drive=music, mount=music, place='')  # Not known: no answer is no yes.
        for lan in (False, True):  # Outside the home folders.
            with self.subTest('/mnt', lan=lan):
                self.ends(0, lan=lan, drive='/mnt', music='/mnt', mount='/mnt', place='/')

    def test_only_the_player_gets_the_open_port(self):
        """What ffmpeg or aplay leaves behind during the check must not be able to answer there."""
        code, output = self.start('/bin/sh', '-c', 'cd "$XDG_RUNTIME_DIR/cassist"; '
                                  'for f in seen--version seen---version; do echo "$f"; '
                                  '[ -s "$f" ] && grep -c socket: "$f"; done; echo player; '
                                  'ls -l /proc/$$/fd | grep -c " 3 -> socket:"', port=True)
        self.assertEqual((code, output.split()),
                         (0, ['seen--version', '0', 'seen---version', '0', 'player', '1']))

    def test_a_player_that_only_guards_the_key(self):
        """It may change its folder, to keep it closed, and nothing else in the home. The check before it passes."""
        folder = '/home/player/.local/state/cassist-player'
        script = (
            'import json, os\n'
            'def attempt(call, *words):\n'
            '    try: call(*words)\n'
            '    except OSError as error: return error.strerror\n'
            '    return "ok"\n'
            f'folder = {folder!r}\n'
            'print(json.dumps([attempt(os.chmod, folder, 0o400), attempt(os.chmod, folder, 0o700),\n'
            '    attempt(os.mkdir, folder + "/identity"), attempt(os.mkdir, folder + "/../x"),\n'
            '    attempt(os.mkdir, "/home/player/x"), attempt(os.chmod, "/home/player/.ssh", 0o700),\n'
            '    os.path.exists("/home/player/.ssh"), attempt(os.rename, folder, folder + "-x")]))\n')
        code, output = self.start(sys.executable, '-I', '-S', '-c', script, key=True, sound='direct')
        self.assertEqual(code, 0, self.said)
        closed = 'Read-only file system'
        self.assertEqual(json.loads(output)[:7], ['ok', 'ok', 'ok', closed, closed, closed, True])
        self.assertNotEqual(json.loads(output)[7], 'ok')

    def test_a_player_that_only_guards_the_key_is_no_weakness(self):
        wait = 'import time; print("up", flush=True); time.sleep(60)'
        folder = '/home/player/.local/state/cassist-player'
        words = ('--library', '/home/player/Music', '--state', folder, '--lan-listener', 'none')
        for more, weak in (((), []), ((('ReadWritePaths', '/home/player/.ssh'),), ['ProtectHome']),
                           ((('BindPaths', '/home/player/.local/share'),), ['ProtectHome'])):
            _, output = self.start(sys.executable, '-I', '-S', '-c', wait, *words, watch=WATCH, key=True,
                                   sound='direct', check=False, change=lambda settings: [*settings, *more])
            with self.subTest(more):
                self.assertEqual(json.loads(output.split('\n')[1])[0], weak)

    def test_without_the_state_folder_the_player_still_starts(self):
        code, output = self.start('/bin/sh', '-c', '[ -e "$HOME/.local/state" ] || echo gone', lan='missing')
        self.assertEqual((code, output), (0, 'gone\n'))
        for gone in ('os.rmdir(home + "/.local/state/cassist-player")',  # Only the last folder.
                     'import shutil; shutil.rmtree(home + "/.local")'):  # A new system: nothing at all.
            less = START.replace('os.removedirs(home + "/.local/state/cassist-player")', gone)
            self.assertNotEqual(less, START)
            with self.subTest(gone), unittest.mock.patch.object(sys.modules[__name__], 'START', less):
                self.ends(0, lan='missing')
        # What else is there is still noticed.
        self.ends(92, lan='missing', change=lambda settings: [
            *settings, ('BindReadOnlyPaths', '/home/player/.local/share')])

    def test_what_the_service_can_do(self):
        code, output = self.start(sys.executable, '-I', '-S', '-c', INSIDE)
        self.assertEqual(code, 0, self.said)
        self.assertEqual(json.loads(output), {
            'write': {'home': 'EROFS', 'install': 'EROFS', 'music': 'EROFS', 'run': 'EROFS', 'own': 'ok', 'tmp': 'ok',
                      'usr': 'EROFS'},
            'pulse mode': 'ok', 'pulse': 'ok', 'pipewire': 'ok', 'own socket': 'ok',
            'bus': 'ENOENT', 'systemd': 'ENOENT', 'docker': 'ENOENT', 'podman': 'ENOENT', 'tmux': 'ENOENT',
            'no file': 'ECONNREFUSED', 'temporary files': [],
            'system bus': 'ENOENT', 'shared memory folder': 'ENOENT', 'shared memory': 'EPERM', 'run': ['user'],
            'devices': ['full', 'null', 'random', 'shm', 'snd', 'urandom', 'zero'], 'random': 4, 'null': 'ok',
            'card': ['pcmC0D0p'], 'card opens': 'ok', 'later card': True,
            'in the runtime folder': ['cassist', 'pipewire-0', 'pulse'],
            'runtime folder accepted by the player': True, 'network': 'EAFNOSUPPORT',
            'read': 'ok'})
        # Without the separate network the same socket answers, so it is the right one that is out of reach.
        _, output = self.start(sys.executable, '-I', '-S', '-c', INSIDE, check=False, change=lambda settings: [
            item for item in settings if item[0] != 'PrivateNetwork'])
        self.assertEqual(json.loads(output)['no file'], 'ok')

    def test_what_can_be_seen_of_the_running_player(self):
        run = f'/run/user/{os.getuid()}'
        wait = 'import ctypes, sys, time; ctypes.CDLL(None).prctl(4, {}); print("up", flush=True); time.sleep(60)'
        for dumpable in (1, 0):  # A process that hides itself can still be judged, or is said to be unknown.
            code, output = self.start(sys.executable, '-I', '-S', '-c', wait.format(dumpable), watch=WATCH)
            weak, *stale = json.loads(output.split('\n')[1])
            with self.subTest(dumpable=dumpable):
                self.assertEqual((code, weak), (0, []), self.said)
                self.assertEqual(stale, [[], [], [f'{run}/pipewire-0'], [f'{run}/pulse', f'{run}/pipewire-0'],
                                         None, None])

    def test_more_of_the_home_folder_is_seen_from_outside(self):
        """The systemd file that showed it may be gone by now."""
        wait = 'import time; print("up", flush=True); time.sleep(60)'
        words = ('--library', '/home/player/Music', '--state', '/home/player/.local/state/cassist-player',
                 '--lan-listener')
        for more, weak in (((), []), (('/home/player/.local',), ['ProtectHome']),
                           (('/home/player/.local/share/keyrings',), ['ProtectHome']),
                           (('/home/other',), ['ProtectHome'])):
            _, output = self.start(sys.executable, '-I', '-S', '-c', wait, *words, watch=WATCH, lan=True, check=False,
                                   change=lambda settings: [*settings, *(('BindReadOnlyPaths', path) for path in more)])
            with self.subTest(more):
                self.assertEqual(json.loads(output.split('\n')[1])[0], weak)
        for lan in (False, True):  # Under another name, outside all hidden folders.
            for setting, weak in ((('BindReadOnlyPaths', '/run/podman:/opt'), ['ProtectSystem']),
                                  (('BindReadOnlyPaths', '/home/player/.ssh:/opt'), ['ProtectSystem']),
                                  (('UMask', '0077'), [])):  # A writable /etc cannot be shown here: bwrap forbids it.
                _, output = self.start(
                    sys.executable, '-I', '-S', '-c', wait, *(words if lan else words[:2]), watch=WATCH, lan=lan,
                    check=False, change=lambda settings, add=setting: [*settings, add])
                with self.subTest(setting, lan=lan):
                    self.assertEqual(json.loads(output.split('\n')[1])[0], weak)
        for more, weak in (((), []), ((('ReadWritePaths', '/mnt'),), ['ProtectSystem'])):  # Another drive.
            _, output = self.start(sys.executable, '-I', '-S', '-c', wait, *words[:2], watch=WATCH, drive='/mnt',
                                   check=False, change=lambda settings: [*settings, *more])
            self.assertEqual(json.loads(output.split('\n')[1])[0], weak)
        _, output = self.start(sys.executable, '-I', '-S', '-c', wait, *words, watch=WATCH, lan=True, check=False,
                               change=lambda settings: [
                                   ('ProtectHome', 'read-only') if item[0] == 'ProtectHome' else item
                                   for item in settings])
        self.assertEqual(json.loads(output.split('\n')[1])[0], ['ProtectHome'])

    def test_music_on_a_drive_is_no_weakness(self):
        """Wherever the drive is, for its own folder and one below it, and through a link to that."""
        state, link = '/home/player/.local/state/cassist-player', '/home/player/Linked'
        wait = 'import time; print("up", flush=True); time.sleep(60)'
        for drive in ('/media/player/D', '/run/media/player/D', '/home/player/D', '/mnt'):
            for folder, place, linked in (('', '/', False), ('/Music', '/Music', False), ('/Music', '/Music', True)):
                music = drive + folder
                begin = START.replace('others = []\n', f'others = []\nos.makedirs({music!r}, exist_ok=True)\n'
                                      + (f'os.symlink({music!r}, {link!r})\n' if linked else ''), 1)
                library = link if linked else music
                watch = WATCH.replace('entry = {"sound": "any"}', f'entry = {{"sound": "any", "mount": {drive!r}, '
                                      f'"place": {place!r}}}').replace('running_weakness()', 'running_weakness(entry)')
                self.assertNotIn('running_weakness()', watch)
                for lan in (False, True):
                    words = ('--library', library, *(('--state', state, '--lan-listener') if lan else ()))
                    with self.subTest(library, drive=drive, lan=lan), unittest.mock.patch.object(
                            sys.modules[__name__], 'START', begin):
                        _, output = self.start(sys.executable, '-I', '-S', '-c', wait, *words, watch=watch, lan=lan,
                                               check=False, drive=drive, music=library, mount=drive, place=place)
                        self.assertEqual(json.loads(output.split('\n')[1])[0], [])
                        if not drive.startswith('/run/'):  # There, the check refuses a tmpfs, which this drive is.
                            self.ends(0, lan=lan, drive=drive, music=library, mount=drive, place=place)

    def test_a_music_folder_that_was_replaced_is_seen_from_outside(self):
        """Without network control by the folder that the player has open, with it by the mount of the service."""
        state = '/home/player/.local/state/cassist-player'
        player = ('import ctypes, os, sys, time; keep = os.open(sys.argv[2], os.O_RDONLY)\n'
                  'if "--lan-listener" in sys.argv: ctypes.CDLL(None).prctl(4, 0)\n'  # As the player does then.
                  'print("up", flush=True); time.sleep(60)')
        steps = """answers.append(tool.stale_music(entry))
    os.rename(MUSIC, MUSIC + "-old")
    answers.append(tool.stale_music(entry))
    os.mkdir(MUSIC)
    answers.append(tool.stale_music(entry))
"""
        home = '/home/player'
        for music, library in ((f'{home}/Music', f'{home}/Music'), (f'{home}/Music', f'{home}/Linked'),
                               ('/mnt/Music', '/mnt/Linked')):  # systemd follows a link outside the hidden folders.
            begin = START.replace('others = []\n', f'others = []\nos.makedirs({music!r}, exist_ok=True)\n'
                                  + (f'os.symlink({music!r}, {library!r})\n' if library != music else ''), 1)
            entry = {'sound': 'any', 'library': library, 'mount': '', 'place': '', 'lan': None}
            i, j = WATCH.index('    answers += [tool.running_weakness()'), WATCH.index('finally:')
            for lan in (False, True):
                known = {**entry, 'lan': {'state': state, 'address': '', 'port': 0}} if lan else entry
                watch = (WATCH[:i] + '    ' + steps.replace('MUSIC', repr(music)) + WATCH[j:]).replace(
                    'entry = {"sound": "any"}', f'entry = {known!r}')
                words = ('--library', library, *(('--state', state, '--lan-listener') if lan else ()))
                with self.subTest(library, lan=lan), unittest.mock.patch.object(
                        sys.modules[__name__], 'START', begin):
                    _, output = self.start(sys.executable, '-I', '-S', '-c', player, *words, watch=watch, lan=lan,
                                           check=False, music=library,
                                           drive='/mnt' if music.startswith('/mnt') else '')
                    self.assertEqual(json.loads(output.split('\n')[1])[:3], [False, False, True])

    def test_folders_that_are_not_hidden_are_seen_from_outside(self):
        """Also where the machine's own folder is a tmpfs like the empty one that is missing."""
        run = f'/run/user/{os.getuid()}'
        wait = 'import time; print("up", flush=True); time.sleep(60)'
        for place in ('/run', '%t', '/dev', '/dev/shm', '/tmp', '/var/tmp'):
            lost = {'/run': ('/run', '%t'), '/dev': ('/dev', '/dev/shm')}.get(place, (place,))
            _, output = self.start(sys.executable, '-I', '-S', '-c', wait, watch=WATCH, check=False,
                                   change=lambda settings: [item for item in settings if item[0] != 'TemporaryFileSystem'
                                                            or item[1].partition(':')[0] not in lost])
            with self.subTest(place.replace('%t', run)):
                # Without its own line, %t and /dev/shm are still covered by the line above them.
                covered = place in ('%t', '/dev/shm')
                self.assertEqual(json.loads(output.split('\n')[1])[0], [] if covered else ['TemporaryFileSystem'])

    def test_io_uring_is_blocked(self):
        def allowed(settings):
            return [item for item in settings if 'io_uring' not in item[1]]
        probe = (sys.executable, '-I', '-S', '-c', private_install.PROBE)
        self.ends(0, *probe)
        if self.start(*probe, change=allowed)[0] != 75:
            self.skipTest('this kernel or container already blocks io_uring')


if __name__ == '__main__':
    unittest.main()
