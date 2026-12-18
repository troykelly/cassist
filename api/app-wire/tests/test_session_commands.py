# SPDX-License-Identifier: Apache-2.0
"""Offline binding and commit interleaving vectors; not a dispatcher."""
from dataclasses import dataclass, field
import json
import re
import unittest

from jsonschema import Draft202012Validator, ValidationError
from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012
from test_wire import OPS, ROOT, parse

DOC = json.loads((ROOT / 'session-commands.schema.json').read_text())
REGISTRY = Registry().with_resources((
    f'https://schemas.cassist.invalid/api/v{v}/openapi.json',
    Resource(json.loads((ROOT.parent / f'v{v}/openapi.json').read_text()), DRAFT202012),
) for v in (1, 2))
KEY = '11111111-1111-4111-8111-111111111111'
OTHER = '22222222-2222-4222-8222-222222222222'


def check(kind, body):
    Draft202012Validator({**DOC, '$ref': f'#/$defs/{kind}'}, registry=REGISTRY).validate(body)


def enabled(*, direct, offer, echo, feature):
    return direct and offer == ['1'] and echo == ['1'] and feature == 'available'


@dataclass
class Engine:
    revision: int = 1
    effects: int = 0
    slot: tuple | None = None
    used: set = field(default_factory=set)
    live: bool = True
    authorized: bool = True
    deadline: int = 5

    def stage(self, key, revision, *, direct=True, now=0):
        if not direct or not self.live or not self.authorized or now >= self.deadline:
            return 'fenced'
        if key in self.used:
            return 'idempotency_conflict'
        if self.slot:
            return 'write_in_flight'
        if revision != self.revision:
            return 'stale_revision'
        self.used.add(key)
        self.slot = (key, revision)
        return 'staged'

    def commit(self, now):
        if not self.slot:
            return None
        _, expected = self.slot
        self.slot = None
        if not self.live or not self.authorized or now >= self.deadline:
            return 'fenced'
        if expected != self.revision:
            return 'stale_revision'
        self.effects += 1
        self.revision += 1
        return ('accepted', self.revision)

    def release(self, receipt, now):
        return receipt if self.live and self.authorized and now < self.deadline else None


@dataclass
class Client:
    state: str = 'ready'
    lease: int = 1
    correlation: int | None = None
    refreshed: bool = False
    sends: int = 0

    def send(self, ident):
        if self.state != 'ready':
            return False
        self.sends += 1
        self.state, self.correlation = 'pending', ident
        return True

    def receive(self, lease, ident, outcome):
        if self.state == 'pending' and (lease, ident) == (self.lease, self.correlation):
            self.state = outcome

    def lost(self):
        if self.state == 'pending':
            self.state = 'unknown'
        self.lease += 1
        self.refreshed = False

    def snapshot(self, lease):
        self.refreshed = self.lease == lease

    def acknowledge(self):
        if self.state == 'unknown' and self.refreshed:
            self.state = 'ready'


class Commands(unittest.TestCase):
    def test_opt_in_and_bound_commands(self):
        Draft202012Validator.check_schema(DOC)
        base = dict(direct=True, offer=['1'], echo=['1'], feature='available')
        self.assertTrue(enabled(**base))
        for extra in ({'direct': False}, {'offer': []}, {'echo': ['1', '1']}, {'feature': 'future'}):
            self.assertFalse(enabled(**(base | extra)))
        body = dict(sessionId='s', ifMatch='"v1_tag"', idempotencyKey=KEY, command={'kind': 'play', 'entryId': 'e'})
        check('command', body)
        frame = dict(type='request', id=1, op='session.command', timeoutMs=5, body=body)
        self.assertEqual(parse(json.dumps(frame).encode()), frame)
        for extra in ({'ifMatch': '*'}, {'idempotencyKey': 'not_uuid'}, {'engineInstance': 'trust_me'},
                      {'command': {'kind': 'play', 'entryId': 'e', 'positionMs': 10}},
                      {'command': {'kind': 'seek', 'positionMs': -1}}, {'command': {'kind': 'create'}}):
            with self.subTest(extra=extra), self.assertRaises(ValidationError):
                check('command', body | extra)
        receipt = dict(sessionId='s', revision='"next"', cursor='event')
        for result in (dict(outcome='accepted', receipt=receipt), dict(outcome='rejected', code='stale_revision')):
            check('commandResult', result)
            reply = dict(type='result', id=1, body=result)
            self.assertEqual(parse(json.dumps(reply).encode(), server=True), reply)
        with self.assertRaises(ValidationError):
            check('commandResult', dict(outcome='accepted', receipt=receipt | {'presented': True}))

    def test_position_binding_is_not_a_v1_play_or_write_offset(self):
        check('positionOptionsResult', dict(sessionId='s', entryId='e', sessionRevision='"v2_tag"',
                                           engineInstance='engine', options=[]))
        command = dict(kind='playAtPosition', entryId='e', positionProof='A'*43)
        body = dict(sessionId='s', ifMatch='"v2_tag"', idempotencyKey=KEY, command=command)
        requests = (
            ('session.positionsession', 'positionSession', {'sessionId': 's'}),
            ('session.positionoptions', 'positionOptions', {'sessionId': 's', 'entryId': 'e', 'chapterId': 'chapter'}),
            ('session.playatposition', 'playAtPosition', body),
        )
        documented = re.findall(r'^\| `([^`]+)` \|', (ROOT / 'session-commands.md').read_text(), re.M)
        self.assertEqual(documented, ['session.command', *(op for op, _, _ in requests)])
        self.assertEqual(len(documented), len(set(documented)))
        self.assertTrue(set(documented).isdisjoint(OPS))  # negotiated direct-only extension
        for ident, (op, kind, payload) in enumerate(requests, start=1):
            with self.subTest(op=op):
                frame = dict(type='request', id=ident, op=op, timeoutMs=5000, body=payload)
                decoded = parse(json.dumps(frame).encode())
                self.assertEqual(decoded, frame)
                check(kind, decoded['body'])
                with self.assertRaises(ValidationError):
                    parse(json.dumps(frame | {'op': f'session.{kind}'}).encode())
        with self.assertRaises(ValidationError):
            check('command', body)
        with self.assertRaises(ValidationError):
            check('playAtPosition', body | {'command': command | {'positionMs': 42}})
        check('playAtPositionResult', dict(outcome='accepted', receipt=dict(sessionId='s', entryId='e',
              contentGeneration='new_gen', state='accepted', revision='"v2_next"', cursor='event')))

    def test_only_one_commit_and_recheck_cas(self):
        e = Engine()
        self.assertEqual(e.stage(KEY, 1, direct=False), 'fenced')
        self.assertEqual(e.stage(KEY, 1), 'staged')
        self.assertEqual(e.stage(KEY, 1), 'idempotency_conflict')
        self.assertEqual(e.stage(OTHER, 1), 'write_in_flight')
        self.assertEqual(e.commit(1), ('accepted', 2))
        self.assertEqual(e.stage(KEY, 2), 'idempotency_conflict')
        self.assertEqual(e.stage(OTHER, 1), 'stale_revision')
        self.assertEqual(e.stage(OTHER, 2), 'staged')
        e.revision += 1  # Concurrent control-plane mutation between stage and commit.
        self.assertEqual(e.commit(2), 'stale_revision')
        self.assertEqual(e.effects, 1)

    def test_fences_before_and_after_commit_do_not_replay(self):
        for fence, now in (('live', 1), ('authorized', 1), (None, 5)):
            for before in (False, True):
                with self.subTest(fence=fence, before=before):
                    e, c = Engine(), Client()
                    self.assertTrue(c.send(1))
                    self.assertFalse(c.send(2))
                    self.assertEqual(e.stage(KEY, 1), 'staged')
                    if before and fence:
                        setattr(e, fence, False)
                    r = e.commit(now if before else 0)
                    if fence:
                        setattr(e, fence, False)
                    self.assertEqual(e.effects, int(not before))
                    self.assertIsNone(e.release(r, now))
                    c.lost()
                    c.receive(1, 1, 'accepted')
                    c.snapshot(1)
                    c.acknowledge()
                    self.assertFalse(c.send(2))
                    c.snapshot(2)
                    self.assertEqual(c.state, 'unknown')
                    c.acknowledge()
                    self.assertEqual(c.state, 'ready')
                    self.assertEqual(c.sends, 1)
