#!/usr/bin/env python3
"""Check issue #23 coverage offline, optionally comparing pinned public OpenAPI bytes."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import sys
from urllib.parse import urlsplit

MATRIX = Path(__file__).with_name('parity.json')
TRUSTED_DOC_HOSTS = {'swagger.emby.media', 'dev.emby.media', 'emby.media'}

# Independent floor for issue #23. Deleting an entire matrix row or one of its
# critical behaviors must require a conscious scope decision in this checklist.
REQUIRED = {
    'authentication': {
        'server-identity': 'base-prefix changed-server', 'user-auth': 'login-token expiry logout',
    },
    'libraries': {'library-views': 'visible-roots', 'library-items': 'paging changing-catalog latest'},
    'search': {'search-hints': 'search-page'},
    'metadata': {'item-details': 'sparse-dto stale-selection', 'item-artwork': 'missing-art art-boundary'},
    'collections': {'collection-browse': 'boxset-members', 'collection-edit': 'collection-mutation collection-ambiguous'},
    'playback': {'playback-negotiation': 'play-methods no-playable-source', 'media-fetch': 'range-and-hls stream-boundary',
                 'playback-cleanup': 'cleanup-ownership keepalive'},
    'tracks': {'track-selection': 'track-switch subtitle-delivery'},
    'queues': {'engine-queue': 'queue-mutations queue-advance', 'server-playlist': 'playlist-duplicates playlist-ambiguous'},
    'sessions': {'session-start': 'first-playout start-failure', 'session-stop': 'stop-edge-cases stop-failure'},
    'progress': {'session-progress': 'progress-clock report-failure'},
    'resume': {'resume-seek': 'resume-roundtrip resume-conflict', 'watched-state': 'mark-watched'},
    'failures': {'failure-policy': 'failure-mapping partial-failure redaction'},
}
NO_ROUTE = {'engine-queue', 'failure-policy'}
# Hold critical method/path distinctions even when the verifier runs offline.
REQUIRED_ROUTES = {
    'user-auth': {'POST /Users/AuthenticateByName', 'POST /Sessions/Logout'},
    'collection-edit': {'POST /Collections', 'POST /Collections/{Id}/Items', 'DELETE /Collections/{Id}/Items'},
    'playback-negotiation': {'POST /Items/{Id}/PlaybackInfo'},
    'server-playlist': {'POST /Playlists', 'GET /Playlists/{Id}/Items', 'POST /Playlists/{Id}/Items',
                        'DELETE /Playlists/{Id}/Items', 'POST /Playlists/{Id}/Items/{ItemId}/Move/{NewIndex}'},
    'session-start': {'POST /Sessions/Playing'},
    'session-progress': {'POST /Sessions/Playing/Progress'},
    'session-stop': {'POST /Sessions/Playing/Stopped'},
    'resume-seek': {'GET /Users/{UserId}/Items/Resume', 'GET /Users/{UserId}/Items/{Id}',
                    'POST /Items/{Id}/PlaybackInfo'},
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def keys(obj, expected, name):
    require(isinstance(obj, dict) and set(obj) == set(expected.split()), f'{name}: unexpected fields')


def text(value):
    return isinstance(value, str) and bool(value.strip())


def version(value):
    return isinstance(value, str) and bool(re.fullmatch(r'[0-9]+(?:\.[0-9]+){3}', value))


def doc_url(value):
    require(text(value), 'documentation URL must be nonempty')
    url = urlsplit(value)
    require(url.scheme == 'https' and url.netloc in TRUSTED_DOC_HOSTS and not url.query,
            'documentation sources must be official public HTTPS URLs')


def unique_strings(value):
    return (isinstance(value, list) and all(text(item) for item in value)
            and len(value) == len(set(value)))


def reject_duplicate_keys(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, f'duplicate JSON key: {key}')
        result[key] = value
    return result


def parse(raw):
    return json.loads(raw, object_pairs_hook=reject_duplicate_keys)


def validate(matrix):
    keys(matrix, 'schema_version scope reference conformance_target sources capabilities', 'matrix')
    require(type(matrix['schema_version']) is int and matrix['schema_version'] == 1 and text(matrix['scope']),
            'invalid schema version or scope')
    ref = matrix['reference']
    keys(ref, 'url version sha256', 'public reference')
    require(ref['url'] == 'https://swagger.emby.media/openapi.json' and version(ref['version']),
            'invalid public reference URL/version')
    require(text(ref['sha256']) and bool(re.fullmatch(r'[0-9a-f]{64}', ref['sha256'])), 'invalid reference digest')
    target = matrix['conformance_target']
    keys(target, 'version release tested_versions', 'conformance target')
    require(version(target['version']) and target['release'] ==
            f"https://github.com/MediaBrowser/Emby.Releases/releases/tag/{target['version']}",
            'invalid conformance target version/release')
    require(target['tested_versions'] == [], 'this slice has no server conformance evidence')
    sources = matrix['sources']
    require(isinstance(sources, dict) and {'reference', 'auth', 'views', 'playback-info', 'check-ins', 'terms',
                                          'software-license'} <= sources.keys(), 'missing source citations')
    for url in sources.values():
        doc_url(url)
    require('openapi' not in sources, 'openapi is reserved for the pinned reference')
    rows = matrix['capabilities']
    require(isinstance(rows, list), 'capabilities must be a list')
    found = {}
    for row in rows:
        keys(row, 'id domain operations permission request result failure sources status obligations evidence', 'row')
        ident = row['id']
        require(text(ident) and bool(re.fullmatch(r'[a-z][a-z0-9-]+', ident)) and ident not in found,
                'invalid or duplicate capability ID')
        found[ident] = row
        require(text(row['domain']) and row['domain'] in REQUIRED, f'{ident}: unknown domain')
        operations = row['operations']
        require(unique_strings(operations), f'{ident}: invalid or duplicate operations')
        require(all(re.fullmatch(r'(GET|POST|DELETE|HEAD|PUT|PATCH) /[A-Za-z0-9_./{}-]+', op)
                    for op in operations), f'{ident}: invalid operation syntax')
        require(bool(operations) == (ident not in NO_ROUTE), f'{ident}: missing or unexpected operations')
        require(REQUIRED_ROUTES.get(ident, set()) <= set(operations), f'{ident}: missing critical operations')
        refs = row['sources']
        require(unique_strings(refs) and refs and set(refs) <= {*sources, 'openapi'}, f'{ident}: invalid citations')
        require(bool(operations) == ('openapi' in refs) and set(refs) - {'openapi'}, f'{ident}: missing reference citation')
        for field in ('permission', 'request', 'result', 'failure'):
            require(text(row[field]), f'{ident}: missing {field}')
        require(row['status'] == 'not_implemented' and row['evidence'] == [], f'{ident}: unsupported status or evidence')
        obligations = row['obligations']
        require(isinstance(obligations, dict) and obligations and all(
            re.fullmatch(r'[a-z][a-z0-9-]+', key) and text(expected) for key, expected in obligations.items()
        ), f'{ident}: missing or invalid obligations')
    for domain, required_rows in REQUIRED.items():
        for ident, obligations in required_rows.items():
            require(ident in found and found[ident]['domain'] == domain, f'{domain}: missing capability {ident}')
            require(set(obligations.split()) <= found[ident]['obligations'].keys(), f'{ident}: missing obligations')


def compare_reference(matrix, raw):
    ref = matrix['reference']
    require(hashlib.sha256(raw).hexdigest() == ref['sha256'], 'public reference bytes have drifted from the pin')
    spec = parse(raw)
    require(spec['info']['version'] == ref['version'], 'public reference version mismatch')
    for row in matrix['capabilities']:
        for operation in row['operations']:
            method, path = operation.split(' ', 1)
            require(method.lower() in spec['paths'].get(path, {}), f"{row['id']}: {operation} is absent from the pin")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--reference-stdin', action='store_true', help='read pinned OpenAPI bytes on stdin')
    args = parser.parse_args()
    try:
        matrix = parse(MATRIX.read_bytes())
        validate(matrix)
        if args.reference_stdin:
            compare_reference(matrix, sys.stdin.buffer.read())
    except (ValueError, OSError, KeyError, TypeError) as error:
        parser.exit(1, f'Emby parity check: {error}\n')
    coverage = len(matrix['capabilities'])
    mode = 'with pinned route comparison' if args.reference_stdin else 'offline'
    print(f'Emby parity: {coverage} documented open gaps, no tested server versions ({mode})')


if __name__ == '__main__':
    main()
