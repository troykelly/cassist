# SPDX-License-Identifier: Apache-2.0
from copy import deepcopy
import unittest

from jsonschema import ValidationError

from contract_validation import SPEC, SemanticValidationError, check_named, check_response
from test_contract import EXCHANGES

CASES = {case['name']: case for case in EXCHANGES}


class FacetsContract(unittest.TestCase):
    def test_surface_is_read_only_and_authenticated(self):
        for route in ('/v1/library/items/{itemId}/browse-options', '/v1/library/browse', '/v1/library/facet-values'):
            methods = SPEC['paths'][route]
            self.assertEqual(set(methods), {'get' if route.endswith('options') else 'post'})
            operation = next(iter(methods.values()))
            self.assertNotIn('security', operation)
            self.assertEqual(operation['responses']['409']['$ref'], '#/components/responses/LibraryRead409')
            self.assertNotIn('Idempotency', str(operation.get('parameters')))

    def test_no_unsupported_combinations_or_raw_predicates(self):
        request = CASES['filtered movies']['request']['body']
        check_named('FacetBrowseRequest', request)
        for extra in ({'filters': [request['filter']]}, {'filter': {'kind': 'genre', 'valueId': 'Drama'}},
                      {'jump': {'valueId': 'J' * 22}}, {'filter': {'kind': 'title_initial', 'valueId': 'J' * 22}},
                      {'sort': {'key': 'provider_default', 'direction': 'desc'}}):
            with self.subTest(extra=extra), self.assertRaises(ValidationError):
                check_named('FacetBrowseRequest', {**request, **extra})
        jump = {**request, 'filter': None, 'jump': {'valueId': 'J' * 22}}
        with self.assertRaises(ValidationError):
            check_named('FacetBrowseRequest', jump)
        check_named('FacetBrowseRequest', {**jump, 'sort': {'key': 'title', 'direction': 'asc'}})

    def test_pages_bind_scope_family_coverage_and_cursor(self):
        for name, modify in (
            ('filtered movies', lambda body: body.update(scopeId='X' * 22)),
            ('filtered movies', lambda body: body['items'][0].update(kind='song')),
            ('filtered movies', lambda body: body.update(total=0)),
            ('filtered movies', lambda body: body.update(coverage='partial', basis=None, total=None, nextCursor=None)),
            ('filtered movies', lambda body: body['items'].append(body['items'][0].copy())),
            ('partial facet values', lambda body: body['values'][0].update(count=1)),
            ('partial facet values', lambda body: body.update(nextCursor='false_continuation')),
            ('partial facet values', lambda body: body.update(facet='year')),
            ('partial facet values', lambda body: body.update(total=1)),
        ):
            case = deepcopy(CASES[name])
            modify(case['response']['body'])
            with self.subTest(name=name), self.assertRaises(SemanticValidationError):
                check_response(case, case['response'])

    def test_independent_feature_states_cannot_duplicate_choices(self):
        case = deepcopy(CASES['movie browse options'])
        body = case['response']['body']
        body['sorts'].append({**body['sorts'][0], 'directions': ['asc']})
        with self.assertRaises(SemanticValidationError):
            check_response(case, case['response'])
