# SPDX-License-Identifier: Apache-2.0
"""One time base for two captures from the snd-aloop driver.

The driver has no clock of its own. It counts the ticks of the kernel (jiffies),
one counter for the whole computer. At each tick a running capture moves on by a
fixed number of frames, whether something plays or not. `/proc/asound/Loopback/cable#0`
names, for every cable, the frame position and the tick to which it belongs. So
each capture can be placed on the same counter, without any time stamp.
"""

import re
import time
from bisect import bisect_right
from pathlib import Path

ASOUND = Path('/proc/asound/Loopback')
FRAME_BYTES = 4
NO_SHIFT = 100000
CAPTURE = 2  # Bit in `running`.
# Readings that took longer are dropped: the two files may not belong together.
MAX_READ_NS = 200_000_000
# A card at another speed is only known at the readings. Further apart than this,
# clicks between them are not used.
MAX_TICKS_APART = 100


def captures(text):
    """Running captures by subdevice, from the text of `cable#0`."""
    found, subdevice, section = {}, None, None
    for line in text.splitlines():
        if match := re.match(r'Cable \d+ substream (\d+):', line):
            subdevice, section = int(match[1]), None
            found[subdevice] = {}
        elif line.strip() in ('Playback', 'Capture'):
            section = line.strip()
        elif subdevice is not None and section != 'Playback' and ':' in line:
            key, value = line.split(':', 1)
            found[subdevice][key.strip()] = value.split()
    result = {}
    for subdevice, fields in found.items():
        if 'buffer_pos' not in fields or not (
                int(fields['running'][0]) & ~int(fields['pause'][0]) & CAPTURE):
            continue
        if 'last_jiffies' not in fields:
            raise ValueError('the loopback card does not run on kernel ticks: unset its timer_source')
        result[subdevice] = {
            'position': int(fields['buffer_pos'][0]) // FRAME_BYTES,
            'buffer': int(fields['buffer_size'][0]) // FRAME_BYTES,
            'shift': int(fields['rate_shift'][0]),
            'tick': int(fields['last_jiffies'][0]),
            'now': int(fields['last_jiffies'][1].strip('()')),
        }
    return result


def total_frames(position, buffer, hw_ptr):
    """`position` starts again at 0 after each buffer. `hw_ptr` does not."""
    return position + round((hw_ptr - position) / buffer) * buffer


def sample(subdevices, asound=None):
    """Where all captures are at this moment, or None if that cannot be told."""
    asound = asound or ASOUND
    for _ in range(5):
        started = time.monotonic_ns()
        pointers = []
        for subdevice in subdevices:
            status = (asound / f'pcm1c/sub{subdevice}/status').read_text()
            match = re.search(r'^hw_ptr\s*: (\d+)', status, re.MULTILINE)
            pointers.append(int(match[1]) if match else None)
        # The kernel does not lock position and tick while it prints them. If a
        # second reading shows the same, nothing moved between the two.
        first, second = (captures((asound / 'cable#0').read_text()) for _ in range(2))
        if time.monotonic_ns() - started > MAX_READ_NS or None in pointers:
            continue
        cards = []
        for subdevice, pointer in zip(subdevices, pointers):
            card, again = first.get(subdevice), second.get(subdevice)
            if (not card or not again
                    or (card['position'], card['tick']) != (again['position'], again['tick'])):
                break
            frames = total_frames(card['position'], card['buffer'], pointer)
            cards.append([frames, card['tick'], card['shift']])
        else:
            return {'tick': second[subdevices[0]]['now'], 'cards': cards}
    return None


class Steady:
    """A card at normal speed. Every reading must fit the same start tick."""

    error = 0

    def __init__(self, samples, step):
        starts = {tick * step - frames for frames, tick, _ in samples}
        if len(starts) != 1:
            raise ValueError('a capture lost frames or started again')
        self.start = starts.pop()

    def time(self, frame):
        return self.start + frame


class Shifted:
    """A card at another speed: a straight line between neighbouring readings."""

    def __init__(self, samples, step):
        self.points = sorted({(frames, tick) for frames, tick, _ in samples})
        gaps = []
        for (frames, tick), (later, later_tick) in zip(self.points, self.points[1:]):
            ticks = later_tick - tick
            normal = (later - frames) * samples[0][2] / NO_SHIFT
            # The driver rounds to whole frames, by less than one for each tick. If a
            # program opens the card again, it can lose some frames more. Then this
            # may refuse a good run. A simulation found no bad one that it accepts.
            if later <= frames or ticks <= 0 or abs(normal - ticks * step) > ticks + 2:
                raise ValueError('a capture lost frames or started again')
            if ticks <= MAX_TICKS_APART:
                gaps.append(ticks)
        if not gaps:
            raise ValueError('too few readings of a card at another speed')
        self.step = step
        self.error = max(gaps) + 2

    def time(self, frame):
        i = bisect_right(self.points, (frame, float('inf')))
        if not 0 < i < len(self.points):
            return None
        (frames, tick), (later, later_tick) = self.points[i - 1:i + 1]
        if later_tick - tick > MAX_TICKS_APART:
            return None
        ticks = tick + (later_tick - tick) * (frame - frames) / (later - frames)
        return round(ticks * self.step)


def time_base(samples):
    """Return the frames per tick, and for each card what turns a frame into time.

    Time is counted in frames at normal speed since tick 0. A frame that a card
    does not know gives None.
    """
    if len(samples) < 2:
        raise ValueError('fewer than two readings of the captures')
    cards = list(zip(*(entry['cards'] for entry in samples)))
    step = None
    for card in cards:
        if len({shift for _, _, shift in card}) != 1:
            raise ValueError('the speed of a card was changed during the run')
        (frames, tick, shift), (later, later_tick, _) = card[0], card[-1]
        if shift == NO_SHIFT and later_tick > tick:
            step, rest = divmod(later - frames, later_tick - tick)
            if rest or step <= 0:
                raise ValueError('a capture lost frames or started again')
    if step is None:
        raise ValueError('at least one card must run at normal speed')
    return step, [(Steady if card[0][2] == NO_SHIFT else Shifted)(card, step) for card in cards]
