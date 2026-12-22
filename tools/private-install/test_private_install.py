# SPDX-License-Identifier: Apache-2.0
"""Offline tests with a stub engine, stub system commands and a temporary home."""

from contextlib import redirect_stderr, redirect_stdout
import io
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import stat
import subprocess
import tempfile
import time
import unittest

import private_install
from private_install import Failed, Installer, Refused, UNIT, quote, unit_text

TOOLS = ('git', 'sh', 'cat', 'cp', 'rm', 'mkdir', 'grep', 'chmod', 'sleep')
STUBS = {
    # A user manager reduced to files: loaded unit, enabled, active, pid.
    'systemctl': r'''
echo "$*" >> "$S/calls"
shift
unit=$XDG_CONFIG_HOME/systemd/user/cassist-player.service
verb=$1
if [ -e "$S/fail-$verb" ]; then echo "synthetic $verb failure" >&2; exit 1; fi
pid=$(cat "$S/pid")
case $verb in
  is-system-running) cat "$S/manager" ;;
  daemon-reload) rm -f "$S/loaded"; if [ -e "$unit" ]; then cp "$unit" "$S/loaded"; fi ;;
  enable) [ -e "$unit" ] && : > "$S/enabled" ;;
  disable) rm -f "$S/enabled" "$S/active" ;;
  stop) rm -f "$S/active" ;;
  reset-failed) ;;
  is-enabled) [ -e "$S/enabled" ] ;;
  restart)
    [ -e "$S/loaded" ] || exit 5
    echo $((pid + 1)) > "$S/pid"
    rm -f "$S/active"
    [ -x "$ROOT/current/cassist-engine" ] || { echo "cannot execute" >&2; exit 1; }
    : > "$S/active" ;;
  show)
    if [ -e "$S/active" ]; then
      if grep -q crashloop "$ROOT/current/cassist-engine"; then echo $((pid + 1)) > "$S/pid"; fi
      echo ActiveState=active; echo "MainPID=$pid"
    else echo ActiveState=inactive; echo MainPID=0; fi
    if [ -e "$unit" ] && ! [ "$(cat "$unit")" = "$(cat "$S/loaded" 2>/dev/null)" ]
    then echo NeedDaemonReload=yes; else echo NeedDaemonReload=no; fi ;;
  *) echo "unexpected $verb" >&2; exit 64 ;;
esac''',
    'cargo': r'''
if [ "$1" = --version ]; then echo "cargo 1.2.3 (stub)"; exit; fi
echo "$* toolchain=$RUSTUP_TOOLCHAIN flags=${RUSTFLAGS-unset}" >> "$S/cargo"
if [ -e "$S/fail-cargo-$1" ]; then echo "synthetic cargo failure" >&2; exit 101; fi
if [ -e "$S/slow-cargo" ]; then : > "$S/cargo-started"; sleep 1; fi
if [ "$1" = build ]; then
  while [ $# -gt 0 ]; do
    case $1 in --target) t=$2 ;; --target-dir) d=$2 ;; esac
    shift
  done
  mkdir -p "$d/$t/release"
  cp engine.sh "$d/$t/release/cassist-engine"
  chmod 755 "$d/$t/release/cassist-engine"
fi''',
    'rustc': r'''echo "release: $(cat "$S/rust")"; echo "host: aarch64-unknown-linux-gnu"''',
    'cc': 'exit 0',
    'ffmpeg': 'exit 0',
    'aplay': r'''
echo "$*" >> "$S/aplay"
cat > "$S/aplay-input"
[ "$3" != missing ] || { echo "Unknown PCM missing" >&2; exit 1; }
[ "$3" != busy ] || { echo "Device or resource busy" >&2; exit 1; }''',
    'loginctl': 'cat "$S/linger"',
}
ENGINE = '''#!/bin/sh
# {label}
[ "$*" = "player status" ] || exit 64
[ -e {active} ] || exit 1
echo '{{"state":"{state}","track":null,"renderedPositionMs":0,"error":null,"presentation":null}}'
exit {code}
'''


class Interrupted(KeyboardInterrupt):
    pass


class PrivateInstallTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        """Commit a synthetic checkout once; each test copies the whole world."""
        temporary = tempfile.TemporaryDirectory(prefix='cassist-private-install-')
        cls.addClassCleanup(temporary.cleanup)
        cls.top = Path(temporary.name)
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
        cls.env = {'HOME': str(cls.home), 'PATH': str(cls.stubs), 'XDG_RUNTIME_DIR': str(cls.world / 'run'),
                   'XDG_CONFIG_HOME': str(cls.home / '.config'), 'RUSTFLAGS': '--bad', 'GIT_DIR': '/nonexistent'}
        for tool in TOOLS:
            (cls.stubs / tool).symlink_to(shutil.which(tool))
        for name, body in STUBS.items():
            path = cls.stubs / name
            path.write_text(f'#!/bin/sh\nS={shlex.quote(str(cls.state))}\nROOT={shlex.quote(str(cls.root))}\n{body}\n')
            path.chmod(0o755)
        for name, text in {'pid': '100', 'manager': 'running', 'linger': 'yes', 'rust': '1.2.3'}.items():
            (cls.state / name).write_text(text + '\n')
        (cls.music / 'song.flac').write_bytes(b'synthetic music')
        cls.git('init', '--quiet')
        (cls.checkout / '.github/workflows/scaffold.yml').write_text("env:\n  RUSTUP_TOOLCHAIN: '1.2.3'\n")
        cls.commits = {}
        for label, state, code in (('one', 'idle', 0), ('two', 'idle', 0), ('three', 'idle', 0), ('four', 'idle', 0),
                                   ('five', 'idle', 0), ('unhealthy', 'error', 1), ('crashloop', 'idle', 0)):
            (cls.checkout / 'engine.sh').write_text(ENGINE.format(
                label=label, state=state, code=code, active=shlex.quote(str(cls.state / 'active'))))
            cls.git('add', '.')
            cls.git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                    '-c', 'commit.gpgsign=false', 'commit', '--quiet', '-m', label)
            cls.commits[label] = cls.git('rev-parse', 'HEAD').strip()
        cls.git('checkout', '--quiet', '--detach', cls.commits['one'])
        cls.save_world('fresh')

    @classmethod
    def git(cls, *args):
        env = {'PATH': os.environ['PATH'], 'HOME': str(cls.top), 'GIT_CONFIG_NOSYSTEM': '1'}
        return subprocess.check_output(['git', '-C', str(cls.checkout), *args], env=env, text=True)

    @classmethod
    def save_world(cls, name):
        shutil.copytree(cls.world, cls.top / name, symlinks=True)

    @classmethod
    def load_world(cls, name):
        shutil.rmtree(cls.world, ignore_errors=True)
        shutil.copytree(cls.top / name, cls.world, symlinks=True)

    def setUp(self):
        self.load_world('fresh')

    def installer(self, at=None, action=None, **options):
        tool = Installer(self.checkout, **{'env': self.env, 'system': 'Linux', 'machine': 'aarch64',
                                           'uid': 1000, 'bits': 64, **options})
        tool.poll_seconds, tool.health_seconds = 0.001, 0.2
        tool.output, tool.steps = [], []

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
        self.assertTrue((self.state / 'active').exists() and (self.state / 'enabled').exists())
        self.assertTrue(self.installer().status())
        self.assert_music()

    def assert_removed(self):
        self.assertFalse(self.root.exists() or self.unit.exists())
        self.assertFalse((self.state / 'active').exists() or (self.state / 'enabled').exists())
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
        self.assertEqual(fetch, 'fetch --locked --target aarch64-unknown-linux-gnu toolchain=1.2.3 flags=unset')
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
        self.install(device='hw:CARD=Other')
        self.assertEqual(self.record()['active']['device'], 'hw:CARD=Other')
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
        for label in ('two', 'three', 'four', 'five'):
            self.upgrade_to(label)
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
        self.assertFalse((self.state / 'active').exists() or (self.state / 'enabled').exists())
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
                                  ('could not be opened', {'device': 'busy'}), ('cannot be run', {'ffmpeg': str(plain)}),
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

    def test_upgrade_accepts_a_device_held_by_our_own_player(self):
        self.install(device='default')
        aplay = self.stubs / 'aplay'
        aplay.write_text('#!/bin/sh\necho "Device or resource busy" >&2\nexit 1\n')
        self.upgrade_to('two')
        self.assert_running('two', 'one')

    def test_files_from_someone_else_are_refused(self):
        self.unit.parent.mkdir(parents=True)
        self.unit.write_text('[Service]\nExecStart=/bin/true\n')
        self.refuse('not created by this tool', self.install)
        self.assertIn('Nothing to remove', self.uninstall_output())
        self.assertTrue(self.unit.exists())
        self.unit.unlink()
        self.root.mkdir(parents=True)
        (self.root / 'mine').touch()
        self.refuse('no install record', self.install)
        self.refuse('no install record', lambda: self.installer().uninstall())
        (self.root / 'state.json').write_text('{}')
        self.refuse('damaged', self.install)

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
        lines = [line for line in self.unit.read_text().splitlines() if line.startswith('ExecStart')]
        self.assertEqual(len(lines), 1)
        self.assertTrue(lines[0].startswith('ExecStart=:"'))
        self.assertIn('ReadOnlyPaths=' + quote(f'-{library}'), self.unit.read_text().splitlines())
        for path in (library, ffmpeg):
            self.assertIn(quote(str(path)), lines[0])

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
        return pid

    def finish(self, pid):
        return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])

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
        self.each_step('fresh', self.install, lambda: self.assert_running('one'), settled)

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

    def wait_for(self, path):
        deadline = time.monotonic() + 10
        while not path.exists():
            self.assertLess(time.monotonic(), deadline, path)
            time.sleep(0.005)

    def test_concurrent_runs(self):
        waiting, release = self.world / 'waiting', self.world / 'release'

        def hold():
            waiting.touch()
            self.wait_for(release)
        pid = self.forked(lambda: self.install(self.installer(3, hold)))
        try:
            self.wait_for(waiting)
            for call in (self.install, lambda: self.installer().uninstall()):
                self.refuse('Another run', call)
        finally:
            release.touch()
            code = self.finish(pid)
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
        pid = self.forked(self.install)
        self.wait_for(self.state / 'cargo-started')
        os.kill(pid, signal.SIGKILL)
        self.assertEqual(self.finish(pid), -signal.SIGKILL)
        (self.state / 'slow-cargo').unlink()
        self.refuse('Another run', self.install)
        deadline = time.monotonic() + 10
        while True:
            try:
                self.install()
                break
            except Refused:
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.05)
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


if __name__ == '__main__':
    unittest.main()
