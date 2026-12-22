#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Put this checkout's local player on one owner machine, for one user.

Read docs/private-install.md first. docs/releases.md currently allows deployment
only through a GitHub Release, so install, upgrade and rollback refuse to run
unless a reviewed record on main names the owner's exception for this machine.
"""

import argparse
from contextlib import contextmanager
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import time

UNIT = 'cassist-player.service'
RUNTIME = 'cassist'  # The player's folder below XDG_RUNTIME_DIR.
UNIT_HEADER = '# Created by cassist tools/private-install. Changes here are overwritten.\n'
BINARY = 'cassist-engine'
TARGETS = {'aarch64': 'aarch64-unknown-linux-gnu', 'arm64': 'aarch64-unknown-linux-gnu',
           'x86_64': 'x86_64-unknown-linux-gnu'}
PIN_FILE = '.github/workflows/scaffold.yml'
# The owner's exception. Absent until the owner grants one and it is reviewed.
EXCEPTION_FILE = 'tools/private-install/owner-exception.json'
EXCEPTION_KEYS = {'schema', 'machine', 'owner', 'decision'}
SETTINGS = ('library', 'device', 'ffmpeg', 'aplay')
COMMIT = re.compile(r'(?:[0-9a-f]{40}|[0-9a-f]{64})\Z')
KEEP = 3  # Active, rollback and one more.
EMPTY = {'schema': 1, 'unit': None, 'active': None, 'previous': None, 'pending': None}
UNINSTALL = 'uninstall'
SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
# A build must not pick up compiler flags or wrappers from the caller's shell.
BUILD_ENV = {'HOME', 'PATH', 'LANG', 'TMPDIR', 'USER', 'LOGNAME', 'CARGO_HOME', 'RUSTUP_HOME',
             'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'NO_PROXY', 'http_proxy', 'https_proxy',
             'all_proxy', 'no_proxy', 'SSL_CERT_FILE', 'SSL_CERT_DIR'}


class Refused(Exception):
    """Something is missing or unsuitable; the requested change was not started."""

    def __init__(self, *problems):
        super().__init__('\n'.join(problems))
        self.problems = problems


class Failed(Exception):
    """The change started and did not work."""


def shown(value):
    return value if value.isprintable() else ascii(value)


def quote(value):
    """One systemd ExecStart word. The ':' prefix disables $ expansion separately."""
    value.encode('utf-8')
    if '\0' in value:
        raise ValueError('NUL cannot be an argument')
    # systemd also rejects Unicode noncharacters.
    if any(0xFDD0 <= ord(char) <= 0xFDEF or ord(char) & 0xFFFE == 0xFFFE for char in value):
        raise ValueError('Unicode noncharacters cannot be an argument')
    escaped = []
    for char in value:
        if char in '"\\':
            escaped.append('\\' + char)
        elif char == '%':
            escaped.append('%%')
        elif ord(char) < 32 or ord(char) == 127:
            escaped.append(f'\\x{ord(char):02x}')
        else:
            escaped.append(char)
    return '"' + ''.join(escaped) + '"'


def unit_header(root):
    """Names the install folder that owns the unit, so no other one can claim it."""
    return f'{UNIT_HEADER}# Install folder: {json.dumps(str(root))}\n'


def unit_text(binary, entry):
    words = ['player', 'serve']
    for name in SETTINGS:
        words += ['--' + name, quote(entry[name])]
    command = ':' + quote(str(binary)) + ' ' + ' '.join(words)
    # ProtectSystem=strict makes folders read-only to the player and its children,
    # except RuntimeDirectory and /tmp, where ALSA's dmix shares a socket with
    # other programs. The library is listed too, in case it is under /tmp; '-'
    # tolerates an unmounted drive. Devices stay visible for the sound card.
    library = quote('-' + entry['library'])
    # systemd must never delete the runtime folder: a player started by hand uses
    # the same one, and anything else in it is not ours.
    return unit_header(binary.parents[1]) + f'''[Unit]
Description=Cassist local player (private install)
StartLimitIntervalSec=120
StartLimitBurst=5

[Service]
Type=exec
ExecStart={command}
Restart=on-failure
RestartSec=5
TimeoutStartSec=30
TimeoutStopSec=15
KillMode=control-group
RuntimeDirectory={RUNTIME}
RuntimeDirectoryMode=0700
RuntimeDirectoryPreserve=yes
UMask=0077
TasksMax=128
NoNewPrivileges=yes
PrivateUsers=yes
ProtectSystem=strict
ReadWritePaths=/tmp
ReadOnlyPaths={library}
LockPersonality=yes
RestrictSUIDSGID=yes
RestrictNamespaces=yes
RestrictAddressFamilies=AF_UNIX
SystemCallArchitectures=native
SystemCallFilter=@system-service
SystemCallErrorNumber=EPERM

[Install]
WantedBy=default.target
'''


def digest(path):
    result = hashlib.sha256()
    with open(path, 'rb') as stream:
        for block in iter(lambda: stream.read(1 << 20), b''):
            result.update(block)
    return result.hexdigest()


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def valid_entry(entry):
    return (isinstance(entry, dict) and set(entry) == {'commit', *SETTINGS}
            and all(isinstance(value, str) for value in entry.values())
            and bool(COMMIT.match(entry['commit'])))


def real(path):
    return Path(os.path.realpath(path))


class Installer:
    poll_seconds = 1.0
    health_seconds = 45.0
    healthy_checks = 3
    build_seconds = 6 * 3600
    machine_id = Path('/etc/machine-id')
    mountinfo = Path('/proc/self/mountinfo')

    def __init__(self, checkout, env=None, system=None, machine=None, uid=None, bits=None):
        self.env = {key: value for key, value in (os.environ if env is None else env).items()
                    if not key.startswith('GIT_')}
        self.env['LC_ALL'] = 'C'
        self.checkout = str(checkout)
        self.system = system or platform.system()
        self.machine = machine or platform.machine()
        self.uid = os.geteuid() if uid is None else uid
        self.bits = bits or (64 if sys.maxsize > 2 ** 32 else 32)
        self.home = self.env.get('HOME', '')
        self.root = self.base('XDG_DATA_HOME', '.local/share') / 'cassist-private-player'
        self.versions = self.root / 'versions'
        self.current = self.root / 'current'
        self.state_file = self.root / 'state.json'
        self.build_dir = self.root / 'build'
        self.lock_file = self.root / 'lock'
        self.unit = self.base('XDG_CONFIG_HOME', '.config') / 'systemd/user' / UNIT
        self.lock_fd = None

    def base(self, variable, fallback):
        value = self.env.get(variable, '')
        # The XDG specification says to ignore relative values.
        return Path(value) if os.path.isabs(value) else Path(self.home or '/') / fallback

    def say(self, message):
        try:
            print(message, flush=True)
        except OSError:
            pass  # A lost terminal must not stop the player from being put back.

    def step(self, name):
        """Called between durable changes, so tests can interrupt at each one."""

    # Commands

    def run(self, argv, timeout, env=None, data=None, show_errors=False, cwd=None, keep=()):
        """Return (exit code or None on timeout, stdout, stderr), leaving no children."""
        try:
            child = subprocess.Popen(
                argv, env=self.env if env is None else env, cwd=cwd, start_new_session=True, pass_fds=keep,
                stdin=subprocess.DEVNULL if data is None else subprocess.PIPE,
                stdout=subprocess.PIPE, stderr=None if show_errors else subprocess.PIPE)
        except OSError as error:
            return 127, '', error.strerror or str(error)
        try:
            out, err = child.communicate(data, timeout)
        except BaseException as error:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait()
            for stream in (child.stdin, child.stdout, child.stderr):
                if stream:
                    try:
                        stream.close()
                    except OSError:
                        pass
            if isinstance(error, subprocess.TimeoutExpired):
                return None, '', f'no answer within {timeout:g} seconds'
            raise
        return child.returncode, out.decode(errors='replace'), (err or b'').decode(errors='replace')

    def systemctl(self, *args, timeout=60):
        return self.run(['systemctl', '--user', *args], timeout)

    def manage(self, *args):
        self.step('systemctl ' + args[0])
        code, _, err = self.systemctl(*args)
        if code != 0:
            raise Failed(f'systemctl --user {" ".join(args)} failed: {err.strip()[-500:]}')

    def service(self):
        names = ('LoadState', 'ActiveState', 'MainPID', 'NeedDaemonReload', 'FragmentPath')
        code, out, _ = self.systemctl('show', *(word for name in names for word in ('-p', name)), UNIT, timeout=10)
        return dict(line.split('=', 1) for line in out.splitlines() if '=' in line) if code == 0 else {}

    def git(self, *args):
        return self.run(['git', '--no-optional-locks', '-c', 'core.fsmonitor=false',
                         '-C', self.checkout, *args], 60)

    # Durable files. All temporary names are fixed; the lock makes that safe.

    def write(self, path, data, mode=0o600):
        self.step(f'write {path.name}')
        temporary = path.with_name(f'.{path.name}.tmp')
        self.unlink(temporary)
        fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode)
        with os.fdopen(fd, 'wb') as stream:
            if isinstance(data, bytes):
                stream.write(data)
            else:
                shutil.copyfileobj(data, stream, 1 << 20)
            stream.flush()
            os.fsync(stream.fileno())
        self.step(f'replace {path.name}')
        os.replace(temporary, path)
        sync_directory(path.parent)

    def unlink(self, path):
        try:
            os.unlink(path)
            return True
        except FileNotFoundError:
            return False

    def switch(self, commit):
        self.step('write current')
        temporary = self.root / '.current.tmp'
        self.unlink(temporary)
        os.symlink(f'versions/{commit}', temporary)
        self.step('replace current')
        os.replace(temporary, self.current)
        sync_directory(self.root)

    def load(self):
        """Read the saved state, or refuse a folder this tool did not create."""
        try:
            info = os.lstat(self.root)
        except FileNotFoundError:
            return dict(EMPTY)
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid():
            raise Refused(f'{shown(str(self.root))} is not a folder owned by you.')
        try:
            state = json.loads(self.state_file.read_bytes())
        except FileNotFoundError:
            try:
                strange = set(os.listdir(self.root)) - {'lock', '.state.json.tmp'}
            except FileNotFoundError:  # An uninstall removed the folder just now.
                strange = set()
            if strange:
                raise Refused(f'{shown(str(self.root))} has files but no install record. '
                              'This tool will not take it over; move that folder away first.') from None
            return dict(EMPTY)
        except (OSError, ValueError):
            state = None
        if (not isinstance(state, dict) or set(state) != set(EMPTY) or state['schema'] != 1
                or not (state['unit'] is None or isinstance(state['unit'], str))
                or not all(state[key] is None or valid_entry(state[key]) for key in ('active', 'previous'))
                or not (state['pending'] in (None, UNINSTALL) or valid_entry(state['pending']))):
            raise Refused(f'The install record {shown(str(self.state_file))} is damaged. Nothing was changed.')
        if state['unit'] is not None and real(state['unit']) != real(self.unit):
            raise Refused(f'This install put its service in {shown(state["unit"])}, but this run would use '
                          f'{shown(str(self.unit))}. Run it again with the XDG_CONFIG_HOME used to install.')
        return state

    def save(self, **changes):
        state = {**self.load(), 'unit': str(self.unit), **changes}
        self.write(self.state_file, json.dumps(state, indent=1, sort_keys=True).encode() + b'\n')
        return state

    @contextmanager
    def locked(self):
        for _ in range(20):
            self.root.parent.mkdir(parents=True, exist_ok=True)
            try:
                os.mkdir(self.root, 0o700)
            except FileExistsError:
                self.load()  # Refuse someone else's folder before adding a lock to it.
            try:
                fd = os.open(self.lock_file, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
            except FileNotFoundError:
                continue  # An uninstall removed the folder just now.
            try:
                try:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    raise Refused('Another run of this tool is still working. Wait for it to finish.') from None
                try:
                    same = os.path.samestat(os.fstat(fd), os.lstat(self.lock_file))
                except FileNotFoundError:
                    same = False
                if not same:
                    continue
                self.lock_fd = fd
                with self.unit_folder_locked():
                    yield
                self.leave_no_empty_root()
                return
            except Refused:
                self.leave_no_empty_root()
                raise
            finally:
                self.lock_fd = None
                os.close(fd)
        raise Refused('Another run of this tool keeps changing the install folder. Try again.')

    @contextmanager
    def unit_folder_locked(self):
        """Runs with different data folders share one unit file, so they need one lock."""
        self.unit.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(self.unit.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise Refused('Another run of this tool, with another data folder, is still working. '
                              'Wait for it to finish.') from None
            yield
        finally:
            os.close(fd)

    def leave_no_empty_root(self):
        """With the lock held: without an install record, the folder has no purpose."""
        try:
            if (os.path.lexists(self.state_file)
                    or not os.path.samestat(os.fstat(self.lock_fd), os.lstat(self.lock_file))):
                return
        except (OSError, TypeError):
            return  # We do not hold this folder's lock.
        self.step('remove folder')
        self.unlink(self.lock_file)
        try:
            os.rmdir(self.root)
        except OSError as error:
            if error.errno not in (errno.ENOTEMPTY, errno.EEXIST, errno.ENOENT):
                raise

    # Permission. This guards against mistakes; anyone who can edit this file or
    # the local git refs can get past it. It is not a security boundary.

    def require_exception(self):
        try:
            identity = self.machine_id.read_bytes().strip()
        except OSError:
            identity = b''
        if not identity:
            raise Refused('This machine has no readable machine ID, so no owner exception can name it.')
        # A one-way value: the repository is public and a machine ID is private.
        key = hashlib.sha256(b'cassist private install\n' + identity).hexdigest()
        advice = ('docs/releases.md allows deployment only through a GitHub Release. The owner must grant an '
                  f'exception, recorded in {EXCEPTION_FILE} and merged to main after review. '
                  f'This machine is {key}.')
        copies = [self.git('show', f'{commit}:{EXCEPTION_FILE}') for commit in ('refs/remotes/origin/main', 'HEAD')]
        if any(code != 0 for code, _, _ in copies):
            raise Refused(f'No owner exception is recorded on both main and this commit. {advice}')
        if copies[0][1] != copies[1][1]:
            raise Refused(f'The owner exception in this commit differs from the one on main. {advice}')
        try:
            record = json.loads(copies[0][1])
        except ValueError:
            record = None
        if (not isinstance(record, dict) or set(record) != EXCEPTION_KEYS or type(record['schema']) is not int
                or record['schema'] != 1
                or not all(isinstance(record[name], str) and record[name].strip()
                           for name in EXCEPTION_KEYS - {'schema'})):
            raise Refused(f'The recorded owner exception is not valid. {advice}')
        if record['machine'] != key:
            raise Refused(f'The recorded owner exception names another machine. {advice}')

    # Preflight: read-only, and collects every problem before refusing.

    def machine_problems(self):
        problems = []
        if self.system != 'Linux' or self.machine not in TARGETS or self.bits != 64:
            problems.append('This needs 64-bit Linux on arm64 or x86_64; '
                            f'this is {self.bits}-bit {self.system} on {self.machine}.')
        if self.uid == 0:
            problems.append('Run this as the ordinary user who will play music, not as root or with sudo.')
        if not os.path.isabs(self.home):
            problems.append('HOME is not set to a full path.')
        try:
            for path in (self.root, self.unit):
                quote(str(path))
        except ValueError:
            problems.append('Your home or data folder name is not valid UTF-8, which systemd cannot use.')
        # systemd rejects these in the program path itself, even when escaped.
        if any(char in '"\'\\' or ord(char) < 32 or ord(char) == 127 for char in str(self.root)):
            problems.append(f'systemd cannot start a program from {shown(str(self.root))}: '
                            'the path has a quote, backslash or control character.')
        return problems

    def manager_problems(self):
        runtime = self.env.get('XDG_RUNTIME_DIR', '')
        if not os.path.isabs(runtime) or not os.path.isdir(runtime):
            return ['XDG_RUNTIME_DIR is missing. Log in normally (a desktop or SSH login) and try again.']
        _, out, err = self.systemctl('is-system-running', timeout=10)
        if out.strip() not in ('running', 'degraded', 'starting', 'initializing'):
            return ['Your systemd user manager is not available: '
                    + shown((err.strip() or out.strip() or 'no answer')[:200])]
        return []

    def ours(self):
        """True if our unit file exists, False if absent; refuse one that is not from this install folder."""
        try:
            if not stat.S_ISREG(os.lstat(self.unit).st_mode):
                raise Refused(f'{shown(str(self.unit))} already exists and was not created by this tool.')
            with open(self.unit, 'rb') as stream:
                lines = stream.read(65536).split(b'\n')
        except FileNotFoundError:
            return False
        owner = None
        prefix = b'# Install folder: '
        if len(lines) > 2 and lines[0] + b'\n' == UNIT_HEADER.encode() and lines[1].startswith(prefix):
            try:
                owner = json.loads(lines[1][len(prefix):])
            except ValueError:
                pass
        if not isinstance(owner, str):
            raise Refused(f'{shown(str(self.unit))} already exists and was not created by this tool. '
                          'Move it away first if you do not need it.')
        self.same_root(owner, 'The service file')
        return True

    def same_root(self, owner, what):
        if '\0' in owner or real(owner) != real(self.root):
            raise Refused(f'{what} {UNIT} belongs to the install in {shown(owner)}, not to '
                          f'{shown(str(self.root))}. Run this again with the XDG_DATA_HOME used to install it.')

    def guard(self):
        """Refuse unless the unit, on disk and in systemd, is absent or belongs to this install folder.

        Call before anything that writes, stops or removes. Returns whether the unit file exists.
        """
        for _, _, mountpoint in self.mounts():
            for place in (self.root, Path(self.env.get('XDG_RUNTIME_DIR') or '/run') / RUNTIME):
                if mountpoint == real(place) or real(place) in mountpoint.parents:
                    raise Refused(f'Something is mounted at {shown(str(mountpoint))}, inside a folder this tool '
                                  'manages. Unmount it first, so that its files cannot be removed.')
        present = self.ours()
        # systemd must look where we write, or enable, disable and removal go wrong.
        code, out, _ = self.run(['busctl', '--user', '--json=short', 'get-property', 'org.freedesktop.systemd1',
                                 '/org/freedesktop/systemd1', 'org.freedesktop.systemd1.Manager', 'UnitPath'], 10)
        try:
            folders = [real(path) for path in json.loads(out)['data']] if code == 0 else []
        except (ValueError, KeyError, TypeError):
            folders = []
        if not folders:
            raise Refused('Your systemd user manager did not say (through busctl) where it looks for services.')
        if real(self.unit.parent) not in folders:
            raise Refused(f'Your systemd user manager does not look for services in {shown(str(self.unit.parent))}. '
                          'Its XDG_CONFIG_HOME is different; use the same value here.')
        service = self.service()
        if 'LoadState' not in service or 'ActiveState' not in service:
            raise Refused(f'Your systemd user manager did not describe {UNIT}.')
        stopped = service['ActiveState'] in ('inactive', 'failed')
        fragment = service.get('FragmentPath')
        if fragment and real(fragment) != real(self.unit):
            raise Refused(f'systemd already has {UNIT} from {shown(fragment)}, which this tool did not create.')
        code, out, _ = self.systemctl('show', '-p', 'ExecStart', '--value', UNIT, timeout=10)
        program = re.match(r'\{ path=(.*?) ; argv\[\]=', out, re.S)
        if code == 0 and program:
            if not program[1].endswith(f'/current/{BINARY}'):
                raise Refused(f'The {UNIT} loaded in systemd runs {shown(program[1])}, which is not this install.')
            self.same_root(program[1][:-len(f'/current/{BINARY}')], 'The loaded service')
        elif service['LoadState'] == 'masked' or not stopped:
            raise Refused(f'systemd has a {service["LoadState"]} {UNIT} that this tool cannot identify as its own. '
                          f'If it is yours, check it with: systemctl --user status {UNIT}')
        return present

    def mounts(self):
        """[(device, folder within that filesystem, mount point)], in mount order."""
        def path(field):
            return Path(os.fsdecode(re.sub(rb'\\([0-7]{3})', lambda match: bytes([int(match[1], 8)]), field)))
        try:
            rows = [line.split(b' ') for line in self.mountinfo.read_bytes().splitlines()]
            result = [(row[2], path(row[3]), path(row[4])) for row in rows]
        except (OSError, IndexError):
            result = []
        if not result:
            raise Refused('The list of mounted drives could not be read, so folders cannot be compared safely.')
        return result

    def within(self, inner, outer, mounts):
        """Whether inner is outer or below it: by name, by inode, or through a bind mount."""
        def identity(path):
            try:
                info = os.stat(path)
                return info.st_dev, info.st_ino
            except OSError:
                return None

        def origin(path):
            device, base, mountpoint = max(
                (mount for mount in mounts if mount[2] == path or mount[2] in path.parents),
                key=lambda mount: len(mount[2].parts), default=(None, Path('/'), Path('/')))
            return device, base / path.relative_to(mountpoint)
        inner, outer = real(inner), real(outer)
        if inner == outer or outer in inner.parents:
            return True
        wanted = identity(outer)
        if wanted and any(identity(path) == wanted for path in (inner, *inner.parents)):
            return True
        (device, place), (other, above) = origin(inner), origin(outer)
        return device is not None and device == other and (place == above or above in place.parents)

    def hand_started(self):
        """Whether a player outside our service holds the lock on the socket folder."""
        if self.service().get('ActiveState') == 'active':
            return False  # The lock is our own player's; it allows only one.
        try:
            fd = os.open(Path(self.env.get('XDG_RUNTIME_DIR') or '/run') / RUNTIME,
                         os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
        except FileNotFoundError:
            return False
        try:
            fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        finally:
            os.close(fd)
        return False

    def refuse_hand_started(self):
        if self.hand_started():
            raise Refused('A player that this tool did not start is running, and only one can. Stop it first.')

    def setting_problems(self, entry):
        problems = []
        for name in SETTINGS:
            try:
                quote(entry[name])
            except ValueError:
                problems.append(f'The {name} value is not valid UTF-8 text, which systemd cannot represent.')
        if problems:
            return problems
        for name in ('ffmpeg', 'aplay'):
            path = entry[name]
            if not path:
                problems.append(f'{name} was not found. Install it, or give its location with --{name}.')
            elif not os.path.isfile(path) or not os.access(path, os.X_OK):
                problems.append(f'{name} at {shown(path)} is missing or cannot be run.')
        library = entry['library']
        # Unlike ExecStart, systemd's ReadOnlyPaths does not decode \x escapes.
        if any(ord(char) < 32 or ord(char) == 127 for char in library):
            problems.append(f'The music folder {shown(library)} has a line break or control character in its '
                            'name, so systemd could not keep it read-only. Rename it or use a link to it.')
        try:
            with os.scandir(library) as entries:
                next(entries, None)
            if not os.access(library, os.R_OK | os.X_OK):
                raise PermissionError(errno.EACCES, 'Permission denied')
        except OSError as error:
            problems.append(f'The music folder {shown(library)} cannot be read: {error.strerror}.')
        else:
            # Everything this tool or systemd may remove. logind empties the whole
            # runtime folder at logout.
            places = (self.root, self.unit.parent, Path(self.env.get('XDG_RUNTIME_DIR') or '/run'),
                      Path(f'/run/user/{self.uid}'))
            try:
                mounts = self.mounts()
                for path in places:
                    if self.within(library, path, mounts) or self.within(path, library, mounts):
                        problems.append(f'The music folder {shown(library)} overlaps {shown(str(path))}, where files '
                                        'are written and removed. Choose the folder that holds only music.')
                        break
            except Refused as error:
                problems += error.problems
        device = entry['device']
        if not device or device.startswith('-') or not device.isprintable():
            problems.append('The audio device name is empty or unusable.')
        elif entry['aplay'] and os.access(entry['aplay'], os.X_OK):
            # A tenth of a second of digital silence proves the device opens.
            code, _, err = self.run([entry['aplay'], '-q', '-D', device, '-t', 'raw', '-f', 'S16_LE',
                                     '-r', '48000', '-c', '2', '-'], 5, data=bytes(19200))
            busy = 'busy' in err.lower() and self.service().get('ActiveState') == 'active'
            if code != 0 and not busy:  # Our own running player may hold the device.
                problems.append(f'The audio device {shown(device)} could not be opened: '
                                + shown(' '.join(err.split())[:300] or f'aplay exit {code}'))
        return problems

    def source_problems(self):
        """Check the checkout and toolchain; sets commit, pin and build environment."""
        problems = []
        self.commit = self.pin = ''
        code, out, err = self.git('rev-parse', '--verify', 'HEAD^{commit}')
        if code != 0 or not COMMIT.match(out.strip()):
            return [f'{shown(self.checkout)} is not a usable git checkout with a commit: {err.strip()[-300:]}']
        self.commit = out.strip()
        code, out, err = self.git('status', '--porcelain', '--untracked-files=all', '--ignore-submodules=none')
        if code != 0:
            problems.append(f'git could not check for uncommitted changes: {err.strip()[-300:]}')
        elif out:
            problems.append(f'The checkout has {len(out.splitlines())} uncommitted or untracked file(s). '
                            'Only a clean, committed checkout can be installed.')
        # CI's pin is the repository's one Rust version; do not keep a second.
        code, out, _ = self.git('show', f'{self.commit}:{PIN_FILE}')
        pin = re.search(r"^  RUSTUP_TOOLCHAIN: '(\d+\.\d+\.\d+)'$", out, re.M) if code == 0 else None
        if not pin:
            problems.append(f'The Rust version pin is missing from {PIN_FILE} in this commit.')
            return problems
        self.pin = pin[1]
        cargo_bin = Path(self.env.get('CARGO_HOME') or Path(self.home) / '.cargo') / 'bin'
        self.build_env = {key: value for key, value in self.env.items() if key in BUILD_ENV}
        self.build_env.update(PATH=self.env.get('PATH', '') + os.pathsep + str(cargo_bin), LC_ALL='C',
                              RUSTUP_TOOLCHAIN=self.pin, RUSTUP_AUTO_INSTALL='0')
        path = self.build_env['PATH']
        for tool in ('cargo', 'rustc', 'cc'):
            if not shutil.which(tool, path=path):
                problems.append(f'{tool} was not found; it is needed to build the player.')
        self.cargo = shutil.which('cargo', path=path)
        rustc = shutil.which('rustc', path=path)
        if self.cargo and rustc:
            _, version, _ = self.run([rustc, '-vV'], 30, env=self.build_env)
            _, cargo_version, _ = self.run([self.cargo, '--version'], 30, env=self.build_env)
            fields = dict(line.split(': ', 1) for line in version.splitlines() if ': ' in line)
            if fields.get('release') != self.pin or cargo_version.split()[1:2] != [self.pin]:
                problems.append(f'Rust {self.pin} is not installed; the build uses exactly that version.')
            elif fields.get('host') != TARGETS.get(self.machine):
                problems.append(f'Rust is for {fields.get("host")}, which does not match this machine.')
        return problems

    def preflight(self, entry, source=False):
        problems = self.machine_problems()
        checks = [self.load, self.ours]
        if self.system == 'Linux':
            manager = self.manager_problems()
            problems += manager
            if not manager:
                checks = [self.load, self.guard, self.refuse_hand_started]
        for check in checks:
            try:
                check()
            except Refused as error:
                problems += error.problems
        problems += self.setting_problems(entry)
        if source:
            problems += self.source_problems()
        if problems:
            raise Refused(*problems)

    # Versions

    def intact(self, commit):
        folder = self.versions / commit
        try:
            manifest = json.loads((folder / 'manifest.json').read_bytes())
            return manifest['commit'] == commit and manifest['sha256'] == digest(folder / BINARY)
        except (OSError, ValueError, KeyError, TypeError):
            return False

    def clear_build(self):
        if self.build_dir.is_symlink():
            raise Failed(f'{shown(str(self.build_dir))} is a link; this tool will not follow or remove it.')
        if self.build_dir.exists():
            self.step('clear build')
            shutil.rmtree(self.build_dir)

    def build(self):
        """Build the commit itself, not the working files, then store it by commit."""
        if self.intact(self.commit):
            self.say(f'Version {self.commit[:12]} is already built and its digest matches.')
            return
        self.clear_build()
        source, output = self.build_dir / 'source', self.build_dir / 'target'
        self.step('create build')
        source.mkdir(parents=True, mode=0o700)
        archive = self.build_dir / 'source.tar'
        code, _, err = self.git('archive', '--format=tar', f'--output={archive}', self.commit)
        if code != 0:
            raise Failed(f'git could not export the commit: {err.strip()[-300:]}')
        with tarfile.open(archive) as stream:
            # Python before 3.11.4 lacks the filter; this archive is our own commit.
            stream.extractall(source, **({'filter': 'data'} if hasattr(tarfile, 'data_filter') else {}))
        target = TARGETS[self.machine]
        self.say(f'Building {self.commit[:12]} with Rust {self.pin}. This can take a long time on a small machine.')
        for args in (['fetch', '--locked', '--target', target],
                     ['build', '--locked', '--offline', '--release', '--package', 'cassist-engine',
                      '--bin', BINARY, '--target', target, '--target-dir', str(output)]):
            self.step('cargo ' + args[0])
            # Cargo shares the lock, so if this tool is killed, no other run can
            # start until the orphaned build has ended.
            code, _, err = self.run([self.cargo, *args], self.build_seconds, env=self.build_env,
                                    show_errors=True, cwd=source, keep=(self.lock_fd,))
            if code != 0:
                raise Failed(f'cargo {args[0]} failed (exit {code}). {err}'.strip())
        built = output / target / 'release' / BINARY
        if built.is_symlink() or not built.is_file():
            raise Failed('The build finished without producing the player.')
        expected = digest(built)
        folder = self.versions / self.commit
        self.step('create version')
        folder.mkdir(parents=True, exist_ok=True, mode=0o700)
        self.unlink(folder / 'manifest.json')  # The manifest goes last: it marks a complete version.
        with open(built, 'rb') as stream:
            self.write(folder / BINARY, stream, 0o500)
        if digest(folder / BINARY) != expected:
            raise Failed('The stored player does not match the one just built. The disk may be faulty.')
        self.write(folder / 'manifest.json', json.dumps(
            {'commit': self.commit, 'sha256': expected, 'target': target, 'toolchain': self.pin},
            indent=1, sort_keys=True).encode() + b'\n')
        sync_directory(self.versions)
        self.clear_build()
        self.say(f'Built {self.commit[:12]}, SHA-256 {expected}.')

    def stored(self):
        try:
            return [path for path in self.versions.iterdir()
                    if COMMIT.match(path.name) and path.is_dir() and not path.is_symlink()]
        except FileNotFoundError:
            return []

    def remove_version(self, folder):
        self.step('remove version')
        for name in ('manifest.json', BINARY, '.manifest.json.tmp', f'.{BINARY}.tmp'):
            self.unlink(folder / name)
        try:
            os.rmdir(folder)
        except OSError:
            self.say(f'Left {shown(str(folder))}: it holds files this tool did not create.')

    def prune(self):
        """Keep active, rollback and the newest others up to KEEP; drop partial ones."""
        state = self.load()
        needed = {state[key]['commit'] for key in ('active', 'previous') if state[key]}
        spare = []
        for folder in self.stored():
            if folder.name in needed:
                continue
            try:
                spare.append(((folder / 'manifest.json').stat().st_mtime_ns, folder))
            except FileNotFoundError:
                self.remove_version(folder)
        spare.sort(reverse=True)
        for _, folder in spare[max(0, KEEP - max(2, len(needed))):]:
            self.remove_version(folder)

    # Service

    def binary(self, entry):
        return self.versions / entry['commit'] / BINARY

    def healthy(self, entry):
        """Return '' once the player stays up and healthy, else the last reason."""
        deadline = time.monotonic() + self.health_seconds
        streak, last_pid = 0, None
        while True:
            service = self.service()
            pid, active = service.get('MainPID'), service.get('ActiveState')
            reason = f'the service is {active or "unknown"}'
            if active in ('failed', 'inactive'):
                return reason
            good = False
            if active == 'active' and pid not in (None, '0'):
                code, out, err = self.run([str(self.binary(entry)), 'player', 'status'], 5)
                try:
                    answer = json.loads(out)
                except ValueError:
                    answer = None
                good = code == 0 and isinstance(answer, dict) and 'state' in answer
                reason = f'the player is not healthy (status exit {code}) {shown((out or err).strip()[:300])}'
            # The same process must stay healthy, or a crash loop could pass.
            streak = (streak + 1 if pid == last_pid else 1) if good else 0
            last_pid = pid
            if streak >= self.healthy_checks:
                return ''
            if good:
                reason = 'the player keeps restarting'
            if time.monotonic() >= deadline:
                return reason
            time.sleep(self.poll_seconds)

    def apply(self, entry):
        self.guard()
        self.refuse_hand_started()
        self.switch(entry['commit'])
        self.write(self.unit, unit_text(self.current / BINARY, entry).encode())
        self.manage('daemon-reload')
        self.guard()  # systemd must now have loaded this file, not another one.
        self.manage('enable', UNIT)
        self.systemctl('reset-failed', UNIT)
        self.manage('restart', UNIT)
        self.step('check health')

    def applied(self, entry):
        """Whether everything already matches, so a repeat need not stop the music."""
        try:
            matches = (self.intact(entry['commit']) and os.readlink(self.current) == f'versions/{entry["commit"]}'
                       and self.unit.read_bytes() == unit_text(self.current / BINARY, entry).encode())
        except OSError:
            return False
        return (matches and self.service().get('NeedDaemonReload') == 'no'
                and self.systemctl('is-enabled', UNIT)[0] == 0 and not self.healthy(entry))

    def remove_service(self):
        if self.guard():
            self.manage('disable', '--now', UNIT)
        # Also covers a run interrupted after the unit file was removed.
        self.systemctl('stop', UNIT)
        if self.service().get('ActiveState') not in ('inactive', 'failed'):
            raise Failed('The player service did not stop, so nothing it uses was removed.')
        self.step('remove unit')
        self.unlink(self.unit.with_name(f'.{UNIT}.tmp'))
        if self.unlink(self.unit):
            sync_directory(self.unit.parent)
        self.manage('daemon-reload')
        self.systemctl('reset-failed', UNIT)
        self.step('remove current')
        self.unlink(self.root / '.current.tmp')
        if self.current.is_symlink():
            self.unlink(self.current)

    def restore(self, state):
        """Go back to the last healthy version; returns a sentence saying what happened."""
        active = state['active']
        if active is None:
            self.remove_service()
            self.save(active=None, previous=state['previous'], pending=None)
            return 'There was no earlier version, so the service was removed.'
        self.apply(active)
        reason = self.healthy(active)
        self.save(active=active, previous=state['previous'], pending=None)
        if reason:
            return f'Version {active["commit"][:12]} was put back, but {reason}.'
        return f'Version {active["commit"][:12]} was put back and is healthy.'

    def recover(self):
        """Settle whatever an interrupted run left, before doing anything new."""
        state = self.load()
        if state['pending'] == UNINSTALL:
            self.say('Finishing an uninstall that was interrupted.')
            self.remove_files()
        elif state['pending']:
            self.say('An earlier run was interrupted. Putting things back first.')
            try:
                self.say(self.restore(state))
            except Failed as error:
                # Still marked pending. A damaged version must not block its replacement.
                self.say(f'That did not work: {error}')
        if not self.state_file.exists():
            self.save()
        self.clear_build()
        self.prune()

    def activate(self, target):
        """Switch to target, or put the active version back. The state write is the commit point."""
        if not self.intact(target['commit']):
            raise Failed(f'The stored version {target["commit"][:12]} is missing or damaged.')
        before = self.load()
        old = before['active']
        try:
            self.save(pending=target)
            self.apply(target)
            reason = self.healthy(target)
            if reason:
                raise Failed(f'Version {target["commit"][:12]} did not start properly: {reason}.')
            self.save(active=target, pending=None,
                      previous=before['previous'] if old in (None, target) else old)
        except BaseException as error:
            with shielded():
                self.say('The change did not finish. Putting things back.')
                try:
                    if old == target and isinstance(error, Failed):
                        self.save(**before)
                        outcome = 'It was already the active version, so there was nothing to put back.'
                    else:
                        outcome = self.restore(before)
                except (Failed, Refused, OSError) as second:
                    outcome = f'Putting the earlier version back also failed: {second} Run the same command again.'
            if isinstance(error, (Failed, Refused, OSError)):
                raise Failed(f'{error} {outcome}\nFor details: journalctl --user -u {UNIT}') from error
            self.say(outcome)
            raise
        self.step('committed')

    # Commands for the owner

    def deploy(self, settings, expected=None):
        self.preflight(settings, source=True)
        entry = {**settings, 'commit': self.commit}
        with self.locked():
            self.guard()
            self.unchanged(expected)
            self.recover()
            state = self.load()
            if state['active'] == entry and not state['pending'] and self.applied(entry):
                self.say(f'Version {self.commit[:12]} is already installed and healthy. Nothing to do.')
            else:
                try:
                    self.build()
                    self.activate(entry)
                finally:
                    with shielded():
                        self.clear_build()
                        self.prune()
                self.say(f'Version {self.commit[:12]} is installed and healthy.')
        self.explain_linger()

    def unchanged(self, expected):
        now = self.load()
        if expected and any(now[key] != expected[key] for key in ('active', 'previous')):
            raise Refused('Another run changed the install while this one was checking. Try again.')

    def install(self, library, device, ffmpeg=None, aplay=None):
        self.require_exception()
        def tool(name, given):
            found = given or shutil.which(name, path=self.env.get('PATH', ''))
            return os.path.abspath(found) if found else ''
        self.deploy({'library': os.path.abspath(library) if library else '', 'device': device,
                     'ffmpeg': tool('ffmpeg', ffmpeg), 'aplay': tool('aplay', aplay)})

    def installed(self):
        state = self.load()
        if not state['active'] or state['pending'] == UNINSTALL:
            raise Refused('The player is not installed. Use install first.')
        return state

    def upgrade(self):
        self.require_exception()
        state = self.installed()
        self.deploy({name: state['active'][name] for name in SETTINGS}, state)

    def rollback(self):
        self.require_exception()
        state = self.installed()
        target = state['previous']
        if not target:
            raise Refused('There is no earlier version to go back to.')
        if not self.intact(target['commit']):
            raise Refused(f'The earlier version {target["commit"][:12]} is missing or damaged.')
        self.preflight(target)
        with self.locked():
            self.guard()
            self.unchanged(state)
            self.recover()
            self.activate(target)
            self.say(f'Went back to version {target["commit"][:12]}. Run rollback again to undo this.')

    def status(self):
        """Read-only. True only when the installed player is healthy."""
        state = self.load()
        self.ours()
        if state['pending']:
            self.say('A run is in progress or was interrupted. If none is running, repeat the last command.')
        active = state['active']
        if not active:
            self.say('Not installed.')
            return False
        self.say(f'Active version: {active["commit"]}')
        self.say('Rollback version: ' + (state['previous']['commit'] if state['previous'] else 'none'))
        for name in SETTINGS:
            self.say(f'{name}: {shown(active[name])}')
        problems = self.manager_problems()
        if not problems and not self.intact(active['commit']):
            problems.append('The installed player file is missing or damaged.')
        if not problems:
            service = self.service()
            self.say(f'Service: {service.get("ActiveState", "unknown")}')
            code, out, err = self.run([str(self.binary(active)), 'player', 'status'], 5)
            self.say(f'Player: {shown((out or err).strip()[:2000])}')
            if service.get('ActiveState') != 'active' or code != 0:
                problems.append('The player is not healthy.')
            self.explain_linger()
        for problem in problems:
            self.say(problem)
        return not problems and not state['pending']

    def remove_files(self):
        self.remove_service()
        self.clear_build()
        for folder in self.stored():
            self.remove_version(folder)
        self.step('remove versions')
        try:
            os.rmdir(self.versions)
        except FileNotFoundError:
            pass
        except OSError:
            self.say(f'Left {shown(str(self.versions))}: it holds files this tool did not create.')
        self.step('remove state')
        self.unlink(self.root / '.state.json.tmp')
        self.unlink(self.state_file)

    def uninstall(self):
        problems = self.machine_problems()
        if not problems:
            problems = self.manager_problems()
        if problems:
            raise Refused(*problems)
        self.load()
        unit = self.guard()
        if not self.root.exists() and not unit:
            self.say('Nothing to remove.')
            return
        with self.locked():
            self.guard()
            self.save(pending=UNINSTALL)
            self.remove_files()
        self.say('The player was removed. Your music folder was not touched.')

    def explain_linger(self):
        code, out, _ = self.run(['loginctl', 'show-user', str(self.uid), '--property=Linger', '--value'], 10)
        answer = out.strip() if code == 0 else ''
        if answer == 'yes':
            return
        start = ('After a restart the player waits until you log in, and it stops when you log out'
                 if answer == 'no' else 'It is unclear whether the player starts after a restart without a login')
        self.say(f'{start}. To let it run without a login, this account needs "lingering" '
                 '(loginctl enable-linger). That affects all of your user services, so this tool '
                 'did not change it.')


@contextmanager
def shielded():
    """Finish putting things back even if asked to stop again."""
    handlers = {number: signal.signal(number, signal.SIG_IGN) for number in SIGNALS}
    try:
        yield
    finally:
        for number, handler in handlers.items():
            signal.signal(number, handler)


def stop(number, _frame):
    raise KeyboardInterrupt(signal.Signals(number).name)


def parser():
    result = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = result.add_subparsers(dest='command', required=True)
    install = commands.add_parser('install', help='install this commit, or change the settings')
    install.add_argument('--library', required=True, help='music folder; only ever read')
    install.add_argument('--device', required=True, help='ALSA device name, for example default')
    install.add_argument('--ffmpeg', help='location of ffmpeg if it is not on PATH')
    install.add_argument('--aplay', help='location of aplay if it is not on PATH')
    commands.add_parser('upgrade', help='move to this commit, keeping the settings')
    commands.add_parser('rollback', help='go back to the version before')
    commands.add_parser('status', help='show what is installed and whether it is healthy')
    commands.add_parser('uninstall', help='remove everything this tool created')
    return result


def main(argv=None, installer=None):
    """Exit 0 for success, 1 for failure or unhealthy, 2 for a refusal, 130 if interrupted."""
    args = vars(parser().parse_args(argv))
    command = args.pop('command')
    installer = installer or Installer(Path(__file__).resolve().parents[2])
    handlers = {number: signal.signal(number, stop) for number in SIGNALS}
    try:
        return 1 if getattr(installer, command)(**args) is False else 0
    except Refused as error:
        print('Not done:', *(f'- {problem}' for problem in error.problems), sep='\n', file=sys.stderr)
        return 2
    except (Failed, OSError) as error:
        print(f'Failed: {error}', file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        print('Stopped. Run the same command again to continue safely.', file=sys.stderr)
        return 130
    finally:
        for number, handler in handlers.items():
            signal.signal(number, handler)


if __name__ == '__main__':
    raise SystemExit(main())
