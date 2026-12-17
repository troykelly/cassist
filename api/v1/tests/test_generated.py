# SPDX-License-Identifier: Apache-2.0
import importlib
from copy import deepcopy
import json
import re
import unittest

import httpx
from jsonschema import ValidationError

from cassist_local_client import AuthenticatedClient, Client
from cassist_local_client.models.create_session import CreateSession
from cassist_local_client.models.enqueue import Enqueue
from cassist_local_client.models.graph_edit import GraphEdit
from cassist_local_client.models.pairing_request import PairingRequest
from cassist_local_client.models.stop import Stop
from cassist_local_client.types import UNSET
from test_contract import EXCHANGES, SPEC, check_response, resolve

ORIGIN = 'https://engine.invalid'
TOKEN = EXCHANGES[0]['response']['body']['accessToken']
BODY_MODELS = {
    'exchangePairingGrant': PairingRequest,
    'createSession': CreateSession,
    'replaceGraphInputs': GraphEdit,
    'enqueue': Enqueue,
    'stop': Stop,
}


def snake(name):
    return re.sub(r'(?<!^)(?=[A-Z])', '_', name).lower()


class GeneratedClient(unittest.TestCase):
    def test_wire_round_trips(self):
        for case in EXCHANGES:
            if case['response']['status'] == 428 or case['name'] == 'unsupported command':
                # Generated code cannot make these invalid requests; the schema suite checks them.
                continue
            with self.subTest(exchange=case['name']):
                self.round_trip(case)

    def test_decodable_bad_responses_are_rejected(self):
        cases = {case['name']: case for case in EXCHANGES}
        for name, mutation in [
            ('snapshot', lambda body: body.update(id='bad/id')),
            ('snapshot', lambda body: body.update(activeEntryId='missing')),
            ('changes', lambda body: body.update(nextCursor='bad/cursor')),
            ('changes', lambda body: body.update(nextCursor='other_cursor')),
            ('observed presentation', lambda body: body['presentation']['programme'].update(
                throughFrameExclusive='0')),
        ]:
            with self.subTest(exchange=name, mutation=mutation):
                case = deepcopy(cases[name])
                mutation(case['response']['body'])
                self.round_trip(case, invalid=True)

    def check_wire_value(self, case, value, invalid):
        if invalid:
            with self.assertRaises(ValidationError):
                check_response(case, value)
        else:
            check_response(case, value)

    def round_trip(self, case, *, invalid=False):
        request, expected = case['request'], case['response']
        operation_spec = SPEC['paths'][case['path']][case['method']]
        operation = operation_spec['operationId']
        description = resolve(operation_spec['responses'][str(expected['status'])])
        pairing = operation == 'exchangePairingGrant'
        path_params = request.get('path', {})
        query_params = request.get('query', {})
        request_headers = request.get('headers', {})

        def transport(wire):
            self.assertEqual(wire.method, case['method'].upper())
            self.assertEqual(wire.url.path, case['path'].format(**path_params))
            self.assertEqual(wire.url.scheme + '://' + wire.url.host, ORIGIN)
            self.assertEqual(dict(wire.url.params), query_params)
            self.assertEqual(wire.headers.get('Authorization'), None if pairing else f'Bearer {TOKEN}')
            for name, value in request_headers.items():
                self.assertEqual(wire.headers[name], value)
            if 'body' in request:
                self.assertEqual(wire.headers['Content-Type'], 'application/json')
                self.assertEqual(json.loads(wire.content), request['body'])
            else:
                self.assertFalse(wire.content)
            headers = {k: str(v) for k, v in expected['headers'].items()}
            if 'body' not in expected:
                return httpx.Response(expected['status'], headers=headers)
            headers['Content-Type'] = expected['mediaType']
            return httpx.Response(expected['status'], headers=headers, json=expected['body'])

        kwargs = {snake(k): v for k, v in {**path_params, **query_params}.items()}
        for key, value in request_headers.items():
            kwargs[key.lower().replace('-', '_')] = value
        if 'body' in request:
            model = BODY_MODELS[request['body']['kind'] if operation == 'applySessionCommand' else operation]
            kwargs['body'] = model.from_dict(request['body'])
        options = dict(base_url=ORIGIN, raise_on_unexpected_status=True,
                       httpx_args={'transport': httpx.MockTransport(transport), 'trust_env': False})
        client = Client(**options) if pairing else AuthenticatedClient(token=TOKEN, **options)
        module = importlib.import_module(f'cassist_local_client.api.default.{snake(operation)}')
        with client:
            response = module.sync_detailed(client=client, **kwargs)
        self.assertEqual(response.status_code, expected['status'])
        for name, value in expected['headers'].items():
            self.assertEqual(response.headers[name], str(value))
        normalized = {'status': response.status_code, 'headers': {}}
        for name, definition in description['headers'].items():
            value = response.headers[name]
            schema = resolve(resolve(definition)['schema'])
            normalized['headers'][name] = int(value) if schema.get('type') == 'integer' else value
        if 'body' in expected:
            normalized['mediaType'] = response.headers['Content-Type']
            self.check_wire_value(case, {**normalized, 'body': json.loads(response.content)}, invalid)
            self.check_wire_value(case, {**normalized, 'body': response.parsed.to_dict()}, invalid)
            self.assertEqual(response.parsed.to_dict(), expected['body'])
            if operation == 'getSession' and response.status_code == 200:
                self.assertIs(response.parsed.control_allowed, expected['body'].get('controlAllowed', UNSET))
            if case['name'] == 'forward compatible capabilities':
                features = response.parsed.features
                self.assertEqual(features.queue_editing, 'available')
                self.assertEqual(features.graph_editing, 'future_state')
                self.assertEqual(features.additional_properties['roomCalibration'], 'available')
        else:
            self.check_wire_value(case, normalized, invalid)
            self.assertIsNone(response.parsed)
            self.assertFalse(response.content)


if __name__ == '__main__':
    unittest.main()
