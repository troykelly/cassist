# SPDX-License-Identifier: Apache-2.0
"""Reference semantic checks; call after schema validation, not in place of it."""
from graphlib import CycleError, TopologicalSorter
from ipaddress import ip_address
import re
from urllib.parse import urlsplit

import idna

DNS_LABEL = r'[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?'
DNS_NAME = rf'{DNS_LABEL}(?:\.{DNS_LABEL})*'


def valid_pairing_origin(origin):
    """Check canonical host semantics after PairingGrantEnvelope schema validation."""
    if '%' in origin:  # Neither raw nor URI-encoded IPv6 zone identifiers are allowed.
        return False
    try:
        parsed = urlsplit(origin)
        host = parsed.hostname
        port = parsed.port
    except ValueError:
        return False
    if not host or port in (0, 443) or len(host) > 253:
        return False
    try:
        addr = ip_address(host)
    except ValueError:
        # Prevent alternate browser interpretations of abbreviated or hexadecimal IPv4.
        last = host.rsplit('.', 1)[-1]
        if not re.fullmatch(DNS_NAME, host) or re.fullmatch(r'(?:[0-9]+|0x[0-9a-f]*)', last):
            return False
        try:
            # IDNA validation applies to each punycode A-label, not ordinary LDH labels
            # such as the legal interior DNS label in 0.example.
            for label in host.split('.'):
                if label.startswith('xn--'):
                    idna.encode(label, strict=True, uts46=False)
        except idna.IDNAError:
            return False
        canonical_host = host
    else:
        if addr.version == 6 and addr.ipv4_mapped is not None:
            return False
        canonical_host = f'[{addr.compressed}]' if addr.version == 6 else str(addr)
    canonical_port = f':{port}' if port else ''
    return origin == f'https://{canonical_host}{canonical_port}'


def distinct(values):
    return len(set(values)) == len(values)


def valid_selection(snapshot):
    entry, generation = snapshot['activeEntryId'], snapshot['contentGeneration']
    return (entry is None and generation is None) if snapshot['commandedState'] == 'stopped' else (
        entry is not None and generation is not None)


def valid_snapshot(snapshot):
    entries = [item['id'] for item in snapshot['queue']]
    return (valid_selection(snapshot) and distinct(entries) and
            (snapshot['activeEntryId'] is None or snapshot['activeEntryId'] in entries))


def valid_observation(snapshot, revision, now_playing, *, tracking_interrupted):
    if not valid_selection(now_playing):
        return False
    if (snapshot['id'], revision) != (now_playing['sessionId'], now_playing['controlRevision']):
        return False
    for field in ['activeEntryId', 'contentGeneration', 'commandedState']:
        if snapshot[field] != now_playing[field]:
            return False
    evidence = now_playing['presentation']
    if evidence['state'] == 'unknown':
        return True
    interval = evidence['programme']
    return (snapshot['contentGeneration'] == evidence['contentGeneration'] and
            valid_frame_interval(interval) and
            (evidence['state'] == 'stale' or
             (not tracking_interrupted and evidence['observationAgeMs'] <= 2000)))


def valid_frame_interval(interval):
    return int(interval['fromFrameInclusive']) < int(interval['throughFrameExclusive'])


def valid_page(after, page):
    cursors = [change['cursor'] for change in page['events']]
    revisions = [change['revision'] for change in page['events']]
    return (distinct(cursors) and distinct(revisions) and after not in cursors and
            page['nextCursor'] == (cursors[-1] if cursors else after) and
            (not page['hasMore'] or len(cursors) == 32))


def graph_result(accepted, revision, edit, if_match):
    """Return only the expected diagnostic; never mutate the accepted graph."""
    if if_match != revision:
        return '/problems/stale_revision'
    nodes = {node['id']: node['kind'] for node in accepted['nodes']}
    inputs = {row['to']: row['fromIds'] for row in edit['inputs']}
    if len(inputs) != len(edit['inputs']) or set(inputs) != set(nodes):
        return '/problems/invalid_graph'
    arity = {'source': (0, 0), 'transform': (1, 1), 'mix': (1, 8), 'output': (1, 1)}
    for node, upstream in inputs.items():
        low, high = arity[nodes[node]]
        if not low <= len(upstream) <= high or not distinct(upstream) or not set(upstream) <= set(nodes):
            return '/problems/invalid_graph'
    try:
        tuple(TopologicalSorter(inputs).static_order())
    except CycleError:
        return '/problems/graph_cycle'
    return None
