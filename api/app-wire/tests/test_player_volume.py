# SPDX-License-Identifier: Apache-2.0
"""The field `volume` and its command; not a player or socket test."""
import json
import unittest

from jsonschema import Draft202012Validator, ValidationError
from test_local_player import SNAPSHOT_BYTES, example, validate as validate_base
from test_wire import ROOT

DOC = json.loads((ROOT / 'player-volume.schema.json').read_text())


def validate(name, value):
    Draft202012Validator({**DOC, '$ref': f'#/$defs/{name}'}).validate(value)


class PlayerVolume(unittest.TestCase):
    def test_only_whole_numbers_from_0_to_100(self):
        for value in (0, 40, 100):
            validate('volume', value)
            validate('commandRequest', {'kind': 'volume', 'percent': value})
        for value in (-1, 101, 40.5, '40', None, True):
            with self.subTest(value=value):
                with self.assertRaises(ValidationError):
                    validate('volume', value)
                with self.assertRaises(ValidationError):
                    validate('commandRequest', {'kind': 'volume', 'percent': value})
        for body in ({'kind': 'volume'}, {'kind': 'mute', 'percent': 0}, {'kind': 'volume', 'percent': 1, 'id': 1}):
            with self.subTest(**body), self.assertRaises(ValidationError):
                validate('commandRequest', body)

    def test_only_a_negotiated_peer_knows_it(self):
        with self.assertRaises(ValidationError):
            validate_base('commandRequest', {'kind': 'volume', 'percent': 40})
        event = example('watchEvent')
        validate_base('snapshot', event['snapshot'])
        with self.assertRaises(ValidationError):
            validate_base('snapshot', {**event['snapshot'], 'volume': 40})

    def test_the_largest_snapshot_fits(self):
        event = example('watchEvent')
        event['snapshot']['track']['title'] = event['snapshot']['skipped']['lastTitle'] = '"' * 255
        event['snapshot']['volume'] = 100
        self.assertLess(len(json.dumps(event).encode()), SNAPSHOT_BYTES)


if __name__ == '__main__':
    unittest.main()
