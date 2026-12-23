# SPDX-License-Identifier: Apache-2.0
"""Check that the network of a run did what its plan says, by what the kernel counted."""

import json
from math import sqrt

# From the player to a speaker go music and answers, the other way only questions.
WAYS = ('to', 'from')
# Packets in each second that must at least pass: 200 of music, and 5 questions.
FEWEST = {'to': 200 * 0.8, 'from': 5 * 0.8}
# A phase begins some milliseconds before its network is set. So many packets can
# still meet the network of the phase before, or the clean one in between.
SWITCHING = 15
SURE = 5  # Standard deviations. Chance alone goes further once in a million times.


def settings(options):
    """What netem says it does, in the words of a plan. Zero if it does not do it."""
    delay, burst = options.get('delay', {}), options.get('loss-gemodel', {})
    # An old value for overtaking stays visible. It acts only with a gap.
    reorder = options.get('reorder', {}) if options.get('gap') else {}
    return {'delay_ms': delay.get('delay', 0) * 1000, 'jitter_ms': delay.get('jitter', 0) * 1000,
            'loss_percent': options.get('loss-random', {}).get('loss', 0) * 100,
            'burst_begins': burst.get('p', 0) * 100, 'burst_ends': burst.get('r', 0) * 100,
            'reorder_percent': reorder.get('reorder', 0) * 100}


def planned(values):
    begins, ends = values.get('burst_percent', (0, 0))
    return {**{key: values.get(key, 0) for key in ('delay_ms', 'jitter_ms', 'loss_percent', 'reorder_percent')},
            'burst_begins': begins, 'burst_ends': ends}


def share(values):
    """The part of all packets to be lost, and how much bursts widen its spread."""
    if 'burst_percent' in values:
        begins, ends = (one / 100 for one in values['burst_percent'])
        return begins / (begins + ends), (2 - begins - ends) / (begins + ends)
    return values.get('loss_percent', 0) / 100, 1


def differs(count, total, part, spread=1):
    """Whether `count` of `total` packets cannot be chance if `part` is planned."""
    return abs(count - total * part) > SWITCHING + SURE * sqrt(total * part * (1 - part) * spread)


def check(steps, lines, speakers):
    """For each phase what the network did, and in words what differs from the plan.

    Each line of `network.jsonl` was written before the network was set for the
    phase that it names. So a phase lies between its own line and the next one, and
    its options are in the next one.
    """
    names = [step['phase'] for step in steps]
    if [line['before'] for line in lines] != [*names, 'end']:
        raise ValueError('network.jsonl does not fit the plan')
    did, wrong = {}, []
    for step, before, after in zip(steps, lines, lines[1:]):
        did[step['phase']] = phase = {}
        for speaker in speakers:
            for way in WAYS:
                name = f'{way} {speaker}'
                values = step.get('network', {}).get(speaker, {}).get(way, {})
                passed, lost, overtook = (after[name][key] - before[name][key]
                                          for key in ('packets', 'drops', 'requeues'))
                # The kernel counts lost packets apart from those that passed.
                sent = passed + lost
                phase[name] = {'sent': sent, 'lost': lost, 'overtook': overtook}
                where = f'{step["phase"]}: the network {name}'
                real, plan = settings(after[name]['options']), planned(values)
                for key, value in plan.items():
                    if abs(real[key] - value) > 0.001 + value / 1000:
                        wrong.append(f'{where} had {key} {real[key]:g} and not {value:g}')
                if sent < FEWEST[way] * step['seconds']:
                    wrong.append(f'{where} carried only {sent} packets')
                if differs(lost, sent, *share(values)):
                    wrong.append(f'{where} lost {lost} of {sent} packets, which does not fit the plan')
                if differs(overtook, passed, values.get('reorder_percent', 0) / 100):
                    wrong.append(f'{where} let {overtook} of {passed} packets overtake, '
                                 'which does not fit the plan')
    return did, wrong


def load(folder, plan):
    """The lines of a run, or None for a recording from before there were any."""
    path = folder / 'network.jsonl'
    if not path.exists() and not any('network' in step for step in plan['steps']):
        return None
    with path.open(encoding='utf-8') as lines:
        return [json.loads(line) for line in lines]
