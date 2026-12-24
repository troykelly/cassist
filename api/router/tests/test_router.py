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
        gone = value['removed'].get(name, []) if isinstance(value.get('removed'), dict) else []
        if len(ids + gone) != len(set(ids + gone)):
            broken.add('once')
    if 'engineInstance' in value and 'sequence' not in value and not value.get('nextCursor') and not page:
        known = {one['id'] for name in ('inputs', 'buses', 'outputs') for one in value.get(name, [])}
        if any(end not in known for one in value.get('routes', []) for end in (one['from'], one['to'])):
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
            if operation == 'sequences':
                continue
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
        self.assertEqual(set(DOC['operations']) | {'errors', 'messages', 'sequences'}, set(EXAMPLES))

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

    def test_who_may_do_what(self):
        rights = {'view': {'state', 'changes', 'watch', 'browse', 'details', 'log'}, 'control': {'apply', 'transport', 'output'},
                  'setup': {'addresses', 'allow_address', 'remove_address'}}
        self.assertEqual({name: {one for one, operation in DOC['operations'].items() if operation['right'] == name} for name in rights}, rights)
        changes = {one['properties']['kind']['const']: one['properties'] for one in DOC['defs']['change']['oneOf']}
        self.assertEqual(DOC['operations']['output']['request']['properties']['correctionMs']['x-right'], 'setup')
        self.assertEqual(changes['rename']['id']['x-right'], 'setup for an established input or output')
        self.assertEqual(changes['setInput']['leadMs']['x-right'], 'setup for an established input')

    def test_what_a_client_must_be_told(self):
        answers = {name: operation['answer'] for name, operation in DOC['operations'].items()}
        self.assertIn('wouldEnd', answers['apply']['properties'])
        self.assertIn('wouldInterrupt', answers['apply']['properties'])
        self.assertIn('resync', answers['changes']['properties'])
        self.assertIn('interrupted', answers['remove_address']['required'])

    def test_no_list_can_grow_past_a_message(self):
        output = DOC['defs']['output']['properties']['members']['anyOf']
        self.assertEqual([one.get('maxItems') for one in output if one.get('type') == 'array'], [200])
        self.assertEqual(DOC['defs']['group']['properties']['outputs']['maxItems'], 200)

    def test_what_stands_twice_is_the_same(self):
        change = next(one for one in DOC['defs']['change']['oneOf'] if one['properties']['kind']['const'] == 'transport')
        alone = DOC['operations']['transport']['request']
        self.assertEqual(change['allOf'], alone['allOf'])
        for name in set(change['properties']) - {'kind', 'input'}:
            self.assertEqual(change['properties'][name], alone['properties'][name], name)
        self.assertEqual(DOC['messages']['watchEvent'], DOC['operations']['watch']['event'])
        self.assertEqual(DOC['messages']['request']['properties']['op']['enum'], [f'router.{name}' for name in DOC['operations']])
        self.assertEqual(DOC['operations']['changes']['answer']['required'], ['at'])

    def test_every_change_refuses_an_unknown_field(self):
        for case in EXAMPLES['apply']['request']['valid']:
            for change in case['body']['changes']:
                with self.subTest(change['kind']), self.assertRaises(ValidationError):
                    schema({'$ref': '#/defs/change'}, {**change, 'colour': 'blue'})

    def test_the_examples_use_the_fixed_sentences_and_the_known_words(self):
        errors = [case['body'] for case in EXAMPLES['errors']['answer']['valid']] + [case['body']['error'] for case in EXAMPLES['messages']['error']['valid']]
        for error in errors:
            if error['code'] != 'too_warm':
                self.assertEqual((error['message'], error['next']), (DOC['errors'][error['code']]['message'], DOC['errors'][error['code']]['next']))
        words, places = DOC['words'], {'inputs': 'input', 'outputs': 'output', 'buses': 'bus', 'routes': 'route'}
        for _, _, _, cases in self.parts():
            for case in cases['valid']:
                shown = case['body'].get('changed') if isinstance(case['body'].get('changed'), dict) else case['body']
                if 'nknown fields' in case['note']:
                    continue
                for place, name in places.items():
                    for one in shown.get(place, []):
                        for field in ('kind', 'state', 'connection', 'can', 'reason', 'sync'):
                            values = one.get(field) or []
                            for word in values if isinstance(values, list) else [values]:
                                self.assertIn(word, words.get(f'{name}.{field}') or words.get(f'{field}.{name}') or words[field], case['note'])

    def test_a_player_that_nobody_hears_is_not_shown_playing(self):
        for _, _, _, cases in self.parts():
            for case in cases['valid']:
                if isinstance(case['body'].get('inputs'), list):
                    heard = {route['from'] for route in case['body'].get('routes', []) if route['state'] != 'waiting'}
                    for one in case['body']['inputs']:
                        if one.get('whenUnheard') == 'pause' and one['state'] == 'playing':
                            self.assertIn(one['id'], heard, case['note'])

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
