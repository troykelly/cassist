# SPDX-License-Identifier: Apache-2.0
"""The reference for reading lists and changes of the router API. It is made to be read, not to be fast.

Every client does the same in its own language, and runs `sequences` of examples.json in its tests.
"""

LISTS = ('inputs', 'buses', 'outputs', 'groups', 'routes')
SOUND = {'media': ['audio'], 'channels': 2}
# What a field means that is missing in a whole entry. A field that is not here and can be null is null.
USUAL = {
    'inputs': {**SOUND, 'created': False, 'createdBy': None, 'removable': False, 'temporary': False, 'notOnDisk': False, 'reason': None, 'forMs': None,
               'waitsFor': None, 'startsInMs': None,
               'can': [], 'whenUnheard': None, 'pausedByStop': None, 'lead': None, 'duck': None, 'player': None},
    'buses': {**SOUND, 'createdBy': None, 'reason': None},
    'outputs': {**SOUND, 'available': True, 'reason': None, 'listeners': None, 'members': None, 'volume': None, 'volumeUnread': False, 'can': [], 'delayMs': None,
                'sync': None, 'syncInSeconds': None, 'exactSync': None, 'stillHeard': None, 'correctionMs': 0, 'correctionRange': None},
    'groups': {'outputs': [], 'together': False, 'volume': None, 'createdBy': None},
    'routes': {**SOUND, 'gain': 0, 'mute': False, 'fade': None, 'reason': None, 'notOnDisk': False},
}
del USUAL['routes']['channels']  # A route has none.
PLAYER = {'track': None, 'queue': None, 'tags': None, 'preparing': None, 'skipped': None, 'sleep': None}
# Objects inside an entry always come whole.
INSIDE = {
    'stillHeard': {'ms': None},
    'fade': {'to': None},
    'health': {'forMs': None, 'message': None},
    'track': {'partOf': None, 'positionMs': 0, 'sampleAgeMs': 0, 'durationMs': None, 'skip': 'track', 'skipSeconds': 30, 'keepsPlace': False, 'canGoBack': False, 'placeBefore': None},
    'queue': {'truncated': False, 'item': None, 'revision': None},
    'modes': {'shuffle': False, 'applies': False},
    'tags': {'title': None, 'artist': None, 'album': None},
    'preparing': {'percent': None, 'error': None, 'heldBy': None},
}


class Again(Exception):
    """The message does not fit. The client begins its watch again, at most once in 5 seconds."""


def filled(name, value):
    return {**INSIDE[name], **value} if name in INSIDE and value is not None else value


def player(value, old=None):
    if value is None:
        return None
    return {**(old or PLAYER), **{name: filled(name, one) for name, one in value.items()}}


def whole(kind, entry):
    """An entry with every field."""
    if kind in ('inputs', 'outputs') and 'state' not in entry.get('health', {}):
        raise Again  # How healthy it is, is always said: its absence never means that all is well.
    result = {**USUAL[kind], **{name: filled(name, one) for name, one in entry.items() if name != 'whole'}}
    if result.get('player') is not None:
        result['player'] = player(entry['player'])
    return result


def merged(entry, change):
    """An entry after a change. The change has the real values."""
    result = {**entry, **{name: filled(name, one) for name, one in change.items()}}
    if change.get('player') is not None:
        result['player'] = player(change['player'], entry['player'])
    # An age counts from the message: without its field it is no longer known, not as before.
    if ('state' in change or 'reason' in change) and 'forMs' in entry and 'forMs' not in change:
        result['forMs'] = None
    if 'state' in change and 'waitsFor' in entry:  # Both belong to `starting`.
        result.update({'waitsFor': change.get('waitsFor'), 'startsInMs': change.get('startsInMs')})
    if 'sync' in change and 'syncInSeconds' not in change:
        result['syncInSeconds'] = None
    return result


class Reader:
    """What one client knows."""

    def __init__(self):
        self.forget()

    def forget(self):
        self.lists = {kind: {} for kind in LISTS}
        self.at = None  # The last message: the next one must begin there.
        self.safe = None  # The last one without `more`: from here a client can go on after a break.
        self.sequence = None  # Of the last message of a watch.

    def begin(self, body):
        """The answer of `watch`. The request had `at: self.safe`, if there is one."""
        if body.get('resumed'):
            self.at = self.safe  # Parts of a message that never ended do not count.
        else:
            self.forget()
        self.take(body, first=not body.get('resumed'))

    def take(self, body, first=False):
        """The answer of `watch`, a `watchEvent`, or an answer of `changes`."""
        if body.get('resync'):
            raise Again
        if not first and body.get('from', body['at'] if len(body) == 1 else None) != self.at:
            raise Again  # Something is missing.
        if not first and not body.get('resumed') and self.sequence is not None and body.get('sequence', self.sequence + 1) != self.sequence + 1:
            raise Again  # A part of a split message is missing: all its parts have the same `at`.
        new = {kind: dict(known) for kind, known in self.lists.items()}
        for kind, ids in body.get('removed', {}).items():
            for id in ids:
                new[kind].pop(id, None)
        for kind, entries in body.get('changed', {}).items():
            for entry in entries:
                id = entry['id']
                if entry.get('whole'):
                    new[kind][id] = whole(kind, entry)
                elif id in new[kind]:
                    new[kind][id] = merged(new[kind][id], entry)
                else:
                    raise Again
        # Only a message that fits completely changes anything.
        self.lists, self.at, self.sequence = new, body['at'], body.get('sequence')
        if not body.get('more'):
            self.safe = body['at']

    def state(self, body):
        """One page of `state`. Call forget() before the first one."""
        for kind in LISTS:
            for entry in body.get(kind, []):
                self.lists[kind][entry['id']] = whole(kind, entry)
        self.at = body['at']
        if not body.get('nextCursor'):
            self.safe = body['at']
