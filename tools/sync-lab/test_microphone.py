# SPDX-License-Identifier: Apache-2.0
import io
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


def room(seconds, second_ms, *, start=700, first_level=0.3, second_level=0.2, echo=0.0,
         noise=40, ppm=0, lost=(), seed=1):
    """What a microphone hears. `second_ms(number)` is by how much the second speaker is late,
    with its correction and its longer way. `ppm`: how much faster the recorder runs."""
    generator = random.Random(seed)
    sound = array('h', (round(generator.gauss(0, noise)) for _ in range(seconds * RATE)))
    shape = microphone.chirp()
    for number, mark in enumerate(microphone.places(seconds * 2)):
        for speaker, level in enumerate((first_level, second_level)):
            if (speaker, number) in lost:
                continue
            late = second_ms(number) * RATE / 1000 if speaker else 0
            for way, part in ((0, 1.0), (433, echo)):  # An echo 9 ms later.
                place = round((mark + late + way) * (1 + ppm / 1e6)) - start
                if part and 0 <= place < len(sound) - CHIRP:
                    for at, value in enumerate(shape, place):
                        value = sound[at] + round(value * level * part * microphone.LEVEL)
                        sound[at] = max(-32768, min(32767, value))
    return sound


def run(sound, distances=(100, 100), minutes=60):
    heard = list(microphone.measure(io.BytesIO(sound.tobytes()), 200, minutes))
    return microphone.evaluate(heard, distances, 3, 20)


class Microphone(unittest.TestCase):
    def test_finds_a_known_difference_in_noise(self):
        for late in (0, 0.5, -3, 14):
            result = run(room(40, lambda _: 100 + late))
            self.assertGreater(result['due'], 30)
            self.assertEqual(result['heard_from_both'], result['due'])
            self.assertAlmostEqual(result['difference_ms']['middle'], late, delta=0.1)
            self.assertLess(result['difference_ms']['largest'], abs(late) + 0.3)

    def test_an_echo_louder_than_the_sound_and_another_clock_change_nothing(self):
        result = run(room(40, lambda _: 102, echo=1.4, ppm=150))
        self.assertAlmostEqual(result['difference_ms']['middle'], 2, delta=0.1)
        self.assertLess(result['difference_ms']['largest'], 2.3)

    def test_the_way_through_the_air_is_taken_out(self):
        # 3.434 m more at 20 degrees are 10 ms.
        result = run(room(30, lambda _: 110), (100, 443.4))
        self.assertAlmostEqual(result['difference_ms']['middle'], 0, delta=0.1)
        self.assertAlmostEqual(result['way_taken_out_ms'], 10, delta=0.01)

    def test_lost_chirps_are_counted_for_the_speaker_that_lost_them(self):
        lost = {(0, 20), (1, 25), (1, 26), (0, 30), (1, 30)}
        result = run(room(40, lambda _: 101, lost=lost))
        self.assertEqual(result['not_heard'], [2, 3])
        self.assertEqual(result['due'] - result['heard_from_both'], 4)
        self.assertLess(result['difference_ms']['largest'], 1.3)

    def test_a_jump_in_the_middle_is_seen(self):
        result = run(room(40, lambda number: 100 if number < 25 else 108))
        self.assertAlmostEqual(result['difference_ms']['largest'], 8, delta=0.3)

    def test_says_what_is_wrong_instead_of_a_number(self):
        for sound, words in (
            (room(25, lambda _: 100, first_level=0, second_level=0), 'no speaker'),
            (room(25, lambda _: 100, second_level=0), 'only one'),
            (room(25, lambda _: 300), '300 ms apart'),
            # Late by about one whole chirp and the correction.
            (room(25, lambda _: 1100), '1100 ms apart'),
            (room(5, lambda _: 100), 'too short'),
        ):
            with self.assertRaisesRegex(ValueError, words):
                run(sound)

    def test_pauses_never_repeat_nearby(self):
        gaps = [microphone.pause(number) for number in range(microphone.MAX_CHIRPS)]
        self.assertGreaterEqual(min(gaps), RATE * 8 // 10)
        self.assertLess(max(gaps), RATE * 12 // 10)
        # As many as are compared to find the place in the track, each within 6 ms.
        rows = {tuple(gap // 288 for gap in gaps[at:at + 11]) for at in range(len(gaps) - 11)}
        self.assertEqual(len(rows), len(gaps) - 11)

    def test_the_sound_is_deleted_only_after_the_result_was_stored(self):
        with tempfile.TemporaryDirectory() as folder:
            folder = Path(folder)
            track, recording, result = folder / 'track', folder / 'recording', folder / 'result'

            def command(*words):
                with (mock.patch.object(sys, 'argv', ['microphone.py', *map(str, words)]),
                      mock.patch('sys.stdout', io.StringIO()), mock.patch('sys.stderr', io.StringIO())):
                    microphone.main()

            command('track', track, '--minutes', 0.5)
            with wave.open(str(track)) as written:
                self.assertEqual(written.getparams()[:3], (1, 2, RATE))
                self.assertGreater(written.getnframes(), 30 * RATE)
            options = ('--result', result, '--distance-cm', 100, 100)
            for sound, is_good in ((room(5, lambda _: 100), False), (room(25, lambda _: 100), True)):
                with wave.open(str(recording), 'wb') as file:
                    file.setparams((1, 2, RATE, 0, 'NONE', 'not compressed'))
                    file.writeframes(sound.tobytes())
                if is_good:
                    command('read', recording, *options)
                else:
                    with self.assertRaises(SystemExit):
                        command('read', recording, *options)
                self.assertEqual(result.exists(), is_good)
                self.assertEqual(recording.exists(), not is_good)


class Limits(unittest.TestCase):
    @staticmethod
    def judge(difference, *, due=3600, minutes=60, unsure=0.5):
        found = [(number / 60, difference(number)) for number in range(3600)]
        return limits.judge(found, due, minutes, unsure)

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
            ('never', 'broken', self.judge(lambda number: 16 if number == 9 else 0)),
            ('never', 'undecided', self.judge(lambda number: 14.8 if number == 9 else 0)),
            ('drift', 'broken', self.judge(lambda number: number / 3600 * 2)),
            ('floor', 'broken', self.judge(lambda _: 0, due=4000)),
            ('long_enough', False, self.judge(lambda _: 0, minutes=59)),
        ):
            self.assertEqual(result[name], word)
            self.assertFalse(result['may_be_published'], name)


if __name__ == '__main__':
    unittest.main()
