# SPDX-License-Identifier: Apache-2.0
import base64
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
from cassist_local_client.models.facet_browse_request import FacetBrowseRequest
from cassist_local_client.models.live_browse_request import LiveBrowseRequest
from cassist_local_client.models.facet_media_kind import FacetMediaKind
from cassist_local_client.models.facet_values_request import FacetValuesRequest
from cassist_local_client.models.graph_edit import GraphEdit
from cassist_local_client.models.library_search_request import LibrarySearchRequest
from cassist_local_client.models.pairing_request import PairingRequest
from cassist_local_client.models.resolve_audiobookshelf_selection import ResolveAudiobookshelfSelection
from cassist_local_client.models.resolve_emby_selection import ResolveEmbySelection
from cassist_local_client.models.stop import Stop
from cassist_local_client.types import UNSET
from client_adapter import checked_call, with_trusted_pairing
from contract_validation import SemanticValidationError
from test_contract import EXCHANGES, SPEC

ORIGIN = 'https://engine.invalid'
TOKEN = EXCHANGES[0]['response']['body']['accessToken']
BODY_MODELS = {
    'exchangePairingGrant': PairingRequest,
    'createSession': CreateSession,
    'replaceGraphInputs': GraphEdit,
    'searchLibrary': LibrarySearchRequest,
    'browseLibraryFacet': FacetBrowseRequest,
    'liveBrowseLibrary': LiveBrowseRequest,
    'listLibraryFacetValues': FacetValuesRequest,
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

    def test_adapter_rejects_schema_and_semantic_response_errors(self):
        cases = {case['name']: case for case in EXCHANGES}
        for kind, name, mutation in [
            ('schema', 'snapshot', lambda body: body.update(id='bad/id')),
            ('semantic', 'snapshot', lambda body: body.update(activeEntryId='missing')),
            ('semantic', 'snapshot', lambda body: body['queue'].append(body['queue'][0].copy())),
            ('schema', 'changes', lambda body: body.update(nextCursor='bad/cursor')),
            ('semantic', 'changes', lambda body: body.update(nextCursor='other_cursor')),
            ('semantic', 'changes', lambda body: body['events'][0].update(cursor='cursor_1')),
            ('semantic', 'observed presentation', lambda body: body['presentation'].update(contentGeneration='old')),
            ('semantic', 'observed presentation', lambda body: body['presentation']['programme'].update(
                throughFrameExclusive='0')),
            ('semantic', 'graph baseline', lambda body: body['inputs'][1].update(fromIds=['output'])),
            ('semantic', 'visible devices', lambda body: body['devices'].append(
                {**body['devices'][0], 'label': 'Another synthetic label'})),
            ('semantic', 'visible sources', lambda body: body['sources'].append(
                {**body['sources'][0], 'title': 'Another synthetic reference'})),
            ('semantic', 'search partial failure', lambda body: body['scopes'].reverse()),
            ('schema', 'movie browse options', lambda body: body.update(providerUrl='https://provider.invalid')),
            ('semantic', 'filtered movies', lambda body: body['items'][0].update(kind='episode')),
            ('semantic', 'partial facet values', lambda body: body.update(nextCursor='fake_next')),
            ('schema', 'partial facet values', lambda body: body['values'][0].update(rawProviderId='private')),
            ('schema', 'search partial failure', lambda body: body.update(q='synthetic query')),
            ('schema', 'search partial failure', lambda body: body['scopes'][0].update(q='synthetic query')),
            ('schema', 'search partial failure', lambda body: body['scopes'][0]['items'][0].update(
                streamUrl='https://provider.invalid/media')),
            ('schema', 'search partial failure', lambda body: body['scopes'][1].update(
                results=[{'url': 'https://provider.invalid/media'}])),
            ('schema', 'search expired scope', lambda body: body['scopes'][0].update(q='synthetic query')),
            ('semantic', 'audiobook tracks', lambda body: body['parts'][0].update(startMs=1)),
            ('semantic', 'audiobook tracks', lambda body: body['parts'][0].update(endMs=359999)),
            ('semantic', 'audiobook chapters', lambda body: body['parts'][0].update(endMs=360001)),
            ('semantic', 'audiobook chapters', lambda body: body['parts'].append({
                **body['parts'][0], 'id': 'X' * 22, 'startMs': 1})),
            ('semantic', 'audiobook detail', lambda body: body['resume'].update(positionMs=360000)),
            ('schema', 'audiobook detail', lambda body: body['item'].update(artworkId='https://provider.invalid/art')),
            ('schema', 'audiobook detail', lambda body: body.update(url='https://provider.invalid/private')),
            ('schema', 'resolve audiobook', lambda body: body.update(positionMs=100)),
            ('schema', 'resolve audiobook', lambda body: body.update(streamUrl='https://provider.invalid/private')),
        ]:
            with self.subTest(kind=kind, exchange=name, mutation=mutation):
                case = deepcopy(cases[name])
                mutation(case['response']['body'])
                with self.assertRaises(ValidationError) as caught:
                    self.round_trip(case)
                self.assertEqual(isinstance(caught.exception, SemanticValidationError), kind == 'semantic')

    def test_pairing_adapter_does_not_connect_until_validated(self):
        envelope = {'version': 1, 'origin': ORIGIN, 'spkiSha256': 'Z' * 42 + 'U',
                    'grant': EXCHANGES[0]['request']['body']['grant']}
        calls = []
        for kind, origin in [('schema', 'http://engine.invalid'),
                             ('schema', 'https://[fe80::1%25eth0]'),
                             ('semantic', 'https://[::ffff:c000:209]')]:
            with self.subTest(kind=kind, origin=origin), self.assertRaises(ValidationError) as caught:
                with_trusted_pairing({**envelope, 'origin': origin}, lambda *args: calls.append(args))
            self.assertEqual(isinstance(caught.exception, SemanticValidationError), kind == 'semantic')
        self.assertEqual(calls, [])
        connection, grant = with_trusted_pairing(envelope, lambda *args: calls.append(args) or 'verified')
        self.assertEqual((connection, grant), ('verified', envelope['grant']))
        self.assertEqual(calls, [(ORIGIN, envelope['spkiSha256'])])

    def test_adapter_rejects_header_changes_before_transport(self):
        cases = {case['name']: case for case in EXCHANGES}
        for header, case, overrides, rewrite in [
            ('If-Match', 'graph accepted', {'if_match': '"other_rev"'}, None),
            ('Engine-Instance', 'graph accepted', {'engine_instance': 'other_engine'}, None),
            ('Idempotency-Key', 'graph accepted', {'idempotency_key': '00000000-0000-4000-8000-000000000099'}, None),
            ('If-Match', 'graph accepted', {}, ('If-Match', 'duplicate')),
            ('Idempotency-Key', 'graph accepted', {}, ('Idempotency-Key', 'omit')),
            ('Authorization', 'graph accepted', {}, ('Authorization', 'duplicate')),
            ('Authorization', 'graph accepted', {}, ('Authorization', 'omit')),
            ('Authorization', 'graph accepted', {}, ('Authorization', 'replace')),
            ('Authorization', 'pair', {}, ('Authorization', 'add')),
            ('Unexpected', 'snapshot', {}, ('If-Match', 'add')),
        ]:
            with self.subTest(header=header, overrides=overrides, rewrite=rewrite):
                with self.assertRaisesRegex(ValidationError, header):
                    self.round_trip(cases[case], overrides=overrides, rewrite=rewrite, forbid_transport=True)

    def test_adapter_rejects_noncanonical_retry_after(self):
        case = deepcopy(next(case for case in EXCHANGES if case['name'] == 'still in flight'))
        case['response']['headers']['Retry-After'] = '01'
        with self.assertRaisesRegex(ValidationError, 'integer response header'):
            self.round_trip(case)

    def test_generated_part_continuation_checks_previous_boundary(self):
        first = deepcopy(next(case for case in EXCHANGES if case['name'] == 'audiobook tracks'))
        previous = first['response']['body']
        previous['nextCursor'] = 'track_cursor'
        previous['parts'][0]['endMs'] = 180000
        self.round_trip(first)

        continued = deepcopy(first)
        continued['request']['query'] = {'after': 'track_cursor'}
        part = continued['response']['body']['parts'][0]
        part.update(id='X' * 22, startMs=180000, endMs=360000)
        continued['response']['body']['nextCursor'] = None
        self.round_trip(continued, previous_part_page=previous)
        with self.assertRaises(SemanticValidationError):
            self.round_trip(continued)
        continued['response']['body']['durationMs'] = None
        with self.assertRaises(SemanticValidationError):
            self.round_trip(continued, previous_part_page=previous)
        continued['response']['body']['durationMs'] = previous['durationMs']
        part['startMs'] += 1
        with self.assertRaises(SemanticValidationError):
            self.round_trip(continued, previous_part_page=previous)

    def round_trip(self, case, *, overrides=None, rewrite=None, forbid_transport=False, previous_part_page=None):
        request, expected = case['request'], case['response']
        operation_spec = SPEC['paths'][case['path']][case['method']]
        operation = operation_spec['operationId']
        pairing = operation == 'exchangePairingGrant'
        path_params = request.get('path', {})
        query_params = request.get('query', {})
        request_headers = request.get('headers', {})

        def transport(wire):
            if forbid_transport:
                self.fail('Invalid request reached transport')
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
            if 'bodyBase64' in expected:
                headers['Content-Type'] = expected['mediaType']
                return httpx.Response(expected['status'], headers=headers,
                                      content=base64.b64decode(expected['bodyBase64']))
            if 'body' not in expected:
                return httpx.Response(expected['status'], headers=headers)
            headers['Content-Type'] = expected['mediaType']
            return httpx.Response(expected['status'], headers=headers, json=expected['body'])

        kwargs = {snake(k): v for k, v in {**path_params, **query_params}.items()}
        if operation == 'getFacetBrowseOptions':
            kwargs['media_kind'] = FacetMediaKind(kwargs['media_kind'])
        for key, value in request_headers.items():
            kwargs[key.lower().replace('-', '_')] = value
        if 'body' in request:
            if operation == 'resolveLibrarySelection':
                model = ResolveEmbySelection if request['body']['kind'] == 'emby' else ResolveAudiobookshelfSelection
            else:
                model = BODY_MODELS[request['body']['kind'] if operation == 'applySessionCommand' else operation]
            kwargs['body'] = model.from_dict(request['body'])
        module = importlib.import_module(f'cassist_local_client.api.default.{snake(operation)}')
        client_type = Client if pairing else AuthenticatedClient
        if rewrite:
            # A generated-client subclass edits the actual constructed request, not the fixture.
            header, action = rewrite
            parent_type = client_type

            class RewrittenClient(parent_type):
                def get_httpx_client(self):
                    client = super().get_httpx_client()

                    def mutate(request):
                        if action == 'omit':
                            del request.headers[header]
                        elif action == 'duplicate':
                            request.headers = httpx.Headers([*request.headers.multi_items(),
                                                             (header, request.headers[header])])
                        elif header == 'Authorization':
                            request.headers[header] = 'Bearer ' + 'P' * 42 + 'Q'
                        else:
                            request.headers[header] = '"other_rev"'

                    client.event_hooks['request'] = [mutate]
                    return client

            client_type = RewrittenClient
        kwargs.update(overrides or {})
        response = checked_call(case, module.sync_detailed, client_type,
                                origin=ORIGIN, verified_transport=httpx.MockTransport(transport),
                                token=None if pairing else TOKEN, previous_part_page=previous_part_page, **kwargs)
        self.assertEqual(response.status_code, expected['status'])
        for name, value in expected['headers'].items():
            self.assertEqual(response.headers[name], str(value))
        if 'body' in expected:
            self.assertEqual(response.parsed.to_dict(), expected['body'])
            if operation == 'getSession' and response.status_code == 200:
                self.assertIs(response.parsed.control_allowed, expected['body'].get('controlAllowed', UNSET))
            if case['name'] == 'forward compatible capabilities':
                features = response.parsed.features
                self.assertEqual(features.queue_editing, 'available')
                self.assertEqual(features.graph_editing, 'future_state')
                self.assertEqual(features.additional_properties['roomCalibration'], 'available')
        elif 'bodyBase64' in expected:
            self.assertEqual(response.parsed.payload.getvalue(), base64.b64decode(expected['bodyBase64']))
        else:
            self.assertIsNone(response.parsed)
            self.assertFalse(response.content)


if __name__ == '__main__':
    unittest.main()
