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
