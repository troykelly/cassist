# SPDX-License-Identifier: Apache-2.0
"""Schema plus semantic validation shared by the fixtures and client adapter."""
import json
from pathlib import Path

from jsonschema import Draft202012Validator, ValidationError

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
    else:
        valid = True
    if not valid:
        raise SemanticValidationError(f'{name} violates required semantic constraints')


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
                    raise SemanticValidationError('Response resource ID does not match request')
        if 'Location' in response['headers'] and response['headers']['Location'] != f"/v1/sessions/{body['sessionId']}":
            raise SemanticValidationError('Created session location does not match receipt ID')
