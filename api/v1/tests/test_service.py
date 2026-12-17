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
from pathlib import Path
from urllib.parse import urlsplit

import httpx
from cassist_local_client import AuthenticatedClient, Client
from cassist_local_client.api.default import exchange_pairing_grant, get_capabilities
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
            self.assertEqual(first.content, replay.content)
            self.assertEqual(first.parsed.permission.value, 'read')
            token = first.parsed.access_token
            self.assertEqual(pair(PairingRequest(grant=envelope['grant'], retry_nonce='A' * 43)).status_code, 403)

            def capabilities():
                return checked_call(capability_case, get_capabilities.sync_detailed, AuthenticatedClient,
                                    origin=origin, verified_transport=transport(), token=token)

            result = capabilities()
            self.assertEqual(result.status_code, 200)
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
