# SPDX-License-Identifier: Apache-2.0
"""Reference synchronous adapter around a generated client's HTTPX transport.

Use an independently authenticated TLS transport. This adapter does not establish
TLS trust, implement retries, or decide whether a server reports truthful evidence.
"""
import json
from io import BytesIO
import re

import httpx
from jsonschema import ValidationError

from contract_validation import SPEC, check, check_named, check_response, resolve
from semantic_rules import valid_pairing_origin


def _unique_members(pairs):
    result = {}
    for name, value in pairs:
        if name in result:
            raise ValidationError('Duplicate JSON member')
        result[name] = value
    return result


def _invalid_constant(_value):
    raise ValidationError('Non-JSON number')


def _json_body(content):
    try:
        return json.loads(content.decode('utf-8'), object_pairs_hook=_unique_members,
                          parse_constant=_invalid_constant)
    except (ValueError, RecursionError) as error:
        raise ValidationError('Invalid UTF-8 JSON') from error


def _wire_value(case, status, headers, content):
    operation = SPEC['paths'][case['path']][case['method']]
    definition = operation['responses'].get(str(status))
    if definition is None:
        raise ValidationError('Undeclared HTTP response status')
    definition = resolve(definition)
    value = {'status': status, 'headers': {}}
    for name, header in definition['headers'].items():
        entries = headers.get_list(name)
        if len(entries) != 1:
            raise ValidationError('Missing or repeated contract response header')
        field = entries[0]
        schema = resolve(resolve(header)['schema'])
        if schema.get('type') == 'integer':
            if not re.fullmatch(r'[1-9][0-9]{0,4}', field):
                raise ValidationError('Invalid integer response header')
            field = int(field)
        value['headers'][name] = field
    if 'content' in definition:
        value['mediaType'] = headers.get('Content-Type')
        if 'image/png' in definition['content']:
            value['bodyBytes'] = content
        else:
            value['body'] = _json_body(content)
    elif content:
        raise ValidationError('Unexpected response body')
    return value


class CheckedTransport(httpx.BaseTransport):
    """Validate a single operation's raw response before generated code decodes it."""

    def __init__(self, case, origin, inner, *, token, previous_part_page=None):
        if not valid_pairing_origin(origin):
            raise ValidationError('Invalid trusted HTTPS origin')
        self.case = case
        self.origin = httpx.URL(origin)
        self.inner = inner
        self.authorization = [] if token is None else [f'Bearer {token}']
        self.previous_part_page = previous_part_page

    def handle_request(self, request):
        path = self.case['path'].format(**self.case['request'].get('path', {}))
        query = self.case['request'].get('query', {})
        origin = (request.url.scheme, request.url.host, request.url.port)
        expected = (self.origin.scheme, self.origin.host, self.origin.port)
        if (origin != expected or request.url.userinfo or request.method != self.case['method'].upper()
                or request.url.path != path or sorted(request.url.params.multi_items()) != sorted(query.items())):
            raise ValidationError('Request does not match checked operation or trusted origin')
        operation = SPEC['paths'][self.case['path']][self.case['method']]
        if request.headers.get_list('Authorization') != self.authorization:
            raise ValidationError('Authorization does not match checked request')
        expected_headers = {name.lower(): value for name, value in self.case['request'].get('headers', {}).items()}
        operation_headers = set()
        for parameter in map(resolve, operation.get('parameters', [])):
            key, location = parameter['name'], parameter['in']
            if location == 'header':
                lower_key = key.lower()
                operation_headers.add(lower_key)
                values = request.headers.get_list(key)
                bound = [expected_headers[lower_key]] if lower_key in expected_headers else []
                if values != bound:
                    raise ValidationError(f'{key} does not match checked request')
            else:
                fields = self.case['request'].get(location, {})
                values = [fields[key]] if key in fields else []
            if len(values) > 1 or (not values and parameter['required']):
                raise ValidationError('Missing or multiple request parameter values')
            if values:
                check(parameter['schema'], values[0])
        write_headers = {'if-match', 'engine-instance', 'idempotency-key'}
        if (set(expected_headers) - operation_headers or
                any(request.headers.get_list(name) for name in write_headers - operation_headers)):
            raise ValidationError('Unexpected contract request header')
        if 'requestBody' in operation:
            limit = 24576 if operation['operationId'] == 'replaceGraphInputs' else 4096
            if request.headers.get('Content-Type') != 'application/json' or len(request.content) > limit:
                raise ValidationError('Incorrect media type or oversized request')
            body = _json_body(request.content)
            check(operation['requestBody']['content']['application/json']['schema'], body)
            if (operation['operationId'] in ('searchLibrary', 'browseLibraryFacet', 'listLibraryFacetValues',
                                             'liveBrowseLibrary') and
                    body != self.case['request']['body']):
                raise ValidationError('Library read does not match checked query or scope')
        elif request.content:
            raise ValidationError('Unexpected request body')
        with_response = self.inner.handle_request(request)
        try:
            with_response.request = request
            # Read at most the wire budget plus one bounded chunk from HTTPX. Do not
            # decompress response bytes before enforcing that budget.
            codings = with_response.headers.get_list('Content-Encoding')
            if codings not in ([], ['identity']):
                raise ValidationError('Non-identity response coding')
            if with_response.is_stream_consumed:
                content = with_response.content  # In-memory transports can pre-buffer.
            else:
                buffer = bytearray()
                for chunk in with_response.iter_raw(chunk_size=8192):
                    if len(buffer) + len(chunk) > 65536:
                        raise ValidationError('Response exceeds wire budget')
                    buffer.extend(chunk)
                content = bytes(buffer)
            if len(content) > 65536:
                raise ValidationError('Response exceeds wire budget')
            check_response(self.case, _wire_value(self.case, with_response.status_code,
                                                  with_response.headers, content),
                           previous_part_page=self.previous_part_page)
            return httpx.Response(with_response.status_code, headers=with_response.headers, content=content)
        finally:
            with_response.close()

    def close(self):
        self.inner.close()


def checked_call(case, generated_detailed, client_type, *, origin, verified_transport, token=None,
                 previous_part_page=None, **kwargs):
    """Use checked transport and return only a validated generated result."""
    transport = CheckedTransport(case, origin, verified_transport, token=token,
                                 previous_part_page=previous_part_page)
    options = {'base_url': origin, 'follow_redirects': False, 'raise_on_unexpected_status': True,
               'headers': {'Accept-Encoding': 'identity'},
               'httpx_args': {'transport': transport, 'trust_env': False}}
    pairing = case['path'] == '/v1/pairing'
    if pairing != (token is None):
        raise ValidationError('Bearer is required only for non-pairing requests')
    if token is not None:
        check_named('Secret', token)
        options['token'] = token
    with client_type(**options) as client:
        response = generated_detailed(client=client, **kwargs)
    value = _wire_value(case, response.status_code, response.headers, response.content)
    if 'body' in value:
        if response.parsed is None:
            raise ValidationError('Generated model did not decode the response')
        value['body'] = response.parsed.to_dict()
    elif 'bodyBytes' in value:
        payload = getattr(response.parsed, 'payload', None)
        if not isinstance(payload, BytesIO) or payload.getvalue() != value['bodyBytes']:
            raise ValidationError('Generated artwork differs from checked bytes')
    elif response.parsed is not None:
        raise ValidationError('Generated model decoded a bodyless response')
    check_response(case, value, previous_part_page=previous_part_page)
    return response


def with_trusted_pairing(envelope, verified_connect):
    """Validate the handoff before a caller can start TLS or disclose the grant.

    Call only with an authenticated out-of-band envelope. verified_connect must
    verify TLS origin/SAN, possession and the out-of-band SPKI pin before sending
    anything sensitive. The dates of the certificate do not count for who has the pin.
    It receives only the origin and pin, not the grant.
    Return the verified connection and the grant separately for the exchange.
    """
    check_named('PairingGrantEnvelope', envelope)
    return verified_connect(envelope['origin'], envelope['spkiSha256']), envelope['grant']
