# SPDX-License-Identifier: Apache-2.0
"""Offline direct WAVE binding vectors; not transport or authority tests."""
import json
import unittest

from jsonschema import Draft202012Validator, ValidationError
from test_wire import HELLO, OPS, ROOT, parse

HEADER = 'Cassist-Local-Wave'
OP = 'localwave.metadata.v1'
DOC = json.loads((ROOT / 'local-wave.schema.json').read_text())
REQUEST = Draft202012Validator({**DOC, '$ref': '#/$defs/request'})
RESULT = Draft202012Validator({**DOC, '$ref': '#/$defs/result'})
GOOD = {'channels': 2, 'sampleRateHz': 48000, 'frameCount': 96000}


def wire(frame, *, server=False):
    return parse(json.dumps(frame).encode(), server=server)


def negotiated(hello, offer, echo, *, direct_verified=True, current_connection=True):
    def values(headers):
        return [v for k, v in headers if k.lower() == HEADER.lower()]

    return (direct_verified and current_connection and hello['binding'] == 'direct_tls'
            and values(offer) == ['1'] and values(echo) == ['1'])


def metadata(raw, *, pending_id):
    frame = parse(raw, server=True)
    if frame['type'] != 'result' or frame['id'] != pending_id:
        raise ValidationError('not the pending metadata result')
    body = frame['body']
    RESULT.validate(body)
    # JSON Schema accepts mathematically integral floats; the binding does not.
    if any(type(value) is not int for value in body.values()):
        raise ValidationError('metadata requires unsigned decimal integer tokens')
    return body


class LocalWave(unittest.TestCase):
    def test_exact_direct_upgrade(self):
        hello = wire(HELLO, server=True)
        offer, echo = [(HEADER, '1')], [(HEADER.lower(), '1')]
        self.assertTrue(negotiated(hello, offer, echo))
        for invalid in ([], [(HEADER, 'v1')], [(HEADER, '1, 1')], offer + echo):
            with self.subTest(invalid=invalid):
                self.assertFalse(negotiated(hello, invalid, echo))
                self.assertFalse(negotiated(hello, offer, invalid))
        self.assertFalse(negotiated(hello, offer, echo, direct_verified=False))
        self.assertFalse(negotiated(hello, offer, echo, current_connection=False))
        remote = wire({**HELLO, 'binding': 'remote_attested'}, server=True)
        self.assertFalse(negotiated(remote, offer, echo))

    def test_request_reuses_base_envelope_without_base_operation_registration(self):
        self.assertNotIn(OP, OPS)
        request = dict(type='request', id=1, op=OP, timeoutMs=1000, body={})
        REQUEST.validate(wire(request)['body'])
        for body in ({'alias': 'synthetic'}, {'scope': 'read'}, {'frameCount': 1}):
            with self.subTest(body=body), self.assertRaises(ValidationError):
                REQUEST.validate(wire({**request, 'body': body})['body'])

    def test_result_is_closed_bounded_and_correlated(self):
        def result(body):
            return json.dumps(dict(type='result', id=1, body=body)).encode()

        def check(body):
            return metadata(result(body), pending_id=1)

        for body in (GOOD, dict(channels=1, sampleRateHz=1, frameCount=67108864),
                     dict(channels=2, sampleRateHz=192000, frameCount=33554432)):
            self.assertEqual(check(body), body)
        for body in ({**GOOD, 'alias': 'synthetic'}, {'channels': 2, 'sampleRateHz': 48000},
                     {**GOOD, 'channels': 0}, {**GOOD, 'channels': 3},
                     {**GOOD, 'frameCount': 0}, {**GOOD, 'frameCount': 33554433},
                     {**GOOD, 'channels': 1, 'frameCount': 67108865},
                     {**GOOD, 'sampleRateHz': 0}, {**GOOD, 'sampleRateHz': 192001},
                     {**GOOD, 'frameCount': '96000'}, {**GOOD, 'frameCount': True},
                     {**GOOD, 'frameCount': 96000.0}):
            with self.subTest(body=body), self.assertRaises(ValidationError):
                check(body)
        with self.assertRaises(ValidationError):
            metadata(result(GOOD).replace(b'96000', b'96e3'), pending_id=1)
        with self.assertRaises(ValueError):
            metadata(result(GOOD).replace(b'96000', b'96000,"frameCount":96000'), pending_id=1)
        with self.assertRaises(ValidationError):
            metadata(result(GOOD), pending_id=2)

    def test_extension_uses_existing_correlated_errors(self):
        for code in ('capability_unsupported', 'invalid_request', 'not_found',
                     'unsupported_operation', 'deadline_exceeded', 'cancelled'):
            error = dict(type='error', id=1, code=code)
            self.assertEqual(wire(error, server=True), error)
