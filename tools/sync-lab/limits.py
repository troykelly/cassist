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
# No slow drift: the middle of the last ten minutes against that of the first ten.
DRIFT_MS = 1
DRIFT_MINUTES = 10


def percentile(values, part):
    return sorted(values)[ceil(part * len(values) / 100) - 1]


def judge(found, due, minutes, unsure_ms):
    """`found` has (minute, difference in ms) of each click that both outputs played.

    A limit is kept only if it is kept with the uncertainty added, and broken only if it is
    broken with the uncertainty taken away. Everything else is `undecided`.
    """
    sizes = [abs(difference) for _, difference in found]

    def part_within(limit, unsure):
        return 100 * sum(size + unsure <= limit for size in sizes) >= DUE_PART * due

    def word(surely_kept, maybe_kept):
        return 'kept' if surely_kept else 'undecided' if maybe_kept else 'broken'

    ends = [[difference for minute, difference in found if low <= minute < high]
            for low, high in ((0, DRIFT_MINUTES), (minutes - DRIFT_MINUTES, minutes + 1))]
    is_known = all(ends) and minutes >= 2 * DRIFT_MINUTES
    drift = median(ends[1]) - median(ends[0]) if is_known else None
    largest = max(sizes, default=None)
    result = {
        'long_enough': minutes >= LEAST_MINUTES,
        'floor': word(part_within(FLOOR_MS, unsure_ms), part_within(FLOOR_MS, -unsure_ms)),
        'goal': word(part_within(GOAL_MS, unsure_ms), part_within(GOAL_MS, -unsure_ms)),
        'never': 'undecided' if largest is None else
                 word(largest + unsure_ms <= NEVER_MS, largest - unsure_ms <= NEVER_MS),
        # A fixed error of the method is the same at both ends.
        'drift': 'undecided' if drift is None else
                 word(abs(drift) <= DRIFT_MS, False),
        'drift_ms': drift,
    }
    kept = all(result[name] == 'kept' for name in ('floor', 'never', 'drift'))
    result['may_be_published'] = kept and result['long_enough']
    return result
