# SPDX-License-Identifier: Apache-2.0
"""Compare when two speakers played each click of a run made by run_speakers.py."""

import argparse
import json
import sys
from bisect import bisect_right
from math import ceil
from pathlib import Path

import analyze
import clicks
import loopback

SPEAKERS = ('speaker_0', 'speaker_1')
# A speaker reads between the samples, which can move an edge by up to one frame.
EDGE_FRAMES = 2
# With fewer clicks, p95 or p99 would just be the largest value under another name.
FEWEST = {'p95': 20, 'p99': 100}


class NoGaps:
    """The captures are whole: `loopback.time_base` refuses any other."""

    @staticmethod
    def has_gap(first, last):
        return False


def uncertainty(step, cards):
    """Most by which a difference between two cards can be wrong, in frames.

    The driver hands over one step of frames at once. So the place of a click
    within a step says nothing about time.
    """
    return step + EDGE_FRAMES + sum(card.error for card in cards)


def strictest(tolerance_ms, unsure):
    """The largest measured difference that is within the tolerance for certain."""
    frames = int(tolerance_ms * clicks.RATE / 1000) - unsure
    if frames < 0:
        raise ValueError('the tolerance is smaller than the uncertainty of this method')
    return frames


def tolerances(plan):
    """The tolerance of each phase, all fixed in the plan."""
    return {step['phase']: step.get('tolerance_ms', plan['tolerance_ms']) for step in plan['steps']}


def as_expected(expect, phase):
    """Whether what the plan foretold came true. None if there is nothing to compare."""
    def between(low, high, value):
        return low <= value <= high

    signed = phase['signed_ms']
    return {'signed_ms': signed and all(between(*expect['signed_ms'], value) for value in signed),
            'not_measured': between(*expect['not_measured'], phase['not_measured'])}


def arrivals(stream, card, count):
    """What one card played: a result for each number, and when it was damaged.

    The time of a damaged click is None if the card cannot tell it.
    """
    heard, damaged = {}, []
    for frame, number in clicks.find(stream):
        at = card.time(frame)
        if number is None or number >= count:
            damaged.append(at)
        elif number in heard:
            heard[number] = {'status': 'ambiguous'}
        elif at is None:
            heard[number] = {'status': 'time_unknown'}
        else:
            heard[number] = {'status': 'ok', 'frame': at}
    return heard, damaged


def schedule(cards, count):
    """When each click was due, more or less: only to find its phase."""
    known = {}
    for number in range(count):
        times = [card[number]['frame'] for card in cards
                 if card.get(number, {}).get('status') == 'ok']
        if times:
            known[number] = min(times)
    if not known:
        raise ValueError('no click was heard on any card')
    near = min(known)
    result = []
    for number in range(count):
        near = number if number in known else near
        result.append(known[near] + (number - near) * clicks.SPACING)
    return result


def warnings(phases, damaged):
    """What nobody may overlook, in words."""
    result = []
    for name, phase in phases.items():
        due, lost = phase['clicks'], phase['not_measured']
        if not due:
            result.append(f'{name}: NOTHING MEASURED, no click was due')
        elif lost == due:
            result.append(f'{name}: NOTHING MEASURED, none of {due} clicks was heard on both speakers')
        elif lost:
            result.append(f'{name}: {lost} of {due} clicks NOT MEASURED. '
                          f'The differences are only about the other {due - lost}')
    for name, phase in phases.items():
        for key, came_true in phase.get('as_expected', {}).items():
            if came_true is False:
                result.append(f'{name}: {key} is not as the plan foretold')
    for speaker, count in damaged.items():
        if count:
            result.append(f'{speaker}: {count} damaged clicks at an unknown time, in no phase')
    return result


def milliseconds(frames):
    return round(frames * 1000 / clicks.RATE, 1)


def compare(run, readings, streams):
    step, cards = loopback.time_base(readings)
    unsure = uncertainty(step, cards)
    allowed = tolerances(run['plan'])
    strict = {name: strictest(tolerance, unsure) for name, tolerance in allowed.items()}
    expected = {step['phase']: step['expect'] for step in run['plan']['steps'] if 'expect' in step}
    found = [arrivals(stream, card, run['clicks']) for stream, card in zip(streams, cards)]
    names = [phase['phase'] for phase in run['phases']]
    begins = [phase['tick'] * step for phase in run['phases']]
    end = run['end_tick'] * step

    def phase_at(time):
        return names[bisect_right(begins, time) - 1] if time is not None and begins[0] <= time < end else None

    markers = []
    for number, due in enumerate(schedule([heard for heard, _ in found], run['clicks'])):
        if phase := phase_at(due):
            outputs = {name: heard.get(number, {'status': 'missing'})
                       for name, (heard, _) in zip(SPEAKERS, found)}
            markers.append({'number': number, 'frame': due, 'phase': phase, 'reference': {'frame': due},
                            'outputs': outputs})
    markers.sort(key=lambda marker: marker['frame'])
    config = {'recovery_streak': run['plan']['recovery_clicks'],
              'events': [{'frame': begin, 'label': name} for begin, name in zip(begins, names)]}
    pair = {'a': SPEAKERS[0], 'b': SPEAKERS[1], 'target_frames': 0, 'tolerance_frames': 0}
    result = analyze.pair_report(pair, markers, NoGaps, config, clicks.RATE)
    # `analyze` knows one tolerance for all. Here each phase has its own.
    for row in result['markers']:
        if row['within_tolerance'] is not None:
            row['within_tolerance'] = abs(row['skew_frames']) <= strict[row['phase']]
    recovered = analyze.recovery(result['markers'], config['events'], config['recovery_streak'],
                                 clicks.RATE, NoGaps)

    phases = {}
    for name in names:
        rows = [row for row in result['markers'] if row['phase'] == name]
        skews = [row['skew_frames'] for row in rows if row['skew_frames'] is not None]
        counts = {speaker: {'damaged': sum(phase_at(at) == name for at in damaged)}
                  for speaker, (_, damaged) in zip(SPEAKERS, found)}
        for marker in markers:
            if marker['phase'] == name:
                for speaker, output in marker['outputs'].items():
                    status = output['status']
                    counts[speaker][status] = counts[speaker].get(status, 0) + 1
        within = sum(abs(skew) <= strict[name] for skew in skews)
        loose = int(allowed[name] * clicks.RATE / 1000) + unsure
        outside = sum(abs(skew) > loose for skew in skews)
        sizes = analyze.percentiles(skews, clicks.RATE)
        phases[name] = {
            'tolerance_ms': allowed[name], 'clicks': len(rows),
            'surely_within_tolerance': within, 'surely_outside_tolerance': outside,
            'undecided': len(skews) - within - outside, 'not_measured': len(rows) - len(skews),
            'difference_ms': sizes and {key: round(value, 1) for key, value in sizes.items()
                                        if len(skews) >= FEWEST.get(key, 1)},
            'signed_ms': [milliseconds(min(skews)), milliseconds(max(skews))] if skews else None,
            'speakers': counts,
        }
        if name in expected:
            phases[name].update(expected=expected[name], as_expected=as_expected(expected[name], phases[name]))
    # The longest stretch of each phase without a missing click.
    longest = {}
    for stretch in result['drift']:
        if stretch['count'] > longest.get(stretch['phase'], {'count': 0})['count']:
            longest[stretch['phase']] = stretch
    drift = []
    for stretch in longest.values():
        length = stretch['last_marker'] - stretch['first_marker']
        drift.append({
            'phase': stretch['phase'], 'clicks': stretch['count'],
            'seconds': round(length / clicks.RATE), 'ppm': round(stretch['ppm'], 1),
            # The most a fitted line can tilt if every point is off by `unsure`.
            'uncertainty_ppm': ceil(3 * unsure / length * 1e7) / 10,
        })
    recovery = []
    for entry in recovered:
        # A later click can be off again, so "recovered" alone could mislead.
        late = [marker for marker, row in zip(markers, result['markers'])
                if row['phase'] == entry['label'] and not row['within_tolerance']]
        last = late and {'number': late[-1]['number'],
                         'seconds': round((late[-1]['frame'] - entry['event_frame']) / clicks.RATE, 1)}
        recovery.append({'after': entry['label'], 'status': entry['status'],
                         'seconds': round(entry['time_ms'] / 1000, 1) if 'time_ms' in entry else None,
                         'last_click_not_surely_in_sync': last or None})
    unplaced = {speaker: damaged.count(None) for speaker, (_, damaged) in zip(SPEAKERS, found)}
    return {
        'warnings': warnings(phases, unplaced),
        'plan': run['plan'], 'machine': run['machine'],
        'driver_step_ms': milliseconds(step),
        'uncertainty_ms': ceil(unsure * 10000 / clicks.RATE) / 10,
        'phases': phases, 'drift': drift, 'recovery': recovery,
        'damaged_at_unknown_time': unplaced,
    }


def load(folder):
    """Read a run and refuse one that the runner called failed."""
    folder = Path(folder)
    run = json.loads((folder / 'run.json').read_text(encoding='utf-8'))
    if run.get('finished') is not True or run.get('end_tick') is None:
        raise ValueError('this run did not finish')
    if run.get('clean_up_complete') is not True:
        raise ValueError('the clean-up of this run failed')
    with (folder / 'readings.jsonl').open(encoding='utf-8') as lines:
        readings = [json.loads(line) for line in lines]
    raws = [folder / f'card-{index}.raw' for index in range(len(SPEAKERS))]
    for index, raw in enumerate(raws):
        if not any(entry['cards'][index][1] >= run['end_tick'] for entry in readings):
            raise ValueError('there is no reading from the end of the run')
        needed = max((entry['cards'][index][0] for entry in readings
                      if entry['cards'][index][1] <= run['end_tick']), default=0)
        if raw.stat().st_size < needed * loopback.FRAME_BYTES:
            raise ValueError(f'{raw.name} is shorter than the run')
    return run, readings, raws


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('run', help='folder that run_speakers.py made')
    args = parser.parse_args()
    try:
        run, readings, raws = load(args.run)
        with raws[0].open('rb') as first, raws[1].open('rb') as second:
            report = compare(run, readings, (first, second))
    except (KeyError, OSError, ValueError) as exc:
        parser.exit(2, f'no result: {exc}\n')
    for warning in report['warnings']:
        print(f'WARNING: {warning}', file=sys.stderr)
    json.dump(report, sys.stdout, indent=2, allow_nan=False)
    print()


if __name__ == '__main__':
    main()
