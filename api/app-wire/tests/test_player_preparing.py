# SPDX-License-Identifier: Apache-2.0
"""The field `preparing` and its command; not a player, copy or socket test."""
import json
import re
import unittest

from jsonschema import Draft202012Validator, ValidationError
from referencing import Resource
from referencing.jsonschema import DRAFT202012
from test_local_player import DOC as BASE, REGISTRY, SNAPSHOT_BYTES, example, validate as validate_base
from test_wire import ROOT

DOC = json.loads((ROOT / 'player-preparing.schema.json').read_text())
TEXT = (ROOT / 'player-preparing.md').read_text()
WITH_BASE = REGISTRY.with_resource(
    'https://schemas.cassist.invalid/api/app-wire/local-player.schema.json', Resource(BASE, DRAFT202012))
ID = 'R' * 21 + 'A'
COPYING = {'id': ID, 'title': 'A synthetic book', 'state': 'copying', 'percent': 40, 'error': None}


def validate(name, value):
    Draft202012Validator({**DOC, '$ref': f'#/$defs/{name}'}, registry=WITH_BASE).validate(value)


class PlayerPreparing(unittest.TestCase):
    def test_what_a_snapshot_may_say(self):
        for change in ({}, {'percent': None}, {'percent': 0}, {'percent': 100}, {'state': 'held'},
                       {'state': 'ready', 'percent': None},
                       *({'state': 'failed', 'percent': None, 'error': name} for name in self.errors())):
            with self.subTest(**change):
                validate('preparing', {**COPYING, **change})
        validate('preparing', None)

    def test_what_it_may_not_say(self):
        for change in ({'percent': 101}, {'percent': -1}, {'percent': 1.5}, {'percent': '40'}, {'state': 'ready'},
                       {'state': 'playing'}, {'state': 'failed', 'percent': None}, {'error': 'library_io'},
                       {'state': 'failed', 'percent': None, 'error': 'decoder_failed'}, {'title': ''},
                       {'title': 'a/b'}, {'title': None}, {'id': 'R'}, {'path': '/x'}):
            with self.subTest(**change), self.assertRaises(ValidationError):
                validate('preparing', {**COPYING, **change})
        for field in COPYING:
            with self.subTest(field), self.assertRaises(ValidationError):
                validate('preparing', {key: value for key, value in COPYING.items() if key != field})

    def test_only_a_negotiated_peer_knows_it(self):
        snapshot = example('watchEvent')['snapshot']
        validate_base('snapshot', snapshot)
        for unknown in (None, COPYING):
            with self.assertRaises(ValidationError):
                validate_base('snapshot', {**snapshot, 'preparing': unknown})
        command = {'kind': 'cancelPreparing'}
        validate('commandRequest', command)
        for name, value in (('commandRequest', {**command, 'id': ID}), ('commandRequest', {'kind': 'stop'})):
            with self.assertRaises(ValidationError):
                validate(name, value)
        with self.assertRaises(ValidationError):
            validate_base('commandRequest', command)

    def test_the_largest_snapshot_fits(self):
        for title in ('"' * 255, '\u00e9' * 127, '\U0001f3b5' * 63):
            event = example('watchEvent')
            event['snapshot']['track']['title'] = event['snapshot']['skipped']['lastTitle'] = title
            event['snapshot']['preparing'] = {**COPYING, 'title': title}
            self.assertLess(len(json.dumps(event).encode()), SNAPSHOT_BYTES)

    @staticmethod
    def errors():
        return DOC['$defs']['preparing']['oneOf'][0]['properties']['error']['oneOf'][0]['enum']

    def test_the_document_matches_the_schema_and_the_engine(self):
        listed = TEXT.split('The errors are ')[1].split('.\n')[0]
        self.assertEqual(re.findall(r'`(\w+)`', listed), self.errors())
        states = DOC['$defs']['preparing']['oneOf'][0]['properties']['state']['enum']
        self.assertEqual(re.findall(r'^\| `(\w+)` \| (?:It is copied|The copy is|There is no)', TEXT, re.M), states)
        engine = ROOT.parents[1] / 'engine/src'
        remote = (engine / 'lan_service/player/remote.rs').read_text().split('fn preparing_error', 1)[1]
        self.assertEqual(set(re.findall(r'"(\w+)"', remote.split('\n}\n')[0])), set(self.errors()))
        minutes = re.search(r'PATIENCE: Duration = Duration::from_secs\((\d+) \* 60\)',
                            (engine / 'local_player/preparing.rs').read_text())[1]
        self.assertIn(f'{minutes} minutes after the `play`', ' '.join(TEXT.split()))
