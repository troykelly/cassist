# SPDX-License-Identifier: Apache-2.0
"""Foretell the result of a plan from the design of the speaker program, before a run.

It follows the rules in `shared_time.rs` and `speaker/{mod,speed}.rs` of the engine at
695270de. It knows no sound card, no busy processor and no real network, so `MARGIN_MS`
is added for them. If the engine changes, this must change too.
"""

import argparse
import json
import random
from math import ceil, floor
from pathlib import Path

import clicks
import compare

AGEING = 0.5  # Limits loosen by so many ms in each second.
ASK_EVERY = 0.2
LEAD = 0.5  # Music is sent so long before it is due.
MAX_ERROR_MS, MAX_OFF_MS = 10, 5
PULL, LEARN, MAX_CHANGE = 0.5, 0.0625, 0.001
BLOCK = 1024 / clicks.RATE
PACKETS = 200  # In each second.
CABLE_MS = 0.05  # An assumption for a way without netem.
MARGIN_MS = 0.5  # The first real runs, without netem, were at most 0.3 ms apart.
# Phases change at a slightly unknown moment, which can move clicks across.
MARGIN_CLICKS = 2


class Way:
    """What netem does to the packets that go one way."""

    def __init__(self, chance):
        self.chance, self.burst = chance, False

    def lost(self, values):
        if 'burst_percent' in values:
            begins, ends = values['burst_percent']
            if self.chance.random() * 100 < (ends if self.burst else begins):
                self.burst = not self.burst
            return self.burst
        self.burst = False
        return self.chance.random() * 100 < values.get('loss_percent', 0)

    def delay(self, values):
        if self.chance.random() * 100 < values.get('reorder_percent', 0):
            return CABLE_MS
        jitter = values.get('jitter_ms', 0)
        return CABLE_MS + values.get('delay_ms', 0) + self.chance.uniform(-jitter, jitter)


class Speaker:
    """The true difference of the clocks is 0, so whatever is estimated is wrong."""

    def __init__(self, chance, steps):
        self.to, self.back = Way(chance), Way(chance)  # From the player, and to it.
        self.upper = self.lower = self.early = None
        self.learned, self.asks, self.waiting = 0, chance.uniform(0, ASK_EVERY), []
        # For each packet of music, whether it was lost.
        self.music = [self.to.lost(values.get('to', {}))
                      for values, seconds in steps for _ in range(round(seconds * PACKETS))]

    def estimate(self, now):
        """How early this speaker plays, and the error it knows of, in ms."""
        upper = self.upper[1] + AGEING * (now - self.upper[0])
        lower = self.lower[1] - AGEING * (now - self.lower[0])
        return (upper + lower) / 2, (upper - lower) / 2 + AGEING * LEAD

    def hear(self, asked, there, back):
        now = asked + (there + back) / 1000
        if self.upper is None or self.upper[1] + AGEING * (now - self.upper[0]) >= there + AGEING * (now - asked):
            self.upper = asked, there
        if self.lower is None or self.lower[1] - AGEING * (now - self.lower[0]) <= -back:
            self.lower = now, -back

    def turn(self, now, values):
        """Ask, hear, and write one block. `early` is None while silent."""
        if now >= self.asks:
            self.asks += ASK_EVERY
            packet = min(int(now * PACKETS), len(self.music) - 1)
            if not self.back.lost(values.get('from', {})) and not self.music[packet]:
                there, back = self.back.delay(values.get('from', {})), self.to.delay(values.get('to', {}))
                self.waiting.append((now + (there + back) / 1000, now, there, back))
        for answer in sorted(self.waiting):
            if answer[0] <= now:
                self.waiting.remove(answer)
                self.hear(*answer[1:])
        if self.upper is None:
            return
        due, error = self.estimate(now)
        if error > MAX_ERROR_MS:
            self.early = None
            return
        if self.early is None or abs(self.early - due) > MAX_OFF_MS:
            self.early = due
        behind = (due - self.early) / 1000
        change = behind * PULL + self.learned
        if abs(change) < MAX_CHANGE:
            self.learned += behind * LEARN * BLOCK
        self.early += max(-MAX_CHANGE, min(MAX_CHANGE, change)) * BLOCK * 1000

    def plays(self, now):
        """Whether a whole click that begins now can be heard."""
        first = (now - LEAD) * PACKETS
        last = first + clicks.CODE * PACKETS / clicks.RATE
        return self.early is not None and not any(self.music[max(0, int(first)):int(last) + 1])


def once(steps, seed):
    """For each phase, all differences at clicks and the number of clicks not heard."""
    chance = random.Random(seed)
    ways = [[(step.get('network', {}).get(name, {}), step['seconds']) for step in steps]
            for name in compare.SPEAKERS]
    speakers = [Speaker(chance, way) for way in ways]
    now, click = 0, clicks.LEAD_IN / clicks.RATE + LEAD + chance.uniform(0, 0.5)
    result = []
    for index, step in enumerate(steps):
        end, differences, missed = now + step['seconds'], [], 0
        while now < end:
            for speaker, way in zip(speakers, ways):
                speaker.turn(now, way[index][0])
            if now >= click:
                click += clicks.SPACING / clicks.RATE
                if all(speaker.plays(now) for speaker in speakers):
                    differences.append(speakers[0].early - speakers[1].early)
                else:
                    missed += 1
            now += BLOCK
        result.append((differences, missed))
    return result


def predict(plan, times):
    """The widest range of `times` made-up runs, with the margins."""
    runs = [once(plan['steps'], seed) for seed in range(times)]
    result = {}
    for index, step in enumerate(plan['steps']):
        differences = [one for run in runs for one in run[index][0]]
        missed = [run[index][1] for run in runs]
        result[step['phase']] = {
            'signed_ms': [floor((min(differences) - MARGIN_MS) * 10) / 10,
                          ceil((max(differences) + MARGIN_MS) * 10) / 10],
            'not_measured': [max(0, min(missed) - MARGIN_CLICKS), max(missed) + MARGIN_CLICKS],
        }
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('plan', type=Path)
    parser.add_argument('--times', type=int, default=200, help='number of made-up runs')
    args = parser.parse_args()
    for phase, values in predict(json.loads(args.plan.read_text(encoding='utf-8')), args.times).items():
        print(f'{phase}: {json.dumps(values)}')


if __name__ == '__main__':
    main()
