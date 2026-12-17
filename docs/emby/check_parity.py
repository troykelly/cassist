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
        'server-identity': 'base-prefix changed-server advertised-addresses', 'user-auth': 'login-token expiry logout auth-wire-disagreement',
    },
    'libraries': {'library-views': 'visible-roots', 'library-items': 'paging changing-catalog latest'},
    'search': {'search-hints': 'search-page'},
    'metadata': {'item-details': 'sparse-dto stale-selection', 'item-artwork': 'missing-art art-boundary'},
    'collections': {'collection-browse': 'boxset-members', 'collection-edit': 'collection-mutation collection-ambiguous'},
    'playback': {'playback-negotiation': 'play-methods no-playable-source get-vs-post', 'media-fetch': 'range-and-hls stream-boundary direct-url-auth',
                 'playback-cleanup': 'cleanup-ownership keepalive'},
    'tracks': {'track-selection': 'track-switch subtitle-delivery audio-subtitle-unsupported'},
    'queues': {'engine-queue': 'queue-mutations queue-advance', 'server-playlist': 'playlist-duplicates playlist-ambiguous playlist-move-identity'},
    'sessions': {'session-start': 'first-playout start-failure', 'session-stop': 'stop-edge-cases stop-failure stop-wire-contract'},
    'progress': {'session-progress': 'progress-clock report-failure seek-event-contract'},
    'resume': {'resume-seek': 'resume-roundtrip resume-conflict', 'watched-state': 'mark-watched'},
    'failures': {'failure-policy': 'failure-mapping partial-failure redaction'},
}
# Exact reviewed method/path pairs. Empty tuples are explicitly engine-only.
ITEMS = 'GET /Users/{UserId}/Items'
DETAILS = 'GET /Users/{UserId}/Items/{Id}'
PLAYBACK_GET = 'GET /Items/{Id}/PlaybackInfo'
PLAYBACK_POST = 'POST /Items/{Id}/PlaybackInfo'
LOGIN = 'POST /Users/AuthenticateByName'
VIEWS = 'GET /Users/{UserId}/Views'
PUBLIC_INFO = 'GET /System/Info/Public'
START = 'POST /Sessions/Playing'
PROGRESS = 'POST /Sessions/Playing/Progress'
STOP = 'POST /Sessions/Playing/Stopped'
MOVE = 'POST /Playlists/{Id}/Items/{ItemId}/Move/{NewIndex}'
ARTWORK = ('GET /Items/{Id}/Images/{Type}', 'GET /Items/{Id}/Images/{Type}/{Index}')
MEDIA = tuple(f'GET /{kind}/{{Id}}/{suffix}' for kind in ('Audio', 'Videos') for suffix in (
    'stream', 'stream.{Container}', 'master.m3u8', 'main.m3u8', 'hls1/{PlaylistId}/{SegmentId}.{SegmentContainer}',
)) + ('GET /Videos/{Id}/hls/{PlaylistId}/{SegmentId}.{SegmentContainer}',)
SUBTITLES = ('GET /Videos/{Id}/{MediaSourceId}/Subtitles/{Index}/Stream.{Format}',
             'GET /Videos/{Id}/{MediaSourceId}/Subtitles/{Index}/{StartPositionTicks}/Stream.{Format}',
             'GET /Videos/{Id}/subtitles.m3u8')
REQUIRED_ROUTES = {
    'server-identity': (PUBLIC_INFO,),
    'user-auth': (LOGIN, 'POST /Sessions/Logout'),
    'library-views': (VIEWS,),
    'library-items': (ITEMS, 'GET /Users/{UserId}/Items/Latest'),
    'search-hints': ('GET /Search/Hints',),
    'item-details': (DETAILS,),
    'item-artwork': ARTWORK,
    'collection-browse': (ITEMS,),
    'collection-edit': ('POST /Collections', 'POST /Collections/{Id}/Items', 'DELETE /Collections/{Id}/Items'),
    'playback-negotiation': (PLAYBACK_GET, PLAYBACK_POST),
    'media-fetch': MEDIA,
    'playback-cleanup': ('POST /Sessions/Playing/Ping', 'DELETE /Videos/ActiveEncodings'),
    'track-selection': (PLAYBACK_POST, *SUBTITLES),
    'engine-queue': (),
    'server-playlist': ('POST /Playlists', 'GET /Playlists/{Id}/Items', 'POST /Playlists/{Id}/Items',
                        'DELETE /Playlists/{Id}/Items', MOVE),
    'session-start': (START,),
    'session-progress': (PROGRESS,),
    'session-stop': (STOP,),
    'resume-seek': ('GET /Users/{UserId}/Items/Resume', DETAILS, PLAYBACK_POST),
    'watched-state': ('POST /Users/{UserId}/PlayedItems/{Id}', 'DELETE /Users/{UserId}/PlayedItems/{Id}'),
    'failure-policy': (),
}
# Published declarations, not a statement that these routes are anonymous on a server.
NO_AUTH_DECLARATION = {PUBLIC_INFO, VIEWS, *ARTWORK, *MEDIA, *SUBTITLES}
REQUEST_MODELS = {LOGIN: 'AuthenticateUserByName', PLAYBACK_POST: 'MediaInfo.PlaybackInfoRequest',
                  START: 'PlaybackStartInfo', PROGRESS: 'PlaybackProgressInfo', STOP: 'PlaybackStopInfo'}
RESULT_MODELS = {
    LOGIN: 'Authentication.AuthenticationResult', PUBLIC_INFO: 'PublicSystemInfo', VIEWS: 'QueryResult_BaseItemDto',
    PLAYBACK_GET: 'MediaInfo.PlaybackInfoResponse', PLAYBACK_POST: 'MediaInfo.PlaybackInfoResponse',
    ITEMS: 'QueryResult_BaseItemDto', 'GET /Users/{UserId}/Items/Resume': 'QueryResult_BaseItemDto',
    'GET /Playlists/{Id}/Items': 'QueryResult_BaseItemDto', 'GET /Search/Hints': 'Search.SearchHintResult',
    DETAILS: 'BaseItemDto', 'GET /Users/{UserId}/Items/Latest': ['BaseItemDto'],
    'POST /Collections': 'Collections.CollectionCreationResult', 'POST /Playlists': 'Playlists.PlaylistCreationResult',
    'POST /Users/{UserId}/PlayedItems/{Id}': 'UserItemDataDto',
    'DELETE /Users/{UserId}/PlayedItems/{Id}': 'UserItemDataDto',
}
PARAMETERS = {LOGIN: {'X-Emby-Authorization': 'header'}, PLAYBACK_GET: {'Id': 'path', 'UserId': 'query'},
              MOVE: {'Id': 'path', 'ItemId': 'path', 'NewIndex': 'path'},
              'DELETE /Playlists/{Id}/Items': {'EntryIds': 'query'}}
PLAY_IDS = 'ItemId MediaSourceId PlaySessionId PositionTicks'
MODEL_FIELDS = {
    'AuthenticateUserByName': ('Username Password Pw', ''),
    'Authentication.AuthenticationResult': ('AccessToken User SessionInfo ServerId', ''),
    'MediaInfo.PlaybackInfoRequest': ('DeviceProfile StartTimeTicks MediaSourceId AudioStreamIndex SubtitleStreamIndex '
                                      'EnableDirectPlay EnableDirectStream EnableTranscoding', ''),
    'MediaInfo.PlaybackInfoResponse': ('MediaSources PlaySessionId ErrorCode', ''),
    'MediaSourceInfo': ('RequiredHttpHeaders TranscodingUrl SupportsDirectPlay SupportsDirectStream SupportsTranscoding',
                        'DirectStreamUrl AddApiKeyToDirectStreamUrl'),
    'PlaybackStartInfo': (f'{PLAY_IDS} PlayMethod IsPaused AudioStreamIndex SubtitleStreamIndex', ''),
    'PlaybackProgressInfo': (f'{PLAY_IDS} PlayMethod IsPaused AudioStreamIndex SubtitleStreamIndex', 'EventName'),
    'PlaybackStopInfo': (f'{PLAY_IDS} Failed NextMediaType', 'PlayMethod IsPaused AudioStreamIndex SubtitleStreamIndex'),
    'UserItemDataDto': ('PlaybackPositionTicks', ''),
}

TICK_FIELDS = {'PlaybackStartInfo': 'PositionTicks', 'PlaybackProgressInfo': 'PositionTicks',
               'PlaybackStopInfo': 'PositionTicks', 'MediaInfo.PlaybackInfoRequest': 'StartTimeTicks',
               'UserItemDataDto': 'PlaybackPositionTicks'}
WIRE_FIELDS = {
    'AuthenticateUserByName': {name: 'string' for name in ('Username', 'Password', 'Pw')},
    'Authentication.AuthenticationResult': {'AccessToken': 'string', 'ServerId': 'string',
                                            'User': 'ref:UserDto', 'SessionInfo': 'ref:Session.SessionInfo'},
    'MediaInfo.PlaybackInfoRequest': {'DeviceProfile': 'ref:Dlna.DeviceProfile', 'MediaSourceId': 'string',
                                      'AudioStreamIndex': 'integer:int32', 'SubtitleStreamIndex': 'integer:int32',
                                      'EnableDirectPlay': 'boolean', 'EnableDirectStream': 'boolean',
                                      'EnableTranscoding': 'boolean'},
    'MediaInfo.PlaybackInfoResponse': {'MediaSources': 'array:MediaSourceInfo', 'ErrorCode': 'string',
                                       'PlaySessionId': 'string'},
    'MediaSourceInfo': {'RequiredHttpHeaders': 'object', 'TranscodingUrl': 'string', 'SupportsDirectPlay': 'boolean',
                        'SupportsDirectStream': 'boolean', 'SupportsTranscoding': 'boolean'},
    'PlaybackStopInfo': {'Failed': 'boolean', 'NextMediaType': 'string'},
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def keys(obj, expected, name):
    require(isinstance(obj, dict) and set(obj) == set(expected.split()), f'{name}: unexpected fields')


def text(value):
    return isinstance(value, str) and bool(value.strip())


PLACEHOLDER = re.compile(r'\b(?:todo|tbd|tbc|fixme|xxx|placeholder|lorem ipsum)\b|\bn\s*/\s*a\b', re.I)


def contract_text(value):
    # Triage obvious scaffold text; human review still judges relevance and truth.
    if not text(value) or PLACEHOLDER.search(value):
        return False
    words = re.findall(r'[^\W\d_]+', value.casefold())
    return len(set(words)) >= 5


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
    domains = {ident: domain for domain, required_rows in REQUIRED.items() for ident in required_rows}
    require(domains.keys() == REQUIRED_ROUTES.keys(), 'internal route and capability floors disagree')
    found = {}
    for row in rows:
        keys(row, 'id domain operations permission request result failure sources status obligations evidence', 'row')
        ident = row['id']
        require(text(ident) and bool(re.fullmatch(r'[a-z][a-z0-9-]+', ident)) and ident not in found,
                'invalid or duplicate capability ID')
        found[ident] = row
        require(ident in domains, f'{ident}: unexpected capability')
        operations = row['operations']
        require(unique_strings(operations), f'{ident}: invalid or duplicate operations')
        require(all(re.fullmatch(r'(GET|POST|DELETE|HEAD|PUT|PATCH) /[A-Za-z0-9_./{}-]+', op)
                    for op in operations), f'{ident}: invalid operation syntax')
        floor = set(REQUIRED_ROUTES[ident])
        require(floor <= set(operations), f'{ident}: missing critical operations')
        require(set(operations) <= floor, f'{ident}: unexpected operations')
        refs = row['sources']
        require(unique_strings(refs) and refs and set(refs) <= {*sources, 'openapi'}, f'{ident}: invalid citations')
        require(bool(operations) == ('openapi' in refs) and set(refs) - {'openapi'}, f'{ident}: missing reference citation')
        for field in ('permission', 'request', 'result', 'failure'):
            require(contract_text(row[field]), f'{ident}: missing or placeholder {field}')
        require(row['status'] == 'not_implemented' and row['evidence'] == [], f'{ident}: unsupported status or evidence')
        obligations = row['obligations']
        require(isinstance(obligations, dict) and obligations and all(
            re.fullmatch(r'[a-z][a-z0-9-]+', key) and contract_text(expected) for key, expected in obligations.items()
        ), f'{ident}: missing or invalid obligations (including placeholder text)')
    for domain, required_rows in REQUIRED.items():
        for ident, obligations in required_rows.items():
            require(ident in found and found[ident]['domain'] == domain, f'{domain}: missing capability {ident}')
            require(set(obligations.split()) <= found[ident]['obligations'].keys(), f'{ident}: missing obligations')


def obj(value, context):
    require(isinstance(value, dict), f'{context}: expected an object')
    return value


def member(container, key, context):
    return obj(container.get(key), f'{context}.{key}')


def json_schema(container, name):
    content = member(container, 'content', name)
    media_type = member(content, 'application/json', name)
    return member(media_type, 'schema', name)


def model_shape(schema, model, context):
    if isinstance(model, list):
        require(schema.get('type') == 'array', f'{context}: expected an array')
        schema = member(schema, 'items', context)
        model = model[0]
    require(schema.get('$ref') == f'#/components/schemas/{model}' and 'type' not in schema,
            f'{context}: expected a reference to {model}')


def check_operation(paths, name):
    method, path = name.split(' ', 1)
    routes = obj(paths.get(path, {}), f'OpenAPI path {path}')
    method = method.lower()
    require(method in routes, f'{name} is absent from the pin')
    op = obj(routes[method], f'OpenAPI operation {name}')
    responses = member(op, 'responses', name)
    public_declaration = name in NO_AUTH_DECLARATION
    auth = 'No authentication required' if public_declaration or name == LOGIN else 'Requires authentication as user'
    description = op.get('description')
    require(op.get('x-RequiredAuthentication') == auth and text(description)
            and description.strip().rsplit('\n---\n', 1)[-1] == auth,
            f'{name}: pinned auth description or extension changed')
    statuses = {'200', '400', '404', '5XX'} | (set() if public_declaration else {'401', '403'})
    require(statuses <= responses.keys(), f'{name}: missing pinned response statuses')
    for status in sorted(statuses):
        member(responses, status, name)
    if public_declaration or name == LOGIN:
        require('security' not in op, f'{name}: pinned auth omission changed')
    else:
        require(op.get('security') == [{'apikeyauth': []}, {'embyauth': []}]
                or op.get('security') == [{'embyauth': []}, {'apikeyauth': []}],
                f'{name}: pinned auth alternatives changed')
    for expected, part in ((REQUEST_MODELS.get(name), 'request'), (RESULT_MODELS.get(name), 'response')):
        if expected:
            data = member(op, 'requestBody', name) if part == 'request' else responses['200']
            if part == 'response':
                require(text(data.get('description')) and 'empty response' not in data['description'].casefold(),
                        f'{name}: missing or empty modeled 200 description')
            context = f'{name}: pinned {part} model changed'
            model_shape(json_schema(data, context), expected, context)
    required_params = PARAMETERS.get(name, {})
    if required_params:
        params = op.get('parameters')
        require(isinstance(params, list), f'{name}: expected parameters list')
        for key, location in required_params.items():
            require(any(isinstance(p, dict) and p.get('name') == key and p.get('in') == location
                        and (name != LOGIN or p.get('required') is True) for p in params),
                    f'{name}: missing pinned {location} parameter {key}')


def check_components(components):
    schemes = member(components, 'securitySchemes', 'OpenAPI components')
    api = member(schemes, 'apikeyauth', 'OpenAPI security schemes')
    user = member(schemes, 'embyauth', 'OpenAPI security schemes')
    require((api.get('type'), api.get('in'), api.get('name')) == ('apiKey', 'query', 'api_key'),
            'pinned API-key scheme changed')
    bearer_format = user.get('bearerFormat')
    require((user.get('type'), user.get('scheme')) == ('http', 'bearer') and text(bearer_format)
            and bearer_format.startswith('Emby ') and 'Token=' in bearer_format, 'pinned user auth scheme changed')
    schemas = member(components, 'schemas', 'OpenAPI components')
    for name, (present, absent) in MODEL_FIELDS.items():
        model = member(schemas, name, 'OpenAPI schemas')
        fields = member(model, 'properties', name)
        require(set(present.split()) <= fields.keys() and not set(absent.split()) & fields.keys(),
                f'{name}: pinned payload fields changed')
        for field in present.split():
            member(fields, field, name)
    for name, field in TICK_FIELDS.items():
        ticks = schemas[name]['properties'][field]
        require((ticks.get('type'), ticks.get('format')) == ('integer', 'int64'), f'{name}.{field}: expected int64')
    for name in ('PlaybackStartInfo', 'PlaybackProgressInfo'):
        methods = schemas[name]['properties']['PlayMethod'].get('enum')
        require(unique_strings(methods) and set(methods) == {'DirectPlay', 'DirectStream', 'Transcode'},
                f'{name}: pinned play methods changed')
    for name, fields in WIRE_FIELDS.items():
        for field, shape in fields.items():
            schema = schemas[name]['properties'][field]
            kind, _, detail = shape.partition(':')
            context = f'{name}.{field}'
            if kind in ('ref', 'array'):
                model_shape(schema, detail if kind == 'ref' else [detail], context)
                referred = member(schemas, detail, 'OpenAPI schemas')
                require(referred.get('type') == 'object' and isinstance(referred.get('properties'), dict)
                        and referred['properties'], f'{context}: expected a defined object model')
            else:
                require(schema.get('type') == kind and (not detail or schema.get('format') == detail),
                        f'{context}: expected {shape}')
    codes = schemas['MediaInfo.PlaybackInfoResponse']['properties']['ErrorCode'].get('enum')
    require(unique_strings(codes) and set(codes) == {'NotAllowed', 'NoCompatibleStream', 'RateLimitExceeded'},
            'MediaInfo.PlaybackInfoResponse.ErrorCode: pinned enum changed')
    for model in sorted({v[0] if isinstance(v, list) else v for v in RESULT_MODELS.values()}):
        schema = member(schemas, model, 'OpenAPI schemas')
        require(schema.get('type') == 'object' and isinstance(schema.get('properties'), dict) and schema['properties'],
                f'{model}: modeled 200 must resolve to a defined object model')


def compare_reference(matrix, raw):
    ref = matrix['reference']
    require(hashlib.sha256(raw).hexdigest() == ref['sha256'], 'public reference bytes have drifted from the pin')
    spec = obj(parse(raw), 'OpenAPI document')
    require(text(spec.get('openapi')) and bool(re.fullmatch(r'3\.0\.[0-9]+', spec['openapi'])),
            'expected OpenAPI 3.0 document')
    require(member(spec, 'info', 'OpenAPI').get('version') == ref['version'], 'public reference version mismatch')
    require('security' not in spec, 'unexpected inherited OpenAPI security declaration')
    paths = member(spec, 'paths', 'OpenAPI')
    # Treat the artifact as data only. Do not inspect its advertised servers,
    # fetch references, or send requests to any API route described here.
    for name in sorted({op for row in matrix['capabilities'] for op in row['operations']}):
        check_operation(paths, name)
    check_components(member(spec, 'components', 'OpenAPI'))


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
    mode = 'with pinned route/metadata comparison' if args.reference_stdin else 'offline'
    print(f'Emby parity: {coverage} documented open gaps, no tested server versions ({mode})')


if __name__ == '__main__':
    main()
