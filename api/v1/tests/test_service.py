# SPDX-License-Identifier: Apache-2.0
"""Generated v1 client against the compiled, synthetic loopback service.

The child fixture communicates only over private inherited pipes. No production
configuration, proxy, trusted local UI or certificate distribution is exercised.
"""
import base64
import hashlib
import http.client
import json
import os
import selectors
import ssl
import subprocess
import unittest
import uuid
from pathlib import Path
from urllib.parse import urlsplit

import httpx
from cassist_local_client import AuthenticatedClient, Client
from cassist_local_client.api.default import (apply_session_command, create_session, delete_session,
                                              exchange_pairing_grant, get_capabilities, get_now_playing,
                                              get_session, get_session_changes, list_sessions,
                                              list_library_providers, list_provider_libraries, list_library_children)
from cassist_local_client.models.create_session import CreateSession
from cassist_local_client.models.enqueue import Enqueue
from cassist_local_client.models.pairing_request import PairingRequest
from client_adapter import checked_call, with_trusted_pairing

ROOT = Path(__file__).resolve().parents[3]


def decode(value):
    return base64.urlsafe_b64decode(value + '=' * (-len(value) % 4))


def fingerprint(der):
    # Independently calculate DER SPKI using the platform OpenSSL tool. Use
    # pipes, not files, for all test material. Do not print the certificate.
    pem = subprocess.check_output(['openssl', 'x509', '-inform', 'DER', '-pubkey', '-noout'], input=der)
    spki = subprocess.check_output(['openssl', 'pkey', '-pubin', '-outform', 'DER'], input=pem)
    return base64.urlsafe_b64encode(hashlib.sha256(spki).digest()).decode().rstrip('=')


class FixtureTransport(httpx.BaseTransport):
    def __init__(self, origin, pin, leaf):
        self.origin = httpx.URL(origin)
        assert self.origin.host == '127.0.0.1' and self.origin.scheme == 'https'
        assert fingerprint(leaf) == pin
        self.leaf = leaf
        self.context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        self.context.minimum_version = ssl.TLSVersion.TLSv1_2
        self.context.load_verify_locations(cadata=ssl.DER_cert_to_PEM_cert(leaf))
        self.context.check_hostname = True
        self.context.set_alpn_protocols(['http/1.1'])
        self.context.options |= ssl.OP_NO_TICKET

    def handle_request(self, request):
        assert (request.url.scheme, request.url.host, request.url.port) == (self.origin.scheme, self.origin.host, self.origin.port)
        with Connection(self.origin.host, self.origin.port, context=self.context, timeout=8) as connection:
            # Explicit handshake first. Chain trust is the synthetic provisioned
            # leaf only; requiring the exact leaf also rules out a key-pin change.
            connection.connect()
            assert not connection.sock.session_reused
            assert connection.sock.getpeercert(binary_form=True) == self.leaf
            connection.request(request.method, request.url.raw_path.decode(), body=request.content,
                               headers=dict(request.headers))
            response = connection.getresponse()
            content = response.read(65537)
            assert len(content) <= 65536
            return httpx.Response(response.status, headers=response.getheaders(), content=content)


class Connection(http.client.HTTPSConnection):
    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()


def read_frame(child, prefix):
    # Unbuffered pipes: don't expose synthetic secrets even on test failure.
    with selectors.DefaultSelector() as selector:
        selector.register(child.stdout, selectors.EVENT_READ)
        for _ in range(8):
            if not selector.select(timeout=10):
                break
            line = child.stdout.readline()
            if not line:
                break
            if prefix in line:
                return line.split(prefix, 1)[1].strip()
    raise RuntimeError('Missing synthetic service fixture frame')


def compiled_fixture():
    output = subprocess.check_output(['cargo', 'test', '--locked', '--offline', '--test', 'lan_service',
                                      '--no-run', '--message-format=json'], cwd=ROOT, text=True)
    executables = [event['executable'] for line in output.splitlines() if (event := json.loads(line)).get('executable')
                   and event['target']['name'] == 'lan_service']
    assert len(executables) == 1
    return executables[0]


class GeneratedServiceClient(unittest.TestCase):
    def test_compiled_provider_roots_and_children(self):
        with subprocess.Popen([compiled_fixture(), 'generated_client_loopback_fixture', '--ignored', '--exact', '--nocapture'],
                              env={**os.environ, 'CASSIST_SYNTHETIC_CLIENT_TEST': '1', 'CASSIST_SYNTHETIC_LIBRARY': '1'},
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0) as child:
            try:
                envelope64, cert64 = read_frame(child, b'FIXTURE ').decode().split(' ')
                envelope, leaf = json.loads(decode(envelope64)), decode(cert64)
                origin = envelope['origin']
                token = None

                def call(endpoint, path, request, *, method='get', **params):
                    return checked_call({'path': path, 'method': method, 'request': request},
                                        endpoint.sync_detailed, AuthenticatedClient if token else Client,
                                        origin=origin, token=token,
                                        verified_transport=FixtureTransport(origin, envelope['spkiSha256'], leaf),
                                        **params)

                nonce = base64.urlsafe_b64encode(os.urandom(32)).decode().rstrip('=')
                token = call(exchange_pairing_grant, '/v1/pairing', {}, method='post',
                             body=PairingRequest(grant=envelope['grant'], retry_nonce=nonce)).parsed.access_token
                caps = call(get_capabilities, '/v1/capabilities', {}).parsed
                self.assertEqual(caps.features.to_dict()['providerLibrary'], 'available')
                providers = call(list_library_providers, '/v1/providers', {}).parsed.providers
                self.assertEqual({p.kind.value for p in providers}, {'audiobookshelf', 'emby'})
                for provider in providers:
                    roots = call(list_provider_libraries, '/v1/providers/{providerId}/libraries',
                                 {'path': {'providerId': provider.id}}, provider_id=provider.id).parsed
                    self.assertEqual(len(roots.items), 1)
                    root = roots.items[0].id
                    spec = '/v1/library/items/{itemId}/children'
                    req = {'path': {'itemId': root}}
                    first = call(list_library_children, spec, req, item_id=root)
                    self.assertNotIn(b'fixture.invalid', first.content)
                    self.assertNotIn(b'abs-root', first.content)
                    self.assertNotIn(b'emby-root', first.content)
                    data = first.parsed
                    self.assertTrue(all(row.artwork_id is None for row in data.items))
                    if provider.kind.value == 'emby':
                        self.assertEqual({i.kind.value for i in data.items}, {'song', 'folder'})
                        self.assertIsNone(data.next_cursor)
                        continue
                    self.assertEqual(len(data.items), 32)
                    query = {**req, 'query': {'after': data.next_cursor}}
                    second = call(list_library_children, spec, query, item_id=root, after=data.next_cursor).parsed
                    self.assertEqual(len(second.items), 1)
                    self.assertIsNone(second.next_cursor)
                    self.assertNotIn(second.items[0].id, {i.id for i in data.items})
                    child.stdin.write(b'mutate\n')
                    read_frame(child, b'MUTATED')
                    stale = call(list_library_children, spec, query, item_id=root, after=data.next_cursor)
                    self.assertEqual(stale.status_code, 410)
                child.stdin.write(b'revoke\n')
                read_frame(child, b'REVOKED')
                self.assertEqual(call(list_library_providers, '/v1/providers', {}).status_code, 401)
                child.stdin.write(b'stop\n')
                self.assertEqual(child.wait(timeout=10), 0)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=10)

    def test_compiled_session_create_edit_changes_and_retire(self):
        with subprocess.Popen([compiled_fixture(), 'generated_client_loopback_fixture', '--ignored', '--exact', '--nocapture'],
                              env={**os.environ, 'CASSIST_SYNTHETIC_CLIENT_TEST': '1', 'CASSIST_SYNTHETIC_SESSIONS': '1'},
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0) as child:
            try:
                envelope64, cert64 = read_frame(child, b'FIXTURE ').decode().split(' ')
                envelope, leaf = json.loads(decode(envelope64)), decode(cert64)
                origin = envelope['origin']

                def call(endpoint, method, path, request, *, token=None, **params):
                    return checked_call({'path': path, 'method': method, 'request': request},
                                        endpoint.sync_detailed, AuthenticatedClient if token else Client,
                                        origin=origin, token=token,
                                        verified_transport=FixtureTransport(origin, envelope['spkiSha256'], leaf),
                                        **params)

                nonce = base64.urlsafe_b64encode(os.urandom(32)).decode().rstrip('=')
                paired = call(exchange_pairing_grant, 'post', '/v1/pairing', {},
                              body=PairingRequest(grant=envelope['grant'], retry_nonce=nonce))
                token = paired.parsed.access_token
                caps = call(get_capabilities, 'get', '/v1/capabilities', {}, token=token).parsed
                self.assertEqual(caps.features.to_dict()['queueEditing'], 'available')
                self.assertEqual(caps.features.to_dict()['sessionControl'], 'unsupported')
                target = caps.target_set_ids[0]
                first = str(uuid.uuid4())
                create_args = {'body': CreateSession(target_set_id=target), 'idempotency_key': first,
                               'engine_instance': caps.engine_instance}
                create_request = {'body': {'targetSetId': target},
                                  'headers': {'Idempotency-Key': first, 'Engine-Instance': caps.engine_instance}}
                created = call(create_session, 'post', '/v1/sessions', create_request, token=token, **create_args)
                sid = created.parsed.session_id
                self.assertEqual(call(create_session, 'post', '/v1/sessions', create_request, token=token, **create_args).content,
                                 created.content)
                self.assertEqual(call(list_sessions, 'get', '/v1/sessions', {}, token=token).parsed.session_ids, [sid])
                path = '/v1/sessions/{sessionId}'
                req = {'path': {'sessionId': sid}}
                snapshot = call(get_session, 'get', path, req, token=token, session_id=sid)
                self.assertEqual(snapshot.headers['etag'], created.parsed.revision)
                self.assertEqual(snapshot.parsed.queue, [])
                edit_key = str(uuid.uuid4())
                wire = {'kind': 'enqueue', 'sourceId': 'syntheticSource', 'beforeEntryId': None}
                edit = call(apply_session_command, 'post', path,
                            {**req, 'headers': {'If-Match': snapshot.headers['etag'], 'Idempotency-Key': edit_key}, 'body': wire},
                            token=token, session_id=sid, if_match=snapshot.headers['etag'], idempotency_key=edit_key,
                            body=Enqueue.from_dict(wire))
                old_cursor = snapshot.parsed.cursor
                changes = call(get_session_changes, 'get', f'{path}/changes', {**req, 'query': {'after': old_cursor}},
                               token=token, session_id=sid, after=old_cursor).parsed
                self.assertEqual(changes.next_cursor, edit.parsed.cursor)
                self.assertEqual([event.revision for event in changes.events], [edit.parsed.revision])
                status = call(get_now_playing, 'get', f'{path}/now-playing', req, token=token, session_id=sid).parsed
                self.assertEqual(status.presentation.to_dict(), {'state': 'unknown'})
                self.assertEqual(status.control_revision, edit.parsed.revision)
                retirement = str(uuid.uuid4())
                deleted = call(delete_session, 'delete', path,
                               {**req, 'headers': {'If-Match': edit.parsed.revision, 'Idempotency-Key': retirement}},
                               token=token, session_id=sid, if_match=edit.parsed.revision, idempotency_key=retirement)
                self.assertEqual(deleted.status_code, 204)
                self.assertEqual(call(list_sessions, 'get', '/v1/sessions', {}, token=token).parsed.session_ids, [])
            finally:
                child.kill()

    def test_compiled_service_pair_replay_capabilities_revoke(self):
        child = subprocess.Popen([compiled_fixture(), 'generated_client_loopback_fixture', '--ignored', '--exact', '--nocapture'],
                                 env={**os.environ, 'CASSIST_SYNTHETIC_CLIENT_TEST': '1'},
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0)
        try:
            envelope64, cert64 = read_frame(child, b'FIXTURE ').decode().split(' ')
            envelope = json.loads(decode(envelope64))
            leaf = decode(cert64)
            origin = envelope['origin']
            self.assertEqual(urlsplit(origin).hostname, '127.0.0.1')

            def transport():
                return with_trusted_pairing(envelope, lambda origin, pin: FixtureTransport(origin, pin, leaf))[0]

            pairing_case = {'path': '/v1/pairing', 'method': 'post', 'request': {}}
            capability_case = {'path': '/v1/capabilities', 'method': 'get', 'request': {}}
            nonce = base64.urlsafe_b64encode(os.urandom(32)).decode().rstrip('=')
            request = PairingRequest(grant=envelope['grant'], retry_nonce=nonce)

            def pair(payload):
                return checked_call(pairing_case, exchange_pairing_grant.sync_detailed, Client,
                                    origin=origin, verified_transport=transport(), body=payload)

            first = pair(request)
            replay = pair(request)
            self.assertEqual(first.status_code, 201)
            self.assertEqual(replay.status_code, 201)
            self.assertEqual(first.content, replay.content)
            self.assertEqual(first.parsed.permission.value, 'read')
            token = first.parsed.access_token
            self.assertEqual(pair(PairingRequest(grant=envelope['grant'], retry_nonce='A' * 43)).status_code, 403)

            def capabilities():
                return checked_call(capability_case, get_capabilities.sync_detailed, AuthenticatedClient,
                                    origin=origin, verified_transport=transport(), token=token)

            result = capabilities()
            self.assertEqual(result.status_code, 200)
            instance = json.loads(first.content)['engineInstance']
            self.assertRegex(instance, r'^[A-Za-z0-9_-]{21}[AQgw]$')
            self.assertEqual(instance, first.parsed.engine_instance)
            self.assertEqual(instance, result.parsed.engine_instance)
            self.assertTrue(all(hint == 'unsupported' for hint in result.parsed.features.to_dict().values()))
            child.stdin.write(b'revoke\n')
            read_frame(child, b'REVOKED')
            self.assertEqual(capabilities().status_code, 401)
            self.assertEqual(pair(request).status_code, 403)
            child.stdin.write(b'stop\n')
            self.assertEqual(child.wait(timeout=10), 0)
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)
            child.stdin.close()
            child.stdout.close()
