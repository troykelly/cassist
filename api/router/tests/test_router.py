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
LINES = {'line_kinds': 'lines/kinds', 'lines': 'lines', 'offers': 'offers', 'leave_offer': 'offers/leave', 'add_line': 'lines/add', 'change_line': 'lines/change', 'remove_line': 'lines/remove',
         'folders': 'folders', 'look_in_folder': 'folders/look', 'add_folder': 'folders/add', 'change_folder': 'folders/change', 'remove_folder': 'folders/remove'}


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
            if operation in ('sequences', 'repeats'):
                continue
            if operation == 'browser':
                for name, parts in sides.items():
                    for side, cases in parts.items():
                        yield f'browser.{name}', side, DOC['browser'][name][side], cases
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
            self.assertEqual('retryAfterMs' in case['body'], case['body']['code'] in ('rate_limited', 'unavailable'))

    def test_the_description_itself(self):
        for _, _, part, _ in self.parts():
            Draft202012Validator.check_schema({'defs': DOC['defs'], **part})
        self.assertEqual(set(DOC['operations']) | {'errors', 'messages', 'browser', 'sequences', 'repeats'}, set(EXAMPLES))
        self.assertEqual(set(DOC['browser']), set(EXAMPLES['browser']))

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
        self.assertEqual({code for part in ('operations', 'browser') for one in DOC[part].values() for code in one['errors']}, set(DOC['errors']))

    def test_a_tool_can_do_without_the_rules_between_fields(self):
        """AI agents get no such rules, so each of these fields must say it in words."""
        for change in DOC['defs']['change']['oneOf']:
            self.assertTrue(change['title'] and change['description'])
        for name, fields in {'transport': ('input', 'output', 'source', 'positionMs', 'byMs', 'placeMs', 'back', 'trackInstance', 'steps', 'item', 'afterMs', 'mode', 'on', 'ask', 'ageMs', 'byHand'),
                             'output': ('percent', 'correctionMs'), 'apply': ('expect', 'check', 'ask', 'ageMs', 'byHand')}.items():
            for field in fields:
                self.assertIn('description', DOC['operations'][name]['request']['properties'][field], field)

    def test_the_largest_group_fits_a_message(self):
        group = {'id': 'i' * 64, 'name': 'n' * 255, 'outputs': [f'{n:064}' for n in range(200)], 'together': True, 'volume': 100,
                 'createdBy': 'n' * 255, 'revision': 'r' * 128}
        schema({'$ref': '#/defs/group'}, group)
        self.assertLess(len(json.dumps(group)), 15 * 1024)

    def test_who_may_do_what(self):
        rights = {'view': {'state', 'changes', 'watch', 'browse', 'search', 'queue', 'details', 'log', 'leave'}, 'control': {'apply', 'transport', 'output', 'notices', 'confirm_notice'},
                  'setup': {'addresses', 'allow_address', 'remove_address', 'pairings', 'remove_pairing', 'make_code', 'cancel_code', 'networks', 'add_network', 'remove_network', *LINES,
                            'certificate', 'set_certificate', 'try_certificate', 'remove_certificate', 'dismiss_record'}}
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
        for name in ('state', 'watch'):
            self.assertIn('right', answers[name]['required'])
            self.assertEqual(answers[name]['properties']['right']['enum'], ['view', 'control', 'setup'])

    def test_each_operation_has_the_errors_of_its_kind(self):
        errors = {name: set(one['errors']) for name, one in DOC['operations'].items()}
        self.assertEqual(errors['transport'], errors['transport'] & errors['apply'])  # A command alone, or in a list.
        self.assertLessEqual({'stale_track', 'not_active', 'output_in_use'}, errors['transport'])
        for name, one in DOC['operations'].items():
            self.assertEqual('too_large' in errors[name], (one['http'] or {}).get('method') == 'post', name)
        self.assertEqual(DOC['defs']['place']['maxLength'], 12)
        self.assertIn('resumed', DOC['operations']['watch']['answer']['properties'])

    def test_no_list_can_grow_past_a_message(self):
        output = DOC['defs']['output']['properties']['members']['anyOf']
        self.assertEqual([one.get('maxItems') for one in output if one.get('type') == 'array'], [200])
        self.assertEqual(DOC['defs']['group']['properties']['outputs']['maxItems'], 200)

    def test_no_agent_gets_a_tool_for_the_setup(self):
        tools = {name for name, one in DOC['operations'].items() if one['agents']}
        self.assertEqual(tools, {'state', 'changes', 'browse', 'search', 'queue', 'details', 'log', 'apply', 'transport', 'output'})
        self.assertFalse([name for name in tools if DOC['operations'][name]['right'] == 'setup'])

    def test_nobody_removes_himself_or_gives_setup_by_mistake(self):
        operations = DOC['operations']
        self.assertEqual(operations['remove_pairing']['request']['required'], ['id'])
        self.assertEqual(operations['leave']['request']['properties'], {})
        self.assertEqual(operations['make_code']['request']['properties']['right']['enum'], ['view', 'control'])
        self.assertIn('setups', operations['pairings']['answer']['required'])
        for name in ('set_certificate', 'remove_certificate'):
            self.assertLessEqual({'endsYourAddress', 'browsers', 'ownUrl'}, set(operations[name]['answer']['properties']))

    def test_what_comes_from_outside_is_bounded(self):
        """A text without a limit, or a link that is no https address, never reaches a page."""
        def texts(part, path):
            if '$ref' in part:
                part = DOC['defs'][part['$ref'].rsplit('/', 1)[1]]
            if part.get('type') == 'string':
                yield path, 'maxLength' in part or part.get('pattern', '').count('{') == 1
            for name, one in part.get('properties', {}).items():
                yield from texts(one, f'{path}.{name}')
            for one in [*part.get('anyOf', []), *([part['items']] if isinstance(part.get('items'), dict) else [])]:
                yield from texts(one, path)
        ours = {'message', 'next', 'warning', 'secrets', 'range'}  # Written by the engine.
        for name in ('pairings', 'notices', 'networks', 'certificate', 'search', 'queue', *LINES):
            for path, bounded in texts(DOC['operations'][name]['answer'], name):
                if path.rsplit('.', 1)[-1] not in ours:
                    self.assertTrue(bounded, path)
        for url in ('javascript:alert(1)', 'http://192.0.2.1/', 'https://somebody@example.invalid/', 'https://example.invalid/\u202e', 'https://', 'https://bad.invalid\\.good.invalid/'):
            with self.subTest(url), self.assertRaises(ValidationError):
                schema({'$ref': '#/defs/webUrl'}, url)
        for url in ('https://cassist.example.invalid', 'https://192.0.2.1:8443/', 'https://[2001:db8::1]:8443/a?b#c', 'https://ca.example.invalid?terms'):
            schema({'$ref': '#/defs/webUrl'}, url)

    def test_the_way_in_for_browsers(self):
        browser = DOC['browser']
        self.assertEqual(set(browser), {'pair', 'session', 'leave', 'move', 'arrive', 'watch', 'request'})
        for name, one in browser.items():
            self.assertFalse(one['request']['additionalProperties'], name)
        # The exact fields: a page never says what it may do or where it goes, and no answer shows a secret beside the ticket.
        asked = {'pair': {'code', 'name', 'retryNonce'}, 'session': set(), 'leave': set(), 'move': {'to'}, 'arrive': {'ticket'},
                 'watch': {'tab', 'at', 'engineInstance', 'lists', 'takeOver'}, 'request': {'op', 'body', 'stream', 'sentMs'}}
        self.assertEqual({name: set(one['request']['properties']) for name, one in browser.items()}, asked)
        told = {'pair': {'paired', 'right'}, 'move': {'url', 'ticket', 'leftMs'}, 'arrive': {'moved'}, 'request': {'body', 'change'}}
        self.assertEqual({name: set(browser[name]['answer']['properties']) for name in told}, told)
        self.assertEqual([set(one['properties']) for one in browser['session']['answer']['oneOf']], [{'paired', 'leaving'}, {'paired', 'right', 'saved'}])
        self.assertEqual(browser['move']['request']['properties']['to']['enum'], ['name', 'number'])
        for name in ('watch', 'move', 'request'):
            self.assertIn('not_paired', browser[name]['errors'], name)
        self.assertEqual(DOC['errors']['not_paired']['status'], 401)
        self.assertEqual(set(DOC['words']['browser.watchEnd']), {'taken_over', 'replaced', 'resync_required', 'removed', 'moved', 'right_changed'})
        event, alive, end = browser['watch']['line']['oneOf']
        for part in (browser['watch']['answer'], event):
            self.assertIn('change', part['required'])
            self.assertNotIn('sequence', part['properties'])
        self.assertEqual(set(event['properties']) - {'change'}, set(DOC['messages']['watchEvent']['properties']) - {'sequence'})
        self.assertEqual((set(alive['properties']), set(end['properties'])), ({'type'}, {'type', 'code'}))
        self.assertNotIn('change', browser['request']['answer']['required'])
        apart = {'router.watch', 'router.changes', 'router.leave'}  # They have ways of their own here.
        self.assertEqual(set(browser['request']['request']['properties']['op']['enum']), set(DOC['messages']['request']['properties']['op']['enum']) - apart)

    def test_the_limits_for_a_code_are_those_of_the_text(self):
        limits, text = DOC['browser']['pair']['limits'], ' '.join((ROOT / 'README.md').read_text().split())
        for name, sentence in {'triesPerSecond': 'at most {} tries a second', 'triesPerAddress': 'one address has at most {} a second', 'repeatSeconds': 'the same session for {} seconds',
                               'nameBytes': 'a name of at most {} bytes'}.items():
            self.assertIn(sentence.format(limits[name]), text)
        self.assertEqual(limits['codeSeconds'], 5 * 60)
        self.assertIn('It lives 5 minutes and works once.', text)

    def test_each_line_of_a_stream_has_one_meaning(self):
        for case in EXAMPLES['browser']['watch']['line']['valid']:
            self.assertEqual(sum(not list(Draft202012Validator({'defs': DOC['defs'], **one}).iter_errors(case['body'])) for one in DOC['browser']['watch']['line']['oneOf']), 1, case['note'])
            self.assertNotIn('\n', json.dumps(case['body']))

    def test_a_secret_goes_only_in(self):
        def fields(part, path=''):
            if isinstance(part, dict):
                for name, one in part.get('properties', {}).items():
                    yield f'{path}.{name}', one
                for key, one in part.items():
                    yield from fields(one, path)
            elif isinstance(part, list):
                for one in part:
                    yield from fields(one, path)
        for name, operation in DOC['operations'].items():
            for where in ('answer', 'event'):
                self.assertFalse([field for field, one in fields(operation.get(where, {})) if isinstance(one, dict) and one.get('writeOnly')], name)
        with_code = {name for name, one in DOC['operations'].items() for path, _ in fields(one['answer']) if path.endswith('.code') and name not in ('apply', 'transport', 'output', 'add_network', 'certificate')}
        self.assertEqual(with_code, {'make_code'})  # The others have the code of a warning or a problem.
        self.assertNotIn('code', DOC['operations']['certificate']['answer']['properties'])
        given = DOC['operations']['set_certificate']['request']['properties']
        self.assertTrue(given['settings']['writeOnly'] and given['customer']['properties']['secret']['writeOnly'])
        shown = json.dumps([case['body'] for name in ('certificate', 'pairings') for case in EXAMPLES[name]['answer']['valid']])
        self.assertNotIn('SYNTHETIC-NOT-A-TOKEN', shown)
        for field in ('token', 'hash', 'secret', 'grant', 'address'):
            self.assertNotIn(field, DOC['operations']['pairings']['answer']['properties']['pairings']['items']['properties'])

    def test_what_stands_twice_is_the_same(self):
        change = next(one for one in DOC['defs']['change']['oneOf'] if one['properties']['kind']['const'] == 'transport')
        alone = DOC['operations']['transport']['request']
        self.assertEqual(change['allOf'], alone['allOf'])
        for name in set(change['properties']) - {'kind', 'input', 'output'}:  # These two can be a ref in a list.
            self.assertEqual(change['properties'][name], alone['properties'][name], name)
        self.assertEqual(DOC['messages']['watchEvent'], DOC['operations']['watch']['event'])
        self.assertEqual(DOC['messages']['request']['properties']['op']['enum'], [f'router.{name}' for name in DOC['operations']])
        self.assertEqual(DOC['operations']['changes']['answer']['required'], ['at'])

    def test_only_pause_and_stop_know_a_room(self):
        for part, more in ((DOC['operations']['transport']['request'], {}), ({'$ref': '#/defs/change'}, {'kind': 'transport'})):
            for action in DOC['words']['can.input']:
                fields = {'seek': {'positionMs': 1, 'trackInstance': 1}, 'repeat': {'mode': 'all'}, 'shuffle': {'on': True}, 'sleep': {'afterMs': 60000}}.get(action, {})
                with self.subTest(action, alone=not more):
                    schema(part, {**more, 'action': action, 'input': 'i1', **fields})
                    if action in ('pause', 'stop'):
                        schema(part, {**more, 'action': action, 'output': 'o1'})
                    else:
                        with self.assertRaises(ValidationError):
                            schema(part, {**more, 'action': action, 'output': 'o1', **fields})
                    for ends in ({}, {'input': 'i1', 'output': 'o1'}):
                        with self.assertRaises(ValidationError):
                            schema(part, {**more, 'action': action, **ends, **fields})

    def test_a_jump_goes_to_one_place(self):
        ways = {'positionMs': 1, 'byMs': -30000, 'placeMs': 1, 'back': True}
        for part, more in ((DOC['operations']['transport']['request'], {}), ({'$ref': '#/defs/change'}, {'kind': 'transport'})):
            seek = {**more, 'action': 'seek', 'input': 'i1'}
            for name, value in ways.items():
                with self.subTest(name, alone=not more):
                    schema(part, {**seek, 'trackInstance': 1, name: value})
                    for bad in ({name: value}, {'trackInstance': 1, **dict(list(ways.items())[:2]), name: value}, {'trackInstance': 1, name: value, 'steps': 1}):
                        if len(set(bad) & set(ways)) == 2 or 'steps' in bad or 'trackInstance' not in bad:
                            with self.assertRaises(ValidationError, msg=bad):
                                schema(part, {**seek, **bad})
                    with self.assertRaises(ValidationError):
                        schema(part, {**more, 'action': 'pause', 'input': 'i1', name: value})
            for action in ('next', 'previous'):
                schema(part, {**more, 'action': action, 'input': 'i1', 'trackInstance': 1, 'steps': 20})
                for bad in ({'steps': 1}, {'trackInstance': 1, 'steps': 0}, {'trackInstance': 1, 'steps': 21}):
                    with self.assertRaises(ValidationError, msg=bad):
                        schema(part, {**more, 'action': action, 'input': 'i1', **bad})

    def test_when_it_was_sent(self):
        for name in ('request', 'watchAck'):
            self.assertIn('sentMs', DOC['messages'][name]['properties'])
            self.assertNotIn('sentMs', DOC['messages'][name]['required'])
        stop = {'op': 'router.transport', 'body': {'output': 'o1', 'action': 'stop'}}
        for more, good in (({}, True), ({'stream': 'a', 'sentMs': 0}, True), ({'stream': 'a'}, False), ({'sentMs': 0}, False), ({'stream': 'a', 'sentMs': -1}, False), ({'tab': 'a'}, False)):
            if good:
                schema(DOC['browser']['request']['request'], {**stop, **more})
            else:
                with self.assertRaises(ValidationError, msg=more):
                    schema(DOC['browser']['request']['request'], {**stop, **more})

    def test_every_example_of_a_question_has_its_age(self):
        """The forms do not ask for it, but the text does: without it, an engine could not order a repeat after the question."""
        def questions(value):
            if isinstance(value, dict):
                if value.get('ask') is True:
                    yield value
                for one in value.values():
                    yield from questions(one)
            elif isinstance(value, list):
                for one in value:
                    yield from questions(one)
        # A wrong example keeps its one fault, so it is left out here.
        found = [one for _, _, _, cases in self.parts() for one in questions(cases['valid'])] + [one for one in questions(EXAMPLES['repeats'])]
        self.assertGreater(len(found), 5)
        for one in found:
            self.assertGreater(one.get('ageMs', 0), 0, one)

    def test_every_id_comes_with_its_age(self):
        """The forms let it be missing, because a Stop without it is still done. An example shows that only where it is meant."""
        def commands(value):
            if isinstance(value, dict):
                if 'requestId' in value:
                    yield value
                for one in value.values():
                    yield from commands(one)
            elif isinstance(value, list):
                for one in value:
                    yield from commands(one)
        good = [one for _, _, _, cases in self.parts() for one in commands(cases['valid'])]
        self.assertGreater(len(good), 8)
        for one in good:
            self.assertNotEqual('ageMs' in one, 'check' in one, one)
        without = [step for case in EXAMPLES['repeats']['engine'] for step in case['steps'] if 'requestId' in step['body'] and 'ageMs' not in step['body']]
        self.assertEqual([(step['gives'], step.get('warns')) for step in without], [('done', 'age_missing'), ('invalid_request', None), ('repeated', None)])
        text = ' '.join((ROOT / 'README.md').read_text().split())
        for rule in ('**`ageMs`, the time since the wish, goes with every `requestId`:** at the first try what the client itself needed', 'a client always sends the real age, also 1 or 40, and never rounds it to 0.**', '**If it is missing, only what makes it quieter is done,**',
                     'is a wish of now: nothing that came before it over another connection or stream is newer,**', '**If two times are the same, the one from the last row counts as the newer one,**', 'if one of them is refused, the whole list is.**', '**The engine also compares the whole before and after:**',
                     '**What must always act, a stop, a mute or a lower level, is sent alone.**', '**The aim: a mistake of a client can only make it quieter, never louder.**', 'Four limits are known.'):
            self.assertIn(rule, text)
        for gone in ('order of sending wins', 'and was wished before it'):
            self.assertNotIn(gone, text)

    def test_an_age_belongs_to_an_id(self):
        id = {'requestId': 'r', 'engineInstance': 'e'}
        for operation, body in {'transport': {'input': 'i1', 'action': 'play'}, 'output': {'id': 'o1', 'percent': 1}, 'apply': {'changes': [{'kind': 'unroute', 'route': 'r1'}]}}.items():
            part = DOC['operations'][operation]['request']
            schema(part, {**body, **id, 'ageMs': 0})
            schema(part, {**body, **id})  # A Stop without it is still done.
            schema(part, {**body, **id, 'ageMs': 1, 'ask': True})
            with self.assertRaises(ValidationError):
                schema(part, {**body, 'ageMs': 1})
            with self.assertRaises(ValidationError):
                schema(part, {**body, **id, 'ask': True})
        for more in ('ask', 'ageMs'):
            with self.assertRaises(ValidationError):
                schema(DOC['operations']['apply']['request'], {'changes': [{'kind': 'unroute', 'route': 'r1'}], **id, more: True if more == 'ask' else 1, 'check': True})

    def test_the_repeats_can_be_played(self):
        """Their form, not their truth: that is for each engine and each client, who fill in what begins with @."""
        outcomes = {'done', 'unchanged', 'repeated'}
        for case in EXAMPLES['repeats']['engine']:
            with self.subTest(case['note']):
                self.assertIn(case['begins'], ('stopped', 'playing', 'paused', 'third', 'slow'))
                times = [step['atMs'] for step in case['steps']]
                self.assertEqual(times, sorted(times))
                for step in case['steps']:
                    fill = {'@player': 'i1', '@kitchen': 'o1', '@engine': 'engine-1', '@album': 'tide', '@track': 7, '@other': 'o2', '@all': 'g1'}
                    body = json.loads(re.sub('"(@[a-z]+)"', lambda found: json.dumps(fill[found[1]]), json.dumps(step['body'])))
                    schema(DOC['operations'][step['op']]['request'], body)
                    self.assertIn(step['gives'], outcomes | set(DOC['operations'][step['op']]['errors']))
                    self.assertIn(step.get('warns', 'age_missing'), DOC['warnings'])
                self.assertIn(case['then']['state'], DOC['words']['input.state'])
                self.assertLessEqual(set(case['then']), {'state', 'position', 'sameTrack', 'rooms', 'volume'})
        for case in EXAMPLES['repeats']['client']:
            with self.subTest(case['note']):
                self.assertEqual([step for step in case['steps'] if 'says' in step], case['steps'][-1:])
                self.assertIn(case['steps'][-1]['says'], ('done', 'refused', 'not_done', 'unsure'))
                for step in case['steps'][:-1]:
                    kind, = set(step) - {'atMs'}
                    self.assertIn(kind, ('sends', 'hears', 'lost', 'connected', 'then', 'nothing'))
                    if kind == 'then':
                        self.assertIn(step['then'], ('stop', 'pause', 'resume', 'step_up', 'volume'))
                    if kind == 'sends':
                        self.assertEqual(step['sends'], {'ageMs': step['atMs'], **({'ask': True} if 'ask' in step['sends'] else {})})
                    if kind == 'sends' and 'ask' not in step['sends']:
                        self.assertLess(step['atMs'], 10_000)
                    if kind == 'hears':
                        self.assertIn(step['hears'], outcomes | set(DOC['errors']))

    def test_a_change_has_the_fields_of_the_whole(self):
        for name in ('input', 'bus', 'output', 'group', 'route'):
            whole, change = DOC['defs'][name], DOC['defs'][f'{name}Change']
            self.assertEqual(change['required'], ['id'])
            for field in set(whole['properties']) - {'whole', 'player'}:
                self.assertEqual(whole['properties'][field], change['properties'][field], f'{name}.{field}')
            self.assertEqual(set(whole['properties']) - {'whole'}, set(change['properties']) - {'whole'}, name)
        self.assertEqual(DOC['defs']['playerChange'], {**DOC['defs']['player'], 'required': []})
        for name, always in {'input': {'health', 'state'}, 'output': {'health', 'connection', 'revision'}, 'bus': {'state', 'revision'}, 'group': {'revision'}, 'route': {'state'}}.items():
            self.assertLessEqual({'id', *always}, set(DOC['defs'][name]['required']), name)
        self.assertEqual(DOC['defs']['health']['required'], ['state'])

    def test_the_paths_and_the_limits(self):
        paths = {'state': 'state', 'changes': 'changes', 'watch': None, 'browse': 'library', 'search': 'search', 'queue': 'queue', 'details': 'details', 'log': 'log', 'apply': 'apply', 'transport': 'transport', 'output': 'output',
                 'addresses': 'addresses', 'allow_address': 'addresses/allow', 'remove_address': 'addresses/remove', 'pairings': 'pairings', 'remove_pairing': 'pairings/remove', 'leave': 'pairings/leave',
                 'make_code': 'codes/make', 'cancel_code': 'codes/cancel',
                 'notices': 'notices', 'confirm_notice': 'notices/confirm', 'networks': 'networks', 'add_network': 'networks/add', 'remove_network': 'networks/remove',
                 'certificate': 'certificate', 'set_certificate': 'certificate/set', 'try_certificate': 'certificate/try', 'remove_certificate': 'certificate/remove', 'dismiss_record': 'certificate/dismiss', **LINES}
        self.assertEqual({name: one['http'] and one['http']['path'].removeprefix('/v1/router/') for name, one in DOC['operations'].items()}, paths)
        self.assertEqual({name for name, one in DOC['operations'].items() if (one['http'] or {}).get('method') == 'get'},
                         {'state', 'changes', 'browse', 'queue', 'details', 'log', 'addresses', 'pairings', 'notices', 'networks', 'certificate', 'line_kinds', 'lines', 'folders'})
        self.assertEqual((DOC['operations']['changes']['request']['properties']['timeoutMs']['maximum'], DOC['messages']['request']['properties']['timeoutMs']['maximum']), (55000, 60000))
        for one in DOC['defs']['change']['oneOf']:
            for field in ('outputs', 'add', 'take'):
                self.assertEqual(one['properties'].get(field, {}).get('maxItems', 200), 200, field)
        for name in ('apply', 'transport', 'output'):
            self.assertEqual({key: value for key, value in DOC['operations'][name]['request']['dependentRequired'].items() if key not in ('expect', 'from')}, {'ask': ['requestId', 'ageMs'], 'requestId': ['engineInstance'], 'engineInstance': ['requestId'], 'ageMs': ['requestId']})
        self.assertEqual(DOC['operations']['watch']['answer']['dependentRequired'], {'resumed': ['from']})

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

    def test_the_words_of_details_and_health_are_known(self):
        for case in EXAMPLES['details']['answer']['valid']:
            self.assertLessEqual({one['event'] for one in case['body']['events']}, set(DOC['words']['details.event']))
            self.assertLessEqual({one['key'] for one in case['body']['counters']}, set(DOC['words']['details.counter']))
        self.assertLessEqual(set(DOC['health']), set(DOC['words']['health.state']))
        for _, _, _, cases in self.parts():
            for case in cases['valid']:
                shown = case['body'].get('changed') if isinstance(case['body'].get('changed'), dict) else case['body']
                for place in ('inputs', 'outputs'):
                    for one in shown.get(place, []):
                        state, message = one.get('health', {}).get('state'), one.get('health', {}).get('message')
                        if message and 'nknown fields' not in case['note']:
                            self.assertEqual(message, DOC['health'][state], case['note'])

    def test_each_warning_has_its_fixed_sentence(self):
        seen = set()
        for name in ('apply', 'transport', 'output', 'add_network'):
            for case in EXAMPLES[name]['answer']['valid']:
                for one in [case['body'], *case['body'].get('results', [])]:
                    if one.get('warning'):
                        self.assertEqual(one['warning']['message'], DOC['warnings'][one['warning']['code']], case['note'])
                        seen.add(one['warning']['code'])
        self.assertEqual(seen, set(DOC['warnings']))

    def test_a_silence_that_a_crash_can_end_is_told_by_apply_too(self):
        text = ' '.join((ROOT / 'README.md').read_text().split())
        for rule in ('an `apply` has the warning `not_guarded_yet` too, whatever `saved` says:**', '`not_saved_yet` never comes in an `apply`', 'are as they were last SAVED', '`may_still_play`, `whole_group`, `still_silent_after_crash`, `members_unknown`, `live_goes_on`, `not_guarded_yet`, `not_saved_yet`, `age_missing`', 'the change itself can be lost'):
            self.assertIn(rule, text)
        warned = [case['body'] for case in EXAMPLES['apply']['answer']['valid'] if any((one.get('warning') or {}).get('code') == 'not_guarded_yet' for one in case['body']['results'])]
        self.assertEqual({one['saved'] for one in warned}, {'still_saving', 'not_on_disk'})
        self.assertNotIn('not_saved_yet', json.dumps(EXAMPLES['apply']))

    def test_what_could_not_be_saved_is_marked(self):
        """In the answer and at the route, also as news, so that a second client and one after a reload see it."""
        saved = [case['body']['saved'] for case in EXAMPLES['apply']['answer']['valid'] if 'saved' in case['body']]
        self.assertEqual(set(saved), {'not_on_disk', 'still_saving'})
        self.assertLessEqual(set(saved), set(DOC['words']['saved']))
        for name in ('route', 'routeChange', 'input', 'inputChange'):
            self.assertIn('could not save', DOC['defs'][name]['properties']['notOnDisk']['description'])
        self.assertNotIn('temporary', DOC['defs']['route']['properties'])  # That word means only that somebody wanted it so.
        self.assertIn('settings_not_kept', DOC['operations']['apply']['errors'])

    def test_an_agent_turns_on_nothing_that_nobody_asked_for(self):
        """It reads the description of the change, so it must stand there and not only in the text."""
        route, = [one for one in DOC['defs']['change']['oneOf'] if one['properties']['kind']['const'] == 'route']
        fade, = [one for one in DOC['defs']['change']['oneOf'] if one['properties']['kind']['const'] == 'crossfade']
        for one in (route, fade):
            self.assertIn('only if the person asked for this sound', one['description'])
        # Some clients shorten a schema or load it late, so it stands at the operations too.
        self.assertIn('turn it on only if the person asked for that sound in this conversation. Never do it to repair the silence.', DOC['operations']['apply']['description'])
        self.assertIn('ask the person whether they want this sound', DOC['operations']['state']['description'])
        self.assertTrue(DOC['operations']['apply']['agents'] and DOC['operations']['state']['agents'])
        text = ' '.join((ROOT / 'README.md').read_text().split())
        self.assertIn('**No client sends a `route` by itself,** neither after a reconnect nor after a new `engineInstance`', text)
        rule = text[text.index('Only a new command that sends exactly this line there ends it'):text.index('and no further restart')]
        for word in ('a `route` for this pair', 'to a group with this room', 'a `crossfade` with the line as `in`', 'no `setRoute`', 'no `setRoutes`', 'no `setGroup`'):
            self.assertIn(word, rule)
        silent = [route for case in EXAMPLES['state']['answer']['valid'] for route in case['body'].get('routes', []) if route.get('reason') == 'silent_after_crash']
        self.assertEqual([(route['state'], route.get('mute', False)) for route in silent], [('waiting', False)] * 2)

    def test_a_tap_carries_what_the_person_saw(self):
        text = ' '.join((ROOT / 'README.md').read_text().split())
        self.assertIn('**Whatever makes sound start, move or get louder carries what the person saw:**', text)
        self.assertIn('**A plain `stop`, turning down and muting never carry `expect`:** silence is not refused.', text)
        for name in ('input', 'output', 'bus', 'group'):
            self.assertIn('revision', DOC['defs'][name]['required'], name)
        for name in ('apply', 'output'):
            self.assertIn('stale', DOC['operations'][name]['errors'])
            self.assertIn('expect', DOC['operations'][name]['request']['properties'])
        for name in ('apply', 'transport'):
            self.assertIn('silenced', DOC['operations'][name]['answer']['properties'])
        schema({'$ref': '#/defs/current'}, {'state': 'playing', 'outputs': ['out-kitchen'], 'revision': 'i-2'})
        with self.assertRaises(ValidationError):
            schema({'$ref': '#/defs/current'}, {'state': 'playing', 'revision': 'i-2'})  # Its rooms are what the person has to see.
        for name in ('apply', 'transport', 'output'):
            self.assertIn('never put in a newer one', DOC['operations'][name]['request']['properties']['engineInstance']['description'].lower())
        for case in EXAMPLES['apply']['request']['valid']:  # No example teaches a plain Stop to carry it.
            kinds = {(one['kind'], one.get('action')) for one in case['body']['changes']}
            if kinds == {('transport', 'stop')}:
                self.assertNotIn('expect', case['body'], case['note'])

    def test_a_step_down_makes_nobody_louder(self):
        text = ' '.join((ROOT / 'README.md').read_text().split())
        self.assertIn('has `onlyDown: true`:** it never makes any room louder', text)
        self.assertIn('every bus that leads to one of them, also an empty one', text)
        self.assertIn('stays silent, unless a `route` or a `crossfade` in this list fulfils', text)
        for case in EXAMPLES['output']['request']['valid']:
            self.assertFalse(case['body'].get('onlyDown') and {'expect', 'from'} & set(case['body']), case['note'])
            self.assertEqual('expect' in case['body'], 'from' in case['body'], case['note'])  # A step up has both.
        volume, = [one for one in DOC['defs']['change']['oneOf'] if one['properties']['kind']['const'] == 'setVolume']
        self.assertIn('onlyDown', volume['properties'])
        route = {'changes': [{'kind': 'setRoute', 'route': 'r1', 'onlyDown': True}]}
        with self.assertRaises(ValidationError):  # Down with what?
            schema(DOC['operations']['apply']['request'], route)
        self.assertIn('hidden_part_missing', DOC['words']['field.error'])
        self.assertNotIn('hidden_part_missing', DOC['words']['field.confirm'])  # Nobody can say yes to it.

    def test_a_step_up_never_jumps(self):
        text = ' '.join((ROOT / 'README.md').read_text().split())
        for rule in ('never the number that it asked for', 'News counts only once the client shows it to the person', 'quieter now by more than 2',
                     'at most one step up under way for each output', 'All of these drop the steps up that still wait',
                     'quieter than was asked, by more than 2', 'the next press in the same direction asks for one step more than the last one did', 'An answer to an older step no longer counts', 'it then takes the quieter one as `from`', 'also the last one of a finger that has left',
                     'or what it has if the step left it as it was', 'A press in the other direction counts from what it reports'):
            self.assertIn(rule, text)
        for name in ('from', 'onlyDown', 'expect'):
            self.assertIn(name, DOC['operations']['output']['request']['properties'])
        schema({'$ref': '#/defs/current'}, {'routes': [], 'volume': 10, 'revision': 'k-1'})
        needs = DOC['operations']['output']['request']['dependentRequired']
        self.assertEqual((needs['expect'], needs['from']), (['from'], ['expect']))  # Both guards, or none.
        self.assertIn('volumes', DOC['operations']['output']['answer']['properties'])
        self.assertIn('volumes', DOC['operations']['apply']['answer']['properties']['results']['items']['properties'])

    def test_a_secret_never_travels_without_its_destination(self):
        text = ' '.join((ROOT / 'README.md').read_text().split())
        self.assertIn('**A secret never travels without its destination.**', text)
        self.assertIn('nothing is stored, neither the secret nor anything else', text)
        for old in ('goes along again', 'secretFor'):
            self.assertNotIn(old, text)
        self.assertIn('missing', DOC['words']['field.error'])
        self.assertIn('fields_invalid', DOC['operations']['change_line']['errors'])

    def test_the_silence_after_a_crash_ends_only_by_a_command_of_now(self):
        text = ' '.join((ROOT / 'README.md').read_text().split())
        self.assertIn('ends it, and only with a `requestId` and the present `engineInstance`,**', text)
        said = DOC['warnings']['still_silent_after_crash']
        self.assertIn('If the person asked for this sound', said)
        for word in ('requestId', 'engineInstance'):  # An own script learns from it what was missing.
            self.assertIn(word, said)

    def test_a_player_that_nobody_hears_is_not_shown_playing(self):
        for _, _, _, cases in self.parts():
            for case in cases['valid']:
                if isinstance(case['body'].get('inputs'), list):
                    heard = {route['from'] for route in case['body'].get('routes', []) if route['state'] != 'waiting'}
                    for one in case['body']['inputs']:
                        if one.get('whenUnheard') == 'pause' and one['state'] == 'playing':
                            self.assertIn(one['id'], heard, case['note'])

    def test_a_kind_says_enough_to_draw_its_form(self):
        types = DOC['words']['field.type']
        for case in EXAMPLES['line_kinds']['answer']['valid']:
            for kind in case['body']['kinds']:
                fields = {one['key']: one for one in kind['fields']}
                self.assertEqual(len(fields), len(kind['fields']), case['note'])
                if 'nobody knows' in case['note']:
                    continue
                self.assertIn(kind['direction'], DOC['words']['line.direction'])
                self.assertIn(kind['group'], DOC['words']['line.group'])
                self.assertLessEqual(set(kind.get('warnings', [])), set(DOC['words']['line.warnings']))
                for key, field in fields.items():
                    with self.subTest(kind['kind'], key=key):
                        self.assertIn(field['type'], types)
                        self.assertEqual('choices' in field, field['type'] == 'choice')
                        self.assertLessEqual({'form', 'example'} & set(field), {'form', 'example'} if field['type'] == 'address' else {'example'})
                        self.assertFalse('make' in field and field['type'] != 'secret')
                        self.assertFalse('default' in field and field['type'] == 'secret')
                        if field.get('keepsSecret'):
                            self.assertIn(field['type'], ('number', 'yes_no', 'choice'))
                        if 'onlyIf' in field:
                            other = fields[field['onlyIf']['key']]
                            self.assertNotIn('onlyIf', other)
                            self.assertLessEqual(set(field['onlyIf']['values']), {one['value'] for one in other['choices']})

    def test_which_secret_is_set_is_told_only_to_setup(self):
        words = {'secret_needed', 'secret_not_readable', 'secret_not_kept', 'secrets'}
        def refs(part):
            if isinstance(part, dict):
                for key, one in part.items():
                    if key == '$ref':
                        yield one.rsplit('/', 1)[1]
                    yield from refs(one)
            elif isinstance(part, list):
                for one in part:
                    yield from refs(one)
        for name, one in DOC['operations'].items():
            if one['right'] == 'setup':
                continue
            seen, new = set(), set(refs([one['answer'], one.get('event', {})]))
            while new:
                seen |= new
                new = {deep for part in new for deep in refs(DOC['defs'][part])} - seen
            self.assertFalse(seen & {'line', 'field', 'fieldError'}, name)
            self.assertFalse(words & set(one['errors']), name)
            for case in EXAMPLES[name]['answer']['valid']:
                self.assertFalse([word for word in words if word in json.dumps(case['body'])], case['note'])
        self.assertFalse(words & set(DOC['words']['reason']))
        self.assertIn('settings_missing', DOC['words']['reason'])

    def test_a_line_shows_no_secret(self):
        for name, part in (('add_line', 'settings'), ('change_line', 'settings')):
            self.assertTrue(DOC['operations'][name]['request']['properties'][part]['writeOnly'], name)
            self.assertIn('made', DOC['operations'][name]['answer']['properties'])
        for name in LINES:
            for case in EXAMPLES[name]['answer']['valid']:
                body = dict(case['body'])
                made = set(body.pop('made', {}))
                self.assertNotIn('SYNTHETIC-NOT-A-PASSWORD', json.dumps(body))
                for line in [*body.get('lines', []), *([body['line']] if 'line' in body else [])]:
                    self.assertFalse(set(line['settings']) & {*line.get('secrets', []), *made}, case['note'])

    def test_who_sends_is_told_only_to_setup(self):
        details = DOC['operations']['details']['answer']['properties']
        for name in ('hearing', 'others'):
            self.assertIn('Only with the right setup', details[name]['description'])
        for name, one in DOC['operations'].items():
            if name != 'details' and one['right'] != 'setup':
                for word in ('"hearing"', '"others"'):
                    self.assertNotIn(word, json.dumps(one['answer']), name)
        self.assertIn('other_sender', DOC['health'])
        self.assertNotRegex(DOC['health']['other_sender'], r'\d')  # Everybody sees this sentence.

    def test_a_setting_is_never_null(self):
        """What nobody chose is left out, so whoever sends the settings back changes nothing."""
        for name in LINES:
            for case in EXAMPLES[name]['answer']['valid']:
                for line in [*case['body'].get('lines', []), *([case['body']['line']] if 'line' in case['body'] else [])]:
                    self.assertNotIn(None, line['settings'].values(), case['note'])
        with self.assertRaises(ValidationError):
            schema({'$ref': '#/defs/line'}, {'id': 'a', 'direction': 'input', 'kind': 'vban', 'name': 'A', 'settings': {'delay': None}, 'revision': 'v'})

    def test_only_a_person_says_yes(self):
        for name in ('add_line', 'change_line'):
            confirm = DOC['operations'][name]['request']['properties']['confirm']
            self.assertIn('by yourself', confirm['description'])
            self.assertNotIn('confirm', DOC['operations'][name]['request'].get('required', []))
        asked = {field['confirm'] for case in EXAMPLES['errors']['answer']['valid'] for field in case['body'].get('fields', []) if 'confirm' in field}
        self.assertEqual(asked, set(DOC['words']['field.confirm']))
        self.assertLessEqual(asked, set(DOC['words']['line.warnings']))

    def test_the_fields_of_an_error_stand_only_there(self):
        for case in EXAMPLES['errors']['answer']['valid']:
            self.assertEqual('fields' in case['body'], case['body']['code'] == 'fields_invalid', case['note'])
            for field in case['body'].get('fields', []):
                self.assertIn(field['code'], DOC['words']['field.error'])
        for name in ('add_line', 'change_line'):
            self.assertIn('fields_invalid', DOC['operations'][name]['errors'])

    def test_with_control_only_one_kind_of_notice(self):
        """The text and the descriptions say it; that an engine does it is for its own tests."""
        text = ' '.join((ROOT / 'README.md').read_text().split())
        self.assertIn('word for word as for an `id` that does not exist', text)
        for name in ('notices', 'confirm_notice'):
            self.assertEqual(DOC['operations'][name]['right'], 'control')
            self.assertIn('update_went_back', DOC['operations'][name]['description'])

    def test_whoever_removes_says_which_one_he_saw(self):
        for name in ('change_line', 'remove_line'):
            self.assertLessEqual({'id', 'revision'}, set(DOC['operations'][name]['request']['required']))
            self.assertIn('stale', DOC['operations'][name]['errors'])

    def test_no_clock_decides_about_a_pairing(self):
        text = ' '.join((ROOT / 'README.md').read_text().split())
        for rule in ('**A pairing ends after about 90 days without use.**', '`endsAfterDays`: about so many days without use are left,**', 'No code waits for the clock', 'Nothing is decided by them.'):
            self.assertIn(rule, text)
        for gone in ('ended_by_clock', 'clock_changed', 'clock_jumps', 'endsAt'):
            self.assertNotIn(gone, text + json.dumps(DOC) + json.dumps(EXAMPLES))
        one = DOC['operations']['pairings']['answer']['properties']['pairings']['items']
        self.assertIn('endsAfterDays', one['required'])
        for date in ('pairedAt', 'lastUsed'):
            self.assertIn({'type': 'null'}, one['properties'][date]['anyOf'])

    def test_what_cannot_be_read_is_no_end_of_a_song(self):
        text = ' '.join((ROOT / 'README.md').read_text().split())
        for rule in ('never takes that for the end of a song', '**nothing starts by itself when the drive is back:**', '**This stop works like the Pause of a person**', '**The third in a row stops the player,**',
                     '**No kept place counts for another file,**', 'is never skipped', '**Two reasons at once:** this one goes before `no_output`', 'It has no `reason` until somebody presses Play', 'is looked at before the old sound ends'):
            self.assertIn(rule, text)
        words = ('library_gone', 'library_changed', 'library_io', 'path_refused', 'permission_denied', 'file_damaged', 'file_changed', 'file_missing')
        self.assertLessEqual(set(words), set(DOC['words']['reason']))
        for operation in ('transport', 'apply'):  # `resume` with `expect` goes in an `apply`.
            self.assertLessEqual(set(words), set(DOC['operations'][operation]['errors']), operation)
        for word in words:  # What the player shows and what a refused Play says is one sentence.
            self.assertIn(f'| `{word}` | "{DOC["errors"][word]["message"]}" |', text)

    def test_the_order_of_a_search(self):
        text = ' '.join((ROOT / 'README.md').read_text().split())
        places = [text.index(f'`{word}`', text.index('one order for all sources')) for word in DOC['words']['search.match']]
        self.assertEqual(places, sorted(places))
        item = DOC['operations']['search']['answer']['properties']['sources']['items']['properties']['items']['items']
        browse = DOC['operations']['browse']['answer']['properties']['items']['items']
        self.assertEqual({name: item['properties'][name] for name in browse['properties']}, browse['properties'])
        self.assertEqual(set(item['properties']) - set(browse['properties']), {'in', 'match'})
        self.assertEqual(DOC['operations']['search']['http']['method'], 'post')  # Its text is never in an address.

    def test_a_place_in_the_list_is_never_a_number(self):
        changes = {one['properties']['kind']['const']: one['properties'] for one in DOC['defs']['change']['oneOf']}
        for name in ('enqueue', 'moveQueued', 'dequeue'):
            self.assertFalse([field for field, one in changes[name].items() if one.get('type') == 'integer'], name)

    def test_requests_are_closed_and_answers_open(self):
        for name, operation in DOC['operations'].items():
            self.assertIs(operation['request']['additionalProperties'], False, name)
            self.assertNotIn('additionalProperties', operation['answer'], name)
            self.assertIn(operation['right'], ('view', 'control', 'setup'))

    def test_the_sentences_of_the_errors_hold_no_place_for_a_name(self):
        for code, texts in DOC['errors'].items():
            schema({'$ref': '#/defs/word'}, code)
            self.assertIn(texts['status'], (400, 401, 403, 404, 409, 410, 412, 413, 429, 503, 504, 507))
            for text in (texts['message'], texts['next']):
                self.assertRegex(text, r'^[A-Z][^{}%<>]+[.]$')


if __name__ == '__main__':
    unittest.main()
