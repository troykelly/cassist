# SPDX-License-Identifier: Apache-2.0
"""Offline subscription/route conformance vectors; no sockets or timers."""
from dataclasses import dataclass
import json
import unittest

from jsonschema import Draft202012Validator, ValidationError
from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012
from contract_validation import SPEC
from semantic_rules import valid_observation, valid_snapshot
from test_wire import ROOT, parse

DOC = json.loads((ROOT / 'session-watch.schema.json').read_text())
REGISTRY = Registry().with_resource(
    'https://schemas.cassist.invalid/api/v1/openapi.json', Resource(SPEC, DRAFT202012))
WATCH = 'A' * 22


def check(name, value):
    Draft202012Validator({**DOC, '$ref': f'#/$defs/{name}'}, registry=REGISTRY).validate(value)


def snapshot_fits(scope, snapshot):
    if scope['scope'] != snapshot['scope']:
        return False
    if snapshot['scope'] == 'list':
        return True
    session, status = snapshot['session'], snapshot['status']
    return (scope['sessionId'] == session['id'] and valid_snapshot(session) and
            valid_observation(session, snapshot['revision'], status, tracking_interrupted=False))


def enabled(*, offer, reply, feature):
    return offer == ['1'] and reply == ['1'] and feature == 'available'


@dataclass
class Watch:
    route: int = 1
    scope: str = 'detail'
    authority: int = 1
    seq: int = 0
    deadline: int | None = 10
    visible: bool = True
    dirty: bool = False
    sent: str = 'initial'
    closed: bool = False

    def change(self):
        if not self.closed:
            self.dirty = True

    def close(self, code):
        self.closed, self.dirty, self.deadline = True, False, None
        return ('end', code)

    def ack(self, seq, now):
        if self.closed:
            return None
        if self.deadline is not None and now >= self.deadline:
            return self.close('resync_required')
        if seq > self.seq:
            return self.close('resync_required')
        if seq == self.seq:
            self.deadline = None
        return None

    def emit(self, *, current, now, route=1, authority=1, authorized=True, budget=True):
        if self.closed:
            return None
        if route != self.route or not authorized or authority != self.authority or not self.visible:
            return self.close('not_found' if not self.visible else 'fenced')
        if self.deadline is not None:
            return self.close('resync_required') if now >= self.deadline else None
        if not self.dirty:
            return None
        self.dirty = False
        if current == self.sent:
            return None
        if not budget or self.seq >= 4294967295:
            return self.close('resync_required')
        self.seq += 1
        self.deadline = now + 10
        self.sent = current
        return ('event', self.seq, current)


class Route:
    def __init__(self):
        self.remote = True
        self.lease = 1
        self.cloud_actions = 0
        self.watch = Watch()

    def reprobe(self, verdict):
        if self.remote and verdict == 'verified_local':
            self.watch.close('route_change')
            self.lease += 1
            self.remote = False

    def wake(self, *, continuity, current_authority, pending_lost):
        if not continuity or not current_authority or pending_lost:
            self.watch.close('fenced')
            self.lease += 1
        return not self.watch.closed


class SessionWatch(unittest.TestCase):
    def test_extension_negotiation_and_messages(self):
        Draft202012Validator.check_schema(DOC)
        self.assertTrue(enabled(offer=['1'], reply=['1'], feature='available'))
        for reply, feature in (([], 'available'), (['1', '1'], 'available'), (['1'], 'unavailable'), (['1'], 'future')):
            self.assertFalse(enabled(offer=['1'], reply=reply, feature=feature))
        initial = {'scope': 'list', 'sessions': {'sessionIds': ['one', 'two']}}
        valid = {
            'body': {'scope': 'list'},
            'initial': {'watchId': WATCH, 'sequence': 0, 'snapshot': initial},
            'watchEvent': {'type': 'watchEvent', 'watchId': WATCH, 'sequence': 1, 'snapshot': initial},
            'watchAck': {'type': 'watchAck', 'watchId': WATCH, 'sequence': 0},
            'watchClose': {'type': 'watchClose', 'watchId': WATCH},
            'watchEnd': {'type': 'watchEnd', 'watchId': WATCH, 'code': 'not_found'},
        }
        for name, data in valid.items():
            check(name, data)
            with self.assertRaises(ValidationError):
                check(name, {**data, 'routeEpoch': 1})
        for name in ('watchEvent', 'watchEnd', 'watchAck', 'watchClose'):
            server = name in ('watchEvent', 'watchEnd')
            raw = json.dumps(valid[name]).encode()
            self.assertEqual(parse(raw, server=server, extension=check), valid[name])
            with self.assertRaises(ValidationError):
                parse(raw, server=server)
            with self.assertRaises(ValidationError):
                parse(raw, server=not server, extension=check)
        with self.assertRaises(ValueError):
            parse(json.dumps(valid['watchAck']).encode().replace(b'"sequence": 0', b'"sequence": 0e0'),
                  extension=check)
        for name, changes in [('body', {'scope': 'detail'}), ('initial', {'sequence': 1}),
                              ('watchEvent', {'sequence': 0}), ('watchAck', {'sequence': 4294967296}),
                              ('watchEnd', {'code': 'private error'}), ('watchClose', {'watchId': 'A'*21+'B'})]:
            with self.subTest(name=name), self.assertRaises(ValidationError):
                check(name, {**valid[name], **changes})

    def test_detail_uses_coherent_v1_semantics(self):
        base = {'commandedState': 'stopped', 'activeEntryId': None, 'contentGeneration': None}
        scope = {'scope': 'detail', 'sessionId': 'session'}
        tag = '"revision"'
        snapshot = {'scope': 'detail', 'revision': tag,
                    'session': {**base, 'id': 'session', 'targetSetId': 'target', 'cursor': 'cursor', 'queue': []},
                    'status': {**base, 'sessionId': 'session', 'controlRevision': tag,
                               'presentation': {'state': 'unknown'}}}
        check('body', scope)
        check('snapshot', snapshot)
        self.assertTrue(snapshot_fits(scope, snapshot))
        self.assertFalse(snapshot_fits({**scope, 'sessionId': 'foreign'}, snapshot))
        self.assertFalse(snapshot_fits(scope, {**snapshot, 'revision': '"changed"'}))
        self.assertFalse(snapshot_fits(scope, {**snapshot, 'status': {**snapshot['status'], 'contentGeneration': 'wrong'}}))

    def test_initial_credit_coalescing_and_unchanged_projection(self):
        w = Watch()
        # A change immediately after atomic registration is not lost even before ACK 0.
        for _ in range(1000):
            w.change()
        self.assertIsNone(w.emit(current='newest', now=1))
        self.assertEqual((w.seq, w.sent, w.dirty), (0, 'initial', True))
        self.assertIsNone(w.ack(0, now=1))
        self.assertEqual(w.emit(current='newest', now=1), ('event', 1, 'newest'))
        w.change()
        self.assertIsNone(w.ack(0, now=2))
        self.assertIsNone(w.emit(current='another', now=2))
        self.assertIsNone(w.ack(1, now=2))
        self.assertIsNone(w.emit(current='newest', now=2))
        self.assertFalse(w.dirty)

    def test_permission_timeout_sequence_and_buffer_fences(self):
        for changes, end in (({'authorized': False}, 'fenced'), ({'authority': 2}, 'fenced'),
                             ({'route': 2}, 'fenced'), ({'budget': False}, 'resync_required')):
            w = Watch()
            w.ack(0, now=0)
            w.change()
            self.assertEqual(w.emit(current='protected', now=1, **changes), ('end', end))
            self.assertIsNone(w.emit(current='protected', now=2))
            self.assertFalse(w.dirty)
        self.assertEqual(Watch().ack(1, now=1), ('end', 'resync_required'))
        self.assertEqual(Watch().ack(0, now=10), ('end', 'resync_required'))
        self.assertEqual(Watch(visible=False).emit(current='protected', now=1), ('end', 'not_found'))

    def test_reprobe_does_not_restart_remote_and_lost_wake_never_replays(self):
        route = Route()
        old = route.watch
        for _ in range(1000):
            route.reprobe('absent')
        self.assertEqual((route.lease, route.watch, route.cloud_actions), (1, old, 0))
        self.assertFalse(old.closed)
        route.reprobe('verified_local')
        self.assertEqual((route.lease, route.remote), (2, False))
        self.assertTrue(old.closed)
        self.assertIsNone(old.emit(current='wrong_route', now=1))
        for _ in range(1000):
            route.reprobe('verified_local')
        self.assertEqual((route.lease, route.remote, route.cloud_actions), (2, False, 0))
        for changes in ({'continuity': False}, {'current_authority': False}, {'pending_lost': True}):
            route = Route()
            opts = {'continuity': True, 'current_authority': True, 'pending_lost': False} | changes
            self.assertFalse(route.wake(**opts))
            self.assertTrue(route.watch.closed)
        self.assertTrue(Route().wake(continuity=True, current_authority=True, pending_lost=False))
