# SPDX-License-Identifier: Apache-2.0
import json
import unittest

import httpx
from cassist_position_client import AuthenticatedClient
from cassist_position_client.api.default import play_at_position
from cassist_position_client.models.start_command import StartCommand
from cassist_position_client.models.start_receipt import StartReceipt
from cassist_position_client.models.problem_412 import Problem412


class GeneratedClient(unittest.TestCase):
    def test_matching_headers_and_receipt(self):
        body = {'kind': 'playAtPosition', 'entryId': 'entry', 'positionProof': 'A' * 43}
        receipt = {'sessionId': 'session', 'revision': '"r2"', 'cursor': 'cursor',
                   'entryId': 'entry', 'contentGeneration': 'generation', 'state': 'accepted'}
        key = '12345678-1234-4234-8234-123456789abc'
        responses = iter([httpx.Response(200, json=receipt, headers={'ETag': '"r2"', 'Cache-Control': 'no-store'}),
                          httpx.Response(412, json={'type': '/problems/stale_revision', 'title': 'Stale revision', 'status': 412})])

        def handler(request):
            self.assertEqual(request.url.path, '/v2/sessions/session')
            self.assertEqual(request.method, 'POST')
            self.assertEqual(request.headers['Authorization'], 'Bearer synthetic')
            self.assertEqual(request.headers['If-Match'], '"r1"')
            self.assertEqual(request.headers['Engine-Instance'], 'engine')
            self.assertEqual(request.headers['Idempotency-Key'], key)
            self.assertEqual(json.loads(request.content), body)
            return next(responses)

        with httpx.Client(base_url='https://engine.invalid', headers={'Authorization': 'Bearer synthetic'},
                          transport=httpx.MockTransport(handler)) as http:
            client = AuthenticatedClient(base_url='https://engine.invalid', token='synthetic').set_httpx_client(http)
            args = dict(client=client, body=StartCommand.from_dict(body), if_match='"r1"',
                        engine_instance='engine', idempotency_key=key)
            result = play_at_position.sync_detailed('session', **args)
            self.assertIsInstance(result.parsed, StartReceipt)
            self.assertEqual(result.parsed.to_dict(), receipt)
            self.assertEqual(result.headers['ETag'], '"r2"')
            self.assertIsInstance(play_at_position.sync('session', **args), Problem412)
