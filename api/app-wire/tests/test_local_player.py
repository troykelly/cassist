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


SNAPSHOT_BYTES = 4 * 1024
UNKNOWN = '**unknown**'
NEVER = ('never', 'never', 'never')
SAME = 'same name'
# Command, browse and snapshot, for each error name of the player.
OUTCOMES = {
    'player_busy': (f'full queue: error `rate_limited`; no answer yet: {UNKNOWN}', '`unavailable`', 'never'),
    'timed_out': (UNKNOWN, '`unavailable`', 'never'),
    'player_unavailable': (UNKNOWN, '`unavailable`', 'never'),
    'server_io': (UNKNOWN, '`unavailable`', 'never'),
    'internal': (UNKNOWN, '`unavailable`', SAME),
    'shutting_down': ('error `unavailable`', '`unavailable`', 'never'),
    'not_active': ('rejected `not_active`', 'never', 'never'),
    'invalid_position': ('rejected `invalid_position`', 'never', 'never'),
    'track_changed': ('rejected `stale_track`', 'never', 'never'),
    'nothing_playable': ('rejected `nothing_playable`', 'never', 'never'),
    'library_busy': ('rejected `library_busy`', '`rate_limited`', 'never'),
    'library_io': ('rejected `library_io`', '`unavailable`', SAME),
    'not_found': ('rejected `not_found`', '`not_found`', SAME),
    'path_refused': ('rejected `not_found`', '`not_found`', SAME),
    'permission_denied': ('rejected `permission_denied`', '`not_found`', SAME),
    'not_a_regular_file': ('rejected `not_a_regular_file`', '`not_found`', SAME),
    'unsupported_type': ('rejected `unsupported_type`', '`not_found`', SAME),
    'unsupported_kernel': ('rejected `unsupported_kernel`', '`unavailable`', SAME),
    'list_truncated': ('never', 'no error; sets `truncated`', 'never'),
    **dict.fromkeys(('decoder_failed', 'decoder_unavailable', 'output_failed', 'output_unavailable'),
                    ('never', 'never', SAME)),
    'output_limits': ('never', 'never', '`output_unavailable`'),
    **dict.fromkeys((
        'malformed_request', 'request_too_large', 'request_timed_out', 'invalid_arguments',
        'invalid_response', 'client_io', 'busy', 'player_starting', 'not_running', 'wrong_user', 'already_running',
        'source_unavailable', 'source_no_space',
        'library_unavailable', 'source_cache_unavailable', 'unsupported_device', 'shutdown_incomplete',
        'runtime_directory_missing', 'runtime_directory_refused', 'socket_refused',
        'socket_unavailable', 'user_unavailable',
        'lan_address_invalid', 'lan_address_not_private', 'lan_port_refused',
        'announce_card_unknown', 'announce_failed', 'announce_needs_ipv4', 'announce_needs_lan_address',
        'announce_not_on_loopback', 'announce_several_addresses',
        'speakers_address_refused', 'speakers_or_device', 'speakers_unavailable',
        'lan_listener_ambiguous', 'lan_listener_missing', 'lan_listener_unknown', 'lan_unavailable',
        'lan_listener_invalid', 'lan_listener_not_passed',
        'lan_player_not_offered',
        'lan_no_thread', 'pairing_authority_unavailable', 'pairing_right_not_storable',
        'state_directory_missing', 'state_directory_refused', 'state_option_missing',
        'identity_clock_wrong', 'identity_failed', 'identity_in_use', 'identity_no_space',
        'identity_unavailable', 'identity_key_damaged', 'identity_key_missing',
        'identity_unsafe_directory', 'identity_unsafe_file',
        'lan_address_missing', 'lan_storage_slow', 'lan_listener_failed', 'lan_port_in_use', 'lan_process_not_protected', 'lan_service_ended',
        'lan_failed', 'lan_off', 'lan_starting',
        'pairing_store_damaged', 'pairing_store_in_use', 'pairing_store_invalid_identity', 'pairing_store_other_identity', 'pairing_store_too_large',
        'pairing_store_unavailable', 'pairing_store_unsafe_directory', 'pairing_store_unsafe_file', 'pairing_store_unsupported_version', 'pairing_stored_clock_ahead',
        'pairing_capacity', 'pairing_clock_ahead', 'pairing_failed', 'pairing_no_place', 'pairing_now', 'not_first_setup', 'pairing_save_failed',
        'pairing_save_invalid', 'pairing_save_no_space', 'pairing_save_too_large', 'pairing_save_unknown',
        'certificate_renewing', 'clock_behind', 'clock_not_set', 'restart_needed', 'save_failed', 'storage_full',
        'storage_slow', 'unsaved_removal', 'owner_not_confirmed', 'state_directory_not_closed', 'lan_helpers_not_protected',
        'state_directory_entered', 'state_directory_opened', 'state_directory_unclear', 'state_directory_check_slow', 'state_directory_not_ready', 'lan_sound_not_direct',
        'confirmation_unavailable', 'lan_lock_unavailable',
        'decoder_limits', 'lan_helpers_slow', 'lan_helpers_unclear', 'lan_key_unprotected',
        'backup_file_damaged', 'backup_file_newer', 'backup_file_unknown', 'restore_key_exists', 'restore_other_begun', 'restore_pairings_present', 'restore_unfinished',
        'backup_disk_failed', 'backup_disk_full', 'backup_disk_without_modes', 'backup_file_exists', 'backup_folder_missing',
        'backup_folder_refused', 'backup_not_made', 'backup_pairings_not_saved', 'backup_spool_failed', 'backup_spool_not_in_memory',
        'backup_disk_in_memory', 'backup_file_missing', 'backup_file_unreadable', 'backup_inside_state', 'restore_clock_wrong', 'restore_folder_not_empty', 'backup_not_noted',
        'backup_pairings_damaged', 'backup_pairings_newer',
        'address_changed', 'identity_key_created', 'lan_service_failed', 'pairing_directory_in_use', 'pairing_save_unconfirmed',
        ), NEVER),
}


def validate(name, value):
    Draft202012Validator({**DOC, '$ref': f'#/$defs/{name}'}, registry=REGISTRY).validate(value)


def body_of(name, frame):
    return frame if name in WATCH_ENVELOPES else frame['body']


def refusals(name, value):
    """Names each schema rule that refuses a value, with the place it refuses.

    Of a `oneOf`, only the branch that the value means counts: the one that has
    its `kind` or `outcome`, or that is not null.
    """
    def named(error):
        if error.validator != 'oneOf':
            place = '.'.join(map(str, error.absolute_path)) or 'body'
            detail = ''
            if error.validator == 'required':
                detail = ' ' + re.match(r"'(\w+)' is a required", error.message)[1]
            return {f'{error.validator}{detail} at {place}'}
        branches = {}
        for inner in error.context:
            branches.setdefault(inner.schema_path[0], []).append(inner)
        meant = [set().union(*map(named, inner)) for inner in branches.values()
                 if not any(is_other(error, one) for one in inner)]
        return set.intersection(*meant) if meant else {
            f"oneOf at {'.'.join(map(str, error.absolute_path)) or 'body'}"}

    def is_other(parent, inner):
        place = list(inner.absolute_path)[len(parent.absolute_path):]
        return (inner.validator == 'type' and not place and inner.validator_value == 'null'
                or inner.validator in ('const', 'enum') and place in (['kind'], ['outcome']))

    errors = Draft202012Validator({**DOC, '$ref': f'#/$defs/{name}'}, registry=REGISTRY).iter_errors(value)
    return set().union(*map(named, errors))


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


def flat(path):
    """The text of a document without its line breaks."""
    return ' '.join(path.read_text().split())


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
                    # Exactly this rule, so that no example is refused by accident.
                    self.assertEqual(refusals(name, body_of(name, case['frame'])), {case['rule']})

    def test_every_required_field_is_required(self):
        optional = {('browseRequest', 'id'), ('browseRequest', 'cursor')}
        tried = set()

        def walk(name, whole, node, path):
            if isinstance(node, list):
                for index, item in enumerate(node):
                    walk(name, whole, item, [*path, index])
            if not isinstance(node, dict):
                return
            for key in list(node):
                if (name, key) not in optional:
                    kept = dict(node)
                    del node[key]
                    place = '.'.join(map(str, path)) or 'body'
                    with self.subTest(name=name, place=place, key=key):
                        self.assertEqual(refusals(name, whole), {f'required {key} at {place}'})
                    tried.add((frozenset(kept), key))
                    node.clear()
                    node.update(kept)
                walk(name, whole, node[key], [*path, key])

        for name, group in EXAMPLES.items():
            for case in copy.deepcopy(group['valid']):
                body = body_of(name, case['frame'])
                walk(name, body, body, [])

        def required(node):
            if isinstance(node, list):
                for item in node:
                    yield from required(item)
            elif isinstance(node, dict):
                if node.get('type') == 'object' and 'properties' in node:
                    yield from ((frozenset(node['properties']), key) for key in node['required'])
                for item in node.values():
                    yield from required(item)
        self.assertEqual(set(required(DOC['$defs'])) - tried, set())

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
            self.assertLess(len(json.dumps(event).encode()), SNAPSHOT_BYTES)

    def test_every_player_error_name_is_mapped_once(self):
        used = set()
        for path in (ROOT.parents[1] / 'engine/src/local_player').rglob('*.rs'):
            if path.name != 'tests.rs':
                source = path.read_text().split('mod tests {')[0]
                used |= set(re.findall(r'"([a-z]+(?:_[a-z0-9]+)+|busy|internal)"', source))
        used -= {'snake_case', 'pcm_f32le'}  # An instruction to serde, and a format of ffmpeg.
        stated = {}
        for names, *outcome in table('### Player error names'):
            for name in re.findall(r'`(\w+)`', names):
                self.assertNotIn(name, stated)
                stated[name] = tuple(outcome)
        self.assertEqual(stated, OUTCOMES)
        self.assertEqual(set(stated), used)

        reasons = set(DOC['$defs']['commandResult']['oneOf'][1]['properties']['reason']['enum'])
        self.assertEqual({command.split('`')[1] for command, _, _ in stated.values()
                          if command.startswith('rejected')}, reasons)
        self.assertEqual({row[0] for row in table('The fixed reasons are:\n')} -
                         {'`not_a_regular_file`, `unsupported_type`'},
                         {f'`{reason}`' for reason in reasons - {'not_a_regular_file', 'unsupported_type'}})
        self.assertEqual({name for name, outcome in stated.items() if outcome[2] == 'same name'},
                         set(DOC['$defs']['playbackError']['enum']))
        codes = set(re.findall(r'`(\w+)`', TEXT.split('Browse uses only the codes ')[1].split('.')[0]))
        self.assertLessEqual({browse.strip('`') for _, browse, _ in stated.values()
                              if browse.startswith('`')}, codes)

    def test_older_documents_limit_their_exceptions_to_this_extension(self):
        """Each rule stays, directly followed by an exception with all its conditions."""
        root = ROOT.parents[1]
        watched = 'had a live player watch with this same pairing'
        verified = ('if the origin, certificate, pin and bearer all verify', 'only the instance differs')
        for path, rule, conditions in (
            ('engine/lan-service.md',
             'clients must not add background reconnects, polling, or keepalive workarounds.', (watched,)),
            ('api/app-wire/README.md', 'close and reacquire trusted state, not a cloud fallback.',
             (watched, *verified, 'the engine echoes that header again')),
            ('api/app-wire/README.md',
             "any other client's reconnect policy must be bounded and honour `Retry-After`.",
             (watched, 'limit the rate of attempts', 'and honour `Retry-After`')),
            ('api/app-wire/README.md', 'client must drop all replies to locally cancelled IDs.',
             ('`localplayer.command`',)),
            ('api/v1/README.md', 'must not adopt its expectation from the hello it needs to check.',
             (watched, *verified)),
            ('docs/ws-routing.md', 'require a new explicit decision, not an automatic retry.',
             ('`localplayer.command`', 'whose trigger is independent of that player',
              'once the client has a fresh snapshot')),
        ):
            with self.subTest(path=path, rule=rule):
                _, after = flat(root / path).split(rule)
                exception = after.split('. ')[0]
                self.assertRegex(exception, r'^ (The only exception|Only for)')
                for condition in ('`Cassist-Local-Player: 1`', *conditions):
                    self.assertIn(condition, exception)
        self.assertEqual(len(table('### Exceptions in older documents')), 7)

        # The seventh has its conditions in one place, which the older document names.
        routing = flat(root / 'android/routing.md').split('terminal local blocking requires trusted repair, not a timer or network change.')[1]
        self.assertIn('A refused login is another one: the same credential may be tried again by a timer, within the limits of '
                      '[After a 401](../api/app-wire/local-player.md#after-a-401).', routing)
        again = flat(ROOT / 'local-player.md').split('#### After a 401')[1].split('A connection that never had a player watch')[0]
        for condition in ('one hour after the last try, plus a random 0 to 50%, and only for 14 days', 'the client stores the present time in its place',
                          'at most once a minute', 'Only for a pairing that has had a live player watch', 'never while a person is entering a new code',
                          'whole check of the certificate first, and sends nothing to an address with another key',
                          'A try that works, a new pairing, or removing this one ends the tries'):
            self.assertIn(condition, again)

        # The contract itself states the same conditions.
        contract = flat(ROOT / 'local-player.md')
        self.assertIn('restore **a player watch that was live with this same pairing', contract)
        self.assertIn('If the certificate, origin and pin verify, the engine accepts the bearer, '
                      'and only the instance in the hello differs', contract)

    def test_older_documents_state_what_holds_beside_the_exceptions(self):
        root = ROOT.parents[1]
        for path, sentence in (
            ('engine/lan-service.md', 'on every connection that negotiated that header, from the first '
             'one on and with or without a watch.'),
            ('engine/lan-service.md', 'If all of this could be set, an engine on Linux echoes the offer, '
             'also without a player and for a controller without the right.'),
            ('api/app-wire/README.md', 'while it is loading them or cannot read them, it answers the '
             '`503` below instead, never this `401`.'),
            ('docs/ws-routing.md', 'has ended: one whose trigger is unknown, and one triggered by the '
             "reconnection or by a change in the player's state. The unknown command itself is never "
             'sent again.'),
            ('api/v1/README.md', 'The mark holds no grant, nonce or token, and is not the '
             'pending-attempt fence just named.'),
            ('api/v1/README.md', 'it is not reconciliation and never permits a second send.'),
        ):
            with self.subTest(path=path, sentence=sentence):
                self.assertIn(sentence, flat(root / path))

    def test_documented_limits_match_the_schema(self):
        defs = DOC['$defs']
        limits = {row[0]: row[1] for row in table('## Limits')}
        self.assertEqual(limits['Items in one page'], str(defs['browseResult']['properties']['items']['maxItems']))
        self.assertEqual(limits['Files in one queue'].replace(',', ''),
                         str(defs['queue']['properties']['length']['maximum']))
        self.assertEqual(limits['Title'], f"{defs['title']['maxLength']} UTF-8 bytes")
        self.assertEqual(defs['track']['properties']['positionMs']['maximum'], 7 * 24 * 3600 * 1000)
        self.assertEqual(limits['Snapshot message'], f'{SNAPSHOT_BYTES // 1024} KiB')
        self.assertEqual(limits['Time left at handover'], '500 ms or more')
        handover = TEXT.split('**Handover** is')[1].split('\n\n')[0]
        self.assertEqual(re.findall(r'\d+', handover), ['500', '500', '500'])
        self.assertIn('answered 250 ms before the deadline', TEXT)
        # Deadline; current work and waiting commands, 3 s each; coalescing and
        # acknowledgement. A stop can wait before, between and after the others.
        source = (ROOT.parents[1] / 'engine/src/local_player/audio/handover.rs').read_text()
        others = int(re.search(r'const MAX_WAITING: usize = (\d+);', source)[1])
        waiting = others + others + 1
        steps = 1 + waiting
        total = 5 + steps * 3 + 1 + 10
        self.assertLess(total, 60)
        self.assertIn(f'needs at most {steps} steps', TEXT)
        self.assertIn(f'and {waiting} waiting commands', TEXT)
        self.assertRegex(TEXT, rf'at most {others} are not a `stop`')
        self.assertRegex(TEXT, rf'That is {total}\s+seconds')
        self.assertIn('- **60 seconds** have passed since the client received the fresh snapshot', TEXT)
        self.assertIn('after 60 seconds at the latest', limits['Block after an unknown outcome'])
        for part, field in (('queue', 'position'), ('queue', 'length'), ('skipped', 'count')):
            self.assertEqual(defs[part]['properties'][field]['maximum'], 1024)
