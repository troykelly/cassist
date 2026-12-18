# SPDX-License-Identifier: Apache-2.0
"""Cross-field rules for the authenticated facet routes."""
from semantic_rules import distinct

OPTIONS = '/v1/library/items/{itemId}/browse-options'
BROWSE = '/v1/library/browse'
VALUES = '/v1/library/facet-values'
SCOPE = ('scopeId', 'providerId', 'mediaKind')


def valid_browse_request(value):
    sort = value['sort']
    if sort['key'] == 'provider_default' and sort['direction'] != 'asc':
        return False
    return (value['jump'] is None or
            (value['filter'] is None and sort == {'key': 'title', 'direction': 'asc'}))


def _capability(value, *, allow_inexact=False):
    if value['state'] == 'available':
        return allow_inexact or value['basis'] is not None
    return value['basis'] is None


def _options(value):
    sorts, facets = value['sorts'], value['facets']
    if not (_capability(value['browse'], allow_inexact=True) and distinct([s['key'] for s in sorts]) and
            distinct([f['kind'] for f in facets])):
        return False
    for sort in sorts:
        if (not _capability(sort, allow_inexact=sort['key'] == 'provider_default') or
                bool(sort['directions']) != (sort['state'] == 'available') or
                (sort['key'] == 'provider_default' and 'desc' in sort['directions'])):
            return False
    for facet in facets:
        if not (_capability(facet['values'], allow_inexact=True) and _capability(facet['apply'])):
            return False
        if facet['apply']['state'] == 'available' and facet['values']['state'] != 'available':
            return False
    return (value['browse']['state'] == 'available' or
            (all(s['state'] != 'available' for s in sorts) and
             all(f['apply']['state'] != 'available' for f in facets)))


def valid_options(value):
    return _options(value)


def valid_response(case, body):
    route, request = case['path'], case['request']
    if route == OPTIONS:
        return (body['scopeId'] == request['path']['itemId'] and
                body['mediaKind'] == request['query']['mediaKind'])
    if route not in (BROWSE, VALUES):
        return True
    criteria = request['body']
    if any(body[key] != criteria[key] for key in SCOPE):
        return False
    values = route == VALUES
    if values:
        if body['facet'] != criteria['facet']:
            return False
        rows = body['values']
        if sum(row['kind'] == 'missing' for row in rows) > 1:
            return False
        if criteria['facet'] not in ('year', 'decade') and any(row['kind'] == 'missing' for row in rows):
            return False
        if criteria['facet'] == 'title_initial' and any(row['count'] is not None for row in rows):
            return False  # A jump threshold is not a filter bucket.
    else:
        rows = body['items']
        if any((row['providerId'], row['kind']) != (criteria['providerId'], criteria['mediaKind']) for row in rows):
            return False
    if not distinct([row['id'] for row in rows]):
        return False
    cursor, after, total = body['nextCursor'], criteria['after'], body['total']
    if body['coverage'] != 'complete':
        if not values and (criteria['filter'] is not None or criteria['jump'] is not None or
                           criteria['sort']['key'] != 'provider_default'):
            return False  # Exact selectors and global ordering require proven coverage.
        return (body['basis'] is None and total is None and cursor is None and after is None and
                (not values or all(row['count'] is None for row in rows)))
    if (body['basis'] is None or (cursor is not None and (not rows or cursor == after)) or
            (after is not None and not rows)):
        return False
    if total is None:
        return True
    # A total describes the whole query or facet domain, not just this page.
    minimum = len(rows) + int(after is not None) + int(cursor is not None)
    return total >= minimum and (after is not None or cursor is not None or total == len(rows))
