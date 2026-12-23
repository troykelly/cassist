# SPDX-License-Identifier: Apache-2.0
"""What the speakers said about their time, held against what was measured."""

import json

# How far a speaker says that it can be from the right moment, in ms.
CLAIMS = {'in_sync_within_5_ms': 5, 'in_sync_within_10_ms': 10, 'playing_within_30_ms': 30}
WAITING = 'waiting_for_player'
# `playing` is from engines that name no limit.
NORMAL = {*CLAIMS, WAITING, 'playing'}
# A speaker writes its sound at most so many seconds before it is heard, and speaks then.
AHEAD = 0.25


class Listener:
    """Reads new lines from the logs of the speakers, and between which ticks they came."""

    def __init__(self, logs):
        self.logs, self.places = logs, [0] * len(logs)
        self.ticks, self.waiting = [0, 0], []

    def began(self, speaker):
        """The program starts. What an earlier one said no longer counts."""
        self.waiting.append({'speaker': speaker, 'word': None, 'after': self.ticks[0]})

    def look(self):
        """Call this before each reading of the tick."""
        for speaker, log in enumerate(self.logs):
            if not log.exists():
                continue
            with log.open('rb') as file:
                file.seek(self.places[speaker])
                # The end of a line can still be missing.
                whole, found, _ = file.read().rpartition(b'\n')
            if found:
                self.places[speaker] += len(whole) + 1
                for word in whole.decode('utf-8', 'replace').split('\n'):
                    # Later than the last look, and that was later than the tick before it.
                    self.waiting.append({'speaker': speaker, 'word': word, 'after': self.ticks[0]})

    def tick(self, tick):
        """Everything found so far was said before this tick."""
        found = [{**line, 'before': tick} for line in self.waiting]
        self.waiting, self.ticks = [], [self.ticks[1], tick]
        return found


class Said:
    """The words of one speaker, as time spans in frames since tick 0."""

    def __init__(self, lines, speaker, step):
        own = [line for line in lines if line['speaker'] == speaker]
        self.spans = []
        for line, later in zip(own, [*own[1:], None]):
            begins, ends = (line['after'] * step, line['before'] * step), (float('inf'),) * 2
            if later:
                ends = later['after'] * step, later['before'] * step
            self.spans.append((line['word'], begins, ends))

    def between(self, begin, end):
        """Words that were surely said or in force during this time, in order."""
        return [word for word, begins, ends in self.spans if word is not None and (
            begin <= begins[0] and begins[1] <= end or begins[1] < min(end, ends[0]) and ends[0] > begin)]

    def claim(self, at, rate):
        """The widest limit that can have been in force when this sound was written."""
        words = [word for word, begins, ends in self.spans if begins[0] <= at and ends[1] >= at - AHEAD * rate]
        limits = [CLAIMS.get(word) for word in words if word != WAITING and word is not None]
        return max(limits) if limits and None not in limits else None


def broken(said, clicks, rate, unsure):
    """Hold claims against measured differences.

    `clicks` has the difference and the time on each speaker, all in frames. Only the
    difference of two speakers is measured. It can be as large as both limits together.
    """
    checked, wrong = 0, []
    for difference, times in clicks:
        limits = [one.claim(at, rate) for one, at in zip(said, times)]
        if None in limits:
            continue
        checked += 1
        if abs(difference) - unsure > sum(limits) * rate / 1000:
            wrong.append(round(abs(difference) * 1000 / rate, 1))
    return {'clicks_with_a_claim': checked, 'claimed_less_than_measured': len(wrong),
            'worst_ms': max(wrong, default=None)}


def load(folder):
    path = folder / 'words.jsonl'
    if not path.exists():
        return None
    with path.open(encoding='utf-8') as lines:
        return [json.loads(line) for line in lines]
