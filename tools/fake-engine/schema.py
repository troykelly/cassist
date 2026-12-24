# SPDX-License-Identifier: Apache-2.0
"""The part of JSON Schema that api/router/operations.json uses. For the fake engine only."""
import re

TYPES = {'object': dict, 'array': list, 'string': str, 'boolean': bool, 'null': type(None)}


def same(a, b):
    return type(a) is type(b) and a == b


def problem(schema, value, defs, path=''):
    """None, or (code, path) of the first fault."""
    if '$ref' in schema:
        return problem(defs[schema['$ref'].removeprefix('#/defs/')], value, defs, path)
    bad = ('invalid_request', path)
    kind = schema.get('type')
    if kind == 'integer':
        if type(value) is not int:
            return bad
    elif kind and type(value) is not TYPES[kind]:
        return bad
    if 'const' in schema and not same(value, schema['const']) or 'enum' in schema and not any(same(value, one) for one in schema['enum']):
        return bad
    if type(value) is int and not schema.get('minimum', value) <= value <= schema.get('maximum', value):
        return bad
    if isinstance(value, str) and not (schema.get('minLength', 0) <= len(value) <= schema.get('maxLength', len(value))
                                       and re.search(schema.get('pattern', ''), value)):
        return bad
    if isinstance(value, list):
        if not schema.get('minItems', 0) <= len(value) <= schema.get('maxItems', len(value)) or (
                schema.get('uniqueItems') and len({repr(one) for one in value}) != len(value)):
            return bad
        for place, one in enumerate(value):
            if fault := problem(schema.get('items') or {}, one, defs, f'{path}[{place}]'):
                return fault
    if isinstance(value, dict):
        known = schema.get('properties', {})
        for name, one in value.items():
            here = f'{path}.{name}'.lstrip('.')
            more = schema.get('additionalProperties', True)
            if name in known:
                fault = problem(known[name], one, defs, here)
            elif more is False:
                return 'unknown_field', here
            else:
                fault = problem(more, one, defs, here) if isinstance(more, dict) else None
            if fault:
                return fault
        for name in schema.get('required', []):
            if name not in value:
                return 'invalid_request', f'{path}.{name}'.lstrip('.')
        for name, others in schema.get('dependentRequired', {}).items():
            if name in value and any(one not in value for one in others):
                return bad
        if len(value) < schema.get('minProperties', 0):
            return bad
    if 'if' in schema:
        branch = 'else' if problem(schema['if'], value, defs, path) else 'then'
        if fault := problem(schema.get(branch, {}), value, defs, path):
            return fault
    if 'not' in schema and not problem(schema['not'], value, defs, path):
        return bad
    for one in schema.get('allOf', []):
        if fault := problem(one, value, defs, path):
            return fault
    if 'anyOf' in schema and all(problem(one, value, defs, path) for one in schema['anyOf']):
        return bad
    if 'oneOf' in schema:
        faults = [problem(one, value, defs, path) for one in schema['oneOf']]
        if faults.count(None) != 1:
            # Say what is wrong with the form that was meant.
            meant = [fault for one, fault in zip(schema['oneOf'], faults) if fault and isinstance(value, dict)
                     and 'const' in one.get('properties', {}).get('kind', {}) and one['properties']['kind']['const'] == value.get('kind')]
            return meant[0] if meant else bad
    return None
