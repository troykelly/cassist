# SPDX-License-Identifier: Apache-2.0
"""The field `modes` and its two commands; not a player or socket test."""
import json
import unittest

from jsonschema import Draft202012Validator, ValidationError
from test_local_player import example, validate as validate_base
from test_wire import ROOT

DOC = json.loads((ROOT / 'player-modes.schema.json').read_text())
MODES = {'repeat': 'off', 'shuffle': False, 'applies': True}


def validate(name, value):
    Draft202012Validator({**DOC, '$ref': f'#/$defs/{name}'}).validate(value)


class PlayerModes(unittest.TestCase):
    def test_what_a_snapshot_may_say(self):
        for change in ({}, {'repeat': 'all'}, {'repeat': 'one', 'shuffle': True}, {'applies': False}):
            validate('modes', {**MODES, **change})
        for value in (None, {}, {**MODES, 'repeat': 'on'}, {**MODES, 'shuffle': 1}, {**MODES, 'mute': False},
                      {key: value for key, value in MODES.items() if key != 'applies'}):
            with self.subTest(value=value), self.assertRaises(ValidationError):
                validate('modes', value)

    def test_only_a_negotiated_peer_knows_them(self):
        snapshot = example('watchEvent')['snapshot']
        with self.assertRaises(ValidationError):
            validate_base('snapshot', {**snapshot, 'modes': MODES})
        for command in ({'kind': 'repeat', 'mode': 'one'}, {'kind': 'shuffle', 'on': True}):
            validate('commandRequest', command)
            with self.assertRaises(ValidationError):
                validate_base('commandRequest', command)
        for command in ({'kind': 'repeat'}, {'kind': 'repeat', 'mode': 'on'}, {'kind': 'shuffle', 'on': 'on'},
                        {'kind': 'shuffle', 'on': True, 'mode': 'all'}, {'kind': 'mute'}):
            with self.subTest(**command), self.assertRaises(ValidationError):
                validate('commandRequest', command)


if __name__ == '__main__':
    unittest.main()
