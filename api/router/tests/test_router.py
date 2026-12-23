# SPDX-License-Identifier: Apache-2.0
"""The one description of the router API and its shared examples; not an engine or socket test."""
import json
import re
import unittest
from pathlib import Path

from jsonschema import Draft202012Validator, ValidationError

ROOT = Path(__file__).parents[1]
DOC = json.loads((ROOT / 'operations.json').read_text())
EXAMPLES = json.loads((ROOT / 'examples.json').read_text())
LISTS = ('inputs', 'buses', 'outputs', 'groups', 'routes')


def schema(part, value):
    Draft202012Validator({'defs': DOC['defs'], **part}).validate(value)


def names(value):
    """Every name and title in a message."""
    if isinstance(value, dict):
        for key, one in value.items():
            if key in ('name', 'title', 'createdBy', 'clientName') and isinstance(one, str):
                yield one
            yield from names(one)
    elif isinstance(value, list):
        for one in value:
            yield from names(one)


def rules(value):
    """What the schema cannot say. Returns the names of the broken rules."""
    broken = set()
    if any(len(one.encode()) > 255 for one in names(value)):
        broken.add('bytes')
    shown = value.get('changed') if isinstance(value.get('changed'), dict) else value
    for name in LISTS:
        ids = [one['id'] for one in shown.get(name, [])]
        gone = value['removed'][name] if isinstance(value.get('removed'), dict) else []
        if len(ids + gone) != len(set(ids + gone)):
            broken.add('once')
    if 'nextCursor' in value and value['nextCursor'] is None and 'routes' in value:
        known = {one['id'] for name in ('inputs', 'buses', 'outputs') for one in value[name]}
        if any(end not in known for one in value['routes'] for end in (one['from'], one['to'])):
            broken.add('ends')
    made = set()
    for change in value.get('changes', []) if isinstance(value.get('changes'), list) else []:
        text = json.dumps(change)
        if any(ref not in made for ref in re.findall(r'"ref:([A-Za-z0-9_-]+)"', text)):
            broken.add('ref')
        made.add(change.get('ref'))
    return broken


class Router(unittest.TestCase):
    def parts(self):
        for operation, sides in EXAMPLES.items():
            for side, cases in sides.items():
                yield operation, side, self.part(operation, side), cases

    @staticmethod
    def part(operation, side):
        if operation == 'errors':
            return {'$ref': '#/defs/error'}
        return DOC['messages'][side] if operation == 'messages' else DOC['operations'][operation][side]

    def test_only_a_wait_has_a_time(self):
        for case in EXAMPLES['errors']['answer']['valid']:
            self.assertEqual(case['body']['retryAfterMs'] is not None, case['body']['code'] in ('rate_limited', 'unavailable'))

    def test_the_description_itself(self):
        for _, _, part, _ in self.parts():
            Draft202012Validator.check_schema({'defs': DOC['defs'], **part})
        self.assertEqual(set(DOC['operations']) | {'errors', 'messages'}, set(EXAMPLES))

    def test_every_example(self):
        for operation, side, part, cases in self.parts():
            for case in cases['valid']:
                with self.subTest(operation, side=side, note=case['note']):
                    schema(part, case['body'])
                    self.assertEqual(rules(case['body']), set())
            for case in cases['invalid']:
                with self.subTest(operation, side=side, note=case['note']):
                    if case['rule'] == 'schema':
                        with self.assertRaises(ValidationError):
                            schema(part, case['body'])
                    else:
                        schema(part, case['body'])
                        self.assertEqual(rules(case['body']), {case['rule']})

    def test_every_change_and_command_has_an_example(self):
        used = [change for case in EXAMPLES['apply']['request']['valid'] for change in case['body']['changes']]
        kinds = {one['properties']['kind']['const'] for one in DOC['defs']['change']['oneOf']}
        self.assertEqual(kinds, {change['kind'] for change in used})

    def test_requests_are_closed_and_answers_open(self):
        for name, operation in DOC['operations'].items():
            self.assertIs(operation['request']['additionalProperties'], False, name)
            self.assertNotIn('additionalProperties', operation['answer'], name)
            self.assertIn(operation['right'], ('view', 'control', 'setup'))

    def test_the_sentences_of_the_errors_hold_no_place_for_a_name(self):
        for code, texts in DOC['errors'].items():
            schema({'$ref': '#/defs/word'}, code)
            for text in texts.values():
                self.assertRegex(text, r'^[A-Z][^{}%<>]+[.]$')


if __name__ == '__main__':
    unittest.main()
