# SPDX-License-Identifier: Apache-2.0
import json
from pathlib import Path
import unittest

from jsonschema import Draft202012Validator, ValidationError
from openapi_spec_validator import validate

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


def check(schema, value):
    # Root the schema at the complete OAS document so component references resolve.
    Draft202012Validator({'components': COMPONENTS, 'allOf': [schema]}).validate(value)


def check_named(name, value):
    check({'$ref': f'#/components/schemas/{name}'}, value)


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
                description = resolve(operation['responses'][str(response['status'])])
                self.assertEqual(set(response['headers']), set(description['headers']))
                for name, value in response['headers'].items():
                    check(resolve(description['headers'][name])['schema'], value)
                if 'content' in description:
                    mime = 'application/problem+json' if response['status'] >= 400 else 'application/json'
                    self.assertEqual(response['mediaType'], mime)
                    check(description['content'][mime]['schema'], response['body'])
                else:
                    self.assertNotIn('body', response)
                    self.assertNotIn('mediaType', response)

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
