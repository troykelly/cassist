# SPDX-License-Identifier: Apache-2.0
"""Executable checks on the protocol examples, not an engine or API server."""
from copy import deepcopy
from graphlib import CycleError, TopologicalSorter
import unittest
from urllib.parse import urlsplit

from jsonschema import ValidationError
from test_contract import EXCHANGES, check_named

CASES = {case['name']: case for case in EXCHANGES}


def body(name):
    return deepcopy(CASES[name]['response']['body'])


def valid_envelope(envelope):
    check_named('PairingGrantEnvelope', envelope)
    try:
        origin = urlsplit(envelope['origin'])
        return bool(origin.hostname) and (origin.port is None or origin.port > 0)
    except ValueError:
        return False


def distinct(values):
    return len(set(values)) == len(values)


def valid_selection(snapshot):
    entry, generation = snapshot['activeEntryId'], snapshot['contentGeneration']
    return (entry is None and generation is None) if snapshot['commandedState'] == 'stopped' else (
        entry is not None and generation is not None)


def valid_snapshot(snapshot):
    entries = [item['id'] for item in snapshot['queue']]
    return (valid_selection(snapshot) and distinct(entries) and
            (snapshot['activeEntryId'] is None or snapshot['activeEntryId'] in entries))


def valid_observation(snapshot, revision, now_playing, *, tracking_interrupted):
    if not valid_selection(now_playing):
        return False
    if (snapshot['id'], revision) != (now_playing['sessionId'], now_playing['controlRevision']):
        return False
    for field in ['activeEntryId', 'contentGeneration', 'commandedState']:
        if snapshot[field] != now_playing[field]:
            return False
    evidence = now_playing['presentation']
    if evidence['state'] == 'unknown':
        return True
    interval = evidence['programme']
    return (snapshot['contentGeneration'] == evidence['contentGeneration'] and
            int(interval['fromFrameInclusive']) < int(interval['throughFrameExclusive']) and
            (evidence['state'] == 'stale' or
             (not tracking_interrupted and evidence['observationAgeMs'] <= 2000)))


def valid_page(after, page):
    cursors = [change['cursor'] for change in page['events']]
    revisions = [change['revision'] for change in page['events']]
    return (distinct(cursors) and distinct(revisions) and after not in cursors and
            page['nextCursor'] == (cursors[-1] if cursors else after) and
            (not page['hasMore'] or len(cursors) == 32))


def graph_result(accepted, revision, edit, if_match):
    """Return only the expected diagnostic; never mutate the accepted graph."""
    if if_match != revision:
        return '/problems/stale_revision'
    nodes = {node['id']: node['kind'] for node in accepted['nodes']}
    inputs = {row['to']: row['fromIds'] for row in edit['inputs']}
    if len(inputs) != len(edit['inputs']) or set(inputs) != set(nodes):
        return '/problems/invalid_graph'
    arity = {'source': (0, 0), 'transform': (1, 1), 'mix': (1, 8), 'output': (1, 1)}
    for node, upstream in inputs.items():
        low, high = arity[nodes[node]]
        if not low <= len(upstream) <= high or not distinct(upstream) or not set(upstream) <= set(nodes):
            return '/problems/invalid_graph'
    try:
        tuple(TopologicalSorter(inputs).static_order())
    except CycleError:
        return '/problems/graph_cycle'
    return None


class Semantics(unittest.TestCase):
    def test_trusted_pairing_envelope(self):
        envelope = {'version': 1, 'origin': 'https://engine.invalid:8443',
                    'spkiSha256': 'Z' * 42 + 'U', 'grant': CASES['pair']['request']['body']['grant']}
        self.assertTrue(valid_envelope(envelope))
        self.assertFalse(valid_envelope({**envelope, 'origin': 'https://engine.invalid:65536'}))
        for origin in ['http://engine.invalid', 'https://u@engine.invalid', 'https://engine.invalid/',
                       'https://engine.invalid?key=1', 'https://engine.invalid#x']:
            with self.subTest(origin=origin), self.assertRaises(ValidationError):
                valid_envelope({**envelope, 'origin': origin})
        with self.assertRaises(ValidationError):
            valid_envelope({**envelope, 'spkiSha256': 'Z' * 42 + 'F'})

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
        for malformed in [{'commandedState': 'stopped'}, {'activeEntryId': 'missing'},
                          {'contentGeneration': None}, {'queue': snapshot['queue'] * 2}]:
            with self.subTest(mutation=malformed):
                candidate = {**snapshot, **malformed}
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
        for after, page in [('cursor_2', changes), ('cursor_2', {**empty, 'hasMore': True}),
                            ('cursor_1', {**changes, 'nextCursor': 'wrong'}),
                            ('cursor_1', {**changes, 'events': changes['events'] * 2})]:
            with self.subTest(after=after, page=page):
                check_named('Changes', page)
                self.assertFalse(valid_page(after, page))


if __name__ == '__main__':
    unittest.main()
