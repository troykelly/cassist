#!/usr/bin/python3
# SPDX-License-Identifier: Apache-2.0
"""Installs the real player with the real installer, plays files, and records what comes out of the sound card.

Usage: test_real_player.py CHECKOUT

No stand-in anywhere: the installer builds the engine, systemd runs it, and the system's ffmpeg and aplay play
into ALSA's loopback card. Its other end is recorded and compared with the source, sample by sample. Synthetic
sound only. Runs only in a throwaway machine that debian-13-vm starts: it installs a service for this user.
"""
import array, contextlib, json, math, os, re, signal, subprocess, sys, tempfile, time, unittest
from pathlib import Path

INSTALLER = Path(sys.argv[1]).resolve() / 'tools/private-install/private_install.py'
CLIENT = Path.home() / '.local/bin/cassist-engine'
SERVICE = 'cassist-player.service'
ADDRESS = '127.0.0.1:18443'
CARD = 'plughw:CARD=Loopback'
RATE, FRAME = 48000, 4  # 16 bits, two channels.
SECONDS = 5
# The loopback card loses the end of a stream that is not a whole number of periods: aplay alone does too.
CARD_LOSES = 2400
# After resume and a jump right behind it, a moment of the old place may be heard. Older players went on for up to
# 0.34 s, and this one was silent at once in every recording.
QUEUED = RATE // 10
# Up to so long after the end, it also repeats a little of what is still in the recorder's buffer: aplay alone does too.
RECORDER_BUFFER = 24000
# A player whose volume nobody has set starts at half, so that it is not loud. That is an eighth of the level.
FRESH, FRESH_LEVEL, FRESH_FILE = 50, .5 ** 3, '11 four.wav'
CODECS = {'1 one.flac': ['flac'], '2 two.mp3': ['libmp3lame', '-b:a', '256k'],
          '10 three.m4a': ['aac', '-b:a', '256k'], '11 four.wav': ['pcm_s16le']}


def run(*words, limit=60):
    return subprocess.run([str(word) for word in words], capture_output=True, timeout=limit)


def output(*words, limit=60):
    done = run(*words, limit=limit)
    if done.returncode:
        raise AssertionError(f'{words[0]} {words[1] if len(words) > 1 else ""}: exit {done.returncode}: '
                             + done.stderr.decode(errors='replace')[-1500:])
    return done.stdout


def noise(path, seed, codec):
    """Never the same twice, so that every place in it can be found again. Left and right differ."""
    source = f'anoisesrc=color=pink:amplitude=0.4:sample_rate={RATE}:duration={SECONDS}:seed='
    output('ffmpeg', '-nostdin', '-loglevel', 'error', '-f', 'lavfi', '-i', f'{source}{seed}', '-f', 'lavfi',
           '-i', f'{source}{seed + 1000}', '-filter_complex', '[0][1]amerge=inputs=2', '-ac', '2', '-c:a', *codec, path)


def expected(path, level=1):
    """What the card must get: ffmpeg's sound at this level, rounded to 16 bits as the engine does it."""
    samples = array.array('f')
    samples.frombytes(output('ffmpeg', '-nostdin', '-loglevel', 'error', '-i', path, '-map', '0:a:0', '-ac', '2',
                             '-ar', RATE, '-c:a', 'pcm_f32le', '-f', 'f32le', '-'))
    scale = 32768 * level
    return array.array('h', (max(-32768, min(32767, int(math.copysign(math.floor(abs(value) * scale + .5), value))))
                             for value in samples)).tobytes()


def loudest(sound):
    return max(map(abs, array.array('h', sound[:len(sound) // FRAME * FRAME])), default=0)


def place(recorded, sound, start=0):
    """Where this sound begins in the recording, or -1. Found by its first loud part."""
    skip = next(at for at in range(0, len(sound), FRAME) if any(sound[at:at + FRAME]))
    at = recorded.find(sound[skip:skip + 4096], start)
    while at >= 0 and at % FRAME:
        at = recorded.find(sound[skip:skip + 4096], at + 1)
    return at - skip if at >= 0 else -1


def frames_equal(recorded, at, sound):
    """How many frames from there on are the same."""
    count = min(len(recorded) - at, len(sound))
    if recorded[at:at + count] == sound[:count]:
        return count // FRAME
    return next(step for step in range(count // FRAME)
                if recorded[at + step * FRAME:at + (step + 1) * FRAME] != sound[step * FRAME:(step + 1) * FRAME])


def player(*words):
    done = run(CLIENT, 'player', *words)
    if done.returncode:
        raise AssertionError(f'player {words[0]}: exit {done.returncode}: {done.stderr.decode(errors="replace")}')
    return done.stdout.decode()


def status():
    return json.loads(player('status'))


def until(what, limit=30):
    end = time.monotonic() + limit
    while time.monotonic() < end:
        now = status()
        if what(now):
            return now
        time.sleep(.05)
    raise AssertionError(f'not within {limit} s: {now}')


class Recorder:
    """The other end of the card."""

    def __enter__(self):
        self.file, self.errors = tempfile.NamedTemporaryFile(), tempfile.TemporaryFile()
        self.process = subprocess.Popen(
            ['arecord', '-q', '-D', 'hw:CARD=Loopback,DEV=1,SUBDEV=0', '-t', 'raw', '-f', 'S16_LE', '-r', str(RATE),
             '-c', '2', f'--buffer-size={RECORDER_BUFFER}', self.file.name], stderr=self.errors)
        time.sleep(.5)
        if self.process.poll() is not None:
            raise AssertionError('The other end of the card cannot be recorded.')
        return self

    def __exit__(self, *_):
        time.sleep(.6)
        self.process.send_signal(signal.SIGINT)
        self.process.wait(10)
        self.sound = Path(self.file.name).read_bytes()
        self.errors.seek(0)
        self.said = self.errors.read().decode(errors='replace')
        self.file.close()
        self.errors.close()


def heard(*play):
    """Plays that until its end. What was heard, the last status, and what the recorder complained about."""
    with Recorder() as recorder:
        player('play', *play)
        ended = until(lambda now: now['state'] != 'stopped') and until(
            lambda now: now['state'] in ('stopped', 'failed'), 60)
    return recorder.sound, ended, recorder.said


class RealPlayer(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        folder = tempfile.TemporaryDirectory(dir=Path.home())
        cls.addClassCleanup(folder.cleanup)
        cls.music = Path(folder.name, 'Music')
        (cls.music / 'Album').mkdir(parents=True)
        cls.sounds = {}
        for seed, (name, codec) in enumerate(CODECS.items(), 1):
            noise(cls.music / 'Album' / name, seed, codec)
            cls.sounds[name] = expected(cls.music / 'Album' / name)
        cls.addClassCleanup(run, INSTALLER, 'uninstall', limit=120)
        began = time.monotonic()
        said = output(INSTALLER, 'install', '--library', cls.music, '--device', CARD, limit=900).decode()
        if 'installed and healthy' not in said:
            raise AssertionError(said[-1500:])
        print(f'installed in {time.monotonic() - began:.0f} s', flush=True)
        # Before anybody sets a volume. Judged in a test of its own.
        cls.fresh_status, cls.fresh = status(), heard(f'Album/{FRESH_FILE}')
        cls.sounds['fresh'] = expected(cls.music / 'Album' / FRESH_FILE, FRESH_LEVEL)
        # Only 100 leaves every sample as it is in the file, and that is what all others compare.
        player('volume', '100')

    def record(self, *play):
        return self.judged(*heard(*play))

    def judged(self, sound, ended, said):
        self.assertEqual((ended['state'], ended['error'], said), ('stopped', None, ''))
        return sound

    def wait_for_service(self):
        end = time.monotonic() + 30
        while run(CLIENT, 'player', 'status').returncode:
            self.assertLess(time.monotonic(), end, 'The service does not answer after a start.')
            time.sleep(.2)

    def assert_heard(self, recorded, name, start=0, may_lose=CARD_LOSES):
        """The whole file, every sample. Returns where it ends."""
        sound = self.sounds[name]
        at = place(recorded, sound, start)
        self.assertGreaterEqual(at, 0, f'{name} was not heard at all.')
        same = frames_equal(recorded, at, sound)
        self.assertGreaterEqual(same, len(sound) // FRAME - may_lose, f'{name} is right only at the start.')
        return at + len(sound)

    def assert_silent(self, recorded, where):
        self.assertFalse(any(recorded), f'Something else was heard {where}.')

    def assert_ended(self, recorded, end, where):
        """Only silence after it, or what the card repeats: a copy of exactly one buffer before, in one short stretch."""
        loud = [at for at in range(end, len(recorded) - FRAME + 1, FRAME) if any(recorded[at:at + FRAME])]
        if loud:
            back, stop = RECORDER_BUFFER * FRAME, loud[-1] + FRAME
            self.assertLessEqual(stop - end, 2 * CARD_LOSES * FRAME, f'Something else was heard {where}.')
            self.assertLessEqual(len(loud), CARD_LOSES, f'Something else was heard {where}.')
            self.assertTrue(all(recorded[at:at + FRAME] == recorded[at - back:at - back + FRAME] for at in loud),
                            f'Something else was heard {where}.')

    def assert_heard_alone(self, recorded, name):
        end = self.assert_heard(recorded, name)
        self.assert_silent(recorded[:end - len(self.sounds[name])], 'before it')
        self.assert_ended(recorded, end, 'after it')

    def test_it_runs_as_the_installed_service(self):
        """Or the rest would say nothing about it."""
        show = output('systemctl', '--user', 'show', '-p', 'MainPID', '-p', 'ActiveState', SERVICE).decode()
        process = re.search(r'MainPID=(\d+)', show)[1]
        self.assertIn('ActiveState=active', show)
        self.assertEqual(Path(f'/proc/{process}/comm').read_text().strip(), 'cassist-engine')
        self.assertIn('Seccomp:\t2\n', Path(f'/proc/{process}/status').read_text())
        self.assertEqual(run(INSTALLER, 'status').returncode, 0)

    def test_a_fresh_player_starts_at_half_and_is_that_quiet(self):
        self.assertEqual((self.fresh_status.get('volume'), 'volumeUnread' in self.fresh_status), (FRESH, False))
        sound = self.judged(*self.fresh)
        # First in words that say what is wrong. Then every sample.
        level = loudest(sound) / loudest(self.sounds[FRESH_FILE])
        self.assertAlmostEqual(level, FRESH_LEVEL, 3, 'The level does not fit the volume that it says.')
        self.assert_heard_alone(sound, 'fresh')

    def test_list_shows_the_music(self):
        self.assertEqual(player('list').splitlines(), ['Album/'])
        self.assertEqual(set(player('list', 'Album').splitlines()), {f'Album/{name}' for name in CODECS})

    def test_each_format_is_heard(self):
        for name in CODECS:
            with self.subTest(name):
                self.assert_heard_alone(self.record(f'Album/{name}'), name)

    def test_a_folder_is_heard_in_order_without_a_gap(self):
        self.assert_album(self.record('Album'))

    def assert_album(self, recorded):
        end = None
        for name in CODECS:  # By number: 2 before 10.
            began = place(recorded, self.sounds[name], end or 0)
            if end is None:
                self.assert_silent(recorded[:max(began, 0)], 'before the folder')
            else:
                self.assertEqual(began, end, f'Something lies between {name} and the file before it.')
            end = self.assert_heard(recorded, name, end or 0, CARD_LOSES if name == list(CODECS)[-1] else 0)
        self.assert_ended(recorded, end, 'after the folder')

    def test_pause_and_seek(self):
        name, second = '1 one.flac', RATE * FRAME
        sound = self.sounds[name]
        with Recorder() as recorder:
            player('play', f'Album/{name}')
            until(lambda now: now['renderedPositionMs'] > 500)
            player('pause')
            self.assertEqual(status()['state'], 'paused')
            time.sleep(2)
            player('resume')
            player('seek', '3000')
            until(lambda now: now['state'] == 'stopped')
        recorded = recorder.sound
        began, jumped = place(recorded, sound), place(recorded, sound[3 * second:])
        self.assertGreaterEqual(began, 0, 'Its beginning was not heard.')
        self.assertGreater(jumped, began, 'Nothing was heard from the place it was sent to.')
        self.assertGreaterEqual(frames_equal(recorded, jumped, sound[3 * second:]), 2 * RATE - CARD_LOSES)
        # Between the two, only silence and what was queued: the file, on from where the pause stopped it.
        paused = began + frames_equal(recorded, began, sound) * FRAME
        on = next((at for at in range(paused, jumped, FRAME) if any(recorded[at:at + FRAME])), jumped)
        queued = frames_equal(recorded[:jumped], on, sound[paused - began:])
        self.assertLessEqual(queued, QUEUED, 'It played on for too long.')
        self.assert_silent(recorded[on + queued * FRAME:jumped], 'before the place it was sent to')
        self.assert_ended(recorded, jumped + len(sound) - 3 * second, 'after the end')
        self.assertEqual(place(recorded, sound[5 * second // 2:3 * second]), -1, 'It did not jump: it played on.')
        # A jump alone is silent for less than half a second. Paused for two seconds, it must be longer.
        self.assertGreater((on - paused) // FRAME, .8 * RATE, 'It did not pause.')

    def test_it_plays_again_after_a_restart(self):
        output('systemctl', '--user', 'restart', SERVICE)
        self.wait_for_service()
        self.assert_heard_alone(self.record('Album/11 four.wav'), '11 four.wav')

    @contextlib.contextmanager
    def network_control(self, *before):
        """The same player, started by hand: the installer does not offer network control yet."""
        output('systemctl', '--user', 'stop', SERVICE)
        with tempfile.TemporaryDirectory(dir=Path.home()) as folder, tempfile.TemporaryFile() as errors:
            state = Path(folder, 'state')
            state.mkdir(0o700)
            server = subprocess.Popen(
                [*before, CLIENT, 'player', 'serve', '--library', self.music, '--device', CARD, '--ffmpeg',
                 '/usr/bin/ffmpeg', '--aplay', '/usr/bin/aplay', '--state', state, '--lan-address', ADDRESS],
                stdout=subprocess.DEVNULL, stderr=errors)
            try:
                end = time.monotonic() + 30
                while run(CLIENT, 'player', 'status').returncode:
                    self.assertIsNone(server.poll(), 'The player with network control ended.')
                    self.assertLess(time.monotonic(), end, 'The player with network control does not answer.')
                    time.sleep(.2)
                until(lambda now: (now.get('lan') or {}).get('state') == 'running')
                yield
                self.assertEqual(status()['lan']['state'], 'running')
            finally:
                server.send_signal(signal.SIGINT)
                try:
                    server.wait(30)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait(30)
                    raise
                finally:  # The next test needs the service, whatever happened here.
                    state.chmod(0o700)  # The player closes it, and then it could not be removed.
                    output('systemctl', '--user', 'start', SERVICE)
                    self.wait_for_service()

    def test_network_control_plays_with_limits_on_both_programs(self):
        with self.network_control():
            with Recorder() as recorder:
                player('play', 'Album')
                until(lambda now: now['renderedPositionMs'] > 500)
                for name in ('ffmpeg', 'aplay'):
                    found = output('pgrep', '-u', os.getuid(), '-x', name).decode().split()
                    self.assertTrue(found, f'{name} does not run.')
                    for process in found:
                        limits = Path(f'/proc/{process}/status').read_text()
                        self.assertIn('NoNewPrivs:\t1\n', limits, name)
                        self.assertIn('Seccomp:\t2\n', limits, name)
                ended = until(lambda now: now['state'] in ('stopped', 'failed'), 60)
            self.assertEqual((ended['state'], ended['error'], recorder.said), ('stopped', None, ''))
            self.assert_album(recorder.sound)

    def test_network_control_refuses_aplay_nothing_that_it_needs(self):
        """Every call is written down, from the first one of each program."""
        # -D: otherwise this would have to end strace, which ignores that, and not the player.
        with tempfile.NamedTemporaryFile() as trace:
            with self.network_control('strace', '-D', '-f', '-Y', '-qq', '-e', 'signal=none', '-o', trace.name):
                player('play', 'Album/11 four.wav')
                until(lambda now: now['renderedPositionMs'] > 2000)
                player('stop')
            end = time.monotonic() + 30
            while not run('pgrep', '-u', os.getuid(), '-x', 'strace').returncode:  # It writes the rest.
                self.assertLess(time.monotonic(), end, 'strace does not end.')
                time.sleep(.1)
            calls = [line for line in trace.read().decode(errors='replace').splitlines() if '<aplay>' in line]
        self.assertGreater(len(calls), 100, 'aplay was not watched.')
        self.assertEqual([line for line in calls if 'ENOSYS' in line], [])


if __name__ == '__main__':
    if os.environ.get('CASSIST_THROWAWAY_MACHINE') != 'yes' or CLIENT.exists():
        sys.exit('Runs only in a throwaway machine without an installed player.')
    result = unittest.main(argv=sys.argv[:1], verbosity=2, exit=False).result
    print(f'tests_run={result.testsRun} tests_skipped={len(result.skipped)}', flush=True)  # debian-13-vm reads this.
    sys.exit(not result.wasSuccessful() or not result.testsRun or bool(result.skipped))
