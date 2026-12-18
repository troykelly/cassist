# SPDX-License-Identifier: Apache-2.0
"""Offline extension vectors sharing the base wire and canonical v1 validators."""
from copy import deepcopy
import json
import unittest

from jsonschema import Draft202012Validator, ValidationError
from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012
from contract_validation import SPEC, check_named, check_response
from test_wire import FIXTURES, HELLO, OPS, ROOT, parse, request_data

HEADER = 'Cassist-Library-Audio-Detail'
DOC = json.loads((ROOT / 'library-audio-detail.schema.json').read_text())
REGISTRY = Registry().with_resource('https://schemas.cassist.invalid/api/v1/openapi.json',
                                    Resource(SPEC, DRAFT202012))


def exchange(op):
    row = OPS[op]
    return deepcopy(next(x for x in FIXTURES if x['path'] == row['path'] and x['method'] == row['method']
                         and x['response']['status'] == 200))


def wire(frame, *, server=False):
    return parse(json.dumps(frame).encode(), server=server)


def enabled(hello, offer, echo, capabilities, *, direct_verified, current_lease):
    values = lambda headers: [v for k, v in headers if k.lower() == HEADER.lower()]
    return (direct_verified and current_lease and hello['binding'] == 'direct_tls'
            and capabilities['engineInstance'] == hello['engineInstance']
            and values(offer) == ['1'] and values(echo) == ['1']
            and capabilities['features'].get('libraryAudioDetail') == 'available')


def children(case, body, *, negotiated):
    body = wire(dict(type='result', id=1, body=body), server=True)['body']
    base = body
    if negotiated:
        Draft202012Validator(DOC, registry=REGISTRY).validate(body)
        base = {k: v for k, v in body.items() if k != 'detailItemIds'}
    check_response(case, {**case['response'], 'body': base})
    if negotiated and not set(body['detailItemIds']) <= {r['id'] for r in base['items'] if r['kind'] == 'song'}:
        raise ValidationError('hint is not an eligible row of this page')
    return body['detailItemIds'] if negotiated else []


def detail(case, body, *, negotiated, hint):
    request = wire(dict(type='request', id=2, op='library.detail', timeoutMs=900,
                        body=case['body']))
    normalized = request_data(request['op'], request['body'])
    if not negotiated:
        return 'capability_unsupported'
    if hint is None or hint['id'] != normalized['path']['itemId']:
        return 'not_found'
    body = wire(dict(type='result', id=2, body=body), server=True)['body']
    check_response({**case, 'request': normalized}, {**case['response'], 'body': body})
    check_named('EmbyLibraryDetail', body)
    if (body['item']['providerId'] != hint['providerId'] or body['item']['kind'] != 'song'
            or body['resume']['state'] != 'unavailable'
            or any(v != 'unsupported' for v in (body['chapters'], body['versions'],
                                                 body['item']['selection'], body['item']['children']))):
        raise ValidationError('detail exceeds negotiated scope')
    return body


class DirectAudioDetail(unittest.TestCase):
    def setUp(self):
        self.page_case = exchange('library.children')
        self.page = self.page_case['response']['body']
        self.row = self.page['items'][0]
        self.row['kind'] = 'song'
        self.extended = {**self.page, 'detailItemIds': [self.row['id']]}
        self.detail_case = exchange('library.detail')
        self.detail_case['body'] = {'itemId': self.row['id']}
        self.result = self.detail_case['response']['body']
        self.result.update(kind='emby', description=None, resume={'state': 'unavailable'},
                           chapters='unsupported', versions='unsupported', productionYear=None,
                           seriesTitle=None, seasonNumber=None, episodeNumber=None, artists=[])
        self.result['item'] = {**self.row, 'children': 'unsupported', 'selection': 'unsupported'}

    def test_exact_direct_upgrade_and_current_capability(self):
        hello = wire(HELLO, server=True)
        capabilities = exchange('engine.capabilities')['response']['body']
        capabilities['engineInstance'] = hello['engineInstance']
        capabilities['features']['libraryAudioDetail'] = 'available'
        check_named('Capabilities', capabilities)
        offer = [(HEADER, '1')]
        echo = [(HEADER.lower(), '1')]
        self.assertTrue(enabled(hello, offer, echo, capabilities, direct_verified=True, current_lease=True))
        for bad in ([], [(HEADER, '2')], [(HEADER, '1, 1')], [(HEADER, ' 1')], offer + echo):
            for o, e in ((bad, echo), (offer, bad)):
                self.assertFalse(enabled(hello, o, e, capabilities, direct_verified=True, current_lease=True))
        for direct, current in ((False, True), (True, False)):
            self.assertFalse(enabled(hello, offer, echo, capabilities, direct_verified=direct, current_lease=current))
        self.assertFalse(enabled({**hello, 'binding': 'remote_attested'}, offer, echo, capabilities,
                                 direct_verified=True, current_lease=True))
        self.assertFalse(enabled(hello, offer, echo, {**capabilities, 'engineInstance': 'other'},
                                 direct_verified=True, current_lease=True))
        for features in ({}, {'libraryAudioDetail': 'unavailable'}, {'libraryAudioDetail': 'unknown'}):
            self.assertFalse(enabled(hello, offer, echo, {**capabilities, 'features': features},
                                     direct_verified=True, current_lease=True))

    def test_base_shape_is_closed_and_negotiated_page_requires_hints(self):
        Draft202012Validator.check_schema(DOC)
        self.assertEqual(children(self.page_case, self.page, negotiated=False), [])
        self.assertEqual(children(self.page_case, self.extended, negotiated=True), [self.row['id']])
        self.assertEqual(children(self.page_case, {**self.extended, 'detailItemIds': []}, negotiated=True), [])
        for page, flag in ((self.extended, False), (self.page, True)):
            with self.assertRaises(ValidationError):
                children(self.page_case, page, negotiated=flag)
        with self.assertRaises(ValidationError):
            check_named('LibraryChildrenPage', self.extended)

    def test_rejects_bad_hint_and_base_page_relations(self):
        for hints in (None, 'wrong', ['bad'], [self.row['id']] * 2, ['Z' * 22],
                      [f'{i:022d}' for i in range(33)]):
            with self.subTest(hints=hints), self.assertRaises(ValidationError):
                children(self.page_case, {**self.extended, 'detailItemIds': hints}, negotiated=True)
        for updates in ({'kind': 'album'}, {'providerId': 'Z' * 22}, {'detail': True}):
            bad = {**self.extended, 'items': [{**self.row, **updates}, *self.page['items'][1:]]}
            with self.assertRaises(ValidationError):
                children(self.page_case, bad, negotiated=True)
        with self.assertRaises(ValidationError):
            children(self.page_case, {**self.extended, 'itemId': 'Z' * 22}, negotiated=True)

    def test_closed_detail_roundtrip_and_no_implicit_fallback(self):
        self.assertEqual(detail(self.detail_case, self.result, negotiated=True, hint=self.row), self.result)
        self.assertEqual(detail(self.detail_case, {}, negotiated=False, hint=self.row), 'capability_unsupported')
        self.assertEqual(detail(self.detail_case, {}, negotiated=True, hint=None), 'not_found')
        for body in ({}, {'itemId': self.row['id'], 'providerId': self.row['providerId']}, {'itemId': None}):
            with self.assertRaises(ValidationError):
                detail({**self.detail_case, 'body': body}, self.result, negotiated=True, hint=self.row)
        for changes in ({'chapters': 'available'}, {'versions': 'available'}, {'resume': {'state': 'none'}},
                        {'providerUrl': 'https://fixture.invalid'}, {'kind': 'audiobookshelf'},
                        *({'item': {**self.result['item'], k: v}} for k, v in (
                            ('kind', 'video'), ('providerId', 'Z' * 22), ('id', 'Z' * 22),
                            ('selection', 'available'), ('children', 'available')))):
            with self.subTest(changes=changes), self.assertRaises(ValidationError):
                detail(self.detail_case, {**self.result, **changes}, negotiated=True, hint=self.row)
