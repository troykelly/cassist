# SPDX-License-Identifier: Apache-2.0
"""The list of a player, search and the sleep timer in the fake engine. Nothing is searched but the made-up library."""
import random
import time
import unicodedata

PAGE, FIRST, MOST = 64, 20, 1024
PREPARED_MS = 10_000  # So long before the end of an item, the next one counts as prepared.
FADE_SECONDS = 20
FOLDERS, SERVER = ('src-folders', 'Synthetic music'), ('src-server', 'Synthetic server')
AUTHORS = {'novel': 'Synthetic Rosa Tide', 'guide': 'Synthetic Ben Harbor'}
MATCHES = ('exact', 'begins', 'word', 'contains', 'related')


def plain(text):
    """Without capitals, accents and spaces at the ends."""
    return ' '.join(''.join(one for one in unicodedata.normalize('NFKD', text) if not unicodedata.combining(one)).casefold().split())


def match(text, title, others=()):
    """How well a title fits, or None."""
    text, title = plain(text), plain(title)
    if text == title:
        return 'exact'
    if title.startswith(text):
        return 'begins'
    if any(title[place - 1] == ' ' and title.startswith(text, place) for place in range(1, len(title))):
        return 'word'
    return 'contains' if text in title else 'related' if any(text in plain(one) for one in others) else None


class Listing:
    """A part of the engine. An entry of a list is {item, song, book, start, order}. `_at` is the place of the present one, `_over` that the list has run out."""

    def begin_listing(self):
        self.items, self.searches, self.search_slow, self.search_many, self.sleeps = 0, {}, 0, False, True

    def _number(self, prefix):
        self.items += 1
        return f'{prefix}{self.items}'

    def entries(self, source, songs):
        """A folder comes as its files, a book as one."""
        if source.get('id') in self.BOOKS:
            title = next(one[2] for one in self.LIBRARY['books'][1] if one[0] == source['id'])
            return [{'item': self._number('i'), 'song': (source['id'], 'book', title), 'book': source['id'], 'start': source.get('begin') == 'start', 'order': 0}]
        return [{'item': self._number('i'), 'song': song, 'book': None, 'start': False, 'order': place} for place, song in enumerate(songs)]

    def _songs(self, one):
        return self.BOOKS[one['_book']] if one.get('_book') else [entry['song'] for entry in one['_list']]

    def _enter(self, one, at):
        """Begins with this entry of the list. A book goes on where it was last heard."""
        if one.get('_book') and one.get('_jumped') and one['player']['track']:
            self._keep(one, self._position(one))
        entry = one['_list'][at]
        if at < one['_at'] or one['_over']:
            one['_revision'] = self._number('q')  # What was played is there again.
        one.update(_at=at, _over=False, _files=[], _book=entry['book'], _back=None, _anchor=None)
        if not entry['book']:
            return self._begin(one, at)
        file, ms, when = (1, 0, 0) if entry['start'] else self.places.get(entry['book'], (1, 0, 0))
        entry['start'] = False
        if self.clock() - when > 60:
            ms = max(0, ms - 5000)  # After a break, a little of what was heard before.
        self._begin(one, file - 1, ms)
        one['_run'], one['_jumped'] = self._whole(one), False

    def _step(self, one, by, natural=False):
        songs, place, repeat = self._songs(one), one['player']['queue']['position'] - 1, one['player']['modes']['repeat']
        if natural and repeat == 'one' and not one['_book']:
            return self._begin(one, place)
        if one['_book'] and 0 <= place + by < len(songs):
            return self._begin(one, place + by)
        at, alone = one['_at'] + by, len(one['_list']) == 1
        if at >= len(one['_list']):
            if repeat == 'off' or alone and (one['_book'] or not natural):  # `next` on a single file always stops, also if it repeats.
                self._stop(one)
                one['_over'] = True
                self._changed_list(one)
                return
            at = 0
        if at < 0:
            return self._begin(one, 0)
        self._enter(one, at)

    def _begun(self, one):
        """How many entries, from the beginning of the list, are played or prepared."""
        if one['_over']:
            return len(one['_list'])
        if one['state'] not in ('playing', 'paused', 'starting') or not one['player']['track']:
            return one['_at']
        track, at = one['player']['track'], one['_at'] + 1
        last = not one['_book'] or one['player']['queue']['position'] == len(self._songs(one))
        soon = one['state'] == 'playing' and last and track['durationMs'] is not None and track['durationMs'] - self._position(one) < PREPARED_MS
        return min(at + soon, len(one['_list']))

    def _changed_list(self, one):
        """A new revision, and the place of the present one."""
        one['_revision'] = self._number('q')
        self._show_queue(one)

    def _show_queue(self, one, place=None):
        """While a book plays, position and length count its files."""
        if not one['_list']:
            one['player']['queue'] = None
            return
        old = one['player']['queue'] or {}
        if one.get('_book') and one['player']['track']:
            position, length = place or old['position'], len(self._songs(one))
        else:
            position, length = one['_at'] + 1, len(one['_list'])
        one['player']['queue'] = {'position': min(position, length), 'length': length, 'truncated': False, 'item': one['_list'][min(one['_at'], len(one['_list']) - 1)]['item'], 'revision': one['_revision']}

    def _shuffle(self, one, on):
        """What is begun stays in front, and all others follow. Without shuffle, everything is in its own order again."""
        if not one['_list']:
            return
        at = min(one['_at'], len(one['_list']) - 1)
        front = one['_list'][at:max(self._begun(one), at + 1)]
        others = [entry for entry in one['_list'] if entry not in front]
        if on:
            random.shuffle(others)
            one['_at'] = 0
        else:
            others.sort(key=lambda entry: entry['order'])
            one['_at'] = sum(entry['order'] < front[0]['order'] for entry in others)
        one['_list'] = [*others[:one['_at']], *front, *others[one['_at']:]]
        self._changed_list(one)

    # Sleep

    def _wake(self, one):
        one['player']['sleep'] = None

    def _sleeping(self, one):
        """Ends the sound of a player whose timer has run out."""
        sleep = one['player'] and one['player']['sleep']
        if sleep and self.clock() >= sleep['until'] + (FADE_SECONDS if self.real_fades else 0):
            if one['state'] in ('playing', 'starting') and one['player']['track']:
                over = int((self.clock() - sleep['until']) * 1000) if one['state'] == 'playing' else 0
                if one.get('_book'):
                    self._keep(one, max(0, self._position(one) - over))  # Where the fade began.
                self._stop(one)
                return True
            self._wake(one)
        return False

    # Reading

    def do_queue(self, body, client, name):
        one = self.data['inputs'].get(body['input'])
        if not one:
            self.refuse('not_found', 'input', body['input'])
        if not one['player']:
            return {'input': one['id'], 'revision': 'q0', 'items': []}
        start = 0
        if 'cursor' in body:
            revision, _, place = body['cursor'].partition('.')
            if revision != one['_revision'] or not place:
                self.refuse('cursor_expired', 'cursor')
            start = next((number for number, entry in enumerate(one['_list']) if entry['item'] == place), 0)
        start = max(start, one['_at'])  # A title may have begun since the page before.
        begun, rest = self._begun(one), [] if one['_over'] else one['_list'][start:]
        items = [{'item': entry['item'], 'title': entry['song'][2], 'kind': 'book' if entry['book'] else 'track',
                  **({'begun': True} if start + place < begun else {}), **({'artist': AUTHORS[entry['book']]} if entry['book'] else {} if entry['song'][0] == 'url' else {'durationMs': self.LENGTH_MS})}
                 for place, entry in enumerate(rest[:PAGE])]
        return {'input': one['id'], 'revision': one['_revision'], 'items': items, **({'nextCursor': f"{one['_revision']}.{rest[PAGE]['item']}"} if PAGE < len(rest) else {})}

    def do_search(self, body, client, name):
        """Waits without the lock. A new search of the same client ends its old one."""
        text, now = plain(body['text']), time.monotonic()
        if not text:
            self.refuse('invalid_request', 'text')
        source, mine = body.get('source'), self.searches.get(client)
        if source not in (None, FOLDERS[0], SERVER[0]):
            self.refuse('not_found', 'source', source)
        if not source or not mine or mine['text'] != text:
            mine = self.searches[client] = {'text': text, 'ready': now + self.search_slow, 'ticket': object()}
            self.lock.notify_all()
        ticket = mine['ticket']
        end = now + (4 if source == SERVER[0] else 0 if source else 1)
        while source != FOLDERS[0] and time.monotonic() < min(end, mine['ready']):
            self.lock.wait(min(end, mine['ready']) - time.monotonic())
            if self.searches.get(client, {}).get('ticket') is not ticket:
                self.refuse('cancelled')
        there = {FOLDERS[0]: lambda: self._found(text, body.get('cursor')), SERVER[0]: lambda: self._served(text, time.monotonic() >= mine['ready'], body.get('cursor'))}
        return {'sources': [there[id]() for id in ([source] if source else there)]}

    def _sorted(self, found):
        return [{**{key: value for key, value in one.items() if value is not None}, 'lasting': False} for one in sorted((one for one in found if one['match']), key=lambda one: (MATCHES.index(one['match']), plain(one['title']), one['id']))]

    def _found(self, text, cursor):
        titles = {id: title for id, (title, _) in self.LIBRARY.items()}
        found = [{'id': id, 'kind': kind, 'title': title, 'in': titles[folder], 'match': match(text, title)} for folder, (_, items) in self.LIBRARY.items() for id, kind, title in items if kind != 'book']
        found += [{'id': f'many-{n}', 'kind': 'track', 'title': f'Synthetic song {n}', 'match': match(text, f'Synthetic song {n}')} for n in range(1, 46)] if self.search_many else []
        all_, start = self._sorted(found), cursor or '0'
        if not start.isascii() or not start.isdigit() or int(start) and int(start) >= len(all_):
            self.refuse('cursor_expired', 'cursor')
        start = int(start)
        return {'source': FOLDERS[0], 'name': FOLDERS[1], 'state': 'done', 'items': all_[start:start + FIRST], **({'nextCursor': str(start + FIRST)} if start + FIRST < len(all_) else {})}

    def _served(self, text, ready, cursor):
        if cursor:
            self.refuse('cursor_expired', 'cursor')  # A server has no pages.
        head = {'source': SERVER[0], 'name': SERVER[1]}
        if not ready:
            return {**head, 'state': 'searching', 'items': []}
        found = [{'id': id, 'kind': kind, 'title': title, 'in': AUTHORS[id], 'match': match(text, title, [AUTHORS[id]])} for id, kind, title in self.LIBRARY['books'][1]]
        found += [{'id': f'many-{n}', 'kind': 'track', 'title': f'Synthetic episode {n}', 'match': match(text, f'Synthetic episode {n}')} for n in range(46, 91)] if self.search_many else []
        all_ = self._sorted(found)
        return {**head, 'state': 'done', 'items': all_[:FIRST], **({'truncated': True} if len(all_) > FIRST else {})}


class Changes:
    """A part of a list of changes."""

    def listed(self, change):
        one = self.find(change, 'input', 'inputs')
        if not one['player'] or one['kind'] != 'player':
            self.engine.refuse('unsupported', 'input', one['id'])
        return one

    def place_of(self, one, item):
        """Its place in the list, if it still comes."""
        place = next((place for place, entry in enumerate(one['_list']) if entry['item'] == item), None)
        return None if place is None or place < one['_at'] or one['_over'] else place

    def enqueue(self, change):
        source = change['source']
        if 'output' in change:
            one = self.owner(change)
            if not one:
                return self.playHere({**change, 'kind': 'playHere'})
        else:
            one = self.listed(change)
        new, at = self.engine.entries(source, self.source(source)), change['at']
        if (0 if one['_over'] else len(one['_list']) - one['_at']) + len(new) > MOST:
            self.engine.refuse('queue_full', 'source', source['id'])
        if (old := len(one['_list']) + len(new) - MOST) > 0:  # What was played longest ago is forgotten.
            one['_list'], one['_at'] = one['_list'][old:], max(0, one['_at'] - old)
        silent = one['state'] in ('stopped', 'failed')
        empty = silent and (one['_over'] or not one['_list'])
        begun = self.engine._begun(one)
        place = one['_at'] + (not silent) if at == 'now' and not empty else begun if at == 'next' else len(one['_list'])
        one['_list'][place:place] = new
        if not one['player']['modes']['shuffle']:
            for number, entry in enumerate(one['_list']):
                entry['order'] = number
        else:
            for entry in new:
                entry['order'] = len(one['_list'])
        self.engine._changed_list(one)
        if at == 'now' or empty:
            self.begin_with(one, place)
        return one['id']

    def begin_with(self, one, place):
        self.take(one)
        one.update(state='playing', reason=None, waitsFor=None, startsInMs=None)
        self.engine._wake(one)
        self.engine._enter(one, place)

    def owner(self, change):
        """The player that is heard there, on every output that is meant, if it may take more."""
        to, mode = self.find(change, 'output', 'outputs', 'groups'), change.get('ifBusy', 'refuse')
        there = [{route['from'] for route in self.lasting(one)} for one in self.outputs(to)]
        players = [id for id in set.intersection(*there) if self.data['inputs'].get(id, {}).get('kind') == 'player']
        alone = all(len(one) == 1 for one in there)
        id = players[0] if players and alone else self.engine.made_for.get(to['id']) if mode != 'refuse' and self.engine.made_for.get(to['id']) in players else None
        if id and mode == 'replace':
            self.end([route for one in self.outputs(to) for route in self.lasting(one) if route['from'] != id])
        return id and self.data['inputs'][id]

    def moveQueued(self, change):
        one = self.listed(change)
        place, begun = self.place_of(one, change['item']), self.engine._begun(one)
        after = begun - 1 if change['after'] is None else self.place_of(one, change['after'])
        if place is None or after is None:
            self.engine.refuse('not_found', 'item' if place is None else 'after', change['item'] if place is None else change['after'])
        if place < begun:
            self.engine.refuse('already_begun', 'item', change['item'])
        after = max(after, begun - 1)  # Nothing gets before what is prepared.
        if place not in (after, after + 1):
            entry = one['_list'].pop(place)
            one['_list'].insert(after + (after < place), entry)
            if not one['player']['modes']['shuffle']:
                for number, entry in enumerate(one['_list']):
                    entry['order'] = number
            self.engine._changed_list(one)
        return one['id']

    def dequeue(self, change):
        one = self.listed(change)
        begun = self.engine._begun(one)
        if change.get('all'):
            if change['revision'] != one['_revision']:
                self.engine.refuse('stale', 'revision', one['id'], {'routes': [], 'revision': one['_revision']})
            gone = set() if one['_over'] else {entry['item'] for entry in one['_list'][begun:]}
        else:
            places = {item: self.place_of(one, item) for item in change['items']}
            if early := next((item for item, place in places.items() if place is not None and place < begun), None):
                self.engine.refuse('already_begun', 'items', early)
            gone = {item for item, place in places.items() if place is not None}
        if gone:
            one['_list'] = [entry for entry in one['_list'] if entry['item'] not in gone]
            one['_over'] = one['_at'] >= len(one['_list'])
            self.engine._changed_list(one)
        return one['id']

    def next_item(self, one, item):
        place = self.place_of(one, item)
        if place is None:
            self.engine.refuse('not_found', 'item', item)
        if place == one['_at'] and one['state'] in ('playing', 'starting'):
            return
        if place == one['_at'] and one['state'] == 'paused':
            one.update(state='playing', reason=None, _since=self.engine.clock())
            self.take(one)
            return
        self.begin_with(one, place)

    def sleep(self, one, after):
        if not self.engine.sleeps:
            self.engine.refuse('unsupported', 'action', one['id'])
        if after is None:
            self.engine._wake(one)
        elif one['state'] not in ('playing', 'starting'):
            self.engine.refuse('not_active', 'action', one['id'])
        else:
            one['player']['sleep'] = {'until': self.engine.clock() + (after - self.engine.wish_age) / 1000}
