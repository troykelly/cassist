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


def rules(value, page=False):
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
    if 'nextCursor' in value and value['nextCursor'] is None and 'routes' in value and not page:
        known = {one['id'] for name in ('inputs', 'buses', 'outputs') for one in value[name]}
        if any(end not in known for one in value['routes'] for end in (one['from'], one['to'])):
            broken.add('ends')
    made = set()
    for change in value.get('changes', []) if isinstance(value.get('changes'), list) else []:
        text = json.dumps(change)
        if any(ref not in made for ref in re.findall(r'"ref:([A-Za-z0-9_-]+)"', text)):
            broken.add('ref')
        if 'ref' in change and change['ref'] in made:
            broken.add('twice')
        made.add(change.get('ref'))
        if change['kind'] == 'crossfade' and change['out'] == change['in']:
            broken.add('itself')
        if set(change.get('add', [])) & set(change.get('take', [])):
            broken.add('add_take')
        if '@' in change.get('source', {}).get('url', '').partition('//')[2].partition('/')[0]:
            broken.add('credentials')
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
                    self.assertEqual(rules(case['body'], case.get('page', False)), set())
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

    def test_every_known_word_is_a_word(self):
        for name, words in DOC['words'].items():
            for word in words:
                with self.subTest(name, word=word):
                    schema({'$ref': '#/defs/word'}, word)
        self.assertEqual(DOC['words']['can.input'], DOC['operations']['transport']['request']['properties']['action']['enum'])

    def test_each_operation_names_its_errors(self):
        self.assertEqual({code for one in DOC['operations'].values() for code in one['errors']}, set(DOC['errors']))

    def test_a_tool_can_do_without_the_rules_between_fields(self):
        """AI agents get no such rules, so each of these fields must say it in words."""
        for change in DOC['defs']['change']['oneOf']:
            self.assertTrue(change['title'] and change['description'])
        for name, fields in {'transport': ('source', 'positionMs', 'trackInstance', 'mode', 'on'), 'output': ('percent', 'correctionMs'),
                             'apply': ('expect', 'check', 'ask')}.items():
            for field in fields:
                self.assertIn('description', DOC['operations'][name]['request']['properties'][field], field)

    def test_the_largest_group_fits_a_message(self):
        group = {'id': 'i' * 64, 'name': 'n' * 255, 'outputs': [f'{n:064}' for n in range(200)], 'together': True, 'volume': 100,
                 'createdBy': 'n' * 255, 'revision': 'r' * 128}
        schema({'$ref': '#/defs/group'}, group)
        self.assertLess(len(json.dumps(group)), 15 * 1024)

    def test_requests_are_closed_and_answers_open(self):
        for name, operation in DOC['operations'].items():
            self.assertIs(operation['request']['additionalProperties'], False, name)
            self.assertNotIn('additionalProperties', operation['answer'], name)
            self.assertIn(operation['right'], ('view', 'control', 'setup'))

    def test_the_sentences_of_the_errors_hold_no_place_for_a_name(self):
        for code, texts in DOC['errors'].items():
            schema({'$ref': '#/defs/word'}, code)
            self.assertIn(texts['status'], (400, 403, 404, 409, 410, 412, 413, 429, 503, 504))
            for text in (texts['message'], texts['next']):
                self.assertRegex(text, r'^[A-Z][^{}%<>]+[.]$')


if __name__ == '__main__':
    unittest.main()
