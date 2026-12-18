# SPDX-License-Identifier: Apache-2.0
"""Schema plus semantic validation shared by the fixtures and client adapter."""
import base64
import json
from pathlib import Path
import struct
import zlib

from jsonschema import Draft202012Validator, ValidationError

import facet_rules
from semantic_rules import (distinct, graph_result, valid_frame_interval, valid_page,
                            valid_pairing_origin, valid_snapshot)

HERE = Path(__file__).resolve().parent
SPEC = json.loads((HERE.parent / 'openapi.json').read_text())
COMPONENTS = SPEC['components']


def resolve(node):
    if '$ref' not in node:
        return node
    result = SPEC
    assert node['$ref'].startswith('#/')
    for key in node['$ref'][2:].split('/'):
        result = result[key]
    return result


class SemanticValidationError(ValidationError):
    """The JSON shape is valid, but a required relationship is not."""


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
    elif name == 'LibrarySearchRequest':
        valid = (not any(0xD800 <= ord(char) <= 0xDFFF for char in value['q']) and
                 distinct([scope['providerId'] for scope in value['scopes']]))
    elif name == 'LibraryProviders':
        valid = distinct([provider['id'] for provider in value['providers']])
    elif name == 'LibraryPart':
        valid = value['startMs'] < value['endMs']
    elif name == 'FacetBrowseRequest':
        valid = facet_rules.valid_browse_request(value)
    elif name == 'FacetBrowseOptions':
        valid = facet_rules.valid_options(value)
    else:
        valid = True
    if not valid:
        raise SemanticValidationError(f'{name} violates required semantic constraints')


def check_named(name, value, **context):
    check({'$ref': f'#/components/schemas/{name}'}, value, **context)


def _library_page(rows, cursor, after):
    return distinct([row['id'] for row in rows]) and (cursor is None or (bool(rows) and cursor != after))


def _resume_fits(resume, item):
    return (resume['state'] != 'confirmed' or item['durationMs'] is None or
            resume['positionMs'] < item['durationMs'])


def _check_library_response(case, body, previous_part_page):
    path = case['request'].get('path', {})
    after = case['request'].get('query', {}).get('after')
    if any(body[key] != path[key] for key in ('itemId', 'providerId', 'versionId')
           if key in body and key in path):
        return False
    route = case['path']
    if route == '/v1/library/live-browse':
        request = case['request']['body']
        return (all(body[key] == request[key] for key in ('providerId', 'scopeId')) and
                _library_page(body['items'], body['nextCursor'], request['after']) and
                all(item['id'] != request['scopeId'] and item['kind'] != 'library' for item in body['items']) and
                (request['after'] is None or body['items'] or body['outcome'] == 'observed_tail'))
    elif route.endswith('/search'):
        requested = case['request']['body']['scopes']
        results = body['scopes']
        if len(results) != len(requested):
            return False
        for result, scope in zip(results, requested):
            if any(result[key] != scope[key] for key in ('providerId', 'scopeId')):
                return False
            if result['state'] == 'ok' and (
                    not _library_page(result['items'], result['nextCursor'], scope.get('after')) or
                    any(item['providerId'] != scope['providerId'] for item in result['items'])):
                return False
    elif route.endswith('/continue-listening'):
        items = body['items']
        return (_library_page([row['item'] for row in items], body['nextCursor'], after) and
                all(row['item']['providerId'] == path['providerId'] and _resume_fits(row['resume'], row['item'])
                    for row in items))
    elif route.endswith('/libraries'):
        return (_library_page(body['items'], body['nextCursor'], after) and
                all(item['providerId'] == path['providerId'] and item['kind'] == 'library' for item in body['items']))
    elif route.endswith('/children'):
        return (_library_page(body['items'], body['nextCursor'], after) and
                all(item['id'] != path['itemId'] and item['providerId'] == body['providerId']
                    for item in body['items']))
    elif route.endswith('/versions') or route.endswith('/{versionId}/tracks'):
        return _library_page(body['versions' if route.endswith('/versions') else 'tracks'], body['nextCursor'], after)
    elif route.endswith(('/chapters', '/tracks')):
        parts = body['parts']
        tracks = route.endswith('/tracks')
        duration = body['durationMs']
        if not (_library_page(parts, body['nextCursor'], after) and
                all(part['endMs'] > part['startMs'] for part in parts)):
            return False
        if after is not None:
            if (not previous_part_page or previous_part_page['itemId'] != body['itemId'] or
                    previous_part_page['durationMs'] != duration or
                    previous_part_page['nextCursor'] != after or not previous_part_page['parts'] or not parts):
                return False
            last = previous_part_page['parts'][-1]
            preceding_ids = {part['id'] for part in previous_part_page['parts']}
            if any(part['id'] in preceding_ids for part in parts):
                return False
        else:
            last = {'endMs': 0}
        for current in parts:
            if (current['startMs'] < last['endMs'] or (tracks and current['startMs'] != last['endMs']) or
                    (duration is not None and current['endMs'] > duration)):
                return False
            last = current
        if not tracks:
            return True
        if not parts or duration is None:
            return bool(parts)
        return last['endMs'] == duration if body['nextCursor'] is None else last['endMs'] < duration
    elif route.endswith('/{itemId}'):
        return body['item']['id'] == path['itemId'] and _resume_fits(body['resume'], body['item'])
    return True


def check_artwork(payload, length):
    """Check the bounded PNG envelope; a bounded image decoder is still required."""
    if (len(payload) != length or len(payload) < 45 or len(payload) > 65536 or
            payload[:16] != b'\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR' or
            payload[-12:] != b'\x00\x00\x00\x00IEND\xaeB\x60\x82'):
        raise ValidationError('Invalid artwork envelope')
    width, height, depth, color, compression, filtering, interlacing = struct.unpack('>IIBBBBB', payload[16:29])
    if not (1 <= width <= 256 and 1 <= height <= 256 and depth == 8 and color in (2, 6) and
            compression == filtering == interlacing == 0):
        raise ValidationError('Unsupported artwork encoding or dimensions')
    # Only IHDR, consecutive IDAT, IEND. Reject ancillary data/animation and
    # malformed framing before giving bytes to any platform decoder.
    offset, chunks = 8, 0
    while offset < len(payload):
        if len(payload) - offset < 12:
            raise ValidationError('Truncated artwork chunk')
        size, kind = struct.unpack_from('>I4s', payload, offset)
        end = offset + 12 + size
        if end > len(payload) or zlib.crc32(payload[offset + 4:end - 4]) != int.from_bytes(payload[end - 4:end]):
            raise ValidationError('Invalid artwork chunk')
        if chunks == 0 and kind == b'IHDR' and size == 13:
            pass
        elif chunks > 0 and kind == b'IDAT':
            pass
        elif chunks > 1 and kind == b'IEND' and size == 0 and end == len(payload):
            return
        else:
            raise ValidationError('Unsupported artwork chunk')
        chunks += 1
        offset = end
    raise ValidationError('Missing artwork terminator')


def check_response(case, response, *, previous_part_page=None):
    """Validate the fixture, raw HTTP JSON, or the decoded model, using the same rules."""
    operation = SPEC['paths'][case['path']][case['method']]
    description = resolve(operation['responses'][str(response['status'])])
    if set(response['headers']) != set(description['headers']):
        raise ValidationError('Missing or unexpected contract response headers')
    for name, value in response['headers'].items():
        check(resolve(description['headers'][name])['schema'], value)
    if 'content' not in description:
        if {'body', 'bodyBase64', 'mediaType'} & response.keys():
            raise ValidationError('Response must be bodyless')
        return
    if 'image/png' in description['content']:
        if response.get('mediaType') != 'image/png' or 'body' in response:
            raise ValidationError('Incorrect artwork media type')
        payload = response['bodyBytes'] if 'bodyBytes' in response else base64.b64decode(
            response['bodyBase64'], validate=True)
        check_artwork(payload, response['headers']['Content-Length'])
        return
    mime = 'application/problem+json' if response['status'] >= 400 else 'application/json'
    if response['mediaType'] != mime:
        raise ValidationError('Incorrect response media type')
    body = response['body']
    check(description['content'][mime]['schema'], body,
          after=case['request'].get('query', {}).get('after'))
    if response['status'] < 300:
        if not facet_rules.valid_response(case, body):
            raise SemanticValidationError('Facet response violates scope, page or coverage rules')
        if (case['path'].startswith(('/v1/providers', '/v1/library')) and
                not _check_library_response(case, body, previous_part_page)):
            raise SemanticValidationError('Library response does not match request or bounded page rules')
        path = case['request'].get('path', {})
        for parameter, fields in [('sessionId', ('sessionId', 'id')), ('graphId', ('graphId', 'id'))]:
            for field in fields:
                if parameter in path and field in body and path[parameter] != body[field]:
                    raise SemanticValidationError('Response resource ID does not match request')
        if 'Location' in response['headers'] and response['headers']['Location'] != f"/v1/sessions/{body['sessionId']}":
            raise SemanticValidationError('Created session location does not match receipt ID')
