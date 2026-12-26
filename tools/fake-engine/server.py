#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""The fake engine over WebSocket and HTTP. See README.md beside it.

    tools/fake-engine/server.py [--port 8787] [--page FOLDER] [--world home] [--right view] [--need-pairing]
"""
import argparse
import base64
import copy
import hashlib
import json
import secrets
import select
import socket as net
import ssl
import struct
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qsl, urlsplit

import lines
import schema
from model import AGE_MS, API, LISTS, RIGHTS, Delay, Engine, Refused, call

PROTOCOL = 'cassist.app.v1'
LIMIT, PART = 8 * 1024, 16 * 1024
JOIN_SECONDS, ACK_SECONDS, SEND_SECONDS = 0.1, 10, 10
MESSAGES, BYTES = 8, 64 * 1024  # So much may be on the way without a confirmation.
LETTERS = '23456789ABCDEFGHJKLMNPQRSTUVWXYZ'
CODE_SECONDS, CODE_TRIES, REPEAT_SECONDS = 300, 32, 60  # Tries in any second. A wrong one does not end the code.
STREAMS, STREAM_SECONDS = 4, 30  # For each browser, and so long for a page that reads nothing.
ASKED, BROWSED = 24, 16  # Requests of one browser in any second, all its tabs together.
PATHS = {(one['http']['method'].upper(), one['http']['path']): name for name, one in API['operations'].items() if one['http']}
PAGE = (('Content-Security-Policy', "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; font-src 'self'; connect-src 'self'; worker-src 'none'; "
         "form-action 'none'; base-uri 'none'; frame-ancestors 'none'"), ('X-Content-Type-Options', 'nosniff'), ('Referrer-Policy', 'no-referrer'))
TYPES = {'.html': 'text/html; charset=utf-8', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml', '.png': 'image/png', '.json': 'application/json'}


class Gone(Exception):
    """The other side has left, or broke the protocol."""


class Socket:
    """The little of RFC 6455 that clients of the engine use: text, ping, close."""

    def __init__(self, reader, writer):
        self.reader, self.writer, self.lock = reader, writer, threading.Lock()

    def _read(self, count):
        data = self.reader.read(count)
        if len(data) != count:
            raise Gone
        return data

    def receive(self):
        text = b''
        while True:
            first, second = self._read(2)
            size = second & 127
            if first & 0x70 or not second & 128:
                raise Gone  # An extension, or a client that does not mask.
            if size > 125:
                size = int.from_bytes(self._read(2 if size == 126 else 8), 'big')
            if len(text) + size > LIMIT:
                self._send(8, struct.pack('!H', 1009))
                raise Gone
            mask, data = self._read(4), self._read(size)
            data = bytes(one ^ mask[place % 4] for place, one in enumerate(data))
            kind = first & 15
            if kind == 8:
                self._send(8, data[:2])
                raise Gone
            if kind == 9:
                self._send(10, data)
            elif kind in (0, 1):
                text += data
                if first & 128:
                    return text.decode()

    def _send(self, kind, data):
        size = len(data)
        head = bytes([128 | kind]) + (bytes([size]) if size < 126 else struct.pack('!BH', 126, size) if size < 65536 else struct.pack('!BQ', 127, size))
        with self.lock:
            try:
                self.writer.write(head + data)
                self.writer.flush()
            except OSError:  # Also a client that reads nothing for some time. A part may have left, so it is over.
                self.end()
                raise

    def end(self):
        try:
            self.connection.shutdown(net.SHUT_RDWR)
        except OSError:
            pass

    def send(self, message):
        self._send(1, json.dumps(message).encode())


class Watch:
    """What one client gets. Of the client itself it keeps only where it stands."""

    def __init__(self, engine, socket, request, body):
        self.engine, self.socket, self.request, self.lists = engine, socket, request, tuple(name for name in LISTS if name in body.get('lists', LISTS))
        count = engine.count_of(body['at'], self.lists) if body.get('engineInstance') == engine.instance else None
        self.began, self.resumed, self.count = body.get('at'), count is not None, -1 if count is None else count
        self.sequence, self.open, self.behind, self.last = -1, True, False, 0
        self.unread, self.waiting = [], []  # (sequence, bytes, time) without a confirmation, and parts of the present news.

    def parts(self, news, head):
        """Cuts news into messages. Things come before the routes that need them, and removed routes before removed things."""
        rest = [('removed', name, id) for name in LISTS[::-1] for id in news.get('removed', {}).get(name, [])]
        rest += [('changed', name, one) for name in LISTS for one in news.get('changed', {}).get(name, [])]
        while True:
            part, size = {**head}, 400
            head.pop('resumed', None)
            while rest and (size := size + len(json.dumps(rest[0][2])) + 20) < PART:
                where, name, one = rest.pop(0)
                part.setdefault(where, {}).setdefault(name, []).append(one)
            part.update({name: news.pop(name) for name in ('setupAt', 'offersWaiting', 'settingsKept') if name in news})
            if rest:
                part['more'] = True
            yield part
            if not rest:
                return
            head['from'] = head['at']  # The next part goes on where this one ends.

    def full(self):
        return len(self.unread) >= MESSAGES or sum(size for _, size, _ in self.unread) >= BYTES

    def next(self):
        """The next message, or None. Called with the lock of the engine."""
        engine = self.engine
        if not self.waiting:
            if self.sequence >= 0 and (self.count == engine.count or time.monotonic() - self.last < JOIN_SECONDS):
                return None
            head = {'at': engine.at(self.lists)}
            if self.sequence < 0:
                news = engine.whole_since(self.count, self.lists)
                news = {**news, **engine.beside()}
                if self.resumed:
                    head.update({'from': self.began, 'resumed': True})
            else:
                head = {'from': self.stands, **head}
                news = None if self.behind else engine.changed_since(self.count, self.lists)
                if news is None:
                    news = engine.whole_since(self.count, self.lists)
            self.count, self.behind = engine.count, False
            if not news:
                return None  # Nothing in the lists of this client. `stands` stays.
            self.stands = head['at']
            self.waiting = list(self.parts(news, head))
        self.sequence += 1
        body = {'sequence': self.sequence, **self.waiting.pop(0)}
        return {'type': 'result', 'id': self.request, 'body': {'engineInstance': engine.instance, 'right': engine.right, **body}} if not self.sequence else {'type': 'watchEvent', **body}

    def run(self):
        engine = self.engine
        try:
            while self.open:
                with engine.lock:  # Also while it sends: so answers and events have the order of the changes.
                    engine.tick()
                    if self.unread and time.monotonic() - self.unread[0][2] > ACK_SECONDS:
                        return self.end('resync_required')
                    if self.full():
                        self.behind = self.behind or self.count != engine.count
                        message = None
                    else:
                        message = self.next()
                    if not self.open:
                        return
                    if not message:
                        engine.lock.wait(0.05 if self.count != engine.count else 0.25)
                        continue
                    self.last = time.monotonic()
                    self.unread.append((self.sequence, len(json.dumps(message)), self.last))
                    self.socket.send(message)
        except (OSError, ValueError):
            pass  # The connection has ended.

    def acknowledge(self, sequence):
        """Confirms everything up to this sequence."""
        with self.engine.lock:
            if type(sequence) is int:
                self.behind = self.behind or self.full() and self.count != self.engine.count  # Before the other thread has seen it.
                self.unread = [one for one in self.unread if one[0] > sequence]
                self.engine.lock.notify_all()

    def end(self, code):
        self.close()
        self.socket.send({'type': 'watchEnd', 'code': code})

    def close(self):
        with self.engine.lock:
            self.open = False
            self.engine.lock.notify_all()


class Stream(Watch):
    """The same news for a browser: an answer that does not end, one message in each line. Nothing is confirmed."""

    def __init__(self, handler, client, body):
        super().__init__(handler.engine, handler, None, body)
        self.server, self.connection, self.client, self.tab = handler.server, handler.connection, client, body['tab']
        self.id, self.delay = secrets.token_urlsafe(16), Delay()
        self.started, self.reached, self.ending, self.silent = time.monotonic(), 0, None, False

    def next(self):
        """The next line, or None. `change` says up to which change everything was sent, so an unfinished split message has the old one."""
        first, before = self.sequence < 0, self.count
        if message := super().next():
            news = {name: one for name, one in message.get('body', message).items() if name not in ('type', 'sequence')}
        elif self.count != before:
            news = {'from': self.stands, 'at': self.stands}  # Nothing that this stream shows, but its page may wait for the number.
        else:
            return None
        if not news.get('more'):
            self.reached = self.count - self.engine.start
        return {'type': 'watch' if first else 'watchEvent', **news, 'change': self.reached, **({'stream': self.id, 'aliveSeconds': self.server.alive} if first else {})}

    def left(self):
        """Nothing may come after `watch`, so whatever can be read there means that the page has gone."""
        try:
            return bool(select.select([self.connection], [], [], 0)[0])
        except (OSError, ValueError):
            return True

    def run(self):
        engine, last = self.engine, time.monotonic()
        try:
            while not self.left():
                with engine.lock:
                    engine.tick()
                    if not self.open:
                        return
                    now, message = time.monotonic(), None
                    if self.silent:
                        pass
                    elif self.ending and not (self.waiting and self.ending in ('replaced', 'taken_over', 'resync_required')):
                        message = {'type': 'watchEnd', 'code': self.ending}
                    elif message := self.next():
                        self.last = now
                    elif now - last >= self.server.alive:
                        message = {'type': 'alive'}
                    if not message:
                        engine.lock.wait(0.05 if self.count != engine.count else 0.25)
                        continue
                line = json.dumps(message).encode() + b'\n'
                end = b'0\r\n\r\n' if message['type'] == 'watchEnd' else b''  # Without this last chunk, a page sees that the stream was cut.
                self.socket.wfile.write(b'%x\r\n%s\r\n%s' % (len(line), line, end))  # Without the lock: a page that reads nothing holds up nobody.
                last = time.monotonic()
                if end:
                    return
        except (OSError, ValueError):
            pass  # The page has gone.
        finally:
            with engine.lock:
                self.open = False
                self.server.watches.discard(self)

    def end(self, code):
        """From now on it counts no more. The line may be lost, as in the real engine."""
        with self.engine.lock:
            self.ending = self.ending or code
            self.engine.lock.notify_all()


def silences(operation, body):
    """Whether something in this request is a Stop or a Pause. Its form may still be wrong."""
    changes = body.get('changes') if operation == 'apply' else [body] if operation == 'transport' else []
    return isinstance(changes, list) and any(isinstance(one, dict) and one.get('action') in ('stop', 'pause') for one in changes)


class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    trusted = False  # Whether this request of a browser passed every check. Only then its connection stays open.
    lost = False  # Its answer never leaves.

    def log_message(self, *_):
        """Quiet: a request can hold a title."""

    @property
    def engine(self):
        return self.server.engine

    def client(self):
        """Any bearer is a client of its own: the fake checks no token. Without pairing, everybody is one."""
        if token := self.headers.get('Authorization', '').removeprefix('Bearer '):
            return hashlib.sha256(token.encode()).hexdigest()[:16]
        return None if self.server.pairing else 'browser'

    def session(self):
        """The value of our cookie. Twice in one request is none."""
        cookies = [one.strip().partition('=')[::2] for one in self.headers.get('Cookie', '').split(';')]
        ours = [value for name, value in cookies if name == self.server.cookie]
        return ours[0] if len(ours) == 1 else None

    def browser(self):
        """Which paired browser this is, or None. It counts only under /v1/browser/."""
        return self.server.sessions.get(self.session()) if self.server.pairing else 'browser'

    def allowed(self, needed=False):
        """The host is ours, and a page comes from there. With `needed`, a browser has to say where it comes from."""
        origin, host, port = self.headers.get('Origin'), self.headers.get('Host'), self.server.server_port
        if host not in (f'127.0.0.1:{port}', f'localhost:{port}') or 'Cookie' in self.headers and 'Authorization' in self.headers:
            return False
        if origin is None:
            return not needed
        return origin in self.server.origins or origin == f"http{'s' if self.server.tls else ''}://{host}"

    def cors(self):
        """Only for a page from a development server."""
        if self.headers.get('Origin') in self.server.origins:
            for name, value in (('Origin', self.headers['Origin']), ('Headers', 'Content-Type, Authorization'), ('Credentials', 'true')):
                self.send_header(f'Access-Control-Allow-{name}', value)

    def reply(self, status, body, kind='application/json', cookie=None, headers=()):
        if self.lost:
            self.close_connection = True
            return
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(status)
        self.send_header('Content-Type', kind)
        self.send_header('Content-Length', str(len(data)))
        self.send_header('Cache-Control', 'no-store')
        if not self.trusted and not self.path.startswith(('/v1/router/', '/fake/')):  # Its body could be read as the next request, with a forged origin.
            self.send_header('Connection', 'close')
        if status in (429, 503):
            self.send_header('Retry-After', '1')
        if cookie:
            self.send_header('Set-Cookie', cookie)
        for name, value in headers:
            self.send_header(name, value)
        self.cors()
        self.end_headers()
        self.wfile.write(data)

    def error(self, code, field=None):
        self.problem(Refused(code, field).answer())

    def problem(self, error):
        status = API['errors'][error['code']]['status']
        self.reply(status, {'type': f"/problems/{error['code']}", 'title': error['message'], 'status': status, 'error': error}, 'application/problem+json')

    def do_OPTIONS(self):
        self.trusted = self.lost = False
        self.reply(200 if self.allowed() else 403, {})

    def program(self):
        """These paths are for programs: a browser that is paired has only /v1/browser/."""
        return 'Authorization' in self.headers or not self.server.pairing

    def do_GET(self):
        self.trusted = self.lost = False
        path = urlsplit(self.path)
        if not self.allowed():
            return self.error('forbidden')
        if (path.path == '/v1/app' or path.path.startswith('/v1/router/')) and not (self.program() and self.client()):
            return self.reply(401, {})  # A browser has its own way in.
        if path.path == '/v1/app' and self.headers.get('Upgrade', '').lower() == 'websocket':
            return self.talk()
        if name := PATHS.get(('GET', path.path)):
            body = dict(parse_qsl(path.query, keep_blank_values=True))
            known = API['operations'][name]['request']['properties']
            for key, value in body.items():
                if known.get(key, {}).get('type') == 'integer' and value.isascii() and value.isdigit():
                    body[key] = int(value)
                elif known.get(key, {}).get('type') == 'array':
                    body[key] = value.split(',')
            return self.answer(name, body)
        self.page(path.path)

    def do_POST(self):
        self.trusted = self.lost = False
        size = self.headers.get('Content-Length', '')
        if not size.isdigit() or int(size) > LIMIT or 'Transfer-Encoding' in self.headers or len(self.headers.get_all('Content-Length')) > 1:
            self.close_connection = True
            return self.error('too_large' if size.isdigit() and int(size) > LIMIT else 'invalid_request')
        raw = self.rfile.read(int(size))
        if not self.allowed(needed=self.path.startswith('/v1/browser/')):
            return self.error('forbidden')
        try:
            body = json.loads(raw or (b'{}' if self.path in ('/v1/browser/session', '/v1/browser/leave') else b''))
        except ValueError:
            return self.error('invalid_request')
        if self.path.startswith('/v1/browser/'):
            return self.from_page(self.path.removeprefix('/v1/browser/'), body)
        if self.path.startswith('/fake/') and isinstance(body, dict):
            return self.pretend(body)
        if not self.program():
            return self.reply(401, {})
        name = PATHS.get(('POST', self.path))
        return self.answer(name, body) if name else self.error('not_found')

    def answer(self, name, body):
        good, answer = call(self.engine, name, body, self.client())
        self.reply(200, answer) if good else self.problem(answer)

    # Browsers

    def from_page(self, name, body):
        if name not in API['browser']:
            return self.error('not_found')
        client = self.browser()
        if not client and name in ('watch', 'move', 'request'):
            return self.error('not_paired')
        checked = body
        if name == 'pair' and isinstance(body, dict):  # A longer code is only wrong, and a longer name is cut.
            checked = {key: value[:64] if key in ('code', 'name') and isinstance(value, str) else value for key, value in body.items()}
        form = API['browser'][name]['request']
        if name == 'request' and isinstance(body, dict) and isinstance(body.get('op'), str) and body['op'] not in form['properties']['op']['enum']:
            return self.error('unsupported_operation', 'op')
        if fault := schema.problem(form, checked, API['defs']):
            return self.error(fault[0], fault[1] or None)
        self.trusted = bool(client) and name in ('session', 'move', 'request')
        if name != 'watch' and self.server.lose:
            self.lost = True
            if self.server.lose.pop(0) == 'request':
                return self.reply(0, {})  # It never arrived.
        if self.engine.fail:
            code, self.engine.fail = self.engine.fail, None
            return self.error(code)
        if name in ('move', 'arrive'):  # The fake has only one address.
            return self.error('move_not_possible' if name == 'move' else 'code_not_valid')
        getattr(self, f'page_{name}')(client, body)

    def page_pair(self, client, body):
        """A code works once. The page never sees the session: scripts cannot read this cookie."""
        with self.engine.lock:
            now, server = time.monotonic(), self.server
            typed = ''.join(body['code'].split()).upper().replace('-', '')
            session, until = server.repeats.get((typed, body['retryNonce']), (None, 0))
            if session not in server.sessions or now > until:
                if self.too_many('codes', CODE_TRIES):  # Only now: whose answer was lost gets it also without a try left.
                    return self.error('rate_limited')
                code, end = server.code or ('', 0)
                if now > end or not secrets.compare_digest(typed.encode(errors='replace'), code.encode()):
                    return self.error('code_not_valid')
                server.code = None
                self.forget(client)
                session = secrets.token_urlsafe(32)
                server.sessions[session] = new = f'browser-{secrets.token_hex(4)}'
                server.names[new] = body.get('name', 'Browser')
                server.repeats = {(typed, body['retryNonce']): (session, now + REPEAT_SECONDS)}
        self.reply(200, {'paired': True, 'right': self.engine.right}, cookie=self.cookie(session, 7776000))

    def cookie(self, session, seconds):
        safe = '; Secure' if self.server.tls else ''
        return f'{self.server.cookie}={session}; HttpOnly; SameSite=Strict; Path=/; Max-Age={seconds}{safe}'

    def forget(self, client):
        if client:
            with self.engine.lock:
                self.server.leaving |= {key: one for key, one in self.server.sessions.items() if one == client}
                self.server.sessions = {key: one for key, one in self.server.sessions.items() if one != client}
                self.server.end_streams('removed', client)
            self.save()

    def save(self):
        """Then nobody has to remember any more who has left."""
        if self.server.disk:
            self.server.leaving.clear()

    def page_leave(self, client, _):
        """The cookie goes only once the removal is saved: by it the engine knows who asks again."""
        known = client or self.session() in self.server.leaving
        self.forget(client)
        self.save()
        saved = self.session() not in self.server.leaving
        self.reply(200, {'saved': 'saved' if saved else 'not_on_disk', **({} if known else {'changed': False})}, cookie=self.cookie('', 0) if saved else None)

    def page_session(self, client, _):
        again = self.cookie(self.session(), 7776000) if client and self.server.pairing else None
        leaving = {'leaving': True} if self.session() in self.server.leaving else {}
        self.reply(200, {'paired': True, 'right': self.engine.right} if client else {'paired': False, **leaving}, cookie=again)

    def page_watch(self, client, body):
        server = self.server
        with self.engine.lock:
            self.engine.tick()
            if self.browser() != client:
                return self.error('not_paired')  # Removed a moment ago.
            mine = sorted((one for one in server.streams() if one.client == client and not one.left()), key=lambda one: one.started)
            if old := next((one for one in mine if one.tab == body['tab']), None):
                old.end('replaced')
            elif len(mine) >= STREAMS:
                if not body.get('takeOver'):
                    return self.error('too_many_windows')
                mine[0].end('taken_over')
            stream = Stream(self, client, body)
            server.watches.add(stream)
        if sys.platform != 'win32':
            self.connection.setsockopt(net.SOL_SOCKET, net.SO_SNDTIMEO, struct.pack('ll', STREAM_SECONDS, 0))
        try:
            self.send_response(200)
            for name, value in (('Content-Type', 'application/x-ndjson'), ('Cache-Control', 'no-store'), ('Connection', 'close'), ('Transfer-Encoding', 'chunked')):
                self.send_header(name, value)
            self.cors()
            self.end_headers()
        except OSError:
            return server.watches.discard(stream)
        stream.run()

    def page_request(self, client, body):
        operation, what = body['op'].removeprefix('router.'), body['body']
        with self.engine.lock:
            stop = operation == 'transport' and what.get('action') == 'stop'
            if not stop and self.too_many(client, ASKED) or operation == 'browse' and self.too_many(f'{client} browse', BROWSED):
                return self.error('rate_limited')
            if self.browser() != client:
                self.trusted = False
                return self.error('not_paired')  # Removed a moment ago.
            done = self.engine.requests.get((client, what.get('requestId')), (0, 0, None))[2] is not None  # Not one that somebody has only asked about.
            old = what.get('engineInstance') not in (None, self.engine.instance)
            fresh = not what.get('ask') and not what.get('check') and not done and not old
            stops = fresh and silences(operation, what)
            self.engine.tick()
            before = self.engine.count
            stream = next((one for one in self.server.streams() if one.client == client and one.id == body.get('stream')), None)
            # One that has ended cannot say how long this was under way, so it counts as too old.
            silent = not stream and time.monotonic() - self.server.stopped.get(client, -AGE_MS) < AGE_MS / 1000  # A Stop without a stream may have overtaken this.
            late = stream.delay.of(body['sentMs']) if stream else AGE_MS + 1 if 'stream' in body or silent and not what.get('check') else 0
            good, answer = call(self.engine, operation, what, client, self.server.names.get(client, 'Browser'), late, (stream.id, body['sentMs']) if stream else None)
            if stops and good and 'stream' not in body:
                self.server.end_streams('resync_required', client)  # What is still under way there is older than this Stop.
            if stops and good:
                self.server.stopped[client] = time.monotonic()
            change = {'change': self.engine.count - self.engine.start} if self.engine.count != before or good and answer.get('repeated') else {}
        self.reply(200, {'body': answer, **change}) if good else self.problem(answer)

    def too_many(self, who, most):
        """Counts one more in the last second, if there is place."""
        now, times = time.monotonic(), self.server.times
        times[who] = [one for one in times.get(who, []) if now - one < 1]
        if len(times[who]) >= most:
            return True
        times[who].append(now)
        return False

    def pretend(self, body):
        """Only the fake has this: what a home does by itself."""
        try:
            if self.path == '/fake/restart':
                self.engine.restart(body.get('crash') is True)
                self.server.sessions |= self.server.leaving  # What was not saved is as before.
                self.server.leaving.clear()
                self.server.code, self.server.repeats = None, {}  # They live only in the engine that runs.
                self.server.disconnect()
            elif self.path == '/fake/fail':
                self.engine.fail = body['code'] if body['code'] in API['errors'] else None
            elif self.path == '/fake/right':
                if body['right'] not in RIGHTS:
                    return self.error('invalid_request')
                self.engine.right = body['right']
                self.server.cut()  # The clients learn it when they begin again.
                self.server.end_streams('right_changed')
            elif self.path == '/fake/meanwhile':
                if schema.problem(API['operations']['apply']['request'], {'changes': body['changes']}, API['defs']):
                    return self.error('invalid_request')
                with self.engine.lock:
                    self.engine.meanwhile = body['changes']
            elif self.path == '/fake/code':
                return self.reply(200, {'code': self.server.new_code()})
            elif self.path == '/fake/disconnect':
                self.server.disconnect()
            elif self.path == '/fake/remove-sessions':
                for client in set(self.server.sessions.values()):
                    self.forget(client)
            elif self.path == '/fake/resync':
                for watch in list(self.server.watches):
                    watch.end('resync_required')
            elif self.path == '/fake/end':
                if schema.problem({'$ref': '#/defs/word'}, body['code'], API['defs']):
                    return self.error('invalid_request')
                self.server.end_streams(body['code'])
            elif self.path == '/fake/silent':
                for stream in self.server.streams():
                    stream.silent = True
            elif self.path == '/fake/disk':
                self.server.disk = body['works'] is True
                self.engine.disk_slow = 'not_guarded' if body.get('guarded') is False else body.get('slow') is True
            elif self.path == '/fake/library':
                self.engine.lose_music(body['lost'])
            elif self.path == '/fake/lose':
                times = body.get('times', 1)
                if body['what'] not in ('request', 'answer') or type(times) is not int or not 0 <= times <= 100:
                    return self.error('invalid_request')
                self.server.lose = [body['what']] * times
            elif self.path == '/fake/search':
                if type(body.get('slow', 0)) is not int or not 0 <= body.get('slow', 0) <= 60:
                    return self.error('invalid_request')
                self.engine.search_slow, self.engine.search_many = body.get('slow', 0), body.get('many', False) is True
            elif self.path == '/fake/sleep':
                self.engine.sleeps = body['works'] is True
                self.engine.tick()
            elif self.path == '/fake/found':
                with self.engine.lock:
                    self.engine.offers = copy.deepcopy(lines.OFFERS) if body['works'] is True else {}
                    if body['works'] is True and body.get('moved') is True:
                        del self.engine.offers['of-4']
                        self.engine.offers['of-6'] = copy.deepcopy(lines.MOVED)
                    self.engine._new_setup()
            elif self.path == '/fake/settings':
                if body['kept'] is not None and schema.problem({'$ref': '#/defs/word'}, body['kept'], API['defs']):
                    return self.error('invalid_request')
                with self.engine.lock:
                    self.engine.kept, self.engine.secrets_work = body['kept'], body.get('secrets', True) is True
                    self.engine._new_setup()
            elif self.path == '/fake/notice':
                note = {'id': secrets.token_hex(16), 'time': int(time.time() * 1000), **{key: body[key] for key in ('kind', 'cause', 'from', 'to') if key in body}}
                if schema.problem(API['operations']['notices']['answer'], {'notices': [note]}, API['defs']):
                    return self.error('invalid_request')
                with self.engine.lock:
                    self.engine.notes.append(note)
                    self.engine._new_setup()
            elif self.path == '/fake/pretend':
                self.engine.pretend(**body)
            else:
                return self.error('not_found')
        except (KeyError, TypeError):
            return self.error('invalid_request')
        self.reply(200, {})

    def page(self, path):
        folder = self.server.page
        file = folder and (folder / (path.lstrip('/') or 'index.html')).resolve()
        hidden = any(part.startswith('.') for part in path.split('/')) or self.headers.get('Sec-Fetch-Site') == 'cross-site'
        if not file or hidden or folder not in file.parents or not file.is_file():
            return self.error('not_found')
        self.reply(200, file.read_bytes(), TYPES.get(file.suffix, 'application/octet-stream'), headers=PAGE)

    # WebSocket

    def talk(self):
        key = self.headers.get('Sec-WebSocket-Key', '')
        offered = [one.strip() for one in self.headers.get('Sec-WebSocket-Protocol', '').split(',')]
        self.close_connection = True
        if PROTOCOL not in offered or not key:
            return self.error('invalid_request')
        self.send_response_only(101)  # No Server and no Date: the engine sends neither.
        self.send_header('Upgrade', 'websocket')
        self.send_header('Connection', 'Upgrade')
        self.send_header('Sec-WebSocket-Accept', base64.b64encode(hashlib.sha1((key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()).decode())
        self.send_header('Sec-WebSocket-Protocol', PROTOCOL)
        if self.headers.get('Cassist-Router') == '1':
            self.send_header('Cassist-Router', '1')
        self.end_headers()
        socket, watch, last, open_ones = Socket(self.rfile, self.wfile), None, 0, set()
        socket.connection, client = self.connection, self.client()
        if sys.platform != 'win32':  # There, this option has another form.
            self.connection.setsockopt(net.SOL_SOCKET, net.SO_SNDTIMEO, struct.pack('ll', SEND_SECONDS, 0))  # So nobody holds up the others.
        socket.send({'type': 'hello', 'version': 1, 'engineInstance': self.engine.instance, 'connectionId': secrets.token_urlsafe(16), 'binding': 'direct_tls', 'maxInFlight': 4})
        self.server.sockets.add(socket)

        delay, line = Delay(), secrets.token_urlsafe(16)

        def work(message, late):
            with self.engine.lock:  # Answers and events come in the order of the changes.
                good, answer = call(self.engine, message['op'].removeprefix('router.') if message['op'].startswith('router.') else '', message['body'], client, late=late,
                                    line=(line, message['sentMs'], 'in order') if 'sentMs' in message else None)
                open_ones.discard(message['id'])
                try:
                    socket.send({'type': 'result', 'id': message['id'], 'body': answer} if good else {'type': 'error', 'id': message['id'], 'error': answer})
                except (OSError, ValueError):
                    pass

        try:
            while True:
                message = json.loads(socket.receive())
                kind = message.get('type') if isinstance(message, dict) else None
                form = API['messages'].get(kind) if isinstance(kind, str) and kind in ('request', 'watchAck', 'watchClose') else None
                known = {**message, 'op': 'router.state'} if kind == 'request' and isinstance(message.get('op'), str) else message
                if form and (fault := schema.problem(form, known, API['defs'])):
                    if kind != 'request' or type(message.get('id')) is not int or not last < message['id'] < 2 ** 32:
                        raise Gone  # The real engine ends such a connection too.
                    last = message['id']
                    socket.send({'type': 'error', 'id': last, 'error': Refused(fault[0], fault[1] or None).answer()})
                    continue
                late = delay.of(message['sentMs']) if 'sentMs' in message else 0  # In the order in which they come.
                if watch and 'seen' in message:
                    watch.acknowledge(message['seen'])
                if kind == 'watchAck' and watch:
                    watch.acknowledge(message.get('sequence'))
                elif kind == 'watchClose' and watch:
                    watch.close()
                    watch = None
                elif kind == 'request':
                    id = message.get('id')
                    if type(id) is not int or id <= last or not isinstance(message.get('op'), str):
                        raise Gone
                    last = id
                    if message['op'] == 'router.watch':
                        if fault := schema.problem(API['operations']['watch']['request'], message.get('body'), API['defs']):
                            socket.send({'type': 'error', 'id': id, 'error': Refused(fault[0], fault[1] or None).answer()})
                            continue
                        if watch:
                            watch.close()
                            self.server.watches.discard(watch)
                        with self.engine.lock:
                            watch = Watch(self.engine, socket, id, message['body'])
                        self.server.watches.add(watch)
                        threading.Thread(target=watch.run, daemon=True).start()
                        continue
                    body = message.get('body')
                    stop = message['op'] == 'router.transport' and isinstance(body, dict) and body.get('action') == 'stop'
                    if message['op'] == 'router.search':  # It has a place of its own; a newer one ends it.
                        threading.Thread(target=work, args=({**message, 'body': body}, late), daemon=True).start()
                        continue
                    if len(open_ones) >= (5 if stop else 4):
                        socket.send({'type': 'error', 'id': id, 'error': Refused('rate_limited').answer()})
                        continue
                    open_ones.add(id)
                    if message['op'] in ('router.apply', 'router.transport', 'router.output'):
                        work({**message, 'body': body}, late)  # In the order in which they were sent.
                    else:
                        threading.Thread(target=work, args=({**message, 'body': body}, late), daemon=True).start()
                elif kind not in ('watchAck', 'watchClose', 'cancel'):
                    raise Gone
        except (Gone, OSError, ValueError):
            pass
        finally:
            self.server.sockets.discard(socket)
            if watch:
                watch.close()
                self.server.watches.discard(watch)


class Server(ThreadingHTTPServer):
    daemon_threads = True

    def handle_error(self, request, client_address):
        """A client that goes away is no fault."""
        if not isinstance(sys.exc_info()[1], (ConnectionError, TimeoutError, ssl.SSLError)):
            super().handle_error(request, client_address)

    def new_code(self):
        code = ''.join(secrets.choice(LETTERS) for _ in range(8))
        self.code = code, time.monotonic() + CODE_SECONDS
        return f'{code[:4]}-{code[4:]}'

    def streams(self):
        with self.engine.lock:
            return [one for one in self.watches if isinstance(one, Stream) and not one.ending]

    def end_streams(self, code, client=None):
        """All of one browser, or all."""
        for stream in self.streams():
            if client in (None, stream.client):
                stream.end(code)

    def disconnect(self):
        """Everything ends without a word."""
        self.cut()
        for watch in list(self.watches):
            watch.close()

    def cut(self):
        """As if the network of the apps had gone."""
        for socket in list(self.sockets):
            try:
                socket.connection.shutdown(2)
            except OSError:
                pass


def serve(engine=None, port=0, page=None, origins=(), pairing=False, certificate=None):
    server = Server(('127.0.0.1', port), Handler)
    server.engine, server.page, server.origins = engine or Engine(), page and Path(page).resolve(), set(origins)
    server.sockets, server.watches, server.sessions, server.tls = set(), set(), {}, bool(certificate)
    server.pairing, server.code, server.cookie = pairing, None, '__Host-cassist' if certificate else 'cassist'
    server.leaving, server.disk, server.stopped = {}, True, {}
    server.repeats, server.times, server.names, server.lose, server.alive = {}, {}, {}, [], 15
    if certificate:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(certificate)
        server.socket = context.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)  # In the thread of each connection.
    return server


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='A made-up Cassist engine, for tests of clients. It plays nothing.')
    parser.add_argument('--port', type=int, default=8787)
    parser.add_argument('--page', help='a folder with a web page to serve')
    parser.add_argument('--world', choices=('empty', 'home', 'studio', 'crowded'), default='home')
    parser.add_argument('--right', choices=RIGHTS, default='setup', help='what every client may do')
    parser.add_argument('--real-fades', action='store_true', help='a fade takes its time; without it, it is at its end at once')
    parser.add_argument('--need-pairing', action='store_true', help='a browser needs a code first')
    parser.add_argument('--certificate', help='a PEM file with a certificate and its key, for HTTPS')
    parser.add_argument('--allow-origin', action='append', default=[], help='another address that a page may come from')
    options = parser.parse_args()
    server = serve(Engine(home=options.world, real_fades=options.real_fades), options.port, options.page, options.allow_origin, options.need_pairing, options.certificate)
    server.engine.right = options.right
    print(f'Fake engine on http{"s" if server.tls else ""}://127.0.0.1:{server.server_port}. It plays nothing. Stop it with Ctrl-C.', flush=True)
    if server.pairing:
        print(f'Code for a browser, for 5 minutes: {server.new_code()}', flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
