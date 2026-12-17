# SPDX-License-Identifier: Apache-2.0
"""Executable checks on the protocol examples, not an engine or API server."""
from copy import deepcopy
import unittest

from jsonschema import ValidationError
from test_contract import EXCHANGES, check_named
from semantic_rules import graph_result, valid_observation, valid_page, valid_pairing_origin, valid_snapshot

CASES = {case['name']: case for case in EXCHANGES}


def body(name):
    return deepcopy(CASES[name]['response']['body'])


class Semantics(unittest.TestCase):
    def test_trusted_pairing_envelope(self):
        envelope = {'version': 1, 'origin': 'https://engine.invalid:8443',
                    'spkiSha256': 'Z' * 42 + 'U', 'grant': CASES['pair']['request']['body']['grant']}
        valid = ['https://engine.invalid:8443', 'https://node', 'https://0.example', 'https://192.0.2.9:1',
                 'https://[2001:db8::1]:65535', 'https://[::1]', 'https://engine.invalid']
        for origin in valid:
            with self.subTest(origin=origin):
                check_named('PairingGrantEnvelope', {**envelope, 'origin': origin})
                self.assertTrue(valid_pairing_origin(origin))
        for authority in ['engine.invalid:0', 'engine.invalid:65536', 'engine.invalid:443',
                          'engine.invalid:0444', 'engine.invalid.', '.', '-bad', 'a..b', 'bad-.host',
                          '192.00.2.9', '256.0.0.1', 'u@engine.invalid', 'engine.invalid/',
                          'engine.invalid?key=1', 'engine.invalid#x']:
            origin = f'https://{authority}'
            with self.subTest(origin=origin):
                with self.assertRaises(ValidationError):
                    check_named('PairingGrantEnvelope', {**envelope, 'origin': origin})
                self.assertFalse(valid_pairing_origin(origin))
        for origin in ['https://[2001:0db8::1]', 'https://[2001:db8:0:0:0:0:0:1]',
                       'https://[:::1]', 'https://0x7f000001', 'https://engine.123',
                       'https://xn--a.invalid', 'http://engine.invalid', 'https://[fe80::1%eth0]',
                       'https://[fe80::1%25eth0]', 'https://[::ffff:c000:209]', 'https://[::ffff:192.0.2.9]']:
            with self.subTest(origin=origin):
                self.assertFalse(valid_pairing_origin(origin))
                with self.assertRaises(ValidationError):
                    check_named('PairingGrantEnvelope', {**envelope, 'origin': origin})
        with self.assertRaises(ValidationError):
            check_named('PairingGrantEnvelope', {**envelope, 'spkiSha256': 'Z' * 42 + 'F'})

    def test_pairing_receipt_is_bound_and_revocation_wins(self):
        pair, replay, mismatch, revoked = (CASES[n] for n in
            ('pair', 'pair receipt replay', 'used grant', 'revoked pairing receipt'))
        self.assertEqual(pair['request'], replay['request'])
        self.assertEqual(pair['response'], replay['response'])
        self.assertEqual(pair['request']['body']['grant'], mismatch['request']['body']['grant'])
        self.assertNotEqual(pair['request']['body']['retryNonce'], mismatch['request']['body']['retryNonce'])
        self.assertEqual(revoked['request'], pair['request'])
        self.assertEqual(revoked['response']['status'], 403)
        self.assertNotIn('accessToken', revoked['response']['body'])

    def test_replay_examples_prefer_current_authority_and_instance(self):
        for original, failure, status in [
            ('create', 'create replay revoked', 401),
            ('enqueue', 'enqueue replay source access removed', 404),
            ('retire', 'delete replay permission reduced', 403),
            ('graph accepted', 'graph replay lost visibility', 404),
            ('create', 'create old engine instance', 409),
            ('graph accepted', 'graph old engine instance', 409),
        ]:
            with self.subTest(failure=failure):
                initial, replay = CASES[original], CASES[failure]
                self.assertEqual(initial['request'], replay['request'])
                self.assertEqual(replay['response']['status'], status)
                self.assertNotIn('Location', replay['response']['headers'])
                self.assertNotIn('acceptedRevision', replay['response']['body'])
        graph = CASES['graph accepted']
        self.assertEqual(graph['response'], CASES['graph receipt replay']['response'])
        for name, status in [('still in flight', 503), ('replay quota', 429)]:
            self.assertEqual(CASES[name]['request'], graph['request'])
            self.assertEqual(CASES[name]['response']['status'], status)
            self.assertGreater(CASES[name]['response']['headers']['Retry-After'], 0)

    def test_graph_stale_and_cycle_are_non_mutating(self):
        base = body('graph baseline')
        before = deepcopy(base)
        accepted = CASES['graph accepted']
        revision = CASES['graph baseline']['response']['headers']['ETag']
        self.assertIsNone(graph_result(base, revision, accepted['request']['body'], revision))
        latest = {**base, **accepted['request']['body']}
        revision = accepted['response']['body']['acceptedRevision']
        for name in ['graph stale', 'graph cycle', 'graph self cycle', 'graph incomplete']:
            with self.subTest(name=name):
                example = CASES[name]
                request = example['request']
                self.assertEqual(graph_result(latest, revision, request['body'], request['headers']['If-Match']),
                                 example['response']['body']['type'])
                self.assertEqual(latest['inputs'], accepted['request']['body']['inputs'])
        self.assertEqual(base, before)

    def test_queue_and_selection_invariants(self):
        snapshot = body('snapshot')
        self.assertTrue(valid_snapshot(snapshot))
        self.assertTrue(valid_snapshot({**snapshot, 'commandedState': 'stopped',
                                        'activeEntryId': None, 'contentGeneration': None}))
        for bad in [{'commandedState': 'stopped'}, {'contentGeneration': None}]:
            with self.assertRaises(ValidationError):
                check_named('Session', {**snapshot, **bad})
        status = body('observed presentation')
        with self.assertRaises(ValidationError):
            check_named('Status', {**status, 'commandedState': 'stopped',
                                   'activeEntryId': None, 'contentGeneration': None})
        for malformed in [{'activeEntryId': 'missing'}, {'queue': snapshot['queue'] * 2}]:
            with self.subTest(mutation=malformed):
                candidate = {**snapshot, **malformed}
                with self.assertRaises(ValidationError):
                    check_named('Session', candidate)
                self.assertFalse(valid_snapshot(candidate))

    def test_evidence_requires_contiguity_freshness_and_generation(self):
        snapshot = body('snapshot')
        revision = CASES['snapshot']['response']['headers']['ETag']
        observed = body('observed presentation')
        stale = body('stale presentation')
        self.assertTrue(valid_observation(snapshot, revision, observed, tracking_interrupted=False))
        self.assertTrue(valid_observation(snapshot, revision, stale, tracking_interrupted=True))
        self.assertFalse(valid_observation(snapshot, revision, observed, tracking_interrupted=True))
        self.assertFalse(valid_observation(snapshot, '"other_rev"', observed, tracking_interrupted=False))
        self.assertFalse(valid_observation({**snapshot, 'contentGeneration': 'other_gen'}, revision,
                                           observed, tracking_interrupted=False))
        evidence = observed['presentation']
        evidence['sourceCheckpoint'] = None
        check_named('Status', observed)
        self.assertTrue(valid_observation(snapshot, revision, observed, tracking_interrupted=False))
        evidence['programme']['fromFrameInclusive'] = evidence['programme']['throughFrameExclusive']
        with self.assertRaises(ValidationError):
            check_named('Status', observed)
        self.assertFalse(valid_observation(snapshot, revision, observed, tracking_interrupted=False))

    def test_change_page_boundaries(self):
        changes = body('changes')
        empty = body('caught up')
        self.assertTrue(valid_page('cursor_1', changes))
        self.assertTrue(valid_page('cursor_2', empty))
        self.assertTrue(valid_page('start', {'events': [{'cursor': f'c{i}', 'revision': f'"r{i}"'}
                                                        for i in range(32)],
                                              'nextCursor': 'c31', 'hasMore': True}))
        with self.assertRaises(ValidationError):
            check_named('Changes', {**empty, 'hasMore': True}, after='cursor_2')
        for after, page in [('cursor_2', changes),
                            ('cursor_1', {**changes, 'nextCursor': 'wrong'}),
                            ('cursor_1', {**changes, 'events': changes['events'] * 2})]:
            with self.subTest(after=after, page=page):
                with self.assertRaises(ValidationError):
                    check_named('Changes', page, after=after)
                self.assertFalse(valid_page(after, page))


if __name__ == '__main__':
    unittest.main()
