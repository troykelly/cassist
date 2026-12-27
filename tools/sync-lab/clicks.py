# SPDX-License-Identifier: Apache-2.0
"""Make a track of numbered clicks, and find them again in a raw recording.

The left channel holds one short pulse per click. The right channel holds the
number of that click, with a checksum: a 1 is above zero and a 0 below it, so lost
sound is never taken for a number. So each click says which one it is, and a
speaker that is late by whole intervals cannot look right.
"""

import argparse
import sys
import wave
import zlib
from array import array

RATE = 48000
LEAD_IN = 2 * RATE
TAIL = 3 * RATE  # The loopback driver can lose the last 50 ms of a stream.
# About half a second. It shares no factor with a step of the driver (192 frames)
# or a network packet (240), so the clicks fall on all places within both.
SPACING = 24037
LEVEL = 16000
# Beside a gap, a speaker lets the sound fade over 64 frames. So a click can be quieter
# and still be whole. There is no noise on a loopback card.
THRESHOLD = LEVEL // 10
PULSE = 8
BIT = 16
BITS = 24  # 16 for the number, 8 for the checksum.
CODE = BIT * BITS
MAX_CLICKS = 1 << 16
SLICE = 480


def word(number):
    return number << 8 | zlib.crc32(number.to_bytes(2)) & 0xff


def click(number):
    """The stereo samples of one click."""
    samples = array('h', bytes(CODE * 4))
    samples[0:PULSE * 2:2] = array('h', [LEVEL] * PULSE)
    for bit in range(BITS):
        level = LEVEL if word(number) >> (BITS - 1 - bit) & 1 else -LEVEL
        first = bit * BIT * 2 + 1
        samples[first:first + BIT * 2:2] = array('h', [level] * BIT)
    return samples


def count_for(seconds):
    """How many clicks are needed to fill so many seconds of music."""
    count = max(1, (int(seconds * RATE) - LEAD_IN) // SPACING + 1)
    if count > MAX_CLICKS:
        raise ValueError(f'at most {MAX_CLICKS} clicks fit in one track')
    return count


def write_track(path, count):
    if not 1 <= count <= MAX_CLICKS:
        raise ValueError(f'a track has 1 to {MAX_CLICKS} clicks')
    with wave.open(str(path), 'wb') as track:
        track.setparams((2, 2, RATE, 0, 'NONE', 'not compressed'))
        track.writeframes(bytes(LEAD_IN * 4))
        pause = bytes((SPACING - CODE) * 4)
        for number in range(count):
            track.writeframes(click(number))
            track.writeframes(pause)
        track.writeframes(bytes(TAIL * 4))


def decode(samples, at):
    """The number of the click that starts at frame `at`, or None if damaged."""
    left = samples[at * 2:(at + PULSE * 4) * 2:2]
    width = next((i for i, value in enumerate(left) if value < THRESHOLD), len(left))
    # A speaker may read between the samples, which can add a frame. If one is missing,
    # the beginning was too quiet to be seen, and the click would seem late.
    if not PULSE <= width <= PULSE + 1 or max(left[width:], default=THRESHOLD) >= THRESHOLD:
        return None
    middles = samples[(at + BIT // 2) * 2 + 1:(at + CODE) * 2:BIT * 2]
    if len(middles) != BITS or min(map(abs, middles)) < THRESHOLD:
        return None
    value = 0
    for sample in middles:
        value = value << 1 | (sample > 0)
    number = value >> 8
    return number if word(number) == value else None


def find(stream):
    """Yield (frame, number) for each click in raw S16_LE stereo.

    The number is None if something is there that is not a whole click.
    """
    if sys.byteorder != 'little':
        raise ValueError('needs a little-endian computer')
    samples = array('h')
    base = frame = 0  # `samples` begins at frame `base`; look from `frame` on.
    more = True
    while more:
        block = stream.read(RATE * 4)
        more = bool(block)
        samples.frombytes(block[:len(block) // 4 * 4])
        # Leave room for a whole click, except at the very end.
        end = base + len(samples) // 2 - (CODE if more else 0)
        while frame < end:
            last = min(frame + SLICE, end)
            part = samples[(frame - base) * 2:(last - base) * 2:2]
            if max(part) < THRESHOLD:
                frame = last
                continue
            frame += next(i for i, value in enumerate(part) if value >= THRESHOLD)
            yield frame, decode(samples, frame - base)
            frame += CODE
        del samples[:(frame - base) * 2]
        base = frame


def main():
    parser = argparse.ArgumentParser(description='Write a track of numbered clicks.')
    parser.add_argument('track', help='WAV file to write')
    parser.add_argument('--seconds', type=float, required=True, help='length without the silent end')
    args = parser.parse_args()
    try:
        write_track(args.track, count_for(args.seconds))
    except (OSError, ValueError) as exc:
        parser.exit(2, f'no track written: {exc}\n')


if __name__ == '__main__':
    main()
