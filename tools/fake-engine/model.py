# SPDX-License-Identifier: Apache-2.0
"""A made-up engine for the router API: it keeps the rules of api/router/README.md, and plays nothing.

It is for tests of clients. It says nothing about the real engine: no sound, no timing, no protocol.
"""
import copy
import json
import math
import secrets
import sys
import threading
import time
import unicodedata
from pathlib import Path
from urllib.parse import urlsplit

import lines
import listing
import schema

sys.path.insert(0, str(Path(__file__).parents[2] / 'api/router'))
import reader  # noqa: E402

API = json.loads((Path(__file__).parents[2] / 'api/router/operations.json').read_text())
LISTS = reader.LISTS
OK = {'state': 'ok', 'forMs': None, 'message': None}
UNKNOWN = {'state': 'unknown', 'forMs': None, 'message': None}
LIBRARY = {'root': (None, [('tide', 'folder', 'Early tide'), ('night', 'folder', 'Night signals'), ('books', 'folder', 'Synthetic books')]),
           'tide': ('Early tide', [('t1', 'track', '1 Morning light'), ('t2', 'track', '2 Harbor notes'), ('t3', 'track', '3 Quiet orbit')]),
           'night': ('Night signals', [('n1', 'track', '1 First signal'), ('n2', 'track', '2 Slow lights')]),
           'books': ('Synthetic books', [('novel', 'book', 'Synthetic novel'), ('guide', 'book', 'Synthetic guide')])}
BOOKS = {'novel': [('c1', 'track', 'Chapter 1'), ('c2', 'track', 'Chapter 2'), ('c3', 'track', 'Chapter 3')], 'guide': [('g1', 'track', 'Guide')]}
LENGTH_MS, CHAPTER_MS = 180_000, 1_200_000
MINUTE = 60_000
KEEP_SECONDS = 600
NEAR = 2  # Percent points that are only rounding. A measurement may change it.
DRIVE = ('library_gone', 'library_changed', 'library_io', 'path_refused', 'permission_denied')  # Then `resume` helps, once the drive is back.
FILE = ('file_damaged', 'file_changed', 'file_missing')  # Then only another song, or this one from its start.
NOW_MS = 100  # A client needs a moment to send what somebody taps.
WAY_SECONDS, AGE_MS = 5, 10_000  # So long a request may be on its way, and so old a wish may still be carried out.
COUNTED = {'play', 'pause', 'resume', 'stop', 'next', 'previous', 'seek', 'cancel_preparing', 'start_now', 'playHere', 'crossfade', 'route', 'unroute', 'setRoutes', 'setGroup', 'remove'}
QUIET = {'pause', 'stop', 'cancel_preparing', 'unroute', 'remove'}
PAGE, PAGE_SECONDS = 48 * 1024, 30
SNAPSHOTS = 50  # So far back, only changed fields are sent.
WAIT_SECONDS = 12 * 3600  # So long the address of a stream waits for a speaker that is missing.
BREAK_SECONDS = 30  # A sender that broke off so short a time before a Stop still counts as sounding.
AWAY_SECONDS = 600  # So long a sender is away before its next start is a new event.
GRACE_SECONDS = 10  # So long a lost speaker pauses nothing.
DIGITS = '0123456789abcdefghijklmnopqrstuvwxyz'
RIGHTS = ('view', 'control', 'setup')


def short(result):
    """One result of `apply`: true and null are left out."""
    return {name: value for name, value in result.items() if value is not None and not (name == 'changed' and value)}


def done(changed):
    """That something has changed is the usual case, and is left out."""
    return {} if changed else {'changed': False}


def base36(number):
    text = ''
    while True:
        number, digit = divmod(number, 36)
        text = DIGITS[digit] + text
        if not number:
            return text


def inside(name, value):
    """An object inside an entry, without what is usual in it."""
    if name not in reader.INSIDE or value is None:
        return value
    return {key: one for key, one in value.items() if key not in reader.INSIDE[name] or one != reader.INSIDE[name][key]}


def small(kind, shown):
    """A whole entry, without what is usual."""
    usual = reader.USUAL[kind]
    entry = {name: inside(name, value) for name, value in shown.items() if name not in usual or value != usual[name]}
    if entry.get('player'):
        entry['player'] = {name: inside(name, value) for name, value in entry['player'].items() if value is not None}
    return entry


def visible(one):
    """What others can see of a thing. `_since` is here because a jump to the same place is news too."""
    return {name: value for name, value in one.items() if not name.startswith('_') or name == '_since'}


def difference(kind, old, new, shown):
    """Only the fields that changed, with their real values."""
    names = {name for name in shown if old[name] != new[name]}
    if names & {'state', 'reason'} and 'forMs' in shown:
        names.add('forMs')
    if 'state' in names:
        names |= {name for name in ('waitsFor', 'startsInMs') if shown.get(name) is not None}
    if 'sync' in names:
        names.add('syncInSeconds')
    if 'fade' in names:
        names.add('gain')
    change = {name: inside(name, shown[name]) for name in shown if name in names}
    if kind == 'inputs' and new['player'] and old['player']:
        parts = {name for name in new['player'] if old['player'][name] != new['player'][name]}
        if new['player']['track'] and ('state' in names or old['_since'] != new['_since']):
            parts.add('track')
        change.pop('player', None)
        if parts:
            change['player'] = {name: inside(name, shown['player'][name]) for name in new['player'] if name in parts}
    return {'id': new['id'], **change} if change else None


class Refused(Exception):
    fields = None

    def __init__(self, code, field=None, id=None, current=None):
        super().__init__(code)
        self.code, self.field, self.id, self.current, self.change = code, field, id, current, None

    def answer(self):
        texts = API['errors'][self.code]
        more = {'change': self.change, 'field': self.field, 'fields': self.fields, 'id': self.id, 'current': self.current, 'retryAfterMs': 1000 if self.code in ('rate_limited', 'unavailable') else None}
        return {'code': self.code, 'message': texts['message'], 'next': texts['next'], **{name: value for name, value in more.items() if value is not None}}


class Delay:
    """How much longer than usual the messages of one connection were under way. `sentMs` counts from the greeting, by the clock of the client."""

    def __init__(self, clock=time.monotonic):
        self.clock, self.greeted = clock, clock()
        self.seen = [(0, 0)]  # The client counts from when the greeting reached it, so even the first message shows a delay.

    def of(self, sent):
        """In milliseconds. Up to two seconds are none; more counts whole."""
        now = (self.clock() - self.greeted) * 1000
        difference = max(now - sent, now * -0.0002)  # Nothing is there before it was sent: a false number spoils nothing.
        # Two clocks never run alike, so an old least difference proves less and less. Only what can still be the least is kept.
        self.seen = [(when, one) for when, one in self.seen if one < difference] + [(now, difference)]
        least = min(one + (now - when) * 0.0002 for when, one in self.seen)
        return max(0, int(difference - least)) if difference - least > 2000 else 0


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


class Engine(lines.Setup, listing.Listing):
    Refused, OK, done, BOOKS, LIBRARY, LENGTH_MS = Refused, OK, staticmethod(done), BOOKS, LIBRARY, LENGTH_MS

    def __init__(self, clock=time.monotonic, home='home', real_fades=False):
        self.real_fades = real_fades  # Without it, a fade is at its end at once.
        self.clock, self.lock = clock, threading.Condition(threading.RLock())
        self.instance, self.count, self.number, self.tracks = secrets.token_urlsafe(16), 0, 0, 0
        self.data = {name: {} for name in LISTS}
        self.made_for, self.changed_at, self.gone_at, self.requests, self.history = {}, {}, {}, {}, []
        self.right, self.pages, self.snapshots = 'setup', {}, {}
        self.start = 0  # The count at the start of this engine.
        self.began, self.of_now = clock(), False
        self.late = None  # Why the command that is being carried out is late, if it is.
        self.addresses, self.refused, self.setup = {}, [], (0, 1)  # The count and the number of the last change of the setup.
        self.fail = None  # An error that the next request gets, for tests.
        self.library, self.found = None, None  # Why no music can be read, and which player has just found out, for tests.
        self.disk_slow = False  # The disk has not answered in time, for tests.
        self.meanwhile = []  # What somebody else does just before the next change is carried out, for tests.
        self.slow = 0  # So many seconds the answer of the next change takes, for tests.
        self.last, self.places = {}, {}  # The last wish for each room, player and value: {thing: {(client, line): time}}. And where each book was last heard (file, ms, time).
        for id, name, kind, volume, there in world(home):
            self.data['outputs'][id] = self._output_of(id, name, kind, volume, there)
        if home != 'empty':
            self.data['inputs']['in-studio'] = self._input('in-studio', 'Synthetic studio', 'aes67', state='playing', lead={'ms': 200, 'setBy': 'learned'}, health=OK)
        self.begin_setup()
        self.begin_listing()
        with self.lock:
            self._commit(copy.deepcopy(self.data), {name: {} for name in LISTS})

    # The things

    @staticmethod
    def _output_of(id, name, kind, volume, there):
        return {'id': id, 'name': name, 'kind': kind, 'media': ['audio'], 'channels': 2, 'available': there,
                'connection': 'idle', 'reason': None if there else 'unreachable', 'listeners': None, 'members': None, 'volume': volume, 'volumeUnread': False,
                'can': ['volume'] if kind == 'cast_device' else [], 'delayMs': None, 'sync': None, 'syncInSeconds': None, 'exactSync': None, 'stillHeard': None, 'correctionMs': 0,
                'correctionRange': None, 'health': UNKNOWN, 'revision': 'r0'}

    def _input(self, id, name, kind, **more):
        return {'id': id, 'name': name, 'kind': kind, 'media': ['audio'], 'channels': 2, 'created': False, 'createdBy': None, 'removable': False,
                'temporary': False, 'notOnDisk': False, 'state': 'stopped', 'reason': None, 'forMs': None, 'waitsFor': None, 'startsInMs': None, 'can': [], 'whenUnheard': None, 'pausedByStop': None, 'lead': None, 'health': UNKNOWN,
                'duck': None, 'player': None, 'revision': 'r0', **more}

    def _new(self, prefix):
        self.number += 1
        return f'{prefix}-{self.number}'

    def at(self, lists=LISTS):
        """Which start of the engine, the count of the last change in these lists, and which lists: at most 12 characters."""
        last = max([self.setup[0], *(count for where in (self.changed_at, self.gone_at) for (name, _), count in where.items() if name in lists), self.start], default=0)
        return f"{self.instance[:4]}.{base36(last)}.{DIGITS[sum(1 << place for place, name in enumerate(LISTS) if name in lists)]}"

    def count_of(self, at, lists):
        """The count of an `at`, or None if it is not of this start or of other lists."""
        start, _, rest = at.partition('.')
        count, _, mask = rest.partition('.')
        if start != self.instance[:4] or mask != self.at(lists)[-1] or not count or set(count) - set(DIGITS) or int(count, 36) > self.count:
            return None
        return int(count, 36)

    def setup_at(self):
        return f's{self.setup[1]}'

    def _new_setup(self):
        self.count += 1
        self.snapshots[self.count] = self.data
        self.setup = self.count, self.setup[1] + 1
        self.lock.notify_all()

    def _commit(self, new, old):
        """Note what is different. Only this makes news."""
        changed = [(name, id) for name in LISTS for id, one in new[name].items() if id not in old[name] or visible(old[name][id]) != visible(one)]
        gone = [(name, id) for name in LISTS for id in old[name] if id not in new[name]]
        self.data = new
        if not changed and not gone:
            return False
        self.count += 1
        self.snapshots[self.count] = new
        self.snapshots.pop(self.count - SNAPSHOTS, None)
        for key in changed:
            self.changed_at[key] = self.count
            self.gone_at.pop(key, None)
        for key in gone:
            self.gone_at[key] = self.count
            self.changed_at.pop(key, None)
        self.lock.notify_all()
        return True

    # Time goes on

    def tick(self):
        with self.lock:
            self.tick_setup()
            new, ended = copy.deepcopy(self.data), []
            for one in new['inputs'].values():
                if one['pausedByStop'] and one.get('_away') is not None and self.clock() - one['_away'] >= AWAY_SECONDS:
                    one['pausedByStop'] = None  # Whoever comes after so long is a new event.
            for one in new['inputs'].values():
                if self._sleeping(one) and one['temporary']:
                    ended.append(one['id'])
                track = one['player'] and one['player']['track']
                if one['state'] == 'playing' and track:
                    now = self._position(one)
                    self._hear(one, now)
                    if track['durationMs'] is not None and now >= track['durationMs']:
                        self._step(one, 1, natural=True)
                        if one['temporary'] and one['state'] == 'stopped':
                            ended.append(one['id'])
            for one in new['inputs'].values():  # A temporary input goes 60 seconds after it failed, or when for 10 minutes nobody started or heard it.
                used = one['state'] == 'playing' and (one.get('_waits') or any(True for _ in self._reaches(new, one['id'])))
                if not one['temporary'] or used:
                    one.pop('_idle', None)
                    continue
                failed, since = one.setdefault('_idle', (one['state'] == 'failed', self.clock()))
                if failed != (one['state'] == 'failed'):
                    failed, since = one['_idle'] = one['state'] == 'failed', self.clock()
                if self.clock() - since >= (60 if failed else 600):
                    ended.append(one['id'])
            for id in ended:
                Batch(self, new, {}, '', '').drop(id)
            self._settle(new)
            self._revise(new)
            self._commit(new, self.data)

    def _position(self, one):
        track = one['player']['track']
        return track['positionMs'] + (int((self.clock() - one['_since']) * 1000) if one['state'] == 'playing' and not one.get('_waits') else 0)

    def _begin(self, one, place, position=0):
        songs = self._songs(one)
        if not one.get('_book'):
            one['_at'] = place
        self.tracks += 1
        length = CHAPTER_MS if one.get('_book') else None if songs[place][0] == 'url' and one['kind'] != 'announcement' else LENGTH_MS
        one['player']['track'] = {**reader.INSIDE['track'], 'trackInstance': self.tracks, 'title': songs[place][2], 'partOf': one['_list'][one['_at']]['song'][2] if one.get('_book') else None, 'positionMs': position, 'durationMs': length}
        if one.get('_book'):
            one['_files'] = [*one.get('_files', []), self.tracks]
            one['player']['track'].update(skip='time', keepsPlace=True)
            self._show_back(one)
        self._show_queue(one, place + 1)
        one['_since'] = self.clock()

    # Books: a place in the whole book is a sum, because all chapters of the fake have one length.

    def _whole(self, one):
        return (one['player']['queue']['position'] - 1) * CHAPTER_MS + self._position(one)

    def _show_back(self, one):
        one['player']['track'].update(canGoBack=one.get('_back') is not None, placeBefore=one.get('_back'))

    def _hear(self, one, now):
        """Notes where a book is. A book heard to its last 30 seconds is finished."""
        if not one.get('_book'):
            return
        if self._whole(one) - one['_run'] >= 3000:
            self._keep(one, now)
        if one.get('_back') is not None and self._whole(one) - one['_run'] >= 5 * MINUTE:
            one['_back'] = one['_anchor'] = None  # Whoever listens on so long is at the right place.
            self._show_back(one)

    def _keep(self, one, now):
        file = one['player']['queue']['position']
        self.places[one['_book']] = file, min(now, CHAPTER_MS), self.clock()
        if file == len(self._songs(one)) and now > CHAPTER_MS - 30_000:
            del self.places[one['_book']]

    def _go(self, one, whole):
        """A jump in a book."""
        end = len(self._songs(one)) * CHAPTER_MS
        file, ms = divmod(min(max(0, whole), end - 1), CHAPTER_MS)
        if file + 1 != one['player']['queue']['position']:
            self._begin(one, file)
        one['player']['track']['positionMs'], one['_since'] = CHAPTER_MS if whole >= end else ms, self.clock()

    def _jumped(self, one, before):
        """After every jump: from which place it is far enough away to offer the way back."""
        if before - one['_run'] >= MINUTE:
            one['_anchor'] = before
        now = one['_run'] = self._whole(one)
        one['_jumped'] = True
        if one.get('_anchor') is not None and abs(now - one['_anchor']) > MINUTE:
            one['_back'] = one['_anchor']
        self._show_back(one)

    @staticmethod
    def _stop(one):
        one.update(state='stopped', reason=None, waitsFor=None, startsInMs=None)
        one['player'].update(track=None, sleep=None)
        one['_back'] = one['_anchor'] = one['_skipped'] = None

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

    def _misses(self, data, id):
        """Whether a speaker that is merely missing stands behind this input or bus."""
        return any(route['reason'] == 'unreachable' or route['to'] in data['buses'] and self._misses(data, route['to'])
                   for route in data['routes'].values() if route['from'] == id)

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
            if route['fade'] and route['_fade']['end'] and not route['_fade'].get('alone') and self._left(route) and not any(
                    one is not route and one['fade'] and one['_fade'].get('pair') == route['_fade'].get('pair') for one in data['routes'].values()):
                # The new sound ended in another way: the old one goes on as before. By a late command it does not get louder.
                route.update(gain=self._gain(route) if self.late else route['_fade']['keep'], fade=None)
                return True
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
                    route['_fade']['pair'] = old['_fade']['pair'] = route['id']
                return True
        return False

    def _settle(self, data, end=True):
        """What follows from the routes, and from the time. Within a list of changes, not whether anybody hears a player."""
        self._follow(data, end)
        while end and self._fades(data):
            self._follow(data, end)

    def _follow(self, data, end):
        for route in data['routes'].values():
            out = data['outputs'].get(route['to'])
            route['reason'] = out['reason'] if out and not out['available'] else 'other_app' if out and out.get('_other') else None
            if out and out['kind'] == 'cast_device':  # One that another app has used is taken only by a person. One that was missing comes back by itself.
                route['_lost'] = bool(out.get('_other') or route.get('_lost'))
                route['reason'] = route['reason'] or ('not_taken' if route['_lost'] else None)
            if route.get('_held'):
                route['reason'] = 'silent_after_crash'
        for one in list(data['inputs'].values()) if end else ():
            if one['kind'] == 'url' and one['state'] == 'playing' and not any(True for _ in self._reaches(data, one['id'])):
                # Its speaker is missing. It waits, from the tap or from the loss on, and nothing is fetched meanwhile.
                if self._misses(data, one['id']):
                    if self.clock() - one.setdefault('_waits', self.clock()) < WAIT_SECONDS:
                        continue
                    del one['_waits']
                    if one['temporary']:
                        Batch(self, data, {}, '', '').drop(one['id'])
                    else:
                        one['state'], one['reason'] = 'paused', 'no_output'
                    continue
            elif one.pop('_waits', None) is not None and one['state'] == 'playing':
                one['player']['track']['positionMs'], one['_since'] = 0, self.clock()  # It is back: from now, not from the tap.
            if one['state'] != 'playing' or one['whenUnheard'] != 'pause' or any(True for _ in self._reaches(data, one['id'])):
                one.pop('_silent', None)
                continue
            lost = any(route['from'] == one['id'] and route['reason'] == 'unreachable' and route.get('_heard') for route in data['routes'].values())
            since, place = one.setdefault('_silent', (self.clock(), self._position(one)))
            if lost and self.clock() - since < GRACE_SECONDS:
                continue
            one['player']['track']['positionMs'] = place  # The last one that was heard.
            one['state'], one['reason'] = 'paused', 'no_output'
        for _ in range(len(data['buses']) + 1):
            for bus in data['buses'].values():
                bus['state'] = 'playing' if any(self._sounds(data, route) for route in data['routes'].values() if route['to'] == bus['id']) else 'stopped'
        for route in data['routes'].values():
            starts = data['inputs'].get(route['from'], {}).get('state') == 'starting'
            silent = data['buses'].get(route['from'], {}).get('state') == 'stopped'
            route['state'] = 'playing' if self._plays(data, route) else 'waiting' if route['reason'] or starts or silent else 'stopped'
            route['_heard'] = self._sounds(data, route) or route.get('_heard', False) and route['reason'] == 'unreachable'
        for out in data['outputs'].values():
            busy = any(route['to'] == out['id'] and self._sounds(data, route) for route in data['routes'].values())
            if out['available'] and not out.get('_other'):
                out['connection'] = ('connected' if out['kind'] != 'multicast' else 'sending') if busy else 'idle'
        for group in data['groups'].values():
            sets = [sorted(route['from'] for route in data['routes'].values() if route['to'] == id) for id in group['outputs']]
            group['together'] = all(one == sets[0] for one in sets)
            volumes = [data['outputs'][id]['volume'] for id in group['outputs']]
            group['volume'] = max((one for one in volumes if one is not None), default=None)
        for one in data['inputs'].values():
            if one['player']:
                one['_sleeps'] = self.sleeps
                self._able(one)

    @staticmethod
    def _able(one):
        """What works now, also after something that happened by itself."""
        if one['kind'] == 'announcement':
            one['can'] = ['stop'] if one['state'] == 'playing' else ['play']
            return
        one['can'] = (['play'] if one['_source'] else []) + {'starting': ['pause', 'stop', 'start_now'], 'playing': ['pause', 'stop', 'next', 'previous', 'seek'], 'paused': ['resume', 'stop', 'next', 'previous', 'seek']}.get(one['state'], []) + ['repeat', 'shuffle']
        if one['state'] == 'paused' and one['reason'] in DRIVE + FILE:
            gone = [] if one['_list'] and one['_at'] + 1 < len(one['_list']) else ['next']
            one['can'] = [name for name in one['can'] if name not in gone and (name != 'resume' or one['reason'] in DRIVE)]
        one['can'] += ['sleep'] if one['_sleeps'] and one['state'] in ('playing', 'starting') else []

    @staticmethod
    def _sounds(data, route):
        return Engine._plays(data, route) and not route['mute']

    @staticmethod
    def _plays(data, route):
        """Something comes along this route, also if somebody has muted it."""
        source = data['inputs'].get(route['from']) or data['buses'][route['from']]
        return source['state'] == 'playing' and route['reason'] is None

    # Reading

    def _show(self, name, one):
        shown = {key: value for key, value in one.items() if not key.startswith('_')}
        if name == 'inputs' and one['player'] and one['player']['track']:
            shown = copy.deepcopy(shown)
            shown['player']['track']['positionMs'] = self._position(one)
            if one['player']['sleep']:
                shown['player']['sleep'] = {'leftMs': max(0, int((one['player']['sleep']['until'] - self.clock()) * 1000))}
        if name == 'routes' and one['fade']:
            shown.update(gain=self._gain(one), fade={**one['fade'], 'leftMs': self._left(one)})
        return shown

    def state(self, body=None):
        self.tick()
        with self.lock:
            now, cursor, lists = self.clock(), (body or {}).get('cursor'), (body or {}).get('lists', LISTS)
            self.pages = {key: kept for key, kept in self.pages.items() if kept[0] > now}
            if not cursor:
                pages, size = [{}], 0
                for name in lists:
                    for one in self.data[name].values():
                        entry = small(name, self._show(name, one))
                        size += len(json.dumps(entry)) + 2
                        if size > PAGE:
                            pages.append({})
                            size = len(json.dumps(entry)) + 2
                        pages[-1].setdefault(name, []).append(entry)
                cursor = f'{secrets.token_hex(4)}.0'
                self.pages[cursor.split('.')[0]] = now + PAGE_SECONDS, {'engineInstance': self.instance, 'at': self.at(lists), **self.beside(), 'right': self.right}, pages
            key, _, place = cursor.partition('.')
            if key not in self.pages or not place.isdigit() or int(place) >= len(self.pages[key][2]):
                raise Refused('cursor_expired', 'cursor')
            _, head, pages = self.pages[key]
            self.pages[key] = now + PAGE_SECONDS, head, pages
            return {**head, **pages[int(place)], **({'nextCursor': f'{key}.{int(place) + 1}'} if int(place) + 1 < len(pages) else {})}

    def whole_since(self, count, lists=LISTS):
        """Whole entries of what changed since then. For a new client, or one that was away or slow."""
        with self.lock:
            changed = {name: [{**small(name, self._show(name, one)), 'whole': True} for id, one in self.data[name].items() if self.changed_at[name, id] > count] for name in lists}
            removed = {name: [id for (where, id), when in self.gone_at.items() if where == name and when > count] for name in lists}
            return self._news(changed, removed if count >= 0 else {}, count)

    def changed_since(self, count, lists=LISTS):
        """Only the fields that changed since then, or None if that is too long ago."""
        with self.lock:
            if count not in self.snapshots:
                return None
            old, changed, removed = self.snapshots[count], {}, {}
            for name in lists:
                changed[name] = []
                for id, one in self.data[name].items():
                    if id not in old[name]:
                        changed[name].append({**small(name, self._show(name, one)), 'whole': True})
                    elif visible(old[name][id]) != visible(one) and (change := difference(name, old[name][id], one, self._show(name, one))):
                        changed[name].append(change)
                removed[name] = [id for id in old[name] if id not in self.data[name]]
            return self._news(changed, removed, count)

    def _news(self, changed, removed, count):
        """Without what is empty."""
        news = {'changed': {name: entries for name, entries in changed.items() if entries}, 'removed': {name: ids for name, ids in removed.items() if ids}}
        return {**{name: part for name, part in news.items() if part}, **(self.beside() if self.setup[0] > count else {})}

    def changes(self, body):
        end, lists = time.monotonic() + body.get('timeoutMs', 25000) / 1000, body.get('lists', LISTS)
        with self.lock:
            while True:
                self.tick()
                count = self.count_of(body['at'], lists)
                news = None if count is None else self.changed_since(count, lists)
                if news is None or len(json.dumps(news)) > PAGE:
                    return {'at': self.at(lists), 'resync': True}
                if news:
                    return {'from': body['at'], 'at': self.at(lists), **news}
                if (left := end - time.monotonic()) <= 0:
                    return {'at': body['at']}
                self.lock.wait(min(left, 0.5))

    def browse(self, body):
        id = body.get('id', 'root')
        if id not in LIBRARY:
            raise Refused('not_found', 'id', id)
        title, items = LIBRARY[id]
        return {'id': id, 'title': title, 'nextCursor': None, 'truncated': False,
                'items': [{'id': one, 'kind': kind, 'title': name, 'lasting': False, **self._kept(one)} for one, kind, name in items]}

    def _kept(self, book):
        with self.lock:
            self.tick()
            return {'placeMs': (self.places[book][0] - 1) * CHAPTER_MS + self.places[book][1]} if book in self.places else {}

    def details(self, body):
        one = self.data['inputs'].get(body['id']) or self.data['outputs'].get(body['id'])
        if not one:
            raise Refused('not_found', 'id', body['id'])
        return {'id': one['id'], 'health': one['health'], 'events': [], 'counters': [{'key': 'frames_lost', 'label': 'Lost frames', 'value': 0}], 'refused': None}

    def log(self, body=None):
        return {'entries': self.history[::-1][:500], 'nextCursor': None}

    # Allowed addresses at home. The fake looks no name up.

    def addresses_(self, body, client, name):
        return {'addresses': list(self.addresses.values()), 'refused': self.refused[::-1]}

    def allow_address(self, body, client, name):
        host, port = body['host'].lower().rstrip('.'), body.get('port')
        parts = host.split('.')
        if ':' in host and not host.startswith('[') or '..' in host or not host:
            raise Refused('not_an_address', 'host')
        if host in ('localhost', '[::1]', '[::]') or parts[0] in ('127', '0') or parts[:2] == ['169', '254']:
            raise Refused('address_never_allowed', 'host')
        if all(part.isdigit() for part in parts) and not host.startswith(('10.', '192.168.', *(f'172.{n}.' for n in range(16, 32)))):
            raise Refused('address_not_needed', 'host')
        for one in self.addresses.values():
            if (one['host'], one['port']) == (host, port):
                return {**done(False), 'id': one['id']}
        if len(self.addresses) >= 64:
            raise Refused('no_capacity')
        id = self._new('adr')
        self.addresses[id] = {'id': id, 'host': host, 'port': port, 'addedBy': name, 'time': int(time.time() * 1000)}
        self._new_setup()
        self._note(client, name, 'allow_address', id)
        return {**done(True), 'id': id}

    def _note(self, client, name, operation, id, kind='address'):
        self.history.append({'at': self.at(), 'time': int(time.time() * 1000), 'client': client, 'clientName': name, 'operation': operation,
                             'changes': [{'kind': kind, 'id': id, 'from': None, 'to': None}]})

    def remove_address(self, body, client, name):
        one = self.addresses.get(body['id'])
        if not one:
            raise Refused('not_found', 'id', body['id'])
        plays = [id for id, thing in self.data['inputs'].items() if thing['state'] in ('playing', 'paused') and self.allowed(thing.get('_source') or {}) == one['id']]
        if not body.get('check'):
            del self.addresses[one['id']]
            new = copy.deepcopy(self.data)
            for id in plays:
                self._stop(new['inputs'][id])
                new['inputs'][id].update(state='failed', reason='host_not_allowed')
            self._settle(new)
            self._commit(new, self.data)
            self._new_setup()
            self._note(client, name, 'remove_address', one['id'])
        return {**done(not body.get('check', False)), 'interrupted': plays}

    def allowed(self, source):
        """The id of the entry that allows this URL, or None."""
        url = urlsplit(source.get('url', ''))
        for one in self.addresses.values():
            if url.hostname == one['host'].strip('[]') and (one['port'] or {'http': 80, 'https': 443}.get(url.scheme)) == (url.port or {'http': 80, 'https': 443}.get(url.scheme)):
                return one['id']

    # Changing

    def write(self, operation, body, client='client-1', name='Synthetic client', late=0, line=None):
        """apply, transport and output, with the rules for a requestId. `late`: so many milliseconds longer under way than usual.
        `line`: over which connection or stream it came, and when it was sent there."""
        with self.lock:
            self.tick()
            other, self.meanwhile = self.meanwhile, []
            if other:  # Between the picture and the tap.
                self.write('apply', {'changes': other}, 'somebody-else', 'Somebody else')
            for key in [key for key, (when, *_) in self.requests.items() if self.clock() - when > KEEP_SECONDS]:
                del self.requests[key]
            asked = {name: body.get(name) for name in ('requestId', 'engineInstance', 'ask', 'ageMs')}
            body = {name: value for name, value in body.items() if name not in asked}
            told, key = asked['ageMs'] or 0, (client, asked['requestId'])
            missing = asked['requestId'] and asked['ageMs'] is None and not body.get('check')
            age = told + late
            waited = late or told >= NOW_MS  # Otherwise it is a wish of now. Its real age still counts within its own connection.
            changes = body.get('changes', [{'kind': operation, **body}])
            wishes = self._wishes(changes)
            ask, keep = asked['ask'] or age > AGE_MS and any(kind != 'quiet' for kind, _ in wishes), asked['requestId'] and not body.get('check')
            content, now = json.dumps([operation, body], sort_keys=True), self.clock()
            wished, self.wish_age = now - age / 1000, age
            line = line and (line[0], line[1] - told, *line[2:])
            self.of_now = bool(asked['requestId']) and wished >= self.began  # Only such a command brings back what is silent after a crash.
            if keep:
                if asked['engineInstance'] != self.instance:
                    raise Refused('outcome_unknown')
                if key in self.requests:
                    _, before, answer, ready = self.requests[key]
                    if before != content:
                        raise Refused('request_id_reused', 'requestId')
                    if answer is None and not ask and told <= ready:  # Sent before somebody was told that it had not arrived.
                        raise Refused('cancelled')
                    if answer is not None and now < ready:
                        raise Refused('still_working')
                    if isinstance(answer, Refused):
                        raise answer
                    if answer is not None:
                        return {**answer, 'repeated': True}
                if missing and any(kind != 'quiet' for kind, _ in wishes):
                    raise Refused('invalid_request', 'ageMs')  # The id is not kept.
                if ask:
                    self.requests[key] = now, content, None, max(told, self.requests[key][3] if key in self.requests else 0)
                    raise Refused('not_received')
            elif ask and not body.get('check'):
                raise Refused('not_received')  # Too old, and nobody can ask what became of it.
            try:
                if any(self._newer(thing, client, line, waited and wished - (WAY_SECONDS if kind == 'loud' else 0), wished) for kind, things in wishes if kind != 'quiet' for thing in things):
                    raise Refused('newer_command')
                # What only makes quieter is done all the same, but if it is late, it raises nothing by the way.
                self.late = 'invalid_request' if missing else 'not_received' if age > AGE_MS else 'newer_command' if any(
                    self._newer(thing, client, line, waited and wished, wished) for _, things in wishes for thing in things) else None
                answer = getattr(self, f'_{operation}')(body, client, name)
                if not body.get('check'):
                    if missing:
                        self._age_missing(answer)
                    silent = all(kind == 'quiet' for kind, _ in wishes)
                    for thing in {thing for kind, things in wishes if kind != 'add' for thing in things}:
                        mine = self.last.setdefault(thing, {})
                        for old in [old for old, (when, *_) in mine.items() if now - when > KEEP_SECONDS]:
                            del mine[old]
                        where = client, line and line[0]  # Two tabs of one browser are two lines.
                        when, there, _ = mine.get(where, (wished, None, False))
                        # They can arrive in another order.
                        if line[1] >= there[1] if line and there and there[0] == line[0] else wished >= when:
                            mine[where] = wished, line, silent
            except Refused as refused:
                answer = refused
                if self.found and not body.get('check'):  # Nothing is done, but everybody sees why now.
                    new = copy.deepcopy(self.data)
                    new['inputs'][self.found[0]]['reason'] = self.found[1]
                    self._settle(new)
                    self._commit(new, self.data)
            finally:
                self.late = self.found = None
            if keep and not (isinstance(answer, Refused) and answer.code == 'invalid_request' and answer.field == 'ageMs'):
                self.requests[key] = now, content, answer, now + self.slow
                self.slow = 0
            if isinstance(answer, Refused):
                raise answer
            return answer

    def _newer(self, thing, client, line, since, wished):
        """Whether something newer was wished there. In one connection only the order of sending counts. At the same time what is
        quieter counts as newer, except in a WebSocket, where they come in that order."""
        for (who, _), (when, there, quiet) in self.last.get(thing, {}).items():
            if line and there and there[0] == line[0]:
                if there[1] > line[1] or there[1] == line[1] and quiet and len(line) == 2:
                    return True
            elif since and (when > (since if who != client else wished) or when == wished and quiet):  # A wish of now has nothing newer.
                return True
        return False

    @staticmethod
    def _age_missing(answer):
        one = next(iter(answer.get('results', [])), answer)
        one.setdefault('warning', {'code': 'age_missing', 'message': API['warnings']['age_missing']})

    def _falls(self, route):
        fade = route['fade'] and route['_fade']
        return bool(fade) and (fade['to'] is None or fade['to'] < self._gain(route))

    def _risen(self, new):
        """Whether anything is heard now that was not, or louder."""
        def heard(data):
            return {(one['from'], one['to']): self._gain(one) for one in data['routes'].values() if self._sounds(data, one)}
        before = heard(self.data)
        return any(gain > before.get(pair, -901) for pair, gain in heard(new).items())

    def _wishes(self, changes):
        """For each change (kind, things). `loud` can start sound, `value` sets one louder or otherwise, `quiet` is always done.
        The things are what a newer wish could be about: rooms and players, or one value of a room, a route or a player."""
        made, wishes = {f"ref:{change['ref']}": change['outputs'] for change in changes if change['kind'] == 'createGroup' and 'ref' in change}, []
        groups, outputs, routes = self.data['groups'], self.data['outputs'], self.data['routes']

        def rooms(id):
            return made.get(id) or (groups[id]['outputs'] if id in groups else [id])
        for change in changes:
            action = change.get('action', change['kind'])
            if action == 'dequeue' and change.get('all'):
                wishes.append(('quiet', {('list', change['input'])}))
            ends = [route for route in routes.values() if route['id'] == change.get('route') or route['from'] == change.get('from') and route['to'] in rooms(change.get('to'))]
            values, louder = set(), False
            if action in ('output', 'setVolume') and 'percent' in change:
                values = {('volume', id) for id in rooms(change.get('id') or change.get('output'))}
                louder = not change.get('onlyDown') and change['percent'] > max((outputs[id]['volume'] or 0 for _, id in values if id in outputs), default=0)
            elif action in ('repeat', 'shuffle', 'sleep'):
                values, louder = {(action, change.get('input'))}, True
            elif action in ('setRoute', 'fade', 'route'):
                mute = change.get('mute', False if action == 'fade' and 'gain' in change else None)  # A fade to a gain is heard.
                values = {(name, route['id']) for route in ends for name, one in (('gain', change.get('gain', 0 if action == 'fade' else None)), ('mute', mute)) if one is not None}
                # Another level could stop or delay what is getting quieter. Only `onlyDown` cannot.
                louder = mute is False or not change.get('onlyDown') and any(
                    self._gain(route) < change.get('gain', -900) or ('gain' in change or action == 'fade') and (self._falls(route) or route['mute'] and action == 'fade') for route in ends)
            elif action == 'crossfade':  # The old sound gets quieter from now on, and an older command must know it.
                wishes.append(('quiet', {('gain', route['id']) for route in routes.values() if route['from'] in (change['out'], change['in']) and route['to'] in rooms(change['to'])}))
            if action == 'sleep' and change['afterMs'] is not None:
                wishes.append(('add', {change['input']}))  # Whoever did something with this player since is awake.
            if values:
                wishes.append(('value' if louder else 'quiet', values))
            if action in ('enqueue', 'moveQueued'):
                wishes.append(self._added(change, rooms))
                continue
            if action not in COUNTED or action == 'setGroup' and not set(change.get('outputs', change.get('add', []))) - set(rooms(change['group'])):
                continue
            found, open_ones = set(), [route['to'] for route in ends if 'route' in change] + [change[name] for name in ('input', 'output', 'to', 'id', 'from', 'group') if isinstance(change.get(name), str)]
            open_ones += change.get('outputs', change.get('add', [])) if action == 'setGroup' else []
            while open_ones:
                if (id := open_ones.pop()) not in found:
                    found.add(id)
                    open_ones += [*rooms(id), *(route['to'] for route in routes.values() if route['from'] == id)]
                    if id in outputs and isinstance(outputs[id]['members'], list):
                        open_ones += outputs[id]['members']
            for id in found & set(outputs):
                found.update(one['id'] for one in Batch(self, self.data, {}, '', '').sources_of(id) if one['player'])
            if action in ('play', 'playHere') and change.get('source'):
                wishes.append(('quiet', {('list', id) for id in found & set(self.data['inputs'])}))
            begins = action != 'setRoutes' or any(not any(route['from'] == source and route['to'] == to and route['reason'] in (None, 'silent_after_crash') for route in routes.values()) for source in change['from'] for to in rooms(change['to']))
            wishes.append(('quiet' if action in QUIET or not begins else 'loud', found))
        return wishes

    def _added(self, change, rooms):
        """Adding to a list. Only what emptied the list since then is newer; what begins a sound counts as such."""
        ids = {change['input']} if 'input' in change else {route['from'] for route in self.data['routes'].values() if route['to'] in rooms(change['output'])}
        players = [self.data['inputs'][id] for id in ids if id in self.data['inputs'] and self.data['inputs'][id]['player']]
        if change['kind'] == 'enqueue' and (change['at'] == 'now' or not any(one['_list'] and not one['_over'] for one in players)):
            return 'loud', ids | set(rooms(change['output']) if 'output' in change else [route['to'] for route in self.data['routes'].values() if route['from'] in ids])
        return 'add', {('list', id) for id in ids}

    def _transport(self, body, client, name):
        change = {'kind': 'transport', **body}
        answer = self._run([change], client, name, 'transport')
        word = 'not_guarded_yet' if self.disk_slow == 'not_guarded' else 'not_saved_yet'
        late = {'code': word, 'message': API['warnings'][word]} if self.disk_slow and body['action'] == 'stop' and answer.get('changed', True) else None  # The last in rank.
        return {**short({'changed': answer.get('changed', True), 'warning': answer['results'][0].get('warning') or late}), **{key: answer[key] for key in ('silenced',) if key in answer}}

    def _output(self, body, client, name):
        if 'correctionMs' in body:
            self.needs('setup')
            raise Refused('unsupported', 'correctionMs', body['id'])
        if 'expect' in body and any(self._louder(id, body['percent']) for id in self._rooms(body['id'])):  # Whoever makes nobody louder needs no picture.
            self._expected(body['expect'])
        answer = self._run([{'kind': 'setVolume', 'output': body['id'], 'percent': body['percent'], **{key: body[key] for key in ('onlyDown', 'from') if key in body}}], client, name, 'output')
        # Also when the device has not said yet what it took.
        return {**done(answer['results'][0].get('changed', True)), **{key: answer['results'][0][key] for key in ('volumes',) if key in answer['results'][0]}}

    def needs(self, right):
        if RIGHTS.index(right) > RIGHTS.index(self.right):
            raise Refused('forbidden')

    def _apply(self, body, client, name):
        self._expected(body.get('expect', {}))
        return self._run(body['changes'], client, name, 'apply', body.get('check', False), body.get('forUndo', False))

    def _expected(self, expect):
        for id, revision in expect.items():
            if id in self.data['routes']:
                raise Refused('invalid_request', 'expect', id)
            one = next((self.data[where][id] for where in ('inputs', 'outputs', 'buses', 'groups') if id in self.data[where]), None)
            if not one or one['revision'] != revision:
                raise Refused('stale', 'expect', id, one and self._now_there(self.data, id))

    def _rooms(self, id):
        return self.data['groups'][id]['outputs'] if id in self.data['groups'] else [id]

    def _louder(self, id, percent):
        return id in self.data['outputs'] and (Batch.wanted(self.data['outputs'][id]) or 0) < percent

    def _run(self, changes, client, name, operation, check=False, undo=False):
        keep = self.number, self.tracks, dict(self.made_for)
        new, refs, results, seen = copy.deepcopy(self.data), {}, [], []
        quieter = []  # For each change, whether it made live sound quieter.
        try:
            for place, change in enumerate(changes):
                before = copy.deepcopy(new)
                try:
                    batch = Batch(self, new, refs, client, name)
                    id, warning = batch.do(change)
                except Refused as refused:
                    refused.change = place
                    raise
                self._settle(new, place == len(changes) - 1)
                quieter.append(self._quieter(before, new))
                silent = (warning or {}).get('code') == 'still_silent_after_crash'  # Then only what others can see counts.
                results.append({'changed': any(visible(one) != visible(before[where].get(id_, {})) for where in LISTS for id_, one in new[where].items()) if silent else new != before, 'id': id, 'warning': warning, **({'volumes': batch.volumes} if batch.volumes else {})})
                ends = change.get('from'), change.get('to') or change.get('output')
                seen += batch.touched or [{'kind': change['kind'], 'id': id, **{key: batch.id(one) if isinstance(one, str) else None for key, one in zip(('from', 'to'), ends)}}]
        except Refused:
            self.number, self.tracks, self.made_for = keep
            raise
        if self.late and self._risen(new):  # Each change makes quieter, and all together do not.
            self.number, self.tracks, self.made_for = keep
            raise Refused(self.late, 'ageMs' if self.late == 'invalid_request' else None)
        ended = [id for id in self.data['routes'] if id not in new['routes']]
        if check:
            self.number, self.tracks, self.made_for = keep
            known = {id for name in LISTS for id in self.data[name]}
            return {'changed': False, 'results': [short({**one, 'id': one['id'] if one['id'] in known else None}) for one in results],
                    'wouldEnd': ended, 'wouldInterrupt': [id for id, one in self.data['inputs'].items() if self._ends(one, new['inputs'].get(id))]}
        was = self.data
        self._revise(new, {change['input'] for change in changes if change['kind'] == 'transport' and 'input' in change})
        for id, one in new['groups'].items():
            old = self.data['groups'].get(id)
            if not old or (old['name'], old['outputs']) != (one['name'], one['outputs']):
                one['revision'] = f'r{self.count + 1}'
        changed = self._commit(new, self.data)
        if changed:
            self.history.append({'at': self.at(), 'time': int(time.time() * 1000), 'client': client, 'clientName': name, 'operation': operation, 'changes': seen})
        answer = {**done(changed), 'results': [short(one) for one in results]}
        named = {refs.get(one.removeprefix('ref:'), one) for change in changes for one in change.values() if isinstance(one, str)} | {one['id'] for one in results}
        named |= {room for id in named if id in new['groups'] for room in new['groups'][id]['outputs']}
        if any(one['notOnDisk'] and one['id'] in named for one in new['inputs'].values()) or any(one['notOnDisk'] and (one['id'] in named or {one['from'], one['to']} <= named) for one in new['routes'].values()) \
                or self.kept and any(one['temporary'] and id not in was['inputs'] for id, one in new['inputs'].items()):
            answer['saved'] = 'not_on_disk'
        elif self.disk_slow and changed and self._quieter(was, new):
            answer['saved'] = 'still_saving'
        if operation == 'apply' and changed and self.disk_slow == 'not_guarded':
            # Not even the note in memory: at the first result that made live sound quieter and has no warning before it in rank.
            free = [one for one, less in zip(answer['results'], quieter) if less and 'warning' not in one]
            if free:
                free[0]['warning'] = {'code': 'not_guarded_yet', 'message': API['warnings']['not_guarded_yet']}
        if any(change.get('action') == 'stop' for change in changes):
            silent = [id for id in was['outputs'] if self._sound(was, id) and not self._sound(new, id)]
            answer |= {'silenced': silent} if silent else {}
        if undo:
            answer['began'] = [id for id in new['routes'] if id not in was['routes']]
            answer['ended'] = [{key: was['routes'][id][key] for key in ('id', 'from', 'to', 'gain', 'mute', 'reason') if was['routes'][id][key] is not None} for id in ended]
            answer['revisions'] = {id: one['revision'] for where in ('inputs', 'outputs', 'buses') for id, one in new[where].items() if id not in was[where] or was[where][id]['revision'] != one['revision']}
        return answer

    @staticmethod
    def _sound(data, id):
        return any(route['to'] == id and Engine._sounds(data, route) for route in data['routes'].values())

    @staticmethod
    def _quieter(old, new):
        """Whether live sound got quieter: only that has to survive a power cut at once."""
        def live(data):
            return {(one['from'], one['to']): -10_000 if one['mute'] else one['gain'] for one in data['routes'].values() if one['from'] in data['inputs'] and not data['inputs'][one['from']]['player']}
        before, now = live(old), live(new)
        return any(now.get(pair, -10_000) < gain for pair, gain in before.items())

    @staticmethod
    def _reached(data, id):
        """Every output behind this input or bus, also one that is muted or missing: whoever turns it on is heard there."""
        found, open_ones = set(), [id]
        while open_ones:
            at = open_ones.pop()
            for to in {route['to'] for route in data['routes'].values() if route['from'] == at} - found:
                found.add(to)
                open_ones.append(to)
        return sorted(found & set(data['outputs']))

    def _revise(self, new, told=()):
        """`told`: the inputs that a command spoke to. Of the others only the rooms count, never the next title or the end of a list."""
        for id, one in new['inputs'].items():
            old = self.data['inputs'].get(id)
            if not old or self._reached(new, id) != self._reached(self.data, id) or old.get('_source') != one.get('_source') or old['state'] != one['state'] and (id in told or one.get('_told')):
                one['revision'] = f'r{self.count + 1}'
            one.pop('_told', None)
        for where in ('outputs', 'buses'):
            for id, one in new[where].items():
                if self._heard(new, id) != self._heard(self.data, id):
                    one['revision'] = f'r{self.count + 1}'

    @staticmethod
    def _now_there(data, id):
        if id in data['inputs']:
            return {'state': data['inputs'][id]['state'], 'outputs': Engine._reached(data, id), 'revision': data['inputs'][id]['revision']}
        one = next(data[name][id] for name in ('outputs', 'buses', 'groups') if id in data[name])
        there = {'routes': sorted(route['id'] for route in data['routes'].values() if route['to'] == id), 'revision': one['revision']}
        return {**there, 'volume': one['volume']} if id in data['outputs'] and one['volume'] is not None else there

    @staticmethod
    def _heard(data, id):
        return sorted((route['id'], route['gain'], route['mute'], json.dumps(route['fade'])) for route in data['routes'].values() if route['to'] == id)

    @staticmethod
    def _ends(old, new):
        """Whether the music that a player plays now would stop."""
        if not old['player'] or old['state'] not in ('playing', 'starting'):
            return False
        return not new or new['state'] not in ('playing', 'starting') or new['player']['track']['trackInstance'] != old['player']['track']['trackInstance']

    # For tests: what a real home does by itself

    def pretend(self, id, **change):
        """An output: other_app=True, available=False, volume=30, sync='joining', syncInSeconds=4, exactSync='cannot', volumeUnread=True, stillHeard={'ms': 4000}. An input: sending=False. A player: starting=['out-kitchen'], or [] for playing."""
        with self.lock:
            self.tick()
            new = copy.deepcopy(self.data)
            if id in new['outputs']:
                out = new['outputs'][id]
                if 'other_app' in change:
                    out['_other'] = change['other_app']
                    out['connection'], out['reason'] = ('failed', 'other_app') if out['_other'] else ('idle', None)
                if 'available' in change:
                    out['available'] = change['available']
                    out['connection'], out['reason'] = ('idle', None) if out['available'] else ('failed', 'unreachable')
                for key in ('volume', 'sync', 'syncInSeconds', 'exactSync', 'volumeUnread'):
                    if key in change and type(change[key]) not in ((str, type(None)) if key in ('sync', 'exactSync') else (bool,) if key == 'volumeUnread' else (int, type(None))):
                        raise TypeError(key)
                    out[key] = change.get(key, out[key])
                if 'stillHeard' in change:
                    if schema.problem({'anyOf': [{'$ref': '#/defs/stillHeard'}, {'type': 'null'}]}, change['stillHeard'], API['defs']):
                        raise TypeError('stillHeard')
                    out['stillHeard'] = change['stillHeard'] and {'ms': None, **change['stillHeard']}
                if 'volume' in change:
                    out.pop('_keep', None)  # Somebody turned the speaker itself.
                    out['_wanted'] = None
                if 'steps' in change:
                    if type(change['steps']) not in (int, float) or not 0 <= change['steps'] <= 50:
                        raise TypeError('steps')
                    out['_steps'] = change['steps']
                if change.get('reports') is True and out.get('_wanted') is not None:
                    out['volume'], out['_wanted'] = min(100, round(round(out['_wanted'] / out['_steps']) * out['_steps'])), None
            else:
                one = new['inputs'][id]
                if 'file' in change:  # What is wrong with the song that plays, or None: it is well again.
                    if not one['player'] or change['file'] not in (None, *FILE):
                        raise TypeError('file')
                    one['_file'] = change['file']
                    if change['file']:
                        self._unread(one, change['file'])
                elif 'starting' in change:
                    if not one['player'] or not one['player']['track'] or not isinstance(change['starting'], list) or set(change['starting']) - set(new['outputs']):
                        raise TypeError('starting')
                    self.starting(one, change['starting'], change.get('startsInMs'))
                else:
                    begins = change['sending'] and one['state'] != 'playing'
                    one['_away'] = None if change['sending'] else one.get('_away') or self.clock()
                    if change['sending']:
                        one.pop('_ago', None)
                    one['state'], one['reason'], one['forMs'] = ('playing', None, None) if change['sending'] else ('waiting', 'input_lost', 0)
                    if begins:
                        self.by_itself(new, one)
            self._settle(new)
            self._commit(new, self.data)

    def lose_music(self, word):
        """The drive with the music is lost, with this word, or is back: None. Nothing starts by itself then."""
        if word not in (None, *DRIVE):
            raise TypeError('lost')
        with self.lock:
            self.tick()
            self.library, new = word, copy.deepcopy(self.data)
            for one in new['inputs'].values():
                if word and one['kind'] == 'player' and 'url' not in (one['_source'] or {'url': None}):
                    self._unread(one, word)
            self._settle(new)
            self._commit(new, self.data)

    def _unread(self, one, word):
        """As the Pause of a person, with a reason. One that is paused already finds out only at the next Play."""
        if one['state'] not in ('playing', 'starting') or not one['player']['track']:
            return
        one['player']['track']['positionMs'] = self._position(one)
        one.update(state='paused', reason=word, waitsFor=None, startsInMs=None)
        if (one['player']['preparing'] or {}).get('state') == 'copying':
            one['player']['preparing'] = {**one['player']['preparing'], 'state': 'held'}

    def by_itself(self, new, one):
        """A line whose sender begins, with `startOn`. It never interrupts, and not where somebody pressed Stop."""
        line = self.lines.get(one['id'])
        if not line or not line['enabled'] or not line['startOn']:
            return
        batch = Batch(self, new, {}, '', '')
        rooms = new['groups'][line['startOn']]['outputs'] if line['startOn'] in new['groups'] else [line['startOn']]
        for id in rooms:
            busy = any(source['state'] in ('playing', 'starting', 'paused') for source in batch.sources_of(id) if not source['temporary']) if id in new['outputs'] else True
            if not busy and id not in (one['pausedByStop'] or []):
                batch.connect(one, new['outputs'][id], wished=False)

    def starting(self, one, waits, after=None):
        """Accepted, and not heard yet. Without anything to wait for, it plays."""
        track = one['player']['track']
        track['positionMs'] = self._position(one)
        one.update(state='starting' if waits or after else 'playing', reason=None, waitsFor=waits or None, startsInMs=after, _since=self.clock())

    def restart(self, crash=False):
        """As the text says: routes stay, live lines go on, players stop, a requestId is forgotten. `crash`: something that
        makes live sound quieter was not saved yet, so every live line stays silent until somebody wants it."""
        with self.lock:
            new = copy.deepcopy(self.data)
            for id in [id for id, route in new['routes'].items() if route['notOnDisk']]:
                del new['routes'][id]
            for one in [one for one in new['inputs'].values() if one['notOnDisk']]:
                Batch(self, new, {}, '', '').drop(one['id'])
            for route in new['routes'].values():
                if crash and route['from'] in new['inputs'] and not new['inputs'][route['from']]['player']:
                    route['_held'] = True
            self.began = self.clock()
            for one in list(new['inputs'].values()):
                if one['temporary']:
                    Batch(self, new, {}, '', '').drop(one['id'])
                elif one['player']:
                    one['player']['modes'].update(repeat='off', shuffle=False)
                    if one['state'] != 'stopped':
                        self._stop(one)
                    one['_list'], one['_at'], one['_over'] = [], 0, False
                    one['player']['queue'] = None
            self.searched = None
            for route in new['routes'].values():
                route['_lost'] = True
                if route['fade']:
                    route['_fade']['ms'] = 0  # A fade that ran is at its end.
            self._settle(new)
            self._commit(new, self.data)
            for one in self.data['inputs'].values():
                if one.get('_away') is not None:
                    one['_away'] = self.clock()  # The time begins anew.
                    one['_ago'] = True  # But it did not break off just now.
            self.instance = secrets.token_urlsafe(16)  # 128 random bits, as in api/app-wire.
            self.snapshots, self.gone_at, self.start = {self.count: self.data}, {}, self.count
            self.requests.clear()
            self.lock.notify_all()


class Batch(listing.Changes):
    """One list of changes, on a copy."""

    def __init__(self, engine, data, refs, client, name):
        self.engine, self.data, self.refs, self.client, self.name = engine, data, refs, client, name
        self.touched = []  # For the history: each player and route that a stop or pause by room touched.
        self.volumes = None  # What a change of the volume set, for its answer.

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

    def connect(self, source, to, wished=True, **settings):
        channels = (source['channels'], to['channels'])
        if None not in channels and channels[0] > channels[1] and channels[0] != 1:
            raise Refused('format_unsupported', 'to', to['id'])
        route = self.between(source['id'], to['id'])
        if not route:
            if to['id'] in self.data['buses'] and self.leads(to['id'], source['id']):
                raise Refused('loop', 'to', to['id'])
            route = {'id': self.engine._new('rt'), 'from': source['id'], 'to': to['id'], 'media': ['audio'], 'gain': 0, 'mute': False, 'fade': None,
                     'state': 'stopped', 'reason': None, 'notOnDisk': False}
            self.data['routes'][route['id']] = route
            route['notOnDisk'] = bool(self.engine.kept) and not source.get('temporary')
            before = next((one for one in self.engine.data['routes'].values() if one['from'] == source['id'] and one['to'] == to['id']), {})
            route['_held'] = before.get('_held', False)  # Taken away and made anew in one list: it was silent before, and stays so.
        if settings:
            self.still(route, both='gain' not in settings)
        route.update(settings, _lost=False)
        if wished:  # Somebody wants it there again, also through a bus.
            there = {to['id'], *(one['to'] for one in self.onward(to['id']))}
            for one in self.sources(source['id']):
                one['pausedByStop'] = [id for id in one['pausedByStop'] or [] if id not in there] or None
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
            health=OK, player={'track': None, 'queue': None, 'modes': {'repeat': 'off', 'shuffle': False, 'applies': True}, 'tags': None, 'preparing': None, 'skipped': None, 'sleep': None},
            _list=[], _at=0, _over=False, _revision='q0', _since=0, _source=None, _sleeps=True, **more)
        return self.data['inputs'][id]

    # One method for each kind of change

    def wake(self, id):
        """Somebody wants exactly this line exactly here. False: it is silent after a crash, and this wish may be older."""
        route = self.data['routes'][id]
        if route.get('_held') and self.engine.of_now:
            route['_held'] = False
        return not route.get('_held')

    def lasts(self):
        """Only lasting set-up is refused while the disk is."""
        if self.engine.kept:
            raise Refused('settings_not_kept')

    def createInput(self, change):
        if not change.get('temporary') and change['inputKind'] != 'announcement':
            self.lasts()
        if 'url' in change.get('source', {}):
            self.source(change['source'])
        one = self.player(change['name'], temporary=change.get('temporary', False) or change['inputKind'] == 'announcement')
        one['kind'] = change['inputKind']
        one['whenUnheard'] = change.get('whenUnheard', 'pause' if change['inputKind'] == 'player' else 'continue')
        one['_source'] = change.get('source')
        if 'duck' in change:
            one['duck'] = {'downMs': 300, 'upMs': 1000, **change['duck']}
        return one['id']

    def createBus(self, change):
        self.lasts()
        id = self.engine._new('bus')
        self.data['buses'][id] = {'id': id, 'name': change['name'], 'media': ['audio'], 'channels': change.get('channels', 2), 'createdBy': self.name,
                                  'state': 'stopped', 'reason': None, 'revision': 'r0'}
        return id

    def createGroup(self, change):
        self.lasts()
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
        if one.get('_book') and one.get('_jumped') and one['player']['track']:
            self.engine._keep(one, self.engine._position(one))
        self.drop(id)
        return id

    def route(self, change):
        source, to = self.find(change, 'from', 'inputs', 'buses'), self.find(change, 'to', 'outputs', 'buses', 'groups')
        settings = {key: change[key] for key in ('gain', 'mute') if key in change}
        ids, warning = [], None
        for one in [to['id']] if to['id'] in self.data['buses'] else self.outputs(to):
            target = self.data['buses'].get(one) or self.data['outputs'][one]
            new = not self.between(source['id'], one)
            if one in self.data['outputs'] and not source.get('temporary') and not new and change.get('ifBusy') == 'replace':
                self.free(one, 'replace', source['id'])  # "Only this here" counts for a route that exists too.
            if one in self.data['outputs'] and new:
                if not source.get('temporary'):
                    self.free(one, change.get('ifBusy', 'refuse'), source['id'])
                if target['members'] == 'unknown':
                    warning = {'code': 'members_unknown', 'message': API['warnings']['members_unknown']}
                elif target['members'] and any(self.between(source['id'], member) for member in target['members']):
                    raise Refused('group_member', 'to', one)
            ids.append(self.connect(source, target, **settings))
            if not change.get('mute') and not self.wake(ids[-1]):
                warning = {'code': 'still_silent_after_crash', 'message': API['warnings']['still_silent_after_crash']}
        return None if to['id'] in self.data['groups'] else ids[0], warning

    def named(self, change):
        if 'route' in change:
            route = self.data['routes'].get(change['route'])
            return [route] if route else []
        source, to = self.find(change, 'from', 'inputs', 'buses'), self.find(change, 'to', 'outputs', 'buses', 'groups')
        return [route for one in (to['outputs'] if to['id'] in self.data['groups'] else [to['id']]) if (route := self.between(source['id'], one))]

    def still(self, route, both=True):
        """Setting a route ends its fade, at the gain of this moment. Of a crossfade it ends both sides, and both routes stay;
        with a gain of its own only this one, and the other side goes on alone."""
        route.pop('_cross', None)
        pair = route['fade'] and route['_fade'].get('pair')
        for one in self.data['routes'].values():
            if one['fade'] and (one is route or both and pair and one['_fade'].get('pair') == pair):
                one.update(gain=self.engine._gain(one), fade=None)

    def setRoute(self, change):
        routes = self.named(change)
        if not routes:
            raise Refused('not_found', 'route', change.get('route'))
        for route in routes:
            if change.get('onlyDown'):
                self.lower(route, change['gain'])
                continue
            self.still(route, both='gain' not in change)
            route.update({key: change[key] for key in ('gain', 'mute') if key in change})
        return self.only(change, routes)

    def lower(self, route, gain):
        """Never louder than now. A fade that ends no higher goes on from there, in the time that it has left."""
        engine, level = self.engine, min(gain, self.engine._gain(route))
        route.pop('_cross', None)
        if route['fade'] and (route['_fade']['to'] is None or route['_fade']['to'] <= level):
            left = engine._left(route)
            route['_fade'].update({'from': level, 'since': engine.clock(), 'ms': left})
            route['fade']['leftMs'] = left
            return
        if route['fade'] and (pair := route['_fade'].get('pair')):
            for one in self.data['routes'].values():
                if one is not route and one['fade'] and one['_fade'].get('pair') == pair:
                    one['_fade']['alone'] = True  # The old sound goes on to its end.
        route.update(gain=level, fade=None)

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
        idle = lambda one: one['state'] in ('stopped', 'failed') and (one['player']['preparing'] or {}).get('state') not in ('copying', 'held')
        if all(one == sources[0] for one in sources) and len(sources[0]) == 1 and players.get(first, {}).get('kind') == 'player':
            own = players[first]  # Rule 1: joined rooms stay together.
        else:
            own = players.get(self.engine.made_for.get(to['id']))
            if own and any(route['from'] == own['id'] and route['to'] not in rooms for route in self.data['routes'].values()):
                own = None  # It plays elsewhere now.
            if own and 'source' in change and not idle(own) and not any(route['from'] == own['id'] for route in self.data['routes'].values()):
                own = None  # A paused one is left alone, so a place in a book is not lost without a question.
        id = own and own['id']
        others = [room for room, there in zip(rooms, sources) if there - {id}]
        ready = own and all(id in there for there in sources)
        if others and mode == 'refuse' and not (ready and 'source' not in change):
            raise Refused('output_busy', 'ifBusy', others[0], self.engine._now_there(self.data, others[0]))
        if 'source' in change and own and not idle(own) and mode == 'mix':
            raise Refused('unsupported', 'ifBusy', own['id'])  # One player plays one thing.
        if 'source' in change and own and not idle(own) and mode != 'replace':
            raise Refused('output_busy', 'ifBusy', to['id'], self.engine._now_there(self.data, rooms[0]))
        if mode == 'replace':
            self.end([route for room in rooms for route in self.lasting(room) if route['from'] != id])
        if not own:
            own = self.player(self.title(f"{to['name']} player"))
            self.engine.made_for[to['id']] = own['id']
            own['notOnDisk'] = bool(self.engine.kept)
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
            if (host.startswith(('10.', '192.168.', '127.', 'localhost', '[')) or '.' not in host) and not self.engine.allowed(source):
                url = urlsplit(source['url'])
                self.engine.refused = [*self.engine.refused, {'host': url.hostname or host, 'port': url.port or (443 if url.scheme == 'https' else 80), 'time': int(time.time() * 1000),
                                                              'client': self.client, 'clientName': self.name}][-8:]
                raise Refused('host_not_allowed', 'source')
            return [('url', 'track', 'Synthetic stream')]
        if source['id'].startswith('many-'):
            return [(source['id'], 'track', f"Synthetic song {source['id'][5:]}")]
        if source['id'] in BOOKS:
            return BOOKS[source['id']]
        if source['id'] in LIBRARY:
            songs = [one for one in LIBRARY[source['id']][1] if one[1] == 'track']
        else:
            songs = [one for _, items in LIBRARY.values() for one in items if one[0] == source['id']]
        if not songs:
            raise Refused('not_playable', 'source', source['id'])
        return songs

    def start(self, one, source):
        songs = self.source(source)
        if self.engine.library and 'url' not in source:  # Looked at before the old sound ends.
            raise Refused(self.engine.library, 'source', one['id'])
        one['_source'], one['_file'] = {name: value for name, value in source.items() if name != 'begin'}, None
        one['state'], one['reason'] = 'playing', None
        self.take(one)
        self.engine._stop(one)
        one['state'], one['_list'], one['_at'], one['_book'], one['_revision'] = 'playing', self.engine.entries(source, songs), 0, None, self.engine._number('q')
        if one['player']['modes']['shuffle']:
            self.engine._shuffle(one, True)
        self.engine._enter(one, 0)

    def take(self, one):
        """Somebody wants to hear it now: look again whether its speakers are free."""
        routes = self.onward(one['id'])
        for route in routes:
            route['_lost'] = False
        ends = [self.data['outputs'][route['to']] for route in routes if route['to'] in self.data['outputs']]
        one.pop('_waits', None)
        if ends and one['kind'] == 'url' and all(not end['available'] and not end.get('_other') for end in ends):
            return  # Only this kind may wait for a speaker that is merely missing.
        if ends and all(end.get('_other') or not end['available'] for end in ends):
            raise Refused('output_in_use' if any(end.get('_other') for end in ends) else 'output_unavailable', 'input', ends[0]['id'])

    def onward(self, id):
        """All routes behind this input or bus, also through buses."""
        return [one for route in self.data['routes'].values() if route['from'] == id for one in (route, *self.onward(route['to']))]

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
            self.wake(id)
            route = self.data['routes'][id]
            # It begins when the new sound is there. Until then, the old one stays.
            route['_cross'] = {'out': old['id'], 'in': (route['gain'], change['ms'], change.get('curve', 'equal_power'), None if there else (None,))}
        return None if to['id'] in self.data['groups'] else id

    def room(self, change):
        """pause and stop by room: what goes to these outputs, also through buses and Google groups."""
        stop, rooms = change['action'] == 'stop', set(self.outputs(self.find(change, 'output', 'outputs', 'groups')))
        members = {id: one['members'] for id, one in self.data['outputs'].items() if one['members'] not in (None, 'unknown')}
        whole = {id for id, inside in members.items() if id not in rooms and rooms & set(inside)}
        ends = rooms | whole | {one for id in rooms for one in members.get(id, ())}
        players, live, warnings = [], False, []
        old = [route for to in sorted(ends) for route in self.to(to) if route['fade'] and route['_fade']['end']]
        if stop:  # First the out sides of crossfades: nobody chose them any more, and ending the other side would hide which they are.
            for route in old:
                self.touch(route)
                for one in self.sources(route['from']):
                    self.hush(one, ends)
            self.end(old)
            for to in ends:
                for route in self.to(to):
                    route.pop('_cross', None)  # A crossfade that still waits does not begin later.
        for to in sorted(ends):
            for route in self.to(to):
                if route in old:
                    continue
                sources = self.sources(route['from'])
                live = live or any(not one['player'] for one in sources)
                players += [one for one in sources if one['player'] and one['kind'] != 'announcement' and one not in players]
                direct = self.data['inputs'].get(route['from'])
                if stop and direct and direct['player'] and direct['kind'] != 'announcement':
                    if route['fade']:  # The louder end of the fade, so that the next music is not nearly silent.
                        fade = route['_fade']
                        self.touch(route)
                        self.still(route)
                        route['gain'] = max(one for one in (fade['from'], fade['to'], -900) if one is not None)
                elif stop:
                    self.touch(route)
                    for one in sources:
                        self.hush(one, ends)
                    self.end([route])
                    if to in whole:
                        warnings.append('whole_group')
                    for one in sources:
                        if one['kind'] == 'announcement' and not self.ends_in_a_room(one['id']):
                            self.drop(one['id'])
        players = [one for one in players if one['state'] != 'stopped']
        if not stop and live:
            if not players:
                raise Refused('unsupported', 'output', self.id(change['output']))
            warnings.append('live_goes_on')
        for one in players:
            if stop or one['state'] in ('playing', 'starting'):
                self.touched.append({'kind': 'transport', 'id': one['id'], 'from': None, 'to': None})
                self.transport({'input': one['id'], 'action': change['action']})
        if any(one['members'] == 'unknown' and id not in rooms and any(self.engine._sounds(self.data, route) for route in self.to(id)) for id, one in self.data['outputs'].items()):
            warnings.insert(0, 'may_still_play')
        return None, {'code': warnings[0], 'message': API['warnings'][warnings[0]]} if warnings else None

    def hush(self, one, stopped):
        """A line that begins here by itself stays silent, until somebody wants it here again."""
        begins = self.engine.lines.get(one['id'], {}).get('startOn')
        rooms = self.data['groups'][begins]['outputs'] if begins in self.data['groups'] else [begins]
        sounds = one['state'] == 'playing' or one.get('_away') is not None and not one.get('_ago') and self.engine.clock() - one['_away'] < BREAK_SECONDS
        if not one['player'] and sounds:
            one['pausedByStop'] = sorted({*(one['pausedByStop'] or []), *(stopped & set(rooms))}) or None

    def ends_in_a_room(self, id):
        return any(route['to'] in self.data['outputs'] or self.ends_in_a_room(route['to']) for route in self.data['routes'].values() if route['from'] == id)

    def touch(self, route):
        self.touched.append({'kind': 'route', **{key: route[key] for key in ('id', 'from', 'to')}})

    def sources_of(self, output):
        return [one for route in self.to(output) for one in self.sources(route['from'])]

    def sources(self, id):
        """The inputs behind an input or a bus."""
        if id in self.data['inputs']:
            return [self.data['inputs'][id]]
        return [one for route in self.to(id) if not (route['fade'] and route['_fade']['end']) for one in self.sources(route['from'])]

    def transport(self, change):
        if 'output' in change:
            return self.room(change)
        one, action = self.find(change, 'input', 'inputs'), change['action']
        if not one['player']:
            raise Refused('unsupported', 'action', one['id'])
        if one['kind'] == 'announcement' and action not in ('play', 'stop'):
            raise Refused('unsupported', 'action', one['id'])
        player = one['player']
        if action == 'sleep':
            self.sleep(one, change['afterMs'])
            return one['id']
        if action in ('stop', 'pause', 'play', 'resume', 'next', 'previous', 'seek'):
            self.engine._wake(one)  # Whoever does something is awake.
        if 'item' in change:
            self.next_item(one, change['item'])
            return one['id']
        if action == 'play' and (change.get('source') or one['state'] in ('stopped', 'failed')):
            if not change.get('source') and one['_list'] and 'url' not in (one['_source'] or {}):
                if self.engine.library:
                    raise Refused(self.engine.library, 'action', one['id'])
                self.begin_with(one, 0 if one['_over'] else one['_at'])
                return one['id']
            if not (source := change.get('source') or one['_source']):
                raise Refused('not_active', 'source', one['id'])
            self.start(one, source)
        elif action in ('play', 'resume'):
            if one['state'] == 'stopped':
                raise Refused('not_active', 'action', one['id'])
            if one['state'] == 'starting':
                return one['id']  # It begins already.
            if one['state'] == 'paused':
                self.readable(one, action)
                one['state'], one['reason'], one['_since'] = 'playing', None, self.engine.clock()
            self.take(one)  # Also if it counts as playing: a person asks, so look again whether the speakers are free.
        elif action == 'start_now':
            if one['state'] == 'starting':
                self.engine.starting(one, [])
        elif action == 'pause':
            if one['state'] in ('playing', 'starting'):
                player['track']['positionMs'] = self.engine._position(one)
                one.update(state='paused', waitsFor=None, startsInMs=None)
        elif action == 'stop':
            if one.get('_book') and one.get('_jumped') and player['track']:
                self.engine._keep(one, self.engine._position(one))
            self.engine._stop(one)
            if one['temporary']:
                self.drop(one['id'])  # It has ended.
        elif action == 'repeat':
            player['modes']['repeat'] = change['mode']
        elif action == 'shuffle':
            if player['modes']['shuffle'] != change['on']:
                player['modes']['shuffle'] = change['on']
                self.engine._shuffle(one, change['on'])
        elif action == 'cancel_preparing':
            player['preparing'] = None
        elif action in ('next', 'previous'):
            self.skip(one, change)
        elif not player['track']:
            raise Refused('not_active', 'action', one['id'])
        else:
            self.seek(one, change)
        return one['id']

    def readable(self, one, action=None):
        """Refuses if the music cannot be read. Of a changed file only its start can be played, by `play`."""
        library = self.engine.library if 'url' not in (one['_source'] or {'url': None}) else None
        word = library or one.get('_file')
        if word == 'file_changed' and action == 'play' and one['reason'] == word:
            one['player']['track']['positionMs'], one['_file'] = 0, None
        elif word:
            self.engine.found = one['id'], word
            raise Refused(word, 'action', one['id'])

    def skip(self, one, change):
        """From the track that the person saw. It makes only the steps from there that were not made yet."""
        track, way, seen = one['player']['track'], 1 if change['action'] == 'next' else -1, change.get('trackInstance')
        now, wanted = track and track['trackInstance'], change.get('steps', 1)
        start, before, made, then = one.get('_skipped') or (None, 0, 0, None)
        if seen is None or start != seen or then != now or before != way:
            if not track:
                raise Refused('not_active', 'action', one['id'])
            if seen not in (None, now):
                raise Refused('stale_track', 'trackInstance', one['id'])
            made = 0
        book, whole = (one['_book'], one['_at']) if one.get('_book') else None, one.get('_book') and self.engine._whole(one)
        for step in range(made, wanted):
            if one['state'] == 'stopped':
                break
            again = way < 0 and not step and self.engine._position(one) > 3000
            self.engine._step(one, 0 if again else way)
        if one['state'] == 'paused' and one['reason'] in DRIVE + FILE and way > 0:  # A person pressed it, so the next song plays.
            one['_file'] = None
            lost = self.engine.library if 'url' not in one['_source'] else None
            one['state'], one['reason'], one['_since'] = 'paused' if lost else 'playing', lost, self.engine.clock()
        track = one['player']['track']
        if book and track and book == (one['_book'], one['_at']):
            self.engine._jumped(one, whole)
        one['_skipped'] = seen and (seen, way, max(made, wanted), track and track['trackInstance'])

    def seek(self, one, change):
        track, book, engine = one['player']['track'], one.get('_book'), self.engine
        if change['trackInstance'] not in ([track['trackInstance']] if 'byMs' not in change or not book else one['_files']):
            raise Refused('stale_track', 'trackInstance', one['id'])
        if 'placeMs' in change and not book:
            raise Refused('unsupported', 'placeMs', one['id'])
        if 'back' in change and one.get('_back') is None:
            raise Refused('not_active', 'back', one['id'])
        before = engine._whole(one) if book else engine._position(one)
        end = CHAPTER_MS if book else LENGTH_MS
        if not book or 'positionMs' in change:
            track['positionMs'], one['_since'] = max(0, min(change['positionMs'] if 'positionMs' in change else before + change['byMs'], end)), engine.clock()
        else:
            engine._go(one, one['_back'] if 'back' in change else change.get('placeMs', before + change.get('byMs', 0)))
        if 'back' in change:
            one['_back'], one['_anchor'], one['_run'] = None, None, engine._whole(one)
            engine._show_back(one)
        elif book:
            engine._jumped(one, before)

    def setVolume(self, change):
        to = self.find(change, 'output', 'outputs', 'groups')
        rooms = [self.data['outputs'][one] for one in self.outputs(to)]
        down = change.get('onlyDown', False)
        self.seen(rooms, change)
        if to['id'] in self.data['outputs']:
            if 'volume' not in to['can']:
                raise Refused('unsupported', 'output', to['id'])
            if down and to['volume'] is not None and self.wanted(to) <= change['percent']:
                self.volumes = {to['id']: self.wanted(to)}
                return to['id']  # Somebody has turned it lower meanwhile.
            self.set(to, change['percent'], change['percent'])
            self.volumes = {to['id']: change['percent']}
            return to['id']
        known = [one for one in rooms if one['volume'] is not None and 'volume' in one['can']]
        if not known:
            raise Refused('unsupported', 'output', to['id'])
        loudest = max(one.get('_keep', one['volume']) for one in known)
        for one in known:  # Each has one remembered value, without rounding. 0 does not replace it, so the proportion comes back.
            wanted = change['percent'] * (one.get('_keep', one['volume']) / loudest if loudest else 1)
            if down and wanted >= self.wanted(one):
                continue
            self.set(one, round(wanted), wanted if change['percent'] else one.get('_keep', one['volume']))
        self.volumes = {one['id']: self.wanted(one) for one in known}
        return to['id']

    @staticmethod
    def set(one, percent, keep):
        """A speaker of its own mind (`steps`, for tests) says later what it took, and in its own steps."""
        one['_keep'], one['volumeUnread'] = keep, False
        if one.get('_steps'):
            one['_wanted'] = percent
        else:
            one['volume'] = percent

    @staticmethod
    def wanted(one):
        return one['volume'] if one.get('_wanted') is None else one['_wanted']

    def seen(self, rooms, change):
        """A step up counts from what the client was told last. Nothing is set if somebody has turned a room down since."""
        if 'from' not in change:
            return
        for one in rooms:
            if one['volume'] is None or 'volume' not in one['can']:
                continue
            if one['id'] not in change['from']:
                raise Refused('invalid_request', 'from', one['id'])
            if change['from'][one['id']] - self.wanted(one) > NEAR:
                raise Refused('stale', 'from', one['id'], {**self.engine._now_there(self.data, one['id']), 'volume': self.wanted(one)})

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


def call(engine, operation, body, client='client-1', name='Synthetic client', late=0, line=None):
    """Checks the request as the engine must, and answers (True, answer) or (False, error)."""
    try:
        if engine.fail:
            code, engine.fail = engine.fail, None
            raise Refused(code)
        if operation not in API['operations']:
            raise Refused('unsupported_operation')
        engine.needs(API['operations'][operation]['right'])
        if fault := schema.problem(API['operations'][operation]['request'], body, API['defs']):
            raise Refused(fault[0], fault[1] or None)
        if operation in ('apply', 'transport', 'output'):
            return True, engine.write(operation, body, client, name, late, line)
        if operation in ('addresses', 'allow_address', 'remove_address'):
            with engine.lock:
                return True, getattr(engine, 'addresses_' if operation == 'addresses' else operation)(body, client, name)
        if operation in lines.LOOKED or operation in ('search', 'queue'):
            with engine.lock:
                engine.tick()
                return True, copy.deepcopy(getattr(engine, f'do_{operation}')(body, client, name))
        if not hasattr(engine, operation):
            raise Refused('unsupported_operation')  # Most of the setup of Cassist is not in the fake yet.
        return True, getattr(engine, operation)(body)
    except Refused as refused:
        return False, refused.answer()
