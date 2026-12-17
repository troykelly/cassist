"""Exercise the matrix guard with local copies and synthetic schemas, not Emby."""

import hashlib
import json
import unittest
from unittest.mock import patch

from check_parity import (LOGIN, MATRIX, PLAYBACK_GET, STOP, check_components, check_operation,
                          compare_reference, parse, validate)


class ParityCheckTests(unittest.TestCase):
    def setUp(self):
        self.matrix = parse(MATRIX.read_bytes())
        self.rows = {row['id']: row for row in self.matrix['capabilities']}

    def test_checked_in_matrix(self):
        validate(self.matrix)

    def test_rejects_missing_duplicate_or_misplaced_capability(self):
        self.matrix['capabilities'].remove(self.rows['session-stop'])
        with self.assertRaisesRegex(ValueError, 'missing capability session-stop'):
            validate(self.matrix)
        self.matrix['capabilities'].append(self.rows['session-start'])
        with self.assertRaisesRegex(ValueError, 'duplicate capability'):
            validate(self.matrix)
        self.matrix['capabilities'][-1] = self.rows['session-stop']
        self.rows['session-stop']['domain'] = 'progress'
        with self.assertRaisesRegex(ValueError, 'missing capability session-stop'):
            validate(self.matrix)

    def test_rejects_missing_required_behavior_and_operation(self):
        del self.rows['session-progress']['obligations']['report-failure']
        with self.assertRaisesRegex(ValueError, 'session-progress: missing obligations'):
            validate(self.matrix)
        self.rows['session-progress']['operations'] = ['POST /Sessions/Playing']
        with self.assertRaisesRegex(ValueError, 'missing critical operations'):
            validate(self.matrix)

    def test_rejects_unsubstantiated_status_version_and_evidence(self):
        row = self.rows['session-progress']
        row['status'] = 'verified'
        with self.assertRaisesRegex(ValueError, 'unsupported status'):
            validate(self.matrix)
        row['status'] = 'not_implemented'
        row['evidence'] = ['claimed-pass']
        with self.assertRaisesRegex(ValueError, 'unsupported status or evidence'):
            validate(self.matrix)
        row['evidence'] = []
        self.matrix['conformance_target']['tested_versions'] = ['4.10.3.0']
        with self.assertRaisesRegex(ValueError, 'no server conformance evidence'):
            validate(self.matrix)

    def test_rejects_dangling_source_and_duplicate_json_key(self):
        self.rows['session-stop']['sources'].append('typo')
        with self.assertRaisesRegex(ValueError, 'invalid citations'):
            validate(self.matrix)
        with self.assertRaisesRegex(ValueError, 'duplicate JSON key'):
            parse(b'{"key":1,"key":2}')

    def test_route_floor_rejects_each_baseline_route_removal(self):
        for row in self.rows.values():
            original = row['operations']
            for route in original:
                with self.subTest(row=row['id'], route=route):
                    try:
                        row['operations'] = [other for other in original if other != route]
                        with self.assertRaisesRegex(ValueError, 'missing critical operations'):
                            validate(self.matrix)
                    finally:
                        row['operations'] = original
        self.rows['engine-queue']['operations'] = [PLAYBACK_GET]
        self.rows['engine-queue']['sources'].append('openapi')
        with self.assertRaisesRegex(ValueError, 'engine-only capability'):
            validate(self.matrix)

    def test_required_conformance_obligations(self):
        pairs = [('server-identity', 'advertised-addresses'), ('user-auth', 'auth-wire-disagreement'),
                 ('media-fetch', 'direct-url-auth'), ('playback-negotiation', 'get-vs-post'),
                 ('track-selection', 'audio-subtitle-unsupported'), ('server-playlist', 'playlist-move-identity'),
                 ('session-progress', 'seek-event-contract'), ('session-stop', 'stop-wire-contract')]
        for name, obligation in pairs:
            with self.subTest(obligation=obligation):
                row = self.rows[name]
                expected = row['obligations'].pop(obligation)
                try:
                    with self.assertRaisesRegex(ValueError, 'missing obligations'):
                        validate(self.matrix)
                finally:
                    row['obligations'][obligation] = expected

    def compare(self, spec):
        raw = json.dumps(spec).encode()
        matrix = {'reference': {'version': '0.0.0.0', 'sha256': hashlib.sha256(raw).hexdigest()},
                  'capabilities': []}
        compare_reference(matrix, raw)
        with self.assertRaisesRegex(ValueError, 'drifted'):
            compare_reference(matrix, raw + b' ')

    def test_reference_digest_version_and_null_objects(self):
        spec = {'openapi': '3.0.0', 'info': {'version': '0.0.0.0'}, 'paths': {}, 'components': {}}
        with patch('check_parity.check_components') as check:
            self.compare(spec)
            check.assert_called_once_with({})
        for broken, failure in [
            (None, 'OpenAPI document: expected an object'),
            ({**spec, 'info': None}, 'OpenAPI.info: expected an object'),
            ({**spec, 'info': {'version': '1.0.0.0'}}, 'version mismatch'),
            ({**spec, 'paths': None}, 'OpenAPI.paths: expected an object'),
            ({**spec, 'components': None}, 'OpenAPI.components: expected an object'),
            ({**spec, 'security': []}, 'inherited OpenAPI security'),
        ]:
            with self.subTest(failure=failure), self.assertRaisesRegex(ValueError, failure):
                self.compare(broken)

    def test_auth_header_and_login_response_model(self):
        path = LOGIN.split()[1]
        responses = dict.fromkeys(('200', '400', '401', '403', '404', '5XX'), {})
        responses['200'] = media('Authentication.AuthenticationResult')
        login = {'responses': responses, 'requestBody': media('AuthenticateUserByName'),
                 'parameters': [{'name': 'X-Emby-Authorization', 'in': 'header', 'required': True}]}
        check_operation({path: {'post': login}}, LOGIN)
        login['parameters'][0]['name'] = 'Authorization'
        with self.assertRaisesRegex(ValueError, 'missing pinned header parameter'):
            check_operation({path: {'post': login}}, LOGIN)
        login['parameters'][0]['name'] = 'X-Emby-Authorization'
        responses['200'] = media('PublicSystemInfo')
        with self.assertRaisesRegex(ValueError, 'pinned response model changed'):
            check_operation({path: {'post': login}}, LOGIN)

    def test_operation_shape_and_pinned_status_auth_and_body(self):
        path = STOP.split()[1]
        for paths, error in [({path: None}, 'OpenAPI path'), ({path: {'post': None}}, 'OpenAPI operation'),
                             ({path: {'get': {}}}, 'absent from the pin'),
                             ({path: {'post': {'responses': None}}}, 'responses: expected an object')]:
            with self.subTest(error=error), self.assertRaisesRegex(ValueError, error):
                check_operation(paths, STOP)
        op = {'responses': dict.fromkeys(('200', '400', '401', '403', '404', '5XX'), {}),
              'security': [{'apikeyauth': []}, {'embyauth': []}], 'requestBody': media('PlaybackStopInfo')}
        paths = {path: {'post': op}}
        check_operation(paths, STOP)
        del op['responses']['403']
        with self.assertRaisesRegex(ValueError, 'missing pinned response statuses'):
            check_operation(paths, STOP)
        op['responses']['403'] = {}
        op['security'].pop()
        with self.assertRaisesRegex(ValueError, 'pinned auth alternatives changed'):
            check_operation(paths, STOP)
        op['security'].append({'embyauth': []})
        op['requestBody'] = media('PlaybackStartInfo')
        with self.assertRaisesRegex(ValueError, 'pinned request model changed'):
            check_operation(paths, STOP)

    def test_component_scheme_and_null_models(self):
        schemes = {'apikeyauth': {'type': 'apiKey', 'in': 'query', 'name': 'api_key'},
                   'embyauth': {'type': 'http', 'scheme': 'bearer', 'bearerFormat': 'Emby Token="value"'}}
        components = {'securitySchemes': schemes, 'schemas': {'AuthenticateUserByName': None}}
        with self.assertRaisesRegex(ValueError, 'AuthenticateUserByName: expected an object'):
            check_components(components)
        schemes['embyauth']['scheme'] = 'basic'
        with self.assertRaisesRegex(ValueError, 'pinned user auth scheme changed'):
            check_components(components)


def media(model):
    return {'content': {'application/json': {'schema': {'$ref': f'#/components/schemas/{model}'}}}}


if __name__ == '__main__':
    unittest.main()
