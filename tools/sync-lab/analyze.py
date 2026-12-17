# SPDX-License-Identifier: Apache-2.0
"""Analyze short, isolated impulse arrivals in a common-clock PCM capture."""

import argparse
import json
import sys
import wave
from array import array
from bisect import bisect_left, bisect_right
from statistics import linear_regression


BLOCK_FRAMES = 4096


def require(condition, message):
    if not condition:
        raise ValueError(message)


def fields(obj, *keys):
    require(isinstance(obj, dict) and set(obj) == set(keys),
            'expected fields: ' + ', '.join(keys))


def integer(value, label, minimum=None, maximum=None):
    require(type(value) is int and (minimum is None or minimum <= value)
            and (maximum is None or value <= maximum), f'invalid {label}')
    return value


def name(value):
    return isinstance(value, str) and bool(value.strip())


def validate(config, channels, length):
    fields(config, 'reference', 'outputs', 'reference_radius', 'delay', 'threshold',
           'max_pulse_span', 'markers', 'pairs', 'capture_gaps', 'events', 'recovery_streak')
    reference = integer(config['reference'], 'reference channel', 1, channels)
    outputs = config['outputs']
    require(isinstance(outputs, dict) and outputs, 'outputs must map names to channels')
    require(all(name(label) for label in outputs), 'invalid output name')
    selected = [reference] + [integer(channel, 'output channel', 1, channels)
                              for channel in outputs.values()]
    require(len(set(selected)) == len(selected), 'channels must be distinct')
    radius = integer(config['reference_radius'], 'reference_radius', 1, length)
    require(isinstance(config['delay'], list) and len(config['delay']) == 2,
            'delay must contain two bounds')
    lo = integer(config['delay'][0], 'lower delay bound', 0, length)
    hi = integer(config['delay'][1], 'upper delay bound', lo + 2, length)
    integer(config['threshold'], 'threshold', 1, 32766)
    integer(config['max_pulse_span'], 'max_pulse_span', 1, length)
    integer(config['recovery_streak'], 'recovery_streak', 1, length)
    require(isinstance(config['markers'], list) and config['markers'], 'markers must be a nonempty list')
    previous_end = -1
    for marker in config['markers']:
        fields(marker, 'frame', 'phase')
        frame = integer(marker['frame'], 'marker frame', radius, length - radius - hi - 1)
        require(frame - radius > previous_end, 'marker windows overlap or are unsorted')
        require(name(marker['phase']), 'invalid marker phase')
        previous_end = frame + radius + hi
    require(isinstance(config['capture_gaps'], list), 'capture_gaps must be a list')
    previous_end = 0
    for gap in config['capture_gaps']:
        require(isinstance(gap, list) and len(gap) == 2, 'gap must contain [start, end)')
        first = integer(gap[0], 'gap start', previous_end, length - 1)
        previous_end = integer(gap[1], 'gap end', first + 1, length)
    require(isinstance(config['events'], list), 'events must be a list')
    markers = [m['frame'] for m in config['markers']]
    previous = -1
    for event in config['events']:
        fields(event, 'frame', 'label')
        frame = integer(event['frame'], 'event frame', previous + 1, length - 1)
        require(name(event['label']), 'invalid event label')
        i = bisect_right(markers, frame + radius) - 1
        require(i < 0 or frame > markers[i] + radius + hi,
                'event intersects a marker window; schedule events between windows')
        previous = frame
    require(isinstance(config['pairs'], list) and config['pairs'], 'pairs must be a nonempty list')
    seen = set()
    for pair in config['pairs']:
        fields(pair, 'a', 'b', 'target_frames', 'tolerance_frames')
        a, b = pair['a'], pair['b']
        require(name(a) and name(b) and a in outputs and b in outputs and a != b,
                'pair must name two distinct outputs')
        key = frozenset((a, b))
        require(key not in seen, 'duplicate output pair')
        seen.add(key)
        integer(pair['target_frames'], 'target_frames', lo - hi, hi - lo)
        integer(pair['tolerance_frames'], 'tolerance_frames', 0, length)


class Pulse:
    def __init__(self, threshold):
        self.threshold = threshold
        self.start = self.end = None
        self.clipped = self.ambiguous = False

    def add(self, frame, sample):
        if sample in (-32768, 32767):
            self.clipped = True
        if abs(sample) >= self.threshold:
            if self.start is None:
                self.start = frame
            elif frame != self.end + 1:
                self.ambiguous = True
            self.end = frame

    def result(self, first, last, max_span):
        if self.clipped:
            return {'status': 'clipped'}
        if self.start is None:
            return {'status': 'missing'}
        if self.start == first or self.end == last:
            return {'status': 'boundary'}
        if self.ambiguous:
            return {'status': 'ambiguous'}
        if self.end - self.start + 1 > max_span:
            return {'status': 'wide'}
        return {'status': 'ok', 'frame': self.start}


class Capture:
    def __init__(self, wav, config):
        self.wav = wav
        self.channels = wav.getnchannels()
        self.threshold = config['threshold']
        self.max_span = config['max_pulse_span']
        self.gaps = config['capture_gaps']
        self.ends = [last for _, last in self.gaps]

    def has_gap(self, first, last):
        i = bisect_right(self.ends, first)
        return i < len(self.gaps) and self.gaps[i][0] <= last

    def scan(self, first, last, channels):
        if self.has_gap(first, last):
            return {label: {'status': 'capture_gap'} for label in channels}
        self.wav.setpos(first)
        pulses = {label: Pulse(self.threshold) for label in channels}
        for base in range(first, last + 1, BLOCK_FRAMES):
            count = min(BLOCK_FRAMES, last - base + 1)
            block = self.wav.readframes(count)
            require(len(block) == count * self.channels * 2, 'truncated PCM data')
            samples = array('h', block)
            # wave.readframes has already converted 16-bit PCM to native endian.
            for label, channel in channels.items():
                pulse = pulses[label]
                for frame, value in enumerate(samples[channel - 1::self.channels], base):
                    pulse.add(frame, value)
        return {label: pulse.result(first, last, self.max_span) for label, pulse in pulses.items()}


def percentiles(values, rate):
    values = sorted(abs(value) for value in values)
    if not values:
        return None
    return {**{f'p{p}': values[(p * len(values) + 99) // 100 - 1] * 1000 / rate
               for p in (50, 95, 99)}, 'max': values[-1] * 1000 / rate}


def drift(rows, capture, events):
    result = []
    run = []

    def finish():
        if len(run) >= 2:
            # Use capture-clock reference frames, subtracting an origin before regression.
            origin = run[0]['reference_frame']
            fit = linear_regression([row['reference_frame'] - origin for row in run],
                                    [row['skew_frames'] for row in run])
            result.append({'phase': run[0]['phase'], 'first_marker': run[0]['frame'],
                           'last_marker': run[-1]['frame'], 'count': len(run), 'ppm': fit.slope * 1e6})
        run.clear()

    for row in rows:
        if row['within_tolerance'] is None:
            finish()
            continue
        if run:
            previous = run[-1]
            first, last = previous['frame'], row['frame']
            if (previous['phase'] != row['phase'] or capture.has_gap(first, last)
                    or bisect_right(events, first) != bisect_right(events, last)):
                finish()
        run.append(row)
    finish()
    return result


def recovery(rows, events, streak, rate, capture):
    result = []
    cursor = 0
    for i, event in enumerate(events):
        frame = event['frame']
        end = events[i + 1]['frame'] if i + 1 < len(events) else float('inf')
        entry = {'label': event['label'], 'event_frame': frame, 'status': 'not_observed'}
        count = 0
        while cursor < len(rows) and rows[cursor]['frame'] < end:
            row = rows[cursor]
            cursor += 1
            if row['frame'] <= frame or entry['status'] == 'recovered':
                continue
            if count and capture.has_gap(rows[cursor - 2]['frame'], row['frame']):
                count = 0
            count = count + 1 if row['within_tolerance'] else 0
            if count == streak:
                first = rows[cursor - streak]
                entry.update(status='recovered', first_marker=first['frame'],
                             confirmed_marker=row['frame'],
                             time_ms=(first['last_arrival_frame'] - frame) * 1000 / rate,
                             confirmed_ms=(row['last_arrival_frame'] - frame) * 1000 / rate)
        result.append(entry)
    return result


def pair_report(pair, markers, capture, config, rate):
    rows = []
    by_phase = {}
    for marker in markers:
        a, b = (marker['outputs'][pair[key]] for key in ('a', 'b'))
        row = {key: marker[key] for key in ('frame', 'phase')}
        row.update(within_tolerance=None, skew_frames=None, error_frames=None)
        if a['status'] == b['status'] == 'ok':
            skew = b['frame'] - a['frame']
            error = skew - pair['target_frames']
            row.update(reference_frame=marker['reference']['frame'], last_arrival_frame=max(a['frame'], b['frame']),
                       skew_frames=skew, error_frames=error,
                       within_tolerance=abs(error) <= pair['tolerance_frames'])
        rows.append(row)
        by_phase.setdefault(row['phase'], []).append(row)
    phases = {}
    for phase, phase_rows in by_phase.items():
        measured = [row for row in phase_rows if row['within_tolerance'] is not None]
        phases[phase] = {
            'measured': len(measured), 'unmeasurable': len(phase_rows) - len(measured),
            'within_tolerance': sum(row['within_tolerance'] for row in measured),
            'skew_ms': percentiles((row['skew_frames'] for row in measured), rate),
            'error_ms': percentiles((row['error_frames'] for row in measured), rate),
        }
    return {**pair, 'markers': rows, 'phases': phases,
            'drift': drift(rows, capture, [event['frame'] for event in config['events']]),
            'recovery': recovery(rows, config['events'], config['recovery_streak'], rate, capture)}


def analyze(wav, config):
    """Return JSON-compatible observations, never a certification verdict."""
    length, rate = wav.getnframes(), wav.getframerate()
    require(wav.getsampwidth() == 2 and wav.getcomptype() == 'NONE' and rate > 0,
            'expected uncompressed signed 16-bit PCM WAV')
    validate(config, wav.getnchannels(), length)
    wav.setpos(length - 1)
    require(len(wav.readframes(1)) == wav.getnchannels() * 2, 'truncated PCM data')
    capture = Capture(wav, config)
    markers = []
    radius = config['reference_radius']
    lo, hi = config['delay']
    for mark in config['markers']:
        frame = mark['frame']
        reference = capture.scan(frame - radius, frame + radius, {'ref': config['reference']})['ref']
        if reference['status'] == 'ok':
            ref = reference['frame']
            outputs = capture.scan(ref + lo, ref + hi, config['outputs'])
            for output in outputs.values():
                if output['status'] == 'ok':
                    output['delay_frames'] = output['frame'] - ref
                    output['delay_ms'] = output['delay_frames'] * 1000 / rate
        else:
            outputs = {label: {'status': 'reference_unusable'} for label in config['outputs']}
        markers.append({**mark, 'reference': reference, 'outputs': outputs})
    return {'sample_rate_hz': rate, 'capture_frames': length, 'config': config, 'markers': markers,
            'pairs': [pair_report(pair, markers, capture, config, rate) for pair in config['pairs']]}


def unique_object(pairs):
    obj = {}
    for key, value in pairs:
        require(key not in obj, 'duplicate JSON key')
        obj[key] = value
    return obj


def invalid_constant(_):
    raise ValueError('non-finite JSON constant')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('capture', help='local common-clock multichannel signed 16-bit PCM WAV')
    parser.add_argument('manifest', help='local JSON lab manifest')
    args = parser.parse_args()
    try:
        with open(args.manifest, encoding='utf-8') as manifest:
            config = json.load(manifest, object_pairs_hook=unique_object, parse_constant=invalid_constant)
        with wave.open(args.capture, 'rb') as wav:
            report = analyze(wav, config)
    except (EOFError, OSError, ValueError, wave.Error) as exc:
        parser.exit(2, f'capture analysis failed: {exc or "unexpected end of file"}\n')
    json.dump(report, sys.stdout, indent=2, allow_nan=False)
    print()


if __name__ == '__main__':
    main()
