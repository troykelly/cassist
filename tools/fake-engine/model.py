# SPDX-License-Identifier: Apache-2.0
"""A made-up engine for the router API: it keeps the rules of api/router/README.md, and plays nothing.

It is for tests of clients. It says nothing about the real engine: no sound, no timing, no protocol.
"""
import copy
import json
import math
import secrets
import threading
import time
import unicodedata
from pathlib import Path

import schema

API = json.loads((Path(__file__).parents[2] / 'api/router/operations.json').read_text())
LISTS = ('inputs', 'buses', 'outputs', 'groups', 'routes')
OK = {'state': 'ok', 'forMs': None, 'message': None}
UNKNOWN = {'state': 'unknown', 'forMs': None, 'message': None}
LIBRARY = {'root': (None, [('tide', 'folder', 'Early tide'), ('night', 'folder', 'Night signals')]),
           'tide': ('Early tide', [('t1', 'track', '1 Morning light'), ('t2', 'track', '2 Harbor notes'), ('t3', 'track', '3 Quiet orbit')]),
           'night': ('Night signals', [('n1', 'track', '1 First signal'), ('n2', 'track', '2 Slow lights')])}
LENGTH_MS = 180_000
KEEP_SECONDS = 600
PAGE, PAGE_SECONDS = 48 * 1024, 30
RIGHTS = ('view', 'control', 'setup')


class Refused(Exception):
    def __init__(self, code, field=None, id=None, current=None):
        super().__init__(code)
        self.code, self.field, self.id, self.current, self.change = code, field, id, current, None

    def answer(self):
        texts = API['errors'][self.code]
        return {'code': self.code, 'message': texts['message'], 'next': texts['next'], 'change': self.change, 'field': self.field, 'id': self.id, 'current': self.current,
                'retryAfterMs': 1000 if self.code in ('rate_limited', 'unavailable') else None}


def world(name):
    """Outputs of a made-up home, as (id, name, kind, volume, available)."""
    rooms = [('out-kitchen', 'Synthetic kitchen', 'cast_device', 40, True), ('out-living', 'Synthetic living room', 'cast_device', 25, True),
             ('out-bath', 'Synthetic bath', 'cast_device', None, False), ('out-garden', 'Synthetic garden', 'cast_device', 60, True),
             ('out-studio', 'Synthetic network stream', 'multicast', None, True)]
    if name == 'empty':
        return []
    if name == 'studio':
        return [(f'out-{n}', f'Synthetic line {n}', ('aes67', 'st2110_30', 'milan', 'multicast')[n % 4], None, True) for n in range(1, 13)]
    if name == 'crowded':
        odd = ['A very long synthetic name of a room that somebody typed without thinking of a narrow screen', '\u53f0\u6240', '\u0627\u0644\u0645\u0637\u0628\u062e', 'K\u00fcche & B\u00fcro <3', '\U0001f3b5 \U0001f3b5']
        return [(f'out-{n}', f'{odd[n % 5]} {n}', 'cast_device', n % 101, n % 7 != 0) for n in range(1, 201)]
    return rooms


class Engine:
    def __init__(self, clock=time.monotonic, home='home', real_fades=False):
        self.real_fades = real_fades  # Without it, a fade is at its end at once.
        self.clock, self.lock = clock, threading.Condition(threading.RLock())
        self.instance, self.count, self.number, self.tracks = secrets.token_urlsafe(16), 0, 0, 0
        self.data = {name: {} for name in LISTS}
        self.made_for, self.changed_at, self.gone_at, self.requests, self.history = {}, {}, {}, {}, []
        self.right, self.pages = 'setup', {}
        self.fail = None  # An error that the next request gets, for tests.
        for id, name, kind, volume, there in world(home):
            self.data['outputs'][id] = {'id': id, 'name': name, 'kind': kind, 'media': ['audio'], 'channels': 2, 'available': there,
                'connection': 'idle', 'reason': None if there else 'unreachable', 'listeners': None, 'members': None, 'volume': volume,
                'can': ['volume'] if kind == 'cast_device' else [], 'delayMs': None, 'sync': None, 'syncInSeconds': None, 'correctionMs': 0,
                'correctionRange': None, 'health': UNKNOWN, 'revision': 'r0'}
        if home != 'empty':
            self.data['inputs']['in-studio'] = self._input('in-studio', 'Synthetic studio', 'aes67', state='playing', lead={'ms': 200, 'setBy': 'learned'}, health=OK)
        with self.lock:
            self._commit(copy.deepcopy(self.data), {name: {} for name in LISTS})

    # The things

    def _input(self, id, name, kind, **more):
        return {'id': id, 'name': name, 'kind': kind, 'media': ['audio'], 'channels': 2, 'created': False, 'createdBy': None, 'removable': False,
                'temporary': False, 'state': 'stopped', 'reason': None, 'forMs': None, 'can': [], 'whenUnheard': None, 'lead': None, 'health': UNKNOWN,
                'player': None, **more}

    def _new(self, prefix):
        self.number += 1
        return f'{prefix}-{self.number}'

    def _at(self):
        return f'{self.instance}.{self.count}'

    def _commit(self, new, old):
        """Note what is different. Only this makes news."""
        changed = [(name, id) for name in LISTS for id, one in new[name].items() if old[name].get(id) != one]
        gone = [(name, id) for name in LISTS for id in old[name] if id not in new[name]]
        if not changed and not gone:
            return False
        self.count += 1
        for key in changed:
            self.changed_at[key] = self.count
            self.gone_at.pop(key, None)
        for key in gone:
            self.gone_at[key] = self.count
            self.changed_at.pop(key, None)
        self.data = new
        self.lock.notify_all()
        return True

    # Time goes on

    def tick(self):
        with self.lock:
            new, ended = copy.deepcopy(self.data), []
            for one in new['inputs'].values():
                track = one['player'] and one['player']['track']
                if one['state'] == 'playing' and track:
                    now = self._position(one)
                    if now >= LENGTH_MS:
                        self._step(one, 1, natural=True)
                        if one['temporary'] and one['state'] == 'stopped':
                            ended.append(one['id'])
            for id in ended:
                Batch(self, new, {}, '', '').drop(id)
            self._settle(new)
            self._revise(new)
            self._commit(new, self.data)

    def _position(self, one):
        track = one['player']['track']
        return track['positionMs'] + (int((self.clock() - one['_since']) * 1000) if one['state'] == 'playing' else 0)

    def _begin(self, one, place, position=0):
        songs = one['_songs']
        self.tracks += 1
        one['player']['track'] = {'trackInstance': self.tracks, 'title': songs[place][2], 'positionMs': position, 'sampleAgeMs': 0, 'durationMs': LENGTH_MS}
        one['player']['queue'] = {'position': place + 1, 'length': len(songs), 'truncated': False}
        one['_since'] = self.clock()

    def _step(self, one, by, natural=False):
        songs, place, repeat = one['_songs'], one['player']['queue']['position'] - 1, one['player']['modes']['repeat']
        if natural and repeat == 'one':
            return self._begin(one, place)
        place += by
        if place >= len(songs):
            if repeat == 'off':
                return self._stop(one)
            place = 0
        self._begin(one, max(0, place))

    @staticmethod
    def _stop(one):
        one['state'], one['reason'] = 'stopped', None
        one['player'].update(track=None, queue=None)

    def _reaches(self, data, id, seen=()):
        """The outputs that this input or bus is heard on."""
        for route in data['routes'].values():
            if route['from'] != id or route['mute']:
                continue
            if route['to'] in data['outputs']:
                if data['outputs'][route['to']]['available'] and route['reason'] is None:
                    yield route['to']
            elif route['to'] not in seen:
                yield from self._reaches(data, route['to'], (*seen, id))

    # Fades

    def _begin_fade(self, route, to, ms, curve, start=None, mute=False, end=False):
        """From the gain of this moment, or from `start`. `to` is None for silence."""
        now = self._gain(route)
        keep = route['gain'] if route['mute'] or not route['fade'] else route['_fade']['keep']
        route['_fade'] = {'from': (None if route['mute'] else now) if start is None else start[0], 'to': to, 'since': self.clock(),
                          'ms': ms if self.real_fades else 0, 'mute': mute, 'end': end, 'keep': keep}
        route['mute'], route['fade'] = False, {'to': to, 'leftMs': route['_fade']['ms'], 'curve': curve}

    def _gain(self, route):
        """The gain of this moment."""
        if not route['fade']:
            return route['gain']
        fade = route['_fade']
        part = min(1, (self.clock() - fade['since']) * 1000 / fade['ms']) if fade['ms'] else 1
        first, last = (0 if one is None else 10 ** (one / 200) for one in (fade['from'], fade['to']))
        power = 2 if route['fade']['curve'] == 'equal_power' else 1
        loud = max(0, first ** power + (last ** power - first ** power) * part) ** (1 / power)
        return max(-900, min(120, round(200 * math.log10(loud)))) if loud else -900

    def _left(self, route):
        return max(0, route['_fade']['ms'] - int((self.clock() - route['_fade']['since']) * 1000))

    def _fades(self, data):
        """Ends what is over, and begins a crossfade whose new sound is there. True, if something happened."""
        for route in list(data['routes'].values()):
            if route['fade'] and not self._left(route):
                fade = route['_fade']
                if fade['end']:
                    del data['routes'][route['id']]
                else:
                    route.update(gain=fade['keep'] if fade['to'] is None else fade['to'], mute=fade['mute'], fade=None)
                return True
            if (cross := route.get('_cross')) and self._sounds(data, route):
                del route['_cross']
                self._begin_fade(route, *cross['in'])
                if old := data['routes'].get(cross['out']):
                    self._begin_fade(old, None, *cross['in'][1:3], end=True)
                return True
        return False

    def _settle(self, data):
        """What follows from the routes, and from the time."""
        self._follow(data)
        while self._fades(data):
            self._follow(data)

    def _follow(self, data):
        for route in data['routes'].values():
            out = data['outputs'].get(route['to'])
            route['reason'] = out['reason'] if out and not out['available'] else 'other_app' if out and out.get('_other') else None
            if out and out['kind'] == 'cast_device':  # Such a device has to be taken, and only a person does that.
                route['_lost'] = bool(route['reason'] or route.get('_lost'))
                route['reason'] = route['reason'] or ('not_taken' if route['_lost'] else None)
        for one in data['inputs'].values():
            if one['state'] == 'playing' and one['whenUnheard'] == 'pause' and not any(True for _ in self._reaches(data, one['id'])):
                one['player']['track']['positionMs'] = self._position(one)
                one['state'], one['reason'] = 'paused', 'no_output'
        for _ in range(len(data['buses']) + 1):
            for bus in data['buses'].values():
                bus['state'] = 'playing' if any(self._sounds(data, route) for route in data['routes'].values() if route['to'] == bus['id']) else 'stopped'
        for route in data['routes'].values():
            route['state'] = 'playing' if self._sounds(data, route) else 'waiting' if route['reason'] else 'stopped'
        for out in data['outputs'].values():
            busy = any(route['to'] == out['id'] and route['state'] == 'playing' for route in data['routes'].values())
            if out['available'] and not out.get('_other'):
                out['connection'] = ('connected' if out['kind'] != 'multicast' else 'sending') if busy else 'idle'
        for group in data['groups'].values():
            sets = [sorted(route['from'] for route in data['routes'].values() if route['to'] == id) for id in group['outputs']]
            group['together'] = all(one == sets[0] for one in sets)
            volumes = [data['outputs'][id]['volume'] for id in group['outputs']]
            group['volume'] = max((one for one in volumes if one is not None), default=None)

    @staticmethod
    def _sounds(data, route):
        source = data['inputs'].get(route['from']) or data['buses'][route['from']]
        return source['state'] == 'playing' and not route['mute'] and route['reason'] is None

    # Reading

    def _show(self, name, one):
        shown = {key: value for key, value in one.items() if not key.startswith('_')}
        if name == 'inputs' and one['player'] and one['player']['track']:
            shown = copy.deepcopy(shown)
            shown['player']['track']['positionMs'] = self._position(one)
        if name == 'routes' and one['fade']:
            shown.update(gain=self._gain(one), fade={**one['fade'], 'leftMs': self._left(one)})
        return shown

    def state(self, body=None):
        self.tick()
        with self.lock:
            now, cursor = self.clock(), (body or {}).get('cursor')
            self.pages = {key: kept for key, kept in self.pages.items() if kept[0] > now}
            if not cursor:
                head, pages, size = {'engineInstance': self.instance, 'at': self._at()}, [], PAGE
                for name in LISTS:
                    for one in self.data[name].values():
                        shown = self._show(name, one)
                        size += len(json.dumps(shown)) + 2
                        if size > PAGE:
                            pages.append({name: [] for name in LISTS})
                            size = len(json.dumps(shown)) + 2
                        pages[-1][name].append(shown)
                cursor = f'{self._new("page")}.0'
                self.pages[cursor.split('.')[0]] = now + PAGE_SECONDS, head, pages or [{name: [] for name in LISTS}]
            key, _, place = cursor.partition('.')
            if key not in self.pages or not place.isdigit() or int(place) >= len(self.pages[key][2]):
                raise Refused('cursor_expired', 'cursor')
            _, head, pages = self.pages[key]
            self.pages[key] = now + PAGE_SECONDS, head, pages
            return {**head, **pages[int(place)], 'nextCursor': f'{key}.{int(place) + 1}' if int(place) + 1 < len(pages) else None}

    def since(self, count):
        with self.lock:
            return ({name: [self._show(name, one) for id, one in self.data[name].items() if self.changed_at[name, id] > count] for name in LISTS},
                    {name: [id for (where, id), when in self.gone_at.items() if where == name and when > count] for name in LISTS})

    def changes(self, body):
        end = time.monotonic() + body.get('timeoutMs', 25000) / 1000
        instance, _, count = body['at'].rpartition('.')
        with self.lock:
            if instance != self.instance or not count.isdigit() or int(count) > self.count:
                return {'at': self._at(), 'changed': {name: [] for name in LISTS}, 'removed': {name: [] for name in LISTS}, 'resync': True}
            while self.count == int(count) and (left := end - time.monotonic()) > 0:
                self.lock.wait(min(left, 0.5))
                self.tick()
            changed, removed = self.since(int(count))
            if len(json.dumps(changed)) > PAGE:
                return {'at': self._at(), 'changed': {name: [] for name in LISTS}, 'removed': {name: [] for name in LISTS}, 'resync': True}
            return {'at': self._at(), 'changed': changed, 'removed': removed, 'resync': False}

    def browse(self, body):
        id = body.get('id', 'root')
        if id not in LIBRARY:
            raise Refused('not_found', 'id', id)
        title, items = LIBRARY[id]
        return {'id': id, 'title': title, 'nextCursor': None, 'truncated': False,
                'items': [{'id': one, 'kind': kind, 'title': name, 'lasting': False} for one, kind, name in items]}

    def details(self, body):
        one = self.data['inputs'].get(body['id']) or self.data['outputs'].get(body['id'])
        if not one:
            raise Refused('not_found', 'id', body['id'])
        return {'id': one['id'], 'health': one['health'], 'events': [], 'counters': [{'key': 'frames_lost', 'label': 'Lost frames', 'value': 0}]}

    def log(self, body=None):
        return {'entries': self.history[::-1][:500], 'nextCursor': None}

    # Changing

    def write(self, operation, body, client='client-1', name='Synthetic client'):
        """apply, transport and output, with the rules for a requestId."""
        with self.lock:
            self.tick()
            for key in [key for key, (when, *_) in self.requests.items() if self.clock() - when > KEEP_SECONDS]:
                del self.requests[key]
            key = (client, body.get('requestId'))
            content = json.dumps([operation, {k: v for k, v in body.items() if k not in ('requestId', 'engineInstance', 'ask')}], sort_keys=True)
            if key[1] and not body.get('check'):
                if body['engineInstance'] != self.instance:
                    raise Refused('outcome_unknown')
                if key in self.requests:
                    _, before, answer = self.requests[key]
                    if before != content:
                        raise Refused('request_id_reused', 'requestId')
                    if isinstance(answer, Refused):
                        raise answer
                    return {**answer, 'repeated': True}
                if body.get('ask'):
                    raise Refused('not_received')
            try:
                answer = getattr(self, f'_{operation}')(body, client, name)
            except Refused as refused:
                answer = refused
            if key[1] and not body.get('check'):
                self.requests[key] = self.clock(), content, answer
            if isinstance(answer, Refused):
                raise answer
            return answer

    def _transport(self, body, client, name):
        change = {'kind': 'transport', **{k: v for k, v in body.items() if k not in ('requestId', 'engineInstance', 'ask')}}
        answer = self._run([change], client, name, 'transport')
        return {'accepted': True, 'changed': answer['changed']}

    def _output(self, body, client, name):
        if 'correctionMs' in body:
            self.needs('setup')
            raise Refused('unsupported', 'correctionMs', body['id'])
        answer = self._run([{'kind': 'setVolume', 'output': body['id'], 'percent': body['percent']}], client, name, 'output')
        return {'accepted': True, 'changed': answer['changed']}

    def needs(self, right):
        if RIGHTS.index(right) > RIGHTS.index(self.right):
            raise Refused('forbidden')

    def _apply(self, body, client, name):
        for id, revision in body.get('expect', {}).items():
            if id in self.data['inputs'] or id in self.data['routes']:
                raise Refused('invalid_request', 'expect', id)
            one = next((self.data[where][id] for where in ('outputs', 'buses', 'groups') if id in self.data[where]), None)
            if not one or one['revision'] != revision:
                raise Refused('stale', 'expect', id, one and self._now_there(self.data, id))
        return self._run(body['changes'], client, name, 'apply', body.get('check', False))

    def _run(self, changes, client, name, operation, check=False):
        keep = self.number, self.tracks, dict(self.made_for)
        new, refs, results, seen = copy.deepcopy(self.data), {}, [], []
        try:
            for place, change in enumerate(changes):
                before = copy.deepcopy(new)
                try:
                    batch = Batch(self, new, refs, client, name)
                    id, warning = batch.do(change)
                except Refused as refused:
                    refused.change = place
                    raise
                self._settle(new)
                results.append({'changed': new != before, 'id': id, 'warning': warning})
                ends = change.get('from'), change.get('to') or change.get('output')
                seen.append({'kind': change['kind'], 'id': id, **{key: batch.id(one) if isinstance(one, str) else None for key, one in zip(('from', 'to'), ends)}})
        except Refused:
            self.number, self.tracks, self.made_for = keep
            raise
        ended = [id for id in self.data['routes'] if id not in new['routes']]
        if check:
            self.number, self.tracks, self.made_for = keep
            known = {id for name in LISTS for id in self.data[name]}
            return {'accepted': True, 'at': self._at(), 'changed': False, 'results': [{**one, 'id': one['id'] if one['id'] in known else None} for one in results],
                    'wouldEnd': ended, 'wouldInterrupt': [id for id, one in self.data['inputs'].items() if self._ends(one, new['inputs'].get(id))]}
        self._revise(new)
        for id, one in new['groups'].items():
            old = self.data['groups'].get(id)
            if not old or (old['name'], old['outputs']) != (one['name'], one['outputs']):
                one['revision'] = f'r{self.count + 1}'
        changed = self._commit(new, self.data)
        if changed:
            self.history.append({'at': self._at(), 'time': int(time.time() * 1000), 'client': client, 'clientName': name, 'operation': operation, 'changes': seen})
        return {'accepted': True, 'at': self._at(), 'changed': changed, 'results': results}

    def _revise(self, new):
        for where in ('outputs', 'buses'):
            for id, one in new[where].items():
                if self._heard(new, id) != self._heard(self.data, id):
                    one['revision'] = f'r{self.count + 1}'

    @staticmethod
    def _now_there(data, id):
        one = next(data[name][id] for name in ('outputs', 'buses', 'groups') if id in data[name])
        return {'routes': sorted(route['id'] for route in data['routes'].values() if route['to'] == id), 'revision': one['revision']}

    @staticmethod
    def _heard(data, id):
        return sorted((route['id'], route['gain'], route['mute'], json.dumps(route['fade'])) for route in data['routes'].values() if route['to'] == id)

    @staticmethod
    def _ends(old, new):
        """Whether the music that a player plays now would stop."""
        if not old['player'] or old['state'] != 'playing':
            return False
        return not new or new['state'] != 'playing' or new['player']['track']['trackInstance'] != old['player']['track']['trackInstance']

    # For tests: what a real home does by itself

    def pretend(self, id, **change):
        """An output: other_app=True, available=False, volume=30, sync='joining', syncInSeconds=4. An input: sending=False."""
        with self.lock:
            new = copy.deepcopy(self.data)
            if id in new['outputs']:
                out = new['outputs'][id]
                if 'other_app' in change:
                    out['_other'] = change['other_app']
                    out['connection'], out['reason'] = ('failed', 'other_app') if out['_other'] else ('idle', None)
                if 'available' in change:
                    out['available'] = change['available']
                    out['connection'], out['reason'] = ('idle', None) if out['available'] else ('failed', 'unreachable')
                for key in ('volume', 'sync', 'syncInSeconds'):
                    out[key] = change.get(key, out[key])
            else:
                one = new['inputs'][id]
                one['state'], one['reason'], one['forMs'] = ('playing', None, None) if change['sending'] else ('waiting', 'input_lost', 0)
            self._settle(new)
            self._commit(new, self.data)

    def restart(self):
        """As the text says: routes stay, live lines go on, players stop, a requestId is forgotten."""
        with self.lock:
            new = copy.deepcopy(self.data)
            for one in list(new['inputs'].values()):
                if one['temporary']:
                    Batch(self, new, {}, '', '').drop(one['id'])
                elif one['player'] and one['state'] != 'stopped':
                    self._stop(one)
            for route in new['routes'].values():
                route['_lost'] = True
                if route['fade']:
                    route['_fade']['ms'] = 0  # A fade that ran is at its end.
            self._settle(new)
            self._commit(new, self.data)
            self.instance = secrets.token_urlsafe(16)  # 128 random bits, as in api/app-wire.
            self.requests.clear()
            self.lock.notify_all()


class Batch:
    """One list of changes, on a copy."""

    def __init__(self, engine, data, refs, client, name):
        self.engine, self.data, self.refs, self.client, self.name = engine, data, refs, client, name

    def id(self, id):
        return self.refs.get(id[4:]) if id.startswith('ref:') else id

    def do(self, change):
        if 'name' in change and not any(unicodedata.category(one)[0] in 'LNPS' for one in change['name']):
            raise Refused('invalid_request', 'name')
        id = getattr(self, change['kind'])(change)
        warning = None
        if isinstance(id, tuple):
            id, warning = id
        if 'ref' in change:
            if change['ref'] in self.refs:
                raise Refused('invalid_request', 'ref')
            self.refs[change['ref']] = id
        return id, warning

    def find(self, change, field, *lists):
        id = self.id(change[field])
        for name in lists:
            if id in self.data[name]:
                return self.data[name][id]
        raise Refused('not_found', field, id)

    def outputs(self, one):
        return one['outputs'] if one['id'] in self.data['groups'] else [one['id']]

    def to(self, id):
        return [route for route in self.data['routes'].values() if route['to'] == id]

    def between(self, source, to):
        return next((route for route in self.to(to) if route['from'] == source), None)

    def lasting(self, id):
        return [route for route in self.to(id) if not self.data['inputs'].get(route['from'], {}).get('temporary')]

    def drop(self, id):
        for name in ('inputs', 'buses'):
            self.data[name].pop(id, None)
        for route in [one for one in self.data['routes'].values() if id in (one['from'], one['to'])]:
            del self.data['routes'][route['id']]

    def end(self, routes):
        for route in routes:
            del self.data['routes'][route['id']]

    def free(self, output, mode, source=None):
        """Makes room for a new route, or refuses."""
        others = [route for route in self.lasting(output) if route['from'] != source]
        if others and mode == 'refuse':
            raise Refused('output_busy', 'ifBusy', output, self.engine._now_there(self.data, output))
        if mode == 'replace':
            self.end(others)

    def connect(self, source, to, **settings):
        channels = (source['channels'], to['channels'])
        if None not in channels and channels[0] > channels[1] and channels[0] != 1:
            raise Refused('format_unsupported', 'to', to['id'])
        route = self.between(source['id'], to['id'])
        if not route:
            if to['id'] in self.data['buses'] and self.leads(to['id'], source['id']):
                raise Refused('loop', 'to', to['id'])
            route = {'id': self.engine._new('rt'), 'from': source['id'], 'to': to['id'], 'media': ['audio'], 'gain': 0, 'mute': False, 'fade': None,
                     'state': 'stopped', 'reason': None}
            self.data['routes'][route['id']] = route
        if settings:
            self.still(route)
        route.update(settings, _lost=False)
        return route['id']

    def leads(self, start, end):
        return start == end or any(self.leads(route['to'], end) for route in self.data['routes'].values() if route['from'] == start and route['to'] in self.data['buses'])

    def title(self, name):
        names, number, wanted = {one['name'] for one in self.data['inputs'].values()}, 2, name
        while name in names:
            name, number = f'{wanted} {number}', number + 1
        return name

    def player(self, name, **more):
        id = self.engine._new('in')
        self.data['inputs'][id] = self.engine._input(id, name, 'player', created=True, createdBy=self.name, removable=True, can=['play'], whenUnheard='pause',
            health=OK, player={'track': None, 'queue': None, 'modes': {'repeat': 'off', 'shuffle': False, 'applies': True}, 'tags': None, 'preparing': None, 'skipped': None},
            _songs=[], _since=0, _source=None, **more)
        return self.data['inputs'][id]

    # One method for each kind of change

    def createInput(self, change):
        if 'url' in change.get('source', {}):
            self.source(change['source'])
        one = self.player(change['name'], temporary=change.get('temporary', False) or change['inputKind'] == 'announcement')
        one['kind'] = change['inputKind']
        one['whenUnheard'] = change.get('whenUnheard', 'pause' if change['inputKind'] == 'player' else 'continue')
        one['_source'] = change.get('source')
        return one['id']

    def createBus(self, change):
        id = self.engine._new('bus')
        self.data['buses'][id] = {'id': id, 'name': change['name'], 'media': ['audio'], 'channels': change.get('channels', 2), 'createdBy': self.name,
                                  'state': 'stopped', 'reason': None, 'revision': 'r0'}
        return id

    def createGroup(self, change):
        for one in change['outputs']:
            if one not in self.data['outputs']:
                raise Refused('not_found', 'outputs', one)
        id = self.engine._new('grp')
        self.data['groups'][id] = {'id': id, 'name': change['name'], 'outputs': list(change['outputs']), 'together': True, 'volume': None, 'createdBy': self.name, 'revision': 'r0'}
        return id

    def setGroup(self, change):
        group = self.find(change, 'group', 'groups')
        if set(change.get('add', [])) & set(change.get('take', [])):
            raise Refused('invalid_request', 'take')
        wanted = change.get('outputs', [one for one in group['outputs'] if one not in change.get('take', [])] + [one for one in change.get('add', []) if one not in group['outputs']])
        if not wanted:
            raise Refused('invalid_request', 'take')
        shared = set.intersection(*({route['from'] for route in self.lasting(one)} for one in group['outputs']))
        for one in wanted:
            if one not in self.data['outputs']:
                raise Refused('not_found', 'outputs', one)
            if one not in group['outputs']:
                if shared:
                    self.free(one, change.get('ifBusy', 'refuse'))
                for source in sorted(shared):
                    self.connect(self.source_of(source), self.data['outputs'][one])
        for one in group['outputs']:
            if one not in wanted:
                self.end([route for route in self.to(one) if route['from'] in shared])
        group['outputs'], group['name'] = list(wanted), change.get('name', group['name'])
        return group['id']

    def source_of(self, id):
        return self.data['inputs'].get(id) or self.data['buses'][id]

    def remove(self, change):
        id = self.id(change['id'])
        if id in self.data['groups']:
            del self.data['groups'][id]
            return id
        one = self.data['inputs'].get(id) or self.data['buses'].get(id)
        if not one:
            return id  # It is gone already.
        if not one.get('removable', True):
            raise Refused('not_removable', 'id', id)
        if any(route['from'] == id and route['state'] == 'playing' for route in self.data['routes'].values()) and change.get('ifBusy', 'refuse') != 'replace':
            raise Refused('in_use', 'ifBusy', id)
        self.drop(id)
        return id

    def route(self, change):
        source, to = self.find(change, 'from', 'inputs', 'buses'), self.find(change, 'to', 'outputs', 'buses', 'groups')
        settings = {key: change[key] for key in ('gain', 'mute') if key in change}
        ids, warning = [], None
        for one in [to['id']] if to['id'] in self.data['buses'] else self.outputs(to):
            target = self.data['buses'].get(one) or self.data['outputs'][one]
            if one in self.data['outputs'] and not self.between(source['id'], one):
                if not source.get('temporary'):
                    self.free(one, change.get('ifBusy', 'refuse'), source['id'])
                if target['members'] == 'unknown':
                    warning = {'code': 'members_unknown', 'message': API['warnings']['members_unknown']}
                elif target['members'] and any(self.between(source['id'], member) for member in target['members']):
                    raise Refused('group_member', 'to', one)
            ids.append(self.connect(source, target, **settings))
        return None if to['id'] in self.data['groups'] else ids[0], warning

    def named(self, change):
        if 'route' in change:
            route = self.data['routes'].get(change['route'])
            return [route] if route else []
        source, to = self.find(change, 'from', 'inputs', 'buses'), self.find(change, 'to', 'outputs', 'buses', 'groups')
        return [route for one in (to['outputs'] if to['id'] in self.data['groups'] else [to['id']]) if (route := self.between(source['id'], one))]

    def still(self, route):
        """Setting a route ends its fade, at the gain of this moment."""
        if route['fade']:
            route.update(gain=self.engine._gain(route), fade=None)

    def setRoute(self, change):
        routes = self.named(change)
        if not routes:
            raise Refused('not_found', 'route', change.get('route'))
        for route in routes:
            self.still(route)
            route.update({key: change[key] for key in ('gain', 'mute') if key in change})
        return self.only(change, routes)

    def unroute(self, change):
        routes = self.named(change)
        self.end(routes)
        return self.only(change, routes)

    def only(self, change, routes):
        return routes[0]['id'] if routes and self.id(change.get('to', '')) not in self.data['groups'] else None

    def setRoutes(self, change):
        to = self.find(change, 'to', 'outputs', 'buses', 'groups')
        sources = [self.find({'from': one}, 'from', 'inputs', 'buses') for one in change['from']]
        for one in [to['id']] if to['id'] in self.data['buses'] else self.outputs(to):
            self.end([route for route in self.lasting(one) if route['from'] not in [source['id'] for source in sources]])
            for source in sources:
                self.connect(source, self.data['buses'].get(one) or self.data['outputs'][one])
        return None if to['id'] in self.data['groups'] else to['id']

    def playHere(self, change):
        to, mode = self.find(change, 'output', 'outputs', 'groups'), change.get('ifBusy', 'refuse')
        rooms = self.outputs(to)
        for one in rooms:
            if self.data['outputs'][one].get('_other'):
                raise Refused('output_in_use', 'output', one)
            if not self.data['outputs'][one]['available']:
                raise Refused('output_unavailable', 'output', one)
        sources = [{route['from'] for route in self.lasting(one)} for one in rooms]
        first, players = next(iter(sources[0]), None), self.data['inputs']
        if all(one == sources[0] for one in sources) and len(sources[0]) == 1 and players.get(first, {}).get('player'):
            own = players[first]  # Rule 1: joined rooms stay together.
        else:
            own = players.get(self.engine.made_for.get(to['id']))
            if own and any(route['from'] == own['id'] and route['to'] not in rooms for route in self.data['routes'].values()):
                own = None  # It plays elsewhere now.
        id = own and own['id']
        others = [room for room, there in zip(rooms, sources) if there - {id}]
        ready = own and all(id in there for there in sources)
        if others and mode == 'refuse' and not (ready and 'source' not in change):
            raise Refused('output_busy', 'ifBusy', others[0], self.engine._now_there(self.data, others[0]))
        if 'source' in change and own and own['state'] in ('playing', 'paused') and mode != 'replace':
            raise Refused('output_busy', 'ifBusy', to['id'], self.engine._now_there(self.data, rooms[0]))
        if mode == 'replace':
            self.end([route for room in rooms for route in self.lasting(room) if route['from'] != id])
        if not own:
            own = self.player(self.title(f"{to['name']} player"))
            self.engine.made_for[to['id']] = own['id']
        for one in rooms:
            self.connect(own, self.data['outputs'][one])
        if 'source' in change:
            self.start(own, change['source'])
        return own['id']

    def source(self, source):
        if 'url' in source:
            host = source['url'].split('/')[2] if source['url'].count('/') >= 2 else ''
            if '@' in host:
                raise Refused('credentials_in_address', 'source')
            if not source['url'].startswith(('http://', 'https://')):
                raise Refused('not_playable', 'source')
            if host.startswith(('10.', '192.168.', '127.', 'localhost', '[')) or '.' not in host:
                raise Refused('host_not_allowed', 'source')
            return [('url', 'track', 'Synthetic stream')]
        if source['id'] in LIBRARY:
            songs = [one for one in LIBRARY[source['id']][1] if one[1] == 'track']
        else:
            songs = [one for _, items in LIBRARY.values() for one in items if one[0] == source['id']]
        if not songs:
            raise Refused('not_playable', 'source', source['id'])
        return songs

    def start(self, one, source):
        one['_songs'], one['_source'] = self.source(source), source
        one['state'], one['reason'] = 'playing', None
        self.take(one)
        self.engine._begin(one, 0)
        self.able(one)

    def take(self, one):
        """Somebody wants to hear it now: look again whether its speakers are free."""
        for route in self.data['routes'].values():
            if route['from'] == one['id']:
                route['_lost'] = False

    def able(self, one):
        one['can'] = (['play'] if one['_source'] else []) + {'playing': ['pause', 'stop', 'next', 'previous', 'seek'], 'paused': ['resume', 'stop', 'next', 'previous', 'seek']}.get(one['state'], []) + ['repeat', 'shuffle']

    def fade(self, change):
        routes = self.named(change)
        if not routes:
            raise Refused('not_found', 'route', change.get('route'))
        for route in routes:
            self.engine._begin_fade(route, change.get('gain'), change['ms'], change.get('curve', 'linear'), mute=change.get('mute', False))
        return self.only(change, routes)

    def crossfade(self, change):
        to, source, new = self.find(change, 'to', 'outputs', 'buses', 'groups'), self.find(change, 'out', 'inputs', 'buses'), self.find(change, 'in', 'inputs', 'buses')
        if source is new:
            raise Refused('invalid_request', 'in', new['id'])
        id = None
        for one in [to['id']] if to['id'] in self.data['buses'] else self.outputs(to):
            old, there = self.between(source['id'], one), self.between(new['id'], one)
            if not old:
                raise Refused('not_found', 'out', source['id'])
            id = self.connect(new, self.data['buses'].get(one) or self.data['outputs'][one])
            route = self.data['routes'][id]
            # It begins when the new sound is there. Until then, the old one stays.
            route['_cross'] = {'out': old['id'], 'in': (route['gain'], change['ms'], change.get('curve', 'equal_power'), None if there else (None,))}
        return None if to['id'] in self.data['groups'] else id

    def transport(self, change):
        one, action = self.find(change, 'input', 'inputs'), change['action']
        if not one['player']:
            raise Refused('unsupported', 'action', one['id'])
        player = one['player']
        if action == 'play' and (change.get('source') or one['state'] in ('stopped', 'failed')):
            if not (source := change.get('source') or one['_source']):
                raise Refused('not_active', 'source', one['id'])
            self.start(one, source)
        elif action in ('play', 'resume'):
            if one['state'] == 'stopped':
                raise Refused('not_active', 'action', one['id'])
            if one['state'] == 'paused':
                one['state'], one['reason'], one['_since'] = 'playing', None, self.engine.clock()
                self.take(one)
        elif action == 'pause':
            if one['state'] == 'playing':
                player['track']['positionMs'] = self.engine._position(one)
                one['state'] = 'paused'
        elif action == 'stop':
            self.engine._stop(one)
        elif action == 'repeat':
            player['modes']['repeat'] = change['mode']
        elif action == 'shuffle':
            player['modes']['shuffle'] = change['on']
        elif action == 'cancel_preparing':
            player['preparing'] = None
        elif not player['track']:
            raise Refused('not_active', 'action', one['id'])
        elif action == 'seek':
            if change['trackInstance'] != player['track']['trackInstance']:
                raise Refused('stale_track', 'trackInstance', one['id'])
            player['track']['positionMs'], one['_since'] = min(change['positionMs'], LENGTH_MS), self.engine.clock()
        else:
            self.engine._step(one, 1 if action == 'next' else -1)
        self.able(one)
        return one['id']

    def setVolume(self, change):
        to = self.find(change, 'output', 'outputs', 'groups')
        rooms = [self.data['outputs'][one] for one in self.outputs(to)]
        if to['id'] in self.data['outputs']:
            if 'volume' not in to['can']:
                raise Refused('unsupported', 'output', to['id'])
            to['volume'] = change['percent']
            to.pop('_share', None)
            return to['id']
        known = [one for one in rooms if one['volume'] is not None and 'volume' in one['can']]
        if not known:
            raise Refused('unsupported', 'output', to['id'])
        loudest = max((one['volume'] for one in known), default=0)
        turned = any(one['volume'] != one.get('_set') for one in known)  # Somebody turned one alone.
        for one in known:  # The proportion is kept, also at 0.
            if loudest and turned:
                one['_share'] = one['volume'] / loudest
            one['volume'] = one['_set'] = round(change['percent'] * one.get('_share', 1))
        return to['id']

    def rename(self, change):
        one = self.find(change, 'id', *LISTS[:4])
        if one['id'] in self.data['outputs'] or not one.get('created', True):
            self.engine.needs('setup')
        one['name'] = change['name']
        return one['id']

    def setInput(self, change):
        one = self.find(change, 'input', 'inputs')
        if 'whenUnheard' in change:
            if not one['player']:
                raise Refused('unsupported', 'whenUnheard', one['id'])
            one['whenUnheard'] = change['whenUnheard']
        if 'leadMs' in change:
            if one['player']:
                raise Refused('unsupported', 'leadMs', one['id'])
            self.engine.needs('setup')
            one['lead'] = {'ms': 200, 'setBy': 'learned'} if change['leadMs'] is None else {'ms': change['leadMs'], 'setBy': 'owner'}
        return one['id']


def call(engine, operation, body, client='client-1', name='Synthetic client'):
    """Checks the request as the engine must, and answers (True, answer) or (False, error)."""
    try:
        if engine.fail:
            code, engine.fail = engine.fail, None
            raise Refused(code)
        if operation not in API['operations']:
            raise Refused('invalid_request')
        engine.needs(API['operations'][operation]['right'])
        if fault := schema.problem(API['operations'][operation]['request'], body, API['defs']):
            raise Refused(fault[0], fault[1] or None)
        if operation in ('apply', 'transport', 'output'):
            return True, engine.write(operation, body, client, name)
        return True, getattr(engine, operation)(body)
    except Refused as refused:
        return False, refused.answer()
