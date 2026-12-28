# SPDX-License-Identifier: Apache-2.0
"""Offline wire/authority vectors; not transport or authentication code."""
import json
import re
from dataclasses import dataclass, replace
from pathlib import Path
import unittest

from jsonschema import Draft202012Validator, ValidationError
from contract_validation import SPEC, check, check_response, resolve

ROOT = Path(__file__).resolve().parents[1]
DOC = json.loads((ROOT / 'envelope.schema.json').read_text())
OPS = json.loads((ROOT / 'operations.json').read_text())
FIXTURES = json.loads((ROOT.parent / 'v1/tests/exchanges.json').read_text())
HELLO = dict(type='hello', version=1, engineInstance='engine', connectionId='A' * 22,
             binding='direct_tls', maxInFlight=4)


def unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError('duplicate key')
    return result


def inspect(value, depth=1):
    if depth > 32:
        raise ValueError('depth')
    if isinstance(value, dict):
        for k, item in value.items():
            k.encode('utf-8')
            inspect(item, depth + 1)
    elif isinstance(value, list):
        for item in value:
            inspect(item, depth + 1)
    elif isinstance(value, str):
        value.encode('utf-8')


class FractionToken(float):
    pass


def parse(raw, *, server=False, extension=None):
    if len(raw) > (68 if server else 8) * 1024:
        raise ValueError('size')
    source = raw.decode('utf-8')
    def bad(_):
        raise ValueError('non-JSON number')
    decoder = json.JSONDecoder(object_pairs_hook=unique, parse_float=FractionToken, parse_constant=bad)
    value = decoder.decode(source.lstrip(' \t\r\n'))
    inspect(value)
    permitted = ('hello', 'result', 'error') if server else ('request', 'cancel')
    kind = value.get('type') if isinstance(value, dict) else None
    if extension is not None and kind in (('watchEvent', 'watchEnd') if server else ('watchAck', 'watchClose')):
        extension(kind, value)
    else:
        Draft202012Validator(DOC).validate(value)
    if kind not in permitted and not (extension is not None and kind in (
            ('watchEvent', 'watchEnd') if server else ('watchAck', 'watchClose'))):
        raise ValueError('direction')
    for name in ('id', 'version', 'timeoutMs', 'maxInFlight', 'retryAfterMs', 'sequence'):
        if name in value and type(value[name]) is not int:
            raise ValueError('integer token')
    if 'body' in value:
        # Walk the exact top-level member spans, not reserialized bytes.
        pos = re.match(r'\s*\{', source).end()
        while True:
            pos += len(source[pos:]) - len(source[pos:].lstrip())
            key, pos = decoder.raw_decode(source, pos)
            pos = source.index(':', pos) + 1
            end = decoder.raw_decode(source, pos + len(source[pos:]) - len(source[pos:].lstrip()))[1]
            boundary = end + len(source[end:]) - len(source[end:].lstrip())
            if key == 'body' and len(source[pos:boundary].encode('utf-8')) > (64 if server else 4) * 1024:
                raise ValueError('body bytes')
            if source[boundary] == '}':
                break
            pos = boundary + 1
    return value


def request_data(op, body):
    row = OPS[op]
    wire = SPEC['paths'][row['path']][row['method']]
    if row['method'] == 'post':
        check(wire['requestBody']['content']['application/json']['schema'], body)
        return {'body': body}
    parameters = [resolve(p) for p in wire.get('parameters', [])]
    allowed = {p['name'] for p in parameters}
    needed = {p['name'] for p in parameters if p['required']}
    if not needed <= body.keys() <= allowed:
        raise ValidationError('invalid closed parameter body')
    result = {}
    for p in parameters:
        if p['name'] in body:
            result.setdefault(p['in'], {})[p['name']] = body[p['name']]
            check(p['schema'], body[p['name']])
    return result


def upgrade(path, fields, *, tls, verified):
    keys = [k.lower() for k, _ in fields]
    values = lambda key: [v for k, v in fields if k.lower() == key]
    return (path == '/v1/app' and tls and verified and 'origin' not in keys and 'cookie' not in keys and
            'sec-websocket-extensions' not in keys and
            values('sec-websocket-protocol') == ['cassist.app.v1'] and
            values('authorization') == ['Bearer synthetic'])


@dataclass(frozen=True)
class Binding:
    tenant: str = 'tenant'
    controller: str = 'controller'
    engine: str = 'engine'
    instance: str = 'instance'
    authority: int = 1
    route: int = 1
    challenge: str = 'server_challenge'
    audience: str = 'engine_leg'
    direction: str = 'cloud_to_engine'
    expiry: int = 300
    rights: str = 'read'


class Model:
    """Models fences and accounting only. No actual I/O or secrets."""
    def __init__(self):
        self.binding = Binding()
        self.verified = self.valid = self.backend = True
        self.closed = False
        self.high = 0
        self.pending = {}
        self.buffered = 0
        self.used_challenges = set()

    def trust_leg(self, binding, *, now, peer_verified):
        if (not peer_verified or binding != self.binding or now >= binding.expiry or
                binding.challenge in self.used_challenges):
            return False
        self.used_challenges.add(binding.challenge)
        return True

    def close(self):
        self.pending.clear()
        self.buffered = 0
        self.closed = True

    def wake(self, saved, *, pending_lost=False):
        if (not saved or pending_lost or self.pending or not self.valid or not self.backend or
                not self.verified or saved != (self.binding, self.high)):
            self.close()
        return not self.closed

    def admit(self, frame, received, *, reserved=0, controller=0, shard=0, shard_bytes=0):
        if self.closed or not self.valid or not self.backend:
            self.close()
            return 'closed'
        ident = frame['id']
        if ident <= self.high:
            self.close()
            return 'closed'
        self.high = ident
        if frame['op'] not in OPS:
            return 'unsupported_operation'
        if (len(self.pending) >= 4 or controller >= 8 or shard >= 64 or
                self.buffered + reserved > 512 * 1024 or shard_bytes + reserved > 32 * 1024 * 1024):
            return 'rate_limited'
        self.pending[ident] = (self.binding, received + frame['timeoutMs'], reserved)
        self.buffered += reserved
        return 'admitted'

    def cancel(self, ident):
        old = self.pending.pop(ident, None)
        if old:
            self.buffered -= old[2]

    def release(self, ident, *, leg, now):
        if self.closed or not self.valid or not self.backend:
            self.close()
            return 'closed'
        old = self.pending.get(ident)
        if not old or old[0] != leg:
            return 'discard'
        if leg != self.binding:
            self.close()
            return 'closed'
        self.cancel(ident)
        return 'result' if now < old[1] else 'deadline_exceeded'


class Wire(unittest.TestCase):
    def test_registry_every_canonical_operation_has_a_round_trip(self):
        Draft202012Validator.check_schema(DOC)
        for op, row in OPS.items():
            with self.subTest(op=op):
                case = next(x for x in FIXTURES if x['path'] == row['path'] and x['method'] == row['method']
                            and x['response']['status'] == 200)
                req = case['request']
                body = req.get('body', {**req.get('path', {}), **req.get('query', {})})
                frame = dict(type='request', id=1, op=op, timeoutMs=5000, body=body)
                self.assertEqual(parse(json.dumps(frame).encode()), frame)
                normalized = request_data(op, body)
                self.assertEqual(normalized, {k: v for k, v in req.items() if k in ('path', 'query', 'body')})
                reply = dict(type='result', id=1, body=case['response']['body'])
                self.assertEqual(parse(json.dumps(reply).encode(), server=True), reply)
                check_response(case, case['response'])

    def test_upgrade_credentials_and_hello_not_authority(self):
        headers = [('Authorization', 'Bearer synthetic'), ('Sec-WebSocket-Protocol', 'cassist.app.v1')]
        self.assertTrue(upgrade('/v1/app', headers, tls=True, verified=True))
        for bad in (headers + [headers[1]], headers + [('Origin', 'https://engine.invalid')],
                    headers + [('Cookie', 'synthetic')], headers + [('Sec-WebSocket-Extensions', 'permessage-deflate')],
                    [headers[0], ('Sec-WebSocket-Protocol', 'cassist.app.v1, other')]):
            self.assertFalse(upgrade('/v1/app', bad, tls=True, verified=True))
        self.assertFalse(upgrade('/v1/app?grant=synthetic', headers, tls=True, verified=True))
        self.assertFalse(upgrade('/v1/app', headers, tls=True, verified=False))
        self.assertEqual(parse(json.dumps(HELLO).encode(), server=True), HELLO)
        with self.assertRaises(ValidationError):
            parse(json.dumps({**HELLO, 'connectionId': 'A' * 21 + 'B'}).encode(), server=True)
        with self.assertRaises(ValueError):
            parse(json.dumps(HELLO).encode())

    def test_strict_envelopes_and_raw_octet_budget(self):
        valid = b'{"type":"request","id":1,"op":"engine.capabilities","timeoutMs":5,"body":{}}'
        for raw in (valid.replace(b'"id":1', b'"id":1e0'), valid.replace(b'"id":1', b'"id":4294967296'),
                    valid.replace(b'"body":{}', b'"body":{"a":1,"a":2}'),
                    valid.replace(b'"body":{}', b'"body":{"x":"\\uD800"}'),
                    valid.replace(b'"body":{}', b'"body":{"x":NaN}'),
                    valid.replace(b'"body":{}', b'"body":{' + b' '*4096 + b'}'),
                    valid + b' ' * 8192, b'[]', valid + b'\xff'):
            with self.subTest(raw=raw[:100]), self.assertRaises((ValueError, ValidationError)):
                parse(raw)
        parse(valid)
        with self.assertRaises(ValidationError):
            parse(valid[:-1] + b',"authorization":"Bearer bad"}')
        with self.assertRaises(ValidationError):
            request_data('engine.capabilities', {'target': 'other'})
        with self.assertRaises(ValidationError):
            parse(b'{"type":"error","id":1,"code":"rate_limited"}', server=True)

    def test_authority_binding_wake_and_restart(self):
        m = Model()
        self.assertFalse(m.trust_leg(m.binding, now=0, peer_verified=False))
        for k in Binding.__dataclass_fields__:
            altered = replace(m.binding, **{k: 'foreign'})
            self.assertFalse(m.trust_leg(altered, now=0, peer_verified=True))
        self.assertFalse(m.trust_leg(m.binding, now=300, peer_verified=True))
        self.assertTrue(m.trust_leg(m.binding, now=0, peer_verified=True))
        self.assertFalse(m.trust_leg(m.binding, now=0, peer_verified=True))
        self.assertTrue(m.wake((m.binding, 0)))
        for reason in ('backend', 'valid', 'verified'):
            n = Model()
            setattr(n, reason, False)
            self.assertFalse(n.wake((n.binding, 0)))
        self.assertFalse(Model().wake(None))
        self.assertFalse(m.wake((m.binding, 0), pending_lost=True))

    def test_deadline_cancellation_limits_and_late_release(self):
        m = Model()
        def req(ident, op='engine.capabilities'):
            return dict(id=ident, op=op, timeoutMs=5)
        for i in range(1, 5):
            self.assertEqual(m.admit(req(i), 10, reserved=100 * 1024), 'admitted')
        self.assertEqual(m.admit(req(5), 10), 'rate_limited')
        m.cancel(1)
        self.assertEqual(m.release(1, leg=m.binding, now=12), 'discard')
        self.assertEqual(m.release(2, leg=replace(m.binding, route=2), now=12), 'discard')
        self.assertEqual(m.release(2, leg=m.binding, now=15), 'deadline_exceeded')
        self.assertEqual(m.admit(req(6), 10, reserved=400 * 1024), 'rate_limited')
        self.assertEqual(m.admit(req(7), 10, reserved=2, shard_bytes=32 * 1024 * 1024), 'rate_limited')
        self.assertEqual(m.admit(req(8, 'session.play'), 10), 'unsupported_operation')
        m.valid = False
        self.assertEqual(m.release(3, leg=m.binding, now=12), 'closed')
        self.assertEqual((m.pending, m.buffered), ({}, 0))
        n = Model()
        self.assertEqual(n.admit(req(1), 0), 'admitted')
        self.assertEqual(n.admit(req(1), 0), 'closed')


class NoAccessNow(unittest.TestCase):
    def test_the_shared_bytes(self):
        """The one refusal with a fourth member. Its framing is closed like that of the others."""
        head, body = json.loads((ROOT / 'no-access-now.example.json').read_text())['response'].split('\r\n\r\n')
        status, *lines = head.split('\r\n')
        headers = dict(line.split(': ', 1) for line in lines)
        self.assertEqual(status, 'HTTP/1.1 503 Service Unavailable')
        self.assertEqual(len(headers), len(lines))
        self.assertEqual(headers, {'Connection': 'close', 'Cache-Control': 'no-store', 'Content-Type': 'application/problem+json',
                                   'Content-Length': str(len(body.encode())), 'Retry-After': '60'})
        problem = json.loads(body)
        self.assertEqual(problem, {'type': '/problems/no_access_now', 'title': 'No access now', 'status': 503, 'noAccess': 'limit_unknown'})
        check({'$ref': '#/components/schemas/Problem503'}, problem)

    def test_what_a_later_engine_may_send(self):
        """A word and a field that nobody knows yet. The schema says what this engine sends, so it does not have them."""
        examples = json.loads((ROOT / 'no-access-now.example.json').read_text())
        head, body = examples['later'].split('\r\n\r\n')
        usual = examples['response'].split('\r\n\r\n')
        self.assertEqual(head, usual[0].replace(f'Content-Length: {len(usual[1])}', f'Content-Length: {len(body.encode())}'))
        problem, today = json.loads(body), json.loads(usual[1])
        self.assertEqual({key: problem[key] for key in ('type', 'title', 'status')}, {key: today[key] for key in ('type', 'title', 'status')})
        self.assertNotEqual(problem['noAccess'], today['noAccess'])
        self.assertGreater(set(problem), set(today))
        # Without the field that nobody knows it is a whole and good answer: the new word fits the schema of today.
        check({'$ref': '#/components/schemas/Problem503'}, {key: problem[key] for key in today})
        with self.assertRaises(ValidationError):
            check({'$ref': '#/components/schemas/Problem503'}, problem)
