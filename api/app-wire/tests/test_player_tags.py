# SPDX-License-Identifier: Apache-2.0
"""The field `tags`; not a player, file or socket test."""
import json
import unittest

from jsonschema import Draft202012Validator, ValidationError
from test_local_player import SNAPSHOT_BYTES, example, validate as validate_base
from test_wire import ROOT

DOC = json.loads((ROOT / 'player-tags.schema.json').read_text())
TAGS = {'title': 'A synthetic tone', 'artist': 'One/Two', 'album': None}


def validate(value):
    Draft202012Validator({**DOC, '$ref': '#/$defs/tags'}).validate(value)


class PlayerTags(unittest.TestCase):
    def test_what_a_snapshot_may_say(self):
        for value in (None, TAGS, {**TAGS, 'title': None}, {**TAGS, 'album': '\u05e9\u05d9\u05e8'}):
            validate(value)
        for value in ({}, {**TAGS, 'year': 2026}, {**TAGS, 'title': ''}, {**TAGS, 'title': 'a\nb'},
                      {**TAGS, 'title': '\u202ea'}, {**TAGS, 'title': 'a' * 256}, {'title': 'a'}, 'a'):
            with self.subTest(value=value), self.assertRaises(ValidationError):
                validate(value)

    def test_only_a_negotiated_peer_knows_it(self):
        snapshot = example('watchEvent')['snapshot']
        validate_base('snapshot', snapshot)
        with self.assertRaises(ValidationError):
            validate_base('snapshot', {**snapshot, 'tags': None})

    def test_the_largest_snapshot_fits(self):
        """With every addition at once: each one's own test cannot tell."""
        # As the engine writes it: only quotes and backslashes take two bytes.
        event, longest = example('watchEvent'), '"' * 255
        event['sequence'] = 2**32 - 1
        event['snapshot']['track'].update(
            title=longest, trackInstance=2**53 - 1, positionMs=604_800_000, durationMs=604_800_000)
        event['snapshot']['skipped']['lastTitle'] = longest
        event['snapshot'] |= {
            'tags': dict.fromkeys(TAGS, longest), 'volume': 100,
            'modes': {'repeat': 'off', 'shuffle': False, 'applies': False},
            'preparing': {'id': 'R' * 21 + 'A', 'title': longest, 'state': 'failed', 'percent': None,
                          'error': 'source_unavailable'}}
        validate(event['snapshot']['tags'])
        size = len(json.dumps(event, ensure_ascii=False).encode())
        self.assertGreater(size, 6 * 2 * 255)
        self.assertLess(size, SNAPSHOT_BYTES)


if __name__ == '__main__':
    unittest.main()
