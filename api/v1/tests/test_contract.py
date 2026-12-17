# SPDX-License-Identifier: Apache-2.0
import json
from pathlib import Path
import unittest

from jsonschema import Draft202012Validator, ValidationError
from openapi_spec_validator import validate
from semantic_rules import (distinct, graph_result, valid_frame_interval, valid_page,
                            valid_pairing_origin, valid_snapshot)

HERE = Path(__file__).resolve().parent
SPEC = json.loads((HERE.parent / 'openapi.json').read_text())
EXCHANGES = json.loads((HERE / 'exchanges.json').read_text())
COMPONENTS = SPEC['components']


def resolve(node):
    if '$ref' not in node:
        return node
    result = SPEC
    assert node['$ref'].startswith('#/')
    for key in node['$ref'][2:].split('/'):
        result = result[key]
    return result


def check(schema, value, *, after=None):
    """Validate an OpenAPI value and its mandatory relational constraints."""
    Draft202012Validator({'components': COMPONENTS, 'allOf': [schema]}).validate(value)
    name = schema.get('$ref', '').rsplit('/', 1)[-1]
    if name == 'PairingGrantEnvelope':
        valid = valid_pairing_origin(value['origin'])
    elif name == 'Session':
        valid = valid_snapshot(value)
    elif name == 'Changes':
        if after is None:
            raise ValueError('Changes validation requires the request after cursor')
        valid = valid_page(after, value)
    elif name in ('Status', 'PresentationEvidence', 'PresentationObserved', 'PresentationStale'):
        evidence = value['presentation'] if name == 'Status' else value
        valid = evidence['state'] == 'unknown' or (
            valid_frame_interval(evidence['programme']) and
            (name != 'Status' or evidence['contentGeneration'] == value['contentGeneration']))
    elif name == 'ProgrammeBoundary':
        valid = valid_frame_interval(value)
    elif name == 'Graph':
        valid = distinct([node['id'] for node in value['nodes']]) and graph_result(value, '', value, '') is None
    elif name == 'Devices':
        devices, sinks, targets = ([item['id'] for item in value[key]] for key in ('devices', 'sinks', 'targetSets'))
        valid = (all(map(distinct, (devices, sinks, targets))) and
                 all(sink['deviceId'] in devices for sink in value['sinks']) and
                 all(set(target['sinkIds']) <= set(sinks) for target in value['targetSets']))
    elif name == 'Sources':
        valid = distinct([source['id'] for source in value['sources']]) and (
            value['nextCursor'] is None or value['nextCursor'] != after)
    else:
        valid = True
    if not valid:
        raise ValidationError(f'{name} violates required semantic constraints')


def check_named(name, value, **context):
    check({'$ref': f'#/components/schemas/{name}'}, value, **context)


def check_response(case, response):
    """Validate the fixture, raw HTTP JSON, or the decoded model, using the same rules."""
    operation = SPEC['paths'][case['path']][case['method']]
    description = resolve(operation['responses'][str(response['status'])])
    if set(response['headers']) != set(description['headers']):
        raise ValidationError('Missing or unexpected contract response headers')
    for name, value in response['headers'].items():
        check(resolve(description['headers'][name])['schema'], value)
    if 'content' not in description:
        if 'body' in response or 'mediaType' in response:
            raise ValidationError('Response must be bodyless')
        return
    mime = 'application/problem+json' if response['status'] >= 400 else 'application/json'
    if response['mediaType'] != mime:
        raise ValidationError('Incorrect response media type')
    body = response['body']
    check(description['content'][mime]['schema'], body,
          after=case['request'].get('query', {}).get('after'))
    if response['status'] < 300:
        path = case['request'].get('path', {})
        for parameter, fields in [('sessionId', ('sessionId', 'id')), ('graphId', ('graphId', 'id'))]:
            for field in fields:
                if parameter in path and field in body and path[parameter] != body[field]:
                    raise ValidationError('Response resource ID does not match request')
        if 'Location' in response['headers'] and response['headers']['Location'] != f"/v1/sessions/{body['sessionId']}":
            raise ValidationError('Created session location does not match receipt ID')


class Contract(unittest.TestCase):
    def test_openapi_document(self):
        validate(SPEC)
        for name, schema in SPEC['components']['schemas'].items():
            with self.subTest(name=name):
                Draft202012Validator.check_schema(schema)

    def test_examples_cover_every_operation(self):
        success = {(e['path'], e['method']) for e in EXCHANGES if e['response']['status'] < 300}
        self.assertEqual(success, {(p, m) for p, methods in SPEC['paths'].items() for m in methods})

    def test_explicit_security_boundary(self):
        self.assertEqual(SPEC['security'], [{'localBearer': []}])
        self.assertEqual(SPEC['components']['securitySchemes']['localBearer']['scheme'], 'bearer')
        self.assertTrue(all(s['url'].startswith('https://') for s in SPEC['servers']))
        for path, methods in SPEC['paths'].items():
            for method, operation in methods.items():
                with self.subTest(path=path, method=method):
                    if path == '/v1/pairing':
                        self.assertEqual(operation['security'], [])
                    else:
                        self.assertNotIn('security', operation)
                        auth = resolve(operation['responses']['401'])['headers']
                        self.assertTrue(resolve(auth['WWW-Authenticate'])['required'])

    def test_examples(self):
        for e in EXCHANGES:
            with self.subTest(exchange=e['name']):
                operation = SPEC['paths'][e['path']][e['method']]
                request, response = e['request'], e['response']
                expected_params = set()
                for parameter in map(resolve, operation.get('parameters', [])):
                    name, location = parameter['name'], parameter['in']
                    fields = request.get('headers' if location == 'header' else location, {})
                    expected_params.add((location, name))
                    if response['status'] == 428 and name == 'If-Match':
                        self.assertNotIn(name, fields)
                        continue
                    if parameter['required']:
                        self.assertIn(name, fields)
                    if name in fields:
                        check(parameter['schema'], fields[name])
                actual_params = {(loc, key) for loc, label in [('path', 'path'), ('query', 'query'),
                                                                ('header', 'headers')]
                                 for key in request.get(label, {})}
                self.assertLessEqual(actual_params, expected_params)
                if 'requestBody' in operation:
                    schema = operation['requestBody']['content']['application/json']['schema']
                    if response.get('body', {}).get('type') == '/problems/unsupported_command':
                        with self.assertRaises(ValidationError):
                            check(schema, request['body'])
                    else:
                        check(schema, request['body'])
                else:
                    self.assertNotIn('body', request)
                check_response(e, response)

    def test_command_union(self):
        for value in [
            {'kind': 'enqueue', 'sourceId': 'src', 'beforeEntryId': None},
            {'kind': 'move', 'entryId': 'item', 'beforeEntryId': 'next'},
            {'kind': 'remove', 'entryId': 'item'},
            {'kind': 'play', 'entryId': 'item'},
            {'kind': 'pause'}, {'kind': 'stop'}, {'kind': 'seek', 'positionMs': 2000},
        ]:
            with self.subTest(value=value):
                check_named('Command', value)

    def test_problem_bodies_have_no_untrusted_details_or_titles(self):
        errors = [e for e in EXCHANGES if e['response']['status'] >= 400]
        for e in errors:
            operation = SPEC['paths'][e['path']][e['method']]
            response = resolve(operation['responses'][str(e['response']['status'])])
            schema = response['content']['application/problem+json']['schema']
            body = e['response']['body']
            variants = [{'detail': 'synthetic secret'}, {'grant': 'synthetic secret'},
                        {'instance': 'https://engine.invalid/private'}, {'title': 'synthetic secret'}]
            if body['type'] == '/problems/graph_cycle':
                variants.append({'title': 'Invalid graph'})
            for bad in variants:
                with self.subTest(exchange=e['name'], field=next(iter(bad))), self.assertRaises(ValidationError):
                    check(schema, {**body, **bad})

    def test_negative_payloads_and_parameters(self):
        event = {'cursor': 'c', 'revision': '"r"'}
        stale = next(e['response']['body']['presentation'] for e in EXCHANGES
                     if e['name'] == 'stale presentation')
        cases = [
            ('PresentationEvidence', {**stale, 'state': 'observed'}),
            ('Id', 'valid\n'),
            ('PairingRequest', {'grant': 'A' * 42 + 'B'}),
            ('PairingRequest', {'grant': 'A' * 43, 'permission': 'control'}),
            ('CreateSession', {'targetSetId': 'http://invalid.example'}),
            ('Command', {'kind': 'enqueue', 'sourceId': '/private/file', 'beforeEntryId': None}),
            ('Command', {'kind': 'enqueue', 'sourceId': 'src'}),
            ('Command', {'kind': 'stop', 'entryId': 'item'}),
            ('Command', {'kind': 'connectGraphEdge'}),
            ('Command', {'kind': 'seek', 'positionMs': -1}),
            ('Command', {'kind': 'seek', 'positionMs': 9007199254740992}),
            ('RevisionTag', 'W/"rev"'), ('RevisionTag', '*'), ('RevisionTag', '"a", "b"'),
            ('IdempotencyKey', '00000000-0000-5000-8000-000000000001'),
            ('Changes', {'events': [event] * 33, 'nextCursor': 'c', 'hasMore': True}),
            ('PresentationEvidence', {'state': 'observed', 'contentGeneration': 'epoch'}),
            ('FrameNumber', 9007199254740993), ('FrameNumber', '01'),
            ('Problem412', {'type': '/problems/stale_revision', 'status': 409, 'title': 'Conflict'}),
            ('Problem412', {'type': '/problems/invalid_request', 'status': 412, 'title': 'Conflict'}),
        ]
        for name, value in cases:
            with self.subTest(schema=name, value=value):
                with self.assertRaises(ValidationError):
                    check_named(name, value)


if __name__ == '__main__':
    unittest.main()
