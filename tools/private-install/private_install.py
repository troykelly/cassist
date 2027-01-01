#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Install cassist's local player on this computer, for one user.

From a release folder it installs the player beside it. From a checkout it builds the
player first. The guide is docs/private-install.md.
"""

import argparse
from contextlib import contextmanager
from datetime import date
import errno
import fcntl
import hashlib
import ipaddress
import itertools
import json
import os
from pathlib import Path
import platform
import re
import select
import shlex
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
from typing import NamedTuple

UNIT = 'cassist-player.service'
SOCKET = 'cassist-player.socket'  # Only with network control. The service pulls it in.
OLDEST_PYTHON = (3, 11)  # Debian 12 has it. Nothing older was tried.
OLDEST_SYSTEMD = 252  # Older ones do not promise this protection to user services.
RUNTIME = 'cassist'  # The player's folder below XDG_RUNTIME_DIR.
UNIT_HEADER = '# Created by cassist tools/private-install. Changes here are overwritten.\n'
BINARY = 'cassist-engine'
SCRATCH = '.cassist-private-install-scratch'  # Marks the build folder as this tool's to delete.
TARGETS = {'aarch64': 'aarch64-unknown-linux-gnu', 'arm64': 'aarch64-unknown-linux-gnu',
           'x86_64': 'x86_64-unknown-linux-gnu'}
PIN_FILE = '.github/workflows/scaffold.yml'
SETTINGS = ('library', 'device', 'ffmpeg', 'aplay')
ENTRY_KEYS = {'commit', 'version', 'mount', 'place', 'sound', 'lan', 'key', *SETTINGS}
LAN_KEYS = {'address', 'port', 'state'}
LAN_PORT = 8443  # Unless the owner gives another one.
# In the manifest of a version that has network control and "--lan-listener none". Before that option it was true.
KNOWS_LAN = 2
# If this is ever False again, every command that changes the install closes the port: see lan_verdict().
LAN_OFFERED = True
# Addresses that the player accepts, but that are of no use. Only lan_on() refuses them, so that tests of the units
# can use 127.0.0.1. No command or option gets past lan_on().
UNREACHABLE = {**dict.fromkeys(('127.0.0.0/8', '::1/128'), 'only this machine itself can reach it'),
               '169.254.0.0/16': 'a machine gives itself such an address, and it can change at any time'}
LAN_FILES = {  # What the player makes in its state folder. A test compares this with its source.
    'identity': ('key.der', 'certificate.der', 'certificate.old', 'addresses.der', 'networks.json', 'web.json',
                 'web.tmp', 'sendspin.json', 'sendspin.tmp', 'backup.time', 'backup.tmp', 'volume', 'volume.tmp',
                 'new.tmp'),
    'pairings': ('controllers.json', 'controllers.json.tmp', 'restore.mark', 'restore.new')}
LAN_FOLDERS = set(LAN_FILES)
# A list of paired devices that was put aside, by begin-anew or by hand as the player's own messages say it. Any other
# name is an owner's own copy. The Debian package deletes the same names.
PUT_ASIDE = re.compile(r'pairings-old(-[0-9]{8}-[1-9][0-9]*)?\Z')
OLD_LIST = 'pairing_store_old_version'  # The player's word for a list that only earlier versions could read.
BEGIN_ANEW = ('The list of paired devices is from an earlier version, and this one cannot read it. It was not changed, '
              'and the music plays. To begin a new list, run begin-anew. Then pair every device again.')
COMMIT = re.compile(r'(?:[0-9a-f]{40}|[0-9a-f]{64})\Z')
# As release/versions.py reads and writes them: YYYY.MM.DD.N, or a preview of that. This
# file is alone in a release, so it cannot use that module; a test compares the two.
VERSION = re.compile(r'(\d{4})\.(\d\d)\.(\d\d)\.([1-9]\d{0,19})(?:-preview\.([1-9]\d{0,19}))?', re.ASCII)
RELEASE_FILE = 'release.json'  # Beside this tool in a release folder, and never in a checkout.
RELEASE_PAPERS = ('LICENSE', 'THIRD-PARTY-NOTICES.txt', 'rust-sbom.json')
RELEASE_KEYS = {'schema', 'version', 'commit', 'target', 'sha256', 'network_control', 'installer_sha256'}
REPOSITORY = 'https://github.com/troykelly/cassist'
KEEP = 3  # Active, rollback and one more.
# 'pending' is None, a version entry or UNINSTALL. 'unit_digest' is None, a digest or
# RESTART_DUE. A new field, or a new word in either, needs a higher schema: older
# versions would misread the record, and they write UNINSTALL into 'pending'.
# Schema 2 added RESTART_DUE, schema 3 'sound' in version entries, and schema 4 'lan':
# None if network control is off, else its address, port and state folder. 'lan_off' is
# the port that was open last, and whether it was proven closed; until then, network
# control must be off, whatever an entry says. 'delete_pairings' is part of an uninstall
# that has started. 'place' is where the music is on its drive: see music_place(). Older
# ones are still read, and become 6 when written. Schema 5 added 'version' in version
# entries: that of the release, or '' for one that was built from a checkout. Schema 6
# added 'key': the state folder if network control is off and the player still guards the
# key in it, else None. The unit is made from the entry alone, so it must be in there.
EMPTY = {'schema': 6, 'unit': None, 'unit_digest': None, 'command': None, 'active': None, 'previous': None,
         'pending': None, 'lan_off': None, 'delete_pairings': False}
UNINSTALL = 'uninstall'
# In place of the unit's digest until a player started from that unit was healthy.
RESTART_DUE = 'restart due'
SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
# A build must not pick up compiler flags or wrappers from the caller's shell.
BUILD_ENV = {'HOME', 'PATH', 'LANG', 'TMPDIR', 'USER', 'LOGNAME', 'RUSTUP_HOME',
             'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'NO_PROXY', 'http_proxy', 'https_proxy',
             'all_proxy', 'no_proxy', 'SSL_CERT_FILE', 'SSL_CERT_DIR'}
# io_uring can open network connections that RestrictAddressFamilies does not see,
# and @system-service allows it. Nothing here needs it.
IO_URING = ('io_uring_setup', 'io_uring_enter', 'io_uring_register')
# System V and message queue calls reach other programs of this user. Only ALSA's dmix
# would need them, and it is refused.
IPC = ('shmget', 'shmat', 'shmdt', 'shmctl', 'semget', 'semop', 'semtimedop', 'semctl', 'msgget', 'msgsnd', 'msgrcv',
       'msgctl', 'mq_open', 'mq_unlink', 'mq_timedsend', 'mq_timedreceive', 'mq_notify', 'mq_getsetattr')
# LimitCORE keeps the player's memory, which can hold the key for network control, out
# of core files. It does not stop a crash handler that the kernel pipes dumps to; the
# player itself prevents those once it has a key.
# The service's protection, except the lines for its music folder and its sound. The
# order matters: the first SystemCallFilter line decides that only listed calls are
# allowed, and the others take some away. The other way round, everything else would
# be allowed. ProtectSystem=strict leaves /home, /root and /run/user writable, so
# ProtectHome is needed too. RuntimeDirectory stays writable. Read-only does not stop
# a program from connecting to a socket, and through the user's D-Bus, systemd, tmux
# or Docker it could start others outside this protection. So the folders with
# sockets, terminals and other devices are empty but for what the player needs, and a
# network of its own hides the sockets that have no file. Naming single paths to block
# instead would always miss some, and can stop the service: systemd fails on a link
# into a folder that this user may not open.
# Not RestrictSUIDSGID=yes: systemd then blocks openat2() altogether, because it cannot
# look into its arguments, and the player opens every music file with it. No installed
# player could play. NoNewPrivileges stays, so set-user-ID files gain nothing in here.
BLOCKS_MUSIC = 'RestrictSUIDSGID=yes'
SANDBOX = ('NoNewPrivileges=yes', 'PrivateUsers=yes', 'ProtectSystem=strict', 'ProtectHome=read-only',
           'PrivateNetwork=yes', 'TemporaryFileSystem=/tmp:mode=0700', 'TemporaryFileSystem=/var/tmp:mode=0700',
           'TemporaryFileSystem=/run:mode=0755,ro', 'TemporaryFileSystem=%t:mode=0700,ro',
           'TemporaryFileSystem=/dev:mode=0755,ro', 'TemporaryFileSystem=/dev/shm:mode=0700',
           'BindPaths=/dev/null /dev/zero /dev/full /dev/random /dev/urandom',
           'LockPersonality=yes', 'RestrictNamespaces=yes', 'RestrictAddressFamilies=AF_UNIX',
           'LimitCORE=0',
           'SystemCallArchitectures=native', 'SystemCallFilter=@system-service',
           'SystemCallFilter=~' + ' '.join(IO_URING), 'SystemCallFilter=~' + ' '.join(IPC),
           'SystemCallErrorNumber=EPERM')
# With network control, whoever takes over the player could send out what it reads. So
# only its own folders are left of the home folders. 'seccomp' lets the player limit
# ffmpeg; systemd before 257 does not count it to @system-service.
HOMES = ('/home', '/root')
LAN_SANDBOX = ('ProtectHome=tmpfs', 'SystemCallFilter=seccomp')
# 'ProtectHome=tmpfs' alone leaves the empty folders writable before systemd 257. Read in
# its source: append_static_mounts() drops "read-only" in 252.39, 253, 254, 255 and 256,
# and keeps it in 257.13 (since systemd commit 0cc496b2d2). Two settings for one folder are merged, and "ro" counts from
# either. Tried with 257 only, also with the older behaviour imitated.
LAN_HOMES = ('TemporaryFileSystem=/home:mode=0755,ro', 'TemporaryFileSystem=/root:mode=0700,ro',
             'TemporaryFileSystem=/run/user:mode=0755,ro')
# What a sound device leads to, with what the service then sees besides: lines for
# the unit, and names in %t. A sound server takes requests to load modules from every
# client, so through it a program could get out; 'pulse' and 'pipewire' need the
# owner's permission. PulseAudio's library must be able to set its folder's mode, or
# it does not connect. 'any' is an install from before this was recorded.
SOUND = {'direct': (('BindPaths=-/dev/snd',), ()),
         'pulse': (('BindPaths=-%t/pulse',), ('pulse',)),
         'pipewire': (('BindReadOnlyPaths=-%t/pipewire-0',), ('pipewire-0',)),
         'any': (('BindPaths=-/dev/snd', 'BindPaths=-%t/pulse', 'BindReadOnlyPaths=-%t/pipewire-0'),
                 ('pulse', 'pipewire-0'))}
# Values that systemd must report as in force, whatever other files say. in_place()
# also checks SystemCallFilter, which systemd reports as a long list.
RELIED_ON = {
    **{name: ('yes',) for name in (
        'NoNewPrivileges', 'PrivateUsers', 'PrivateNetwork', 'LockPersonality',
        'RestrictNamespaces', 'RuntimeDirectoryPreserve')},
    'TemporaryFileSystem': (),  # See in_place().
    'ProtectSystem': ('strict',), 'ProtectHome': ('read-only', 'yes', 'tmpfs'),
    'LimitCORE': ('0',), 'RestrictAddressFamilies': ('AF_UNIX',), 'KillMode': ('control-group', 'mixed')}
HIDDEN = ('/tmp', '/var/tmp', '/run', '/dev', '/dev/shm')  # With %t, the folders that are empty for the service.
WRITABLE_HIDDEN = ('/tmp', '/var/tmp', '/dev/shm')  # Of these, the ones it may write to.
# Settings in other files that cannot weaken the protection. Anything not known
# here is reported as unconfirmed, never as safe.
HARMLESS = {'Description', 'Documentation', 'StartLimitIntervalSec', 'StartLimitInterval', 'StartLimitBurst',
            'TimeoutSec', 'TimeoutStartSec', 'TimeoutStopSec', 'TimeoutAbortSec', 'TimeoutStopFailureMode',
            'RestartSec', 'Nice', 'OOMScoreAdjust', 'CPUWeight', 'CPUQuota', 'IOWeight', 'MemoryHigh', 'MemoryMax',
            'MemoryLimit', 'TasksMax', 'LimitNOFILE', 'SyslogIdentifier'}
# The same for the port: systemd runs a socket's programs outside the player's protection.
SOCKET_CHANGES = {'Accept', 'Service', 'BindToDevice', 'FileDescriptorName', 'PassFileDescriptorsToExec'}
SOCKET_HARMLESS = {'Description', 'Documentation', 'Backlog', 'KeepAlive', 'KeepAliveTimeSec', 'KeepAliveIntervalSec',
                   'KeepAliveProbes', 'NoDelay', 'ReceiveBuffer', 'SendBuffer', 'TimeoutSec'}
OLD_NAMES = {'ReadWriteDirectories': 'ReadWritePaths', 'ReadOnlyDirectories': 'ReadOnlyPaths'}
CLEARING_REMOVES = {'ReadOnlyPaths', 'ExecStart', 'SystemCallFilter', 'SystemCallArchitectures'}
# Groups that bring denied calls back when another file allows them again.
WITH_DENIED = {'@aio', '@ipc', '@system-service', '@known', *IO_URING, *IPC}
# Tries, in the sandbox, what must be refused. Each attempt is harmless and also fails
# where the kernel or a container refuses it anyway; only success counts, or for
# io_uring EFAULT, its answer when it is not blocked. An argument is the network
# outside, which the service cannot find out by itself. The last one must work: it is
# openat2(), with the flags that the player uses to open music.
PROBE = '''import ctypes, errno, os, socket, sys
c = ctypes.CDLL(None, use_errno=True)
if str(os.stat("/proc/self/ns/net").st_ino) in sys.argv[1:]: sys.exit(79)
if c.syscall(425, 1, None) >= 0 or ctypes.get_errno() == errno.EFAULT: sys.exit(75)
try: socket.socket(socket.AF_INET)
except OSError: pass
else: sys.exit(86)
i = c.shmget(0, 1, 0o600)
if i >= 0: c.shmctl(i, 0, None); sys.exit(88)
if c.unshare(0x10000000) == 0: sys.exit(87)
if c.ptrace(0, 0, None, None) == 0: sys.exit(71)
if c.personality(0x40000) >= 0: sys.exit(71)
h = (ctypes.c_uint64 * 3)(os.O_DIRECTORY | os.O_CLOEXEC, 0, 14)
if c.syscall(437, os.open("/", os.O_RDONLY), b".", h, 24) < 0: sys.exit(98)'''
# Takes the player's place when a change with network control is tried. $1 is the player's
# program. First it must say itself that it has network control and limits for ffmpeg and
# aplay here, in exactly this form: an engine from before that has the same words in its
# source. Then this starts a program with each of the two limits, as the player
# does, and tries what a taken-over one would. Judged is what happened, not the exit code:
# with the limits for aplay, most programs fail at their end, because they may not close
# their output. Each attempt must work without the limits, or a refusal would prove
# nothing. Not part of the check at each start: there the player itself keeps network
# control off, and the music goes on.
LIMITS = '''import json, os, socket, subprocess, sys, tempfile
def run(*words, limited=""):
    first = (sys.argv[1], "player", "confined-helper", limited, str(os.getpid()), "no-lifeline") if limited else ()
    try: return subprocess.run([*first, *words], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, timeout=15).returncode
    except (OSError, subprocess.SubprocessError): return None
kinds = "decoder", "output"
try:
    asked = subprocess.run([sys.argv[1], "player", "capabilities"], stdin=subprocess.DEVNULL, timeout=10,
                           stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    found = json.loads(asked.stdout)
    good = [found["helperLimits"][kind] for kind in kinds]
    # As text, because True == 1 and 2 == 2.0. Any other key or value is an engine that this tool does not know.
    known = asked.returncode == 0 and json.dumps(found, sort_keys=True) == json.dumps({
        "helperLimits": dict(zip(kinds, good)), "lanListener": True, "schema": 2}, sort_keys=True)
except subprocess.TimeoutExpired: sys.exit(94)
except (OSError, ValueError, LookupError, TypeError): sys.exit(99)
if not known or any(type(one) is not bool for one in good): sys.exit(99)
for kind in kinds:
    if run("/", limited=kind) == 124: sys.exit(93)  # Without a program: no other exit code can look like this.
    if run("/bin/true", limited=kind) != 0: sys.exit(94)
if good != [True, True]: sys.exit(94)
with tempfile.TemporaryDirectory() as folder, socket.socket(socket.AF_UNIX) as server:
    server.bind(folder + "/socket")
    server.listen()
    server.setblocking(False)
    shut = folder + "/shut"
    os.mkdir(shut, 0o400)
    def opened():
        found = os.stat(shut).st_mode & 0o777 != 0o400
        os.chmod(shut, 0o400)
        return found
    def reached():
        try: server.accept()[0].close()
        except BlockingIOError: return False
        return True
    for words, happened in ((("/bin/chmod", "0700", shut), opened),
                            (("/usr/bin/logger", "--socket-errors=on", "-u", folder + "/socket", "x"), reached)):
        for kind in kinds:
            if run(*words, limited=kind) is None: sys.exit(94)
            if happened(): sys.exit(95)
        run(*words)
        if not happened(): sys.exit(94)
os.execv(sys.executable, [sys.executable, *sys.argv[2:]])'''
# Runs in the service's own sandbox before every start. systemd can skip file
# protection without an error when it lacks permission, so prove it is there. The
# user can normally write to the first two folders tested, so a failed write test
# there means that the protection works. rehearse() checks that outside the service.
# If systemd cannot make a separate network, it only logs that and goes on. The list
# of sockets belongs to a network: a shared one always shows those of the systemd that
# started the service, and a new one shows none that have a name.
# This tests effects, not lines. Where two lines give the same protection, the loss of
# one is not noticed: systemd implies NoNewPrivileges and PrivateUsers, and hiding /run
# and /dev also hides %t and /dev/shm. Without SystemCallErrorNumber the probe is killed,
# which gives 89. Nothing here tests SystemCallArchitectures; for that there are only
# drop_ins() and the unit's digest.
# $1 install folder, $2 music, $3 its drive, $4 ffmpeg, $5 aplay, $6 what may be in %t,
# $7 the probe above. If it cannot run, that is no answer, so the player does not start.
# With network control only: $8 the state folder, $9 where the music is on its drive. The
# home folder is hidden then, and each folder shown in it is a mount of its own, also the
# plain one that is left when the drive is missing. The kernel tells them apart: it names
# the folder of the file system that a mount shows. On a machine whose own /home is a
# tmpfs, an empty home folder that is not hidden goes unnoticed here; running_weakness()
# compares it from outside.
WRITABLE = '[ -n "$HOME" ] && [ ! -w "$HOME" ] && [ ! -w "$1" ] || exit 70'
CHECK = '; '.join((
    'PATH=/usr/bin:/bin',
    '[ -c /dev/null ] && [ -c /dev/urandom ] || exit 90',
    '[ -d "$(timeout -k 1 15 stat -c /proc/self "$2" 2>/dev/null)" ] && [ -d "$2" ] || exit 72',  # Or it hangs.
    '[ -n "$8" ] || [ -z "$3" ] || [ "$(stat -c %d "$3")" != "$(stat -c %d "$3/..")" ] || exit 72',
    'if [ -n "$8" ] && [ -n "$3" ]; then { m=$(sed -n "s/^mnt_id:[^0-9]*//p" /proc/self/fdinfo/3); } 3<"$2"; p=; '
    'while read -r a b c r d; do [ "$a" != "$m" ] || p=$r; done < /proc/self/mountinfo; '
    '[ -n "$p" ] && [ "$p" = "$9" ] || exit 72; fi',
    # Every folder on the way to a shown one must be an empty one of ours, with only the next step in it.
    # One that does not exist shows nothing: before the first "lan on", that is so for the state folder.
    'if [ -n "$8" ]; then for t in /root/x "$HOME/x" "$1" "$2" "$8"; do d=${t%/*}; '
    'while case "$d" in /home|/home/*|/root|/root/*) ;; *) false ;; esac; do '
    '[ ! -e "$d" ] || [ "$(stat -f -c %T "$d" 2>/dev/null)" = tmpfs ] || exit 92; '
    'for f in "$d"/* "$d"/.[!.]* "$d"/..?*; do [ -e "$f" ] || continue; '
    'case "$HOME/" in "$f"/*) continue ;; esac; case "$1/" in "$f"/*) continue ;; esac; '
    'case "$2/" in "$f"/*) continue ;; esac; case "$8/" in "$f"/*) continue ;; esac; exit 92; done; '
    'd=${d%/*}; done; done; fi',
    WRITABLE,
    # Shown below /run is whatever folder has the drive's name, perhaps an empty leftover.
    'case "$3" in /run/*) [ "$(stat -f -c %T "$3")" != tmpfs ] || exit 72 ;; esac',
    '[ ! -w "$2" ] || exit 76',
    'for f in /run/* /run/.[!.]*; do case "$3/" in "$f"/*) continue ;; esac; '
    'case "$f" in /run/user) ;; *) [ ! -e "$f" ] || exit 82 ;; esac; done',
    '[ -d "$XDG_RUNTIME_DIR" ] || exit 77',
    'for f in "$XDG_RUNTIME_DIR"/* "$XDG_RUNTIME_DIR"/.[!.]*; do case " $6 " in '
    '*" ${f##*/} "*) ;; *) [ ! -e "$f" ] || exit 77 ;; esac; done',
    '[ -w /tmp ] && [ -z "$(ls -A /tmp /var/tmp /dev/shm | grep -v "^/.*:$")" ] || exit 78',
    'for f in /dev/*; do case "${f##*/}" in null|zero|full|random|urandom|shm|snd) ;; *) exit 81 ;; esac; done',
    'case " $6 " in *" pulse "*|*" pipewire-0 "*) ;; *) [ -d /dev/snd ] || exit 80 ;; esac',
    'grep -q "^Num" /proc/self/net/unix && ! grep -q " [/@]" /proc/self/net/unix || exit 79',
    'grep -Eq "^[0-9]+ [0-9]+ [^ ]+ [^ ]+ / ro[, ]" /proc/self/mountinfo || exit 83',
    'read -r a b c < /proc/self/uid_map && [ "$c" = 1 ] || exit 84',
    '[ "$(ulimit -Hc)" = 0 ] || exit 91',
    'grep -q "^NoNewPrivs:.*1$" /proc/self/status || exit 85',
    'grep -q "^Seccomp:.*2$" /proc/self/status || exit 71',
    'timeout -k 1 15 python3 -I -S -c "$7" >/dev/null 2>&1; c=$?; '
    'case $c in 0) ;; 71|75|8[678]|98) exit $c ;; *) exit 89 ;; esac',
    'timeout -k 1 15 "$4" -version </dev/null >/dev/null 2>&1 || exit 73',
    'timeout -k 1 15 "$5" --version </dev/null >/dev/null 2>&1 || exit 74'))
CHECK_NAME = 'cassist-check'
# Then the check's shell becomes the player. It must be the same process: in a user
# manager, only the first command of a unit gets the separate network.
# The port for network control, if any, is open file 3. The shell closes it for all that
# the check runs, and gets it back for the player: a program that ffmpeg left behind could
# otherwise answer there. Numbers up to 9, in case another file adds a second port.
# With network control, each case has a code of its own, and all three empty folders are
# tested; $HOME is in /home, and so in the same empty one.
# The unit without network control keeps its text, so that this does not restart the player.
LAN_CHECK = CHECK.replace(WRITABLE, (
    '[ -n "$HOME" ] && [ ! -w "$HOME" ] && [ ! -w /root ] && [ ! -w /run/user ] || exit 96; '
    '[ ! -w "$1" ] || exit 97'))
START = '{ ' + CHECK + '; } ' + ' '.join(f'{number}<&-' for number in range(3, 10)) + '; shift 9; exec "$@"'
LAN_START = START.replace(CHECK, LAN_CHECK)
CHOICES = ('The install is not possible on this machine as it is. The owner can choose a machine that allows it, such '
           'as one with Debian or Raspberry Pi OS, or have an administrator allow user namespaces here, which this '
           'tool never does. See "Where the install is not possible" in the guide')
# The engine itself ends only with 0, 1 or 2, so these always come from the check.
CHECK_FAILURES = {
    70: 'the service could write to your home folder or the install folder, so its file protection is not in force',
    71: 'the service runs without its full system call filter',
    72: 'the music folder or its drive is not there',
    73: 'ffmpeg cannot run inside the protected service',
    74: 'aplay cannot run inside the protected service',
    75: 'the service may use io_uring, which gets around its network protection',
    76: 'the service could write to the music folder, so its file protection is not in force',
    77: 'the service sees more of your runtime folder than it should, so it could reach other programs such as D-Bus',
    78: ('the service does not have its own empty /tmp, /var/tmp and /dev/shm, so it could reach other programs '
         'through them'),
    79: ('the service shares the network of this machine, so it could reach other programs through sockets that have '
         'no file'),
    80: 'no sound card is there',
    81: 'the service sees more devices than it should, for example your terminals',
    82: 'the service sees more of /run than it should, so it could reach system services such as Docker',
    83: 'the system folders are not read-only for the service',
    84: 'the service does not have a user namespace of its own, which its other protections build on',
    85: 'the service could gain privileges',
    86: 'the service could open network connections',
    87: 'the service could create namespaces, which weakens its other protections',
    88: 'the service could reach other programs through shared memory',
    89: ('its protection could not be tested, because the test itself did not end properly: python3 is missing or does '
         'not work there, or part of the system call filter is missing'),
    90: 'the service lacks devices that every program needs, such as /dev/null',
    91: 'a crash of the player could write its memory to disk',
    92: ('the service sees more of the home folders than its own, although network control is on: whoever takes over '
         'the player could send that out'),
    93: ('this system can never limit ffmpeg and aplay, which network control needs. Without network control the '
         'player works'),
    94: ('it could not be tested whether the player can limit ffmpeg and aplay, which network control needs. The '
         'computer may be busy: try again'),
    95: ('ffmpeg or aplay could reach the key or the private socket of the player in spite of its limits, so network '
         'control is not possible'),
    96: 'the service could write to an empty folder that takes the place of the home folders, which must be read-only',
    97: 'the service could write to the install folder, so its file protection is not in force',
    98: ('the service cannot open music files the way the player does. Either Linux is older than 5.6, or another '
         'systemd file sets RestrictSUIDSGID=yes'),
    99: 'this version of the player does not have the network control that this tool needs',
    126: 'the player or another program of the service cannot be run (exit {})',
    127: 'the player or another program of the service is missing (exit {})',
    203: 'the service could not run its program (exit {})',
    217: 'systemd could not set up the user namespace for the service (exit {})',
    225: 'systemd could not set up a separate network for the service (exit {})',
    226: 'systemd could not set up the protected view of the files for the service (exit {})',
    227: 'systemd could not stop the service from gaining privileges (exit {})',
    228: 'systemd could not set up the system call filter for the service (exit {})',
    230: 'systemd could not lock the execution domain of the service (exit {})',
    232: 'systemd could not limit the network access of the service (exit {})',
    233: 'systemd could not prepare the runtime folder (exit {})'}
NOT_PROTECTED = {70, 71, 75, 76, 77, 78, 79, *range(81, 93), 96, 97, 217, 225, 226, 227, 228, 230, 232}
# Perhaps user namespaces are not allowed.
NEED_NAMESPACES = {70, 76, 77, 78, 79, 81, 82, 83, 84, 96, 97, 217, 225, 226}
CARD_IS_NEW = ('Your account may use the sound card only since a short time, and the player cannot use it yet: '
               'systemd still runs with the rights that your account had before.')
# The player never starts a program without the limits that it should have, so it plays nothing then.
LIMIT_ERRORS = {error: (f'The player could not limit what {program} may do, so it did not start it. Play again. If '
                        f'this stays, restart the player: systemctl --user restart {UNIT}')
                for error, program in (('decoder_limits', 'ffmpeg'), ('output_limits', 'aplay'))}
# The player's answers that prove neither health nor failure.
BUSY = {'player_busy', 'player_starting', 'library_busy', 'busy', 'timed_out', 'request_timed_out'}


class Refused(Exception):
    """Something is missing or unsuitable; the requested change was not started."""

    def __init__(self, *problems):
        super().__init__('\n'.join(problems))
        self.problems = problems


class NoAnswer(Refused):
    """systemd did not say what is running, so nothing can be concluded."""


class NoRecord(Refused):
    """The install folder is there, but its record is damaged or missing."""
    started = False  # Whether the record says that an uninstall has started.
    unit = command = None  # Paths from the record, if it has any that can be used.

    def __init__(self, what):
        super().__init__(f'{what} Nothing was changed. If this tool made that folder, run uninstall: it removes what '
                         'it can prove is its own, or says what to do by hand. Then you can install again.')
        self.what = what


class NewerRecord(NoRecord):
    """The record has parts that this version does not know."""

    def __init__(self, what, state):
        self.started = state.get('pending') == UNINSTALL
        # Where it says its files are. What is found there must still prove to be ours.
        self.unit, self.command = (state[name] if valid_path(state.get(name)) else None for name in ('unit', 'command'))
        self.what = f'{what} This version may leave things that only the newer one knows about.'
        Refused.__init__(self, f'{what} Nothing was changed. Use the tool from the checkout or release that '
                                'made it, or a newer '
                         'one. If you no longer have it, uninstall with this one removes what it can prove is its own, '
                         'but may leave things that only the newer version knows about.')


class Failed(Exception):
    """The change started and did not work."""


def shown(value):
    return value if value.isprintable() else ascii(value)


def quote(value, specifiers=True):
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
        elif char == '%' and specifiers:
            escaped.append('%%')
        elif ord(char) < 32 or ord(char) == 127:
            escaped.append(f'\\x{ord(char):02x}')
        else:
            escaped.append(char)
    return '"' + ''.join(escaped) + '"'


def unit_header(root):
    """Names the install folder that owns the unit, so no other one can claim it."""
    return f'{UNIT_HEADER}# Install folder: {json.dumps(str(root))}\n'


def in_place(name, value, run):
    """Whether the value that systemd reports keeps the protection; None if it reports none."""
    if not value:
        return None
    if name == 'SystemCallFilter':  # '~' starts a list of what is denied, with everything else allowed.
        return not value.startswith('~') and not {*IO_URING, *IPC} & set(value.split())
    if name == 'TemporaryFileSystem':
        return {run, *HIDDEN} <= {word.partition(':')[0] for word in value.split()}
    return value in RELIED_ON[name]


def check_words(root, entry):
    return [LAN_CHECK if recorded_lan(entry) else CHECK, CHECK_NAME, str(root), entry['library'], entry['mount'],
            entry['ffmpeg'], entry['aplay'],
            ' '.join((RUNTIME, *SOUND[entry['sound']][1])), PROBE,
            *((recorded_lan(entry)['state'], entry['place']) if recorded_lan(entry) else ('', ''))]


def start_command(entry):
    return LAN_START if recorded_lan(entry) else START


def sandbox_lines(root, entry, specifiers=True):
    """The protection for this entry, except the read-only line for the music."""
    lan, key = recorded_lan(entry), recorded_key(entry)
    lines = [*SANDBOX]
    if key:  # The player closes the folder, so it must be able to change it. The home folders stay read-only.
        lines.insert(lines.index('SystemCallFilter=@system-service') + 1, LAN_SANDBOX[1])
        lines += [f'BindPaths={quote("-" + key, specifiers)}']
    if lan:
        lines[lines.index('ProtectHome=read-only')] = LAN_SANDBOX[0]
        lines.insert(lines.index('SystemCallFilter=@system-service') + 1, LAN_SANDBOX[1])
        lines += LAN_HOMES
        lines += [f'BindReadOnlyPaths={quote("-" + path, specifiers)}' for path in (str(root), entry['library'])]
        lines += [f'BindPaths={quote("-" + lan["state"], specifiers)}']
    return [*lines, *SOUND[entry['sound']][0], *drive_lines(entry, specifiers)]


def drive_lines(entry, specifiers=True):
    """A drive below /run, as some desktops mount them, must be shown to the service."""
    return ([f'BindReadOnlyPaths={quote("-" + entry["mount"], specifiers)}'] if entry['mount'].startswith('/run/')
            else [])


def socket_text(root, lan):
    """The unit in which systemd opens the port for the player, which may not open one itself."""
    address = Installer.host(lan['address'])
    # No [Install] section: enabled by itself, the port would be open while the player
    # is off, and a connection would start the player. FreeBind lets it start before the
    # address is there, so nothing waits for the network. BindsTo closes the port when the
    # player fails, for example without a sound card. At each retry the service's Wants=
    # opens it again: briefly if the check fails, for good if it passes.
    return unit_header(root) + f'''[Unit]
Description=Cassist local player: network control (private install)
PartOf={UNIT}
BindsTo={UNIT}

[Socket]
ListenStream={address}:{lan["port"]}
FreeBind=yes
Accept=no
Backlog=32
FileDescriptorName=cassist-lan
'''


def unit_text(binary, entry):
    words = [start_command(entry), *check_words(binary.parents[1], entry)[1:], str(binary), 'player', 'serve']
    for name in SETTINGS:
        words += ['--' + name, entry[name]]
    lan = recorded_lan(entry)
    if lan:
        words += ['--state', lan['state'], '--lan-listener', 'systemd']
    elif recorded_key(entry):
        words += ['--state', recorded_key(entry), '--lan-listener', 'none']
    # The library is listed too, in case neither ProtectSystem nor ProtectHome covers it;
    # '-' lets the check report a missing one. None covers a filesystem that is mounted
    # after the start. A sound server's socket must be there first to be seen.
    library = quote('-' + entry['library'])
    command = ':/bin/sh -c ' + ' '.join(map(quote, words))
    sandbox = '\n'.join(sandbox_lines(binary.parents[1], entry))
    after = '' if entry['sound'] == 'direct' else 'After=pipewire.socket pipewire-pulse.socket pulseaudio.socket\n'
    if lan:  # Only wanted: without the socket the player still starts and plays.
        after += f'Wants={SOCKET}\nAfter={SOCKET}\n'
    # A late drive or sound card is retried slowly, forever: no start limit.
    # systemd must never delete the runtime folder: a player started by hand uses
    # the same one, and anything else in it is not ours.
    return unit_header(binary.parents[1]) + f'''[Unit]
Description=Cassist local player (private install)
StartLimitIntervalSec=0
{after}
[Service]
Type=exec
ExecStart={command}
Restart=on-failure
RestartSec=15
TimeoutStartSec=30
TimeoutStopSec=15
KillMode=control-group
RuntimeDirectory={RUNTIME}
RuntimeDirectoryMode=0700
RuntimeDirectoryPreserve=yes
UMask=0077
TasksMax=128
{sandbox}
ReadOnlyPaths={library}

[Install]
WantedBy=default.target
'''


def unit_settings(text):
    """[(section, name, value)] from a systemd file. What cannot be read for certain appears as an unknown name."""
    found, section, held = [], '', ''
    if '\\' in text:
        found.append(('', 'a backslash', ''))  # Joined lines and escapes: read below, but not trusted.
    for line in re.split(r'[\n\r\0]', text):
        line = line.strip()
        if not line or line.startswith(('#', ';')):
            continue
        line, held = held + line, ''
        if (len(line) - len(line.rstrip('\\'))) % 2:
            held = line[:-1] + ' '
        elif line.startswith('['):
            section = line
        else:
            name, _, value = line.partition('=')
            found.append((section, name.strip(), value.strip()))
    return found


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


def with_uninstall(data):
    """The bytes of a newer version's record with only 'pending' changed, or None if that is not certain."""
    try:
        text = data.decode('utf-8')
        before = json.loads(text)
        decoder, space = json.JSONDecoder(), re.compile(r'[ \t\n\r]*')
        spans, position = [], text.index('{') + 1
        while True:
            name, position = decoder.raw_decode(text, space.match(text, position).end())
            position = space.match(text, position).end() + 1  # The colon: json.loads() accepted the text.
            start = space.match(text, position).end()
            _, position = decoder.raw_decode(text, start)
            if name == 'pending':
                spans.append((start, position))
            position = space.match(text, position).end() + 1
            if text[position - 1] == '}':
                break
        (start, end), = spans  # Exactly one.
        old = before['pending']
        if not (old in (None, UNINSTALL) or valid_entry(old)):
            return None  # It means something that only the newer version knows.
        result = f'{text[:start]}{json.dumps(UNINSTALL)}{text[end:]}'
        return result.encode('utf-8') if json.loads(result) == {**before, 'pending': UNINSTALL} else None
    except (ValueError, KeyError, IndexError, TypeError):
        return None


def valid_path(value):
    """Whether value is a full path that the system can look up."""
    try:
        return isinstance(value, str) and os.path.isabs(value) and b'\0' not in os.fsencode(value)
    except UnicodeEncodeError:
        return False


def lan_address(text, port):
    """The address in its one normal form, or None if the player would refuse it: see mod.rs, private_address()."""
    try:
        address = ipaddress.ip_address(text)
    except ValueError:
        return None
    if address.version == 4:
        private = any(address in ipaddress.ip_network(network) for network in (
            '10.0.0.0/8', '172.16.0.0/12', '192.168.0.0/16', '127.0.0.0/8', '169.254.0.0/16'))
    else:
        # Not is_loopback: some Python versions also say yes to ::ffff:127.0.0.1.
        private = ((address in ipaddress.ip_network('fc00::/7') or address == ipaddress.ip_address('::1'))
                   and not address.scope_id)
    # Only the usual way to write it, so that one address is never taken for two.
    return text if private and text == str(address) and type(port) is int and 1024 <= port <= 65535 else None


def recorded_lan(entry):
    """What an entry says of network control. Whether it may be on is for Installer.lan_verdict() to decide."""
    return entry['lan'] if entry else None


def recorded_key(entry):
    """The state folder that the player guards while network control is off, or None: see EMPTY."""
    return entry.get('key') if entry else None


def is_lan_folder(name):
    """Whether the player or begin-anew makes a folder of this name in the state folder."""
    return name in LAN_FOLDERS or bool(PUT_ASIDE.match(name))


def state_folders(entry):
    """The folder with the key that an entry names, if any."""
    lan, key = recorded_lan(entry), recorded_key(entry)
    return [lan['state']] if lan else [key] if key else []


def listens(words):
    """Whether these words start a player with network control, not one that only guards the key."""
    return '--lan-listener' in words and words[words.index('--lan-listener') + 1:][:1] != ['none']


def valid_key(entry):
    if entry['key'] is None:
        return True
    try:
        return valid_path(entry['key']) and not recorded_lan(entry) and bool(quote(entry['key']))
    except ValueError:
        return False


def valid_lan_off(port):
    return port is None or (isinstance(port, dict) and set(port) == {'address', 'port', 'proven'}
                            and type(port['proven']) is bool and isinstance(port['address'], str)
                            and lan_address(port['address'], port['port']) == port['address'])


def lan_fits(entry):
    """Network control is only for a sound card used directly: a sound server could load code outside the protection."""
    return not recorded_lan(entry) or entry['sound'] == 'direct'


def but_for_lan(first, second):
    """Whether two entries differ at most in network control, which is a choice of its own."""
    same = {'lan': None, 'key': None, 'place': ''}  # The place follows from the music folder.
    return bool(first and second) and {**first, **same} == {**second, **same}


def valid_lan(lan):
    """Whether this is a record of network control: None if it is off."""
    if lan is None:
        return True
    if not isinstance(lan, dict) or set(lan) != LAN_KEYS or not valid_path(lan['state']):
        return False
    try:
        quote(lan['state'])
    except ValueError:
        return False
    return isinstance(lan['address'], str) and lan_address(lan['address'], lan['port']) == lan['address']


def valid_entry(entry):
    if not isinstance(entry, dict) or set(entry) != ENTRY_KEYS or not valid_lan(entry['lan']):
        return False
    texts = [value for name, value in entry.items() if name not in ('lan', 'key')]
    if not all(isinstance(value, str) for value in texts):
        return False
    try:
        for value in texts:
            quote(value)  # Nothing else is ever installed.
    except ValueError:
        return False
    return (bool(COMMIT.match(entry['commit'])) and (entry['version'] == '' or valid_version(entry['version']))
            and entry['sound'] in SOUND and lan_fits(entry) and valid_key(entry))


def valid_version(text):
    """Whether this is a release's version, with a day that exists."""
    match = VERSION.fullmatch(text) if isinstance(text, str) else None
    if not match:
        return False
    try:
        date(*map(int, match.groups()[:3]))
    except ValueError:
        return False
    return all(int(count) < 1 << 64 for count in match.groups()[3:] if count)


def stored_name(entry):
    """The folder of a version. Two releases can have the same commit: a preview, and then the stable one."""
    return f'{entry["version"]}-{entry["commit"]}' if entry.get('version') else entry['commit']


def label(entry):
    return entry['version'] or entry['commit'][:12]


def newer(state):
    """Whether a record has fields that this version does not know."""
    entries = [state.get(key) for key in ('active', 'previous', 'pending')]
    return (type(state.get('schema')) is int and state['schema'] > EMPTY['schema'] or bool(set(state) - set(EMPTY))
            or any(isinstance(entry, dict) and (set(entry) - ENTRY_KEYS or isinstance(entry.get('lan'), dict)
                                                and set(entry['lan']) - LAN_KEYS) for entry in entries))


def real(path):
    return Path(os.path.realpath(path))


def as_listed(path):
    """A path as the kernel writes it in its lists of mounts."""
    return re.sub(r'[ \t\n\\]', lambda match: f'\\{ord(match[0]):03o}', str(path))


class Mount(NamedTuple):
    number: bytes
    parent: bytes
    device: bytes
    base: Path  # The folder within that filesystem.
    point: Path
    options: tuple
    kind: bytes  # The type of the filesystem.


# In running_weakness(): the player sees another folder in its place. That is so if the folder
# was replaced, but also if another file shows something else there: the kernel's list is the same.
MUSIC = 'the music folder'


# Run apart, because a read from a drive that hangs cannot be ended. The computer can go on showing the
# folders of a drive that was pulled out, from memory. So this asks for the device, and reads past that memory.
# 3: the device is gone. 4: nothing could be read, and the drive is the cause. 0: neither was found.
READ_MUSIC = '''import errno, mmap, os, re, stat, sys
library, devices, mounts = sys.argv[1:]
DEAD = (errno.EIO, errno.ENXIO, errno.ENODEV, errno.ESHUTDOWN, errno.ESTALE, errno.ENOTCONN, errno.ENOMEDIUM,
        errno.ETIMEDOUT, errno.EHOSTDOWN, errno.EREMOTEIO)
failed, seen, tried = False, 0, 0
def read(path, direct):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | direct)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or not info.st_size or info.st_dev != device:
            return False
        with mmap.mmap(-1, 4096) as space:
            os.readv(fd, [space])
        return True
    finally:
        os.close(fd)
try:
    # Opened, because only that mounts a drive again that the computer mounts on demand.
    device = os.fstat(os.open(library, os.O_RDONLY | os.O_DIRECTORY)).st_dev
    # Major 0: a network or other file system without one device of its own.
    if os.major(device) and os.path.isdir(devices) and os.listdir(devices):
        if not os.path.lexists(f'{devices}/{os.major(device)}:{os.minor(device)}'):
            sys.exit(3)
    # Other drives inside the music are not judged, nor touched: they may hang while the music is fine.
    with open(mounts, 'rb') as table:
        inner = {re.sub(rb'\\\\([0-7]{3})', lambda match: bytes([int(match[1], 8)]), line.split(b' ')[4])
                 for line in table}
    folders = [os.path.realpath(library)]
    while folders and seen < 1000 and tried < 5:
        folder = folders.pop()
        try:
            with os.scandir(folder) as entries:
                for number, entry in enumerate(entries):
                    seen += 1
                    if number >= 200 or tried >= 5:
                        break  # Not all of a long list, so that the folders in it get their turn.
                    if os.fsencode(entry.path) in inner:
                        continue
                    if entry.is_dir(follow_symlinks=False):
                        folders.append(entry.path)
                    elif entry.is_file(follow_symlinks=False):
                        try:
                            try:
                                done = read(entry.path, os.O_DIRECT)
                            except OSError as error:
                                if error.errno != errno.EINVAL:
                                    raise
                                done = read(entry.path, 0)  # This file system cannot read past the memory.
                            if done:
                                sys.exit(0)
                        except OSError as error:
                            if error.errno in DEAD:
                                failed, tried = True, tried + 1
        except OSError as error:
            if error.errno in DEAD:
                failed, tried = True, tried + 1
except OSError as error:
    failed = error.errno in DEAD
sys.exit(4 if failed else 0)'''


class Mounts(list):
    """Mounts in the kernel's order, with what is needed to find the one that shows at a place."""

    def __init__(self, mounts):
        super().__init__(mounts)
        self.top = None  # The last one shows.
        self.over = {}  # What was mounted last on a mount at a place.
        for mount in self:
            if mount.point == Path('/'):
                self.top = mount
            if mount.parent != mount.number:
                self.over[mount.parent, mount.point] = mount


class Installer:
    poll_seconds = 1.0
    health_seconds = 75.0  # On a very busy computer, the player can take up to 55 until it is healthy.
    stable_seconds = 10.0
    list_limit = 10_000  # Of what is left after an uninstall. Then it gives up counting.
    # For network control, once the player has been healthy for stable_seconds. Its look at other programs and its
    # first trial of ffmpeg's limits are over by then. If that trial was too slow, the player waits 1 second and
    # repeats it for up to 60, and may then take 20 to open the pairings and the port. It does all that from its
    # first healthy answer on, so 10 of it have passed: 1 + 60 + 20 - 10 = 71, and 4 in reserve.
    # Not covered: a second repeat, and a track that is being opened meanwhile, which the player lets go first.
    lan_seconds = 75.0
    status_seconds = 20.0  # The player's own client gives up after 18.
    music_seconds = 20.0  # A disk that sleeps needs up to about ten to wake up.
    build_seconds = 6 * 3600
    kernel = Path('/proc/sys')
    processes = Path('/proc')
    home_folders = tuple(map(Path, HOMES))
    card_folder = Path('/dev/snd')
    cards = Path('/proc/asound')
    hidden_folders = tuple(map(Path, HIDDEN))
    mountinfo = Path('/proc/self/mountinfo')
    cgroups = Path('/sys/fs/cgroup')
    block_devices = Path('/sys/dev/block')
    meminfo = Path('/proc/meminfo')
    # Rough guesses, only used to warn. No build on a small machine was measured.
    build_disk = 2 << 30
    build_memory = 1 << 30
    cargo_config = Path('/.cargo')
    clock = staticmethod(time.monotonic)
    sleep = staticmethod(time.sleep)

    def __init__(self, checkout, env=None, system=None, machine=None, uid=None, bits=None):
        self.env = {key: value for key, value in (os.environ if env is None else env).items()
                    if not key.startswith('GIT_')}
        self.env['LC_ALL'] = 'C'
        self.checkout = str(checkout)  # Or the release folder.
        self.from_release = os.path.lexists(os.path.join(self.checkout, RELEASE_FILE))
        self.release = {}  # The checked content of RELEASE_FILE.
        self.commit = self.version = ''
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
        self.run_folder = self.env.get('XDG_RUNTIME_DIR', '').rstrip('/')
        self.default_unit = self.unit
        self.command = Path(self.home or '/') / '.local/bin' / BINARY
        self.removing = False
        self.explained = ''
        self.listed = None  # Whether the player showed any music, see music_failure().
        self.proof = ''  # What the last look at the port has shown, see port_doubt().
        self.proven = False  # Whether a service file of ours names this install folder.
        self.newer_command = None  # From the record of a newer version.
        self.allow_sound_server = False
        self.lock_fd = None
        self.held = {}
        self.given_up = None

    @property
    def socket(self):
        return self.unit.with_name(SOCKET)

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

    def run(self, argv, timeout, env=None, data=None, show_errors=False, cwd=None, keep=(), leave=False):
        """Return (exit code or None on timeout, stdout, stderr), leaving nothing in its process group.

        leave: do not wait for a process that cannot be ended yet, because it waits for a drive.

        Output goes to files, not pipes, so a process left behind cannot delay the answer.
        """
        with tempfile.TemporaryFile() as given, tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
            given.write(data or b'')
            given.seek(0)
            try:
                child = subprocess.Popen(argv, env=self.env if env is None else env, cwd=cwd, pass_fds=keep,
                                         start_new_session=True, stdin=given, stdout=out,
                                         stderr=None if show_errors else err)
            except OSError as error:
                return 127, '', error.strerror or str(error)
            ended = False
            try:
                ended = self.ends_within(child.pid, timeout)
            finally:
                # Not reaped yet, so its process group number cannot have been reused.
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError):
                    pass
                if ended or not leave:
                    child.wait()
                else:
                    try:
                        child.wait(1)
                    except subprocess.TimeoutExpired:
                        pass  # It ends by itself as soon as the drive answers or fails.
            if not ended:
                return None, '', f'no answer within {timeout:g} seconds'
            texts = []
            for stream in (out, err):
                stream.seek(0)
                texts.append(stream.read().decode(errors='replace'))
            return child.returncode, *texts

    def ends_within(self, pid, timeout):
        fd = os.pidfd_open(pid)
        try:
            waiting = select.poll()
            waiting.register(fd, select.POLLIN)
            return bool(waiting.poll(timeout * 1000))
        finally:
            os.close(fd)

    def systemctl(self, *args, timeout=60):
        return self.run(['systemctl', '--user', *args], timeout)

    def manage(self, *args):
        self.step('systemctl ' + args[0])
        code, _, err = self.systemctl(*args, timeout=120)  # Longer than the unit's own limits.
        if code != 0:
            raise Failed(f'systemctl --user {" ".join(args)} failed: {err.strip()[-500:]}')

    def service(self):
        return self.describe(UNIT)

    def describe(self, unit):
        names = ('LoadState', 'ActiveState', 'MainPID', 'NeedDaemonReload', 'FragmentPath', 'ControlGroup',
                 'ExecMainCode', 'ExecMainStatus', 'Result',
                 'DropInPaths')
        code, out, _ = self.systemctl('show', *(word for name in names for word in ('-p', name)), unit, timeout=10)
        return dict(line.split('=', 1) for line in out.splitlines() if '=' in line) if code == 0 else {}

    def git(self, *args):
        # In a partial clone, reading an object can fetch it and then start detached
        # maintenance, which would outlive this run.
        return self.run(['git', '--no-optional-locks', '--no-replace-objects',
                         '-c', 'maintenance.auto=false', '-c', 'gc.auto=0', '-c', 'core.fsmonitor=false',
                         '-C', self.checkout, *args], 60)

    # Durable files. All temporary names are fixed; the lock makes that safe.

    def write(self, path, data, mode=0o600, expected=None):
        """Replace path in one step. expected: what was written must have this digest."""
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
        if expected and digest(temporary) != expected:
            self.unlink(temporary)
            raise Failed('The stored player does not match the one it was copied from. The disk may be faulty.')
        self.step(f'replace {path.name}')
        os.replace(temporary, path)
        sync_directory(path.parent)

    def unlink(self, path):
        try:
            os.unlink(path)
            return True
        except FileNotFoundError:
            return False

    def switch(self, name):
        self.step('write current')
        temporary = self.root / '.current.tmp'
        self.unlink(temporary)
        os.symlink(f'versions/{name}', temporary)
        self.step('replace current')
        os.replace(temporary, self.current)
        sync_directory(self.root)

    def load(self, any_unit=False):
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
            if strange and not self.proven:
                raise NoRecord(f'{shown(str(self.root))} has files but no install record.') from None
            return dict(EMPTY)
        except (OSError, ValueError):
            state = None
        if isinstance(state, dict):
            state = {'unit_digest': None, 'command': None, **state}  # Older installs did not record these.
            if state.get('schema') in (1, 2, 3):
                state = {'lan_off': None, 'delete_pairings': False, **state}
            for entry in (state.get('active'), state.get('previous'), state.get('pending')):
                if isinstance(entry, dict) and state.get('schema') in (1, 2):
                    entry.setdefault('sound', 'any')
                if isinstance(entry, dict) and state.get('schema') in (1, 2, 3):
                    entry.setdefault('lan', None)
                    entry.setdefault('place', '')
                if isinstance(entry, dict) and state.get('schema') in (1, 2, 3, 4):
                    entry.setdefault('version', '')
                if isinstance(entry, dict) and state.get('schema') in (1, 2, 3, 4, 5):
                    entry.setdefault('key', None)
        if (not isinstance(state, dict) or set(state) != set(EMPTY) or state['schema'] not in (1, 2, 3, 4, 5, 6)
                or not (state['unit_digest'] is None or isinstance(state['unit_digest'], str))
                or not all(state[key] is None or valid_path(state[key]) for key in ('unit', 'command'))
                or not all(state[key] is None or valid_entry(state[key]) for key in ('active', 'previous'))
                or not (state['pending'] in (None, UNINSTALL) or valid_entry(state['pending']))
                or not valid_lan_off(state['lan_off']) or type(state['delete_pairings']) is not bool):
            if self.proven:
                return dict(EMPTY)
            if isinstance(state, dict) and newer(state):
                raise NewerRecord(f'The install record {shown(str(self.state_file))} was written by a newer version '
                                  'of this tool.', state)
            raise NoRecord(f'The install record {shown(str(self.state_file))} is damaged.')
        if not any_unit and state['unit'] is not None and real(state['unit']) != real(self.unit):
            raise Refused(f'This install put its service in {shown(state["unit"])}, but this run would use '
                          f'{shown(str(self.unit))}. Run it again with the XDG_CONFIG_HOME used to install. '
                          'Uninstall works either way.')
        return state

    def save(self, **changes):
        state = {**self.load(), 'schema': EMPTY['schema'], 'unit': str(self.unit), **changes}
        self.write(self.state_file, json.dumps(state, indent=1, sort_keys=True).encode() + b'\n')
        return state

    def mark_uninstall(self, delete_pairings=False):
        """Record that an uninstall has started. In a newer version's record, change nothing else."""
        try:
            data = self.state_file.read_bytes()
            state = json.loads(data)
        except (OSError, ValueError):
            state = None
        if not isinstance(state, dict) or not newer(state):
            self.save(pending=UNINSTALL, delete_pairings=delete_pairings)
            return
        if delete_pairings:
            self.say('A newer version wrote the install record, so it cannot be noted there that the key and the '
                     'paired devices are to be deleted. If this is interrupted, run uninstall --delete-pairings again.')
        marked = with_uninstall(data)
        if marked is None:
            self.say('The install record was left unchanged, because this version cannot safely add to it that an '
                     'uninstall has started.')
        elif marked != data:
            self.write(self.state_file, marked)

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
        if not self.removing:  # An uninstall should not create it.
            self.unit.parent.mkdir(parents=True, exist_ok=True)
        try:
            self.hold(self.unit.parent)
            yield
        finally:
            while self.held:
                os.close(self.held.popitem()[1])

    def hold(self, folder):
        """Lock a service folder until this run ends, unless it is absent or already held."""
        try:
            fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        except (FileNotFoundError, NotADirectoryError):
            return
        info = os.fstat(fd)
        if (info.st_dev, info.st_ino) in self.held:
            os.close(fd)
            return
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            os.close(fd)
            raise Refused('Another run of this tool, with another data folder, is still working. '
                          'Wait for it to finish.') from None
        self.held[info.st_dev, info.st_ino] = fd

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

    def linux_only(self):
        if self.system != 'Linux':
            raise Refused(*self.machine_problems())

    def head(self):
        """The commit to check, build and install. It is read once, in case the checkout moves on."""
        if self.from_release:
            self.release = self.read_release()
            self.version = self.release['version']
            return self.release['commit']
        if not shutil.which('git', path=self.env.get('PATH', '')):
            raise Refused('git was not found. Install it: it is needed to install a new version.')
        code, out, err = self.git('rev-parse', '--verify', 'HEAD^{commit}')
        if code != 0 or not COMMIT.match(out.strip()):
            raise Refused(f'{shown(self.checkout)} is not a usable git checkout with a commit: '
                          f'{err.strip()[-300:]}')
        return out.strip()

    def read_release(self):
        """What the release folder says it holds. That it really does is checked in release_problems()."""
        advice = (f'Download the release again from {REPOSITORY}/releases, check it as the guide says, and unpack it '
                  'into a new folder.')
        try:
            path = Path(self.checkout, RELEASE_FILE)
            if path.is_symlink():
                raise ValueError
            found = json.loads(path.read_bytes())
            good = (isinstance(found, dict) and type(found.get('schema')) is int)
            if good and found['schema'] > 1:
                raise Refused('This release was made for a newer installer. Use the one in its own folder.')
            good = (good and found['schema'] == 1 and set(found) == RELEASE_KEYS
                    and all(isinstance(found[name], str) for name in RELEASE_KEYS - {'schema', 'network_control'})
                    and type(found['network_control']) is bool and valid_version(found['version'])
                    and re.fullmatch(r'[0-9a-f]{64}', found['commit'])
                    and all(re.fullmatch(r'[0-9a-f]{64}', found[name]) for name in ('sha256', 'installer_sha256')))
        except (OSError, ValueError):
            good = False
        if not good:
            raise Refused(f'{RELEASE_FILE} in this folder is missing, damaged or incomplete. {advice}')
        return found

    def release_problems(self):
        """Whether the files in the release folder are the ones it names, and fit this computer.

        This finds a damaged download, not a forged one: whoever changes the files can
        change this tool too. The guide says how to check where a release came from.
        """
        problems = []
        if self.release['target'] != TARGETS.get(self.machine):
            problems.append(f'This release is for {shown(self.release["target"][:60])}, and this computer needs '
                            f'{TARGETS.get(self.machine, "another one")}. Download the other archive.')
        for name, expected in ((BINARY, 'sha256'), ('install', 'installer_sha256')):
            path = Path(self.checkout, name)
            try:
                same = (not path.is_symlink() and stat.S_ISREG(path.stat().st_mode)
                        and digest(path) == self.release[expected])
            except OSError:
                same = False
            if not same:
                problems.append(f'{name} in this folder is missing, or is not the one of this release. Download and '
                                'unpack the release again.')
        for name in RELEASE_PAPERS:  # release.json has no digests for these. SHA256SUMS covers them.
            try:
                there = stat.S_ISREG(os.lstat(Path(self.checkout, name)).st_mode)
            except OSError:
                there = False
            if not there:
                problems.append(f'{name} in this folder is missing, or is not an ordinary file. Unpack the release '
                                'again.')
        try:
            open_to_others = [path for path in (Path(self.checkout), *Path(self.checkout).iterdir())
                              if not path.is_symlink() and path.stat().st_mode & 0o022]
        except OSError:
            open_to_others = []
        if open_to_others and not problems:
            self.say(f'Warning: other accounts of this computer may change {shown(str(open_to_others[0]))}, and so '
                     'what you run here.')
        if not problems:
            # Needs no running player and changes nothing. What it answers does not matter here, only that it does.
            code, out, err = self.run([os.path.join(self.checkout, BINARY), 'player', 'capabilities'], 30)
            try:
                started = code == 0 and type(json.loads(out)['schema']) is int
            except (ValueError, KeyError, TypeError):
                started = False
            if 'GLIBC_' in err:
                problems.append('The C library of this system is too old for this release. It needs Debian 12 or '
                                'newer, or Ubuntu 24.04 or newer.')
            elif not started:
                said = ' '.join(err.split())[:200] or ('no answer' if code == 0 else f'exit {code}')
                problems.append(f'{BINARY} in this folder does not start on this computer: {shown(said)}. Unpack the '
                                'release again with tar, on a drive that allows programs to run.')
        return problems

    def refuse_other_bytes(self, entry):
        """One release never exists with two different players. The stored one works, so it is not replaced."""
        if self.from_release and self.intact(stored_name(entry)) and self.other_bytes(entry):
            raise Refused(f'Version {label(entry)} is already stored, with another player than the one in this folder. '
                          'That never happens with genuine releases, so one of the two is damaged or forged. The '
                          'installed version was not replaced. Download the release again from '
                          f'{REPOSITORY}/releases and check it as the guide says. If that one is refused too, do not '
                          'trust the stored one: run uninstall, then install from the new download.')

    def guide(self):
        """Where the guide for this very tool is, or the newest one if this release does not say which it is."""
        if not self.from_release:
            return 'docs/private-install.md'
        try:
            version = self.version or self.read_release()['version']
        except Refused:
            version = 'main'
        return f'{REPOSITORY}/blob/{version}/docs/private-install.md'

    def lan_verdict(self, entry):
        """The one place that decides whether network control may be on: (its settings or None, why not).

        The version must offer it, and nobody has turned it off.
        """
        lan = recorded_lan(entry)
        if not lan:
            return None, ''
        port = self.load()['lan_off']
        if port and not port['proven']:
            return None, 'turning it off has started and is not finished'
        if not LAN_OFFERED:
            return None, 'this version does not offer it'
        return lan, ''

    def hidden_problems(self, entry):
        """What the service needs must not be in a folder that is empty for it."""
        problems = []
        for what, path in (('The install folder', self.root), ('The music folder', entry['library']),
                           ('ffmpeg', entry['ffmpeg']), ('aplay', entry['aplay'])):
            for folder in self.hidden_folders:
                if (path == entry['library'] and folder == Path('/run') and drive_lines(entry)
                        and ':' not in entry['mount']):
                    continue  # The drive is shown to the service. systemd uses ':' for something else there.
                if path and folder in (real(path), *real(path).parents, Path(path), *Path(path).parents):
                    problems.append(f'{what} at {shown(str(path))} is in {folder}, where files are temporary. The '
                                    'service has its own empty folder there and would not see it. Use another place.')
                    break
        return problems + (self.home_problems(entry) if recorded_lan(entry) else [])

    def home_problems(self, entry):
        """With network control, the home folders are hidden from the service but for the player's own folders."""
        def inside(path):
            return any(home in where.parents for where in (real(path), Path(path)) for home in self.home_folders)
        problems, home, library = [], real(self.home), real(entry['library'] or '/')
        if not all(any(place in (where, *where.parents) for place in self.home_folders)
                   for where in (home, Path(self.home))):
            problems.append(f'Your home folder {shown(self.home)} is not below /home, so systemd cannot hide it from '
                            'the player. That is needed for network control.')
        if home != Path(self.home) and not problems:
            problems.append(f'Your home folder {shown(self.home)} is a link to {shown(str(home))}. With network '
                            f'control on, systemd cannot hide it reliably. HOME must be {shown(str(home))}.')
        if library == home or library in home.parents:
            problems.append(f'The music folder {shown(entry["library"])} contains your whole home folder. With network '
                            'control the player must not see that. Choose a folder that holds only music.')
        for name in ('ffmpeg', 'aplay'):
            if entry[name] and inside(entry[name]):
                problems.append(f'{name} at {shown(entry[name])} is in a home folder, which is hidden from the player '
                                f'when network control is on. Use the one of your system, for example --{name} '
                                f'/usr/bin/{name}.')
        # Tried with systemd 257: the service does not find such a folder. The cause is not known.
        for what, path in (('The music folder', entry['library']), ('The install folder', str(self.root)),
                           ('The folder for the key', recorded_lan(entry)['state'])):
            if re.search(r'["\'\\\x00-\x1f\x7f]', path):
                problems.append(f'{what} {shown(path)} has a quote, a backslash, a line break or another control '
                                'character in its name. With network control on, systemd cannot show such a folder to '
                                'the player.')
        return problems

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

    def ours(self, unit=None):
        """True if our unit file exists, False if absent; refuse one that is not from this install folder."""
        unit = unit or self.unit
        try:
            if not stat.S_ISREG(os.lstat(unit).st_mode):
                raise Refused(f'{shown(str(unit))} already exists and was not created by this tool.')
            with open(unit, 'rb') as stream:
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
            raise Refused(f'{shown(str(unit))} already exists and was not created by this tool. '
                          'Move it away first if you do not need it.')
        self.same_root(owner, f'The service file {unit.name}')
        return True

    def same_root(self, owner, what):
        if not valid_path(owner) or real(owner) != real(self.root):
            raise Refused(f'{what} belongs to the install in {shown(owner)}, not to '
                          f'{shown(str(self.root))}. Run this again with the XDG_DATA_HOME used to install it.')

    def refuse_mounts(self, *more):
        for mount in self.mounts():
            for place in (self.root, Path(self.env.get('XDG_RUNTIME_DIR') or '/run') / RUNTIME, *more):
                if mount.point == real(place) or real(place) in mount.point.parents:
                    raise Refused(f'Something is mounted at {shown(str(mount.point))}, inside a folder this tool '
                                  'manages. Unmount it first, so that its files cannot be removed.')

    def guard(self, removing=False):
        """Refuse unless the unit, on disk and in systemd, is absent or belongs to this install folder.

        Call before anything that writes, stops or removes. Returns our unit files.
        An uninstall also finds them where systemd or this shell now looks, and does
        not need to know every place systemd looks.
        """
        self.refuse_mounts()
        service = self.service()
        if 'LoadState' not in service or 'ActiveState' not in service:
            raise NoAnswer(f'Your systemd user manager did not describe {UNIT}. Try again.')
        fragment = service.get('FragmentPath')
        units = self.unit_files([Path(fragment)] if removing and fragment else [])
        if not removing:
            self.require_unit_path()
        program = self.loaded_program() if service['LoadState'] != 'not-found' else None
        if program:
            if not program.endswith(f'/current/{BINARY}'):
                raise Refused(f'The {UNIT} loaded in systemd runs {shown(program)}, which is not this install. '
                              + self.drop_ins(service)[0])
            self.same_root(program[:-len(f'/current/{BINARY}')], f'The loaded service {UNIT}')
        elif service['LoadState'] == 'masked' or service['ActiveState'] not in ('inactive', 'failed'):
            if not fragment or real(fragment) == real(self.unit):
                raise Refused(f'systemd has a {service["LoadState"]} {UNIT} that this tool cannot identify as its '
                              f'own. If it is yours, check it with: systemctl --user status {UNIT}')
        if (fragment and real(fragment) not in map(real, (self.unit, *units))
                and not (removing and program)):  # The program was just shown to be ours.
            raise Refused(f'systemd already has {UNIT} from {shown(fragment)}, which this tool did not create.')
        self.guard_socket(units, bool(program))
        return units

    def guard_socket(self, units, service_is_ours):
        """The same for the socket, which would start our service and hand it connections."""
        port = self.describe(SOCKET)
        if 'LoadState' not in port or 'ActiveState' not in port:
            raise NoAnswer(f'Your systemd user manager did not describe {SOCKET}. Try again.')
        fragment = port.get('FragmentPath')
        if fragment and real(fragment) in map(real, units):
            return
        if fragment and real(fragment) != real(self.socket):
            raise Refused(f'systemd already has {SOCKET} from {shown(fragment)}, which this tool did not create.')
        # Its file has gone, or it never had one. Only beside our own service is it ours.
        if port['ActiveState'] not in ('inactive', 'failed') and not (fragment and service_is_ours):
            raise Refused(f'systemd has a {SOCKET} that this tool cannot identify as its own. '
                          f'If it is yours, check it with: systemctl --user status {SOCKET}')

    def no_bus(self):
        """Why busctl may have no answer: it needs the user's D-Bus, while systemctl does not."""
        if self.env.get('DBUS_SESSION_BUS_ADDRESS') or os.path.exists(os.path.join(self.run_folder, 'bus')):
            return ''
        return (' The D-Bus of your user session is missing. On Debian, Raspberry Pi OS and Ubuntu the package '
                'dbus-user-session provides it; log in again after installing it.')

    def loaded_program(self):
        """The program that the loaded service runs, or None if it has none.

        Asked over the bus, because systemctl shows the arguments without quotes. Our
        own check in front of the player is skipped; without it, the program is the
        player itself, as in installs from before the check was part of the command.
        """
        code, out, _ = self.run(['busctl', '--user', '--json=short', 'call', 'org.freedesktop.systemd1',
                                 '/org/freedesktop/systemd1', 'org.freedesktop.systemd1.Manager', 'LoadUnit', 's',
                                 UNIT], 10)
        try:
            path = json.loads(out)['data'][0] if code == 0 else ''
        except (ValueError, KeyError, TypeError, IndexError):
            path = ''
        if not path:
            raise NoAnswer(f'Your systemd user manager did not say what {UNIT} is. Try again.{self.no_bus()}')
        code, out, _ = self.run(['busctl', '--user', '--json=short', 'get-property', 'org.freedesktop.systemd1', path,
                                 'org.freedesktop.systemd1.Service', 'ExecStart'], 10)
        try:
            commands = [(command[0], command[1]) for command in json.loads(out)['data']] if code == 0 else None
        except (ValueError, KeyError, TypeError, IndexError):
            commands = None
        if commands is None:
            raise NoAnswer(f'Your systemd user manager did not say what {UNIT} runs. Try again.{self.no_bus()}')
        if not commands:
            return None
        program, words = commands[0]
        # The command says itself how many words of the check come before the player.
        count = re.search(r'; shift ([1-9]) ?; exec "\$@"\Z', words[2]) if len(words) > 4 else None
        ours = count and program == '/bin/sh' and words[1] == '-c' and words[3] == CHECK_NAME
        return words[4 + int(count[1])] if ours and len(words) > 4 + int(count[1]) else program

    def unit_files(self, more=()):
        """Our unit files that exist. Refuses any foreign file or link at the places checked."""
        found = {}
        for service in (self.unit, self.default_unit, *more):
            for place in (service, service.with_name(SOCKET)):
                self.links(place)
                if self.ours(place):
                    found.setdefault(real(place), place)
        return list(found.values())

    def unit_path(self):
        """The folders where systemd looks for services, or [] if it does not say."""
        code, out, _ = self.run(['busctl', '--user', '--json=short', 'get-property', 'org.freedesktop.systemd1',
                                 '/org/freedesktop/systemd1', 'org.freedesktop.systemd1.Manager', 'UnitPath'], 10)
        try:
            return [real(path) for path in json.loads(out)['data']] if code == 0 else []
        except (ValueError, KeyError, TypeError):
            return []

    def require_unit_path(self):
        """systemd must look where we write, or enabling and starting would go wrong."""
        folders = self.unit_path()
        if not folders:
            raise Refused('Your systemd user manager did not say (through busctl) where it looks for services.'
                          + self.no_bus())
        if real(self.unit.parent) not in folders:
            raise Refused(f'Your systemd user manager does not look for services in {shown(str(self.unit.parent))}. '
                          'Its XDG_CONFIG_HOME is different; use the same value here.')

    def drop_ins(self, service=None):
        """What to say about other files that change our unit, and '', 'unsure' or 'removed' for its protection."""
        paths = (self.service() if service is None else service).get('DropInPaths', '').split()
        about_socket, doubt = self.socket_drop_ins()
        if not paths:
            return about_socket, doubt
        text = f'Other files change this service: {shown(" ".join(paths))}. '
        relied_on = (*RELIED_ON, 'SystemCallFilter')
        blocker = BLOCKS_MUSIC.partition('=')[0]
        asked = [word for name in (*relied_on, blocker) for word in ('-p', name)]
        code, out, _ = self.systemctl('show', *asked, UNIT, '--all', timeout=10)
        in_force = dict(line.split('=', 1) for line in out.splitlines() if '=' in line) if code == 0 else {}
        if (self.service() if service is None else service).get('LoadState') != 'loaded':
            in_force = {}  # Only defaults: these files wait for a service that is not there yet.
        removed = {name for name in relied_on if in_place(name, in_force.get(name), self.run_folder) is False}
        if self.for_lan() and in_force.get('ProtectHome', 'tmpfs') != 'tmpfs':
            removed.add('ProtectHome')
        # Do not blame other files for what our own older service file lacks; status names that.
        missing = self.missing_protection()
        if (any(line.startswith('SystemCallFilter=~') for line in missing)
                and not in_force.get('SystemCallFilter', '~').startswith('~')):
            removed.discard('SystemCallFilter')
        removed -= {line.partition('=')[0] for line in missing} - {'SystemCallFilter'}
        unsure = set()
        try:
            library = self.load(any_unit=True)['active']['library']
        except (Refused, TypeError):
            library = ''
        for path in paths:
            try:
                settings = unit_settings(Path(path).read_text(encoding='utf-8-sig'))
            except (OSError, ValueError):
                unsure.add(shown(path))
                continue
            for section, name, value in settings:
                effect = self.effect(section, OLD_NAMES.get(name, name), value, in_force, library)
                if effect:
                    (removed if effect == 'removed' else unsure).add(shown(name))
        unsure -= removed
        blocked = in_force.get(blocker) == 'yes' and not self.blocks_music()
        if blocked:
            unsure.discard(blocker)
            text += (f'They set {BLOCKS_MUSIC}, which keeps the player from opening music. It will not start the next '
                     'time. Move them away and run install again. ')
        if removed:
            text += (f'They remove protection that this service needs ({", ".join(sorted(removed))}). '
                     'Move them away and run install again. ')
        if unsure:
            text += (f'Their effect on its protection could not be confirmed ({", ".join(sorted(unsure))}). '
                     'Check that you want them. ')
        if not removed and not unsure and not blocked:
            text += 'All of their settings are known not to weaken its protection.'
        return (f'{text.strip()} {about_socket}'.strip(),
                'removed' if removed or blocked or doubt == 'removed' else 'unsure' if unsure or doubt else '')

    def waiting_for_socket(self):
        """The files that would change our socket if it were there. systemd names them only once it is.

        A file that systemd would pass over for another one of the same name is listed too.
        """
        found = []
        prefix = SOCKET.partition('-')[0]
        for folder in self.unit_path():
            for name in (f'{SOCKET}.d', f'{prefix}-.socket.d', 'socket.d'):
                try:
                    found += [str(folder / name / file) for file in sorted(os.listdir(folder / name))
                              if file.endswith('.conf')]
                except (FileNotFoundError, NotADirectoryError):
                    pass
                except OSError:
                    found.append(str(folder / name))  # Then its effect cannot be confirmed.
        return found

    def socket_drop_ins(self, paths=None):
        """What to say about other files that change our socket, and '', 'unsure' or 'removed' as in drop_ins()."""
        if paths is None:
            paths = self.describe(SOCKET).get('DropInPaths', '').split() if os.path.lexists(self.socket) else []
        if not paths:
            return '', ''
        text = f'Other files change the port for network control: {shown(" ".join(paths))}. '
        outside, unsure = set(), set()
        for path in paths:
            try:
                settings = unit_settings(Path(path).read_text(encoding='utf-8-sig'))
            except (OSError, ValueError):
                unsure.add(shown(path))
                continue
            for _, name, _ in settings:
                if name.startswith(('Exec', 'Listen')) or name in SOCKET_CHANGES:
                    outside.add(shown(name))
                elif name not in SOCKET_HARMLESS:
                    unsure.add(shown(name))
        if outside:
            text += (f'They open another port or run programs outside the protection of the player '
                     f'({", ".join(sorted(outside))}). Move them away and run install again. ')
        if unsure:
            text += f'Their effect could not be confirmed ({", ".join(sorted(unsure))}). Check that you want them. '
        if not outside and not unsure:
            text += 'All of their settings are known to be harmless.'
        return text.strip(), 'removed' if outside else 'unsure' if unsure else ''

    def refuse_drop_ins(self, outcome):
        """Files that take protection away also keep the player from starting, so stop before any change."""
        changed, doubt = self.drop_ins()
        if doubt != 'removed':
            return
        if self.lock_fd is not None:
            raise Failed(f'{changed} {outcome}')
        if self.load()['active']:
            with self.locked():  # Once the file is gone, the player must not go on as it was started.
                self.guard()
                self.save(unit_digest=RESTART_DUE)
        raise Refused(f'{changed} {outcome}')

    def effect(self, section, name, value, in_force, library):
        """'' if this setting is known not to weaken the protection, else 'unsure' or 'removed'."""
        if name in HARMLESS:
            return ''
        if section != '[Service]':
            return 'unsure'
        if name == 'RestrictSUIDSGID' and value.lower() in ('no', 'false', 'off', '0', 'n', 'f'):
            return ''
        if name in RELIED_ON:  # drop_ins() already compared what is in force.
            return '' if in_place(name, in_force.get(name), self.run_folder) else 'unsure'
        if name in ('ExecStartPre', 'ExecCondition') and value:  # Then the player is not the first command.
            return 'removed'
        if name in CLEARING_REMOVES and not value or name.startswith('Exec') and re.match(r'[-@:!|]*\+', value):
            return 'removed'
        if name == 'SystemCallFilter' and not value.startswith('~') and WITH_DENIED & set(value.split()):
            # Unless a later line denies it.
            return 'unsure' if in_place(name, in_force.get(name), self.run_folder) else 'removed'
        if (name == 'ReadOnlyPaths' or name == 'SystemCallFilter' and value.startswith('~')
                or (name, value) == ('SystemCallArchitectures', 'native')):
            return ''
        if name in ('BindPaths', 'BindReadOnlyPaths'):  # May bring back what is hidden.
            hidden = [real(path) for path in (self.run_folder, *HIDDEN,
                                              *(HOMES if in_force.get('ProtectHome') == 'tmpfs' else ()))]
            for word in value.replace('%t', self.run_folder).split():
                source = real(word.strip('"\'').lstrip('+-').partition(':')[0])
                if any(source == path or path in source.parents or source in path.parents for path in hidden):
                    return 'removed'
        if name == 'ReadWritePaths':
            try:
                paths = [word.lstrip('+-') for word in shlex.split(value)]
            except ValueError:
                return 'unsure'
            if all(path == '/tmp' for path in paths):  # Already allowed.
                return ''
            root, music = real(self.root), real(library or self.root)
            for path in (real(path) for path in paths if os.path.isabs(path) and '%' not in path):
                if path in (root, music, *root.parents) or root in path.parents or music in path.parents:
                    return 'removed'
        return 'unsure'

    def mounts(self, table=None):
        """Every mount, in the kernel's order. table: that of another process."""
        def path(field):
            return Path(os.fsdecode(re.sub(rb'\\([0-7]{3})', lambda match: bytes([int(match[1], 8)]), field)))
        try:
            rows = [line.split(b' ') for line in (table or self.mountinfo).read_bytes().splitlines()]
            result = [Mount(row[0], row[1], row[2], path(row[3]), path(row[4]), tuple(row[5].split(b',')),
                            row[row.index(b'-', 6) + 1]) for row in rows]
        except (OSError, IndexError, ValueError):
            result = []
        if not result:
            raise Refused('The list of mounted drives could not be read, so folders cannot be compared safely.')
        return Mounts(result)

    def visible(self, path, mounts):
        """The mount that path is really on, following mounts stacked on or over each other."""
        table = mounts if isinstance(mounts, Mounts) else Mounts(mounts)
        if not table.top:
            raise Refused('The list of mounted drives has no root, so folders cannot be compared safely.')
        current, seen = table.top, set()
        for folder in reversed((path, *path.parents)):
            while current.number not in seen:
                over = table.over.get((current.number, folder))
                if not over:
                    break
                seen.add(current.number)
                current = over
        return current

    def within(self, inner, outer, mounts):
        """Whether inner is outer or below it: by name, by inode, or through a bind mount."""
        def identity(path):
            try:
                info = os.stat(path)
                return info.st_dev, info.st_ino
            except OSError:
                return None

        def origin(path):
            mount = self.visible(path, mounts)
            return mount.device, mount.base / path.relative_to(mount.point)
        inner, outer = real(inner), real(outer)
        if inner == outer or outer in inner.parents:
            return True
        wanted = identity(outer)
        if wanted and any(identity(path) == wanted for path in (inner, *inner.parents)):
            return True
        (device, place), (other, above) = origin(inner), origin(outer)
        return device == other and (place == above or above in place.parents)

    def hand_started(self):
        """Whether a player outside our service holds the lock on the socket folder."""
        if self.service().get('ActiveState') in ('active', 'reloading', 'deactivating'):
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

    def drive(self, library):
        """The mount point that must be present for this library, or '' if there is none to check."""
        place = self.visible(real(library), self.mounts()).point
        return str(place) if self.is_drive(place) else ''

    def music_place(self, entry):
        """Where the music is on its drive, as the kernel writes it, or '' without a drive.

        A device number would not do: it can change from one start to the next.
        """
        if not entry['mount']:
            return ''
        library = real(entry['library'])
        mount = self.visible(library, self.mounts())
        try:
            place = str(mount.base / library.relative_to(mount.point))
        except ValueError:
            return ''
        return as_listed(place)

    def is_drive(self, place):
        try:
            return os.stat(place).st_dev != os.stat(os.path.join(place, '..')).st_dev
        except OSError:
            return False

    def overlap_problems(self, library, what='The music folder'):
        # Everything this tool or systemd may remove. logind empties the whole
        # runtime folder at logout.
        places = (self.root, self.unit.parent, Path(self.env.get('XDG_RUNTIME_DIR') or '/run'),
                  Path(f'/run/user/{self.uid}'))
        try:
            mounts = self.mounts()
            for path in places:
                if self.within(library, path, mounts) or self.within(path, library, mounts):
                    return [f'{what} {shown(library)} overlaps {shown(str(path))}, where files are written and '
                            'removed. Choose another folder'
                            + (', one that holds only music.' if what == 'The music folder' else '.')]
        except Refused as error:
            return list(error.problems)
        return []

    def setting_problems(self, entry, test_device):
        problems = []
        for name in (*SETTINGS, 'mount'):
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
        dead, silent = self.dead_music(entry)
        if dead:
            problems.append(dead)
        if silent:
            return problems  # Everything below would wait for the drive.
        problems += self.hidden_problems(entry)
        library = entry['library']
        if entry['mount'] and not self.is_drive(entry['mount']):
            problems.append(f'The drive with the music is not mounted at {shown(entry["mount"])}.')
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
            if not dead:
                problems.append(f'The music folder {shown(library)} cannot be read: {error.strerror}.')
        else:
            problems += self.overlap_problems(library)
        device = entry['device']
        if device == 'hw' or device.startswith('hw:'):
            problems.append(f'The player refuses the raw audio device {shown(device)}, which may play at the wrong '
                            'speed. Use default, or plughw: in place of hw:.')
        elif not device or device.startswith('-') or not device.isprintable() or len(device.encode()) > 128:
            problems.append('The audio device name is empty or unusable.')
        elif test_device and entry['aplay'] and os.access(entry['aplay'], os.X_OK):
            problems += self.sound_problems(entry)
        return problems

    def try_device(self, aplay, device):
        """Open a device and play a tenth of a second of digital silence. Returns (what it leads to, any error).

        The first is 'direct', 'pulse', 'pipewire', 'dmix', 'busy' or '' if unknown, from
        aplay's own description of the device.
        """
        # Without --nonblock, aplay waits for as long as another program holds it.
        code, _, err = self.run([aplay, '-q', '-D', device, '-v', '-t', 'raw', '-f', 'S16_LE',
                                 '-r', '48000', '-c', '2', '--nonblock', '-'], 5, data=bytes(19200))
        if code != 0:
            return ('busy' if 'busy' in err.lower() else ''), ' '.join(err.split())[-300:] or f'aplay exit {code}'
        for kind, text in (('pulse', 'ALSA <-> PulseAudio PCM'), ('pipewire', 'ALSA <-> PipeWire PCM'),
                           ('dmix', 'Direct Stream Mixing PCM'), ('dmix', 'Direct Share PCM'),
                           ('dmix', 'Direct Snoop'), ('direct', 'Hardware PCM card')):
            if text in err:
                return kind, ''
        return '', ''

    def sound_problems(self, entry):
        """Test the device, and set entry['sound'] to what it leads to, if the owner has allowed that."""
        device, before = entry['device'], entry['sound']
        kind, error = self.try_device(entry['aplay'], device)
        if kind == 'busy':
            self.say(f'The audio device {shown(device)} is in use, so it was not tested. As long as another program '
                     f'holds it, the player will have no sound. {self.sound_users()}')
            if device.startswith('plughw:'):
                kind = 'direct'
            elif before in SOUND and before != 'any':
                kind = before
            else:
                return ['So it cannot be told whether it plays directly or through a sound server. Stop the other '
                        'program, or the player, and try again.']
        elif error:
            return [f'The audio device {shown(device)} could not be opened: {shown(error)}']
        entry['sound'] = kind
        if kind == 'direct' and self.card_is_new():
            return [f'{CARD_IS_NEW} Restart the computer, then run this again.']
        if kind == 'direct' or kind in SOUND and (self.allow_sound_server or kind == before):
            return []
        if kind in SOUND:
            name = {'pulse': 'PulseAudio (or PipeWire in its place)', 'pipewire': 'PipeWire'}[kind]
            return [f'The audio device {shown(device)} plays through a sound server, {name}. A sound server lets other '
                    'programs use the sound card at the same time, but it also takes requests to load program code, so '
                    'a hostile music file might use it to run programs as you. ' + self.direct_devices(entry)
                    + ' If you accept that risk, run install again with --allow-sound-server.']
        if kind == 'dmix':
            return [f'The audio device {shown(device)} shares the sound card with other programs through shared memory '
                    '(ALSA calls this dmix or dshare), which this service is not allowed to use. '
                    + self.direct_devices(entry)]
        return [f'It could not be told how the audio device {shown(device)} plays. ' + self.direct_devices(entry)]

    def direct_devices(self, entry):
        """Direct devices that work now, as advice."""
        code, out, _ = self.run([entry['aplay'], '-L'], 10)
        names = [line.strip() for line in out.splitlines() if line.startswith('plughw:')] if code == 0 else []
        free = [name for name in names[:6] if self.try_device(entry['aplay'], name)[0] == 'direct']
        if free:
            return ('Recommended: use the sound card directly, which needs no other program, though only one program '
                    f'can then use it at a time. These work now: {", ".join(map(shown, free))}.')
        return ('Recommended: use the sound card directly, with a plughw: device. None was found that is free now. '
                'aplay -L lists them.')

    def source_problems(self):
        """Check the checkout and toolchain for self.commit; sets pin and build environment."""
        if self.from_release:
            return self.release_problems()
        problems = []
        self.pin = ''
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
        # A version that was installed before must not wait for its sound device.
        problems += self.setting_problems(entry, test_device=source)
        if source:
            version = re.match(r'systemd (\d+)', self.systemd_version())
            if not version or int(version[1]) < OLDEST_SYSTEMD:
                problems.append(f'This needs systemd {OLDEST_SYSTEMD} or newer; this machine has '
                                f'{self.systemd_version()}. Older versions, as in Debian 11 and Ubuntu 22.04, are not '
                                'known to protect a user service as this one needs.')
            problems += self.source_problems()
        if problems:
            raise Refused(*problems)

    # Versions

    def intact(self, name):
        folder = self.versions / name
        try:
            manifest = json.loads((folder / 'manifest.json').read_bytes())
            return (isinstance(manifest, dict) and stored_name(manifest) == name
                    and manifest['sha256'] == digest(folder / BINARY))
        except (OSError, ValueError, KeyError, TypeError):
            return False

    def other_bytes(self, entry):
        """Whether the release here has another player than the stored one of the same version and commit."""
        return digest(self.binary(entry)) != self.release['sha256']

    def knows_lan(self, name):
        """Whether a stored version has network control. An older player would refuse its options and not start."""
        try:
            return json.loads((self.versions / name / 'manifest.json').read_bytes()).get('network_control') == KNOWS_LAN
        except (OSError, ValueError, AttributeError):
            return False

    def clear_build(self):
        """Delete the build folder if it carries our mark. Anything else there is not ours and stays."""
        mark = self.build_dir / SCRATCH
        if self.build_dir.is_symlink() or not self.build_dir.is_dir():
            return
        names = os.listdir(self.build_dir)
        if names and (mark.is_symlink() or not mark.is_file()):
            return
        self.refuse_mounts()
        self.step('clear build')

        def stop(_function, path, error):
            error = error if isinstance(error, OSError) else error[1]
            error.filename = os.fspath(path)  # The whole path, for blocked().
            raise error
        handler = {'onexc' if sys.version_info >= (3, 12) else 'onerror': stop}
        for name in names:
            path = self.build_dir / name
            if path.is_dir() and not path.is_symlink():
                shutil.rmtree(path, **handler)
            elif name != SCRATCH:
                self.unlink(path)
        self.unlink(mark)  # Last, or an interruption would leave files without a mark.
        os.rmdir(self.build_dir)

    def tidy(self):
        """Remove what is no longer needed. Failing to must not stop anything else."""
        for remove in (self.clear_build, self.prune):
            try:
                remove()
            except OSError as error:
                self.say(self.blocked(error))
            except Refused as error:
                self.say(str(error))

    def blocked(self, error):
        """Name what stopped a change, and suggest chmod only if that would help."""
        if not isinstance(error.filename, (str, bytes, os.PathLike)):
            return str(error)
        path = Path(os.path.abspath(os.fsdecode(error.filename)))
        text = f'{shown(str(path))} could not be changed or removed: {error.strerror}.'
        if error.errno not in (errno.EACCES, errno.EPERM):
            return text
        try:
            for folder in (*reversed(path.parents), path):
                need = os.R_OK | os.W_OK | os.X_OK if folder in (path.parent, path) else os.X_OK
                if folder.is_symlink() or not folder.is_dir() or os.access(folder, need):
                    continue
                text += f' The folder {shown(str(folder))} does not allow it.'
                if folder.stat().st_uid == os.geteuid():
                    text += f' To allow it, run: chmod u+rwx -- {shlex.quote(str(folder))}'
                else:
                    text += (f' It belongs to user {folder.stat().st_uid}: '
                             'ask that user or an administrator to allow it.')
                return text
        except OSError:
            pass  # Not even the folders can be examined, for example behind a link.
        return text

    def rehearse(self, entry):
        """Before any change, run the service's own check in short-lived services with the same protection."""
        self.step('check protection')
        # The install folder may not exist yet. Its nearest folder must be read-only too.
        place = next(path for path in (self.root, *self.root.parents) if path.is_dir())
        for folder in {place, Path(self.home)}:
            if not os.access(folder, os.W_OK):
                raise Refused(f'You cannot write to {shown(str(folder))}, so nothing can be installed there, and the '
                              'service\'s protection could not be tested on it.')
        # As in the unit: one command, in which the check becomes the player. Here a probe
        # takes the player's place.
        probe = ('-I', '-S', '-c', PROBE, str(os.stat('/proc/self/ns/net').st_ino))
        limits = ()
        if recorded_lan(entry) and 'commit' in entry:
            engine = self.versions / stored_name(entry) / BINARY
            if engine.is_file():  # A new version is tried again once it is built: see renew().
                limits = ('-I', '-S', '-c', LIMITS, str(engine))
        code, err = self.sandboxed(place, entry, '/bin/sh', '-c', start_command(entry), *check_words(place, entry)[1:],
                                   sys.executable, *limits, *probe)
        if code != 0 and self.runtime_full():
            raise Refused(f'Your runtime folder {shown(self.run_folder)} is full, so systemd cannot start a service. '
                          'Free some space there, or log out and in again. Nothing was changed.')
        found = shutil.which('systemd-run', path=self.env.get('PATH', ''))
        if code in CHECK_FAILURES and found:
            raise Refused('The player could not run as a service here, so nothing was changed: '
                          f'{self.explain(code)}.')
        if code != 0:
            raise Refused('A short test service could not be run to its end, so nothing is known about the protection '
                          f'the player would get here ({shown(err.strip()[:200]) or f"systemd-run: {code}"}). Nothing '
                          'was changed. systemd may say more: journalctl --user -n 50')

    def runtime_full(self):
        try:
            room = os.statvfs(self.run_folder)
        except OSError:
            return False
        return room.f_bavail * room.f_frsize < 1 << 16 or room.f_files > 0 and room.f_favail < 16

    def sandboxed(self, place, entry, *words):
        # Here systemd takes paths as they are: %t works only in a unit file.
        lines = (*(line.replace('%t', self.run_folder) for line in sandbox_lines(place, entry, specifiers=False)),
                 'ReadOnlyPaths=' + quote('-' + entry['library'], specifiers=False), 'RuntimeMaxSec=60')
        code, _, err = self.run(['systemd-run', '--user', '--wait', '--collect', '--quiet',
                                 *(word for line in lines for word in ('-p', line)), '--',
                                 *(word.replace('$', '$$') for word in words)], 90)
        return code, err

    def explain(self, code):
        """What an exit code of the service or its check means, its cause if known, and what the owner can do."""
        text = CHECK_FAILURES[code].format(code)
        if code not in NOT_PROTECTED:
            return text
        text += '. The protections were not weakened. '
        cause = self.namespace_limit() if code in NEED_NAMESPACES else ''
        if cause:
            return f'{text}{cause}{CHOICES}'
        return (f'{text}The cause is not known. This machine has {self.systemd_version()}; the protection was only '
                'shown to work with systemd 257. systemd may say more: journalctl --user -n 50')

    def systemd_version(self):
        code, out, _ = self.run(['systemctl', '--version'], 10)
        return shown(out.split('\n')[0][:80]) if code == 0 and out.startswith('systemd ') else 'an unknown systemd'

    def namespace_limit(self):
        """What stops this account from using user namespaces, if the system says so."""
        for name, value, text in (
                ('kernel/apparmor_restrict_unprivileged_userns', '1',
                 'AppArmor limits user namespaces on this machine ({}), as Ubuntu 24.04 and 26.04 do by default. '),
                ('kernel/unprivileged_userns_clone', '0',
                 'User namespaces are turned off for ordinary accounts ({}). '),
                ('user/max_user_namespaces', '0', 'User namespaces are turned off on this machine ({}). '),
                ('user/max_net_namespaces', '0', 'Network namespaces are turned off on this machine ({}). ')):
            try:
                if (self.kernel / name).read_text().strip() == value:
                    return text.format(f'{name.replace("/", ".")} is {value}')
            except OSError:
                pass
        return ''

    def warn_if_small(self):
        free = shutil.disk_usage(self.root).free
        if free < self.build_disk:
            self.say(f'Warning: only {free / (1 << 30):.1f} GB of disk space is free. The build may need more than '
                     f'{self.build_disk / (1 << 30):g} GB and fail.')
        try:
            sizes = dict(line.split(':', 1) for line in self.meminfo.read_text().splitlines() if ':' in line)
            memory = sum(int(sizes[name].split()[0]) for name in ('MemAvailable', 'SwapFree')) << 10
        except (OSError, KeyError, ValueError, IndexError):
            return
        if memory < self.build_memory:
            self.say(f'Warning: only {memory / (1 << 30):.1f} GB of memory and swap is free. The build may need more '
                     f'than {self.build_memory / (1 << 30):g} GB, and could be stopped or slow the machine down.')

    def build(self):
        """Build the commit itself, not the working files, then store it by commit."""
        self.clear_build()
        if os.path.lexists(self.build_dir):
            raise Failed(f'{shown(str(self.build_dir))} is in the way. It does not carry this tool\'s mark, so it '
                         'was left alone. Move it away and try again.')
        source, output = self.build_dir / 'source', self.build_dir / 'target'
        self.step('create build')
        self.build_dir.mkdir(mode=0o700)
        self.step('mark build')
        (self.build_dir / SCRATCH).touch(mode=0o600)
        source.mkdir(mode=0o700)
        archive = self.build_dir / 'source.tar'
        code, _, err = self.git('archive', '--format=tar', f'--output={archive}', self.commit)
        if code != 0:
            raise Failed(f'git could not export the commit: {err.strip()[-300:]}')
        try:
            with tarfile.open(archive) as stream:
                # Python before 3.11.4 lacks the filter; this archive is our own commit.
                stream.extractall(source, **({'filter': 'data'} if hasattr(tarfile, 'data_filter') else {}))
        except tarfile.TarError as error:
            raise Failed(f'The exported commit could not be unpacked: {error}') from error
        self.verify_source(source)
        options = source / 'engine/src/local_player/mod.rs'
        text = options.read_text(errors='replace') if options.is_file() else ''
        # Only whether it knows the options, or it would not start. Whether its limits work is asked before lan on.
        knows_lan = '"--lan-listener"' in text and '"none"' in text
        # Cargo reads configuration from CARGO_HOME and from every folder above its
        # working folder. Give it an empty home and start it at the top.
        for name in ('config', 'config.toml'):
            if os.path.lexists(self.cargo_config / name):
                raise Failed(f'{self.cargo_config / name} would change the build. This tool does not use it.')
        cargo_home = self.build_dir / 'cargo-home'
        cargo_home.mkdir(mode=0o700)
        env = {**self.build_env, 'CARGO_HOME': str(cargo_home)}
        shared = ['--locked', '--manifest-path', str(source / 'Cargo.toml')]
        for name in ('config.toml', 'config'):
            if (source / '.cargo' / name).is_file():
                shared += ['--config', str(source / '.cargo' / name)]
                break
        target = TARGETS[self.machine]
        self.say(f'Building {self.commit[:12]} with Rust {self.pin}. This can take a long time on a small machine.')
        for args in (['fetch', *shared, '--target', target],
                     ['build', *shared, '--offline', '--release', '--package', 'cassist-engine',
                      '--bin', BINARY, '--target', target, '--target-dir', str(output)]):
            self.step('cargo ' + args[0])
            # Cargo shares the lock, so if this tool is killed, no other run can
            # start until the orphaned build has ended. Otherwise run() ends its group.
            code, _, err = self.run([self.cargo, *args], self.build_seconds, env=env,
                                    show_errors=True, cwd='/', keep=(self.lock_fd,))
            if code != 0:
                raise Failed(f'cargo {args[0]} failed (exit {code}). {err}'.strip())
        built = output / target / 'release' / BINARY
        if built.is_symlink() or not built.is_file():
            raise Failed('The build finished without producing the player.')
        self.store(built, digest(built), {'target': target, 'toolchain': self.pin,
                                          'network_control': KNOWS_LAN if knows_lan else False})
        self.clear_build()
        self.say(f'Built {self.commit[:12]}, SHA-256 {digest(self.versions / self.commit / BINARY)}.')

    def store_release(self):
        self.store(Path(self.checkout, BINARY), self.release['sha256'], {
            'target': self.release['target'],
            'network_control': KNOWS_LAN if self.release['network_control'] else False})
        self.say(f'Stored release {self.version}, SHA-256 {self.release["sha256"]}.')

    def store(self, engine, expected, facts):
        """Copy a player into its version folder. What was copied must have the expected digest."""
        about = {'commit': self.commit, 'version': self.version}
        folder = self.versions / stored_name(about)
        self.step('create version')
        folder.mkdir(parents=True, exist_ok=True, mode=0o700)
        # A version is complete when both fit together: see intact(). So what is there stays until it is replaced,
        # and a damaged version is never made worse by an interruption.
        with open(engine, 'rb') as stream:
            self.write(folder / BINARY, stream, 0o500, expected)
        self.write(folder / 'manifest.json', json.dumps(
            {**about, 'sha256': expected, **facts}, indent=1, sort_keys=True).encode() + b'\n')
        sync_directory(self.versions)

    def verify_source(self, source):
        """Compare every exported file with the commit: attributes and filters can alter an export."""
        code, out, err = self.git('ls-tree', '-r', '-z', '--full-tree', self.commit)
        if code != 0:
            raise Failed(f'git could not list the commit: {err.strip()[-300:]}')
        expected = {}
        for line in out.split('\0')[:-1]:
            details, _, name = line.partition('\t')
            mode, _, identity = details.split(' ')
            expected[name] = mode, identity
        found = {}
        for path in source.rglob('*'):
            info = path.lstat()
            if stat.S_ISDIR(info.st_mode):
                continue
            if stat.S_ISLNK(info.st_mode):
                mode, data = '120000', os.fsencode(os.readlink(path))
            else:
                mode, data = '100755' if info.st_mode & 0o100 else '100644', path.read_bytes()
            # git's own object name, in the repository's hash.
            method = hashlib.sha256 if len(self.commit) == 64 else hashlib.sha1
            name = os.fsencode(path.relative_to(source)).decode(errors='replace')
            found[name] = mode, method(b'blob %d\0' % len(data) + data).hexdigest()
        wrong = sorted(name for name in expected.keys() | found.keys() if expected.get(name) != found.get(name))
        if wrong:
            raise Failed(f'The exported source differs from the commit in {len(wrong)} file(s), first '
                         f'{shown(wrong[0])}. Check .git/info/attributes and your git configuration.')

    def stored(self):
        try:
            return [path for path in self.versions.iterdir()
                    if (COMMIT.match(path.name) or valid_version(path.name[:-65]) and path.name[-65] == '-'
                        and COMMIT.match(path.name[-64:])) and path.is_dir() and not path.is_symlink()]
        except FileNotFoundError:
            return []

    def remove_version(self, folder):
        self.step('remove version')
        for name in ('manifest.json', BINARY, '.manifest.json.tmp', f'.{BINARY}.tmp'):
            self.unlink(folder / name)
        self.remove_empty(folder)

    def remove_empty(self, folder):
        try:
            os.rmdir(folder)
        except FileNotFoundError:
            pass
        except OSError as error:
            if error.errno not in (errno.ENOTEMPTY, errno.EEXIST):
                raise
            self.say(f'Left {shown(str(folder))}: it holds files this tool did not create.')

    def discard(self, folder):
        """Remove a version that is no longer needed. Failing to must not stop anything else."""
        try:
            self.remove_version(folder)
        except OSError as error:
            self.say(self.blocked(error))

    def prune(self):
        """Keep active, rollback and the newest others up to KEEP; drop partial ones."""
        state = self.load()
        needed = {stored_name(state[key]) for key in ('active', 'previous') if state[key]}
        spare = []
        for folder in self.stored():
            if folder.name in needed:
                continue
            try:
                spare.append(((folder / 'manifest.json').stat().st_mtime_ns, folder))
            except FileNotFoundError:
                self.discard(folder)
        spare.sort(reverse=True)
        for _, folder in spare[max(0, KEEP - max(2, len(needed))):]:
            self.discard(folder)

    # Service

    def binary(self, entry):
        return self.versions / stored_name(entry) / BINARY

    def probe(self, entry, timeout):
        """Ask the player once: (True, False or None if that proves nothing; what it said; its report).

        Only the fields used here matter: the player may add others.
        """
        code, out, err = self.run([str(self.binary(entry)), 'player', 'status'], timeout)
        text = shown((out or err).strip()[:2000])
        if code is None or code != 0 and err.split('\n')[0].strip() in BUSY:
            return None, text, {}
        try:
            report = json.loads(out)
        except ValueError:
            report = None
        if not isinstance(report, dict):
            report = {}
        self.explained = err[:2000]  # The player's own words about network control, for people.
        return code == 0 and report.get('state') in ('stopped', 'playing', 'paused', 'failed'), text, report

    def start_failure(self):
        """Why systemd or the check in the unit refused to start the player, or ''."""
        # ExecStartPre: installs from before the check and the player were one command.
        code, out, _ = self.systemctl('show', '-p', 'ExecStartPre', '-p', 'ExecStart', UNIT, timeout=10)
        for status in re.findall(r'code=exited ; status=(\d+)', out) if code == 0 else ():
            if int(status) in CHECK_FAILURES:
                changed, doubt = self.drop_ins()
                return self.explain(int(status)) + (f'. {changed}' if doubt == 'removed' else '')
        return ''

    def healthy(self, entry, fresh=True):
        """Return '' once one process has stayed healthy for stable_seconds, else the last reason."""
        deadline = self.clock() + self.health_seconds
        since, last_pid = None, None
        while True:
            service = self.service()
            pid, active = service.get('MainPID'), service.get('ActiveState')
            reason = f'the service is {active or "unknown"}'
            if active != 'active':
                failure = self.start_failure()
                if failure or active in ('failed', 'inactive'):
                    return failure or reason
                if service.get('ExecMainCode') == '1' and service.get('ExecMainStatus') not in (None, '0'):
                    reason = (f'the player ended by itself with exit {service["ExecMainStatus"]}, and is started again '
                              'and again')
            good = False
            if active == 'active' and pid not in (None, '0'):
                good, text, report = self.probe(entry, max(1, min(self.status_seconds, deadline - self.clock())))
                if good and fresh and report['state'] == 'failed':
                    return f'the player reports a failure right after starting: {text[:300]}'
                reason = (f'the player was too busy to answer ({text[:300]})' if good is None else
                          f'the player is not healthy: {text[:300]}')
            # The same process must stay healthy, or a crash loop could pass. A busy
            # answer neither starts, ends nor completes the healthy period.
            if pid != last_pid or good is False:
                since = None
            last_pid = pid
            if good:
                since = self.clock() if since is None else since
                if self.clock() - since >= self.stable_seconds:
                    return self.music_failure(entry, deadline)
                reason = f'the player did not stay healthy for {self.stable_seconds:g} seconds'
            if self.clock() >= deadline:
                return reason
            self.sleep(self.poll_seconds)

    def music_failure(self, entry, deadline=0):
        """Why the running player cannot read its music folder, or ''. Playing itself is not tested.

        An empty folder, a slow drive and one that was just removed are no fault of the
        version, so they are said, and nothing is undone for them.
        """
        while True:
            code, out, err = self.run([str(self.binary(entry)), 'player', 'list'], self.status_seconds)
            error = err.split('\n')[0].strip()
            if code == 0:
                self.listed = bool(out.strip())
                if not self.listed:
                    self.say('The music folder is empty, or holds nothing that the player can show.')
                return ''
            # One error of a drive that is just waking up must not undo a good version.
            if error in ('unsupported_kernel', 'permission_denied') or self.clock() >= deadline:
                break
            self.sleep(self.poll_seconds)
        if code is None or error in BUSY:
            self.say('The player did not read the music folder in time, so it is not known whether it can. '
                     'Try: cassist-engine player list')
            return ''
        if entry['mount'] and not self.is_drive(entry['mount']):
            self.say('The drive with the music is not there now, so it could not be read.')
            return ''
        cause = {
            'unsupported_kernel': 'something keeps the service from opening files the way the player does: '
                                  + CHECK_FAILURES[98],
            'permission_denied': 'this user may not read it',
            'library_io': 'the drive or the file system reports an error'}.get(
                error, 'the player says ' + (shown(error[:80]) or 'nothing'))
        return f'the player runs, but cannot read the music folder: {cause}'

    def apply(self, entry, strict=False):
        lan, why = self.lan_verdict(entry)
        if why:  # When an interrupted run is repaired. finish_lan_off() then proves that the port is closed.
            self.say(f'The player starts without network control, because {why}. The key and the paired '
                     'devices are kept.')
        entry = {**entry, 'lan': lan}  # Whatever the record says.
        self.guard()
        self.refuse_hand_started()
        self.switch(stored_name(entry))
        text = unit_text(self.current / BINARY, entry).encode()
        # First, so that no failure can leave an older process running unnoticed.
        self.save(unit_digest=RESTART_DUE)
        if recorded_lan(entry):
            self.write(self.socket, socket_text(self.root, recorded_lan(entry)).encode())
        self.write(self.unit, text)
        if not recorded_lan(entry):
            self.stop_socket()
            self.remove_socket()
        self.manage('daemon-reload')
        self.guard()  # systemd must now have loaded this file, not another one.
        dead, silent = self.dead_music(entry)
        if silent:  # Only now, when no port is open any more that must not be.
            raise Failed(f'{dead} The service was not restarted.')
        if strict:  # Before a first install, systemd did not say which files change the service.
            self.refuse_drop_ins('The version was not changed.')
        self.manage('enable', UNIT)
        self.systemctl('reset-failed', UNIT)
        overlap = self.overlap_problems(entry['library'])  # Mounts and links may have changed since the first check.
        if overlap:
            raise Failed(' '.join(overlap))
        try:
            self.manage('restart', UNIT)
        except Failed as error:
            failure = self.start_failure()
            raise Failed(f'The service could not start: {failure}.' if failure else str(error)) from error
        self.step('check health')

    def remove_socket(self):
        self.step('remove socket')
        if self.ours(self.socket) and self.unlink(self.socket):
            sync_directory(self.socket.parent)

    def units_digest(self):
        """One digest for our unit files. Without a socket it is that of the service file, as ever."""
        port = self.socket.read_bytes() if self.socket.exists() else b''
        return hashlib.sha256(self.unit.read_bytes() + (b'\0' + port if port else b'')).hexdigest()

    def as_written(self, entry):
        """Whether the files on disk are exactly what this tool writes for entry."""
        try:
            text = self.unit.read_bytes()
            # The same folder may have been given under another name; ours() checks it.
            root = Path(json.loads(text.split(b'\n')[1].partition(b': ')[2]))
            return (self.intact(stored_name(entry)) and os.readlink(self.current) == f'versions/{stored_name(entry)}'
                    and text == unit_text(root / 'current' / BINARY, entry).encode()
                    and (self.socket.read_bytes() == socket_text(root, recorded_lan(entry)).encode()
                         if recorded_lan(entry) else
                         not os.path.lexists(self.socket)))
        except (OSError, ValueError, IndexError, TypeError):
            return False

    def changed(self, state):
        """Whether the installed files were altered; None if there is no record to tell.

        Compared with what was installed, not with this version's template.
        """
        try:
            if os.readlink(self.current) != f'versions/{stored_name(state["active"])}':
                return True
            if state['unit_digest']:
                return self.units_digest() != state['unit_digest']
        except OSError:
            return True
        return False if self.as_written(state['active']) else None

    def started_before_a_change(self):
        """Whether files that change our service were added, changed or removed after the player started.

        Only folders for such files count, not other services. A whole folder that was
        removed is not noticed here; install records a due restart when it objects to one.
        """
        started = self.process_start(self.service().get('MainPID', '0'))
        if started is None:
            return False
        for folder in self.unit_path():
            if folder.name.startswith(('generator', 'transient')):
                continue  # systemd rewrites these by itself.
            for name in (UNIT, 'cassist-.service', 'service', *(
                    (SOCKET, 'cassist-.socket', 'socket') if os.path.lexists(self.socket) else ())):
                try:
                    if (folder / f'{name}.d').stat().st_mtime > started + 1:  # Known to about 0.01 s.
                        return True
                except OSError:
                    pass
        return False

    def sees(self, process, path):
        """Whether a process sees the machine's own folder there, not an empty one in its place.

        Both are often a tmpfs, so only the device number tells them apart.
        """
        try:
            outside = os.stat(path).st_dev
            return os.stat(process / 'root' / path.relative_to('/')).st_dev == outside
        except (FileNotFoundError, NotADirectoryError):
            return False

    def key_is_open(self, lan):
        """What would let a program in the service reach the key of the running player: a list, None if unknown.

        Both are made by the player itself once it runs, so no check before the start can see
        them. This is about programs that a music file took over. Other programs of this user
        outside the service can reach both anyway: the kernel gives whoever started a user
        namespace every right in it, so even a player that closed its memory can be read.
        """
        pid = self.service().get('MainPID', '0')
        try:
            # The kernel gives these files to root as long as the player keeps its memory closed.
            memory = os.stat(self.processes / pid / 'environ').st_uid == self.uid
            # The one that the player has, which may have been renamed since, and the one there now.
            # If both are lost, there is no key, and the player says that it has none.
            folder = 0
            for path in (self.processes / pid / 'root' / Path(lan['state']).relative_to('/'), lan['state']):
                try:
                    folder |= stat.S_IMODE(os.lstat(path).st_mode)
                except FileNotFoundError:
                    pass
        except OSError:
            return None
        return [what for what, is_open in (('the memory of the player', memory),
                                           ('the folder with its key', folder & 0o300)) if is_open]

    def unexpected_mounts(self, process, words, entry):
        """The settings whose effect is missing in a running player, by its complete list of mounts.

        Compared is what is there with everything that the unit gives, not with a list of
        dangers: whatever else shows below these folders was added by another file, which
        may be gone by now.
        """
        def original(path):
            """Where the machine itself has this: the device, and the folder there."""
            mount = self.visible(path, outside)
            return mount.device, mount.base / path.relative_to(mount.point)

        def below(path, folders):
            return any(folder in (path, *path.parents) for folder in folders)
        outside, inside = self.mounts(), self.mounts(process / 'mountinfo')
        mounts_here, mounts_there = ([(mount.point, mount.device, mount.base) for mount in table]
                                     for table in (inside, outside))
        there = set(mounts_there)
        devices = {mount.device for mount in outside}
        run, lan = real(self.run_folder), listens(words)
        homes = {real(path) for path in self.home_folders}
        # Each as given and without links: systemd mounts at the one or the other.
        hidden = {path for name in (*HIDDEN, self.run_folder) for path in (Path(name), real(name))}
        hidden |= {*homes, Path('/run/user')} if lan else set()
        scratch = {path for name in WRITABLE_HIDDEN for path in (Path(name), real(name))}
        own = {name: Path(words[words.index(name) + 1]) for name in ('--library', '--state') if name in words}
        shown_folders = [*(Path('/dev') / name for name in ('null', 'zero', 'full', 'random', 'urandom', 'snd')),
                         *(run / name for name in (RUNTIME, 'pulse', 'pipewire-0'))]
        if entry:
            sound = SOUND[entry['sound']][1]
            shown_folders = [path for path in shown_folders if path.name not in {'pulse', 'pipewire-0'} - set(sound)]
        drive = entry['mount'] if entry else ''
        if drive.startswith('/run/'):
            shown_folders += [Path(drive), *(own[name] for name in ('--library',) if name in own)]
        if lan:
            shown_folders += [self.root, *own.values()]
        shown_folders = {*shown_folders, *map(real, shown_folders)}
        library = real(own['--library']) if '--library' in own else None
        # The kernel lists what was mounted later, and so reached the service from outside, after
        # all that systemd prepared before the start. The empty folders are the last of that.
        last = max((position for position, mount in enumerate(inside)
                    if mount.point in hidden and mount.device not in devices), default=len(inside))
        # The unit's own empty folders. Before 255, systemd shows a part of one again at its own
        # place, read-only: /run/user of the empty /run, for ProtectHome=read-only. Read in the
        # source of 252.39, 253 and 254; 255 passes over a place that was missing at first.
        empty = {mount.device: mount.point for mount in inside if mount.point in hidden and mount.kind == b'tmpfs'
                 and mount.base == Path('/') and mount.device not in devices}
        read_only = {path for name in (own.get('--library'), self.root, Path(drive) if drive else None) if name
                     for path in (name, real(name))}
        # The player writes there, also if it is on the same drive as the music, such as a /home of its own.
        state = {path for name in (own.get('--state'),) if name for path in (name, real(name))}

        def closed(path):
            return below(path, read_only) and not below(path, state)
        missing = set()
        for position, mount in enumerate(inside):
            place = mount.point
            same = place, mount.device, mount.base
            later = position > last and mounts_here.count(same) <= mounts_there.count(same)
            at_home = below(place, homes)
            special = not at_home and below(place, hidden)
            if self.visible(place, inside).number != mount.number:
                continue  # Covered by a later one.
            if place in hidden:
                # A new empty one, not one that the machine has, such as /run in the place of /tmp.
                expected = (mount.kind == b'tmpfs' and mount.device not in devices
                            and (b'ro' in mount.options or place in scratch))
            elif (mount.device in empty and mount.base != Path('/') and b'ro' in mount.options
                  and place == empty[mount.device] / mount.base.relative_to('/')):
                expected = True
            elif place in shown_folders:
                here = real(place)
                device, base = original(here)
                # The kernel adds '//deleted' to a folder that was made anew outside: see stale_sound().
                expected = mount.device == device and mount.base in (base, base / 'deleted') and (
                    b'ro' in mount.options or later or not closed(place))
                if drive and here in (library, real(drive)):  # It may be gone, or back as another device.
                    expected = (mount.base == base if self.is_drive(drive) else
                                here != library or not entry['place'] or as_listed(mount.base) == entry['place'])
            elif (drive and library and real(place) == real(drive) and not self.is_drive(drive) and entry['place']
                  and library.is_relative_to(real(drive))):
                # The drive was removed, but the service keeps it as long as the music folder is mounted on it.
                # Its device can still be there, if the machine has it mounted at another place too.
                expected = (b'ro' in mount.options
                            and as_listed(mount.base / library.relative_to(real(drive))) == entry['place'])
            elif special or lan and at_home:  # What is mounted in a shown folder comes with it.
                # The service can show a drive several times, so a later one in it too: not counted here. What the
                # unit itself mounts in these folders is always before the last empty one, /var/tmp.
                expected = below(place, shown_folders) and same in there and (
                    b'ro' in mount.options or position > last or not closed(place))
            elif mount.device not in devices:
                expected = True  # A new empty folder, or a drive that was removed: nothing that the machine has now.
            else:  # Everywhere else: the same as the machine has there, and read-only unless it was mounted later.
                # systemd itself leaves the kernel's own folders and unused automounts writable.
                kernel = below(place, (Path('/proc'), Path('/sys'))) or mount.kind == b'autofs'
                expected = (mount.device, mount.base) == original(place) and (
                    b'ro' in mount.options or later or kernel or place in state)
            if not expected and library and real(place) == library:
                missing.add(MUSIC)
            elif not expected:
                missing.add('ProtectHome' if at_home else 'TemporaryFileSystem' if special else 'ProtectSystem')
        return missing

    def running_weakness(self, entry=None):
        """Protection that the running player visibly lacks; None if that cannot be told. entry: what it should run.

        A file that weakened it may be gone by now, while the player goes on as it was
        started. What cannot be seen from outside, such as single system calls, the
        check at the start has tested from within.
        """
        pid = self.service().get('MainPID', '0')
        if pid == '0':
            return None
        process = self.processes / pid
        try:
            status = dict(line.split(':', 1) for line in (process / 'status').read_text().splitlines() if ':' in line)
            users = (process / 'uid_map').read_text().split()
            network = os.stat(process / 'ns/net').st_ino == os.stat('/proc/self/ns/net').st_ino
            limits = (process / 'limits').read_text()
            rows = [line.split(' ') for line in (process / 'mountinfo').read_text().splitlines()]
            root = [row[5].split(',') for row in rows if row[4] == '/'][-1]  # The last one shows.
            os.stat(process / 'root')
            seen = [path for path in {real(path) for path in (*HIDDEN, self.run_folder)} if self.sees(process, path)]
            words = [os.fsdecode(word) for word in (process / 'cmdline').read_bytes().split(b'\0')]
            home = listens(words) and self.sees(process, real(self.home))
            more = self.unexpected_mounts(process, words, entry or self.load(any_unit=True)['active'])
        except (OSError, ValueError, IndexError, Refused):
            return None
        weak = [name for name, missing in (
            ('NoNewPrivileges', status.get('NoNewPrivs', '').strip() != '1'),
            ('SystemCallFilter', status.get('Seccomp', '').strip() != '2'),
            ('LimitCORE', not re.search(r'^Max core file size +0 +0 ', limits, re.M)),
            ('PrivateUsers', users[2:3] != ['1']), ('PrivateNetwork', network),
            ('ProtectSystem', 'ro' not in root or 'ProtectSystem' in more),
            ('TemporaryFileSystem', seen or 'TemporaryFileSystem' in more),
            ('ProtectHome', home or 'ProtectHome' in more), (MUSIC, MUSIC in more)) if missing]
        return weak

    def stale_sound(self, entry):
        """What the player's sound needs and it does not see as it is now; None if that cannot be told.

        It keeps what was there when it started. A sound server that made its socket
        anew, or a folder of sound cards that was removed with the last card and made
        anew, is out of its reach until the player restarts.
        """
        pid = self.service().get('MainPID', '0')
        paths = [real(self.run_folder) / name for name in SOUND[entry['sound']][1]]
        paths += [self.card_folder] if entry['sound'] in ('direct', 'any') else []
        stale = []
        for path in paths:
            try:
                now = os.stat(path)
            except OSError:
                continue  # It is not there now, so a restart would not help.
            if pid == '0':
                return None
            seen = self.processes / pid / 'root'
            try:
                os.stat(seen)
                if not os.path.samestat(os.stat(seen / path.relative_to('/')), now):
                    stale.append(str(path))
            except (FileNotFoundError, NotADirectoryError):
                if not os.path.lexists(seen):
                    return None  # The player has just ended.
                stale.append(str(path))
            except OSError:
                return None
        return stale

    def stale_music(self, entry):
        """Whether the player still uses a music folder that is no longer the one there; None if that cannot be told.

        A drive that was removed and came back, or a folder that was made anew, is out of
        its reach until it restarts: it opens the folder once, and the service may keep the
        mount from its start.
        """
        pid = self.service().get('MainPID', '0')
        library = Path(entry['library'])
        try:
            try:  # Opened, because only that mounts a drive again that the computer mounts on demand.
                fd = os.open(library, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
                try:
                    now = os.fstat(fd)
                finally:
                    os.close(fd)
            except PermissionError:
                now = os.stat(library)
        except OSError:
            return False  # Not there now: see missing_music().
        if pid == '0':
            return None
        process = self.processes / pid
        try:
            os.stat(process / 'root')
            # Followed from here, a link leads to the folder of the machine. Then what comes below decides.
            if not os.path.samestat(os.stat(process / 'root' / library.relative_to('/')), now):
                return True
        except (FileNotFoundError, NotADirectoryError):
            return True if os.path.lexists(process / 'root') else None
        except OSError:
            return None
        known = [self.run_folder + '/' + RUNTIME, *state_folders(entry)]
        try:
            known = [os.stat(path) for path in known if os.path.exists(path)]
            folders = [found for found in (os.stat(process / 'fd' / name) for name in os.listdir(process / 'fd'))
                       if stat.S_ISDIR(found.st_mode)]
        except OSError:
            # With network control the player closes this list. The unit then mounts the music folder,
            # and that mount follows a folder that is renamed, so there is none at its place any more.
            try:
                places = {mount.point for mount in self.mounts(process / 'mountinfo')}
            except Refused:
                return None
            return bool(recorded_lan(entry)) and not places & {library, real(library)}
        others = [found for found in folders if not any(os.path.samestat(found, one) for one in known)]
        return bool(others) and not any(os.path.samestat(found, now) for found in others)

    def left_behind(self):
        """What only a program that took over the player would leave where it may write: a list of sentences.

        Neither the player nor this tool makes such files, or opens that folder to others.
        """
        found, folders = [], [Path(self.run_folder, RUNTIME), *map(Path, self.lan_folders())]
        for folder in folders:
            try:
                if folder in map(Path, self.lan_folders()) and stat.S_IMODE(os.lstat(folder).st_mode) & 0o077:
                    # As the player keeps it once there is a key. Without one, it would take that for a broken copy.
                    try:  # Its names can be read even while the player keeps it closed.
                        mode = 400 if 'identity' in os.listdir(folder) else 700
                    except PermissionError:
                        mode = 400
                    found.append(f'{shown(str(folder))}, which can hold the key for network control, is open to other '
                                 f'accounts of this computer. Close it: chmod {mode} {shlex.quote(str(folder))}')
                for place, _, names in os.walk(folder):
                    for name in names:
                        info = os.lstat(os.path.join(place, name))
                        if stat.S_ISREG(info.st_mode) and info.st_mode & (stat.S_ISUID | stat.S_ISGID):
                            found.append(f'{shown(os.path.join(place, name))} is a program that runs with your rights '
                                         'for whoever starts it. The player never makes one, so something may have '
                                         'taken it over. Do not run it. Stop the player and ask for help.')
            except OSError:
                pass  # Closed by the player, or gone.
        return found

    def dead_music(self, entry):
        """(what to say if the music's drive is still shown but cannot be read, whether it gave no answer at all)."""
        code, _, _ = self.run([sys.executable, '-I', '-S', '-c', READ_MUSIC, entry['library'],
                               str(self.block_devices), str(self.mountinfo)], self.music_seconds, leave=True)
        if code is None:
            return (f'The drive with the music gave no answer within {self.music_seconds:g} seconds. Check the drive, '
                    'or the network if the music is on another computer. Then try again.'), True
        if code not in (3, 4):
            return '', False
        cause = ('was pulled out or switched off, although the computer still shows its folders' if code == 3 else
                 'cannot be read. It may have been pulled out, or it may be broken')
        return (f'The drive with the music {cause}. Stop the player: systemctl --user stop {UNIT}. Then unmount the '
                f'drive, connect and mount it again, and start the player: systemctl --user start {UNIT}'), False

    def refuse_silent_music(self, entry):
        """Before anything else looks at the music: that would wait for a drive that hangs, without end."""
        dead, silent = self.dead_music(entry)
        if silent:
            raise Refused(dead)

    def missing_music(self, entry):
        """What to say if the music, or its drive, is not there now."""
        if entry['mount'] and not self.is_drive(entry['mount']):
            return ('The drive with the music is not there now. Connect it. If the player does not play from it then, '
                    f'restart the player: systemctl --user restart {UNIT}')
        if not os.path.isdir(entry['library']):
            return 'The music folder is not there now. Put it back, or run install with another one.'
        return ''

    def process_start(self, pid):
        """When a process started, on the clock that files use, or None."""
        try:
            ticks = int(Path(f'/proc/{int(pid)}/stat').read_text().rsplit(')', 1)[1].split()[19])
        except (OSError, ValueError, IndexError):
            return None
        return time.time() - time.clock_gettime(time.CLOCK_BOOTTIME) + ticks / os.sysconf('SC_CLK_TCK')

    def for_lan(self):
        """Whether the installed service file starts the player with network control."""
        try:
            return '"--lan-listener" "systemd"' in self.unit.read_text()
        except (OSError, ValueError):
            return False

    def blocks_music(self):
        """Whether the installed service file is from before a setting was removed that blocked every music file."""
        try:
            return BLOCKS_MUSIC in self.unit.read_text().splitlines()
        except (OSError, ValueError):
            return False

    def missing_protection(self):
        """The protection lines that the installed service file does not have, from before they were added."""
        try:
            lines = self.unit.read_text().splitlines()
        except (OSError, ValueError):
            return []
        wanted = [*SANDBOX]
        if self.for_lan():
            wanted[wanted.index('ProtectHome=read-only')] = LAN_SANDBOX[0]
            wanted += [LAN_SANDBOX[1], *LAN_HOMES]
        missing = [line for line in wanted if line not in lines]
        if lines and not any(line.startswith('ExecStart=') and f'"{CHECK_NAME}"' in line for line in lines):
            missing.append('the check and the player as one command, without which the player gets no separate network')
        return missing

    def applied(self, entry):
        """Whether everything already matches, so a repeat need not stop the music."""
        return (self.as_written(entry) and self.load()['unit_digest'] != RESTART_DUE
                and not self.started_before_a_change() and not self.stale_sound(entry) and not self.stale_music(entry)
                and not self.running_weakness(entry)
                and self.service().get('NeedDaemonReload') == 'no'
                and (not recorded_lan(entry) or self.describe(SOCKET).get('ActiveState') == 'active')
                and self.systemctl('is-enabled', UNIT)[0] == 0 and not self.healthy(entry, fresh=False))

    def remove_service(self):
        units = self.guard(removing=True)
        self.step('systemctl stop')
        self.stop_socket()  # First, or a connection could start the player again.
        self.systemctl('stop', UNIT, timeout=120)
        self.confirm_stopped()
        # Links and files are removed here, not with systemctl disable, which fails
        # when the file has gone or systemd no longer looks in its folder.
        self.remove_links(units)
        self.step('remove unit')
        for unit in {real(path): path for path in self.places(units)}.values():
            # The folder may be new, or its files replaced, since the first check.
            self.hold(unit.parent)
            self.remove_unfinished(unit.with_name(f'.{unit.name}.tmp'))
            if self.ours(unit) and self.unlink(unit):
                sync_directory(unit.parent)
        self.manage('daemon-reload')
        self.confirm_stopped()
        self.systemctl('reset-failed', UNIT)
        self.remove_command()
        self.step('remove current')
        self.unlink(self.root / '.current.tmp')
        if self.current.is_symlink():
            self.unlink(self.current)

    def places(self, units):
        """Every place where a unit of ours can be, the sockets first."""
        services = dict.fromkeys(path.with_name(UNIT) for path in (self.unit, self.default_unit, *units))
        return [*(path.with_name(SOCKET) for path in services), *services]

    def stop_socket(self):
        """Stop the socket. What is not there needs no stop.

        This alone does not close the port: a running player has its own copy of it and still answers.
        """
        if self.describe(SOCKET).get('ActiveState', 'inactive') not in ('inactive', 'failed'):
            self.systemctl('stop', SOCKET, timeout=60)
            if self.describe(SOCKET).get('ActiveState') not in ('inactive', 'failed'):
                raise Failed(f'{SOCKET} did not stop, or systemd did not confirm it, so the port for network control '
                             'may still be open.')

    def remove_unfinished(self, path):
        """Remove a unit file whose writing was interrupted, if it can be ours."""
        try:
            start = path.read_bytes()[:len(UNIT_HEADER)]
        except FileNotFoundError:
            return
        if path.is_symlink() or not UNIT_HEADER.encode().startswith(start):
            self.say(f'Left {shown(str(path))}: this tool did not create it.')
        else:
            self.unlink(path)

    def remove_links(self, units):
        """Returns how many were removed."""
        count = 0
        for unit in self.places(units):
            self.hold(unit.parent)
            for link in self.links(unit):
                self.step('remove link')
                if link in self.links(unit) and self.unlink(link):  # Still there, and still ours.
                    sync_directory(link.parent)
                    count += 1
        return count

    def links(self, unit):
        """The links that make systemd start our unit, even dangling; refuse any that are not ours."""
        found = [folder / unit.name for pattern in ('*.wants', '*.requires') for folder in unit.parent.glob(pattern)
                 if os.path.lexists(folder / unit.name)]
        for link in found:
            if not link.is_symlink() or real(link) not in (real(unit), real(self.unit.with_name(unit.name))):
                raise Refused(f'{shown(str(link))} enables another {unit.name}, which this tool did not create.')
        return found

    # The command: a link in ~/.local/bin to the current program, for typing by hand.

    def our_command(self, path=None):
        """True for our link, False for anything else there, None for nothing.

        A link is ours if it leads to this install's current program.
        """
        try:
            target = Path(os.readlink(path or self.command))
        except (FileNotFoundError, NotADirectoryError):
            return None
        except OSError as error:
            if error.errno == errno.EINVAL:  # Not a link.
                return False
            raise
        return (target.is_absolute() and target.parts[-2:] == ('current', BINARY)
                and real(target.parent.parent) == real(self.root))

    def commands(self):
        """Where our link can be: the recorded place, and the usual one for this HOME."""
        try:
            recorded = self.load(any_unit=True)['command'] or self.newer_command
        except Refused:
            recorded = None
        return list(dict.fromkeys([*([Path(recorded)] if recorded else []), self.command]))

    def left_command(self):
        """Our links that can be seen."""
        found = []
        for path in self.commands():
            try:
                found += [path] if self.our_command(path) else []
            except OSError:
                pass
        return found

    def sync_command(self, path):
        try:
            sync_directory(path.parent)
        except OSError:
            pass  # Not every folder that can be changed can be opened. The change itself was made.

    def add_command(self, entry):
        """Add the link unless something is there. The player works without it, so this never fails a run."""
        try:
            ours = self.our_command()
            if ours is None:
                self.check_command_folder(entry)
            if ours is not False:
                self.record_command()
                if self.our_command() is None:
                    self.step('add command')
                    self.command.parent.mkdir(parents=True, exist_ok=True)
                    try:
                        os.symlink(self.current / BINARY, self.command)  # Never replaces anything.
                    except FileExistsError:
                        pass  # Someone was faster; command_help() says what is there.
                    except OSError as error:
                        error.filename = str(self.command)  # Otherwise it names the program.
                        raise
                    self.sync_command(self.command)
        except (Refused, Failed) as error:
            self.say(f'The command was not added. {error}')
        except OSError as error:
            self.say(f'The command was not added. {self.blocked(error)}')
        self.say(self.command_help())

    def check_command_folder(self, entry):
        place = self.command.parent
        if self.within(place, entry['library'], self.mounts()):
            raise Refused(f'{shown(str(place))} is in the music folder, where nothing is written.')
        for folder in (place.parent, place):
            if folder.is_symlink():
                try:
                    os.stat(folder)
                except FileNotFoundError:
                    raise Refused(f'The folder {shown(str(folder))} is a link that leads nowhere '
                                  f'({shown(os.readlink(folder))}). Create that folder or remove the link, then run '
                                  'install again.') from None

    def record_command(self):
        """Record where the link is before adding it, so that an uninstall with another HOME finds it."""
        recorded = self.load()['command']
        if recorded == str(self.command):
            return
        if recorded and not self.forget_command(Path(recorded)):  # Only one is recorded, so lose none.
            raise Failed(f'The earlier one at {shown(recorded)} has to go first.')
        self.save(command=str(self.command))

    def command_help(self):
        """How to control the player from this shell."""
        program = self.current / BINARY
        use = f'To control the player, use the full path: {shlex.quote(str(program))} player status'
        try:
            ours = self.our_command()
        except OSError as error:
            return f'{shown(str(self.command))} could not be checked: {error.strerror}. {use}'
        if ours is None:
            return f'There is no command {shown(str(self.command))}. {use}'
        if not ours:
            return (f'{shown(str(self.command))} already exists and was not created by this tool, so it was left '
                    f'alone. It may be another program. {use}')
        use = f'To control the player, use the full path: {shlex.quote(str(self.command))} player status'
        path = self.env.get('PATH', '')
        found = shutil.which(BINARY, path=path)
        if found and real(found) != real(program):
            return f'In this shell, {BINARY} runs another program, {shown(found)}. {use}'
        if not found and real(self.command.parent) not in [real(place) for place in path.split(os.pathsep)
                                                           if os.path.isabs(place)]:
            return (f'{shown(str(self.command.parent))} is not on your PATH, so {BINARY} alone is not found. '
                    f'Some systems add it at the next login. {use}')
        return f'To control the player, run: {BINARY} player status'

    def player_sleep(self, after_ms):
        """Ask the installed player to fade out after after_ms of programme time.

        Prints the timer generation on success. not_playing, sleep_refused and
        sleep_stale are the player's own answers and are printed unchanged.
        """
        return self._player('sleep', str(int(after_ms)))

    def player_cancel_sleep(self, timer):
        """Cancel the generation printed by player_sleep, if it is still current."""
        return self._player('cancelsleep', str(int(timer)))

    def _player(self, *words):
        binary = self.current / BINARY
        code, out, err = self.run([str(binary), 'player', *words], 30)
        if out:
            self.say(out.strip())
        if code != 0:
            self.say(err.strip() or f'player {words[0]} failed')
        return code == 0

    def remove_command(self):
        """Remove our link. Stops an uninstall only if the link is known to be there and cannot be removed."""
        for path in self.commands():
            self.forget_command(path)

    def forget_command(self, path):
        """Remove our link at path, leaving anything else. Returns False if it is, or may be, still there."""
        name, known = shlex.quote(str(path)), False
        try:
            ours = self.our_command(path)
            if ours:
                self.step('remove command')
                ours = known = self.our_command(path)  # Still there, and still ours?
                if known and self.unlink(path):
                    self.sync_command(path)
        except OSError as error:
            text = self.blocked(error)
            if not known:
                self.say(f'{text}\nSo it is not known whether this tool\'s command is there, and it was left alone. '
                         f'When that is solved, look with: ls -l -- {name}\nIf it leads to '
                         f'{shown(str(self.current / BINARY))}, delete it with: rm -- {name}')
            elif self.removing:
                raise Failed(f'The uninstall is not finished: the command {shown(str(path))} is still there. {text}'
                             '\nWhen that is solved, run uninstall again.') from error
            else:  # A leftover link must not block the next install.
                self.say(f'The command {shown(str(path))} is still there. {text}\nWhen that is solved, run '
                         'install again to use it, or uninstall to remove it.')
            return False
        if self.removing and ours is False:
            self.say(f'Left {shown(str(path))}: this tool did not create it.')
        return True

    def confirm_stopped(self):
        service = self.service()
        if service.get('ActiveState') not in ('inactive', 'failed') or service.get('MainPID') != '0':
            raise Failed('The player service did not stop, or systemd did not confirm it.'
                         + (' Removal is not finished.' if self.removing else ''))
        group = service.get('ControlGroup')
        if group:
            try:
                busy = 'populated 1' in (self.cgroups / group.lstrip('/') / 'cgroup.events').read_text().splitlines()
            except FileNotFoundError:
                busy = False
            if busy:
                raise Failed('The player stopped, but a program it started is still stuck. Try again later, '
                             'or restart the machine.')

    def restore(self, state):
        """Go back to the last healthy version; returns (whether that worked, a sentence)."""
        active = state['active']
        if active is None:
            self.remove_service()
            self.save(active=None, previous=state['previous'], pending=None, unit_digest=None)
            return True, 'There was no earlier version, so the service was removed.'
        if not self.intact(stored_name(active)):
            raise Failed(self.damaged(state))
        self.apply(active)
        reason = self.healthy(active)
        self.save(active=active, previous=state['previous'], pending=None,
                  unit_digest=RESTART_DUE if reason else self.units_digest())
        if reason:
            return False, f'Version {label(active)} was put back, but {reason}.'
        return True, f'Version {label(active)} was put back and is healthy.'

    def damaged(self, state):
        """What to say when the active version cannot be used."""
        text = (f'The stored version {label(state["active"])} is missing or damaged, so this tool will not '
                'start it. ')
        if self.usable(state['previous']):
            text += f'Run rollback to use version {label(state["previous"])} instead, or r'
        else:
            text += 'R'
        return text + ('un install with this tool or a newer one to replace it, or run uninstall to '
                       'remove the player.')

    def usable(self, entry):
        return bool(entry) and self.intact(stored_name(entry))

    def settle(self, lan=True):
        """Repair an interrupted run before checking anything a new version needs, and close a port that must not be."""
        state, worked = self.load(), True
        if state['pending']:
            problems = self.machine_problems() or self.manager_problems()
            if problems:
                raise Refused(*problems)
            # Not before lan off, which must close the port in any case: apply() looks again, after that.
            if lan and state['active'] and state['pending'] != UNINSTALL:
                self.refuse_silent_music(state['active'])
            with self.locked():
                self.guard()
                worked = self.recover()
        if lan:
            self.finish_lan_off()
        return worked

    def recover(self):
        """With the lock held, settle what an interrupted run left. Returns whether that worked."""
        state, worked = self.load(), True
        if state['pending'] == UNINSTALL:
            self.say('Finishing an uninstall that was interrupted.')
            kept = self.lan_folders()
            self.remove_files(delete=kept if state['delete_pairings'] else ())
            self.say_kept(kept)
            return True
        if state['pending'] and state == self.given_up:
            worked = False  # It just failed; do not make the owner wait for the same failure.
        elif state['pending']:
            self.say('An earlier run was interrupted. Putting things back first.')
            try:
                worked, outcome = self.restore(state)
                self.say(outcome)
            except Failed as error:
                # Still marked pending. A damaged version must not block its replacement.
                worked, self.given_up = False, state
                self.say(f'That did not work: {error}')
        self.tidy()
        return worked

    def activate(self, target, confirm=lambda: ''):
        """Switch to target, or put the active version back. The state write is the commit point.

        confirm() gives a further reason to go back, or ''.
        """
        if not self.intact(stored_name(target)):
            raise Failed(f'The stored version {label(target)} is missing or damaged.')
        before = self.load()
        old = before['active']
        try:
            self.save(pending=target)
            self.apply(target, strict=True)
            reason = self.healthy(target) or confirm()
            if reason:
                raise Failed(f'Version {label(target)} did not start properly: {reason}.')
            self.save(active=target, pending=None, unit_digest=self.units_digest(),
                      lan_off=None if recorded_lan(target) else self.load()['lan_off'],
                      previous=before['previous'] if old is None or but_for_lan(old, target) else old)
        except BaseException as error:
            with shielded():
                self.say('The change did not finish. Putting things back.')
                try:
                    if old == target and isinstance(error, Failed):
                        self.save(pending=before['pending'])  # A restart stays due.
                        outcome = 'It was already the active version, so there was nothing to put back.'
                    else:
                        outcome = self.restore(before)[1]
                except (Failed, Refused, OSError) as second:
                    outcome = (f'Putting the earlier version back also failed: {second} '
                               'Check status before you try again.')
            if isinstance(error, (Failed, Refused, OSError)):
                raise Failed(f'{error} {outcome}\nFor details: journalctl --user -u {UNIT}') from error
            self.say(outcome)
            raise
        self.step('committed')

    # Commands for the owner

    def deploy(self, settings, expected=None):
        self.commit = self.head()
        self.preflight(settings, source=True)
        entry = {**settings, 'commit': self.commit, 'version': self.version, 'place': self.music_place(settings)}
        if not lan_fits(entry):
            raise Refused('Network control is on, and it is not possible with a sound server: that could be used to '
                          'reach its key. Use a plughw: device, or run lan off first.')
        self.refuse_drop_ins('The new version was not installed.')
        self.rehearse(entry)
        version = f'Version {label(entry)}'
        with self.locked():
            self.guard()
            self.unchanged(expected)
            self.recover()
            self.refuse_other_bytes(entry)  # With the lock held, so that no other run stores one after this.
            state = self.load()
            if (state['active'] == entry and not state['pending'] and self.intact(stored_name(entry))
                    and self.applied(entry)):
                changed, doubt = self.drop_ins()
                self.say(f'{version} is already installed and running.' + ('' if doubt else ' Nothing to do.'))
            else:
                if state['active']:
                    self.say('The player will be restarted, so the music stops for a moment.')
                self.renew(entry)
                changed, _ = self.drop_ins()
                self.say(f'{version} is installed and healthy. ffmpeg and aplay can run inside the service. '
                         f'Sound from the service was not tested: play a track to check it. {self.sound_help(entry)}')
            if changed:
                self.say(changed)
            self.add_command(entry)
        self.explain_linger()
        if self.from_release:
            self.say(f'Keep this folder: {shown(self.checkout)}. You need the program "install" in it to see the '
                     f'status, to go back and to uninstall. The guide: {self.guide()}')

    def renew(self, entry):
        """Build entry if needed and switch to it. A build that then does not work is not kept."""
        new = not self.intact(stored_name(entry))
        if not new:
            self.say(f'Version {label(entry)} is already {"stored" if self.from_release else "built"} and its digest '
                     'matches.')
        elif not self.from_release:
            self.warn_if_small()
        self.save()
        try:
            if new:
                self.store_release() if self.from_release else self.build()
            if recorded_lan(entry) and not self.knows_lan(stored_name(entry)):
                raise Failed('This version has no network control, which is on now. Run lan off first. '
                             'The installed version was not changed.')
            if recorded_lan(entry) and new:  # Its own limits for ffmpeg could not be tried before it was built.
                try:
                    self.rehearse(entry)
                except Refused as error:
                    raise Failed(f'{error} To install it without network control, run lan off first.') from error
            if recorded_key(entry) and not self.knows_lan(stored_name(entry)):
                entry = {**entry, 'key': None}  # It would not start with that option.
            self.activate(entry, confirm=lambda: self.exposed(entry))
        except Failed:
            state = self.load()
            kept = {stored_name(state[key]) for key in ('active', 'previous') if state[key]}
            if new and not state['pending']:  # Otherwise the service may still use it.
                for folder in self.stored():
                    if folder.name == stored_name(entry) and folder.name not in kept:
                        self.discard(folder)
            raise
        finally:
            with shielded():
                self.tidy()

    def card_is_new(self):
        """Whether this shell may use the sound card through a group that the player's service does not have.

        The user's systemd gives its own groups to the player. It keeps those from its start, and goes on while any
        login of the user is open. False also if that cannot be told.
        """
        code, out, _ = self.run(['systemctl', 'show', '--property=MainPID', '--value', f'user@{self.uid}.service'], 10)
        try:
            status = (self.processes / str(int(out)) / 'status').read_text() if code == 0 else ''
            theirs = {int(number) for line in status.splitlines() if line.startswith(('Gid:', 'Groups:'))
                      for number in line.split()[1:]}
        except (OSError, ValueError):
            return False
        if not theirs:
            return False
        for card in self.card_folder.glob('pcm*p'):
            try:
                info = os.stat(card)
                by_group = info.st_mode & 0o060 == 0o060 and info.st_gid in {os.getegid(), *os.getgroups()} - theirs
                otherwise = info.st_mode & 0o006 == 0o006 or info.st_uid == self.uid or self.allowed_by_name(card)
                if by_group and not otherwise:
                    return True
            except OSError:
                pass
        return False

    def allowed_by_name(self, path):
        """Whether the system lets this user open a device as a person, as for whoever sits at the computer."""
        try:
            entries = os.getxattr(path, 'system.posix_acl_access')[4:]
        except OSError:
            return False
        return any(tag == 2 and rights & 6 == 6 and who == self.uid  # 2: a user by number. 6: read and write.
                   for tag, rights, who in struct.iter_unpack('<HHI', entries))

    def sound_users(self):
        """Which programs hold a sound output now, as far as the system says, and what to do about it."""
        names = set()
        for path in self.cards.glob('card*/pcm*p/sub*/status'):
            try:
                owner = re.search(r'^owner_pid\s*:\s*([1-9]\d*)$', path.read_text(), re.M)
            except OSError:
                continue
            if owner:
                try:
                    names.add(shown(Path(f'/proc/{owner[1]}/comm').read_text().strip()))
                except OSError:
                    names.add(f'process {owner[1]}')
        text = f'A sound output is in use by {", ".join(sorted(names))}. ' if names else ''
        return text + ('Usually only one program at a time can use a sound card directly. Close the other one, or '
                       'use PipeWire or PulseAudio, which share it, if you accept the risk that install explains.')

    def sound_help(self, entry):
        return ('If there is no sound, run status: output_unavailable or output_failed means that aplay could not use '
                f'{shown(entry["device"])} from the service. If the same device works with aplay in a terminal, the '
                "service's protection probably blocks what the device needs. The protection is never loosened for "
                'this. Run install again with a plughw: device from the list that aplay -L prints.')

    def unchanged(self, expected):
        now = self.load()
        if expected and any(now[key] != expected[key] for key in ('active', 'previous')):
            raise Refused('Another run changed the install while this one was checking. Try again.')

    def install(self, library, device, ffmpeg=None, aplay=None, allow_sound_server=False):
        self.linux_only()
        self.settle()

        def tool(name, given):
            found = given or shutil.which(name, path=self.env.get('PATH', ''))
            return os.path.abspath(found) if found else ''
        library = os.path.abspath(library) if library else ''
        self.allow_sound_server = allow_sound_server
        active = self.load()['active'] or {}
        if library:
            self.refuse_silent_music({'library': library})
        self.deploy({'library': library, 'device': device, 'mount': self.drive(library) if library else '',
                     'sound': active['sound'] if active.get('device') == device else '', 'lan': recorded_lan(active),
                     'key': recorded_key(active),
                     'ffmpeg': tool('ffmpeg', ffmpeg), 'aplay': tool('aplay', aplay)})

    def installed(self):
        state = self.load()
        if state['pending'] == UNINSTALL:
            raise Refused('The player is not installed: an uninstall was interrupted. Run uninstall to finish it.')
        if not state['active']:
            raise Refused('The player is not installed. Use install first.')
        return state

    def upgrade(self):
        self.linux_only()
        if self.load()['pending'] != UNINSTALL:
            self.settle()
        state = self.installed()
        self.deploy({name: state['active'][name] for name in (*SETTINGS, 'mount', 'sound', 'lan', 'key')}, state)

    def rollback(self):
        """Needs no network or git: both versions are already installed."""
        self.linux_only()
        state = self.load()
        if state['pending'] not in (None, UNINSTALL) and state['active']:
            worked = self.settle()
            # Only an interrupted rollback continues. Undoing any other change is
            # already what was asked for; going back once more would be too far.
            if not but_for_lan(state['pending'], state['previous']):
                if worked:
                    self.say('The interrupted change was undone. Run rollback again only to go back one version more.')
                    return
                if self.usable(state['active']) or not self.usable(state['previous']):
                    raise Failed(f'The interrupted change could not be undone. {self.advice(self.load())}'.strip())
                self.say('Going back one version more, because the active one is damaged.')
        else:
            self.finish_lan_off()
        state = self.installed()
        target = state['previous']
        if not target:
            raise Refused('There is no earlier version to go back to.')
        if not self.intact(stored_name(target)):
            raise Refused(f'The earlier version {label(target)} is missing or damaged. '
                          'To use it, install that version again. A tool older than this one cannot manage '
                          'this install, so run uninstall with this one first.')
        self.refuse_silent_music(target)
        # Going back never opens a port that is closed now.
        lan = recorded_lan(state['active'])
        lost = lan and not (self.knows_lan(stored_name(target)) and target['sound'] == 'direct')
        target = {**target, 'lan': None if lost else lan, 'place': target['place'] or self.music_place(target)}
        self.preflight(target)
        self.refuse_drop_ins('The version was not changed.')
        if lost:
            self.close_unasked(state, 'that version, or its sound device, does not allow it')
            state = self.installed()
        target['key'] = recorded_key(state['active']) if self.knows_lan(stored_name(target)) else None
        with self.locked():
            self.guard()
            self.unchanged(state)
            self.recover()
            self.activate(target, confirm=lambda: self.exposed(target))
            self.say(f'Went back to version {label(target)}. '
                     + ('Run rollback again to undo this.' if self.usable(state['active']) else
                        'The version it replaced is damaged, so rollback cannot undo this.')
                     + ' Keep using this tool or a newer one: older ones cannot manage this '
                     'install.')
            changed, _ = self.drop_ins()
            if changed:
                self.say(changed)
            self.add_command(target)

    # Network control

    def lan(self, action, address=None, port=None):
        self.linux_only()
        if self.load()['pending'] != UNINSTALL:
            self.settle(lan=action != 'off')
        state = self.installed()
        if action == 'off':
            self.lan_off(state)
        else:
            self.lan_on(state, address, port)

    def lan_on(self, state, address, port):
        if not LAN_OFFERED:
            raise Refused('This version does not offer network control.')
        active = state['active']
        if port is None:  # The one in use, or the last one, so that a new address changes nothing else.
            port = (recorded_lan(active) or state['lan_off'] or {'port': LAN_PORT})['port']
        normal = lan_address(address, port)
        try:
            usual = str(ipaddress.ip_address(address))
        except ValueError:
            usual = address
        if not normal and usual != address and lan_address(usual, port):
            raise Refused(f'Write the address in its usual form: {usual}')
        if not normal:
            raise Refused(f'{shown(str(address))} with port {port} cannot be used. Give one private address of this '
                          'machine, such as 192.168.1.20, and a port from 1024 to 65535. IPv6 addresses that begin '
                          'with fe80 change with the network device, so they cannot be used either.')
        for network, reason in UNREACHABLE.items():
            if ipaddress.ip_address(normal) in ipaddress.ip_network(network):
                raise Refused(f'{normal} cannot be used: {reason}. Give the address that other devices use, such as '
                              '192.168.1.20.')
        last = self.load()['lan_off']
        if last and not last['proven']:
            raise Refused('Network control was turned off, but its last port is not known to be closed. '
                          + self.port_doubt(last))
        if active['sound'] != 'direct':
            raise Refused('Network control needs a sound card that the player uses directly. '
                          f'{shown(active["device"])} plays, or may play, through a sound server. That can be made to '
                          'load program code outside the protection of the player, and so reach the key for network '
                          'control. '
                          + self.direct_devices(active) + ' Run install with such a device, then lan on again.')
        self.require_protection()
        if not self.knows_lan(stored_name(active)):
            raise Refused('The installed version has no network control. Run upgrade first.')
        current = recorded_lan(active)
        folder = current['state'] if current else next(iter(self.lan_folders()), None)
        self.refuse_silent_music(active)
        entry = {**active, 'key': None, 'place': self.music_place(active), 'lan': {'address': normal, 'port': port,
                                   'state': folder or str(self.base('XDG_STATE_HOME', '.local/state')
                                                          / 'cassist-player')}}
        problems = self.address_problems(recorded_lan(entry), current) + self.folder_problems(entry)
        if problems:
            raise Refused(*problems)
        self.preflight(entry)
        self.rehearse(entry)
        with self.locked():
            self.guard()
            self.unchanged(state)
            self.recover()
            if active == entry and os.path.isdir(recorded_lan(entry)['state']) and self.applied(entry):
                self.say('Network control is already on there. Nothing to do.')
                return
            self.make_state_folder(Path(recorded_lan(entry)['state']))
            self.activate(entry, confirm=lambda: self.lan_failure(entry))
        self.say(f'Network control is on at https://{self.host(normal)}:{port}. Keep this address the same, for '
                 'example with a reservation in your router. This tool does not change a firewall. To pair a device, '
                 'run: cassist-engine player pair')

    def begin_anew(self):
        """Put a list of paired devices aside that the installed version cannot read, and let the player make a new one.

        Nothing is deleted, and the key stays. Only for that one reason: a list that can be read, one of a newer
        version and one that is damaged need another answer.
        """
        self.linux_only()
        before = self.load()
        if before['pending'] != UNINSTALL:
            self.settle()
        state = self.installed()
        active = state['active']
        folder = next(iter(state_folders(active) or self.lan_folders()), None)
        is_old = folder and self.may_be_old(active, folder)
        if not is_old and before['pending'] and before['pending'] == before['active'] and self.newest_aside(folder):
            self.say(f'The old list was put aside already, as {shown(self.newest_aside(folder))}. Run status to see '
                     'whether network control runs. To pair a device, run: cassist-engine player pair')
            return
        not_old = ('The list of paired devices is not from an earlier version, or that is not known now. So nothing '
                   'was changed. Run status to see what is wrong. To remove one device: '
                   'cassist-engine player unpair ID')
        if not is_old:
            raise Refused(not_old)
        self.preflight(active)
        self.refuse_silent_music(active)
        self.refuse_mounts(folder)
        with self.locked():
            self.guard()
            self.unchanged(state)
            self.recover()
            self.say('The player is stopped for a moment, and with it the music.')
            # Known before anything moves, so that whatever happens then can be told and undone.
            there, day = os.listdir(folder), time.strftime('%Y%m%d', time.gmtime())
            aside = next(name for name in (f'pairings-old-{day}-{number}' for number in itertools.count(1))
                         if name not in there)
            is_done, reason = False, 'it was interrupted'
            self.save(pending=active)  # So that the next run starts the player again if this one is killed.
            try:
                self.step('begin-anew started')
                self.halt()
                if not self.has_old_version(folder):
                    raise Refused(not_old)
                self.move_list(folder, 'pairings', aside)
                self.step('list put aside')
                failure = self.start_again(active)
                if not failure and self.lan_verdict(active)[0]:
                    failure = self.lan_failure(active)
                if failure:
                    raise Failed(failure)
                self.save(pending=None)
                is_done = True
            except (Failed, Refused, OSError) as error:
                reason = self.blocked(error) if isinstance(error, OSError) else ' '.join(
                    getattr(error, 'problems', [str(error)]))
            finally:
                if not is_done:  # Also after Ctrl+C, wherever it came.
                    with shielded():
                        outcome = self.take_back(active, folder, aside)
                    self.say(outcome)
            if not is_done:
                raise Failed(f'No new list was begun: {reason.rstrip(".")}. Run status.')
        self.say(f'The old list was put aside as {shown(str(Path(folder) / aside))}. Nothing in it was changed. Do not '
                 'put it back: a device that you removed could come back.')
        if not self.lan_verdict(active)[0]:
            self.say('Network control is off. To turn it on: lan on --address ADDRESS')
            return
        self.say('Network control runs again, and no device is paired. To pair one, run: cassist-engine player pair')

    def halt(self):
        """Stop the player, and be sure of it, so that nobody uses the state folder."""
        self.stop_socket()  # First, or a connection could start the player again.
        self.systemctl('stop', UNIT, timeout=120)
        self.confirm_stopped()
        if self.hand_started():
            raise Failed('A player that this tool did not start is running. Stop it first.')

    def start_again(self, entry):
        """Returns why the player does not run as before, or ''."""
        self.apply(entry)
        reason = self.healthy(entry)
        self.save(unit_digest=RESTART_DUE if reason else self.units_digest())
        return reason

    def take_back(self, entry, folder, aside):
        """After a failure: the list has its old name again, and the player runs as before. Says how that went.

        What is where is told by the names in the folder, which can be read in a closed one too, and by nothing else.
        If network control did run for a moment, a device that was paired in it is lost.
        """
        def is_aside():
            try:
                return aside in os.listdir(folder)
            except OSError:
                return True  # Better one warning too many.
        try:
            self.save(pending=entry)
        except (Failed, Refused, OSError):
            self.say('Could not record the need to restart. If interrupted, run status.')
        why = ''
        try:
            if is_aside():
                self.halt()
                self.step('list goes back')
                self.move_list(folder, aside, 'pairings')
        except (Failed, Refused, OSError) as error:
            why = self.blocked(error) if isinstance(error, OSError) else str(error)
        try:  # In any case, as the music must go on.
            reason = self.start_again(entry)
            self.save(pending=None)
        except (Failed, Refused, OSError) as error:
            reason = self.blocked(error) if isinstance(error, OSError) else str(error)
        left = is_aside()
        text = (f'That did not work, and it could not be undone: {why} The old list is unchanged, but still at '
                f'{shown(str(Path(folder) / aside))}. Its name was "pairings".' if left else
                'That did not work, so it was undone. The old list is where it was.')
        return text + (f' The player did not start again properly: {reason}' if reason else
                       ' The player runs.' if left else ' The player runs as before.')

    def may_be_old(self, entry, folder):
        """Whether the installed player refuses the list for its age. Only the player itself knows what it can read."""
        if recorded_lan(entry):
            deadline = self.clock() + self.lan_seconds
            while True:  # It looks only some time after its start.
                _, _, report = self.probe(entry, self.status_seconds)
                lan = report.get('lan')
                lan = lan if isinstance(lan, dict) else {}
                if lan.get('state') in ('running', 'failed') or self.clock() >= deadline:
                    return lan.get('reason') == OLD_LIST
                self.sleep(self.poll_seconds)
        # Without network control it never looks. Then the word shows that it is a player that refuses such lists. What
        # is in the list can be read only once the player has stopped: until then its folder must stay closed.
        try:
            return 'pairings' in os.listdir(folder) and OLD_LIST.encode() in self.binary(entry).read_bytes()
        except OSError:
            return False

    def has_old_version(self, folder):
        """Whether the list says so itself: 3 was the last version before those that this word is about."""
        try:
            with self.opened(folder) as fd:
                file = os.open('pairings/controllers.json', os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK,
                               dir_fd=fd)
                with os.fdopen(file, 'rb') as stream:
                    version = json.loads(stream.read(1 << 20)).get('version')
        except (OSError, ValueError, AttributeError):
            return False
        return type(version) is int and 1 <= version <= 3

    def newest_aside(self, folder):
        """The last list that was put aside, or ''."""
        try:  # The names can be read in a closed folder too.
            names = [name for name in os.listdir(folder) if PUT_ASIDE.match(name)] if folder else []
        except OSError:
            return ''
        return str(Path(folder) / max(names, key=lambda name: (len(name), name))) if names else ''

    @contextmanager
    def opened(self, folder):
        """The closed state folder, open for its owner only as long as this lasts. Never through a link.

        Only while no player runs, and the lock says so once more: a hostile music file could otherwise reach the key.
        """
        fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
        try:
            info = os.fstat(fd)
            if info.st_uid != os.geteuid():
                raise Failed(f'{shown(str(folder))} is not a folder of yours.')
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise Failed(f'{shown(str(folder))} is in use. Stop the program that uses it.') from None
            os.fchmod(fd, 0o700)
            try:
                yield fd
            finally:
                os.fchmod(fd, stat.S_IMODE(info.st_mode))
        finally:
            os.close(fd)

    def move_list(self, folder, name, new):
        """Rename the list, in one step, so that it is always whole. Only a new list of the player gives way to it."""
        with self.opened(folder) as fd:
            if new == 'pairings' and new in os.listdir(fd):
                self.delete_named(fd, new, LAN_FILES['pairings'])
            if new in os.listdir(fd):
                raise Failed('The new list holds something that is not from the player.' if new == 'pairings' else
                             f'{shown(str(Path(folder) / new))} exists already.')
            os.rename(name, new, src_dir_fd=fd, dst_dir_fd=fd)
            os.fsync(fd)

    def require_protection(self):
        """The key depends on what the unit hides, so nothing about the installed service may be in doubt."""
        problems = []
        if self.missing_protection():
            problems.append('The installed service lacks some protection. Run install again first.')
        changed, doubt = self.drop_ins()
        if doubt:
            problems.append(changed)
        if not os.path.lexists(self.socket):  # Before the player is touched. activate() checks what systemd says.
            changed, doubt = self.socket_drop_ins(self.waiting_for_socket())
            if doubt:
                problems.append(changed)
        weak = self.running_weakness()
        if self.service().get('ActiveState') != 'active' or weak is None:
            problems.append('The player does not run, or its protection could not be examined. Run status first.')
        elif weak:
            problems.append(f'The player that runs now lacks protection ({", ".join(weak)}). Run install again first.')
        if problems:
            raise Refused(*problems, 'Network control was not turned on.')

    def close_port(self, state):
        """Turn network control off and prove it: ('' or why the port may be open, '' or why the player does not run,
        whether there was anything to turn off).

        The player must stop for that: it has its own copy of the open port. The wish is
        recorded first, so that the next command finishes it if this one is interrupted.
        """
        active, lan = state['active'], recorded_lan(state['active']) or state['lan_off']
        reason = ''
        with self.locked():
            self.guard()
            self.unchanged(state)
            due = (bool(recorded_lan(active)) or os.path.lexists(self.socket) or state['unit_digest'] == RESTART_DUE
                   or self.describe(SOCKET).get('ActiveState', 'inactive') not in ('inactive', 'failed'))
            if due:
                if lan:
                    self.save(lan_off={'address': lan['address'], 'port': lan['port'], 'proven': False})
                self.stop_socket()  # First, or a connection could start the player again.
                self.systemctl('stop', UNIT, timeout=120)
                try:
                    self.confirm_stopped()
                except Failed as error:
                    raise Failed(f'{error} The port for network control may still be open.') from error
                # From now on the player only guards the key, if there is one.
                entry = {**active, 'lan': None, 'key': next(filter(os.path.isdir, state_folders(active)), None)}
                self.save(active=entry, unit_digest=RESTART_DUE)
                try:
                    if self.intact(stored_name(active)):
                        self.apply(entry)
                        reason = self.healthy(entry)
                    else:
                        self.remove_socket()
                        self.manage('daemon-reload')
                        reason = self.damaged(self.load())
                except (Failed, Refused, OSError) as error:
                    reason = str(error)
                if not reason:
                    self.save(unit_digest=self.units_digest())
            doubt = self.port_doubt(lan) if lan else ''
            if lan:
                self.save(lan_off={'address': lan['address'], 'port': lan['port'], 'proven': not doubt})
        return doubt, reason, due

    def lan_off(self, state):
        doubt, reason, due = self.close_port(state)
        if reason:
            raise Failed(f'Network control is off{f". {doubt} Also," if doubt else " and its port is closed, but"} '
                         f'the player did not start again properly: {reason} Run status.')
        key = recorded_key(self.load()['active'])
        if doubt:
            if key:
                self.say_key()
            raise Failed(f'Network control is off. {doubt}')
        self.say(f'Network control is {"" if due else "already "}off'
                 + (f' and its port is closed: {self.proof}. The key and the paired devices were kept.'
                    if self.load()['lan_off'] else '.'))
        if key:
            self.say_key()

    def finish_lan_off(self):
        """Close a port that must not be open, before any command goes on: see lan_verdict()."""
        state = self.load()
        if state['pending'] or not state['active']:
            return
        port = state['lan_off']
        if port and not port['proven']:
            self.close_unasked(state, 'turning it off has started and is not finished')
        elif recorded_lan(state['active']):
            why = self.lan_verdict(state['active'])[1]
            if why:
                self.close_unasked(state, why)

    def close_unasked(self, state, why):
        """Close the port because it must not be open, and say so before and after."""
        problems = self.machine_problems() or self.manager_problems()
        if problems:
            raise Refused(*problems)
        self.say(f'Network control is turned off now, because {why}. The music stops for a moment. The key and the '
                 'paired devices are kept.')
        doubt, reason, _ = self.close_port(state)
        lan = self.load()['lan_off']
        self.say(f'Network control is off. {doubt or f"Its port is closed: {self.proof}."} '
                 f'Only this command turns it on again, once that is possible: lan on --address {lan["address"]} '
                 f'--port {lan["port"]}')
        if reason:
            self.say(f'The player did not start again properly: {reason}')

    def port_state(self, lan):
        """Really connects: 'open', 'closed', 'no address' if this machine does not have it now, or what went wrong."""
        with socket.socket(socket.AF_INET6 if ':' in lan['address'] else socket.AF_INET, socket.SOCK_STREAM) as test:
            test.settimeout(3)
            try:
                # From the same address, so that this never asks another device that has the address now.
                test.bind((lan['address'], 0))
                test.connect((lan['address'], lan['port']))
            except OSError as error:
                return {errno.ECONNREFUSED: 'closed', errno.EADDRNOTAVAIL: 'no address'}.get(
                    error.errno, error.strerror or str(error))
        return 'open'

    def port_doubt(self, lan):
        """'' if nothing answers at the port of network control any more, else what to say about it."""
        where, state = f'{self.host(lan["address"])} port {lan["port"]}', self.port_state(lan)
        if state == 'closed':
            self.proof = 'a connection was refused just now'
            return ''
        users = self.port_users(lan) if state in ('open', 'no address') else None
        if state == 'no address' and users == []:
            self.proof = 'this machine does not have that address now, and nothing waits for connections there'
            return ''
        if state == 'open' or users:
            who = ', '.join(name for name in users or () if name)
            return (f'Something still answers at {where}{who and ": " + who}. It is not the player of this install, '
                    'which was stopped. '
                    f'To find it: ss -ltnp "sport = :{lan["port"]}"')
        return (f'It could not be tested whether {where} is closed: '
                + ('this machine does not have that address now' if state == 'no address' else state) + '.')

    def port_users(self, lan):
        """The names of the programs that wait for connections there, '' for one of another user; None if unknown."""
        address = ipaddress.ip_address(lan['address'])
        every = ipaddress.ip_address('::')
        wanted = ({'tcp': {address, ipaddress.ip_address('0.0.0.0')},
                   'tcp6': {every, ipaddress.ip_address(f'::ffff:{address}')}} if address.version == 4 else
                  {'tcp6': {address, every}})
        # The kernel writes each group of four bytes as one number.
        names = {name: {b''.join(part[::-1] if sys.byteorder == 'little' else part for part in
                                 (item.packed[at:at + 4] for at in range(0, len(item.packed), 4))).hex().upper()
                        + f':{lan["port"]:04X}' for item in items} for name, items in wanted.items()}
        sockets = set()
        try:
            for name, places in names.items():
                for line in (self.processes / 'self/net' / name).read_text().splitlines()[1:]:
                    words = line.split()
                    if words[1] in places and words[3] == '0A':
                        sockets.add(f'socket:[{words[9]}]')
        except (OSError, IndexError):
            return None
        found = {}
        for link in self.processes.glob('[1-9]*/fd/*') if sockets else ():
            try:
                target = os.readlink(link)
                if target in sockets:
                    found[target] = shown((link.parents[1] / 'comm').read_text().strip())
            except OSError:
                pass
        return sorted(set(found.values())) + [''] * bool(sockets - set(found))

    def lan_report(self, lan, active_state, player):
        """What is wrong with network control, for status: the owner turned it on, so it should run."""
        port, unit = self.port_state(lan), self.describe(SOCKET)
        where = f'{self.host(lan["address"])} port {lan["port"]}'
        if port == 'no address':
            return [f'Network control cannot be reached: this machine does not have the address {lan["address"]} now. '
                     'If it was given a new one, either give it the old one again, for example with a reservation in '
                     'your router, or run: lan on --address NEW. The pairings stay valid. With a new address, enter it '
                     'on each device; in Home Assistant, choose Reconfigure, which needs a new code.']
        self.say(f'Port of network control, tried just now from this machine: {where} is '
                 + {'open': 'open', 'closed': 'closed'}.get(port, f'in an unknown state: {port}') + '.')
        again = f'systemctl --user reset-failed {SOCKET}; systemctl --user restart {UNIT}'
        if unit.get('ActiveState') == 'failed':
            result = unit.get('Result', '')
            cause = ('something else answers there. To find it: '
                     f'ss -ltnp "sport = :{lan["port"]}". Stop it' if port == 'open' else
                     'there were too many attempts in a short time. Wait a minute' if result.endswith('limit-hit') else
                     f'the cause is not known ({shown(result) or "no answer"}). See: journalctl --user -u {SOCKET}')
            return [f'systemd could not keep that port open for the player: {cause}. Then run, which stops the music '
                     f'for a moment: {again}']
        if active_state != 'active':
            self.say('It is closed while the player cannot start, and opens again together with the player.')
            return []
        report = player.get('lan')
        report = report if isinstance(report, dict) else {}
        unshut = self.key_is_open(lan) if report.get('state') == 'running' else []
        if unshut:
            return [f'The key of the running player is not closed to programs in the service ({", ".join(unshut)}). '
                    'Run lan off.']
        if report.get('state') == 'running' and port == 'open':
            self.say('Network control runs. This does not show whether other devices get through a firewall.')
            return []
        if report.get('state') == 'running':
            return ['The player says that network control runs, but it cannot be reached. Try again. If this stays, '
                    f'run, which stops the music for a moment: {again}']
        if report.get('reason') == OLD_LIST:
            return [BEGIN_ANEW]
        if report.get('state') in ('starting', 'failed', 'off') and self.explained.strip():
            return [shown(line) for line in self.explained.strip().splitlines()]
        return ['The player did not say that network control runs '
                f'({shown(str(report.get("reason") or report.get("state") or "no answer"))}).']

    def say_key(self, player=None):
        """Without network control, a player that guards a key speaks of it only if something is wrong."""
        if player is None:
            _, _, player = self.probe(self.load()['active'], self.status_seconds)
        report = player.get('lan')
        if report is not None:
            reason = report.get('reason') if isinstance(report, dict) else None
            self.say('Treat the key as exposed: the player could not show that ffmpeg and aplay are kept away from it '
                     f'({shown(str(reason or "no reason given"))}).')

    @staticmethod
    def host(address):
        return f'[{address}]' if ':' in address else address

    def address_problems(self, lan, current):
        """This machine must have the address, and the port must be free. Nothing listens here, not even briefly."""
        address, port = lan['address'], lan['port']
        family = socket.AF_INET6 if ':' in address else socket.AF_INET
        with socket.socket(family, socket.SOCK_DGRAM) as test:
            try:
                test.connect((address, 9))  # Sends nothing. Only an address for all devices is not allowed here.
            except PermissionError:
                return [f'{address} is the address for all devices of a network, not that of this machine.']
            except OSError:
                pass
        for number in (0, port):
            if number and current and (current['address'], current['port']) == (address, port):
                continue  # Our own socket has it now.
            with socket.socket(family, socket.SOCK_STREAM) as test:
                # As systemd does: what is left of a finished connection does not take the port.
                test.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                try:
                    test.bind((address, number))
                except OSError as error:
                    if error.errno == errno.EADDRNOTAVAIL:
                        return [f'This machine does not have the address {address}. "ip address" lists its addresses.']
                    if error.errno == errno.EADDRINUSE:
                        return [f'Another program uses port {port} at {address}. Stop it, or use another --port.']
                    return [f'{address} port {port} cannot be used: {error.strerror}.']
        return []

    def folder_problems(self, entry):
        """The folder for the key and the pairings must be private, ours, and apart from everything else."""
        folder = Path(recorded_lan(entry)['state'])
        problems = self.overlap_problems(str(folder), 'The folder for the key of network control')
        try:
            mounts = self.mounts()
            if self.within(folder, entry['library'], mounts) or self.within(entry['library'], folder, mounts):
                problems.append(f'{shown(str(folder))}, for the key of network control, overlaps the music folder.')
        except Refused as error:
            problems += error.problems
        if any(hidden in (real(folder), *real(folder).parents) for hidden in self.hidden_folders):
            problems.append(f'{shown(str(folder))} is in a folder that is emptied, so it cannot hold a key.')
        try:
            info = os.lstat(folder)
            # Mode 0400 is how the running player closes it, and how a crash leaves it.
            if (not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid()
                    or stat.S_IMODE(info.st_mode) not in (0o700, 0o400)):
                problems.append(f'{shown(str(folder))} exists, but is not a private folder of yours.')
            elif not all(map(is_lan_folder, os.listdir(folder))):
                problems.append(f'{shown(str(folder))} holds files that are not from the player. Move them away.')
        except FileNotFoundError:
            pass
        except OSError as error:
            problems.append(self.blocked(error))
        return problems

    def make_state_folder(self, folder):
        self.step('make state folder')
        folder.parent.mkdir(parents=True, exist_ok=True)
        try:
            os.mkdir(folder, 0o700)
        except FileExistsError:
            return  # Judged before. The player judges it again, and makes what is in it.
        sync_directory(folder.parent)

    def lan_failure(self, entry, needed=True):
        """Wait until the player says that network control runs. Returns why it does not, or ''.

        If it is not needed, only what would expose the key counts: the music goes on without network control.
        """
        deadline = self.clock() + self.lan_seconds
        while True:
            opened = self.describe(SOCKET)
            _, _, report = self.probe(entry, self.status_seconds)
            shown_lan = report.get('lan')
            shown_lan = shown_lan if isinstance(shown_lan, dict) else {}
            if shown_lan.get('state') == 'running':
                # The check at the start has passed, or the player would not run. Look from outside too.
                weak = self.running_weakness(entry)
                if weak != []:
                    return ('the protection of the running player could not be confirmed '
                            f'({", ".join(weak or ["no answer"])})')
                unshut = self.key_is_open(recorded_lan(entry))
                return ('' if unshut == [] else 'the key of the running player is not closed to programs in the '
                        f'service ({", ".join(unshut or ["no answer"])})')
            failed = opened.get('ActiveState') == 'failed'
            # On a busy computer, the player tries again by itself.
            final = shown_lan.get('state') == 'failed' and shown_lan.get('reason') != 'lan_helpers_slow'
            if failed or final or self.clock() >= deadline:
                reason = (f'{SOCKET} failed. For details: journalctl --user -u {SOCKET}' if failed else
                          'network control does not run '
                          f'({shown(str(shown_lan.get("reason") or "no answer yet"))})')
                if final and shown_lan.get('reason') == OLD_LIST:
                    if needed:
                        return f'network control does not run. {BEGIN_ANEW} After that, run this command again'
                    self.say(f'Network control does not run now. {BEGIN_ANEW}')
                    return ''
                if needed:
                    return reason
                self.say(f'The player runs, but without network control: {reason}. Run status.')
                return ''
            self.sleep(self.poll_seconds)

    def exposed(self, entry):
        """Why a version that is being switched to must not run with network control, or ''."""
        return self.lan_failure(entry, needed=False) if self.lan_verdict(entry)[0] else ''

    def delete_state_folder(self, folder):
        """Delete the key and the pairings. The player must have stopped, because it keeps the folder closed.

        Only the files that the player makes, by name, and nothing where something is mounted.
        """
        folder = Path(folder)
        self.refuse_mounts(folder)
        info = os.lstat(folder)
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid():
            raise Failed(f'{shown(str(folder))} is not a folder of yours, so nothing in it was deleted.')
        if self.hand_started():
            raise Failed('A player that this tool did not start is running. Stop it first. Nothing was deleted.')
        # Without following a link, should the folder be replaced now.
        fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
        try:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise Failed(f'{shown(str(folder))} is in use. Stop the program that uses it. '
                             'Nothing was deleted.') from None
            os.fchmod(fd, 0o700)
            names = sorted(filter(is_lan_folder, os.listdir(fd)))
            for name in names:
                if os.path.islink(f'/proc/self/fd/{fd}/{name}'):
                    raise Failed(f'{shown(str(folder / name))} is a link, which the player never makes. Remove it '
                                 'yourself if you do not need it. Nothing was deleted.')
            self.step('delete pairings')
            for name in names:
                self.delete_named(fd, name, LAN_FILES.get(name, LAN_FILES['pairings']))
            os.fsync(fd)
            left = os.listdir(fd)
        finally:
            os.close(fd)
        if not left:
            os.rmdir(folder)
            self.say('Deleted the key and the paired devices of network control.')
            return
        found, is_whole = self.lowest(folder)
        ours = {file for files in LAN_FILES.values() for file in files}
        # Also in an owner's own copy, under whatever name. What was not looked at may be one of them.
        if not is_whole or any(path.name in ours for path in found) or any(
                os.path.lexists(folder / name / file) for name in names for file in ours):
            self.say(f'Not all is deleted in {shown(str(folder))}: the key or the paired devices of network control '
                     'may still be there. What is left is not as the player makes it:')
        else:
            self.say('Deleted the key and the paired devices of network control.\n'
                     f'Left {shown(str(folder))}: it holds files that are not from the player:')
        for path in sorted(found)[:20]:
            self.say(f'    {shown(str(path))}')
        if len(found) > 20:
            many = 'many' if len(found) >= self.list_limit else len(found) - 20
            self.say(f'    and {many} more')

    def lowest(self, folder):
        """The files in it, and the folders that are empty or cannot be read. Follows no link. And whether that is all.

        Only for information, so it never fails, and gives up counting in a huge folder.
        """
        found, folders, is_whole = [], [folder], True
        while folders:
            place, nothing = folders.pop(), True
            try:
                with os.scandir(place) as entries:
                    for entry in entries:
                        (folders if entry.is_dir(follow_symlinks=False) else found).append(place / entry.name)
                        nothing = False
                        if len(found) + len(folders) >= self.list_limit:
                            return found + folders, False
            except OSError:
                is_whole = False
            if nothing:
                found.append(place)
        return found, is_whole

    def delete_named(self, above, folder, names):
        """Delete these files in this folder of an open one, and then the folder, if nothing else is in it."""
        fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=above)
        try:
            for name in names:
                try:
                    if stat.S_ISREG(os.stat(name, dir_fd=fd, follow_symlinks=False).st_mode):
                        os.unlink(name, dir_fd=fd)
                except FileNotFoundError:
                    pass
            os.fsync(fd)
            left = os.listdir(fd)
        finally:
            os.close(fd)
        if not left:
            os.rmdir(folder, dir_fd=above)

    def advice(self, state):
        if state['pending'] == UNINSTALL:
            return 'An uninstall was interrupted. Run uninstall to finish it.'
        if not state['pending']:
            return ''
        change = f'A change to version {label(state["pending"])} was interrupted. '
        if not state['active']:
            return change + 'Run install to try again, or uninstall to remove what is left.'
        if not self.intact(stored_name(state['active'])):
            return change + self.damaged(state)
        if but_for_lan(state['pending'], state['previous']):
            return change + 'Run rollback to finish going back, or upgrade to install the version of this tool.'
        return change + (f'Run rollback to put version {label(state["active"])} back, '
                         'or install or upgrade to try again.')

    def running(self):
        """Whether another run holds the lock."""
        try:
            fd = os.open(self.lock_file, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
        except FileNotFoundError:
            return False
        try:
            fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        finally:
            os.close(fd)
        return False

    def check(self):
        """Whether the release folder is complete and fits this computer. Installs nothing."""
        if not self.from_release:
            raise Refused(f'There is no {RELEASE_FILE} beside this tool, so this is not a release folder.')
        self.commit = self.head()
        problems = self.release_problems()
        if problems:
            raise Refused(*problems)
        self.say(f'Release {self.version} is complete and fits this computer: the player starts here. Commit '
                 f'{self.commit}. This finds a damaged download, not a forged one. Nothing was installed.')

    def status(self):
        """Read-only. True only when the installed player is healthy."""
        state = self.load()
        present = self.ours()
        if state['pending']:
            self.say('Another run is changing the install now.' if self.running() else self.advice(state))
        active = state['active']
        if not active:
            running = self.service().get('ActiveState', 'inactive') not in ('inactive', 'failed')
            left = present or self.ours(self.socket) or running or self.links(self.unit)
            command = [] if left else self.left_command()
            self.say('Not installed, but a service is still there. Run uninstall to remove it.' if left else
                     f'Not installed, but the command {shown(str(command[0]))} is still there. '
                     'Run uninstall to remove it.' if command else 'Not installed.')
            return False
        def full(entry):
            return f'{entry["version"]}, commit {entry["commit"]}' if entry['version'] else entry['commit']
        self.say(f'Active version: {full(active)}')
        self.say('Rollback version: ' + (full(state['previous']) if state['previous'] else 'none'))
        for name in SETTINGS:
            self.say(f'{name}: {shown(active[name])}')
        (lan, why), raw, last = self.lan_verdict(active), recorded_lan(active), state['lan_off']
        self.say('Network control: ' + (f'on, https://{self.host(lan["address"])}:{lan["port"]}' if lan else
                                        f'not allowed, because {why}' if raw else 'off'))
        if not raw and last and last['proven']:
            self.say(f'It was last on at {self.host(last["address"])} port {last["port"]}. Neither rollback nor '
                     'upgrade turns it on again.')
        if not raw and LAN_OFFERED and self.lan_folders():
            self.say('The key and the paired devices are kept. To turn it on: lan on --address ADDRESS')
        problems = self.manager_problems()
        if not problems and not self.intact(stored_name(active)):
            problems.append(self.damaged(state))
        if not problems:
            try:
                self.guard()
            except Refused as error:
                problems += error.problems
        if not problems:
            active_state = self.service().get('ActiveState', 'unknown')
            self.say(f'Service: {active_state}')
            deadline = self.clock() + self.status_seconds
            good, text, player = self.probe(active, self.status_seconds)
            while good is None and self.clock() < deadline:
                self.sleep(self.poll_seconds)
                good, text, player = self.probe(active, max(1, deadline - self.clock()))
            self.say(f'Player: {text}')
            gone, silent = self.dead_music(active)
            if lan:
                problems += self.lan_report(lan, active_state, player)
            elif recorded_key(active):
                self.say_key(player)
            changed, doubt = ('', '') if silent else self.drop_ins()
            if doubt == 'removed':
                problems.append(changed)
            elif changed:
                self.say(changed)
            due = state['unit_digest'] == RESTART_DUE and not state['pending']
            changed = False if due else None if state['pending'] else self.changed(state)
            if due:
                problems.append('The last start of the player was not confirmed, so it may still run with older '
                                'settings or protection. Run install again.')
            elif self.started_before_a_change():
                self.say('Service files were added or removed after the player started, so it may still run with other '
                         'settings or protection. Run install again to restart it if they were about this player.')
            if changed:
                problems.append('The service file or version link was changed since it was installed. '
                                'Run install again to repair it.')
            elif self.service().get('NeedDaemonReload') == 'yes':
                problems.append('The service files changed after systemd read them. Run install again to apply them.')
            if active['sound'] != 'direct':
                self.say('The player can reach a sound server. That is a risk: see "Sound" in '
                         f'{self.guide()}. '
                         'A plughw: device avoids it.')
            weak = []
            if silent:
                gone += ' Until then, status cannot check the protection of the running player.'
            else:
                if active_state == 'active' and not self.missing_protection():
                    weak = self.running_weakness()
                gone = self.missing_music(active) or gone
            problems += self.left_behind()
            if gone:
                problems.append(gone)
            elif weak == [MUSIC]:
                problems.append('The player sees another folder in the place of the music folder. Either that '
                                'folder or its drive was replaced after the player started, or another systemd file '
                                'showed something else there. Run install again to restart it.')
                weak = []
            elif active_state == 'active' and not weak and self.stale_music(active):
                problems.append('The music folder or its drive was removed or replaced after the player started, and '
                                'the player still uses the old one. Run install again, or restart the player: '
                                f'systemctl --user restart {UNIT}')
            if weak:
                problems.append(f'The player that runs now was started without all of its protection ({", ".join(weak)}'
                                '). Run install again to restart it.')
            stale = self.stale_sound(active) if active_state == 'active' else []
            if stale:
                self.say(f'The sound card or sound server came back after the player started ({", ".join(stale)}'
                         '), and the player cannot see it, so it may have no sound. To restart the player: '
                         f'systemctl --user restart {UNIT}')
            elif stale is None:
                self.say('It could not be told whether the player still reaches its sound output. If there is no '
                         f'sound, restart the player: systemctl --user restart {UNIT}')
            if self.blocks_music():
                problems.append('This service was installed with a setting that keeps the player from opening any '
                                f'music file ({BLOCKS_MUSIC}). Run upgrade, or install again, to renew it.')
            elif good and player['state'] != 'failed' and not gone:
                failure = self.music_failure(active, deadline)
                if failure:
                    problems.append(f'{failure[0].upper()}{failure[1:]}.')
            missing = self.missing_protection()
            if missing:
                self.say(f'This service was installed without some protection that this version of the tool adds '
                         f'({", ".join(missing)}). Run upgrade to add it.')
            if changed is None and not state['pending']:
                self.say('This install did not record its service file, and the file differs from what this version '
                         'of the tool writes. The tool may have changed, or the file. Run install again to renew it.')
            if active_state != 'active':
                problems.append(f'The player is not running: {self.start_failure() or "see its log"}.')
            elif good is None:
                problems.append('The player is too busy to answer, so its health is unknown. Try again.')
            elif not good:
                problems.append('The player is not healthy.')
            elif player['state'] == 'failed':
                problems.append('The player runs, but the last playback failed.')
                if player.get('error') in LIMIT_ERRORS:
                    problems.append(LIMIT_ERRORS[player['error']])
                elif player.get('error') in ('output_unavailable', 'output_failed'):
                    problems += ([f'{CARD_IS_NEW} Restart the computer.'] if active['sound'] == 'direct'
                                 and self.card_is_new() else [self.sound_users(), self.sound_help(active)])
            self.say(self.command_help())
            self.explain_linger()
        if raw and why or last and not last['proven']:
            port = self.port_state(raw or last)
            why = why or 'turning it off has started and is not finished'
            problems.append(f'Network control must be off, because {why}. Its port is '
                            f'{port if port in ("open", "closed") else f"in an unknown state ({port})"}. '
                            'Status changes nothing. Run lan off. The key and the paired devices are kept.')
        for problem in problems:
            self.say(problem)
        return not problems and not state['pending']

    def remove_files(self, delete=()):
        self.remove_service()
        for folder in delete:  # While the record still names them, so that a repeat finds them.
            if os.path.lexists(folder):
                self.delete_state_folder(folder)
        self.clear_build()
        for folder in self.stored():
            self.remove_version(folder)
        self.step('remove versions')
        self.remove_empty(self.versions)
        self.step('remove state')
        self.unlink(self.root / '.state.json.tmp')
        self.unlink(self.state_file)

    def uninstall(self, delete_pairings=False):
        problems = self.machine_problems()
        if problems:
            raise Refused(*problems)
        self.removing = True
        problems = self.manager_problems()
        try:
            record = self.load(any_unit=True)
            recorded = record['unit']
            delete_pairings = delete_pairings or record['delete_pairings']  # Asked for before an interruption.
        except NoRecord as error:
            recorded = self.prove(error, problems) or error.unit
        if recorded:
            self.unit = Path(recorded)  # Where the install put it, whatever this shell says now.
        if problems:
            self.disable_only(problems)
        units = self.guard(removing=True)
        links = [link for unit in self.places(units) for link in self.links(unit)]
        service = self.service()
        if (not self.root.exists() and not units and not links and not self.left_command()
                and service.get('LoadState') == 'not-found'
                and self.describe(SOCKET).get('LoadState', 'not-found') == 'not-found'
                and not (delete_pairings and self.lan_folders())):
            self.say('Nothing to remove.')
            return
        kept = self.lan_folders()
        if delete_pairings:
            self.refuse_mounts(*kept)  # Before anything stops.
        try:
            with self.locked():
                self.guard(removing=True)
                self.mark_uninstall(delete_pairings)
                self.remove_files(delete=kept if delete_pairings else ())
        except OSError as error:
            raise Failed(f'The uninstall is not finished. {self.blocked(error)}\nThen run uninstall again.') from error
        others = [path for path in service.get('DropInPaths', '').split() if not path.startswith('/usr/')]
        if others:
            self.say(f'Left {shown(" ".join(others))}: this tool did not create it.')
        for path in (self.root.iterdir() if self.root.is_dir() else ()):
            if path != self.versions:  # Already reported.
                self.say(f'Left {shown(str(path))}: this tool did not create it.')
        if not delete_pairings:  # Otherwise it is said already what was deleted and what was left.
            self.say_kept(kept)
        self.say('The player was removed. Your music folder was not touched.')

    def say_kept(self, folders):
        for folder in folders:
            if os.path.lexists(folder):
                self.say(f'Kept {shown(folder)}: it holds the key and the paired devices of network control. To delete '
                         'them, run uninstall --delete-pairings.')

    def prove(self, record, problems):
        """Without a record we can use, prove that this folder is ours, or refuse with steps.

        The proof is our own service file naming it, or a newer version's record saying
        that an uninstall has started. Returns the service file's path, if there is one.
        """
        what = record.what
        if record.unit:
            self.unit = Path(record.unit)
        self.newer_command = record.command
        self.refuse_mounts()  # Never suggest deleting a folder with a drive in it.
        steps = []
        try:
            units = self.unit_files() if problems else self.guard(removing=True)
            ordinary = not os.path.lexists(self.state_file) or stat.S_ISREG(os.lstat(self.state_file).st_mode)
            if (units or record.started) and ordinary:
                self.proven = True
                self.say(f'{what} ' + ('The service file shows that this folder is its own' if units else
                                       'An uninstall had already started') + ', so the uninstall continues.')
                return str(units[0].with_name(UNIT)) if units else None
            reasons = ['No service file proves that this folder belongs to this tool.' if not units else
                       f'{shown(str(self.state_file))} is not an ordinary file.']
            port = self.describe(SOCKET).get('LoadState', 'not-found') != 'not-found'
            steps += [f'systemctl --user stop {SOCKET}'] if port else []
            steps += [f'systemctl --user stop {UNIT}']
            steps += [f'rm -- {shlex.quote(str(path))}' for path in (*units, *self.links(self.unit))]
            steps += ['systemctl --user daemon-reload']
        except NoAnswer as error:
            problems = problems or list(error.problems)
        except Refused as error:  # Another service has our name, or one we cannot tell apart.
            reasons = [*error.problems, f'A player may still be running from this folder. Check first what {UNIT} is '
                       'with the first command below, and stop it only if it is yours. Delete nothing while it runs.']
            steps += [f'systemctl --user --no-pager status {UNIT}']
        if problems:  # What is running is unknown, so suggest nothing that deletes.
            raise Refused(what, *problems, 'So nothing was removed, and a player may still be running. '
                          'Log in normally as this user and run uninstall again.')
        root = shlex.quote(str(self.root))
        steps += [f'ls -lR -- {root}', *(f'rm -- {shlex.quote(str(path))}' for path in self.left_command()),
                  f'rm -r --one-file-system -- {root}']
        raise Refused(what, *reasons, 'So nothing was removed. If the listing shows only files you do not need, you '
                      'can finish by hand with these commands:\n    ' + '\n    '.join(steps))

    def lan_folders(self):
        """The folders with keys and pairings that exist: those in the record first, then the usual one."""
        usual = self.base('XDG_STATE_HOME', '.local/state') / 'cassist-player'
        try:
            state = self.load(any_unit=True)
        except NoRecord:
            state = EMPTY
        entries = [state[key] for key in ('active', 'previous', 'pending') if isinstance(state[key], dict)]
        folders = dict.fromkeys(folder for entry in entries for folder in state_folders(entry))
        try:  # Also after network control was turned off and forgotten.
            if usual.is_dir() and not usual.is_symlink() and all(map(is_lan_folder, os.listdir(usual))):
                folders[str(usual)] = None
        except OSError:
            pass
        return [folder for folder in folders if os.path.lexists(folder)]

    def disable_only(self, problems):
        """Without systemd nothing can be stopped or confirmed, so only prevent the next start."""
        units = self.unit_files()
        if not self.root.exists() and not units:
            raise Refused(*problems)
        with self.locked():
            self.mark_uninstall()
            removed = self.remove_links(units)
        start = ('Its start link was removed, so the player will not start by itself again.' if removed else
                 'No link that starts the player by itself was found.')
        left = ', '.join(shown(str(path)) for path in (*units, *self.left_command(), self.root))
        raise Failed(f'The uninstall is not finished. {" ".join(problems)} {start} '
                     f'A player that is running was not stopped. Still there: {left}. To finish, log in normally '
                     'as this user and run uninstall again.')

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
    install = commands.add_parser('install', help='install this version, or change the settings')
    install.add_argument('--library', required=True, help='music folder; only ever read')
    install.add_argument('--device', required=True, help='ALSA device name, for example plughw:CARD=Device')
    install.add_argument('--ffmpeg', help='location of ffmpeg if it is not on PATH')
    install.add_argument('--aplay', help='location of aplay if it is not on PATH')
    install.add_argument('--allow-sound-server', action='store_true',
                         help='accept a device that plays through PulseAudio or PipeWire, and its risk: see the docs')
    commands.add_parser('upgrade', help='move to this version, keeping the settings')
    commands.add_parser('rollback', help='go back to the version before')
    commands.add_parser('check', help='test the files of this release folder, without installing')
    commands.add_parser('status', help='show what is installed and whether it is healthy')
    remove = commands.add_parser('uninstall', help='remove everything this tool created')
    remove.add_argument('--delete-pairings', action='store_true',
                        help='also delete the key and the paired devices of network control')
    lan = commands.add_parser('lan', help='control the player from other devices, off by default')
    actions = lan.add_subparsers(dest='action', required=True)
    turn_on = actions.add_parser('on', help='open one port at one private address of this machine')
    turn_on.add_argument('--address', required=True, help='for example 192.168.1.20')
    turn_on.add_argument('--port', type=int, help=f'if not given: the one used last, or {LAN_PORT}')
    actions.add_parser('off', help='close the port, and keep the paired devices')
    commands.add_parser('begin-anew', help='after an update that cannot read the list of paired devices: put it aside')
    return result


def home_of_this_tool():
    """The release folder that this file lies in, or else the checkout."""
    here = Path(__file__).resolve()
    if os.path.lexists(here.with_name(RELEASE_FILE)):
        return here.parent
    if here.parts[-3:-1] != ('tools', 'private-install'):
        raise Refused(f'{RELEASE_FILE} is missing beside this tool, so this release folder is not complete. '
                      f'Download the release again from {REPOSITORY}/releases and unpack it into a new folder.')
    return here.parents[2]


def main(argv=None, installer=None):
    """Exit 0 for success, 1 for failure or unhealthy, 2 for a refusal, 130 if interrupted."""
    if sys.version_info[:2] < OLDEST_PYTHON:
        print(f'Not done:\n- This needs Python {".".join(map(str, OLDEST_PYTHON))} or newer, and this is '
              f'{platform.python_version()}. Debian 12, Ubuntu 24.04 and newer have it.', file=sys.stderr)
        return 2
    args = vars(parser().parse_args(argv))
    command = args.pop('command')
    handlers = {number: signal.signal(number, stop) for number in SIGNALS}
    try:
        installer = installer or Installer(home_of_this_tool())
        return 1 if getattr(installer, command.replace('-', '_'))(**args) is False else 0
    except Refused as error:
        print('Not done:', *(f'- {problem}' for problem in error.problems), sep='\n', file=sys.stderr)
        return 2
    except (Failed, OSError) as error:
        print(f'Failed: {installer.blocked(error) if isinstance(error, OSError) else error}', file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        print('Stopped. Run status first to see what is installed.'
              + (' If the rollback had finished, repeating it would undo it.' if command == 'rollback' else ''),
              file=sys.stderr)
        return 130
    finally:
        for number, handler in handlers.items():
            signal.signal(number, handler)


if __name__ == '__main__':
    raise SystemExit(main())
