# SPDX-License-Identifier: Apache-2.0
"""How far apart two outputs may be. Fixed on 24 December 2026, before any run.

Never loosen a value after a run. Another value is another decision, with a date.
"""

from math import ceil
from statistics import median

DUE_PART = 95  # Per cent of all clicks that were due. One not heard twice counts as failed.
FLOOR_MS = 5  # Without this, nothing is published.
GOAL_MS = 1
NEVER_MS = 15
LEAST_MINUTES = 60  # After the second output joined.
# No slow drift: the middle of each ten minutes against that of the first ten.
DRIFT_MS = 1
DRIFT_MINUTES = 10


def percentile(values, part):
    return sorted(values)[ceil(part * len(values) / 100) - 1]


def word(surely_kept, maybe_kept):
    return 'kept' if surely_kept else 'undecided' if maybe_kept else 'broken'


def drift(clicks, minutes, unsure_ms):
    """Largest distance of the middle of any ten minutes from the first, and what it means."""
    middles = []
    begin = 0
    while begin < minutes:
        # The last part may overlap the one before it, so that it is ten minutes long too.
        low = max(0, min(begin, minutes - DRIFT_MINUTES))
        part = [difference for minute, difference in clicks if low <= minute <= low + DRIFT_MINUTES]
        heard = [difference for difference in part if difference is not None]
        if not heard or 100 * len(heard) < DUE_PART * len(part):
            return None, 'undecided'
        middles.append(median(heard))
        begin += DRIFT_MINUTES
    if len(middles) < 2:
        return None, 'undecided'
    largest = max((middle - middles[0] for middle in middles), key=abs)
    return largest, word(abs(largest) + unsure_ms <= DRIFT_MS, abs(largest) - unsure_ms <= DRIFT_MS)


def judge(clicks, unsure_ms, unsure_drift_ms, is_proved=True):
    """`clicks` has (minute, difference in ms) of each click that was due, in order. The
    difference is None if one of the outputs was not heard.

    A limit is kept only if it is kept with the uncertainty added, and broken only if it is
    broken with the uncertainty taken away. Everything else is `undecided`. Before a whole
    hour, and if it is not proved who played the clicks, nothing is kept.
    """
    heard = [minute for minute, difference in clicks if difference is not None]
    minutes = heard[-1] - heard[0] if heard else 0
    sizes = [abs(difference) for _, difference in clicks if difference is not None]
    is_all_heard = len(sizes) == len(clicks)

    def part_within(limit, unsure):
        return 100 * sum(size + unsure <= limit for size in sizes) >= DUE_PART * len(clicks)

    largest = max(sizes, default=0)
    drifted, drift_word = drift(clicks, minutes, unsure_drift_ms)
    result = {
        'floor': word(part_within(FLOOR_MS, unsure_ms), part_within(FLOOR_MS, -unsure_ms)),
        'goal': word(part_within(GOAL_MS, unsure_ms), part_within(GOAL_MS, -unsure_ms)),
        # Nobody knows how late a click was that was not heard.
        'never': word(is_all_heard and largest + unsure_ms <= NEVER_MS,
                      largest - unsure_ms <= NEVER_MS),
        'drift': drift_word,
    }
    long_enough = minutes >= LEAST_MINUTES
    if not long_enough or not is_proved:
        result = {name: 'undecided' if value == 'kept' else value for name, value in result.items()}
    kept = all(result[name] == 'kept' for name in ('floor', 'never', 'drift'))
    return {**result, 'drift_ms': drifted, 'minutes_heard': round(minutes, 2),
            'long_enough': long_enough, 'may_be_published': kept and long_enough and is_proved}
