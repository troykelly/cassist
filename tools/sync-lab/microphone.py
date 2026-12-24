# SPDX-License-Identifier: Apache-2.0
"""How far apart two real speakers play, measured with one microphone.

Both play the same track of short chirps. One output has a correction of +100 ms, so its
chirps always come second, and that tells them apart. The pauses between the chirps differ,
so a speaker that is late by whole chirps is found too. Only times are stored, no sound.
"""

import argparse
import json
import math
import os
import subprocess
import sys
import wave
import zlib
from array import array
from bisect import bisect_left
from pathlib import Path
from statistics import median

import limits

RATE = 48000
CHIRP = 960  # 20 ms
LOW_HZ, HIGH_HZ = 2000, 8000
LEVEL = 12000
LEAD_IN = 2 * RATE
APART_MS = 100  # The correction of the second output.
NEAR = 45 * RATE // 1000  # Looks so far around the expected place.
SIZE = 8192
HOP = SIZE - CHIRP + 1
# A chirp must be so much louder than the middle of what is around it, after the filter.
ABOVE_NOISE = 12
SEARCH = 20 * RATE  # The place in the track is found from so much sound.
IN_ROW, AT_LEAST = 12, 9
# The edge of a chirp in noise and echo.
UNSURE_CHIRP_MS = 0.3
MAX_CHIRPS = 7200


def pause(number):
    """Frames from the start of this chirp to the next: 0.8 to 1.2 s, never in a pattern."""
    return RATE * 8 // 10 + zlib.crc32(number.to_bytes(4)) % (RATE * 4 // 10)


def places(count):
    place, found = LEAD_IN, []
    for number in range(count):
        found.append(place)
        place += pause(number)
    return found


def chirp():
    """Soft at both ends, so that the filter shows one narrow peak."""
    slope = (HIGH_HZ - LOW_HZ) * RATE / CHIRP
    return [math.sin(math.pi * at / CHIRP) ** 2
            * math.sin(math.tau * (LOW_HZ * at / RATE + slope * (at / RATE) ** 2 / 2))
            for at in range(CHIRP)]


def write_track(path, minutes):
    count = 1
    while places(count)[-1] < minutes * 60 * RATE:
        count += max(1, count // 2)
    marks = [place for place in places(count) if place < minutes * 60 * RATE]
    if not 1 <= len(marks) <= MAX_CHIRPS:
        raise ValueError('a track has at most two hours')
    sound = array('h', (round(LEVEL * value) for value in chirp())).tobytes()
    with wave.open(str(path), 'wb') as track:
        track.setparams((1, 2, RATE, 0, 'NONE', 'not compressed'))
        end = 0
        for place in marks:
            track.writeframes(bytes(2 * (place - end)))
            track.writeframes(sound)
            end = place + CHIRP
        track.writeframes(bytes(2 * 3 * RATE))


TURNS = {}


def fft(values):
    size = len(values)
    if size == 1:
        return values
    turns = TURNS.get(size)
    if turns is None:
        turns = TURNS[size] = [complex(math.cos(math.tau * at / size), -math.sin(math.tau * at / size))
                               for at in range(size // 2)]
    even = fft(values[::2])
    odd = [turn * value for turn, value in zip(turns, fft(values[1::2]))]
    return [a + b for a, b in zip(even, odd)] + [a - b for a, b in zip(even, odd)]


class Filtered:
    """How much each place of the recording looks like the start of a chirp."""

    def __init__(self, stream):
        self.stream = stream
        self.sound = array('h')
        self.values = []
        self.base = 0  # Frame of the first of `values`.
        self.ended = False
        shape = [complex(value) for value in chirp()] + [0j] * (SIZE - CHIRP)
        self.shape = [value.conjugate() / SIZE for value in fft(shape)]

    def _more(self):
        wanted = 2 * HOP + CHIRP - 1
        while len(self.sound) < wanted and not self.ended:
            block = self.stream.read(2 * (wanted - len(self.sound)))
            self.ended = not block
            self.sound.frombytes(block[:len(block) // 2 * 2])
        if len(self.sound) < wanted:
            return False
        # Two blocks at once: one is the real part, the other the imaginary one.
        both = [complex(a, b) for a, b in zip(self.sound[:SIZE], self.sound[HOP:HOP + SIZE])]
        turned = fft([(a * b).conjugate() for a, b in zip(fft(both), self.shape)])[:HOP]
        self.values.extend(abs(value.real) for value in turned)
        self.values.extend(abs(value.imag) for value in turned)
        del self.sound[:2 * HOP]
        return True

    def part(self, first, last):
        """The values from `first` up to `last`, or None after the end."""
        while self.base + len(self.values) < last:
            if not self._more():
                return None
        return self.values[max(0, first - self.base):last - self.base]

    def forget(self, before):
        if before - self.base > RATE:
            del self.values[:before - self.base]
            self.base = before


def first_arrival(values):
    """The direct sound. An echo can be louder, but not earlier. None if there is no chirp."""
    peak = max(values, default=0)
    if peak <= ABOVE_NOISE * median(values or [0]) or peak < CHIRP / 8:
        return None
    first = next(at for at, value in enumerate(values) if value >= peak / 2)
    near = values[first:first + 15]
    return first + near.index(max(near))


def events(values):
    """Every chirp in this piece, whoever played it."""
    step, found, at = RATE // 100, [], 0
    noise = median(values)
    while at < len(values):
        piece = values[at:at + step]
        if max(piece) <= ABOVE_NOISE * noise:
            at += step
            continue
        near = values[at:at + 3 * step]
        place = at + (first_arrival(values[max(0, at - RATE // 4):at + 3 * step]) or 0)
        place = at + near.index(max(near)) if place >= at + 3 * step or place < at else place
        if not found or place - found[-1] > step:
            found.append(place)
        at += 3 * step
    return found


def trains(found, marks):
    """Where chirp 0 would lie, for each speaker that plays the track: earliest first."""
    close = 3 * RATE // 1000

    def is_there(place):
        at = bisect_left(found, place - close)
        return at < len(found) and found[at] <= place + close

    starts = []
    for number in range(len(marks) - IN_ROW):
        gaps = [mark - marks[number] for mark in marks[number + 1:number + IN_ROW]]
        for place in found:
            if not is_there(place + gaps[0]) and not is_there(place + gaps[1]):
                continue
            if 1 + sum(is_there(place + gap) for gap in gaps) >= AT_LEAST:
                starts.append(place - marks[number])
    joined = []
    for start in sorted(starts):
        if not joined or start - joined[-1] > RATE // 50:
            joined.append(start)
    return joined


def measure(stream, count, minutes):
    """Yield (chirp, frame of the first speaker, frame of the second); None if not heard."""
    marks = places(count)
    filtered = Filtered(stream)
    start = filtered.part(0, SEARCH)
    if start is None:
        raise ValueError('the recording is too short')
    found = trains(events(start), marks)
    if not found:
        raise ValueError('no speaker was found that plays the track')
    if len(found) == 1:
        raise ValueError('only one speaker was found. Is the correction of 100 ms set?')
    if len(found) > 2:
        raise ValueError('more than two speakers, or a very strong echo')
    apart = (found[1] - found[0]) * 1000 / RATE
    if not APART_MS / 2 < apart < APART_MS * 1.5:
        raise ValueError(f'the speakers play {apart:.0f} ms apart instead of about {APART_MS}')
    offset, late = found[0], APART_MS * RATE // 1000
    first = bisect_left(marks, NEAR - offset)
    last_difference = found[1] - found[0]
    for number in range(first, count):
        if marks[number] - marks[first] > minutes * 60 * RATE:
            return
        expected = offset + marks[number]
        begins = [expected - NEAR, expected + late - NEAR]
        parts = [filtered.part(begin, begin + 2 * NEAR) for begin in begins]
        if None in parts:
            return
        heard = [None if at is None else begin + at
                 for begin, at in zip(begins, map(first_arrival, parts))]
        # Follows the speakers, because the recorder has a clock of its own.
        if heard[0] is not None:
            offset = heard[0] - marks[number]
            if heard[1] is not None:
                last_difference = heard[1] - heard[0]
        elif heard[1] is not None:
            offset = heard[1] - last_difference - marks[number]
        yield (number, *heard)
        filtered.forget(begins[0])


def evaluate(heard, distances_cm, unsure_cm, celsius):
    """`distances_cm`: from the microphone to the first speaker and to the second."""
    sound = 331.3 + 0.606 * celsius  # Metres per second.
    way = (distances_cm[1] - distances_cm[0]) / 100 / sound * 1000
    unsure = UNSURE_CHIRP_MS + 2 * unsure_cm / 100 / sound * 1000
    marks = places(heard[-1][0] + 1)
    begin = marks[heard[0][0]]

    def minute(number):
        return (marks[number] - begin) / RATE / 60

    found = [(minute(number), (second - first) * 1000 / RATE - APART_MS - way)
             for number, first, second in heard if first is not None and second is not None]
    sizes = [abs(difference) for _, difference in found]
    minutes = minute(heard[-1][0])
    return {
        'measured': 'two speakers, one microphone, sound in the air',
        'minutes': round(minutes, 2),
        'due': len(heard),
        'heard_from_both': len(found),
        'not_heard': [sum(row[place] is None for row in heard) for place in (1, 2)],
        'uncertainty_ms': round(unsure, 2),
        'way_taken_out_ms': round(way, 2),
        'difference_ms': {
            # Positive: the second speaker is later.
            'middle': round(median(difference for _, difference in found), 3),
            **{f'p{part}': round(limits.percentile(sizes, part), 3) for part in (50, 95, 99)},
            'largest': round(max(sizes), 3),
        } if found else None,
        'limits': limits.judge(found, len(heard), minutes, unsure),
        'chirps': [list(row) for row in heard],
    }


def report(stream, args):
    heard = list(measure(stream, args.count, args.minutes))
    if not heard:
        raise ValueError('nothing was measured')
    return evaluate(heard, args.distance_cm, args.unsure_cm, args.celsius)


def write_result(path, result):
    # Never over an earlier result.
    with open(path, 'x', encoding='utf-8') as file:
        json.dump(result, file, indent=1)
        file.flush()
        os.fsync(file.fileno())


def mono(path):
    """The sound of a WAV file. Other files: convert them with ffmpeg first."""
    recording = wave.open(str(path), 'rb')
    if recording.getparams()[:3] != (1, 2, RATE):
        recording.close()
        raise ValueError('the recording must be WAV, mono, 16 bits, 48000 Hz')

    class Stream:
        close = recording.close

        @staticmethod
        def read(size):
            return recording.readframes(size // 2)

    return Stream()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    tasks = parser.add_subparsers(dest='task', required=True)
    track = tasks.add_parser('track', help='write the track for both speakers')
    track.add_argument('path', type=Path)
    track.add_argument('--minutes', type=float, default=65)
    for name, text in (('listen', 'record and measure at once; no sound is stored'),
                       ('read', 'measure a recording, and delete it after that')):
        task = tasks.add_parser(name, help=text)
        if name == 'listen':
            task.add_argument('--device', required=True, help='for arecord, from `arecord -L`')
        else:
            task.add_argument('recording', type=Path)
            task.add_argument('--keep-sound', action='store_true')
        task.add_argument('--result', type=Path, required=True, help='new JSON file')
        task.add_argument('--distance-cm', type=float, nargs=2, required=True,
                          metavar=('FIRST', 'SECOND'), help='speakers to microphone; '
                          'the second one has the correction of +100 ms')
        task.add_argument('--unsure-cm', type=float, default=3, help='error of each distance')
        task.add_argument('--celsius', type=float, default=20)
        task.add_argument('--minutes', type=float, default=61)
        task.set_defaults(count=MAX_CHIRPS)
    args = parser.parse_args()
    try:
        if args.task == 'track':
            write_track(args.path, args.minutes)
            return
        if args.result.exists():
            raise ValueError('the file for the result exists already')
        if args.task == 'listen':
            command = ['arecord', '-q', '-D', args.device, '-t', 'raw', '-f', 'S16_LE',
                       '-r', str(RATE), '-c', '1']
            with subprocess.Popen(command, stdout=subprocess.PIPE) as recorder:
                try:
                    result = report(recorder.stdout, args)
                finally:
                    recorder.terminate()
        else:
            stream = mono(args.recording)
            try:
                result = report(stream, args)
            finally:
                stream.close()
        write_result(args.result, result)
        # Only once the result is safe.
        if args.task == 'read' and not args.keep_sound:
            args.recording.unlink()
    except (OSError, ValueError, wave.Error) as exc:
        parser.exit(2, f'no result: {exc}\n')
    json.dump({key: value for key, value in result.items() if key != 'chirps'}, sys.stdout, indent=1)
    print()


if __name__ == '__main__':
    main()
