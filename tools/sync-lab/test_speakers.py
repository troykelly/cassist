# SPDX-License-Identifier: Apache-2.0
"""Everything here is made up: no sound card, network or speaker program is used."""

import hashlib
import io
import json
import math
import random
import signal
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest
import wave
from pathlib import Path
from unittest import mock

import clicks
import compare
import loopback
import network
import predict
import run_speakers
import words

HZ = 250
STEP = clicks.RATE // HZ
FIRST_TICK = 4_300_000_000


# Printed by Linux 6.12.122 while one aplay and one arecord used subdevice 0.
REAL_CABLE = """Cable 0 substream 0:
  valid: 3
  running: 3
  pause: 0
  Playback
    buffer_size:\t38400
    buffer_pos:\t\t768
    silent_size:\t0
    period_size:\t9600
    bytes_per_sec:\t192000
    sample_align:\t4
    rate_shift:\t\t100000
    update_pending:\t0
    irq_pos:\t\t192000
    period_frac:\t2400000
    last_jiffies:\t4295394533 (4295394533)
    timer_expires:\t4295394545
  Capture
    buffer_size:\t96000
    buffer_pos:\t\t39168
    silent_size:\t0
    period_size:\t24000
    bytes_per_sec:\t192000
    sample_align:\t4
    rate_shift:\t\t100000
    update_pending:\t0
    irq_pos:\t\t3792000
    period_frac:\t6000000
    last_jiffies:\t4295394533 (4295394533)
    timer_expires:\t4295394545
Cable 0 substream 1:
  inactive
"""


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
            'plan': {'tolerance_ms': tolerance, 'recovery_clicks': 3, 'steps': [{'phase': 'steady'}]}, 'machine': {},
            'clicks': (seconds * clicks.RATE - clicks.RATE) // clicks.SPACING,
            'phases': [{'phase': 'steady', 'tick': FIRST_TICK + max(starts) + 1}],
            'end_tick': self.end, 'finished': True, 'clean_up_complete': True}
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


def measured(phase):
    return phase['clicks'] - phase['not_measured']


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

    def test_a_click_on_the_curve_of_the_speaker_still_counts(self):
        def between(a, b, c, d, part):  # As in `speaker/speed.rs`.
            return b + 0.5 * part * (c - a + part * (2 * a - 5 * b + 4 * c - d + part * (3 * (b - c) + d - a)))

        for number in (0, 0x5555, 65535):
            old = [0] * 20 + clicks.click(number).tolist() + [0] * 20
            for step in range(20):
                moved = [round(between(*old[i - 2:i + 5:2], step / 20)) for i in range(2, len(old) - 4)]
                stream = io.BytesIO(b''.join(value.to_bytes(2, 'little', signed=True) for value in moved))
                [(frame, found)] = clicks.find(stream)
                self.assertEqual(found, number)
                self.assertIn(frame, (8, 9))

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
    def test_reads_what_a_real_driver_printed(self):
        tick = 4295394533
        self.assertEqual(loopback.captures(REAL_CABLE), {0: {
            'position': 9792, 'buffer': 24000, 'shift': 100000, 'tick': tick, 'now': tick}})
        # The model of the driver in this file gives the same numbers after 51 ticks.
        card = Card(tick - 51, period=6000)
        for later in range(tick - 50, tick + 1):
            card.update(later)
        self.assertEqual((card.frames, card.irq, card.period), (9792, 3792000, 6000000))
        nothing = 'Cable 0 substream 0:\n  inactive\nCable 0 substream 1:\n  inactive\n'
        self.assertEqual(loopback.captures(nothing), {})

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

    def test_a_reading_that_took_too_long_is_not_used(self):
        text = cable_text([(192, 901)], 910)
        for took, used in ((200_000_000, True), (200_000_001, False)):
            with mock.patch.object(Path, 'read_text', side_effect=['hw_ptr : 0', text, text] * 5), \
                    mock.patch.object(loopback.time, 'monotonic_ns', side_effect=[0, took] * 5):
                self.assertEqual(loopback.sample((0,), Path('/none')) is not None, used)

    def test_only_a_capture_that_runs_counts(self):
        for running, pause, counts in ((1, 0, False), (2, 0, True), (3, 0, True),
                                       (3, 1, True), (3, 2, False), (0, 0, False)):
            text = cable_text([(192, 901)], 910)
            text = text.replace('running: 3', f'running: {running}').replace('pause: 0', f'pause: {pause}')
            self.assertEqual(bool(loopback.captures(text)), counts, (running, pause))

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
                self.assertGreater(measured(steady), 10)
                self.assertEqual(measured(steady), steady['clicks'])
                self.assertEqual(steady['signed_ms'], [offset / 48, offset / 48])
                self.assertEqual(set(steady['difference_ms'].values()), {abs(offset) / 48})
                self.assertEqual(steady['surely_within_tolerance'], steady['clicks'])

    def test_late_by_whole_intervals_is_not_in_sync(self):
        run = Run().play(lambda speaker, _: speaker * 2 * clicks.SPACING)
        steady = run.compare()['phases']['steady']
        self.assertGreater(measured(steady), 5)
        self.assertEqual(steady['difference_ms']['p50'], round(2 * clicks.SPACING / 48, 1))
        self.assertEqual(steady['surely_outside_tolerance'], measured(steady))

    def test_missing_and_damaged_clicks_are_counted_and_never_zero(self):
        run = Run().play(lambda speaker, number: None if (speaker, number) in ((1, 3), (0, 6), (1, 6)) else 0)
        middle = run.cards[0].frame_at(run.due(8)) * 4 + 800
        run.audio[0][middle:middle + 400] = bytes(400)
        steady = run.compare()['phases']['steady']
        self.assertEqual(steady['clicks'] - measured(steady), 3)
        self.assertEqual(steady['speakers']['speaker_1']['missing'], 2)
        self.assertEqual(steady['speakers']['speaker_0']['missing'], 2)
        self.assertEqual(steady['speakers']['speaker_0']['damaged'], 1)
        self.assertEqual(steady['speakers']['speaker_1']['damaged'], 0)

    def test_a_click_heard_twice_is_not_measured(self):
        run = Run().play()
        first = run.cards[0].frame_at(run.due(4)) * 4 + clicks.CODE * 8
        sound = clicks.click(4).tobytes()
        run.audio[0][first:first + len(sound)] = sound
        steady = run.compare()['phases']['steady']
        self.assertEqual(steady['speakers']['speaker_0']['ambiguous'], 1)
        self.assertEqual(steady['not_measured'], 1)

    def test_a_silent_speaker_cannot_be_overlooked(self):
        run = Run(seconds=20).play(lambda speaker, number: None if speaker and number != 5 else 0)
        report = run.compare()
        steady = report['phases']['steady']
        self.assertEqual((steady['clicks'], steady['not_measured']), (37, 36))
        self.assertEqual(steady['surely_within_tolerance'], 1)
        self.assertEqual(report['warnings'], [
            'steady: 36 of 37 clicks NOT MEASURED. The differences are only about the other 1'])
        report = Run().play(lambda speaker, _: None if speaker else 0).compare()
        self.assertIn('NOTHING MEASURED', report['warnings'][0])
        self.assertIsNone(report['phases']['steady']['difference_ms'])
        self.assertEqual(Run().play().compare()['warnings'], [])

    def test_few_clicks_give_no_high_percentiles(self):
        for count, keys in ((19, {'p50', 'max'}), (20, {'p50', 'p95', 'max'}),
                            (99, {'p50', 'p95', 'max'}), (100, {'p50', 'p95', 'p99', 'max'})):
            run = Run(seconds=52).play(lambda speaker, number: 0 if number < count else None)
            self.assertEqual(set(run.compare()['phases']['steady']['difference_ms']), keys, count)

    def test_damaged_clicks_at_an_unknown_time_are_reported(self):
        run = Run(shifts=(100000, 100010)).play()
        middle = run.cards[1].frame_at(run.due(6)) * 4 + 800
        run.audio[1][middle:middle + 400] = bytes(400)
        self.assertEqual(run.compare()['damaged_at_unknown_time'], {'speaker_0': 0, 'speaker_1': 0})
        at = (run.due(6) // STEP - FIRST_TICK) // 25
        del run.readings[at - 5:at + 5]
        report = run.compare()
        self.assertEqual(report['damaged_at_unknown_time'], {'speaker_0': 0, 'speaker_1': 1})
        self.assertIn('speaker_1: 1 damaged clicks at an unknown time', report['warnings'][-1])

    def test_the_stated_error_of_the_drift_is_the_worst_one(self):
        # No drift, but every click is wrong by the most possible, one way and then the other.
        run = Run(seconds=20)
        middle = run.record['clicks'] / 2
        run.play(lambda speaker, number: 300 + speaker * (194 if number > middle else -194))
        [drift] = run.compare()['drift']
        self.assertLessEqual(abs(drift['ppm']), drift['uncertainty_ppm'])
        self.assertGreater(abs(drift['ppm']), drift['uncertainty_ppm'] * 0.9)

    def test_result_near_the_tolerance_is_undecided(self):
        # 15 ms are 720 frames, and the method cannot tell 194 of them.
        for offset, answer in ((526, 'surely_within_tolerance'), (527, 'undecided'),
                               (914, 'undecided'), (915, 'surely_outside_tolerance')):
            steady = Run().play(lambda speaker, _: speaker * offset).compare()['phases']['steady']
            self.assertEqual(steady[answer], measured(steady), offset)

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
        run.record['plan']['steps'].append({'phase': 'restart'})

        def late(speaker, number):
            since = run.due(number) - begin * STEP
            if speaker == 0 or since < 0:
                return 0
            return None if since < 2 * clicks.RATE else 0

        report = run.play(late).compare()
        self.assertEqual(report['phases']['steady']['not_measured'], 0)
        self.assertEqual(report['phases']['restart']['speakers']['speaker_1']['missing'], 4)
        [_, restart] = report['recovery']
        self.assertEqual((restart['after'], restart['status']), ('restart', 'recovered'))
        self.assertTrue(2 <= restart['seconds'] < 2.6)
        last = restart['last_click_not_surely_in_sync']
        self.assertTrue(1.5 <= last['seconds'] < 2)
        self.assertLess(run.due(last['number']) - begin * STEP, 2 * clicks.RATE)

        # In sync, and then off again near the end: "recovered" alone would hide it.
        run.audio = [bytearray(len(audio)) for audio in run.audio]
        off = run.record['clicks'] - 2
        run.play(lambda speaker, number: 2000 if speaker and number == off else 0)
        [_, restart] = run.compare()['recovery']
        self.assertEqual(restart['status'], 'recovered')
        self.assertEqual(restart['last_click_not_surely_in_sync']['number'], off)

    @staticmethod
    def foretell(run, **expected):
        """Give the only phase a prediction that fits two speakers in sync."""
        fits = {'tolerance_ms': 15, 'signed_ms': [-1, 1], 'median_ms': [-1, 1], 'jumps': [0, 0],
                'lost_speaker_0': [0, 0], 'lost_speaker_1': [0, 0]}
        run.record.update(rules='made-up')
        run.record['plan']['predictions'] = {'made-up': {'steady': {**fits, **expected}}}
        return run

    def test_each_phase_has_its_own_tolerance(self):
        run = Run(seconds=16).play(lambda speaker, _: speaker * 300)
        run.record['phases'].append({'phase': 'hard', 'tick': FIRST_TICK + 8 * HZ})
        run.record['plan'].update(tolerance_ms=5, steps=[{'phase': 'steady'}, {'phase': 'hard'}])
        self.foretell(run)
        phases = run.record['plan']['predictions']['made-up']
        phases['steady']['tolerance_ms'] = 5
        phases['hard'] = {**phases['steady'], 'tolerance_ms': 11}
        report = run.compare()
        steady, hard = report['phases'].values()
        self.assertEqual((steady['tolerance_ms'], hard['tolerance_ms']), (5, 11))
        self.assertEqual(steady['undecided'], steady['clicks'])
        self.assertEqual(hard['surely_within_tolerance'], hard['clicks'])
        self.assertEqual([entry['status'] for entry in report['recovery']], ['not_observed', 'recovered'])
        phases['hard']['tolerance_ms'] = 4
        with self.assertRaisesRegex(ValueError, 'smaller than the uncertainty'):
            run.compare()

    def test_clicks_outside_the_tolerance_are_named_without_any_prediction(self):
        for offset, said in ((9600, '0 undecided'), (800, '0 clicks OUTSIDE 15 ms')):
            report = Run().play(lambda speaker, _: speaker * offset).compare()
            [warning] = report['warnings']
            self.assertIn(said, warning)

    def test_a_wide_tolerance_is_also_held_against_the_common_limit(self):
        run = self.foretell(Run().play(lambda speaker, _: speaker * 960), tolerance_ms=30,
                            signed_ms=[20, 20], median_ms=[20, 20])
        report = run.compare()
        steady = report['phases']['steady']
        self.assertEqual(steady['surely_within_tolerance'], steady['clicks'])
        self.assertEqual(steady['against_common_limit']['surely_outside_tolerance'], steady['clicks'])
        self.assertEqual(len(report['warnings']), 1)
        self.assertIn('OUTSIDE 15 ms', report['warnings'][0])

    def test_says_whether_a_prediction_came_true(self):
        def wrong(expected, late):
            steady = self.foretell(Run().play(late), **expected).compare()['phases']['steady']
            return {key for key, came_true in steady['as_expected'].items() if not came_true}

        def sync(speaker, number):
            return 0

        def swinging(speaker, number):  # From one end of what is allowed to the other.
            return 240 + speaker * (240 if number % 2 else -240)

        def silent(speaker, number):
            return None if speaker == 0 and number in (3, 4) else 0

        self.assertEqual(wrong({}, sync), set())
        self.assertEqual(wrong({'signed_ms': [-5, 5], 'median_ms': [-5, 5]}, swinging), {'jumps'})
        self.assertEqual(wrong({'signed_ms': [0, 7]}, lambda speaker, _: speaker * 300), {'median_ms'})
        self.assertEqual(wrong({}, lambda speaker, number: speaker * 96 * (number == 5)), {'signed_ms'})
        self.assertEqual(wrong({'lost_speaker_1': [0, 2]}, silent), {'lost_speaker_0'})
        self.assertEqual(wrong({'lost_speaker_0': [2, 2], 'lost_speaker_1': [2, 2]}, silent), {'lost_speaker_1'})
        report = self.foretell(Run().play(lambda speaker, _: speaker * 96)).compare()
        self.assertEqual(report['warnings'], [
            f'steady: {key} is {real}, but the plan foretold -1 to 1 (this method can be wrong by 4.1 ms)'
            for key, real in (('signed_ms', '[2.0, 2.0]'), ('median_ms', '2.0'))])

    def test_a_phase_must_settle_in_time(self):
        # 9 ms apart for most of a phase, and in order only at its end.
        def late(speaker, number):
            return speaker * (432 if number < 20 else 0)

        for after, came_true in ((5, False), (13, True)):
            run = self.foretell(Run(seconds=16).play(late), signed_ms=[-1, 10], median_ms=[-1, 10], jumps=[0, 1],
                                settles={'after_s': after, 'signed_ms': [-1.6, 1.8]})
            report = run.compare()
            steady = report['phases']['steady']
            self.assertIs(steady['as_expected']['settles'], came_true)
            self.assertEqual(len(report['warnings']), not came_true)
            self.assertEqual(steady['settled']['signed_ms'], [0, 0] if came_true else [0, 9])
        self.assertIn('NOT SETTLED after 5 s', self.foretell(
            Run(seconds=16).play(late), signed_ms=[-1, 10], median_ms=[-1, 10], jumps=[0, 1],
            settles={'after_s': 5, 'signed_ms': [-1.6, 1.8]}).compare()['warnings'][0])

    def test_a_slow_correction_is_no_jump(self):
        self.assertEqual(compare.jumps([0, 1.9, 3.8, 2, None, 4.4, None, None, 1.5]), 0)
        self.assertEqual(compare.jumps([None, 0, None, 9, 9, None]), 1)
        self.assertEqual(compare.jumps([0, 2.1, 0, 0]), 2)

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
            (folder / 'card-1.raw').write_bytes(run.audio[1])
            for wrong, message in (({'end_tick': None}, 'did not finish'),
                                   ({'finished': False}, 'did not finish'),
                                   ({'clean_up_complete': False}, 'clean-up'),
                                   ({'clean_up_complete': None}, 'clean-up')):
                (folder / 'run.json').write_text(json.dumps({**run.record, **wrong}))
                with self.assertRaisesRegex(ValueError, message):
                    compare.load(folder)

            # The last reading of only one card is from before the end.
            (folder / 'run.json').write_text(json.dumps(run.record))
            for reading in run.readings:
                reading['cards'][1][1] = min(reading['cards'][1][1], run.end - 1)
            (folder / 'readings.jsonl').write_text(
                ''.join(json.dumps(reading) + '\n' for reading in run.readings))
            with self.assertRaisesRegex(ValueError, 'no reading from the end'):
                compare.load(folder)


class PlanTests(unittest.TestCase):
    def test_plans_in_the_repository_are_valid(self):
        plans = sorted(Path(__file__).with_name('plans').glob('*.json'))
        self.assertEqual([plan.stem for plan in plans], ['full', 'network', 'off-speed', 'short', 'start'])
        for path in plans:
            plan = json.loads(path.read_text(encoding='utf-8'))
            run_speakers.check_plan(plan, next(iter(plan.get('predictions', {})), None))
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
                    {**good, 'steps': [{**step, 'restart': 2}]},
                    {**good, 'steps': [{**step, 'restart': 1}]}):
            with self.assertRaisesRegex(ValueError, 'plan'):
                run_speakers.check_plan(bad)

        run_speakers.check_plan({**good, 'rate_shift': [100000, 100000], 'steps': [{**step, 'restart': 1}]})


    def test_a_network_must_make_sense(self):
        def plan(network):
            return {'tolerance_ms': 15, 'recovery_clicks': 4, 'rate_shift': [100000, 100000],
                    'steps': [{'phase': 'a', 'seconds': 1, 'network': network}]}

        run_speakers.check_plan(plan({'speaker_1': {'to': {'delay_ms': 9, 'jitter_ms': 9}}}))
        for bad in ({'speaker_2': {}}, {'speaker_0': {'away': {}}}, [],
                    *({'speaker_0': {'to': way}} for way in (
                        {'delay': 1}, {'delay_ms': -1}, {'jitter_ms': 1}, {'delay_ms': 1, 'jitter_ms': 2},
                        {'loss_percent': 101}, {'reorder_percent': 5}, {'burst_percent': [1]},
                        {'burst_percent': [1, 0]}, {'burst_percent': [1, 20], 'loss_percent': 1}))):
            with self.assertRaisesRegex(ValueError, 'plan'):
                run_speakers.check_plan(plan(bad))

    def test_netem_gets_every_value(self):
        for values, options in (
                ({}, 'delay 0ms 0ms'), ({'loss_percent': 5}, 'delay 0ms 0ms loss 5%'),
                ({'delay_ms': 8, 'jitter_ms': 6}, 'delay 8ms 6ms'),
                ({'burst_percent': [0.5, 25]}, 'delay 0ms 0ms loss gemodel 0.5% 25%'),
                ({'delay_ms': 10, 'reorder_percent': 25}, 'delay 10ms 0ms reorder 25%')):
            self.assertEqual(' '.join(run_speakers.netem_options(values)), options)

    def test_each_way_is_set_and_what_a_plan_leaves_out_becomes_perfect(self):
        network = run_speakers.Network.__new__(run_speakers.Network)
        network.enter_speaker = ['first', 'second']
        with mock.patch.object(network, 'run') as run:
            network.set({'speaker_1': {'to': {'delay_ms': 8}, 'from': {'loss_percent': 1}}})
        self.assertEqual([(call.args[4], call.kwargs['enter'], ' '.join(call.args[7:])) for call in run.mock_calls], [
            ('speaker_0', None, 'delay 0ms 0ms'), ('cable', 'first', 'delay 0ms 0ms'),
            ('speaker_1', None, 'delay 8ms 0ms'), ('cable', 'second', 'delay 0ms 0ms loss 1%')])


class PredictionTests(unittest.TestCase):
    """The model must agree with what follows on paper from the rules of the engine."""

    @staticmethod
    def run_once(seconds=60, **network):
        [(phase, _)] = predict.once([{'seconds': seconds, 'network': network}], 1, predict.RULES['silent-above-10-ms'])
        heard = [one for one in predict.differences(phase) if one is not None]
        return heard, len(phase) - len(heard)

    def test_an_unequal_delay_moves_a_speaker_by_half_the_difference(self):
        # The first one asks slowly and is answered fast, so it plays 3.5 ms early.
        differences, missed = self.run_once(
            speaker_0={'from': {'delay_ms': 8}, 'to': {'delay_ms': 1}},
            speaker_1={'from': {'delay_ms': 1}, 'to': {'delay_ms': 8}})
        self.assertAlmostEqual(max(differences), 7, delta=0.1)
        self.assertAlmostEqual(min(differences), 7, delta=0.1)
        self.assertEqual(missed, 0)

    def test_an_equal_delay_moves_nothing_and_a_long_one_silences(self):
        # Silent above 10 ms: half the way there and back, and 0.25 ms of ageing.
        for delay, silent in ((9.6, False), (9.8, True)):
            differences, missed = self.run_once(speaker_1={'from': {'delay_ms': delay}, 'to': {'delay_ms': delay}})
            self.assertEqual(bool(differences), not silent, delay)
            self.assertLess(max(map(abs, differences), default=0), 0.1)

    def test_what_is_lost_is_asked_for_again(self):
        new = predict.RULES['silent-above-25-ms-asks-again']
        for disturbed, old, repaired in (({'loss_percent': 5}, 5, 0), ({'burst_percent': [1, 10]}, 3, 1),
                                        # Nothing can bring back what a dead network lost.
                                        ({'loss_percent': 100}, 100, 100)):
            steps = [{'phase': 'a', 'seconds': 10},
                     {'phase': 'b', 'seconds': 60, 'network': {'speaker_1': {'to': disturbed}}}]
            for rules, most in ((predict.RULES['silent-above-10-ms'], None), (new, repaired)):
                lost = sum(pair[1] is None for seed in range(3) for pair in predict.once(steps, seed, rules)[1][0])
                if most is None:
                    self.assertGreaterEqual(lost, old)
                else:
                    self.assertTrue(lost <= 3 * most if most < 100 else lost > 100, (disturbed, lost))

    def test_never_asks_more_than_the_engine_may(self):
        rules = predict.RULES['silent-above-25-ms-asks-again']
        speaker = predict.Speaker(random.Random(1), rules)
        speaker.early, speaker.empty = 0, False
        speaker.arrives = [0 if n % 2 else float('inf') for n in range(100)]
        speaker.absent = {n: (0, 0) for n in range(0, 100, 2)}
        dead = {'to': {'loss_percent': 100}}
        speaker.ask_again(0.399, dead)
        self.assertEqual(sum(tries for tries, _ in speaker.absent.values()), 25)
        asked = dict(speaker.absent)
        # Not for what is written within 30 ms: 0.399 + 0.17 + 0.03 - 0.5 s is in packet 19.
        self.assertEqual(min(asked), 20)
        speaker.ask_again(0.421, dead)  # One more in 20 ms, and none again before 60 ms.
        self.assertEqual([at for _, at in speaker.absent.values()].count(0.421), 1)
        self.assertTrue(all(speaker.absent[n] == one for n, one in asked.items()
                            if one[0] and n in speaker.absent))

    def test_settling_is_the_last_time_that_a_click_is_far_from_the_end(self):
        phase = [[None if n == 50 else 0, -9 if n < 20 else 0] for n in range(119)]
        settled = predict.settling([phase], 60)
        self.assertEqual(settled['signed_ms'], [-1.5, 1.5])
        self.assertTrue(12 <= settled['after_s'] <= 14)
        self.assertIsNone(predict.settling([[[0, -9 if n < 105 else 0] for n in range(119)]], 60))

    def test_a_word_must_be_said_only_if_every_run_has_it_long_enough(self):
        five, ten, thirty = words.CLAIMS
        self.assertEqual(predict.surely_said([{five: 9, ten: 0.5, thirty: 0.4}, {five: 1, ten: 3, thirty: 9}]),
                         [five, ten])

    def test_asks_three_times_at_most(self):
        speaker = predict.Speaker(random.Random(1), predict.RULES['silent-above-25-ms-asks-again'])
        speaker.arrives = [0] * 90 + [float('inf')] + [0] * 9
        speaker.absent = {90: (0, 0)}
        for turn in range(6):
            speaker.ask_again(0.4 + turn * 0.061, {'to': {'loss_percent': 100}})
            self.assertEqual(speaker.absent[90][0], min(turn + 1, 3))

    def test_begins_only_below_20_ms_and_stops_only_above_25(self):
        def silent(*parts):
            steps = [{'seconds': seconds, 'network': {'speaker_1': {'to': {'delay_ms': delay}, 'from': {
                'delay_ms': delay}}} if delay else {}} for seconds, delay in parts]
            played, _ = predict.once(steps, 1, predict.RULES['silent-above-25-ms-asks-again'])[-1]
            return all(pair[1] is None for pair in played[-10:])

        self.assertFalse(silent((90, 19)))
        self.assertTrue(silent((90, 22)))
        self.assertFalse(silent((20, 0), (90, 22)))  # It plays already, so it goes on.
        self.assertTrue(silent((20, 0), (90, 26)))
        # A second without any music, and it has to begin again.
        gone = {'seconds': 2, 'network': {'speaker_1': {'to': {'loss_percent': 100}}}}
        far = {'seconds': 60, 'network': {'speaker_1': {'to': {'delay_ms': 22}, 'from': {'delay_ms': 22}}}}
        for steps, stays in (([{'seconds': 20}, far, far], False), ([{'seconds': 20}, far, gone, far], True)):
            played, _ = predict.once(steps, 1, predict.RULES['silent-above-25-ms-asks-again'])[-1]
            self.assertEqual(all(pair[1] is None for pair in played[-10:]), stays)

    def test_a_packet_is_lost_only_if_four_later_ones_are_here(self):
        for later, tries in ((3, 0), (4, 1)):
            speaker = predict.Speaker(random.Random(1), predict.RULES['silent-above-25-ms-asks-again'])
            speaker.arrives = [0] * 50 + [float('inf')] + [0] * later
            speaker.absent = {50: (0, 0)}
            speaker.ask_again(0.28, {})
            self.assertEqual(speaker.absent[50][0], tries)
            self.assertEqual(speaker.arrives[50] < 0.3, tries == 1)

    def test_a_better_word_comes_late_and_a_worse_one_at_once(self):
        word = predict.Word(10)
        said = []
        for now, error in ((0, 3), (1, 12), (2, 4), (3, 7), (4, 4), (11.9, 4), (12, 4), (12.1, 4), (22, 4),
                           (22.1, 4), (23, None), (24, 7)):
            word.tell(now, error)
            said.append(words.CLAIMS.get(word.said))
        # Good since 2 s, but 7 ms meanwhile: so first the word for that, and later the best.
        self.assertEqual(said, [5, 30, 30, 30, 30, 30, 10, 10, 10, 5, None, 10])

    def test_the_design_allows_19_ms_without_noticing(self):
        # Each speaker knows its time to 10 ms only, and both can be wrong the opposite way.
        differences, missed = self.run_once(speaker_0={'from': {'delay_ms': 19}}, speaker_1={'to': {'delay_ms': 19}})
        self.assertAlmostEqual(max(differences), 19, delta=0.1)
        self.assertEqual(missed, 0)

    def test_loss_and_bursts_have_the_stated_size(self):
        for values, share in (({'loss_percent': 5}, 0.05), ({'burst_percent': [1, 10]}, 1 / 11)):
            way = predict.Way(random.Random(1))
            lost = [way.lost(values) for _ in range(200_000)]
            self.assertAlmostEqual(sum(lost) / len(lost), share, delta=0.005)
            self.assertAlmostEqual(network.share(values)[0], share)
        bursts = sum(later and not before for before, later in zip(lost, lost[1:]))
        self.assertAlmostEqual(sum(lost) / bursts, 10, delta=0.5)

    def test_other_rules_give_another_prediction(self):
        ways = {'speaker_1': {'to': {'delay_ms': 20}, 'from': {'delay_ms': 4}}}
        plan = {'steps': [{'phase': 'a', 'seconds': 30, 'network': ways}]}
        phase, _ = predict.once(plan['steps'], 1, predict.RULES['silent-above-10-ms'])[0]
        self.assertTrue(all(pair[1] is None for pair in phase))
        later = predict.predict(plan, 2, predict.Rules(silent_above_ms=25, starts_below_ms=20))['a']
        self.assertEqual(later['lost_speaker_1'], [0, 2])
        self.assertTrue(later['median_ms'][0] < 8 < later['median_ms'][1])

    def test_the_plans_hold_these_predictions(self):
        plan = json.loads((Path(__file__).with_name('plans') / 'network.json').read_text(encoding='utf-8'))
        # Fixed before any run with a disturbed network. Never change one because of a
        # result, nor because the model got better: add another set instead.
        fixed = {rules: hashlib.sha256(json.dumps(phases).encode()).hexdigest()[:16]
                 for rules, phases in plan['predictions'].items()}
        self.assertEqual(fixed, {
            'silent-above-10-ms': '0b216282805eb67b',
            'silent-above-25-ms-asks-again': '4c922a2dc6acd07e'})
        for rules, phases in plan['predictions'].items():
            run_speakers.check_plan(plan, rules)
            if rules == 'silent-above-10-ms':
                continue  # From an earlier version of the model.
            for phase, now in predict.predict(plan, 8, predict.RULES[rules]).items():
                fixed = dict(phases[phase])
                tolerance = fixed.pop('tolerance_ms')
                self.assertGreaterEqual(tolerance, now.pop('tolerance_ms'))
                for key in compare.WORDS:
                    self.assertLessEqual(set(now.pop(key, [])), set(fixed.pop(key, [])), (phase, key))
                for key in compare.MUST_SAY:
                    self.assertGreaterEqual(set(now.pop(key, [])), set(fixed.pop(key, [])), (phase, key))
                settles, settles_now = fixed.pop('settles', None), now.pop('settles', None)
                if settles:
                    self.assertLessEqual(settles_now['after_s'], settles['after_s'], phase)
                    # So few runs can settle earlier, and then the range covers more.
                    if settles_now['after_s'] == settles['after_s']:
                        (low, high), (least, most) = settles['signed_ms'], settles_now['signed_ms']
                        self.assertTrue(low <= least and most <= high, (phase, settles_now))
                for key, (low, high) in fixed.items():
                    self.assertTrue(low <= now[key][0] and now[key][1] <= high, (phase, key, now[key]))
                # What the design allows, and what the method cannot tell.
                worst = max(map(abs, fixed['signed_ms'])) + predict.UNCERTAINTY_MS
                self.assertEqual(tolerance, max(5, math.ceil(worst)), phase)

    def test_a_plan_with_predictions_needs_the_rules_of_the_engine(self):
        path = Path(__file__).with_name('plans') / 'network.json'
        text = path.read_text(encoding='utf-8')
        for rules in (None, 'unknown'):
            with self.assertRaisesRegex(ValueError, 'choose --rules'):
                run_speakers.check_plan(json.loads(text), rules)
        for damage in (lambda phases: phases.pop('jitter'), lambda phases: phases['jitter'].pop('median_ms'),
                       lambda phases: phases['jitter'].update(jumps=[1, 0]),
                       lambda phases: phases['jitter'].update(tolerance_ms=-1),
                       lambda phases: phases['jitter'].pop('must_say_speaker_1'),
                       lambda phases: phases['jitter'].update(must_say_speaker_0=['playing_within_30_ms']),
                       lambda phases: phases['clean_end'].update(settles={'after_s': 5}),
                       lambda phases: phases['clean_end']['settles'].update(signed_ms=[1, -1])):
            plan = json.loads(text)
            damage(plan['predictions']['silent-above-25-ms-asks-again'])
            with self.assertRaisesRegex(ValueError, 'plan'):
                run_speakers.check_plan(plan, 'silent-above-25-ms-asks-again')


class WordTests(unittest.TestCase):
    """What speakers say about their time, against what is measured."""

    @staticmethod
    def lines(*said):
        """(speaker, word, seconds after the start), each noticed within 0.1 s."""
        return [{'speaker': speaker, 'word': word, 'after': FIRST_TICK + round(at * HZ) - 25,
                 'before': FIRST_TICK + round(at * HZ)} for speaker, word, at in said]

    def report(self, offset, *said, change=0):
        def late(speaker, number):
            return speaker * (offset if run.due(number) < (FIRST_TICK + 5 * HZ) * STEP else offset + change)

        run = Run(seconds=9)
        run.play(late)
        return compare.compare(run.record, run.readings, [io.BytesIO(audio) for audio in run.audio],
                               lines=self.lines(*said))

    def test_a_claim_smaller_than_what_is_measured_is_found(self):
        five, ten, thirty = words.CLAIMS
        for first, second, offset, wrong in ((five, five, 673, False), (five, five, 675, True),
                                             (ten, five, 913, False), (ten, five, 915, True),
                                             (thirty, thirty, 3000, False), (thirty, thirty, 3100, True)):
            report = self.report(offset, (0, first, 0.2), (1, second, 0.2))
            claims = report['phases']['steady']['claims']
            clicks_ = report['phases']['steady']['clicks']
            self.assertEqual(claims['clicks_with_a_claim'], clicks_)
            self.assertEqual(claims['claimed_less_than_measured'], clicks_ if wrong else 0, offset)
            self.assertEqual(any('CLAIMED LESS' in warning for warning in report['warnings']), wrong)

    def test_a_speaker_that_warns_in_time_is_right(self):
        five, _, thirty = words.CLAIMS
        for said_at, wrong in ((4.8, False), (6.5, True)):
            report = self.report(0, (0, five, 0.2), (1, five, 0.2), (1, thirty, said_at), change=1200)
            self.assertEqual(report['phases']['steady']['claims']['claimed_less_than_measured'] > 0, wrong)

    def test_without_a_limit_nothing_is_claimed(self):
        for word in ('playing', words.WAITING, 'output_failed'):
            report = self.report(4000, (0, 'in_sync_within_5_ms', 0.2), (1, word, 0.2))
            self.assertEqual(report['phases']['steady']['claims']['clicks_with_a_claim'], 0, word)
            self.assertEqual(any('reported output_failed' in one for one in report['warnings']),
                             word == 'output_failed')
        steady = Run().play().compare()['phases']['steady']
        self.assertIsNone(steady['claims'])
        self.assertIsNone(steady['words_speaker_0'])

    def test_sound_already_written_keeps_the_wider_limit(self):
        said = words.Said(self.lines((0, 'playing_within_30_ms', 1), (0, 'in_sync_within_5_ms', 3)), 0, STEP)
        claims = [said.claim((FIRST_TICK * STEP) + round(at * clicks.RATE), clicks.RATE) for at in (2.5, 3.2, 3.3)]
        self.assertEqual(claims, [30, 30, 5])

    FIVE, TEN, THIRTY = words.CLAIMS

    def spoken(self, *said, **expected):
        """The warnings for two speakers in sync, and the phase."""
        run = CompareTests.foretell(Run(seconds=9).play(), words_speaker_0=[self.FIVE],
                                    words_speaker_1=[self.FIVE, self.THIRTY], must_say_speaker_0=[self.FIVE],
                                    must_say_speaker_1=[self.FIVE], **expected)
        report = compare.compare(run.record, run.readings, [io.BytesIO(audio) for audio in run.audio],
                                 lines=None if said == (None,) else self.lines(*said))
        return report['warnings'], report['phases']['steady']

    def test_a_word_that_must_be_said_and_is_not(self):
        both = (0, self.FIVE, 0.2), (1, self.FIVE, 0.2)
        self.assertEqual(self.spoken(*both)[0], [])
        run = CompareTests.foretell(Run(seconds=9).play(), words_speaker_0=[self.FIVE],
                                    words_speaker_1=[self.FIVE, self.THIRTY], must_say_speaker_0=[self.FIVE],
                                    must_say_speaker_1=[self.FIVE, self.THIRTY])
        streams = [io.BytesIO(audio) for audio in run.audio]
        report = compare.compare(run.record, run.readings, streams, lines=self.lines(*both))
        self.assertEqual(report['warnings'],
                         ['steady: speaker_1 NEVER SAID playing_within_30_ms, as the plan foretold'])
        self.assertFalse(report['phases']['steady']['as_expected']['must_say_speaker_1'])

    def test_missing_words_are_never_silent(self):
        nothing = [f'{speaker}: NOTHING IT SAID was recorded, so its word is not checked'
                   for speaker in compare.SPEAKERS]
        for said in ((None,), ()):  # No file, and an empty one.
            warnings, steady = self.spoken(*said)
            self.assertEqual(warnings, nothing)
            self.assertIsNone(steady['claims'])
            self.assertIsNone(steady['words_speaker_0'])
        warnings, steady = self.spoken((0, None, 0.1), (1, None, 0.1))  # They only started.
        self.assertEqual(warnings[:2], nothing)
        self.assertIn(f'steady: {steady["clicks"]} of {steady["clicks"]} measured clicks had NO CLAIM to check',
                      warnings)
        self.assertEqual(steady['claims']['clicks_with_a_claim'], 0)
        warnings, _ = self.spoken((0, self.FIVE, 0.2), (1, None, 0.1))
        self.assertEqual(warnings[0], nothing[1])
        warnings, steady = self.spoken((0, self.FIVE, 0.2), (1, self.FIVE, 5))
        claimed = steady['claims']['clicks_with_a_claim']
        self.assertTrue(0 < claimed < steady['clicks'])
        self.assertEqual(warnings, [f'steady: {steady["clicks"] - claimed} of {steady["clicks"]} '
                                    'measured clicks had NO CLAIM to check'])

    def test_a_new_program_does_not_inherit_the_old_word(self):
        said = words.Said(self.lines((0, 'in_sync_within_5_ms', 1), (0, None, 3)), 0, STEP)
        at = [(FIRST_TICK + round(seconds * HZ)) * STEP for seconds in (2, 4)]
        self.assertEqual([said.claim(one, clicks.RATE) for one in at], [5, None])

    def test_a_word_that_lasts_a_moment_is_kept(self):
        said = words.Said(self.lines((0, 'in_sync_within_5_ms', 1), (0, words.WAITING, 2),
                                     (0, 'in_sync_within_5_ms', 2)), 0, STEP)
        begin, middle, end = ((FIRST_TICK + round(seconds * HZ)) * STEP for seconds in (0.5, 3, 4))
        self.assertIn(words.WAITING, said.between(begin, middle))
        self.assertNotIn(words.WAITING, said.between(middle, end))

    def test_words_are_compared_with_the_prediction(self):
        run = CompareTests.foretell(Run(seconds=9).play(), words_speaker_0=['in_sync_within_5_ms'])
        for word, came_true, count in (('in_sync_within_5_ms', True, 0), ('playing', False, 2), (None, None, 2)):
            report = compare.compare(run.record, run.readings, [io.BytesIO(audio) for audio in run.audio],
                                     lines=word and self.lines((0, word, 1), (1, word, 1)))
            self.assertIs(report['phases']['steady']['as_expected']['words_speaker_0'], came_true)
            self.assertEqual(len(report['warnings']), count, report['warnings'])

    def test_the_listener_brackets_each_word_with_ticks(self):
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder, 'speaker-0.log')
            listener = words.Listener([log, Path(folder, 'speaker-1.log')])
            listener.began(0)
            listener.look()  # No log yet.
            self.assertEqual(listener.tick(100), [{'speaker': 0, 'word': None, 'after': 0, 'before': 100}])
            log.write_bytes(b'waiting_for_player\nin_sync')
            listener.look()
            self.assertEqual(listener.tick(110),
                             [{'speaker': 0, 'word': 'waiting_for_player', 'after': 0, 'before': 110}])
            log.write_bytes(b'waiting_for_player\nin_sync_within_5_ms\n')
            listener.look()  # This reading of the tick fails, and the word must not be lost.
            listener.look()
            self.assertEqual(listener.tick(120),
                             [{'speaker': 0, 'word': 'in_sync_within_5_ms', 'after': 100, 'before': 120}])
            listener.look()
            self.assertEqual(listener.tick(130), [])

    def test_a_click_beside_a_gap_is_read_or_refused_but_never_late(self):
        """`Fade` in `speaker/gap.rs`: 64 frames up after a gap, and 64 down before one."""
        for begin in range(0, 80):
            sound = clicks.click(1234)
            for frame in range(clicks.CODE):
                loud = min(1, (begin + frame + 1) / 65, (clicks.CODE - frame) / 65)
                for channel in (0, 1):
                    sound[frame * 2 + channel] = round(sound[frame * 2 + channel] * loud)
            found = list(clicks.find(io.BytesIO(bytes(400) + sound.tobytes() + bytes(4000))))
            if begin < predict.TOO_QUIET * 240:
                self.assertEqual([number for _, number in found], [None], begin)
            else:
                self.assertEqual(found, [(100, 1234)], begin)


class NetworkTests(unittest.TestCase):
    """The options are what `tc -s -j qdisc show` of iproute2 6.15 printed."""

    CLEAN = {'limit': 1000, 'seed': 1, 'ecn': False, 'gap': 0}
    OPTIONS = {
        'delay_ms': {'delay': {'delay': 0.008, 'jitter': 0.006, 'correlation': 0}},
        'loss_percent': {'loss-random': {'loss': 0.05, 'correlation': 0}},
        'burst_percent': {'loss-gemodel': {'p': 0.01, 'r': 0.1, '1-h': 1, '1-k': 0}},
        'reorder_percent': {'delay': {'delay': 0.01, 'jitter': 0, 'correlation': 0},
                            'reorder': {'reorder': 0.25, 'correlation': 0}, 'gap': 1},
    }

    def run_check(self, values, options, passed=12000, lost=0, overtook=0):
        """Two phases of 60 s. Only in the second one, the way to speaker_1 is disturbed."""
        steps = [{'phase': 'clean', 'seconds': 60},
                 {'phase': 'hard', 'seconds': 60, 'network': {'speaker_1': {'to': values}}}]
        lines = []
        for index, name in enumerate(('clean', 'hard', 'end')):
            line = {'before': name}
            for speaker in compare.SPEAKERS:
                line[f'from {speaker}'] = {'packets': 300 * index, 'drops': 0, 'requeues': 0, 'options': self.CLEAN}
                line[f'to {speaker}'] = {'packets': 12300 * index, 'drops': 0, 'requeues': 0, 'options': self.CLEAN}
            lines.append(line)
        lines[2]['to speaker_1'] = {'packets': 12300 + passed, 'drops': lost, 'requeues': overtook,
                                    'options': {**self.CLEAN, **options}}
        return network.check(steps, lines, compare.SPEAKERS)

    def test_a_network_that_did_what_the_plan_says(self):
        for values, options, counts in (
                ({}, {}, {}),
                ({'delay_ms': 8, 'jitter_ms': 6}, self.OPTIONS['delay_ms'], {}),
                ({'loss_percent': 5}, self.OPTIONS['loss_percent'], {'passed': 11400, 'lost': 600}),
                ({'burst_percent': [1, 10]}, self.OPTIONS['burst_percent'], {'passed': 11100, 'lost': 900}),
                ({'delay_ms': 10, 'reorder_percent': 25}, self.OPTIONS['reorder_percent'], {'overtook': 3000}),
                # The kernel still shows an old value for overtaking, but does not use it.
                ({}, {'reorder': {'reorder': 0.25, 'correlation': 0}}, {})):
            did, wrong = self.run_check(values, options, **counts)
            self.assertEqual(wrong, [], values)
            self.assertEqual(did['hard']['to speaker_1']['lost'], counts.get('lost', 0))
            self.assertEqual(did['clean']['to speaker_1'], {'sent': 12300, 'lost': 0, 'overtook': 0})

    def test_a_network_that_did_something_else(self):
        five, bursts = {'loss_percent': 5}, {'burst_percent': [1, 10]}
        overtake = {'delay_ms': 10, 'reorder_percent': 25}
        loss, burst, reorder = (self.OPTIONS[key] for key in ('loss_percent', 'burst_percent', 'reorder_percent'))
        for values, options, counts, said in (
                (five, {}, {'passed': 11400, 'lost': 600}, 'had loss_percent 0 and not 5'),
                (five, loss, {}, 'lost 0 of 12000'),
                (five, loss, {'passed': 10800, 'lost': 1200}, 'lost 1200 of 12000'),
                (bursts, burst, {}, 'lost 0 of 12000'),
                (overtake, reorder, {}, 'let 0 of 12000 packets overtake'),
                ({}, {}, {'passed': 11900, 'lost': 100}, 'lost 100 of 12000'),
                ({}, {}, {'passed': 5000}, 'carried only 5000')):
            _, wrong = self.run_check(values, options, **counts)
            self.assertEqual(len(wrong), 1, wrong)
            self.assertIn(said, wrong[0])
            self.assertTrue(wrong[0].startswith('hard: the network to speaker_1'), wrong)
        _, wrong = self.run_check({'delay_ms': 8, 'jitter_ms': 6}, {})
        self.assertEqual(len(wrong), 2)

    def test_even_the_rarest_loss_of_the_plan_is_told_from_none(self):
        plan = json.loads((Path(__file__).with_name('plans') / 'network.json').read_text(encoding='utf-8'))
        for step in plan['steps']:
            for ways in step.get('network', {}).values():
                part, spread = network.share(ways['to'])
                if part:
                    sent = 200 * step['seconds']
                    self.assertTrue(network.differs(0, sent, part, spread), step['phase'])

    def test_a_recording_without_counters_says_so(self):
        run = Run().play()
        run.record['plan']['steps'][0]['loss_percent'] = 5  # As plans were written before.
        self.assertEqual(run.compare()['warnings'], ['the network: NOT KNOWN whether it did what the plan says'])
        self.assertEqual(Run().play().compare()['warnings'], [])
        with tempfile.TemporaryDirectory() as folder:
            self.assertIsNone(network.load(Path(folder), {'steps': [{'phase': 'a'}]}))
            with self.assertRaises(OSError):
                network.load(Path(folder), {'steps': [{'phase': 'a', 'network': {}}]})

    def test_counters_of_another_plan_are_refused(self):
        with self.assertRaisesRegex(ValueError, 'does not fit the plan'):
            network.check([{'phase': 'a', 'seconds': 1}], [{'before': 'b'}, {'before': 'end'}], ())


def gone(pid, seconds=10):
    """Whether a process ends in time. One that only waits to be reaped has ended."""
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            if Path(f'/proc/{pid}/stat').read_text().rpartition(')')[2].split()[0] == 'Z':
                return True
        except OSError:
            return True
        time.sleep(0.02)
    return False


SLEEP = [sys.executable, '-c', 'import time; time.sleep(60)']


@unittest.skipUnless(sys.platform == 'linux', 'needs prctl and /proc')
class RunnerTests(unittest.TestCase):
    """Real child processes that only sleep, in place of the programs under test."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.lab = run_speakers.Lab('/none', self.folder, {}, mock.Mock())
        self.addCleanup(self.lab.readings.close)
        self.addCleanup(self.lab.counts.close)
        self.addCleanup(self.lab.words.close)

    def script(self, text):
        """Another Python program, which may be hit by signals."""
        text = 'from run_speakers import *\nSLEEP = ' + repr(SLEEP) + '\n' + textwrap.dedent(text)
        process = subprocess.Popen([sys.executable, '-B', '-u', '-c', text], text=True,
                                   cwd=Path(__file__).parent, stdout=subprocess.PIPE)
        self.addCleanup(process.stdout.close)
        self.addCleanup(process.wait)
        self.addCleanup(process.kill)
        return process

    def test_recorder_ends_at_an_overrun_and_after_a_fixed_time(self):
        command = run_speakers.record_command(1, 330, 'x.raw')
        self.assertIn('--fatal-errors', command)
        self.assertEqual(command[command.index('-d') + 1], '330')

    def test_a_program_that_died_ends_the_run(self):
        self.lab.start('player', [sys.executable, '-c', ''])
        self.lab.watched['player'].wait()
        with self.assertRaisesRegex(RuntimeError, 'player ended by itself'):
            self.lab.read()

    def test_packet_loss_and_load_end_with_their_step(self):
        network = self.lab.network
        some, all_ = ({'speaker_1': {'to': {'loss_percent': percent}}} for percent in (5, 100))
        self.lab.begin({'network': some})
        network.mend.assert_not_called()
        self.lab.begin({'network': all_})
        self.assertEqual(network.mock_calls, [mock.call.set(some), mock.call.mend(), mock.call.set(all_)])
        self.lab.begin({})
        self.assertEqual(network.mock_calls[3:], [mock.call.mend()])
        self.lab.begin({'load': 2})
        busy = [process.pid for process in self.lab.load]
        self.assertEqual(len(busy), 2)
        self.lab.begin({})
        self.assertTrue(all(gone(pid, 0.1) for pid in busy))

    def test_the_player_and_each_speaker_enter_their_own_network(self):
        network = self.lab.network
        network.enter_speaker = ['first', 'second']
        with mock.patch.object(self.lab, 'start') as start:
            self.lab.speaker(0)
            self.lab.speaker(1)
        self.assertEqual([call.args[2] for call in start.mock_calls], ['first', 'second'])
        # What is said from now on comes from a new program.
        said = [(line['speaker'], line['word']) for line in self.lab.listener.tick(9)]
        self.assertEqual(said, [(0, None), (1, None)])
        self.lab.plan = {'tolerance_ms': 15, 'rate_shift': [], 'steps': [{'phase': 'a', 'seconds': 1}]}
        with mock.patch.multiple(self.lab, start=mock.DEFAULT, tick=mock.DEFAULT, watch=mock.DEFAULT,
                                 control=mock.Mock(side_effect=KeyboardInterrupt)) as lab, \
                mock.patch.object(loopback, 'time_base', return_value=(STEP, [])), \
                self.assertRaises(KeyboardInterrupt):
            self.lab.run({})
        self.assertEqual(lab['start'].mock_calls[-1].args[0], 'player')
        self.assertIs(lab['start'].mock_calls[-1].args[2], network.enter_player)

    def test_a_signal_while_the_load_starts_leaves_nothing_behind(self):
        started = [run_speakers.spawn(SLEEP) for _ in range(2)]
        with mock.patch.object(run_speakers, 'spawn', side_effect=[*started, KeyboardInterrupt]):
            with self.assertRaises(KeyboardInterrupt):
                self.lab.begin({'load': 4})
        self.assertEqual(self.lab.load, started)
        with mock.patch.object(self.lab, 'end_orphans'), mock.patch.object(self.lab, 'set_speeds'):
            self.assertTrue(self.lab.close({}, False))
        record = json.loads((self.folder / 'run.json').read_text())
        self.assertEqual(record, {'finished': False, 'clean_up_complete': True})
        self.assertTrue(all(gone(process.pid, 0.1) for process in started))

    def test_each_step_of_the_clean_up_runs_although_others_fail(self):
        self.lab.start('player', SLEEP)
        self.lab.start('speaker-0', SLEEP)
        end, tried = self.lab.end, []

        def fail(process):
            tried.append(process)
            end(process)
            raise OSError('made up')

        with mock.patch.object(self.lab, 'end', fail), \
                mock.patch.object(self.lab, 'end_orphans', side_effect=RuntimeError('made up')), \
                mock.patch.object(self.lab, 'set_speeds', side_effect=OSError('made up')) as speeds, \
                mock.patch('sys.stderr', io.StringIO()) as said:
            self.assertFalse(self.lab.close({'end_tick': 7}, True))
        self.assertEqual(len(tried), 2)
        speeds.assert_called_once_with([100000, 100000])
        self.assertTrue(self.lab.readings.closed)
        self.assertEqual(json.loads((self.folder / 'run.json').read_text()),
                         {'end_tick': 7, 'finished': True, 'clean_up_complete': False})
        self.assertEqual(said.getvalue().count('clean-up: cannot'), 4)

    def test_the_first_signal_turns_the_others_off_at_once(self):
        for one in run_speakers.SIGNALS:
            self.addCleanup(signal.signal, one, signal.getsignal(one))
        with self.assertRaises(KeyboardInterrupt):
            run_speakers.stop(signal.SIGTERM, None)
        self.assertEqual({signal.getsignal(one) for one in run_speakers.SIGNALS}, {signal.SIG_IGN})

    def test_more_signals_do_not_disturb_the_clean_up(self):
        process = self.script("""
            def clean_up(done):
                print('cleaning')
                time.sleep(0.5)
                print('clean', done)
                return True
            for one in SIGNALS:
                signal.signal(one, stop)
            try:
                finish(lambda: print('working') or time.sleep(60), clean_up)
            except KeyboardInterrupt:
                print('stopped')
        """)
        self.assertEqual(process.stdout.readline(), 'working\n')
        process.send_signal(signal.SIGTERM)
        self.assertEqual(process.stdout.readline(), 'cleaning\n')
        for one in run_speakers.SIGNALS:
            process.send_signal(one)
        self.assertEqual(process.stdout.read(), 'clean False\nstopped\n')
        self.assertEqual(process.wait(), 0)

    def test_a_signal_during_the_clean_up_after_a_failure_is_ignored(self):
        process = self.script("""
            for one in SIGNALS:
                signal.signal(one, stop)
            def clean_up(done):
                for one in SIGNALS:
                    os.kill(os.getpid(), one)
                print('clean')
                return True
            try:
                finish(lambda: 1 / 0, clean_up)
            except ZeroDivisionError:
                print('failed')
        """)
        self.assertEqual(process.stdout.read(), 'clean\nfailed\n')

    def test_the_clean_up_learns_whether_the_work_was_done(self):
        with mock.patch.object(run_speakers, 'ignore_signals'):
            clean_up = mock.Mock(return_value=True)
            run_speakers.finish(lambda: None, clean_up)
            clean_up.assert_called_once_with(True)
            with self.assertRaises(ZeroDivisionError):
                run_speakers.finish(lambda: 1 / 0, clean_up)
            clean_up.assert_called_with(False)
            with self.assertRaisesRegex(RuntimeError, 'clean-up is not complete'):
                run_speakers.finish(lambda: None, lambda done: False)

    def test_finds_children_whatever_their_name(self):
        for name in (b'half \xc3', b') R 1 1', b'\xff\n(('):
            process = subprocess.Popen(
                [sys.executable, '-c', f"open('/proc/self/comm', 'wb').write({name!r});"
                 "print(flush=True); import time; time.sleep(60)"], stdout=subprocess.PIPE)
            self.addCleanup(process.stdout.close)
            self.addCleanup(process.wait)
            self.addCleanup(process.kill)
            process.stdout.readline()
            self.assertIn(name, Path(f'/proc/{process.pid}/stat').read_bytes())
            self.assertIn(process.pid, run_speakers.children())

    def test_children_end_with_a_runner_that_is_killed(self):
        process = self.script("print(spawn(SLEEP).pid); time.sleep(60)")
        child = int(process.stdout.readline())
        self.assertFalse(gone(child, 0.3))
        process.kill()
        self.assertTrue(gone(child))

    def test_what_a_dead_engine_left_behind_ends_too(self):
        # A program in a process group of its own, as the engine starts `aplay`.
        for asks_nicely, wait in (('os.read(0, 1)', 60), ('time.sleep(60)', 0.3)):
            process = self.script(f"""
                PATIENCE = {wait}
                prctl(PR_SET_CHILD_SUBREAPER, 1)
                inner = [sys.executable, '-c', {"import os, time; " + asks_nicely!r}]
                engine = ('import subprocess, sys, time; p = subprocess.Popen(' + repr(inner)
                          + ', process_group=0, stdin=subprocess.PIPE); print(p.pid, flush=True);'
                          ' time.sleep(60)')
                lab = Lab.__new__(Lab)
                lab.load = []
                program = spawn([sys.executable, '-c', engine], stdout=subprocess.PIPE)
                other = spawn(SLEEP)
                lab.watched = {{'speaker': program, 'other': other}}
                left = int(program.stdout.readline())
                Lab.end(program)
                lab.end_orphans()
                print(left, Path(f'/proc/{{left}}').exists(), other.poll())
            """)
            _, exists, other = process.stdout.read().split()
            self.assertEqual((exists, other), ('False', 'None'))


if __name__ == '__main__':
    unittest.main()
