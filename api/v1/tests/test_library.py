# SPDX-License-Identifier: Apache-2.0
import base64
from copy import deepcopy
import unittest

from jsonschema import ValidationError

from contract_validation import SPEC, SemanticValidationError, check_artwork, check_named, check_response
from test_contract import EXCHANGES

CASES = {case['name']: case for case in EXCHANGES}


class LibraryContract(unittest.TestCase):
    def test_no_source_allocation_endpoint_on_get(self):
        self.assertEqual(set(SPEC['paths']['/v1/library/items/{itemId}/resolve']), {'post'})
        self.assertEqual(set(SPEC['paths']['/v1/library/search']), {'post'})
        search = SPEC['paths']['/v1/library/search']['post']
        self.assertNotIn('parameters', search)  # Query text is never placed in the URL.
        self.assertNotIn('security', search)

    def test_library_reads_cannot_return_unrelated_control_errors(self):
        for route, methods in SPEC['paths'].items():
            if not route.startswith(('/v1/providers', '/v1/library')) or route.endswith('/resolve'):
                continue
            for method, operation in methods.items():
                for status, problem, title in ((409, 'graph_cycle', 'Graph cycle'),
                                               (409, 'queue_limit', 'Queue limit'),
                                               (409, 'unsupported_command', 'Unsupported command'),
                                               (429, 'replay_capacity', 'Replay capacity'),
                                               (503, 'write_in_flight', 'Write in flight')):
                    with self.subTest(route=route, status=status, problem=problem), self.assertRaises(ValidationError):
                        check_response({'path': route, 'method': method, 'request': {}}, {
                            'status': status,
                            'headers': {'Cache-Control': 'no-store', **({'Retry-After': 1} if status != 409 else {})},
                            'mediaType': 'application/problem+json',
                            'body': {'type': f'/problems/{problem}', 'title': title, 'status': status},
                        })
                    self.assertIn(str(status), operation['responses'])

    def test_a_device_without_access_for_now(self):
        """The one problem with a fourth field, and no other has it."""
        good = {'type': '/problems/no_access_now', 'title': 'No access now', 'status': 503, 'noAccess': 'limit_unknown'}
        usual = {'type': '/problems/unavailable', 'title': 'Unavailable', 'status': 503}
        for name in ('Problem503', 'LibraryRead503Problem'):
            check_named(name, good)
            check_named(name, {**good, 'noAccess': 'a_word_of_later'})
            check_named(name, usual)
            for bad in ({**usual, 'noAccess': 'limit_unknown'}, {**usual, 'title': 'No access now'}, {**good, 'title': 'Unavailable'},
                        {key: value for key, value in good.items() if key != 'noAccess'}, {**good, 'noAccess': 'No word'}, {**good, 'device': 'x'}):
                with self.subTest(name, bad=bad), self.assertRaises(ValidationError):
                    check_named(name, bad)
        check_named('PairingProblem503', usual)
        with self.assertRaises(ValidationError):
            check_named('PairingProblem503', good)  # Whoever pairs has no credential yet.
        for name, problem in (('Problem401', 'unauthenticated'), ('Problem429', 'rate_limited')):
            with self.assertRaises(ValidationError):
                check_named(name, {'type': f'/problems/{problem}', 'title': problem.capitalize().replace('_', ' '), 'status': int(name[-3:]), 'noAccess': 'limit_unknown'})

    def test_search_query_uses_unicode_scalar_count_and_explicit_whitespace(self):
        sample = CASES['search partial failure']['request']['body']
        check_named('LibrarySearchRequest', {**sample, 'q': '🎵' * 128})
        for q in ('🎵' * 129, '\u0085\u202f', '\ud800', 'music\nnext'):
            with self.subTest(length=len(q)), self.assertRaises(ValidationError):
                check_named('LibrarySearchRequest', {**sample, 'q': q})

    def test_parts_continuation_matches_previous_page(self):
        for label in ('audiobook tracks', 'audiobook chapters'):
            first = deepcopy(CASES[label])
            previous = first['response']['body']
            previous['durationMs'] = 3
            previous['nextCursor'] = 'part_next'
            previous['parts'][0]['endMs'] = 1
            check_response(first, first['response'])
            continued = deepcopy(first)
            continued['request']['query'] = {'after': 'part_next'}
            body = continued['response']['body']
            body.update(parts=[{'id': 'X' * 22, 'title': 'Synthetic next', 'startMs': 1, 'endMs': 3}],
                        nextCursor=None)
            check_response(continued, continued['response'], previous_part_page=previous)
            with self.assertRaises(SemanticValidationError):
                check_response(continued, continued['response'])
            body['parts'][0]['startMs'] = 2
            if label.endswith('tracks'):
                with self.assertRaises(SemanticValidationError):
                    check_response(continued, continued['response'], previous_part_page=previous)
            else:
                check_response(continued, continued['response'], previous_part_page=previous)
            for start in (0, 3):
                body['parts'][0]['startMs'] = start
                with self.assertRaises(SemanticValidationError):
                    check_response(continued, continued['response'], previous_part_page=previous)

    def test_lone_part_requires_positive_span(self):
        part = CASES['audiobook tracks']['response']['body']['parts'][0]
        check_named('LibraryPart', part)
        for end in (0, 1):
            with self.assertRaises(SemanticValidationError):
                check_named('LibraryPart', {**part, 'startMs': 1, 'endMs': end})

    def test_only_explicit_variant_selection(self):
        emby = {'kind': 'emby', 'versionId': 'V' * 22}
        check_named('ResolveLibrarySelection', emby)
        check_named('ResolveLibrarySelection', {'kind': 'audiobookshelf'})
        for bad in ({**emby, 'positionMs': 0}, {'kind': 'emby'},
                    {**emby, 'sourceId': 'queue-source'},
                    {'kind': 'audiobookshelf', 'chapterId': 'C' * 22},
                    {**emby, 'versionId': 'https://provider.invalid/private'}):
            with self.subTest(bad=bad), self.assertRaises(ValidationError):
                check_named('ResolveLibrarySelection', bad)

    def test_resume_states_do_not_fabricate_a_position(self):
        check_named('LibraryResume', {'state': 'confirmed', 'positionMs': 1000, 'basis': 'provider_checkpoint'})
        check_named('LibraryResume', {'state': 'finished', 'basis': 'local_presentation'})
        for state in ('none', 'unconfirmed', 'unavailable'):
            check_named('LibraryResume', {'state': state})
            with self.assertRaises(ValidationError):
                check_named('LibraryResume', {'state': state, 'positionMs': 0})
        for bad in ({'state': 'confirmed', 'positionMs': 1000},
                    {'state': 'confirmed', 'positionMs': 0, 'basis': 'bytes_fetched'},
                    {'state': 'confirmed', 'positionMs': -1, 'basis': 'local_presentation'}):
            with self.assertRaises(ValidationError):
                check_named('LibraryResume', bad)

    def test_search_fanout_limits_and_binding(self):
        case = deepcopy(CASES['search partial failure'])
        request, response = case['request']['body'], case['response']
        check_named('LibrarySearchRequest', request)
        check_response(case, response)
        for scopes in ([], request['scopes'] * 3):
            with self.assertRaises(ValidationError):
                check_named('LibrarySearchRequest', {**request, 'scopes': scopes})
        with self.assertRaises(SemanticValidationError):
            check_named('LibrarySearchRequest', {**request, 'scopes': [request['scopes'][0],
                {**request['scopes'][1], 'providerId': request['scopes'][0]['providerId']}]})
        for mutation in (
                lambda scopes: scopes.reverse(),
                lambda scopes: scopes.pop(),
                lambda scopes: scopes[0]['items'][0].update(providerId='X' * 22)):
            invalid = deepcopy(response)
            mutation(invalid['body']['scopes'])
            with self.assertRaises(SemanticValidationError):
                check_response(case, invalid)

    def test_route_resource_and_cursor_relationships(self):
        for name, mutation in (
                ('emby episode detail', lambda body: body['item'].update(id='X' * 22)),
                ('browse podcast episodes', lambda body: body.update(nextCursor='same_cursor')),
                ('browse podcast episodes', lambda body: body['items'].append(body['items'][0].copy())),
                ('browse podcast episodes', lambda body: body['items'][0].update(providerId='X' * 22)),
                ('continue listening', lambda body: body['items'][0]['item'].update(providerId='X' * 22)),
                ('audiobook chapters', lambda body: body['parts'][0].update(endMs=0))):
            with self.subTest(name=name):
                case = deepcopy(CASES[name])
                mutation(case['response']['body'])
                with self.assertRaises(SemanticValidationError):
                    check_response(case, case['response'])

    def test_artwork_envelope_rejects_oversized_wrong_type_or_mutated_bytes(self):
        payload = base64.b64decode(CASES['engine artwork']['response']['bodyBase64'])
        check_artwork(payload, len(payload))
        for invalid, length in ((payload, len(payload) + 1), (payload + b'\0', len(payload) + 1),
                                (payload[:16] + b'\xff' * 4 + payload[20:], len(payload)),
                                (payload[:45] + b'\0' + payload[46:], len(payload)),
                                (b'\0' * 65537, 65537)):
            with self.subTest(length=length), self.assertRaises(ValidationError):
                check_artwork(invalid, length)
