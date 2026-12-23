# SPDX-License-Identifier: Apache-2.0
"""Everything here is made up: no sound card, network or speaker program is used."""

import io
import json
import tempfile
import unittest
import wave
from pathlib import Path
from unittest import mock

import clicks
import compare
import loopback
import run_speakers

HZ = 250
STEP = clicks.RATE // HZ
FIRST_TICK = 4_300_000_000


class Card:
    """One capture as `loopback_jiffies_timer_pos_update` in Linux 6.12 moves it."""

    def __init__(self, start, shift=loopback.NO_SHIFT, period=4800):
        self.start, self.shift = start, shift
        self.tick, self.irq, self.frames = start, 0, 0
        size = period * loopback.FRAME_BYTES
        self.period = shift * size * HZ // loopback.NO_SHIFT
        self.log = [(start, 0)]

    def bytes(self, value):
        moved = loopback.NO_SHIFT * value // (HZ * self.shift)
        return moved - moved % loopback.FRAME_BYTES

    def update(self, tick):
        before = self.bytes(self.irq)
        self.irq += (tick - self.tick) * clicks.RATE * loopback.FRAME_BYTES
        self.frames += (self.bytes(self.irq) - before) // loopback.FRAME_BYTES
        self.irq %= self.period
        self.tick = tick
        self.log.append((tick, self.frames))

    def frame_at(self, time):
        """The first frame that this card handles at or after `time`."""
        tick, rest = divmod(time, STEP)
        for (earlier, frames), (_, later) in zip(self.log, self.log[1:]):
            if earlier == tick:
                return frames + round(rest * (later - frames) / STEP)
        raise AssertionError('not recorded')


class Run:
    """Two captures, and clicks that each speaker plays at a chosen moment."""

    def __init__(self, seconds=8, starts=(0, 0), shifts=(100000, 100000), every=25, tolerance=15):
        self.cards = [Card(FIRST_TICK + start, shift) for start, shift in zip(starts, shifts)]
        self.end = FIRST_TICK + seconds * HZ
        self.readings = []
        for tick in range(FIRST_TICK + max(starts) + 1, self.end + HZ):
            for card in self.cards:
                for missed in range(card.tick + 1, tick + 1):
                    card.update(missed)
            if (tick - FIRST_TICK) % every == 0:
                self.readings.append({'tick': tick, 'cards': [
                    [card.frames, card.tick, card.shift] for card in self.cards]})
        self.record = {
            'plan': {'tolerance_ms': tolerance, 'recovery_clicks': 3}, 'machine': {},
            'clicks': (seconds * clicks.RATE - clicks.RATE) // clicks.SPACING,
            'phases': [{'phase': 'steady', 'tick': FIRST_TICK + max(starts) + 1}],
            'end_tick': self.end}
        self.audio = [bytearray((card.frames + clicks.CODE) * 4) for card in self.cards]

    def due(self, number):
        return FIRST_TICK * STEP + clicks.RATE + number * clicks.SPACING

    def play(self, late=lambda speaker, number: 0):
        """`late` gives frames after the due time, or None for no click."""
        for number in range(self.record['clicks']):
            for speaker, card in enumerate(self.cards):
                frames = late(speaker, number)
                if frames is None or self.due(number) + frames >= self.end * STEP:
                    continue
                first = card.frame_at(self.due(number) + frames) * 4
                sound = clicks.click(number).tobytes()
                self.audio[speaker][first:first + len(sound)] = sound
        return self

    def compare(self):
        return compare.compare(self.record, self.readings, [io.BytesIO(audio) for audio in self.audio])


def cable_text(cards, tick):
    """What the driver prints. The playing side must never be mistaken for the capture."""
    text = ''
    for subdevice, (position, last) in enumerate(cards):
        text += (f'Cable 0 substream {subdevice}:\n  valid: 3\n  running: 3\n  pause: 0\n'
                 f'  Playback\n    buffer_size:\t4096\n    buffer_pos:\t\t64\n'
                 f'    rate_shift:\t\t100000\n    last_jiffies:\t1 ({tick})\n'
                 f'  Capture\n    buffer_size:\t768000\n    buffer_pos:\t\t{position * 4}\n'
                 f'    silent_size:\t0\n    bytes_per_sec:\t192000\n    rate_shift:\t\t100000\n'
                 f'    last_jiffies:\t{last} ({tick})\n    timer_expires:\t0\n')
    return text + 'Cable 0 substream 2:\n  inactive\n'


class ClickTests(unittest.TestCase):
    def test_track_round_trip_and_silent_ends(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder, 'track.wav')
            clicks.write_track(path, 5)
            with wave.open(str(path)) as track:
                self.assertEqual(track.getparams()[:3], (2, 2, 48000))
                audio = track.readframes(track.getnframes())
        self.assertEqual(list(clicks.find(io.BytesIO(audio))),
                         [(clicks.LEAD_IN + n * clicks.SPACING, n) for n in range(5)])
        self.assertFalse(any(audio[:clicks.LEAD_IN * 4]))
        self.assertFalse(any(audio[-clicks.TAIL * 4:]))

    def test_every_number_differs_and_a_wrong_bit_is_noticed(self):
        self.assertEqual(len({clicks.word(n) for n in range(clicks.MAX_CLICKS)}), clicks.MAX_CLICKS)
        for number in (0, 1, 777, 65535):
            self.assertEqual(clicks.decode(clicks.click(number), 0), number)
            for bit in range(clicks.BITS):
                sound = clicks.click(number)
                middle = (bit * clicks.BIT + clicks.BIT // 2) * 2 + 1
                sound[middle] *= -1
                self.assertIsNone(clicks.decode(sound, 0))
                sound[middle] = 0  # Silence is never a valid bit, whatever the checksum.
                self.assertIsNone(clicks.decode(sound, 0))

    def test_a_click_across_two_blocks_and_one_cut_off(self):
        for first in (clicks.RATE - clicks.CODE, clicks.RATE - 5, clicks.RATE):
            audio = bytes(first * 4) + clicks.click(9).tobytes() + bytes(clicks.RATE * 4)
            self.assertEqual(list(clicks.find(io.BytesIO(audio))), [(first, 9)])
        cut = bytes(400) + clicks.click(9).tobytes()[:clicks.CODE * 2]
        self.assertEqual(list(clicks.find(io.BytesIO(cut))), [(100, None)])

    def test_a_click_read_between_the_samples_still_counts(self):
        for part in (0.25, 0.5, 0.75):
            sound = clicks.click(1234)
            old = [0, 0, *sound, 0, 0]
            moved = [round(old[i] * part + old[i + 2] * (1 - part)) for i in range(len(sound) + 2)]
            stream = io.BytesIO(b''.join(value.to_bytes(2, 'little', signed=True) for value in moved))
            [(frame, number)] = clicks.find(stream)
            self.assertEqual(number, 1234)
            self.assertLessEqual(frame, 1)


class TimeBaseTests(unittest.TestCase):
    def test_reads_the_capture_side_and_unwraps_the_position(self):
        with tempfile.TemporaryDirectory() as folder:
            for subdevice, pointer in enumerate((1_920_100, 191_900)):
                status = Path(folder, f'pcm1c/sub{subdevice}/status')
                status.parent.mkdir(parents=True)
                status.write_text(f'state: RUNNING\nhw_ptr      : {pointer}\nappl_ptr    : 7\n')
            # The second one began its buffer again after its status was read.
            cable = Path(folder, 'cable#0')
            cable.write_text(cable_text([(292, 900), (92, 901)], 905))
            self.assertEqual(loopback.sample((0, 1), Path(folder)), {
                'tick': 905, 'cards': [[1_920_292, 900, 100000], [192_092, 901, 100000]]})
            cable.write_text(cable_text([(292, 900)], 905))
            self.assertIsNone(loopback.sample((0, 1), Path(folder)))

    def test_a_reading_that_changes_meanwhile_is_not_used(self):
        texts = [cable_text([(192 * n, 900 + n)], 910) for n in range(10)]
        with mock.patch.object(Path, 'read_text', side_effect=[
                text for n in range(5) for text in ('hw_ptr : 0', texts[2 * n], texts[2 * n + 1])]):
            self.assertIsNone(loopback.sample((0,), Path('/none')))

    def test_refuses_another_timer(self):
        with self.assertRaisesRegex(ValueError, 'timer_source'):
            loopback.captures(cable_text([(0, 1)], 2).replace('last_jiffies', 'x'))

    def test_a_hole_or_a_changed_speed_is_refused(self):
        run = Run(seconds=2)
        run.readings[-1]['cards'][1][0] -= STEP
        with self.assertRaisesRegex(ValueError, 'lost frames'):
            loopback.time_base(run.readings)
        run = Run(seconds=2)
        run.readings[-1]['cards'][1][2] = 100010
        with self.assertRaisesRegex(ValueError, 'speed of a card'):
            loopback.time_base(run.readings)
        run = Run(seconds=2, shifts=(100000, 100010))
        for reading in run.readings[-3:]:
            reading['cards'][1][0] -= 4800
        with self.assertRaisesRegex(ValueError, 'lost frames'):
            loopback.time_base(run.readings)

    def test_error_of_a_card_at_another_speed_stays_below_the_stated_one(self):
        for shift in (99000, 99900, 99990, 100010, 100500, 101000):
            run = Run(seconds=8, shifts=(100000, shift), every=60)
            _, (_, card) = loopback.time_base(run.readings)
            for tick, frames in run.cards[1].log:
                if (at := card.time(frames)) is not None:
                    self.assertLessEqual(abs(at - tick * STEP), card.error)

    def test_a_long_time_without_reading_is_unknown_and_not_guessed(self):
        run = Run(seconds=8, shifts=(100000, 100010))
        del run.readings[10:20]
        _, (_, card) = loopback.time_base(run.readings)
        begin, end = (run.readings[i]['cards'][1][0] for i in (9, 10))
        self.assertIsNone(card.time((begin + end) // 2))
        self.assertIsNotNone(card.time(begin - 1))


class CompareTests(unittest.TestCase):
    def test_known_offset_with_unequal_starts(self):
        for starts in ((0, 0), (0, 137), (91, 3)):
            for offset in (0, 480, -480):
                run = Run(starts=starts).play(lambda speaker, _: speaker * offset + 500)
                steady = run.compare()['phases']['steady']
                self.assertGreater(steady['on_both'], 10)
                self.assertEqual(steady['on_both'], steady['clicks'])
                self.assertEqual(steady['signed_ms'], [offset / 48, offset / 48])
                self.assertEqual(set(steady['difference_ms'].values()), {abs(offset) / 48})
                self.assertEqual(steady['surely_within_tolerance'], steady['clicks'])

    def test_late_by_whole_intervals_is_not_in_sync(self):
        run = Run().play(lambda speaker, _: speaker * 2 * clicks.SPACING)
        steady = run.compare()['phases']['steady']
        self.assertGreater(steady['on_both'], 5)
        self.assertEqual(steady['difference_ms']['p50'], round(2 * clicks.SPACING / 48, 1))
        self.assertEqual(steady['surely_outside_tolerance'], steady['on_both'])

    def test_missing_and_damaged_clicks_are_counted_and_never_zero(self):
        run = Run().play(lambda speaker, number: None if (speaker, number) in ((1, 3), (0, 6), (1, 6)) else 0)
        middle = run.cards[0].frame_at(run.due(8)) * 4 + 800
        run.audio[0][middle:middle + 400] = bytes(400)
        steady = run.compare()['phases']['steady']
        self.assertEqual(steady['clicks'] - steady['on_both'], 3)
        self.assertEqual(steady['speakers']['speaker_1']['missing'], 2)
        self.assertEqual(steady['speakers']['speaker_0']['missing'], 2)
        self.assertEqual(steady['speakers']['speaker_0']['damaged'], 1)
        self.assertEqual(steady['speakers']['speaker_1']['damaged'], 0)

    def test_result_near_the_tolerance_is_undecided(self):
        # 15 ms are 720 frames, and the method cannot tell 194 of them.
        for offset, answer in ((526, 'surely_within_tolerance'), (527, 'undecided'),
                               (914, 'undecided'), (915, 'surely_outside_tolerance')):
            steady = Run().play(lambda speaker, _: speaker * offset).compare()['phases']['steady']
            self.assertEqual(steady[answer], steady['on_both'], offset)

    def test_a_tolerance_finer_than_the_method_is_refused(self):
        with self.assertRaisesRegex(ValueError, 'smaller than the uncertainty'):
            Run(tolerance=4).play().compare()
        self.assertEqual(Run(tolerance=5).play().compare()['uncertainty_ms'], 4.1)

    def test_a_drifting_card_shows_its_drift_and_a_corrected_one_does_not(self):
        # 100500 is 0.5 % slow. Uncorrected, each click comes later by that much.
        def late(speaker, number):
            return speaker * round((clicks.RATE + number * clicks.SPACING) * 0.005)

        run = Run(seconds=20, shifts=(100000, 100500))
        report = run.play(late).compare()
        [drift] = report['drift']
        self.assertAlmostEqual(drift['ppm'], 5000, delta=100)
        self.assertLess(drift['uncertainty_ppm'], 1000)
        self.assertGreater(report['uncertainty_ms'], 4.1)
        steady = Run(seconds=20, shifts=(100000, 100500)).play().compare()
        self.assertLess(steady['phases']['steady']['difference_ms']['max'], 0.3)
        self.assertLess(abs(steady['drift'][0]['ppm']), 50)

    def test_phases_and_the_time_until_in_sync_again(self):
        run = Run(seconds=16)
        begin = FIRST_TICK + 8 * HZ
        run.record['phases'].append({'phase': 'restart', 'tick': begin})

        def late(speaker, number):
            since = run.due(number) - begin * STEP
            if speaker == 0 or since < 0:
                return 0
            return None if since < 2 * clicks.RATE else 0

        report = run.play(late).compare()
        self.assertEqual(report['phases']['steady']['on_both'], report['phases']['steady']['clicks'])
        self.assertEqual(report['phases']['restart']['speakers']['speaker_1']['missing'], 4)
        [_, restart] = report['recovery']
        self.assertEqual((restart['after'], restart['status']), ('restart', 'recovered'))
        self.assertTrue(2 <= restart['seconds'] < 2.6)

    def test_silence_gives_no_result(self):
        with self.assertRaisesRegex(ValueError, 'no click'):
            Run().compare()

    def test_an_unfinished_or_short_recording_is_refused(self):
        run = Run(seconds=3).play()
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name)
            lines = ''.join(json.dumps(reading) + '\n' for reading in run.readings)
            (folder / 'readings.jsonl').write_text(lines)
            for index, audio in enumerate(run.audio):
                (folder / f'card-{index}.raw').write_bytes(audio)
            (folder / 'run.json').write_text(json.dumps(run.record))
            self.assertEqual(compare.load(folder)[1], run.readings)
            (folder / 'card-1.raw').write_bytes(run.audio[1][:clicks.RATE * 4])
            with self.assertRaisesRegex(ValueError, 'shorter'):
                compare.load(folder)
            (folder / 'run.json').write_text(json.dumps({**run.record, 'end_tick': None}))
            with self.assertRaisesRegex(ValueError, 'did not finish'):
                compare.load(folder)


class PlanTests(unittest.TestCase):
    def test_plans_in_the_repository_are_valid(self):
        plans = sorted(Path(__file__).with_name('plans').glob('*.json'))
        self.assertEqual([plan.stem for plan in plans], ['full', 'off-speed', 'start'])
        for path in plans:
            plan = json.loads(path.read_text(encoding='utf-8'))
            run_speakers.check_plan(plan)
            clicks.count_for(sum(step['seconds'] for step in plan['steps']) + 30)

    def test_a_plan_must_state_its_tolerance_and_nothing_unknown(self):
        good = {'tolerance_ms': 15, 'recovery_clicks': 4, 'rate_shift': [100000, 100010],
                'steps': [{'phase': 'a', 'seconds': 1}]}
        run_speakers.check_plan(good)
        without = {key: value for key, value in good.items() if key != 'tolerance_ms'}
        step = good['steps'][0]
        for bad in (without, {**good, 'more': 1}, {**good, 'tolerance_ms': True},
                    {**good, 'rate_shift': [100010, 100010]}, {**good, 'steps': []},
                    {**good, 'steps': [step, step]}, {**good, 'steps': [{**step, 'loss': 5}]},
                    {**good, 'steps': [{**step, 'restart': 2}]}):
            with self.assertRaisesRegex(ValueError, 'plan'):
                run_speakers.check_plan(bad)


if __name__ == '__main__':
    unittest.main()
