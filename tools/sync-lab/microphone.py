# SPDX-License-Identifier: Apache-2.0
"""How far apart two real speakers play, measured with one microphone.

Both play the same track of short chirps. The first speaker plays alone at the beginning. So
it is known which one it is, and what the echo of the room looks like. The second one has a
correction of +100 ms, so that its chirps lie apart from the others. The pauses between the
chirps differ, so a speaker that is late by whole chirps is not taken for one in sync. Only
times are stored, no sound.
"""

import argparse
import json
import math
import os
import queue
import subprocess
import sys
import tempfile
import threading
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
ALONE = 20 * RATE  # So long the first speaker must play alone.
JOIN_CHIRPS = 300  # The second one must be heard within so many, about five minutes.
JOINED = 8  # Heard in so many in a row, it has joined.
# The direct sound can be so much weaker than an echo.
WEAKEST = 6
# The second speaker must be so much louder than the echo of the first at the same place.
ABOVE_ECHO = 3
WAITING = 120  # Seconds of sound that wait at most, if the computer is slow.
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
        self.base = 0  # Frame of the first of `sound`.
        shape = [complex(value) for value in chirp()] + [0j] * (SIZE - CHIRP)
        self.shape = [value.conjugate() / SIZE for value in fft(shape)]

    def part(self, first, last):
        """The values from `first` up to `last`, or None after the end. Only these are worked
        out. Everything before `first` is forgotten."""
        if first < self.base:
            raise ValueError('the speakers moved too far in time')
        while self.base + len(self.sound) < last + SIZE + HOP:
            block = self.stream.read(2 * RATE)
            if not block:
                break
            self.sound.frombytes(block[:len(block) // 2 * 2])
        if self.base + len(self.sound) < last + CHIRP:
            return None
        del self.sound[:first - self.base]
        self.base = first
        values = []
        while len(values) < last - first:
            # Two blocks at once: one is the real part, the other the imaginary one.
            at = len(values)
            one, two = (self.sound[begin:begin + SIZE] for begin in (at, at + HOP))
            for block in (one, two):
                block.extend([0] * (SIZE - len(block)))
            both = fft([complex(a, b) for a, b in zip(one, two)])
            turned = fft([(a * b).conjugate() for a, b in zip(both, self.shape)])[:HOP]
            values.extend(abs(value.real) for value in turned)
            values.extend(abs(value.imag) for value in turned)
        return values[:last - first]


def noise_in(values):
    """The least that is a chirp. A quarter of this piece lies before the sound and its echoes,
    and so shows the noise alone: a quarter of plain noise lies below 0.32 of its deviation, and
    this asks for 8 of them."""
    return max(25 * sorted(values)[len(values) // 4], CHIRP / 8)


def first_arrival(values, least, echo=None):
    """The direct sound: the first clear one, although an echo can be louder. `echo` is what is
    heard here without this speaker. None if there is no chirp."""
    if echo:
        clear = [value if value > ABOVE_ECHO * other else 0 for value, other in zip(values, echo)]
    else:
        clear = values
    peak = max(clear)
    if peak <= least:
        return None
    least = max(least, peak / WEAKEST)
    first = next(at for at, value in enumerate(clear) if value >= least)
    # The peak of a chirp is about 0.4 ms wide at this height.
    near = clear[first:first + 24]
    return first + near.index(max(near))


def events(values):
    """Every clear sound of a chirp in this piece, 10 ms apart at least."""
    step, least = RATE // 100, ABOVE_NOISE * median(values)
    found = []
    for at in range(0, len(values), step):
        piece = values[at:at + step]
        loudest = max(piece)
        if loudest > least:
            found.append(at + piece.index(loudest))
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


def strength(values, start, marks):
    """How loud the chirps of the track are, if it began there: the middle one of them."""
    close = 3 * RATE // 1000
    places_here = [start + mark for mark in marks if close <= start + mark < len(values) - close]
    if len(places_here) < IN_ROW:
        return 0
    return median(max(values[place - close:place + close]) for place in places_here)


def listen_alone(filtered, marks):
    """Where the track began for the speaker that plays alone, the next chirp, and the echo
    that it makes where the second one will be."""
    values = filtered.part(0, ALONE)
    if values is None:
        raise ValueError('the recording is too short')
    # Many echoes also fit the track by chance, here and there. A speaker fits everywhere.
    found = sorted(((strength(values, start, marks), start) for start in
                    trains(events(values), marks)), reverse=True)
    if not found or found[0][0] <= noise_in(values):
        raise ValueError('no speaker was found that plays the track')
    alone = ('two speakers from the beginning, or a very strong echo: '
             f'the first must play alone for {ALONE // RATE} seconds')
    if any(abs(start - found[0][1]) > NEAR and other * ABOVE_ECHO > found[0][0]
           for other, start in found[1:]):
        raise ValueError(alone)
    offset, late = found[0][1], APART_MS * RATE // 1000
    echo = [0.0] * (2 * NEAR)
    for number, mark in enumerate(marks):
        begin = offset + mark - NEAR
        if begin < 0:
            continue
        if begin + late + 2 * NEAR > ALONE:
            return offset, number, echo
        near = values[begin:begin + 2 * NEAR]
        place = first_arrival(near, noise_in(near))
        if place is None:
            raise ValueError('the first speaker is not heard clearly')
        offset = begin + place - mark
        direct = values[begin + place]
        there = values[begin + place + late - NEAR:begin + place + late + NEAR]
        if max(there) * ABOVE_ECHO > direct:
            raise ValueError(alone)
        echo = [max(pair) for pair in zip(echo, there)]
    raise ValueError('the track is too short')


def measure(stream, count, minutes):
    """Yield (chirp, frame of the first speaker, frame of the second); None if not heard."""
    marks = places(count)
    filtered = Filtered(stream)
    offset, begin, echo = listen_alone(filtered, marks)
    late, row, first = APART_MS * RATE // 1000, [], None
    for number in range(begin, count):
        if first is not None and marks[number] - marks[first] > minutes * 60 * RATE:
            return
        if first is None and number - begin > JOIN_CHIRPS:
            raise ValueError('the second speaker was not heard 50 to 150 ms after the first')
        expected = offset + marks[number] - NEAR
        values = filtered.part(expected, expected + late + 2 * NEAR)
        if values is None:
            break
        # Before the first speaker, it is quiet. Before the second one, there are echoes.
        least = noise_in(values[:2 * NEAR])
        one = first_arrival(values[:2 * NEAR], least)
        if one is not None:
            offset += one - NEAR
        # The echo was seen from where the first speaker is heard, wherever that is now.
        shift = 0 if one is None else one - NEAR
        moved = [echo[at - shift] if 0 <= at - shift < len(echo) else 0 for at in range(len(echo))]
        two = first_arrival(values[late:], least, moved)
        heard = (number, None if one is None else expected + one,
                 None if two is None else expected + late + two)
        if first is not None:
            yield heard
            continue
        row = [*row, heard] if one is not None and two is not None else []
        if len(row) == JOINED:
            first = row[0][0]
            yield from row
    if first is None:
        raise ValueError('the second speaker was not heard 50 to 150 ms after the first')


def evaluate(heard, distances_cm, unsure_cm, celsius):
    """`distances_cm`: from the microphone to the first speaker and to the second."""
    if not all(0 < distance <= 2000 for distance in distances_cm):
        raise ValueError('each distance must be more than 0 and at most 2000 cm')
    if not 0 <= unsure_cm <= 100 or not -20 <= celsius <= 50:
        raise ValueError('the error of a distance is 0 to 100 cm, the temperature -20 to 50')
    sound = 331.3 + 0.606 * celsius  # Metres per second.
    way = (distances_cm[1] - distances_cm[0]) / 100 / sound * 1000
    unsure = UNSURE_CHIRP_MS + 2 * unsure_cm / 100 / sound * 1000
    marks = places(heard[-1][0] + 1)
    begin = marks[heard[0][0]]
    clicks = [((marks[number] - begin) / RATE / 60,
               None if first is None or second is None
               else (second - first) * 1000 / RATE - APART_MS - way)
              for number, first, second in heard]
    found = [difference for _, difference in clicks if difference is not None]
    sizes = [abs(difference) for difference in found]
    return {
        'measured': 'two speakers, one microphone, sound in the air',
        'due': len(heard),
        'heard_from_both': len(found),
        'not_heard': [sum(row[place] is None for row in heard) for place in (1, 2)],
        # Partly an estimate: see UNSURE_CHIRP_MS.
        'estimated_uncertainty_ms': round(unsure, 2),
        'way_taken_out_ms': round(way, 2),
        'difference_ms_where_both_were_heard': {
            # Positive: the second speaker is later.
            'middle': round(median(found), 3),
            **{f'p{part}': round(limits.percentile(sizes, part), 3) for part in (50, 95, 99)},
            'largest': round(max(sizes), 3),
        } if found else None,
        # The error of a distance does not change, so it is no drift.
        'limits': limits.judge(clicks, unsure, UNSURE_CHIRP_MS),
        'chirps': [list(row) for row in heard],
    }


class Waiting:
    """Takes the sound from the recorder at once, also while this computer calculates."""

    def __init__(self, stream):
        self.blocks = queue.Queue(WAITING)
        self.lost = False
        self.thread = threading.Thread(target=self._take, args=(stream,), daemon=True)
        self.thread.start()

    def _take(self, stream):
        while block := stream.read(2 * RATE):
            try:
                self.blocks.put_nowait(block)
            except queue.Full:
                self.lost = True
                break
        self.blocks.put(b'')

    def read(self, _size):
        block = self.blocks.get()
        if self.lost:
            raise ValueError('this computer is too slow to listen. Record first, then use read')
        return block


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
    folder = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(folder)
    finally:
        os.close(folder)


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
    track.add_argument('--minutes', type=float, default=75)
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
        task.add_argument('--minutes', type=float, default=62)
        task.set_defaults(count=MAX_CHIRPS)
    args = parser.parse_args()
    try:
        if args.task == 'track':
            write_track(args.path, args.minutes)
            return
        if args.result.exists():
            raise ValueError('the file for the result exists already')
        if args.task == 'listen':
            command = ['arecord', '-D', args.device, '-t', 'raw', '-f', 'S16_LE',
                       '-r', str(RATE), '-c', '1']
            print(f'Only the first speaker for {ALONE // RATE + 5} seconds. Then start the second.',
                  file=sys.stderr)
            with tempfile.TemporaryFile() as words:
                with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=words) as recorder:
                    try:
                        result = report(Waiting(recorder.stdout), args)
                    finally:
                        recorder.terminate()
                words.seek(0)
                if b'overrun' in words.read():
                    raise ValueError('the recorder lost sound')
        else:
            stream = mono(args.recording)
            try:
                result = report(stream, args)
            finally:
                stream.close()
        write_result(args.result, result)
        # Only once the result is safe.
        if args.task == 'read' and not args.keep_sound:
            args.recording.resolve().unlink()
            args.recording.unlink(missing_ok=True)
    except (OSError, ValueError, wave.Error) as exc:
        parser.exit(2, f'no result: {exc}\n')
    json.dump({key: value for key, value in result.items() if key != 'chirps'}, sys.stdout, indent=1)
    print()


if __name__ == '__main__':
    main()
