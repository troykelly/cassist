# SPDX-License-Identifier: Apache-2.0
import unittest

from jsonschema import ValidationError
from contract_validation import SPEC, check_named, check_response, SemanticValidationError


REQUEST = {'providerId': 'E' * 22, 'scopeId': 'L' * 22, 'after': None}
ROW = {'id': 'F' * 22, 'kind': 'audiobook', 'title': 'Synthetic Book'}
PAGE = {'providerId': REQUEST['providerId'], 'scopeId': REQUEST['scopeId'],
        'consistency': 'live', 'items': [ROW], 'nextCursor': None, 'outcome': 'observed_tail'}


class LiveBrowseWire(unittest.TestCase):
    def test_separate_read_and_closed_request(self):
        route = SPEC['paths']['/v1/library/live-browse']['post']
        self.assertNotIn('parameters', route)
        self.assertNotIn('security', route)  # Inherits bearer.
        check_named('LiveBrowseRequest', REQUEST)
        for key, value in [('offset', 32), ('limit', 64), ('sort', 'title'), ('q', 'book')]:
            with self.subTest(key=key), self.assertRaises(ValidationError):
                check_named('LiveBrowseRequest', {**REQUEST, key: value})

    def test_closed_non_snapshot_page(self):
        check_named('LiveBrowsePage', PAGE)
        check_named('LiveBrowsePage', {**PAGE, 'items': []})
        check_named('LiveBrowsePage', {**PAGE, 'outcome': 'traversal_limit'})
        check_named('LiveBrowsePage', {**PAGE, 'outcome': 'more', 'nextCursor': 'A' * 43,
                                      'items': [{**ROW, 'id': f'{i:022}'} for i in range(32)]})
        for changes in ({'consistency': 'snapshot'}, {'total': 1000}, {'coverage': 'complete'},
                        {'outcome': 'more'}, {'nextCursor': 'A' * 43},
                        {'outcome': 'more', 'nextCursor': 'A' * 43, 'items': []},
                        {'items': [{**ROW, 'providerUrl': 'https://example.invalid'}]}):
            with self.subTest(changes=changes), self.assertRaises(ValidationError):
                check_named('LiveBrowsePage', {**PAGE, **changes})

    def test_reply_identity_and_unique_ids(self):
        case = {'path': '/v1/library/live-browse', 'method': 'post', 'request': {'body': REQUEST}}
        reply = {'status': 200, 'headers': {'Cache-Control': 'no-store'}, 'mediaType': 'application/json'}
        check_response(case, {**reply, 'body': PAGE})
        for changes in ({'scopeId': 'Y' * 22}, {'providerId': 'Z' * 22},
                        {'items': [ROW, {**ROW, 'title': 'Other'}]},
                        {'items': [{**ROW, 'id': REQUEST['scopeId']}]}):
            with self.subTest(changes=changes), self.assertRaises(SemanticValidationError):
                check_response(case, {**reply, 'body': {**PAGE, **changes}})
