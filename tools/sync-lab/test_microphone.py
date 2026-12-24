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
AFTER = 20


def room(seconds, second_ms, *, joins=ALONE, stops=None, start=700, levels=(0.3, 0.2),
         echoes=((), ()), louder=None, noise=40, ppm=0, lost=(), seed=1):
    """What a microphone hears. `second_ms(number)` is by how much the second speaker is late,
    with its correction and its longer way. `echoes` has for each speaker (delay in ms, part of
    its direct sound, from which second on). `louder`: from which second on the first speaker plays
    how much louder. `ppm`: how much faster the recorder runs. The second one stops 20 s before
    `seconds`. Then 20 s more follow, in which the first one plays alone."""
    stops = seconds - 20 if stops is None else stops
    seconds += AFTER if seconds > ALONE else 0
    generator = random.Random(seed)
    # The same two seconds of noise again and again: that is much faster to make.
    sound = array('h', (round(generator.gauss(0, noise)) for _ in range(2 * RATE)))
    sound = (sound * (seconds // 2 + 1))[:seconds * RATE]
    shape = microphone.chirp()
    for number, mark in enumerate(microphone.places(seconds * 2)):
        for speaker, level in enumerate(levels):
            if (speaker, number) in lost or speaker and not joins * RATE <= mark < stops * RATE:
                continue
            if louder and not speaker and mark >= louder[0] * RATE:
                level *= louder[1]
            late = second_ms(number) * RATE / 1000 if speaker else 0
            for way, part, *when in ((0, 1.0), *echoes[speaker]):
                since, until = (*when, 0, math.inf)[:2] if len(when) != 1 else (when[0], math.inf)
                if not since * RATE <= mark < until * RATE:
                    continue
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


def run(sound, distances=(100, 100)):
    # Until just before the chirps that are kept whole, and then the second one stops.
    minutes = (len(sound) / RATE - AFTER - 20 - ALONE - 2 - 13) / 60
    found = microphone.measure(io.BytesIO(sound.tobytes()), 200, minutes)
    return microphone.evaluate(found[0], distances, 3, 20, *found[1:])


class Microphone(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # Many of these recordings begin with the same sound. Working it out is most of the time.
        work, known = microphone.Filtered.filter, {}

        def filtered(self, one, two):
            key = one.tobytes(), two.tobytes()
            if key not in known:
                known[key] = array('d', work(self, one, two))
            return known[key]

        patch = mock.patch.object(microphone.Filtered, 'filter', filtered)
        patch.start()
        cls.addClassCleanup(patch.stop)

    def check(self, result, late, within=0.1):
        found = result['difference_ms_where_both_were_heard']
        self.assertTrue(result['second_speaker_proved_by_its_stop'])
        self.assertGreater(result['due'], 8)
        self.assertEqual(result['heard_from_both'], result['due'])
        self.assertAlmostEqual(found['middle'], late, delta=within)
        self.assertLess(found['largest'], abs(late) + 0.4)

    def refuse(self, sound, words='was not heard'):
        """Either there is no result, or it says that nothing is proved."""
        try:
            result = run(sound)
        except ValueError as exc:
            self.assertRegex(str(exc), words)
            return
        self.assertFalse(result['second_speaker_proved_by_its_stop'])
        self.assertNotIn('kept', result['limits'].values())
        self.assertFalse(result['limits']['may_be_published'])

    def test_finds_a_known_difference_in_noise(self):
        for late in (0.5, -3, 14):
            self.check(run(room(68, lambda _: 100 + late)), late)

    def test_an_echo_of_one_speaker_louder_than_its_sound_changes_nothing(self):
        for part in (1.4, 4):
            for echoes in ((((9, part),), ()), ((), ((9, part),))):
                result = run(room(68, lambda _: 102, levels=(0.15, 0.15), echoes=echoes))
                self.check(result, 2, 0.2)

    def test_reverberation_and_another_clock_are_no_trouble(self):
        for strength in (0.1, 0.25):
            echoes = (reverberation(strength), reverberation(strength, seed=9))
            result = run(room(68, lambda _: 101, levels=(0.25, 0.25), echoes=echoes, ppm=150))
            self.check(result, 1, 0.2)

    def test_the_way_through_the_air_is_taken_out(self):
        # 3.434 m more at 20 degrees are 10 ms.
        result = run(room(68, lambda _: 110), (100, 443.4))
        self.check(result, 0)
        self.assertAlmostEqual(result['way_taken_out_ms'], 10, delta=0.01)

    def test_lost_chirps_are_counted_and_never_hidden(self):
        lost = {(0, 34), (1, 36), (1, 37), (0, 40), (1, 40)}
        result = run(room(80, lambda _: 101, lost=lost))
        self.assertEqual(result['not_heard'], [2, 3])
        self.assertEqual(result['due'] - result['heard_from_both'], 4)
        self.assertNotEqual(result['limits']['never'], 'kept')

    def test_what_was_left_out_while_joining_is_named(self):
        result = run(room(80, lambda number: 100 if number % 5 or number > 36 else 600))
        self.assertGreater(result['left_out_while_joining'], 3)

    def test_a_jump_is_seen_or_counted_as_not_heard(self):
        near = run(room(80, lambda number: 100 if number < 38 else 108))
        self.assertAlmostEqual(near['difference_ms_where_both_were_heard']['largest'], 8, delta=0.3)
        far = run(room(80, lambda number: 100 if number < 38 else 700))
        self.assertGreater(far['not_heard'][1], 4)
        self.assertNotEqual(far['limits']['never'], 'kept')
        self.assertEqual(far['limits']['floor'], 'broken')

    def test_says_what_is_wrong_instead_of_a_number(self):
        for name, sound, words in (
            ('silence', room(30, lambda _: 100, levels=(0, 0)), 'no speaker'),
            ('no second one', room(68, lambda _: 100, levels=(0.3, 0)), 'was not heard'),
            # A whole chirp late, or without its correction.
            ('far off', room(68, lambda _: 1100), 'was not heard'),
            ('both from the start', room(68, lambda _: 100, joins=0), 'play alone'),
            # The speaker with the correction plays alone first. Then the other one is early.
            ('swapped', room(68, lambda _: -100), 'was not heard'),
            # One speaker, and the same again 100 ms later: in software, or an echo.
            ('double', room(68, lambda _: 0, levels=(0.3, 0), echoes=(((100, 0.5),), ())),
             'play alone'),
            ('short', room(5, lambda _: 100), 'too short'),
        ):
            with self.subTest(name), self.assertRaisesRegex(ValueError, words):
                run(sound)

    def test_something_else_than_the_second_speaker_is_never_kept(self):
        one = (0.3, 0)
        for name, sound in (
            ('a double that begins late', room(68, lambda _: 0, levels=one,
                                               echoes=(((100, 0.5, 25),), ()))),
            ('the first one louder', room(68, lambda _: 0, levels=(0.1, 0), louder=(25, 4),
                                          echoes=(((101, 0.1),), ()))),
            ('its echo grows', room(68, lambda _: 0, levels=one,
                                    echoes=(((100, 0.05), (100, 0.4, 25)), ()))),
            ('its echo moves a little', room(68, lambda _: 0, levels=one,
                                             echoes=(((100, 0.2, 0), (100.06, 0.1, 25)), ()))),
            # The second one is there, but 20 ms late, and an echo takes its place.
            ('hidden behind an echo', room(68, lambda _: 120, levels=(0.3, 0.05),
                                           echoes=(((100, 0.05), (100, 0.4, 25)), ()))),
            ('does not stop', room(68, lambda _: 100, stops=88)),
        ):
            with self.subTest(name):
                self.refuse(sound)

    def test_an_echo_of_the_second_speaker_is_not_taken_for_it(self):
        for name, way, second, part, after_ms in (
            ('60 ms early', 40, 0.3, 0.05, 60),
            ('50 ms early', 50, 0.3, 0.05, 50),
            ('just behind the first one', 0.6, 0.3, 0.3, 99.4),
            ('110 ms early', -10, 0.3, 0.3, 110),
            ('110 ms early, seen from itself', -10, 0.3, 0.3, 100),
            ('160 ms early', -60, 0.3, 0.3, 160),
            ('500 ms early', -400, 0.3, 0.3, 500),
            ('quieter', 40, 0.06, 0.6, 60),
            ('under the first one', 7 / 48, 0.3, 0.3, 100),
            ('partly under it', 0.3, 0.1, 0.9, 100),
            # The correction was forgotten: both sound together.
            ('without its correction', 0, 0.3, 0.3, 100),
        ):
            with self.subTest(name):
                echoes = ((), ((after_ms, part),))
                self.refuse(room(68, lambda _: way, levels=(0.3, second), echoes=echoes))

    def test_what_was_wrong_before_the_stop_is_not_proved_by_it(self):
        # Right only in the last seconds, and before that only its echo was in place. Each time
        # another rule must see it.
        for name, way, part in (('something earlier', 40, 1), ('under the first one', 0.15, 1),
                                ('another loudness', -650, 0.1)):
            with self.subTest(name):
                sound = room(90, lambda number: way if number < 50 else 100, stops=70,
                             echoes=((), ((100 - way, part, 0, 53), (100 - way, 0, 53))))
                try:
                    result = run(sound)
                except ValueError as exc:
                    self.assertIn('was not heard', str(exc))
                    continue
                self.assertFalse(result['limits']['may_be_published'])
                if result['second_speaker_proved_by_its_stop']:
                    self.assertGreater(result['not_heard'][1], 5)

    def test_a_clock_between_the_frames_and_less_noise_after_the_stop_are_no_trouble(self):
        sound = room(68, lambda number: 100.3 + number / 500, noise=40, ppm=-137)
        generator = random.Random(8)
        for at in range(48 * RATE):
            sound[at] += round(generator.gauss(0, 200))
        self.check(run(sound), 0.35, 0.3)

    def test_a_few_wrong_chirps_in_a_minute_are_not_hidden_by_the_others(self):
        # For six chirps the correction is gone, and an echo of the second speaker takes its place.
        sound = room(90, lambda number: 0.15 if 34 <= number < 40 else 100,
                     levels=(0.3, 0.3), echoes=((), ((99.85, 0.9, 34.5, 42.2),)))
        result = run(sound)
        self.assertGreater(result['not_heard'][1], 4)
        self.assertNotEqual(result['limits']['never'], 'kept')

    def test_a_quiet_second_speaker_under_the_first_one_gets_no_proof(self):
        # Only its echo is in place, in the first part or just before the stop.
        for name, way, times in (('early', lambda number: 0.15 if number < 50 else 100, (0, 53.5)),
                                 ('late', lambda number: 100 if number < 56 else 0.15, (58, 70))):
            with self.subTest(name):
                self.refuse(room(90, way, levels=(0.3, 0.12), echoes=((), ((99.85, 2, *times),))))

    def test_a_fan_that_starts_costs_no_proof(self):
        sound = room(90, lambda _: 100.4)
        generator = random.Random(9)
        for at in range(40 * RATE, len(sound)):
            sound[at] += round(generator.gauss(0, 200))
        self.assertTrue(run(sound)['second_speaker_proved_by_its_stop'])

    def test_only_a_real_stop_proves_anything(self):
        # Until second 48 as if the second one were there, and then something else than a stop.
        two = (0.3, 0.3)
        for name, sound in (
            ('a double that becomes quieter', room(68, lambda _: 0, levels=(0.3, 0),
                echoes=(((100, 0.5, 24, 48), (100, 0.125, 48)), ()))),
            ('turned down', room(68, lambda _: 100, levels=two, stops=48, echoes=(
                ((100, 0.25, 48),), ()))),
            ('the first one turned up', room(68, lambda _: 100, stops=88, louder=(48, 4),
                                             levels=(0.1, 0.1))),
            ('jumps', room(68, lambda _: 100, stops=48, echoes=(((105, 1, 48),), ()))),
            ('the first one stops', room(68, lambda _: 100, stops=88, louder=(48, 0))),
        ):
            with self.subTest(name):
                self.refuse(sound)

    def test_a_first_sound_that_is_not_sure_is_not_heard(self):
        # Its own echo is 7 times louder, 9 ms later. That must not be taken for the speaker.
        sound = room(68, lambda _: 91, levels=(0.3, 0.05), echoes=((), ((9, 7),)))
        self.refuse(sound)

    def test_the_first_speaker_is_compared_without_the_noise_and_within_its_limits(self):
        tones = len(microphone.TONES)

        def rows(level, noise=0.0):
            return [([level + noise] * tones, [noise] * tones)] * 9

        after = microphone.middle(rows(100.0))
        for level, noise, is_alone in ((100, 0, True), (100, 400, True), (140, 0, True),
                                       (160, 0, False), (60, 0, False)):
            self.assertEqual(microphone.is_alone(rows(level, noise), after), is_alone, (level, noise))
        # One frequency is enough, wherever the two chirps lie.
        row, hiss = rows(100.0)[0]
        self.assertFalse(microphone.is_alone([([200.0, *row[1:]], hiss)] * 9, after))

    def test_only_what_the_first_speaker_never_made_counts_as_vanished(self):
        wide = len(microphone.WIDE)

        def around(**heard):
            piece = [20.0] * wide
            for ms, level in {'first': (0, 10000), **heard}.values():
                piece[ms * RATE // 1000 - microphone.WIDE.start] = float(level)
            return microphone.Around([piece] * 5)

        alone, most = around(), [0.0] * wide
        both = around(second=(100, 6000), echo=(30, 1000))

        def proves(after, most=most):
            return microphone.is_second_speaker(alone, most, both, after, 100 * RATE // 1000, 0.6)

        # The echo at 30 ms is gone too. Only if the first one made it before, that says nothing.
        self.assertFalse(proves(around()))
        known = list(most)
        for at in range(31 * RATE // 1000 - 100, 31 * RATE // 1000):
            known[at - microphone.WIDE.start] = 0.1
        self.assertTrue(proves(around(), known))
        self.assertFalse(proves(around(left=(100, 1500)), known), 'only turned down')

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

    def test_a_recorder_that_ends_ends_the_waiting_too(self):
        stream = microphone.Waiting(io.BytesIO(bytes(10)))
        self.assertEqual(stream.read(1), bytes(10))
        for _ in range(3):
            self.assertEqual(stream.read(1), b'')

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
            for wrong in (('--distance-cm', 0, 100), ('--distance-cm', 100, 100, '--celsius', 200),
                          ('--distance-cm', 100, 100, '--minutes', 0),
                          ('--distance-cm', 100, 100, '--result', folder / 'none' / 'result')):
                # Before it even looks for the recording, or records for an hour.
                with (mock.patch.object(microphone, 'mono') as opened, self.assertRaises(SystemExit)):
                    command('read', recording, '--result', result, *wrong)
                opened.assert_not_called()
            options = ('--result', result, '--distance-cm', 100, 100, '--minutes', 0.1)
            record(room(5, lambda _: 100))
            with self.assertRaises(SystemExit):
                command('read', recording, *options)
            self.assertTrue(recording.exists() and not result.exists())
            record(room(68, lambda _: 100))
            with (mock.patch.object(microphone, 'write_result', side_effect=OSError('disk full')),
                  self.assertRaises(SystemExit)):
                command('read', recording, *options)
            self.assertTrue(recording.exists() and not result.exists())
            command('read', recording, *options)
            self.assertTrue(result.exists() and not recording.exists())


class Limits(unittest.TestCase):
    @staticmethod
    def judge(difference, *, count=3661, unsure=0.4, unsure_drift=0.3, is_proved=True):
        clicks = [(number / 60, difference(number)) for number in range(count)]
        return limits.judge(clicks, unsure, unsure_drift, is_proved)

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
            ('floor', 'undecided', self.judge(lambda _: 0, is_proved=False)),
        ):
            self.assertEqual(result[name], word, name)
            self.assertFalse(result['may_be_published'], name)


if __name__ == '__main__':
    unittest.main()
