# SPDX-License-Identifier: Apache-2.0
"""Section 13 of the router API in the fake engine: lines, offers, music folders; and the notices. Nothing is opened, searched or read."""
import copy
import hashlib
import ipaddress
import json
import secrets
from urllib.parse import urlsplit

HIDDEN = 'This address has a hidden part. If it contains a password, do not use it: anybody in your network can read it.'
SAYS = {'missing': 'This field is needed.', 'unknown': 'This kind has no such field.', 'not_now': 'This field does not go with the choice above.', 'wrong_type': 'This value has the wrong form.',
        'too_long': 'This text is too long.', 'too_small': 'This number is too small.', 'too_large': 'This number is too large.', 'not_a_choice': 'Choose one from the list.',
        'not_an_address': 'This is no address.', 'secret_needed': 'Enter it again, because something else was changed.', 'no_passwords_yet': 'Cassist cannot keep passwords yet.',
        'credentials_in_address': 'This address has a user name or a password in it. Enter the address without them.', 'hidden_part': HIDDEN, 'in_use': 'Something else uses this port.'}
PORT = {'key': 'port', 'type': 'number', 'label': 'Port', 'min': 1, 'max': 65535, 'default': 5004, 'advanced': True}
DELAY = {'key': 'delay', 'type': 'number', 'label': 'Delay', 'unit': 'ms', 'min': 5, 'max': 1000, 'default': 60, 'advanced': True, 'keepsSecret': True}


def address(key, label, form='ip', example='192.0.2.10', **more):
    return {'key': key, 'type': 'address', 'form': form, 'label': label, 'required': True, 'example': example, **more}


def kind(name, direction, label, fields, group='studio', **more):
    return {'kind': name, 'direction': direction, 'group': group, 'label': label, 'fields': fields, **more}


KINDS = [
    kind('cast_device', 'output', 'Google Cast', [{'key': 'withoutExactSync', 'type': 'yes_no', 'label': 'Play without exact sync', 'default': False}], 'home', typed=False, found=True),
    kind('vban', 'input', 'VBAN', [address('sender', 'Address of the sender'), {'key': 'stream', 'type': 'text', 'label': 'Name of the stream', 'default': 'Stream1', 'maxBytes': 16},
         {'key': 'channels', 'type': 'number', 'label': 'Channels', 'min': 1, 'max': 64, 'default': 'as_sender', 'special': [{'value': 'as_sender', 'label': 'As the sender'}], 'advanced': True}, DELAY],
         help='Sound from a computer in your network.', warnings=['not_encrypted', 'no_password']),
    kind('rtp', 'input', 'Sound from an address', [address('url', 'Address', 'url', 'rtsp://192.0.2.30/sound'),
         {'key': 'way', 'type': 'choice', 'label': 'Connection', 'choices': [{'value': 'udp', 'label': 'UDP'}, {'value': 'tcp', 'label': 'TCP'}], 'default': 'udp'}, {**PORT, 'onlyIf': {'key': 'way', 'values': ['udp']}}]),
    kind('synthetic_camera', 'input', 'Synthetic camera', [address('url', 'Address', 'url', 'rtsp://192.0.2.31/sound'), {'key': 'user', 'type': 'text', 'label': 'User name', 'maxBytes': 64},
         {'key': 'password', 'type': 'secret', 'label': 'Password'}, {'key': 'token', 'type': 'secret', 'label': 'Token', 'make': True}, DELAY], 'home', help='A made-up kind that only the fake engine has.'),
    kind('aes67', 'input', 'AES67', [address('address', 'Address of the stream', example='239.0.0.1'), PORT, DELAY]),
    kind('aes67', 'output', 'AES67', [address('address', 'Address of the stream', example='239.0.0.1'), PORT], found=True),
    kind('multicast', 'output', 'Network stream', [address('address', 'Address of the stream', example='239.0.0.1'), PORT], warnings=['not_encrypted']),
    *(kind(name, 'output', label, [], available=False, reason='network_unavailable', message='No network card of this computer can do this.') for name, label in (('st2110_30', 'ST 2110-30'), ('milan', 'Milan')))]
OFFERS = {'of-1': {'kind': 'cast_device', 'direction': 'output', 'name': 'Synthetic hall', 'detail': 'Synthetic speaker, 192.0.2.41', 'settings': {}},
          'of-2': {'kind': 'cast_device', 'direction': 'output', 'name': 'Synthetic attic', 'detail': 'Synthetic speaker, 192.0.2.42', 'settings': {}},
          'of-3': {'kind': 'aes67', 'direction': 'output', 'name': 'Synthetic hall', 'detail': '192.0.2.41', 'settings': {'address': '239.0.0.41'}, 'sameAs': 'of-1'},
          'of-4': {'kind': 'aes67', 'direction': 'output', 'name': 'Synthetic desk', 'settings': {'address': '239.0.0.44'}, '_nameless': True}}
MOVED = {'kind': 'aes67', 'direction': 'output', 'name': 'Synthetic desk', 'settings': {'address': '239.0.0.99'}, '_nameless': True}  # `of-4` at another address: a new offer.
LATER = {'kind': 'cast_device', 'direction': 'output', 'name': 'Synthetic cellar', 'detail': 'Synthetic speaker, 192.0.2.45', 'settings': {}}
TREE = {'/srv': ['books', 'closed', 'many', 'music'], '/srv/music': ['Early tide', 'Night signals'], '/srv/music/Early tide': [], '/srv/music/Night signals': [], '/srv/books': [],
        '/srv/many': [f'Synthetic folder {n}' for n in range(1, 451)], '/media': ['drive'], '/mnt': []}
SOUNDS, CLOSED, HANGS = {'/srv', '/srv/music', '/srv/music/Early tide', '/srv/music/Night signals', '/srv/books'}, '/srv/closed', '/media/drive'
PLACES, FOLDERS = ('/srv', '/media', '/mnt'), 200
FOR_CONTROL = {'update_went_back'}  # Every other kind of notice needs `setup`, also a new one.
LOOKED = ('line_kinds', 'lines', 'offers', 'leave_offer', 'add_line', 'change_line', 'remove_line', 'folders', 'look_in_folder', 'add_folder', 'change_folder', 'remove_folder', 'notices', 'confirm_notice')


def form_of(name, direction):
    return next((one for one in KINDS if (one['kind'], one['direction']) == (name, direction)), None)


def filled(form, settings):
    """With the default of every field that is left out and exists."""
    new = {field['key']: field['default'] for field in form['fields'] if 'default' in field}
    new.update(settings)
    return {key: value for key, value in new.items() if exists(form, key, new)}


def exists(form, key, settings):
    field = next(one for one in form['fields'] if one['key'] == key)
    return 'onlyIf' not in field or settings.get(field['onlyIf']['key']) in field['onlyIf']['values']


def wrong(field, value):
    """The word for what is wrong with one value, or None."""
    what = field['type']
    if what == 'yes_no':
        return None if type(value) is bool else 'wrong_type'
    if what == 'choice':
        return None if value in [one['value'] for one in field['choices']] else 'not_a_choice'
    if what == 'number':
        if value in [one['value'] for one in field.get('special', [])]:
            return None
        if type(value) is not int:
            return 'wrong_type'
        return 'too_small' if value < field.get('min', value) else 'too_large' if value > field.get('max', value) else None
    if not isinstance(value, str):
        return 'wrong_type'
    if len(value.encode()) > field.get('maxBytes', 8192):
        return 'too_long'
    if what == 'address' and field['form'] == 'ip':
        try:
            ipaddress.ip_address(value)
        except ValueError:
            return 'not_an_address'
    if what == 'address' and field['form'] == 'url':
        try:
            url = urlsplit(value)
        except ValueError:
            return 'not_an_address'
        return 'credentials_in_address' if '@' in url.netloc else None if url.scheme and url.hostname else 'not_an_address'
    return None


class Setup:
    """A part of the engine. `Refused`, `done` and `OK` come from the model."""

    def begin_setup(self):
        self.lines, self.offers, self.folders, self.notes = {}, {}, {}, []
        self.confirmed, self.kept, self.secrets_work, self.searched, self.went = set(), None, True, None, 0
        for where, direction in (('inputs', 'input'), ('outputs', 'output')):
            for place, (id, one) in enumerate(self.data[where].items()):
                form = form_of(one['kind'], direction)
                self.lines[id] = {'direction': direction, 'kind': one['kind'], 'settings': {'address': f'239.0.0.{place + 100}'} if form['fields'] and form['fields'][0]['key'] == 'address' else {}, 'secrets': {}, 'enabled': True, 'startOn': None, 'turn': 0}

    def beside(self):
        """What comes with `setupAt`, for every client."""
        return {'setupAt': self.setup_at(), **({'offersWaiting': True} if self.waiting() else {}), **({'settingsKept': self.kept} if self.kept else {})}

    def waiting(self):
        settled = {id for id, one in self.offers.items() if one.get('line') or one.get('left')}
        pairs = {(id, one['sameAs']) for id, one in self.offers.items() if 'sameAs' in one}
        settled |= {a for one in pairs for a, b in (one, one[::-1]) if b in settled}
        return bool(set(self.offers) - settled)

    def tick_setup(self):
        if self.searched is not None and self.clock() - self.searched >= 3 and 'of-5' not in self.offers:
            self.offers['of-5'] = copy.deepcopy(LATER)  # Found only by searching.
            self._new_setup()

    # Lines

    def name_of(self, id):
        return self.data['inputs' if self.lines[id]['direction'] == 'input' else 'outputs'][id]['name']

    def show_line(self, id):
        line, name = self.lines[id], self.name_of(id)
        stamp = json.dumps([name, line['settings'], line['enabled'], line['startOn'], line['turn']], sort_keys=True)
        shown = {'id': id, 'direction': line['direction'], 'kind': line['kind'], 'name': name, 'settings': line['settings'], 'revision': 'v' + hashlib.sha256(stamp.encode()).hexdigest()[:10]}
        if not line['enabled']:
            shown['enabled'] = False
        if line['startOn']:
            shown['startOn'] = line['startOn']
        if line['secrets']:
            shown['secrets'] = sorted(line['secrets'])
        if urlsplit(str(line['settings'].get('url', ''))).query:
            shown['warnings'] = ['hidden_part']
        if line['kind'] == 'vban':
            shown['show'] = [{'key': 'port', 'label': 'Port', 'value': '6980'}]
            if line['enabled'] and self.data['inputs'][id]['state'] == 'waiting':
                shown['waitingFor'] = f"Waiting for sound from {line['settings']['sender']}. Start it there now."
        return shown

    def faults(self, form, given, old, secret, confirmed):
        """All wrong fields, the new settings, and the secrets. `given`: null means the default, or no secret."""
        fields = {one['key']: one for one in form['fields']}
        found = [{'code': 'unknown'} for key in given if key not in fields]
        plain = {key: value for key, value in given.items() if key in fields and fields[key]['type'] != 'secret'}
        new = {key: value for key, value in {**old, **plain}.items() if value is not None}
        whole = filled(form, new)
        for key, field in fields.items():
            if field['type'] == 'secret':
                if given.get(key) is not None and not isinstance(given[key], str):
                    found.append({'key': key, 'code': 'wrong_type'})
                continue
            if key in new and key not in whole:
                if plain.get(key) is not None:
                    found.append({'key': key, 'code': 'not_now'})
                new.pop(key)  # It went with the choice.
                continue
            if whole.get(key) is None:
                if field.get('required') and 'default' not in field:
                    found.append({'key': key, 'code': 'missing'})
                continue
            if code := wrong(field, whole[key]):
                found.append({'key': key, 'code': 'no_passwords_yet' if code == 'credentials_in_address' and form['kind'] == 'rtp' else code})
            elif field.get('form') == 'url' and plain.get(key) is not None and whole[key] != old.get(key) and urlsplit(whole[key]).query and 'hidden_part' not in confirmed:
                found.append({'key': key, 'code': 'hidden_part', 'confirm': 'hidden_part'})
        before = filled(form, old)
        moved = any(before.get(key) != whole.get(key) and not fields[key].get('keepsSecret') for key in {*before, *whole})
        found += [{'key': key, 'code': 'secret_needed'} for key in secret if moved and key not in given]
        return [{**one, 'message': SAYS[one['code']]} for one in found], new

    def refuse(self, code, field=None, id=None, current=None, fields=None):
        refused = self.Refused(code, field, id, current)
        refused.fields = fields
        raise refused

    def store(self, form, given, secret):
        """The secrets after a change, and what was made."""
        keys = {one['key']: one for one in form['fields'] if one['type'] == 'secret'}
        new, made = dict(secret), {}
        for key in keys.keys() & given.keys():
            if given[key] is not None:
                new[key] = given[key]
            elif keys[key].get('make'):
                new[key] = made[key] = secrets.token_urlsafe(24)
            else:
                new.pop(key, None)
        if made or any(given.get(key) is not None for key in keys):  # Never only if it is another one: that would tell whether a guess was right.
            if not self.secrets_work:
                self.refuse('secret_not_kept')
        return new, made

    def twin(self, form, settings, but=None):
        """The id of a line that is the same. Found devices are told apart by their offer."""
        if form.get('typed', True):
            for id, one in self.lines.items():
                if id != but and (one['kind'], one['direction']) == (form['kind'], form['direction']) and filled(form, one['settings']) == filled(form, settings):
                    return id

    def sounds(self, id):
        return any(route['state'] == 'playing' and id in (route['from'], route['to']) for route in self.data['routes'].values())

    def can_keep(self, body):
        if self.kept:
            self.refuse('settings_not_kept')

    def put(self, new):
        self._settle(new)
        self._revise(new)
        self._commit(new, self.data)
        self._new_setup()

    def target(self, id, direction):
        if id is not None and direction == 'output':
            self.refuse('invalid_request', 'startOn')
        if id is not None and id not in self.data['outputs'] and id not in self.data['groups']:
            self.refuse('not_found', 'startOn', id)

    def do_line_kinds(self, body, client, name):
        self.no_cursor(body)
        return {'kinds': KINDS}

    def no_cursor(self, body):
        if 'cursor' in body:  # Everything fits on one page here.
            self.refuse('cursor_expired', 'cursor')

    def do_lines(self, body, client, name):
        self.no_cursor(body)
        return {'lines': [self.show_line(id) for id in self.lines]}

    def do_add_line(self, body, client, name):
        self.can_keep(body)
        offer, given = None, body.get('settings', {})
        if 'offer' in body:
            offer = self.offers.get(body['offer']) or self.refuse('not_found', 'offer', body['offer'])
            pair = {body['offer'], offer.get('sameAs')}
            for id, one in self.offers.items():
                if one.get('line') and pair & {id, one.get('sameAs')} - {None}:
                    self.refuse('already_there', 'offer', one['line'])
            given = {**offer['settings'], **given}
        direction = (offer or body)['direction']
        form = form_of((offer or body)['kind'], direction)
        if not form or not form.get('available', True) or not offer and not form.get('typed', True):
            self.refuse('kind_unavailable', 'kind')
        self.target(body.get('startOn'), direction)
        found, settings = self.faults(form, given, {}, {}, body.get('confirm', []))
        if found:
            self.refuse('fields_invalid', fields=found)
        if there := self.twin(form, settings):
            self.refuse('already_there', id=there)
        secret, made = self.store(form, given, {})
        if body.get('check'):
            return {'changed': False}
        id, new, called = self._new('out' if direction == 'output' else 'in'), copy.deepcopy(self.data), body.get('name') or offer['name']
        if direction == 'output':
            new['outputs'][id] = self._output_of(id, called, form['kind'], 50 if form['kind'] == 'cast_device' else None, True)
        else:
            new['inputs'][id] = self._input(id, called, form['kind'], state='waiting', reason='no_sender', lead={'ms': 200, 'setBy': 'learned'}, health=self.OK)
        self.lines[id] = {'direction': direction, 'kind': form['kind'], 'settings': settings, 'secrets': secret, 'enabled': True, 'startOn': body.get('startOn'), 'turn': 0}
        self.switch(new, id, body.get('enabled', True))
        if offer:
            offer['line'] = id
            offer.pop('left', None)
        self.put(new)
        self._note(client, name, 'add_line', id, 'line')
        return {'id': id, 'line': self.show_line(id), **({'made': made} if made else {})}

    def switch(self, new, id, on):
        line = self.lines[id]
        if line['enabled'] == on:
            return
        line['enabled'] = on
        if line['direction'] == 'output':
            new['outputs'][id].update(available=on, reason=None if on else 'switched_off', connection='idle')
            for route in new['routes'].values():
                if route['to'] == id and on:
                    route['_lost'] = True  # As after a restart: no speaker is taken by itself.
        else:
            new['inputs'][id].update(state='waiting', reason='no_sender' if on else 'switched_off')
            new['inputs'][id].setdefault('_away', None)
            new['inputs'][id]['_away'] = new['inputs'][id]['_away'] or self.clock()

    def line(self, body):
        """The line of a change, if the client has seen it as it is now."""
        if body['id'] not in self.lines:
            self.refuse('not_found', 'id', body['id'])
        shown = self.show_line(body['id'])
        if shown['revision'] != body['revision']:
            self.refuse('stale', 'revision', body['id'], {'revision': shown['revision'], 'line': shown})
        return self.lines[body['id']]

    def do_change_line(self, body, client, name):
        self.can_keep(body)
        line, id = self.line(body), body['id']
        form, given = form_of(line['kind'], line['direction']), body.get('settings', {})
        self.target(body.get('startOn'), line['direction'])
        found, settings = self.faults(form, given, line['settings'], line['secrets'], body.get('confirm', []))
        if found:
            self.refuse('fields_invalid', fields=found)
        if settings != line['settings'] and (there := self.twin(form, settings, id)):
            self.refuse('already_there', id=there)
        on = body.get('enabled', line['enabled'])
        secret, made = self.store(form, given, line['secrets'])
        sent = secret != line['secrets'] or any(field['type'] == 'secret' and given.get(field['key']) is not None for field in form['fields'])
        opens = filled(form, settings) != filled(form, line['settings']) or sent
        falls = [id] if self.sounds(id) and (opens or not on) else []
        if body.get('check'):
            return {'changed': False, **({'interrupts': falls} if falls else {})}
        if falls and body.get('ifBusy') != 'replace':
            self.refuse('in_use', 'ifBusy', id)
        before, new, ended = self.show_line(id), copy.deepcopy(self.data), False
        line.update(settings=settings, turn=line['turn'] + sent, secrets=secret, startOn=body.get('startOn', line['startOn']))
        new['inputs' if line['direction'] == 'input' else 'outputs'][id]['name'] = body.get('name', before['name'])
        if line['direction'] == 'input' and ('startOn' in body or body.get('enabled')):
            ended = bool(new['inputs'][id]['pausedByStop'])
            new['inputs'][id]['pausedByStop'] = None
        self.switch(new, id, on)
        if opens and line['direction'] == 'input' and on:
            new['inputs'][id].update(state='waiting', reason='no_sender', _away=new['inputs'][id].get('_away') or self.clock())
        self._settle(new)
        self._revise(new, command=True)
        self._commit(new, self.data)
        shown = self.show_line(id)
        if changed := shown['revision'] != before['revision']:
            self._new_setup()
            self._note(client, name, 'change_line', id, 'line')
        return {**self.done(changed or ended), 'line': shown, **({'made': made} if made else {}), **({'interrupts': falls} if falls else {})}

    def do_remove_line(self, body, client, name):
        self.can_keep(body)
        line, id = self.line(body), body['id']
        falls = [id] if self.sounds(id) else []
        if body.get('check'):
            return {'changed': False, **({'interrupts': falls} if falls else {})}
        if falls and body.get('ifBusy') != 'replace':
            self.refuse('in_use', 'ifBusy', id)
        new = copy.deepcopy(self.data)
        new['routes'] = {key: route for key, route in new['routes'].items() if id not in (route['from'], route['to'])}
        del new['inputs' if line['direction'] == 'input' else 'outputs'][id], self.lines[id]
        for group in list(new['groups'].values()):
            if id in group['outputs']:
                group['outputs'].remove(id)
                group['revision'] = f'r{self.count + 1}'
                if not group['outputs']:
                    del new['groups'][group['id']]
        for other in self.lines.values():
            if other['startOn'] == id:
                other['startOn'] = None
        for one in new['inputs'].values():
            one['pausedByStop'] = [room for room in one['pausedByStop'] or [] if room != id] or None
        for offer in self.offers.values():
            if offer.get('line') == id:
                del offer['line']
        self.put(new)
        self._note(client, name, 'remove_line', id, 'line')
        return {'interrupts': falls} if falls else {}

    # Offers

    def do_offers(self, body, client, name):
        self.no_cursor(body)
        if body.get('look'):
            self.searched = self.clock()
        looking = self.searched is not None and self.clock() - self.searched < 30
        return {'offers': [{'offer': id, **{key: value for key, value in one.items() if not key.startswith('_')}} for id, one in self.offers.items()], **({'looking': True} if looking else {})}

    def do_leave_offer(self, body, client, name):
        one = self.offers.get(body['offer']) or self.refuse('not_found', 'offer', body['offer'])
        self.can_keep(body)
        if one.get('_nameless'):
            self.refuse('unsupported', 'offer', body['offer'])
        if one.get('left', False) == body['left']:
            return self.done(False)
        one['left'] = body['left']
        self._new_setup()
        return {}

    # Music folders

    def seen(self, path):
        """The path, if somebody may look there."""
        parts = path.split('/')
        if '..' in parts or '.' in parts or '//' in path or path != '/' and path.endswith('/') or not any(path == place or path.startswith(place + '/') for place in PLACES):
            self.refuse('place_not_allowed', 'path')
        if path == CLOSED:
            self.refuse('not_readable', 'path')
        if path == HANGS or path.startswith(HANGS + '/'):
            self.refuse('not_reachable', 'path')
        if path not in TREE and path.rpartition('/')[2] not in TREE.get(path.rpartition('/')[0], []):
            self.refuse('folder_missing', 'path')
        return path

    def do_folders(self, body, client, name):
        self.no_cursor(body)
        return {'folders': list(self.folders.values()), 'places': [{'path': one, 'label': one, 'state': 'ok' if TREE[one] else 'empty'} for one in PLACES]}

    def do_look_in_folder(self, body, client, name):
        path, start = self.seen(body['path']), body.get('cursor', '0')
        inside = [one for one in TREE.get(path, []) if body.get('find', '').casefold() in one.casefold()]
        if not start.isascii() or not start.isdigit() or int(start) and int(start) >= len(inside):
            self.refuse('cursor_expired', 'cursor')
        added, end = {one['path'] for one in self.folders.values()}, int(start) + FOLDERS
        return {'path': path, 'folders': [{'name': one, **({'added': True} if f'{path}/{one}' in added else {})} for one in inside[int(start):end]],
                'music': 'yes' if path in SOUNDS else 'not_sure' if path == '/srv/many' else 'none', **({'nextCursor': str(end)} if end < len(inside) else {})}

    def do_add_folder(self, body, client, name):
        self.can_keep(body)
        path = self.seen(body['path'])
        for one in self.folders.values():
            if f'{path}/'.startswith(f"{one['path']}/") or f"{one['path']}/".startswith(f'{path}/'):
                self.refuse('already_there', 'path', one['id'])
        if body.get('check'):
            return self.done(False)
        id = self._new('f')
        self.folders[id] = {'id': id, 'name': body.get('name') or path.rpartition('/')[2], 'path': path, 'state': 'ok' if path in SOUNDS else 'empty', **({'books': True} if body.get('books') else {})}
        self._new_setup()
        self._note(client, name, 'add_folder', id, 'folder')
        return {'id': id}

    def do_change_folder(self, body, client, name):
        old = self.folders.get(body['id']) or self.refuse('not_found', 'id', body['id'])
        self.can_keep(body)
        new = {**old, 'name': body.get('name', old['name']), 'books': body.get('books', old.get('books', False))}
        if not new['books']:
            del new['books']
        if body.get('check') or new == old:
            return self.done(False)
        self.folders[body['id']] = new
        self._new_setup()
        self._note(client, name, 'change_folder', body['id'], 'folder')
        return {}

    def do_remove_folder(self, body, client, name):
        if body['id'] not in self.folders:
            self.refuse('not_found', 'id', body['id'])
        self.can_keep(body)
        if body.get('check'):
            return self.done(False)
        del self.folders[body['id']]
        self._new_setup()
        self._note(client, name, 'remove_folder', body['id'], 'folder')
        return {}

    # What the owner should know

    def notices_of(self):
        return [one for one in self.notes if self.right == 'setup' or one['kind'] in FOR_CONTROL]

    def do_notices(self, body, client, name):
        return {'notices': [one for one in self.notices_of() if (client, one['id']) not in self.confirmed]}

    def do_confirm_notice(self, body, client, name):
        if body['id'] not in [one['id'] for one in self.notices_of()]:
            self.refuse('not_found', 'id', body['id'])
        if (client, body['id']) in self.confirmed:
            return self.done(False)
        self.confirmed.add((client, body['id']))
        return {}
