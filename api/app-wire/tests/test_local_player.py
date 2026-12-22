# SPDX-License-Identifier: Apache-2.0
"""Offline local player binding vectors; not a player, socket or authority test."""
import copy
import json
import re
import unittest

from jsonschema import Draft202012Validator, ValidationError
from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012
from test_wire import OPS, ROOT, parse

DOC = json.loads((ROOT / 'local-player.schema.json').read_text())
EXAMPLES = json.loads((ROOT / 'local-player.examples.json').read_text())
TEXT = (ROOT / 'local-player.md').read_text()
REGISTRY = Registry().with_resource(
    'https://schemas.cassist.invalid/api/app-wire/session-watch.schema.json',
    Resource(json.loads((ROOT / 'session-watch.schema.json').read_text()), DRAFT202012))
OPERATIONS = {'watchRequest': 'localplayer.watch', 'commandRequest': 'localplayer.command',
              'browseRequest': 'localplayer.browse'}
WATCH_ENVELOPES = {'watchEvent', 'watchEnd', 'watchAck', 'watchClose'}


def validate(name, value):
    Draft202012Validator({**DOC, '$ref': f'#/$defs/{name}'}, registry=REGISTRY).validate(value)


def meaning(name, value):
    """Rules of the document that JSON Schema cannot express."""
    def walk(node):
        if isinstance(node, float):
            raise ValidationError('numbers are integer tokens')
        if isinstance(node, dict):
            for key, item in node.items():
                if key in ('title', 'lastTitle') and item is not None and len(item.encode()) > 255:
                    raise ValidationError('title bytes')
                walk(item)
        elif isinstance(node, list):
            for item in node:
                walk(item)
    walk(value)
    if name in ('watchResult', 'watchEvent'):
        queue, skipped = value['snapshot']['queue'], value['snapshot']['skipped']
        if queue and queue['position'] > queue['length']:
            raise ValidationError('queue position')
        if queue and skipped and skipped['count'] > queue['length']:
            raise ValidationError('skipped count')
    if name == 'browseResult':
        ids = [item['id'] for item in value['items']]
        if len(set(ids)) != len(ids) or value['id'] in ids:
            raise ValidationError('repeated identifier')


def receive(name, frame):
    """Checks one frame exactly as its receiver must: envelope, then body."""
    raw = json.dumps(frame, ensure_ascii=False).encode()
    decoded = parse(raw, server=EXAMPLES[name]['sender'] == 'engine', extension=validate)
    if name in WATCH_ENVELOPES:
        if decoded['type'] != name:
            raise ValidationError('type')
        body = decoded
    else:
        body = decoded['body']
        validate(name, body)
    meaning(name, body)
    return decoded


def example(name, index=0):
    return copy.deepcopy(EXAMPLES[name]['valid'][index]['frame'])


def table(heading):
    """Rows of the first table after a heading, as lists of cells."""
    section = TEXT.split(f'\n{heading}\n', 1)[1]
    rows = re.search(r'(?:^\|.*\n)+', section, re.M)[0].splitlines()[2:]
    return [[cell.strip() for cell in row.strip('|').split('|')] for row in rows]


class LocalPlayer(unittest.TestCase):
    def test_every_message_has_valid_and_invalid_examples(self):
        Draft202012Validator.check_schema(DOC)
        parts = {'id', 'title', 'trackInstance', 'playbackError', 'track', 'queue', 'skipped',
                 'snapshot', 'item'}
        self.assertEqual(set(EXAMPLES), set(DOC['$defs']) - parts)
        for name, group in EXAMPLES.items():
            self.assertTrue(group['valid'] and group['invalid'], name)
            for case in group['valid']:
                with self.subTest(name=name, valid=case['note']):
                    self.assertEqual(receive(name, case['frame']), case['frame'])
                    if name in OPERATIONS:
                        self.assertEqual(case['frame']['op'], OPERATIONS[name])
            for case in group['invalid']:
                with self.subTest(name=name, invalid=case['note']):
                    if name not in WATCH_ENVELOPES:
                        # The envelope is good, so it is the body that is refused.
                        parse(json.dumps(case['frame']).encode(), server=group['sender'] == 'engine')
                    with self.assertRaises(ValidationError):
                        receive(name, case['frame'])

    def test_every_object_is_closed_and_every_value_bounded(self):
        def walk(node, path):
            if isinstance(node, list):
                for index, item in enumerate(node):
                    walk(item, f'{path}/{index}')
            if not isinstance(node, dict):
                return
            conditional = re.search(r'/(if|then)(/|$)', path)
            if not conditional:
                if node.get('type') == 'object':
                    self.assertIs(node.get('additionalProperties'), False, path)
                if node.get('type') == 'string':
                    self.assertIn('pattern', node, path)
                    self.assertTrue(node['pattern'].endswith(r'(?![\s\S])'), path)
                if node.get('type') == 'integer':
                    self.assertTrue({'minimum', 'maximum'} <= node.keys(), path)
                if node.get('type') == 'array':
                    self.assertIn('maxItems', node, path)
            for key, item in node.items():
                walk(item, f'{path}/{key}')
        walk(DOC['$defs'], '$defs')

    def test_extension_envelopes_and_operations_stay_out_of_the_base_protocol(self):
        self.assertTrue(set(OPERATIONS.values()).isdisjoint(OPS))
        for name in WATCH_ENVELOPES:
            engine = EXAMPLES[name]['sender'] == 'engine'
            raw = json.dumps(example(name)).encode()
            with self.assertRaises(ValidationError):
                parse(raw, server=engine)
            with self.assertRaises(ValidationError):
                parse(raw, server=not engine, extension=validate)

    def test_rules_beyond_the_schema(self):
        event = example('watchEvent')
        for path, value in ((('queue', 'position'), 13), (('skipped', 'count'), 13),
                            (('track', 'title'), '\u00e9' * 128), (('track', 'positionMs'), 1.0)):
            changed = copy.deepcopy(event)
            changed['snapshot'][path[0]][path[1]] = value
            with self.subTest(path=path):
                validate('watchEvent', changed)
                with self.assertRaises(ValidationError):
                    receive('watchEvent', changed)
        event['snapshot']['track']['title'] = '\u00e9' * 127
        receive('watchEvent', event)

        page = example('browseResult')
        page['body']['items'][1]['id'] = page['body']['items'][0]['id']
        with self.assertRaises(ValidationError):
            receive('browseResult', page)
        page['body']['items'][1]['id'] = page['body']['id']
        with self.assertRaises(ValidationError):
            receive('browseResult', page)

    def test_titles_refuse_what_the_player_refuses(self):
        for character in '\0\n\x1b\x7f\x9b\u061c\u200e\u200f\u2028\u2029\u202a\u202e\u2066\u2069/':
            with self.subTest(character=ascii(character)), self.assertRaises(ValidationError):
                validate('title', f'a{character}b')
        for title in ('\u05e9\u05d9\u05e8', 'a\\b', '..', ' ', '\U0001f3b5'):
            validate('title', title)

    def test_the_largest_messages_fit(self):
        def ident(number):
            return f'{number:021d}A'
        # json.dumps escapes these, which is the longest form they can take.
        for title in ('"' * 255, '\u00e9' * 127, '\U0001f3b5' * 63):
            page = {'id': ident(0), 'title': title, 'nextCursor': ident(99), 'truncated': False,
                    'items': [dict(id=ident(n), kind='folder', title=title) for n in range(1, 65)]}
            validate('browseResult', page)
            self.assertLess(len(json.dumps(page).encode()), 64 * 1024)
            event = example('watchEvent')
            event['snapshot']['track']['title'] = title
            event['snapshot']['skipped']['lastTitle'] = title
            receive('watchEvent', event)
            self.assertLess(len(json.dumps(event).encode()), 4 * 1024)

    def test_every_player_error_name_is_mapped_once(self):
        used = set()
        for path in (ROOT.parents[1] / 'engine/src/local_player').rglob('*.rs'):
            if path.name != 'tests.rs':
                source = path.read_text().split('mod tests {')[0]
                used |= set(re.findall(r'"([a-z]+(?:_[a-z]+)+|busy|internal)"', source))
        rows = table('### Player error names')
        mapped = [name for row in rows for name in re.findall(r'`(\w+)`', row[0])]
        self.assertEqual(sorted(mapped), sorted(used))
        self.assertTrue({'player_busy', 'timed_out', 'decoder_failed'} <= used)

        reasons = set(DOC['$defs']['commandResult']['oneOf'][1]['properties']['reason']['enum'])
        codes = set(re.findall(r'`(\w+)`', TEXT.split('Browse uses only the codes ')[1].split('.')[0]))
        stated = {}
        for name_cell, command, browse, snapshot in rows:
            for name in re.findall(r'`(\w+)`', name_cell):
                stated[name] = (command, browse, snapshot)
                rejected = re.match(r'rejected `(\w+)`', command)
                if rejected:
                    self.assertIn(rejected[1], reasons, name)
                error = re.match(r'`(\w+)`', browse)
                if error:
                    self.assertIn(error[1], codes, name)
                self.assertEqual(snapshot == 'same name',
                                 name in DOC['$defs']['playbackError']['enum'], name)
        for name in ('player_busy', 'timed_out'):
            self.assertEqual(stated[name][0], '**unknown**')
        # Every reason has a source: a player name, or the track check itself.
        self.assertEqual(reasons, {'stale_track'} | {
            found[1] for command, _, _ in stated.values()
            if (found := re.match(r'rejected `(\w+)`', command))})

    def test_documented_limits_match_the_schema(self):
        defs = DOC['$defs']
        limits = {row[0]: row[1] for row in table('## Limits')}
        self.assertEqual(limits['Items in one page'], str(defs['browseResult']['properties']['items']['maxItems']))
        self.assertEqual(limits['Files in one queue'].replace(',', ''),
                         str(defs['queue']['properties']['length']['maximum']))
        self.assertEqual(limits['Title'], f"{defs['title']['maxLength']} UTF-8 bytes")
        self.assertEqual(defs['track']['properties']['positionMs']['maximum'], 7 * 24 * 3600 * 1000)
