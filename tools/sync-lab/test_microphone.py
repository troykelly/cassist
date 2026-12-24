# SPDX-License-Identifier: Apache-2.0
import io
import math
import random
import sys
import tempfile
import unittest
import wave
from array import array
from pathlib import Path
from unittest import mock

import limits
import microphone
from microphone import CHIRP, RATE

ALONE = 23  # Seconds until the second speaker joins.


def room(seconds, second_ms, *, joins=ALONE, start=700, levels=(0.3, 0.2), echoes=((), ()),
         noise=40, ppm=0, lost=(), seed=1):
    """What a microphone hears. `second_ms(number)` is by how much the second speaker is late,
    with its correction and its longer way. `echoes` has for each speaker (delay in ms, part of
    its direct sound). `ppm`: how much faster the recorder runs."""
    generator = random.Random(seed)
    sound = array('h', (round(generator.gauss(0, noise)) for _ in range(seconds * RATE)))
    shape = microphone.chirp()
    for number, mark in enumerate(microphone.places(seconds * 2)):
        for speaker, level in enumerate(levels):
            if (speaker, number) in lost or speaker and mark < joins * RATE:
                continue
            late = second_ms(number) * RATE / 1000 if speaker else 0
            for way, part in ((0, 1.0), *echoes[speaker]):
                place = round((mark + late + way * RATE / 1000) * (1 + ppm / 1e6)) - start
                if level and 0 <= place < len(sound) - CHIRP:
                    for at, value in enumerate(shape, place):
                        value = sound[at] + round(value * level * part * microphone.LEVEL)
                        sound[at] = max(-32768, min(32767, value))
    return sound


def reverberation(strength, seed=3):
    """Many weak echoes that die away, as in a furnished room."""
    generator = random.Random(seed)
    return tuple((way, strength * math.exp(-way / 45) * generator.choice((-1, 1)))
                 for way in (generator.uniform(4, 180) for _ in range(40)))


def run(sound, distances=(100, 100), minutes=60):
    heard = list(microphone.measure(io.BytesIO(sound.tobytes()), 200, minutes))
    return microphone.evaluate(heard, distances, 3, 20)


class Microphone(unittest.TestCase):
    def check(self, result, late, within=0.1):
        found = result['difference_ms_where_both_were_heard']
        self.assertGreater(result['due'], 8)
        self.assertEqual(result['heard_from_both'], result['due'])
        self.assertAlmostEqual(found['middle'], late, delta=within)
        self.assertLess(found['largest'], abs(late) + 0.4)

    def test_finds_a_known_difference_in_noise(self):
        for late in (0.5, -3, 14):
            self.check(run(room(40, lambda _: 100 + late)), late)

    def test_an_echo_of_one_speaker_louder_than_its_sound_changes_nothing(self):
        for part in (1.4, 2.2, 4):
            for echoes in ((((9, part),), ()), ((), ((9, part),))):
                result = run(room(40, lambda _: 102, levels=(0.15, 0.15), echoes=echoes))
                # A strong echo moves the peak a little: 0.1 ms here with one of 4 times.
                self.check(result, 2, microphone.UNSURE_CHIRP_MS)

    def test_reverberation_and_another_clock_are_no_trouble(self):
        for strength in (0.1, 0.25):
            echoes = (reverberation(strength), reverberation(strength, seed=9))
            result = run(room(45, lambda _: 101, levels=(0.25, 0.25), echoes=echoes, ppm=150))
            self.check(result, 1, 0.2)

    def test_the_way_through_the_air_is_taken_out(self):
        # 3.434 m more at 20 degrees are 10 ms.
        result = run(room(38, lambda _: 110), (100, 443.4))
        self.check(result, 0)
        self.assertAlmostEqual(result['way_taken_out_ms'], 10, delta=0.01)

    def test_lost_chirps_are_counted_and_never_hidden(self):
        lost = {(0, 30), (1, 34), (1, 35), (0, 40), (1, 40)}
        result = run(room(50, lambda _: 101, lost=lost))
        self.assertEqual(result['not_heard'], [2, 3])
        self.assertEqual(result['due'] - result['heard_from_both'], 4)
        self.assertNotEqual(result['limits']['never'], 'kept')

    def test_a_jump_is_seen_or_counted_as_not_heard(self):
        near = run(room(50, lambda number: 100 if number < 38 else 108))
        self.assertAlmostEqual(near['difference_ms_where_both_were_heard']['largest'], 8, delta=0.3)
        far = run(room(50, lambda number: 100 if number < 38 else 700))
        self.assertGreater(far['not_heard'][1], 5)
        self.assertNotEqual(far['limits']['never'], 'kept')
        self.assertEqual(far['limits']['floor'], 'broken')

    def test_says_what_is_wrong_instead_of_a_number(self):
        for name, sound, words in (
            ('silence', room(30, lambda _: 100, levels=(0, 0)), 'no speaker'),
            ('no second one', room(40, lambda _: 100, levels=(0.3, 0)), 'was not heard'),
            # A whole chirp late, or without its correction.
            ('far off', room(45, lambda _: 1100), 'was not heard'),
            ('both from the start', room(40, lambda _: 100, joins=0), 'play alone'),
            # One speaker, and the same again 100 ms later: in software, or an echo.
            ('double', room(40, lambda _: 0, levels=(0.3, 0), echoes=(((100, 0.5),), ())),
             'play alone'),
            ('short', room(5, lambda _: 100), 'too short'),
        ):
            with self.subTest(name), self.assertRaisesRegex(ValueError, words):
                run(sound)

    def test_swapped_speakers_are_not_taken_for_the_right_ones(self):
        # The speaker with the correction plays alone first. Then the other one is early.
        with self.assertRaisesRegex(ValueError, 'was not heard'):
            run(room(40, lambda _: -100))

    def test_nonsense_in_the_options_is_refused(self):
        heard = [(number, 48000 * number, 48000 * number + 4800) for number in range(30)]
        for distances, unsure, celsius in (((100, 100), -300, 20), ((0, 100), 3, 20),
                                           ((100, math.nan), 3, 20), ((100, 100), math.nan, 20),
                                           ((100, 100), 3, 500)):
            with self.assertRaises(ValueError):
                microphone.evaluate(heard, distances, unsure, celsius)

    def test_pauses_never_repeat_nearby(self):
        gaps = [microphone.pause(number) for number in range(microphone.MAX_CHIRPS)]
        self.assertGreaterEqual(min(gaps), RATE * 8 // 10)
        self.assertLess(max(gaps), RATE * 12 // 10)
        # As many as are compared to find the place in the track, each within 6 ms.
        rows = {tuple(gap // 288 for gap in gaps[at:at + 11]) for at in range(len(gaps) - 11)}
        self.assertEqual(len(rows), len(gaps) - 11)

    def test_a_computer_that_is_too_slow_says_so(self):
        class Fast:
            left = microphone.WAITING + 50

            def read(self, size):
                self.left -= 1
                return bytes(size) if self.left > 0 else b''

        stream = microphone.Waiting(Fast())
        with self.assertRaisesRegex(ValueError, 'too slow'):
            while stream.read(1):
                stream.thread.join(5)

    def test_the_sound_is_deleted_only_after_the_result_was_stored(self):
        with tempfile.TemporaryDirectory() as folder:
            folder = Path(folder)
            track, recording, result = folder / 'track', folder / 'recording', folder / 'result'

            def command(*words):
                with (mock.patch.object(sys, 'argv', ['microphone.py', *map(str, words)]),
                      mock.patch('sys.stdout', io.StringIO()), mock.patch('sys.stderr', io.StringIO())):
                    microphone.main()

            def record(sound):
                with wave.open(str(recording), 'wb') as file:
                    file.setparams((1, 2, RATE, 0, 'NONE', 'not compressed'))
                    file.writeframes(sound.tobytes())

            command('track', track, '--minutes', 0.5)
            with wave.open(str(track)) as written:
                self.assertEqual(written.getparams()[:3], (1, 2, RATE))
                self.assertGreater(written.getnframes(), 30 * RATE)
            options = ('--result', result, '--distance-cm', 100, 100)
            record(room(5, lambda _: 100))
            with self.assertRaises(SystemExit):
                command('read', recording, *options)
            self.assertTrue(recording.exists() and not result.exists())
            record(room(38, lambda _: 100))
            with (mock.patch.object(microphone, 'write_result', side_effect=OSError('disk full')),
                  self.assertRaises(SystemExit)):
                command('read', recording, *options)
            self.assertTrue(recording.exists() and not result.exists())
            command('read', recording, *options)
            self.assertTrue(result.exists() and not recording.exists())


class Limits(unittest.TestCase):
    @staticmethod
    def judge(difference, *, count=3661, unsure=0.4, unsure_drift=0.3):
        clicks = [(number / 60, difference(number)) for number in range(count)]
        return limits.judge(clicks, unsure, unsure_drift)

    def test_the_values_are_the_agreed_ones(self):
        values = (limits.DUE_PART, limits.FLOOR_MS, limits.GOAL_MS, limits.NEVER_MS)
        self.assertEqual(values, (95, 5, 1, 15))
        self.assertEqual((limits.LEAST_MINUTES, limits.DRIFT_MS), (60, 1))

    def test_each_limit_alone_can_forbid_publishing(self):
        good = self.judge(lambda _: 0.4)
        self.assertTrue(good['may_be_published'])
        self.assertEqual(good['goal'], 'kept')
        self.assertEqual(self.judge(lambda _: 0.8)['goal'], 'undecided')
        self.assertEqual(self.judge(lambda _: 2)['goal'], 'broken')
        for name, word, result in (
            ('floor', 'broken', self.judge(lambda number: 6 if number % 10 == 0 else 0)),
            ('floor', 'undecided', self.judge(lambda _: 4.8)),
            ('floor', 'broken', self.judge(lambda number: None if number % 10 == 0 else 0)),
            ('never', 'broken', self.judge(lambda number: 16 if number == 9 else 0)),
            ('never', 'undecided', self.judge(lambda number: 14.8 if number == 9 else 0)),
            ('never', 'undecided', self.judge(lambda number: None if number == 9 else 0)),
            ('drift', 'broken', self.judge(lambda number: number / 3600 * 2)),
            ('drift', 'undecided', self.judge(lambda number: 0.9 if number > 3000 else 0)),
            # Away and back again.
            ('drift', 'broken', self.judge(lambda number: 2 if 1200 < number < 2400 else 0)),
            # The last minutes were not heard, so it was no hour.
            ('long_enough', False, self.judge(lambda number: 0 if number < 3480 else None)),
            ('floor', 'undecided', self.judge(lambda _: 0, count=1800)),
            ('drift', 'undecided', self.judge(lambda _: None)),
        ):
            self.assertEqual(result[name], word, name)
            self.assertFalse(result['may_be_published'], name)


if __name__ == '__main__':
    unittest.main()
