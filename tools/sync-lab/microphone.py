# SPDX-License-Identifier: Apache-2.0
"""How far apart two real speakers play, measured with one microphone.

Both play the same track of short chirps. The first speaker plays alone at the beginning. So
it is known which one it is, and what the echo of the room looks like. At the end the second one
stops. Then its chirps must vanish, nothing that came earlier may vanish with them, and nothing
new may be left: only that proves that they were its own. The second one has a
correction of +100 ms, so that its chirps lie apart from the others. The pauses between the
chirps differ, so a speaker that is late by whole chirps is not taken for one in sync. Only
times are stored, no sound.
"""

import argparse
import cmath
import json
import math
import operator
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
ECHO_MOVES = RATE // 1000  # An echo can move by 1 ms, for example if somebody walks by.
BEFORE_STOP = 10  # So many are kept whole just before the second one is to stop.
BEFORE_MOST = 60  # They must be found among so many.
STOP_CHIRPS = 300  # It must stop within so many after that.
STOPPED = 30  # Gone in so many in a row, it has stopped.
# What is compared then, around the first speaker. The chirps before and after lie outside.
WIDE = range(-600 * RATE // 1000, 200 * RATE // 1000)
# Before that, the chirps of the second speaker before this one can still echo.
QUIET_AGAIN = 400 * RATE // 1000
# The power of the first speaker at each of these frequencies, compared with what it is without
# the second one. Two chirps at nearly the same time always make some of them stronger or weaker,
# wherever both lie. By measurement, 1.5 finds a second one down to about a third of the loudness.
SAME = 1.5
TONES = range(3000, 7000, 130)
# One chirp alone is less exact: it may be further off, and at so many frequencies.
SAME_ONE, STRANGE_TONES = 3, 3
MINUTE = 60  # So many chirps are compared at once.
ALIKE = 2  # The second speaker may be so much louder or quieter than just before it stopped.
VANISHED = 1.5  # So much louder before the stop than after it.
LEFT = 1 / 20  # Of the second speaker, after it stopped.
WAITING = 120  # Seconds of sound that wait at most, if the computer is slow.
IN_ROW, AT_LEAST = 12, 9
# The edge of a chirp in noise and echo.
UNSURE_CHIRP_MS = 0.5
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
    if size == 4:
        a, b, c, d = values
        p, q, r, s = a + c, a - c, b + d, (b - d) * 1j
        return [p + r, q - s, p - r, q + s]
    turns = TURNS.get(size)
    if turns is None:
        turns = TURNS[size] = [complex(math.cos(math.tau * at / size), -math.sin(math.tau * at / size))
                               for at in range(size // 2)]
    even = fft(values[::2])
    odd = list(map(operator.mul, turns, fft(values[1::2])))
    return [*map(operator.add, even, odd), *map(operator.sub, even, odd)]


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
            at = len(values)
            one, two = (self.sound[begin:begin + SIZE] for begin in (at, at + HOP))
            values.extend(self.filter(one, two))
        return values[:last - first]

    def filter(self, one, two):
        """Two blocks at once: one is the real part, the other the imaginary one."""
        for block in (one, two):
            block.extend([0] * (SIZE - len(block)))
        both = fft([complex(a, b) for a, b in zip(one, two)])
        turned = fft([(a * b).conjugate() for a, b in zip(both, self.shape)])[:HOP]
        return [abs(value.real) for value in turned] + [abs(value.imag) for value in turned]


def noise_in(values):
    """The least that is a chirp. A quarter of this piece lies before the sound and its echoes,
    and so shows the noise alone: a quarter of plain noise lies below 0.32 of its deviation, and
    this asks for 8 of them."""
    return max(25 * sorted(values)[len(values) // 4], CHIRP / 8)


def first_arrival(values, least, echo=None):
    """The direct sound: the first clear one, although an echo can be louder. `echo` is what can
    be heard here without this speaker. None if there is no chirp, or if it is not sure which
    sound was the first."""
    echo = echo or [0.0] * len(values)
    clear = [value if value > ABOVE_ECHO * other else 0 for value, other in zip(values, echo)]
    peak = max(clear)
    if peak <= least:
        return None
    weakest = max(least, peak / WEAKEST)
    first = next(at for at, value in enumerate(clear) if value >= weakest)
    # The peak of a chirp is about 0.4 ms wide at this height.
    near = clear[first:first + 24]
    # Something weaker was there before it, or something half as loud could hide behind the echo
    # of the other speaker.
    earlier = range(max(0, first - RATE // 1000))
    if any(clear[at] > least or ABOVE_ECHO * echo[at] > peak / 2 for at in earlier):
        return None
    return first + near.index(max(near))


def widest(values, step=ECHO_MOVES):
    """For each place the largest value within `step` around it, and a little further."""
    blocks = [max(values[at:at + step]) for at in range(0, len(values), step)]
    return [max(blocks[max(0, at // step - 1):at // step + 2]) for at in range(len(values))]


WAVES = [[cmath.exp(-1j * math.tau * tone * at / RATE) for at in range(CHIRP + RATE // 200)]
         for tone in TONES]


def powers(sound):
    """Of this piece at each of `TONES`. A shift of the sound by a part of a frame does not change
    them."""
    return [abs(sum(map(operator.mul, wave, sound))) ** 2 for wave in WAVES]


def middle(rows):
    """What the first speaker alone makes: `rows` has the powers of its chirps, and those of the
    noise before each of them."""
    return [max(median(chirp) - median(noise), 1e-9) for chirp, noise in
            zip(zip(*(row for row, _ in rows)), zip(*(row for _, row in rows)))]


def is_alone(rows, after):
    """Whether these chirps of the first speaker sound as they do without the second one."""
    return all(1 / SAME < value / other < SAME for value, other in zip(middle(rows), after))


def is_strange(row, after):
    """The same for one chirp."""
    chirp, noise = row
    # The noise of one moment says little about the next one, so it counts as a doubt.
    far = sum(not other / SAME_ONE - 6 * hiss < value < other * SAME_ONE + 6 * hiss
              for value, hiss, other in zip(chirp, noise, after))
    return far > STRANGE_TONES


class Around:
    """What is heard around the first speaker, in proportion to it: the middle of some chirps."""

    def __init__(self, pieces):
        level = median(piece[-WIDE.start] for piece in pieces)
        shares = [array('f', (value / piece[-WIDE.start] for value in piece)) for piece in pieces]
        self.values = [median(row) for row in zip(*shares)]
        # Just beside the first speaker itself, nothing moves. There, only the width of its own
        # chirp counts, or it would hide another speaker.
        self.widest = widest(self.values)
        begin, end = (at * RATE // 1000 - WIDE.start for at in (-3, 3))
        self.widest[begin:end] = widest(self.values[begin:end], 12)
        self.noise = max(4 * median(self.values), CHIRP / 8 / level)


def is_second_speaker(alone, most, both, after, apart, usual):
    """Whether what was heard `apart` after the first speaker, and was `usual` times as loud, was
    the direct sound of another one, which then stopped. Three `Around`, and the most that
    the first one alone made in the beginning."""
    # If something is left, it did not stop. It was only turned down, or moved.
    for new, old in zip(after.values, alone.widest):
        if new > max(ABOVE_ECHO * old, usual * LEFT, after.noise):
            return False
    # The first sound of all that vanished. If it came earlier, only its echo was measured.
    vanished = next((at for at, old, new, own in zip(WIDE, both.values, after.widest, most)
                     if old > VANISHED * max(new, own) + max(both.noise, after.noise)), None)
    return vanished is not None and abs(vanished - apart) <= ECHO_MOVES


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
    """Where the track began for the speaker that plays alone, the next chirp, the echo that it
    makes where the second one will be, the middle of everything around it, and the most."""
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
    echo, pieces = [0.0] * (2 * NEAR), []
    for number, mark in enumerate(marks):
        begin = offset + mark - NEAR
        if begin < 0:
            continue
        if begin + late + 2 * NEAR > ALONE:
            most = [max(row) for row in zip(*pieces)]
            return offset, number, widest(echo), Around(pieces), widest(most)
        near = values[begin:begin + 2 * NEAR]
        place = first_arrival(near, noise_in(near))
        if place is None:
            raise ValueError('the first speaker is not heard clearly')
        offset = begin + place - mark
        direct = values[begin + place]
        there = values[begin + place + late - NEAR:begin + place + late + NEAR]
        if max(there) * ABOVE_ECHO > direct:
            raise ValueError(alone)
        # In proportion to the direct sound, because somebody can change the volume.
        echo = [max(old, new / direct) for old, new in zip(echo, there)]
        if begin + place + WIDE.start >= 0:
            piece = values[begin + place + WIDE.start:begin + place + WIDE.stop]
            pieces.append(array('f', (value / direct for value in piece)))
    raise ValueError('the track is too short')


def measure(stream, count, minutes, say=lambda text: None):
    """Chirps as (number, frame of the first speaker, frame of the second), with None if it was
    not heard for certain. And how many were left out while the second one joined, and whether
    the stop proved that they were its own."""
    marks = places(count)
    filtered = Filtered(stream)
    offset, begin, echo, alone, most = listen_alone(filtered, marks)
    late, direct = APART_MS * RATE // 1000, None
    say('Let the second speaker join now.')

    def whole(number):
        """Everything around the first speaker, and where it was expected in it. None at the end."""
        expected = offset + marks[number]
        # A little more, because the first speaker can be anywhere in `NEAR`.
        values = filtered.part(expected - NEAR + WIDE.start, expected + NEAR + WIDE.stop)
        return values and (values, expected - NEAR)

    def own_powers(one):
        """Of the first speaker, `one` frames after the beginning of what was looked at last, and
        of the noise just before it."""
        begin, size = one - WIDE.start, len(WAVES[0])
        return (powers(filtered.sound[begin:begin + size]),
                powers(filtered.sound[begin - size - RATE // 100:begin - RATE // 100]))

    def listen(number):
        nonlocal offset, direct
        looked = whole(number)
        if looked is None:
            return None
        everything, begin = looked
        values = everything[-WIDE.start:-WIDE.start + late + 2 * NEAR]
        # Before the first speaker, it is quiet. Before the second one, there are echoes.
        least = noise_in(values[:2 * NEAR])
        one = first_arrival(values[:2 * NEAR], least)
        if one is not None:
            offset += one - NEAR
            direct = values[one]
            sounds.append((number, own_powers(one)))
        # The echo was seen from where the first speaker is heard, wherever that is now.
        shift = 0 if one is None else one - NEAR
        here = [direct * echo[min(max(at - shift, 0), len(echo) - 1)] if direct else 0.0
                for at in range(len(echo))]
        two = first_arrival(values[late:], least, here)
        if one is not None and two is not None:
            # If anything new comes before it, this may be only an echo of that.
            quiet = max(0, QUIET_AGAIN - pause(number - 1) - WIDE.start)
            end = late + two - one - WIDE.start - ECHO_MOVES
            before = zip(everything[one + quiet:one + end], most[quiet:end])
            if any(value > max(least, ABOVE_ECHO * direct * other) for value, other in before):
                two = None
        heard = (number, None if one is None else begin + one,
                 None if two is None else begin + late + two)
        piece = [] if one is None else everything[one:one + len(WIDE)]
        return heard, one, two, values, piece

    found, row, seen, loud, sounds = [], [], None, [], []
    number = begin
    while number < count:
        if found and marks[number] - marks[found[0][0]] > minutes * 60 * RATE:
            break
        if not found and number - begin > JOIN_CHIRPS:
            break
        listened = listen(number)
        if listened is None:
            break
        heard, one, two, values, _ = listened
        number += 1
        is_both = one is not None and two is not None
        if two is not None and seen is None:
            seen = heard[0]
        if is_both:
            loud.append((values[late + two] / values[one], heard[0]))
        if found:
            found.append(heard)
            continue
        row = [*row, heard] if is_both else []
        if len(row) == JOINED:
            found = row
    if not found:
        raise ValueError('the second speaker was not heard 50 to 150 ms after the first')

    def listen_wide():
        """The same from where the first speaker is heard, or [] if it is not heard."""
        nonlocal offset, number
        looked = whole(number)
        if looked is None:
            return None
        values, _ = looked
        number += 1
        near = values[-WIDE.start:2 * NEAR - WIDE.start]
        one = first_arrival(near, noise_in(near))
        if one is None:
            return []
        offset += one - NEAR
        sounds.append((number - 1, own_powers(one)))
        return values[one:one + len(WIDE)]

    def is_proved(after):
        nonlocal own
        if not is_second_speaker(alone, most, before, Around(after), apart, usual):
            return False
        # The first speaker must have sounded like this all the time, or another one was under it.
        own = middle([row for _, row in sounds[-STOPPED:]])
        rows = [row for at, row in sounds[:-STOPPED] if found[0][0] <= at <= last_both]
        parts = [rows[max(0, min(at, len(rows) - MINUTE)):][:MINUTE]
                 for at in range(0, len(rows), MINUTE)]
        return all(is_alone(part, own) for part in [rows[-BEFORE_STOP:], *parts])

    def result(proved):
        # What was not as loud as the proved ones was perhaps something else.
        strange = {at for part, at in loud if proved and not usual / ALIKE < part < usual * ALIKE}
        # Nor was one under which something else lay.
        strange |= {at for at, row in sounds if proved and is_strange(row, own)}
        kept = [(at, one, None if at in strange else two) for at, one, two in found]
        return kept, found[0][0] - seen, proved

    own = None
    # Only what was there just before the stop can be compared with what comes after it.
    before, last = [], number + BEFORE_MOST
    while number < min(count, last) and len(before) < BEFORE_STOP:
        listened = listen(number)
        if listened is None:
            break
        _, one, two, values, piece = listened
        number += 1
        if one is not None and two is not None:
            before.append((late + two - one, values[late + two] / values[one], piece))
    if len(before) < BEFORE_STOP:
        return result(False)
    apart = round(median(distance for distance, _, _ in before))
    usual = median(part for _, part, _ in before)
    last_both = number - 1
    before = Around([piece for _, _, piece in before])
    say('Stop the second speaker now, and let the first one play on.')
    last, place, after = number + STOP_CHIRPS, apart - WIDE.start, []
    while number < min(count, last):
        piece = listen_wide()
        if piece is None:
            break
        still = max(piece[place - 2 * ECHO_MOVES:place + 2 * ECHO_MOVES], default=math.inf)
        if not piece or still * ABOVE_ECHO >= usual * piece[-WIDE.start]:
            after = []
            continue
        after.append(piece)
        if len(after) == STOPPED:
            if is_proved(after):
                return result(True)
            # Perhaps it became quiet slowly.
            after = []
    return result(False)


def ways(distances_cm, unsure_cm, celsius):
    """How much longer the sound takes from the second speaker, and the uncertainty, in ms.
    `distances_cm`: from the microphone to the first speaker and to the second."""
    if not all(0 < distance <= 2000 for distance in distances_cm):
        raise ValueError('each distance must be more than 0 and at most 2000 cm')
    if not 0 <= unsure_cm <= 100 or not -20 <= celsius <= 50:
        raise ValueError('the error of a distance is 0 to 100 cm, the temperature -20 to 50')
    sound = 331.3 + 0.606 * celsius  # Metres per second.
    way = (distances_cm[1] - distances_cm[0]) / 100 / sound * 1000
    return way, UNSURE_CHIRP_MS + 2 * unsure_cm / 100 / sound * 1000


def evaluate(heard, distances_cm, unsure_cm, celsius, left_out=0, is_proved=True):
    """`is_proved`: when the second speaker stopped, that showed that the chirps were its own."""
    way, unsure = ways(distances_cm, unsure_cm, celsius)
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
        'second_speaker_proved_by_its_stop': is_proved,
        'left_out_while_joining': left_out,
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
        'limits': limits.judge(clicks, unsure, UNSURE_CHIRP_MS, is_proved),
        'chirps': [list(row) for row in heard],
    }


class Waiting:
    """Takes the sound from the recorder at once, also while this computer calculates."""

    def __init__(self, stream):
        self.blocks = queue.Queue(WAITING)
        self.lost = False
        self.is_over = False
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
        if self.is_over:
            return b''
        block = self.blocks.get()
        self.is_over = not block
        if self.lost:
            raise ValueError('this computer is too slow to listen. Record first, then use read')
        return block


def report(stream, args, say=lambda text: None):
    heard, left_out, is_proved = measure(stream, args.count, args.minutes, say)
    return evaluate(heard, args.distance_cm, args.unsure_cm, args.celsius, left_out, is_proved)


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
        # Not after an hour of measuring.
        if not os.access(args.result.parent, os.W_OK | os.X_OK) or not args.result.parent.is_dir():
            raise ValueError('the folder for the result does not exist, or nobody may write there')
        if not 0 < args.minutes < math.inf:
            raise ValueError('the minutes must be more than 0')
        ways(args.distance_cm, args.unsure_cm, args.celsius)
        if args.task == 'listen':
            command = ['arecord', '-D', args.device, '-t', 'raw', '-f', 'S16_LE',
                       '-r', str(RATE), '-c', '1']
            def say(text):
                print(text, file=sys.stderr, flush=True)

            say(f'First speaker: {args.distance_cm[0]} cm away, without a correction. '
                f'Second speaker: {args.distance_cm[1]} cm away, with +{APART_MS} ms.')
            say('Now only the first speaker must play. Do not change its volume any more.')
            with tempfile.TemporaryFile() as words:
                with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=words,
                                      env={**os.environ, 'LC_ALL': 'C'}) as recorder:
                    try:
                        result = report(Waiting(recorder.stdout), args, say)
                    except ValueError as exc:
                        recorder.terminate()
                        recorder.wait()
                        words.seek(0)
                        said = words.read().decode(errors='replace').strip()
                        raise ValueError(f'{exc}. The recorder said: {said}') from None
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
