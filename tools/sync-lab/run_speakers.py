# SPDX-License-Identifier: Apache-2.0
"""Play numbered clicks on two speaker programs and record both loopback cards.

Needs Linux with snd-aloop, ffmpeg, alsa-utils and iproute2. It needs no root: it
makes a private network, which ends with it. See README.md.
"""

import argparse
import ctypes
import hashlib
import json
import os
import platform
import signal
import subprocess
import sys
import tempfile
import time
from contextlib import suppress
from functools import partial
from math import ceil
from pathlib import Path

import clicks
import compare
import loopback
import words
from network import WAYS

# Everything about the programs under test and their options is here.
ADDRESSES = ('10.83.67.1', '10.83.67.2', '10.83.67.3')  # The player and both speakers.
STREAM = f'{ADDRESSES[0]}:5004'
FFMPEG, APLAY, ARECORD = '/usr/bin/ffmpeg', '/usr/bin/aplay', '/usr/bin/arecord'
AMIXER, IP, TC = '/usr/bin/amixer', '/usr/sbin/ip', '/usr/sbin/tc'
SUBDEVICES = (0, 1)
TRACK = 'clicks.wav'


def player_command(engine, library):
    return [engine, 'player', 'serve', '--library', library, '--ffmpeg', FFMPEG,
            '--speakers', STREAM]


def speaker_command(engine, subdevice):
    return [engine, 'speaker', '--from', STREAM, '--aplay', APLAY,
            '--device', f'plughw:CARD=Loopback,DEV=0,SUBDEV={subdevice}']


def record_command(subdevice, seconds, path):
    # An overrun must end the recording, not leave a hole in it. The buffer of 4 s
    # is far longer than one reading of the position takes. The length is a last guard
    # for the disk, if everything else that ends a recording should fail.
    return [ARECORD, '-q', '--fatal-errors', '-t', 'raw', '-f', 'S16_LE', '-r', '48000',
            '-c', '2', '--buffer-time=4000000', '--period-time=100000',
            '-d', str(seconds), '-D', f'hw:CARD=Loopback,DEV=1,SUBDEV={subdevice}', path]


def speed_command(subdevice, shift):
    return [AMIXER, '-q', '-c', 'Loopback', 'cset',
            f"iface=PCM,name='PCM Rate Shift 100000',device=1,subdevice={subdevice}", str(shift)]


READ_EVERY = 0.1
PATIENCE = 5  # Seconds that a program gets to end by itself.
SPARE = 300  # Seconds a recorder may run beyond the steps of the plan.
ACTIONS = {'load', 'restart', 'network'}
# What a plan foretells for each phase, beside its tolerance: a lowest and a highest value.
FORETOLD = {'signed_ms', 'median_ms', 'jumps', *(f'lost_{speaker}' for speaker in compare.SPEAKERS)}
SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
PR_SET_PDEATHSIG, PR_SET_CHILD_SUBREAPER = 1, 36
LIBC = ctypes.CDLL(None, use_errno=True)


def prctl(option, value):
    if LIBC.prctl(option, *map(ctypes.c_ulong, (value, 0, 0, 0))):
        raise OSError(ctypes.get_errno(), 'prctl')


def spawn(command, enter=None, **options):
    """Start a program that the kernel ends if this one dies, however it dies."""
    runner = os.getpid()

    def prepare():
        prctl(PR_SET_PDEATHSIG, signal.SIGKILL)
        if os.getppid() != runner:
            os._exit(1)
        if enter:
            enter()

    return subprocess.Popen([str(part) for part in command], stdin=subprocess.DEVNULL,
                            start_new_session=True, preexec_fn=prepare, **options)


def children():
    """All processes whose parent is this one."""
    found = set()
    for path in Path('/proc').glob('[0-9]*/stat'):
        with suppress(OSError):  # It may have ended meanwhile.
            # Bytes: a name can hold anything, also half a letter or a bracket.
            if int(path.read_bytes().rpartition(b')')[2].split()[1]) == os.getpid():
                found.add(int(path.parent.name))
    return found


def ignore_signals():
    for one in SIGNALS:
        signal.signal(one, signal.SIG_IGN)


def stop(signum, frame):
    """The first signal ends the run. Further ones must not disturb the clean-up."""
    ignore_signals()
    raise KeyboardInterrupt


def finish(work, clean_up):
    """Do the work, then always the whole clean-up, which is told if the work was done."""
    done = False
    try:
        try:
            work()
        finally:
            ignore_signals()
        done = True
    finally:
        clean = clean_up(done)
    if not clean:
        raise RuntimeError('the clean-up is not complete')


def number(value, low, high, whole=False):
    kinds = (int,) if whole else (int, float)
    return type(value) in kinds and low <= value <= high


def check_way(values, need):
    """One way of the network of one speaker. All values are optional."""
    known = {'delay_ms', 'jitter_ms', 'loss_percent', 'burst_percent', 'reorder_percent'}
    need(isinstance(values, dict) and set(values) <= known, 'unknown network value')
    need(number(values.get('delay_ms', 0), 0, 1000), 'bad delay_ms')
    need(number(values.get('jitter_ms', 0), 0, values.get('delay_ms', 0)), 'jitter_ms above delay_ms')
    need(number(values.get('loss_percent', 0), 0, 100), 'bad loss_percent')
    need(number(values.get('reorder_percent', 0), 0, 100), 'bad reorder_percent')
    # Some packets overtake those that wait. So the others must wait.
    need('reorder_percent' not in values or values.get('delay_ms', 0) > 0, 'reorder_percent needs delay_ms')
    if 'burst_percent' in values:
        burst = values['burst_percent']
        need(isinstance(burst, list) and len(burst) == 2 and all(number(one, 0.01, 100) for one in burst),
             'burst_percent needs the chances that a burst begins and that it ends')
        need('loss_percent' not in values, 'loss_percent and burst_percent exclude each other')


def netem_options(values):
    options = ['delay', f"{values.get('delay_ms', 0)}ms", f"{values.get('jitter_ms', 0)}ms"]
    if 'burst_percent' in values:
        options += ['loss', 'gemodel', *(f'{one}%' for one in values['burst_percent'])]
    elif 'loss_percent' in values:
        options += ['loss', f"{values['loss_percent']}%"]
    if 'reorder_percent' in values:
        options += ['reorder', f"{values['reorder_percent']}%"]
    return options


def check_plan(plan, rules=None):
    def need(condition, message):
        if not condition:
            raise ValueError(f'plan: {message}')

    keys = {'tolerance_ms', 'recovery_clicks', 'rate_shift', 'steps'}
    need(isinstance(plan, dict) and set(plan) - {'predictions'} == keys, 'needs exactly ' + ', '.join(sorted(keys)))
    need(number(plan['tolerance_ms'], 0, 1000), 'bad tolerance_ms')
    need(number(plan['recovery_clicks'], 1, 1000, True), 'bad recovery_clicks')
    shifts = plan['rate_shift']
    need(isinstance(shifts, list) and len(shifts) == len(SUBDEVICES)
         and all(number(shift, 99000, 101000, True) for shift in shifts)
         and loopback.NO_SHIFT in shifts,
         'rate_shift needs two values from 99000 to 101000, one of them 100000')
    need(isinstance(plan['steps'], list) and plan['steps'], 'needs steps')
    names = []
    for step in plan['steps']:
        need(isinstance(step, dict) and {'phase', 'seconds'} <= set(step)
             <= {'phase', 'seconds'} | ACTIONS, 'unknown or missing part of a step')
        need(isinstance(step['phase'], str) and step['phase'], 'bad phase')
        need(number(step['seconds'], 0.1, 86400), 'bad seconds')
        need(number(step.get('load', 1), 1, 256, True), 'bad load')
        need(number(step.get('restart', 0), 0, 1, True), 'bad restart')
        networks = step.get('network', {})
        need(isinstance(networks, dict) and set(networks) <= set(compare.SPEAKERS), 'unknown speaker')
        for ways in networks.values():
            need(isinstance(ways, dict) and set(ways) <= set(WAYS), 'a network has the ways to and from')
            for values in ways.values():
                check_way(values, need)
        # A card at another speed can lose its place by some frames when a program
        # opens it again. That looks like lost sound, so a good run may be refused.
        need('restart' not in step or set(shifts) == {loopback.NO_SHIFT},
             'restart needs both cards at normal speed')
        names.append(step['phase'])
    need(len(set(names)) == len(names), 'two phases have the same name')
    predictions = plan.get('predictions', {})
    need(isinstance(predictions, dict), 'bad predictions')
    # Never run without saying what is expected of this engine, or for another one.
    need(rules in (predictions or [None]), f'choose --rules from {sorted(predictions)}')
    for phases in predictions.values():
        need(isinstance(phases, dict) and list(phases) == names, 'predictions need every phase, in order')
        for phase in phases.values():
            spoken = {*compare.WORDS, *compare.MUST_SAY, 'settles'}
            # A set says all about the words and the settling, or nothing, as the first one.
            need(isinstance(phase, dict) and set(phase) - spoken == FORETOLD | {'tolerance_ms'}
                 and set(phase) & spoken in (set(), spoken), 'incomplete prediction')
            for may, must in zip(compare.WORDS, compare.MUST_SAY):
                need(all(isinstance(phase.get(key, []), list) for key in (may, must))
                     and set(phase.get(must, [])) <= set(phase.get(may, [])) <= words.NORMAL, 'bad words')
            settles = phase.get('settles')
            need(settles is None or isinstance(settles, dict) and set(settles) == {'after_s', 'signed_ms'}
                 and number(settles['after_s'], 0, 86400) and isinstance(settles['signed_ms'], list)
                 and len(settles['signed_ms']) == 2 and all(number(one, -1e6, 1e6) for one in settles['signed_ms'])
                 and settles['signed_ms'][0] <= settles['signed_ms'][1], 'bad settles')
            need(number(phase['tolerance_ms'], 0, 1000), 'bad tolerance_ms')
            need(all(isinstance(phase[key], list) and len(phase[key]) == 2
                     and all(number(one, -1e6, 1e6) for one in phase[key])
                     and phase[key][0] <= phase[key][1] for key in FORETOLD), 'bad prediction')


class Network:
    """The player and each speaker get a network of their own, joined by a switch."""

    def __init__(self):
        user, group = os.getuid(), os.getgid()
        os.unshare(os.CLONE_NEWUSER | os.CLONE_NEWNET)
        Path('/proc/self/setgroups').write_text('deny')
        Path('/proc/self/uid_map').write_text(f'0 {user} 1')
        Path('/proc/self/gid_map').write_text(f'0 {group} 1')
        self.switch = os.open('/proc/self/ns/net', os.O_RDONLY)
        # Without snooping it passes multicast to everyone, like a simple switch.
        self.run(IP, 'link', 'add', 'switch', 'type', 'bridge', 'mcast_snooping', '0')
        self.run(IP, 'link', 'set', 'switch', 'up')
        self.enter_player, *self.enter_speaker = (
            self.connect(name, address) for name, address in zip(('player', *compare.SPEAKERS), ADDRESSES))
        # Always there, also while it does nothing. Taking it away would lose what
        # waits in it. And a kernel without it is noticed now, not after an hour.
        for index, way in self.ways():
            self.shape('add', index, way, {})

    def connect(self, name, address):
        """Make a network with one cable to the switch. Return what enters it."""
        os.unshare(os.CLONE_NEWNET)
        own = os.open('/proc/self/ns/net', os.O_RDONLY)
        os.setns(self.switch, os.CLONE_NEWNET)
        enter = partial(os.setns, own, os.CLONE_NEWNET)
        self.run(IP, 'link', 'add', name, 'type', 'veth', 'peer', 'name', 'cable',
                 'netns', f'/proc/{os.getpid()}/fd/{own}')
        self.run(IP, 'link', 'set', name, 'master', 'switch', 'up')
        self.run(IP, 'link', 'set', 'lo', 'up', enter=enter)
        self.run(IP, 'address', 'add', f'{address}/29', 'dev', 'cable', enter=enter)
        self.run(IP, 'link', 'set', 'cable', 'up', enter=enter)
        return enter

    @staticmethod
    def run(*command, enter=None):
        return subprocess.run(command, check=True, preexec_fn=enter, stdout=subprocess.PIPE).stdout

    @staticmethod
    def ways():
        return [(index, way) for index in range(len(SUBDEVICES)) for way in WAYS]

    def place(self, index, way):
        """Netem acts on what a device sends: the switch, or the speaker itself."""
        return (compare.SPEAKERS[index], None) if way == 'to' else ('cable', self.enter_speaker[index])

    def shape(self, verb, index, way, values):
        device, enter = self.place(index, way)
        self.run(TC, 'qdisc', verb, 'dev', device, 'root', 'netem', *netem_options(values), enter=enter)

    def set(self, networks):
        """Set all ways. What a plan does not name is perfect."""
        for index, way in self.ways():
            self.shape('change', index, way, networks.get(compare.SPEAKERS[index], {}).get(way, {}))

    def mend(self):
        self.set({})

    def counts(self):
        """What the kernel counted since the start, for each way."""
        result = {}
        for index, way in self.ways():
            device, enter = self.place(index, way)
            text = self.run(TC, '-s', '-j', 'qdisc', 'show', 'dev', device, 'root', enter=enter)
            result[f'{way} {compare.SPEAKERS[index]}'] = {
                key: value for key, value in json.loads(text)[0].items()
                if key in ('packets', 'drops', 'requeues', 'options')}
        return result


class Lab:
    def __init__(self, engine, folder, plan, network, rules=None):
        self.engine, self.folder, self.plan, self.network = engine, folder, plan, network
        self.rules = rules
        self.watched, self.load, self.undo = {}, [], []
        self.environment = {'PATH': '/usr/bin:/bin', 'LC_ALL': 'C.UTF-8'}
        self.readings = (folder / 'readings.jsonl').open('x', encoding='utf-8')
        self.counts = (folder / 'network.jsonl').open('x', encoding='utf-8')
        self.words = (folder / 'words.jsonl').open('x', encoding='utf-8')
        self.listener = words.Listener([folder / f'speaker-{index}.log' for index in range(len(SUBDEVICES))])

    def start(self, name, command, enter=None):
        """Start a program that must run until this lab ends it."""
        with (self.folder / f'{name}.log').open('ab') as log:
            self.watched[name] = spawn(command, enter, stdout=log, stderr=log, env=self.environment)

    @staticmethod
    def end(process):
        """End a program and its process group."""
        with suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGTERM)
        with suppress(subprocess.TimeoutExpired):
            process.wait(PATIENCE)
        with suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGKILL)
        process.wait(PATIENCE)

    def end_orphans(self):
        """End what the programs started and left behind.

        The engine gives `aplay` and `ffmpeg` process groups of their own. They end
        when their pipe closes. If the engine is gone they become children of this
        program, see PR_SET_CHILD_SUBREAPER, so nothing else can be hit here.
        """
        known = {process.pid for process in [*self.watched.values(), *self.load]}
        deadline, killed = time.monotonic() + PATIENCE, False
        while orphans := children() - known:
            late = time.monotonic() > deadline
            if late and killed:
                raise RuntimeError('a program of the engine does not end')
            for pid in orphans:
                if late:
                    os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, os.WNOHANG)
            if late:
                deadline, killed = time.monotonic() + PATIENCE, True
            time.sleep(0.02)

    def speaker(self, index):
        # First hear what an earlier one still said.
        self.listener.look()
        self.listener.began(index)
        self.start(f'speaker-{index}', speaker_command(self.engine, SUBDEVICES[index]),
                   self.network.enter_speaker[index])

    def read(self):
        """Note where the captures are. Return the tick, or None."""
        for name, process in self.watched.items():
            if process.poll() is not None:
                raise RuntimeError(f'{name} ended by itself: see {name}.log')
        self.listener.look()
        reading = loopback.sample(SUBDEVICES)
        if reading is None:
            return None
        for line in self.listener.tick(reading['tick']):
            self.words.write(json.dumps(line) + '\n')
        self.readings.write(json.dumps(reading) + '\n')
        return reading['tick']

    def tick(self):
        """Like `read`, but there must be an answer soon."""
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if (tick := self.read()) is not None:
                return tick
            time.sleep(0.02)
        raise RuntimeError('the driver does not say where the captures are')

    def watch(self, seconds):
        end = time.monotonic() + seconds
        while (left := end - time.monotonic()) > 0:
            self.read()
            time.sleep(min(left, READ_EVERY))

    def control(self, *command):
        return subprocess.run([self.engine, 'player', *command], env=self.environment,
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL, timeout=20).returncode == 0

    def set_speeds(self, shifts):
        for subdevice, shift in zip(SUBDEVICES, shifts):
            subprocess.run(speed_command(subdevice, shift), check=True, timeout=10)

    def begin(self, step):
        """Undo what the step before did, then do what this one asks for."""
        while self.undo:
            self.undo.pop()()
        if 'load' in step:
            busy = [sys.executable, '-c', 'while True: pass']
            self.undo.append(self.end_load)
            for _ in range(step['load']):
                self.load.append(spawn(busy))
        if 'restart' in step:
            name = f'speaker-{step["restart"]}'
            self.end(self.watched[name])
            del self.watched[name]
            # The new speaker needs the card that the old `aplay` holds.
            self.end_orphans()
            self.speaker(step['restart'])
        if 'network' in step:
            self.undo.append(self.network.mend)
            self.network.set(step['network'])

    def count(self, phase):
        """Note what the network did before this phase. `network.check` reads it."""
        self.counts.write(json.dumps({'before': phase, **self.network.counts()}) + '\n')

    def end_load(self):
        while self.load:
            self.end(self.load[-1])
            self.load.pop()

    def run(self, record):
        library = self.folder / 'library'
        library.mkdir()
        seconds = sum(step['seconds'] for step in self.plan['steps'])
        # Longer than needed: the player, not the track, must be what ends.
        record['clicks'] = clicks.count_for(seconds + 30)
        clicks.write_track(library / TRACK, record['clicks'])
        self.set_speeds(self.plan['rate_shift'])
        for index, subdevice in enumerate(SUBDEVICES):
            path = self.folder / f'card-{index}.raw'
            self.start(f'record-{index}', record_command(subdevice, ceil(seconds) + SPARE, path))
        self.tick()
        self.watch(1)
        self.tick()
        self.readings.flush()
        lines = (self.folder / 'readings.jsonl').read_text(encoding='utf-8').splitlines()
        step, cards = loopback.time_base([json.loads(line) for line in lines])
        # Refuse a tolerance that cannot be shown before anything is played.
        for tolerance in compare.tolerances(self.plan, self.rules).values():
            compare.strictest(tolerance, compare.uncertainty(step, cards))

        self.start('player', player_command(self.engine, library), self.network.enter_player)
        deadline = time.monotonic() + 15
        while not self.control('status'):
            if time.monotonic() > deadline:
                raise RuntimeError('the player does not answer: see player.log')
            self.read()
            time.sleep(READ_EVERY)
        for position, step in enumerate(self.plan['steps']):
            record['phases'].append({'phase': step['phase'], 'tick': self.tick()})
            if position == 0:
                # Everything starts at once, as after switching the power on.
                for index in range(len(SUBDEVICES)):
                    self.speaker(index)
                if not self.control('play', TRACK):
                    raise RuntimeError('the player did not take the track')
            self.count(step['phase'])
            self.begin(step)
            self.watch(step['seconds'])
        end = self.tick()
        self.count('end')
        # The recorders write what they have only now and then.
        self.watch(1)
        self.tick()
        record['end_tick'] = end

    def close(self, record, done):
        """Every step runs, also if one before it failed. False if any did."""
        def write():
            record.update(finished=done, clean_up_complete=clean)
            (self.folder / 'run.json').write_text(json.dumps(record, indent=2) + '\n', encoding='utf-8')

        steps = [(f'end {name}', partial(self.end, process)) for name, process in
                 [*(('load', process) for process in self.load), *reversed(self.watched.items())]]
        steps += [
            ('end what the engine left', self.end_orphans),
            ('close readings.jsonl', self.readings.close),
            ('close network.jsonl', self.counts.close),
            ('close words.jsonl', self.words.close),
            ('set the normal speed', partial(self.set_speeds, [loopback.NO_SHIFT] * len(SUBDEVICES))),
            ('write run.json', write),  # Last, because it says how the others went.
        ]
        clean = True
        for name, step in steps:
            try:
                step()
            except Exception as exc:
                clean = False
                print(f'clean-up: cannot {name}: {exc}', file=sys.stderr)
        return clean


def check_machine(engine):
    for program in (engine, FFMPEG, APLAY, ARECORD, AMIXER, IP, TC):
        if not os.access(program, os.X_OK):
            raise ValueError(f'cannot run {program}')
    for subdevice in SUBDEVICES:
        for device in ('pcm0p', 'pcm1c'):
            status = loopback.ASOUND / device / f'sub{subdevice}' / 'status'
            if not status.exists():
                raise ValueError('there is no loopback card: load snd-aloop')
            if status.read_text().strip() != 'closed':
                raise ValueError(f'the loopback card is in use: {device} sub{subdevice}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--engine', type=Path, required=True, help='cassist-engine to test')
    parser.add_argument('--plan', type=Path, required=True, help='what to do, and the tolerance')
    parser.add_argument('--out', type=Path, required=True, help='new folder for the recording')
    parser.add_argument('--rules', help='rules of this engine, if the plan has predictions: see predict.py')
    args = parser.parse_args()
    for one in SIGNALS:
        signal.signal(one, stop)
    try:
        plan = json.loads(args.plan.read_text(encoding='utf-8'))
        check_plan(plan, args.rules)
        engine, folder = args.engine.resolve(), args.out.resolve()
        check_machine(engine)
        folder.mkdir(mode=0o700)
        prctl(PR_SET_CHILD_SUBREAPER, 1)
        network = Network()
        record = {'plan': plan, 'rules': args.rules, 'phases': [], 'end_tick': None, 'machine': {
            'kernel': platform.release(), 'cpus': os.cpu_count(),
            'engine_sha256': hashlib.sha256(engine.read_bytes()).hexdigest()}}
        with tempfile.TemporaryDirectory(prefix='cassist-lab-', ignore_cleanup_errors=True) as runtime:
            lab = Lab(engine, folder, plan, network, args.rules)
            lab.environment['XDG_RUNTIME_DIR'] = runtime
            finish(partial(lab.run, record), partial(lab.close, record))
    except KeyboardInterrupt:
        parser.exit(130, 'stopped: this run gives no result\n')
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
        parser.exit(1, f'run failed: {exc}\n')
    print(f'recorded: python3 -B {Path(__file__).with_name("compare.py")} {folder}')


if __name__ == '__main__':
    main()
