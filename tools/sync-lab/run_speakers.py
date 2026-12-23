# SPDX-License-Identifier: Apache-2.0
"""Play numbered clicks on two speaker programs and record both loopback cards.

Needs Linux with snd-aloop, ffmpeg, alsa-utils and iproute2. It needs no root: it
makes a private network, which ends with it. See README.md.
"""

import argparse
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
from pathlib import Path

import clicks
import compare
import loopback

# Everything about the programs under test and their options is here.
ADDRESS, OTHER_ADDRESS = '10.83.67.1', '10.83.67.2'
STREAM = f'{ADDRESS}:5004'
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


def record_command(subdevice, path):
    # An overrun must end the recording, not leave a hole in it. The buffer of 4 s
    # is far longer than one reading of the position takes.
    return [ARECORD, '-q', '--fatal-errors', '-t', 'raw', '-f', 'S16_LE', '-r', '48000',
            '-c', '2', '--buffer-time=4000000', '--period-time=100000',
            '-D', f'hw:CARD=Loopback,DEV=1,SUBDEV={subdevice}', path]


def speed_command(subdevice, shift):
    return [AMIXER, '-q', '-c', 'Loopback', 'cset',
            f"iface=PCM,name='PCM Rate Shift 100000',device=1,subdevice={subdevice}", str(shift)]


READ_EVERY = 0.1
ACTIONS = {'load', 'restart', 'loss_percent'}


def number(value, low, high, whole=False):
    kinds = (int,) if whole else (int, float)
    return type(value) in kinds and low <= value <= high


def check_plan(plan):
    def need(condition, message):
        if not condition:
            raise ValueError(f'plan: {message}')

    keys = {'tolerance_ms', 'recovery_clicks', 'rate_shift', 'steps'}
    need(isinstance(plan, dict) and set(plan) == keys, 'needs exactly ' + ', '.join(sorted(keys)))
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
        need(isinstance(step, dict) and {'phase', 'seconds'} <= set(step) <= {'phase', 'seconds'} | ACTIONS,
             'a step has phase, seconds and at most load, restart and loss_percent')
        need(isinstance(step['phase'], str) and step['phase'], 'bad phase')
        need(number(step['seconds'], 0.1, 86400), 'bad seconds')
        need(number(step.get('load', 1), 1, 256, True), 'bad load')
        need(number(step.get('restart', 0), 0, 1, True), 'bad restart')
        need(number(step.get('loss_percent', 1), 0.1, 100), 'bad loss_percent')
        names.append(step['phase'])
    need(len(set(names)) == len(names), 'two phases have the same name')


class Network:
    """The second speaker gets a network of its own, joined by a virtual cable."""

    def __init__(self):
        user, group = os.getuid(), os.getgid()
        os.unshare(os.CLONE_NEWUSER | os.CLONE_NEWNET)
        Path('/proc/self/setgroups').write_text('deny')
        Path('/proc/self/uid_map').write_text(f'0 {user} 1')
        Path('/proc/self/gid_map').write_text(f'0 {group} 1')
        self.home = os.open('/proc/self/ns/net', os.O_RDONLY)
        os.unshare(os.CLONE_NEWNET)
        self.other = os.open('/proc/self/ns/net', os.O_RDONLY)
        os.setns(self.home, os.CLONE_NEWNET)
        self.run(IP, 'link', 'add', 'lab-a', 'type', 'veth', 'peer', 'name', 'lab-b')
        self.run(IP, 'link', 'set', 'lab-b', 'netns', f'/proc/{os.getpid()}/fd/{self.other}')
        for device, address, enter in (('lab-a', ADDRESS, None), ('lab-b', OTHER_ADDRESS, self.enter)):
            self.run(IP, 'link', 'set', 'lo', 'up', enter=enter)
            self.run(IP, 'address', 'add', f'{address}/30', 'dev', device, enter=enter)
            self.run(IP, 'link', 'set', device, 'up', enter=enter)

    def enter(self):
        os.setns(self.other, os.CLONE_NEWNET)

    @staticmethod
    def run(*command, enter=None):
        subprocess.run(command, check=True, preexec_fn=enter)

    def lose(self, percent):
        """Lose packets on the way to the second speaker only."""
        self.run(TC, 'qdisc', 'replace', 'dev', 'lab-a', 'root', 'netem', 'loss', f'{percent}%')

    def mend(self):
        self.run(TC, 'qdisc', 'delete', 'dev', 'lab-a', 'root')


class Lab:
    def __init__(self, engine, folder, plan, network):
        self.engine, self.folder, self.plan, self.network = engine, folder, plan, network
        self.watched, self.load = {}, []
        self.environment = {'PATH': '/usr/bin:/bin', 'LC_ALL': 'C.UTF-8'}
        self.readings = (folder / 'readings.jsonl').open('x', encoding='utf-8')

    def start(self, name, command, enter=None):
        """Start a program that must run until this lab ends it."""
        with (self.folder / f'{name}.log').open('ab') as log:
            self.watched[name] = subprocess.Popen(
                [str(part) for part in command], stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                env=self.environment, start_new_session=True, preexec_fn=enter)

    @staticmethod
    def end(process):
        """End a program and all it started."""
        with suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGTERM)
        with suppress(subprocess.TimeoutExpired):
            process.wait(5)
        with suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGKILL)
        process.wait()

    def speaker(self, index):
        enter = self.network.enter if index else None
        self.start(f'speaker-{index}', speaker_command(self.engine, SUBDEVICES[index]), enter)

    def read(self):
        """Note where the captures are. Return the tick, or None."""
        for name, process in self.watched.items():
            if process.poll() is not None:
                raise RuntimeError(f'{name} ended by itself: see {name}.log')
        reading = loopback.sample(SUBDEVICES)
        if reading is None:
            return None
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
            subprocess.run(speed_command(subdevice, shift), check=True)

    def begin(self, step):
        """Do what a step asks for. Return what undoes it, if anything must."""
        undo = []
        if 'load' in step:
            busy = [sys.executable, '-c', 'while True: pass']
            self.load = [subprocess.Popen(busy, start_new_session=True) for _ in range(step['load'])]
            undo.append(self.end_load)
        if 'restart' in step:
            self.end(self.watched.pop(f'speaker-{step["restart"]}'))
            self.speaker(step['restart'])
        if 'loss_percent' in step:
            self.network.lose(step['loss_percent'])
            undo.append(self.network.mend)
        return undo

    def end_load(self):
        for process in self.load:
            self.end(process)
        self.load = []

    def run(self, record):
        library = self.folder / 'library'
        library.mkdir()
        seconds = sum(step['seconds'] for step in self.plan['steps'])
        # Longer than needed: the player, not the track, must be what ends.
        record['clicks'] = clicks.count_for(seconds + 30)
        clicks.write_track(library / TRACK, record['clicks'])
        self.set_speeds(self.plan['rate_shift'])
        for index, subdevice in enumerate(SUBDEVICES):
            self.start(f'record-{index}', record_command(subdevice, self.folder / f'card-{index}.raw'))
        self.tick()
        self.watch(1)
        self.tick()
        self.readings.flush()
        lines = (self.folder / 'readings.jsonl').read_text(encoding='utf-8').splitlines()
        step, cards = loopback.time_base([json.loads(line) for line in lines])
        # Refuse a tolerance that cannot be shown before anything is played.
        compare.strictest(self.plan['tolerance_ms'], compare.uncertainty(step, cards))

        self.start('player', player_command(self.engine, library))
        deadline = time.monotonic() + 15
        while not self.control('status'):
            if time.monotonic() > deadline:
                raise RuntimeError('the player does not answer: see player.log')
            self.read()
            time.sleep(READ_EVERY)
        undo = []
        for position, step in enumerate(self.plan['steps']):
            record['phases'].append({'phase': step['phase'], 'tick': self.tick()})
            for back in undo:
                back()
            if position == 0:
                # Everything starts at once, as after switching the power on.
                for index in range(len(SUBDEVICES)):
                    self.speaker(index)
                if not self.control('play', TRACK):
                    raise RuntimeError('the player did not take the track')
            undo = self.begin(step)
            self.watch(step['seconds'])
        end = self.tick()
        # The recorders write what they have only now and then.
        self.watch(1)
        self.tick()
        record['end_tick'] = end

    def close(self):
        self.end_load()
        for process in reversed(self.watched.values()):
            self.end(process)
        self.readings.close()
        self.set_speeds([loopback.NO_SHIFT] * len(SUBDEVICES))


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


def stop(signum, frame):
    raise KeyboardInterrupt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--engine', type=Path, required=True, help='cassist-engine to test')
    parser.add_argument('--plan', type=Path, required=True, help='what to do, and the tolerance')
    parser.add_argument('--out', type=Path, required=True, help='new folder for the recording')
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGHUP, stop)
    try:
        plan = json.loads(args.plan.read_text(encoding='utf-8'))
        check_plan(plan)
        engine, folder = args.engine.resolve(), args.out.resolve()
        check_machine(engine)
        folder.mkdir(mode=0o700)
        network = Network()
        if any('loss_percent' in step for step in plan['steps']):
            # Find out now, not after an hour, whether the kernel can do it.
            network.lose(1)
            network.mend()
        record = {'plan': plan, 'phases': [], 'end_tick': None, 'machine': {
            'kernel': platform.release(), 'cpus': os.cpu_count(),
            'engine_sha256': hashlib.sha256(engine.read_bytes()).hexdigest()}}
        with tempfile.TemporaryDirectory(prefix='cassist-lab-') as runtime:
            lab = Lab(engine, folder, plan, network)
            lab.environment['XDG_RUNTIME_DIR'] = runtime
            try:
                lab.run(record)
            finally:
                lab.close()
                (folder / 'run.json').write_text(json.dumps(record, indent=2) + '\n', encoding='utf-8')
    except KeyboardInterrupt:
        parser.exit(130, 'stopped: this run gives no result\n')
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
        parser.exit(1, f'run failed: {exc}\n')
    print(f'recorded: python3 -B {Path(__file__).with_name("compare.py")} {folder}')


if __name__ == '__main__':
    main()
