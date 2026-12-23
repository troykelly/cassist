# SPDX-License-Identifier: Apache-2.0
"""Foretell the result of a plan from the rules of the speaker program, before a run.

It knows no sound card, no busy processor and no real network. The margins are for them.
Never change a prediction because of a result: add a set of rules for the new engine.
"""

import argparse
import json
import random
from collections import Counter
from concurrent.futures import ProcessPoolExecutor
from dataclasses import dataclass
from functools import partial
from math import ceil, floor
from pathlib import Path
from statistics import median

import clicks
import compare
import words


@dataclass(frozen=True)
class Rules:
    """What an engine does, from `shared_time.rs` and `speaker/{mod,speed}.rs`."""

    silent_above_ms: float  # A speaker falls silent if its time can be more wrong,
    starts_below_ms: float  # and begins only if it is better known than this.
    jump_above_ms: float = 5  # More than this is made up for at once, less slowly.
    ageing: float = 0.5  # What it knows about the time gets worse by so many ms a second.
    ask_every: float = 0.2
    lead: float = 0.5  # Music is sent so many seconds before it is due.
    pull: float = 0.5  # How a speaker corrects its speed.
    learn: float = 0.0625
    max_change: float = 0.001
    # Lost packets are asked for, if so many tries are allowed for each.
    tries: int = 0
    overtaken: int = 4  # Only if so many later packets are here is one lost.
    too_soon: float = 0.03  # Not for what must be written within this time.
    look_every: float = 0.021
    patience: float = 0.06  # Between two tries for one packet.
    most: int = 25  # Packets asked for at once,
    one_more: float = 0.02  # and one more in each such time.
    claims: bool = False  # It says how far it can be from the right moment.
    calm: float = 10  # A better word must be true for so long before it is said.


# For each engine that behaves differently, one entry. The names are used in the plans.
RULES = {
    # Engine 695270de.
    'silent-above-10-ms': Rules(silent_above_ms=10, starts_below_ms=10),
    # Engine ee0258e2, also from `speaker/repair.rs`. The player sends at most 64 packets
    # at once again, and 200 a second. Two speakers never ask for so many.
    'silent-above-25-ms-asks-again': Rules(silent_above_ms=25, starts_below_ms=20, tries=3, claims=True),
}

BLOCK = 1024 / clicks.RATE
PACKETS = 200  # In each second.
WRITTEN = 0.17  # `aplay` and its pipe hold so many seconds of sound.
# With a gap just before it, a click in the first frames of a packet cannot be read.
TOO_QUIET = 6 / 240
CABLE_MS = 0.05  # An assumption for a way without netem.
# A speaker looks at its card every 21 ms, and the loopback card moves every 4 ms. So the
# best look can be up to 1 ms late, and for the whole run. That moves the median.
MARGIN_MEDIAN_MS = 1.0
MARGIN_MS = 1.5  # Single clicks can also meet a busy processor.
# A phase has settled when all its clicks stay so close to where the model ends.
SETTLED_MS = 1.0
MARGIN_SETTLED_S = 3
# A word must be said if every made-up run has it for so long. Shorter ones can be missed.
SURELY_S = 0.5
# Phases change at a slightly unknown moment, which can move clicks across.
MARGIN_CLICKS = 2
MARGIN_JUMPS = 1
UNCERTAINTY_MS = 4.1  # Of `compare.py`, if both cards run at normal speed.
SMALLEST_TOLERANCE_MS = 5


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


class Word:
    """What a speaker says about its time: a worse word at once, a better one later."""

    ORDER = list(words.CLAIMS)

    def __init__(self, calm):
        self.calm, self.said, self.better = calm, None, None

    def tell(self, now, error):
        if error is None:
            self.said, self.better = words.WAITING, None
            return
        word = next((word for word, limit in words.CLAIMS.items() if error <= limit), self.ORDER[-1])
        if self.said in self.ORDER and self.ORDER.index(word) < self.ORDER.index(self.said):
            since, worst = self.better or (now, word)
            self.better = since, max(word, worst, key=self.ORDER.index)
            if now < since + self.calm:
                return
            word = self.better[1]
        self.said, self.better = word, None


class Speaker:
    """The true difference of the clocks is 0, so whatever is estimated is wrong."""

    def __init__(self, chance, rules):
        self.rules = rules
        self.to, self.back = Way(chance), Way(chance)  # From the player, and to it.
        self.upper = self.lower = self.early = None
        self.learned, self.asks = 0, chance.uniform(0, rules.ask_every)
        self.questions, self.answers = [], []
        self.empty = True  # No music at all came for the latest block.
        self.arrives = []  # For each packet of music, when it is here. Never if it is lost.
        self.absent = {}  # Of those not here in time, how often and when they were asked for.
        self.repairs, self.allowance = chance.uniform(0, rules.look_every), 0
        # The real error can be a little larger than in this model.
        self.words = [(Word(rules.calm), extra) for extra in (0, MARGIN_MEDIAN_MS)] if rules.claims else []

    def estimate(self, now):
        """How early this speaker plays, and the error it knows of, in ms."""
        upper = self.upper[1] + self.rules.ageing * (now - self.upper[0])
        lower = self.lower[1] - self.rules.ageing * (now - self.lower[0])
        return (upper + lower) / 2, (upper - lower) / 2 + self.rules.ageing * self.rules.lead

    def hear(self, asked, there, back):
        now, ageing = asked + (there + back) / 1000, self.rules.ageing
        if self.upper is None or self.upper[1] + ageing * (now - self.upper[0]) >= there + ageing * (now - asked):
            self.upper = asked, there
        if self.lower is None or self.lower[1] - ageing * (now - self.lower[0]) <= -back:
            self.lower = now, -back

    def music(self, now, values):
        """All packets that the player has sent by now."""
        while len(self.arrives) / PACKETS <= now:
            sent = len(self.arrives) / PACKETS
            here = float('inf') if self.to.lost(values) else sent + self.to.delay(values) / 1000
            if here > sent + self.rules.overtaken / PACKETS:
                self.absent[len(self.arrives)] = 0, 0
            self.arrives.append(here)

    def ask_again(self, now, values):
        """`speaker/repair.rs`: one message with all packets that are wanted now."""
        rules = self.rules
        latest = next((n for n in range(len(self.arrives) - 1, -1, -1) if self.arrives[n] <= now), -1)
        soonest = (now + WRITTEN + rules.too_soon - rules.lead) * PACKETS
        self.absent = {n: asked for n, asked in self.absent.items() if n >= soonest and self.arrives[n] > now}
        missing = [n for n in self.absent if n <= latest - rules.overtaken]
        wanted = []
        for n in missing:
            (tries, at), full = self.absent[n], max(self.allowance, now) + rules.one_more
            if (n < missing[0] + 64 and tries < rules.tries and (not tries or now >= at + rules.patience)
                    and full <= now + rules.most * rules.one_more + 1e-9):
                self.allowance, self.absent[n] = full, (tries + 1, now)
                wanted.append(n)
        if wanted and not self.back.lost(values.get('from', {})):
            there = self.back.delay(values.get('from', {}))
            for n in wanted:
                if not self.to.lost(values.get('to', {})):
                    here = now + (there + self.to.delay(values.get('to', {}))) / 1000
                    self.arrives[n] = min(self.arrives[n], here)

    def turn(self, now, values):
        """Ask, hear, and write one block. `early` is None while silent."""
        self.music(now, values.get('to', {}))
        if now >= self.asks:
            self.asks += self.rules.ask_every
            if not self.back.lost(values.get('from', {})):
                self.questions.append((now, self.back.delay(values.get('from', {}))))
        # The network can change while a question is on its way.
        for question in list(self.questions):
            asked, there = question
            if now >= asked + there / 1000:
                self.questions.remove(question)
                if not self.to.lost(values.get('to', {})):
                    back = self.to.delay(values.get('to', {}))
                    self.answers.append((asked + (there + back) / 1000, asked, there, back))
        if self.rules.tries and self.early is not None and not self.empty and now >= self.repairs:
            self.repairs = now + self.rules.look_every
            self.ask_again(now, values)
        for answer in sorted(self.answers):
            if answer[0] <= now:
                self.answers.remove(answer)
                self.hear(*answer[1:])
        error = self.write(now)
        for word, extra in self.words:
            word.tell(now, None if error is None else error + extra)

    def write(self, now):
        """Correct the place in the music. Return how far it can be wrong, None if silent."""
        if self.upper is None:
            return None
        due, error = self.estimate(now)
        starts = self.early is None or self.empty
        if error > (self.rules.starts_below_ms if starts else self.rules.silent_above_ms):
            self.early = None
            return None
        first = (now + WRITTEN - self.rules.lead) * PACKETS
        self.empty = not any(0 <= n < len(self.arrives) and self.arrives[n] <= now
                             for n in range(int(first), int(first + BLOCK * PACKETS) + 1))
        if self.empty:
            self.early = due  # Where it begins again.
            return None
        if self.early is None or abs(self.early - due) > self.rules.jump_above_ms:
            self.early = due
        error += abs(due - self.early)
        behind = (due - self.early) / 1000
        change = behind * self.rules.pull + self.learned
        most = self.rules.max_change
        if abs(change) < most:
            self.learned += behind * self.rules.learn * BLOCK
        self.early += max(-most, min(most, change)) * BLOCK * 1000
        return error

    def plays(self, now):
        """How early a click that begins now is heard, or None if it is not."""
        first = (now - self.rules.lead) * PACKETS
        last = first + clicks.CODE * PACKETS / clicks.RATE
        if first % 1 < TOO_QUIET and self.rules.tries:
            first -= 1
        # Each packet must be here before it is written.
        whole = all(self.arrives[n] <= n / PACKETS + self.rules.lead - WRITTEN
                    for n in range(max(0, int(first)), int(last) + 1))
        return self.early if whole else None


def once(steps, seed, rules):
    """For each phase: how early each speaker plays each click, and what each one says.

    The last is for each speaker and each guess at its error: how long it says each word.
    """
    chance = random.Random(seed)
    speakers = [Speaker(chance, rules) for _ in compare.SPEAKERS]
    now, click = 0, clicks.LEAD_IN / clicks.RATE + rules.lead + chance.uniform(0, 0.5)
    result = []
    for step in steps:
        ways = [step.get('network', {}).get(name, {}) for name in compare.SPEAKERS]
        end, played = now + step['seconds'], []
        said = [[Counter() for _ in speaker.words] for speaker in speakers]
        while now < end:
            for speaker, way, counters in zip(speakers, ways, said):
                speaker.turn(now, way)
                for (word, _), counter in zip(speaker.words, counters):
                    counter[word.said] += BLOCK
            if now >= click:
                click += clicks.SPACING / clicks.RATE
                played.append([speaker.plays(now) for speaker in speakers])
            now += BLOCK
        result.append((played, said))
    return result


def differences(phase):
    """How much later the second speaker plays each click. None if one is not heard."""
    return [None if None in pair else pair[0] - pair[1] for pair in phase]


def around(values, margin):
    return [floor((min(values) - margin) * 10) / 10, ceil((max(values) + margin) * 10) / 10]


def settling(phases, seconds):
    """After how many seconds a phase stays where it ends, and where. None if never."""
    spacing = clicks.SPACING / clicks.RATE
    # Clicks come at a known pace, so the last one tells the time of the others.
    timed = [(seconds - (len(phase) - 1 - place) * spacing, one)
             for phase in phases for place, one in enumerate(differences(phase)) if one is not None]
    target = median(one for at, one in timed if at > seconds - 5) if timed else 0
    after = ceil(max((at for at, one in timed if abs(one - target) > SETTLED_MS), default=0)) + MARGIN_SETTLED_S
    # Some clicks must remain to say anything.
    if after > seconds - 5:
        return None
    return {'after_s': after, 'signed_ms': around([one for at, one in timed if at >= after], MARGIN_MS)}


def surely_said(counters):
    """Words that every made-up run has for long enough."""
    return [word for word in words.CLAIMS if all(counter[word] >= SURELY_S for counter in counters)]


def predict(plan, times, rules):
    """The widest range of `times` made-up runs, with the margins, and the tolerance."""
    # Four processes at most: other work may run on this computer.
    with ProcessPoolExecutor(4) as pool:
        runs = list(pool.map(partial(once, plan['steps'], rules=rules), range(times)))
    result = {}
    for index, step in enumerate(plan['steps']):
        phases = [run[index][0] for run in runs]
        heard = [[one for one in differences(phase) if one is not None] for phase in phases]
        signed = around([one for some in heard for one in some], MARGIN_MS)
        lost = {}
        for speaker, name in enumerate(compare.SPEAKERS):
            counts = [sum(pair[speaker] is None for pair in phase) for phase in phases]
            lost[f'lost_{name}'] = [max(0, min(counts) - MARGIN_CLICKS), max(counts) + MARGIN_CLICKS]
        result[step['phase']] = {
            'tolerance_ms': max(SMALLEST_TOLERANCE_MS, ceil(max(map(abs, signed)) + UNCERTAINTY_MS)),
            'signed_ms': signed, 'median_ms': around([median(some) for some in heard if some], MARGIN_MEDIAN_MS),
            'jumps': [0, max(compare.jumps(differences(phase)) for phase in phases) + MARGIN_JUMPS], **lost,
        }
        if rules.claims:
            for speaker, key in enumerate(compare.WORDS):
                counters = [counter for run in runs for counter in run[index][1][speaker]]
                said = set().union(*counters)
                if {words.CLAIMS[word] for word in said if word in words.CLAIMS} >= {5, 30}:
                    said |= set(words.CLAIMS)  # It can also say the word between them.
                result[step['phase']][key] = [word for word in (*words.CLAIMS, words.WAITING) if word in said]
                result[step['phase']][compare.MUST_SAY[speaker]] = surely_said(counters)
            result[step['phase']]['settles'] = settling(phases, step['seconds'])
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('plan', type=Path)
    parser.add_argument('--rules', choices=RULES, required=True, help='rules of the engine')
    parser.add_argument('--times', type=int, default=200, help='number of made-up runs')
    args = parser.parse_args()
    plan = json.loads(args.plan.read_text(encoding='utf-8'))
    # As it stands in the plan, under `predictions`.
    phases = predict(plan, args.times, RULES[args.rules]).items()
    lines = ',\n'.join(f'      {json.dumps(phase)}: {json.dumps(values)}' for phase, values in phases)
    print(f'    {json.dumps(args.rules)}: {{\n{lines}\n    }}')


if __name__ == '__main__':
    main()
