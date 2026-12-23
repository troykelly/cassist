# SPDX-License-Identifier: Apache-2.0
"""Compare when two speakers played each click of a run made by run_speakers.py."""

import argparse
import json
import sys
from bisect import bisect_right
from math import ceil
from pathlib import Path
from statistics import median

import analyze
import clicks
import loopback
import network
import words

SPEAKERS = ('speaker_0', 'speaker_1')
# A speaker reads between the samples, which can move an edge by up to one frame.
EDGE_FRAMES = 2
# What speakers may say in a phase. Older predictions do not name it.
WORDS = tuple(f'words_{speaker}' for speaker in SPEAKERS)
# And what they must say at some moment of it.
MUST_SAY = tuple(f'must_say_{speaker}' for speaker in SPEAKERS)
# With fewer clicks, p95 or p99 would just be the largest value under another name.
FEWEST = {'p95': 20, 'p99': 100}
# Beside the tolerance of its own, each phase is held against this one.
COMMON_LIMIT_MS = 15
# A speaker corrects at most 1 ms in a second, and so from click to click:
CORRECTION_MS = 0.5
# More than this is a jump.
JUMP_MS = 2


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


def predictions(plan, rules):
    """What the plan foretells for an engine with these rules, for each phase."""
    return plan.get('predictions', {}).get(rules, {})


def tolerances(plan, rules=None):
    """The tolerance of each phase, all fixed in the plan."""
    return {step['phase']: predictions(plan, rules).get(step['phase'], plan)['tolerance_ms']
            for step in plan['steps']}


def jumps(differences):
    """How often a click differs by a jump from the last one before it that was heard.

    None stands for a lost click. The slow correction goes on meanwhile, so each one
    allows for a little more.
    """
    count, last, allowed = 0, None, JUMP_MS
    for one in differences:
        if one is None:
            allowed += CORRECTION_MS
            continue
        count += last is not None and abs(one - last) > allowed
        last, allowed = one, JUMP_MS
    return count


def as_expected(expect, phase):
    """Whether what the plan foretold came true. None if there is nothing to compare."""
    def fits(name, *values):
        low, high = expect[name]
        return all(low <= value <= high for value in values)

    heard = phase['signed_ms'] is not None
    return {'signed_ms': fits('signed_ms', *phase['signed_ms']) if heard else None,
            'median_ms': fits('median_ms', phase['median_ms']) if heard else None,
            'jumps': fits('jumps', phase['jumps']),
            **{f'lost_{speaker}': fits(f'lost_{speaker}', phase['clicks'] - phase['speakers'][speaker].get('ok', 0))
               for speaker in SPEAKERS},
            **{key: None if phase[key] is None else set(phase[key]) <= set(expect[key])
               for key in WORDS if key in expect},
            **{must: None if phase[key] is None else set(expect[must]) <= set(phase[key])
               for must, key in zip(MUST_SAY, WORDS) if must in expect},
            **({'settles': fits_later(expect['settles'], phase['settled'])} if expect.get('settles') else {})}


def fits_later(expect, settled):
    """Whether all clicks after the foretold time are where they should be by then."""
    if settled['signed_ms'] is None:
        return None
    low, high = expect['signed_ms']
    return all(low <= value <= high for value in settled['signed_ms'])


def verdict(skews, tolerance_ms, unsure):
    """How many differences are within a tolerance, given how unsure each one is."""
    limit = int(tolerance_ms * clicks.RATE / 1000)
    within = sum(abs(skew) <= limit - unsure for skew in skews)
    outside = sum(abs(skew) > limit + unsure for skew in skews)
    return {'tolerance_ms': tolerance_ms, 'surely_within_tolerance': within,
            'surely_outside_tolerance': outside, 'undecided': len(skews) - within - outside}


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


def warnings(phases, damaged, unsure_ms):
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
        for limit in (phase, phase['against_common_limit']):
            outside, undecided = limit['surely_outside_tolerance'], limit['undecided']
            if outside or undecided:
                result.append(f'{name}: {outside} clicks OUTSIDE {limit["tolerance_ms"]} ms, '
                              f'and {undecided} undecided')
            if limit['tolerance_ms'] == COMMON_LIMIT_MS:
                break  # Both are the same.
    for name, phase in phases.items():
        for key, came_true in phase.get('as_expected', {}).items():
            if came_true is False and key in MUST_SAY:
                speaker = key.removeprefix('must_say_')
                unsaid = set(phase['expected'][key]) - set(phase[f'words_{speaker}'])
                result.append(f'{name}: {speaker} NEVER SAID {", ".join(sorted(unsaid))}, as the plan foretold')
            elif came_true is False and key == 'settles':
                low, high = phase['expected'][key]['signed_ms']
                settled = phase['settled']
                result.append(f'{name}: NOT SETTLED after {settled["after_s"]} s: signed_ms is '
                              f'{settled["signed_ms"]}, but the plan foretold {low} to {high} '
                              f'(this method can be wrong by {unsure_ms} ms)')
            elif came_true is False and key in WORDS:
                result.append(f'{name}: {key.removeprefix("words_")} said {phase[key]}, '
                              f'but the plan foretold only {phase["expected"][key]}')
            elif came_true is False:
                low, high = phase['expected'][key]
                real = phase.get(key) if key in phase else (
                    phase['clicks'] - phase['speakers'][key.removeprefix('lost_')].get('ok', 0))
                note = f' (this method can be wrong by {unsure_ms} ms)' if key.endswith('_ms') else ''
                result.append(f'{name}: {key} is {real}, but the plan foretold {low} to {high}{note}')
    for name, phase in phases.items():
        for speaker, key in zip(SPEAKERS, WORDS):
            if trouble := sorted(set(phase[key] or ()) - words.NORMAL):
                result.append(f'{name}: {speaker} reported {", ".join(trouble)}')
        heard = phase['clicks'] - phase['not_measured']
        if phase['claims'] and any(key in phase.get('expected', {}) for key in WORDS) and (
                unclaimed := heard - phase['claims']['clicks_with_a_claim']):
            result.append(f'{name}: {unclaimed} of {heard} measured clicks had NO CLAIM to check')
        if (claims := phase['claims']) and claims['claimed_less_than_measured']:
            result.append(f'{name}: the speakers CLAIMED LESS THAN MEASURED at '
                          f'{claims["claimed_less_than_measured"]} clicks, up to {claims["worst_ms"]} ms apart')
    for speaker, count in damaged.items():
        if count:
            result.append(f'{speaker}: {count} damaged clicks at an unknown time, in no phase')
    return result


def milliseconds(frames):
    return round(frames * 1000 / clicks.RATE, 1)


def compare(run, readings, streams, counted=None, lines=None):
    step, cards = loopback.time_base(readings)
    unsure = uncertainty(step, cards)
    plan, rules = run['plan'], run.get('rules')
    allowed = tolerances(plan, rules)
    strict = {name: strictest(tolerance, unsure) for name, tolerance in allowed.items()}
    expected = predictions(plan, rules)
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

    said = [words.Said(lines, index, step) for index in range(len(SPEAKERS))] if lines else None
    phases = {}
    for name, begin, finish in zip(names, begins, [*begins[1:], end]):
        rows = [row for row in result['markers'] if row['phase'] == name]
        skews = [row['skew_frames'] for row in rows if row['skew_frames'] is not None]
        counts = {speaker: {'damaged': sum(phase_at(at) == name for at in damaged)}
                  for speaker, (_, damaged) in zip(SPEAKERS, found)}
        for marker in markers:
            if marker['phase'] == name:
                for speaker, output in marker['outputs'].items():
                    status = output['status']
                    counts[speaker][status] = counts[speaker].get(status, 0) + 1
        sizes = analyze.percentiles(skews, clicks.RATE)
        phases[name] = {
            'clicks': len(rows), **verdict(skews, allowed[name], unsure),
            'not_measured': len(rows) - len(skews),
            'against_common_limit': verdict(skews, COMMON_LIMIT_MS, unsure),
            'difference_ms': sizes and {key: round(value, 1) for key, value in sizes.items()
                                        if len(skews) >= FEWEST.get(key, 1)},
            'signed_ms': [milliseconds(min(skews)), milliseconds(max(skews))] if skews else None,
            'median_ms': milliseconds(median(skews)) if skews else None,
            'jumps': jumps([row['skew_frames'] and row['skew_frames'] * 1000 / clicks.RATE for row in rows]),
            'speakers': counts,
            **{key: said and said[index].between(begin, finish) for index, key in enumerate(WORDS)},
            'settled': None,
            'claims': said and words.broken(
                said, [(row['skew_frames'], [marker['outputs'][speaker]['frame'] for speaker in SPEAKERS])
                       for marker, row in zip(markers, result['markers'])
                       if row['phase'] == name and row['skew_frames'] is not None], clicks.RATE, unsure),
        }
        if later := expected.get(name, {}).get('settles'):
            skews = [row['skew_frames'] for row in rows if row['skew_frames'] is not None
                     and row['frame'] >= begin + later['after_s'] * clicks.RATE]
            phases[name]['settled'] = {'after_s': later['after_s'], 'clicks': len(skews), 'signed_ms': [
                milliseconds(min(skews)), milliseconds(max(skews))] if skews else None}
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
    did, wrong = None, []
    if counted:
        did, wrong = network.check(plan['steps'], counted, SPEAKERS)
    elif any({'network', 'loss_percent'} & set(step) for step in plan['steps']):
        wrong = ['the network: NOT KNOWN whether it did what the plan says']
    if any(key in phase for phase in expected.values() for key in WORDS):
        silent = [speaker for index, speaker in enumerate(SPEAKERS)
                  if not said or not any(word for word, *_ in said[index].spans)]
        wrong += [f'{speaker}: NOTHING IT SAID was recorded, so its word is not checked' for speaker in silent]
    unsure_ms = ceil(unsure * 10000 / clicks.RATE) / 10
    return {
        'warnings': wrong + warnings(phases, unplaced, unsure_ms),
        'plan': plan, 'rules': rules, 'machine': run['machine'],
        'driver_step_ms': milliseconds(step),
        'uncertainty_ms': unsure_ms,
        'phases': phases, 'drift': drift, 'recovery': recovery,
        'damaged_at_unknown_time': unplaced,
        'network': did,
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
            report = compare(run, readings, (first, second), network.load(Path(args.run), run['plan']),
                             words.load(Path(args.run)))
    except (KeyError, OSError, ValueError) as exc:
        parser.exit(2, f'no result: {exc}\n')
    for warning in report['warnings']:
        print(f'WARNING: {warning}', file=sys.stderr)
    json.dump(report, sys.stdout, indent=2, allow_nan=False)
    print()


if __name__ == '__main__':
    main()
