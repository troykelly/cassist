#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""The fake engine over WebSocket and HTTP. See README.md beside it.

    tools/fake-engine/server.py [--port 8787] [--page FOLDER] [--world home] [--right view] [--need-pairing]
"""
import argparse
import base64
import hashlib
import json
import secrets
import socket as net
import ssl
import struct
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qsl, urlsplit

import schema
from model import API, LISTS, RIGHTS, Engine, Refused, call

PROTOCOL = 'cassist.app.v1'
SOCKETS = ('/v1/app', '/v1/browser/app')
LIMIT, PART = 8 * 1024, 16 * 1024
JOIN_SECONDS, ACK_SECONDS, SEND_SECONDS = 0.1, 10, 10
MESSAGES, BYTES = 8, 64 * 1024  # So much may be on the way without a confirmation.
LETTERS = '23456789ABCDEFGHJKLMNPQRSTUVWXYZ'
CODE_SECONDS, CODE_TRIES = 300, 5
PATHS = {(one['http']['method'].upper(), one['http']['path']): name for name, one in API['operations'].items() if one['http']}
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

    def parts(self, news, head, begin):
        """Cuts news into messages. Things come before the routes that need them, and removed routes before removed things."""
        rest = [('removed', name, id) for name in LISTS[::-1] for id in news.get('removed', {}).get(name, [])]
        rest += [('changed', name, one) for name in LISTS for one in news.get('changed', {}).get(name, [])]
        while True:
            part, size = {**head}, 400
            head.pop('resumed', None)
            while rest and (size := size + len(json.dumps(rest[0][2])) + 20) < PART:
                where, name, one = rest.pop(0)
                part.setdefault(where, {}).setdefault(name, []).append(one)
            if 'setupAt' in news:
                part['setupAt'] = news.pop('setupAt')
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
                news.setdefault('setupAt', engine.setup_at())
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
            self.waiting = list(self.parts(news, head, self.sequence < 0))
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
                self.unread = [one for one in self.unread if one[0] > sequence]
                self.engine.lock.notify_all()

    def end(self, code):
        self.close()
        self.socket.send({'type': 'watchEnd', 'code': code})

    def close(self):
        with self.engine.lock:
            self.open = False
            self.engine.lock.notify_all()


class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *_):
        """Quiet: a request can hold a title."""

    @property
    def engine(self):
        return self.server.engine

    def client(self):
        """Any bearer is a client of its own: the fake checks no token. A browser has a session, if pairing is on. None: neither."""
        if token := self.headers.get('Authorization', '').removeprefix('Bearer '):
            return hashlib.sha256(token.encode()).hexdigest()[:16]
        if not self.server.pairing:
            return 'browser'
        cookies = dict(one.strip().partition('=')[::2] for one in self.headers.get('Cookie', '').split(';'))
        return self.server.sessions.get(cookies.get(self.server.cookie))

    def allowed(self, needed=False):
        """The host is ours, and a page comes from there. With `needed`, a browser has to say where it comes from."""
        origin, host, port = self.headers.get('Origin'), self.headers.get('Host'), self.server.server_port
        if host not in (f'127.0.0.1:{port}', f'localhost:{port}') or 'Cookie' in self.headers and 'Authorization' in self.headers:
            return False
        if origin is None:
            return not (needed and self.server.pairing and 'Authorization' not in self.headers)
        return origin in self.server.origins or origin == f"http{'s' if self.server.tls else ''}://{host}"

    def reply(self, status, body, kind='application/json', cookie=None):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(status)
        self.send_header('Content-Type', kind)
        self.send_header('Content-Length', str(len(data)))
        self.send_header('Cache-Control', 'no-store')
        if status in (429, 503):
            self.send_header('Retry-After', '1')
        if cookie:
            self.send_header('Set-Cookie', cookie)
        if self.headers.get('Origin') in self.server.origins:
            self.send_header('Access-Control-Allow-Origin', self.headers['Origin'])
            self.send_header('Access-Control-Allow-Headers', 'Content-Type, Authorization')
        self.end_headers()
        self.wfile.write(data)

    def error(self, code):
        self.problem(Refused(code).answer())

    def problem(self, error):
        status = API['errors'][error['code']]['status']
        self.reply(status, {'type': f"/problems/{error['code']}", 'title': error['message'], 'status': status, 'error': error}, 'application/problem+json')

    def do_OPTIONS(self):
        self.reply(200 if self.allowed() else 403, {})

    def program(self):
        """The HTTP paths are for programs: a browser that is paired has only the WebSocket."""
        return 'Authorization' in self.headers or not self.server.pairing

    def do_GET(self):
        path = urlsplit(self.path)
        if not self.allowed():
            return self.error('forbidden')
        if path.path == '/v1/browser/session':
            if self.server.pairing and 'Origin' not in self.headers and self.headers.get('Sec-Fetch-Site') != 'same-origin':
                return self.error('forbidden')
            paired = bool(self.client())
            cookies = dict(one.strip().partition('=')[::2] for one in self.headers.get('Cookie', '').split(';'))
            again = self.cookie(cookies[self.server.cookie], 7776000) if paired and self.server.cookie in cookies else None
            return self.reply(200, {'paired': paired, 'rights': list(RIGHTS[:RIGHTS.index(self.engine.right) + 1]) if paired else []}, cookie=again)
        if path.path in SOCKETS and not self.allowed(needed=True):
            return self.error('forbidden')
        if path.path == '/v1/app' and self.server.pairing and 'Authorization' not in self.headers:
            return self.reply(401, {})  # A browser has its own way in.
        if path.path in SOCKETS and not self.client() or path.path.startswith('/v1/router/') and not self.program():
            return self.reply(401, {})
        if path.path in SOCKETS and self.headers.get('Upgrade', '').lower() == 'websocket':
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
        size = self.headers.get('Content-Length', '')
        if not size.isdigit() or int(size) > LIMIT:
            self.close_connection = True
            return self.error('too_large' if size.isdigit() else 'invalid_request')
        raw = self.rfile.read(int(size))
        if not self.allowed():
            return self.error('forbidden')
        try:
            body = json.loads(raw)
        except ValueError:
            return self.error('invalid_request')
        if self.path.startswith('/v1/browser/') and not self.allowed(needed=True):
            return self.error('forbidden')
        if self.path == '/v1/browser/pair' and isinstance(body, dict):
            return self.pair(body)
        if self.path == '/v1/browser/leave':
            return self.leave()
        if self.path.startswith('/fake/') and isinstance(body, dict):
            return self.pretend(body)
        if not self.program():
            return self.reply(401, {})
        name = PATHS.get(('POST', self.path))
        return self.answer(name, body) if name else self.error('not_found')

    def answer(self, name, body):
        good, answer = call(self.engine, name, body, self.client())
        self.reply(200, answer) if good else self.problem(answer)

    def pair(self, body):
        """A code works once. The page never sees the session: scripts cannot read this cookie."""
        with self.engine.lock:
            code, end, tries = self.server.code or ('', 0, 0)
            typed = str(body.get('code')).upper().replace('-', '').encode()
            if time.monotonic() > end or not tries or not secrets.compare_digest(typed, code.encode()):
                self.server.code = (code, end, tries - 1) if tries else None
                return self.reply(403, {'error': {'code': 'code_not_valid'}})
            self.server.code = None
            self.forget()
            session = secrets.token_urlsafe(32)
            self.server.sessions[session] = f'browser-{secrets.token_hex(4)}'
        self.reply(200, {}, cookie=self.cookie(session, 7776000))

    def cookie(self, session, seconds):
        safe = '; Secure' if self.server.tls else ''
        return f'{self.server.cookie}={session}; HttpOnly; SameSite=Strict; Path=/; Max-Age={seconds}{safe}'

    def forget(self):
        client = self.server.pairing and self.client()
        self.server.sessions = {key: one for key, one in self.server.sessions.items() if one != client}
        if client:
            self.server.cut(lambda socket: socket.client == client)

    def leave(self):
        self.forget()
        self.reply(200, {}, cookie=self.cookie('', 0))

    def pretend(self, body):
        """Only the fake has this: what a home does by itself."""
        try:
            if self.path == '/fake/restart':
                self.engine.restart()
            elif self.path == '/fake/fail':
                self.engine.fail = body['code'] if body['code'] in API['errors'] else None
            elif self.path == '/fake/right':
                if body['right'] not in RIGHTS:
                    return self.error('invalid_request')
                self.engine.right = body['right']
                self.server.cut(lambda socket: True)  # The clients learn it when they begin again.
            elif self.path == '/fake/code':
                return self.reply(200, {'code': self.server.new_code()})
            elif self.path == '/fake/disconnect':
                self.server.cut(lambda socket: True)
            elif self.path == '/fake/remove-sessions':
                self.server.sessions.clear()
                self.server.cut(lambda socket: socket.browser)
            elif self.path == '/fake/resync':
                for watch in list(self.server.watches):
                    watch.end('resync_required')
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
        self.reply(200, file.read_bytes(), TYPES.get(file.suffix, 'application/octet-stream'))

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
        socket.connection, socket.client = self.connection, self.client()
        if sys.platform != 'win32':  # There, this option has another form.
            self.connection.setsockopt(net.SOL_SOCKET, net.SO_SNDTIMEO, struct.pack('ll', SEND_SECONDS, 0))  # So nobody holds up the others.
        socket.send({'type': 'hello', 'version': 1, 'engineInstance': self.engine.instance, 'connectionId': secrets.token_urlsafe(16), 'binding': 'direct_tls', 'maxInFlight': 4})
        socket.browser, client = 'Authorization' not in self.headers, socket.client
        self.server.sockets.add(socket)

        def work(message):
            with self.engine.lock:  # Answers and events come in the order of the changes.
                good, answer = call(self.engine, message['op'].removeprefix('router.') if message['op'].startswith('router.') else '', message['body'], client)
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
                    if len(open_ones) >= (5 if stop else 4):
                        socket.send({'type': 'error', 'id': id, 'error': Refused('rate_limited').answer()})
                        continue
                    open_ones.add(id)
                    threading.Thread(target=work, args=({**message, 'body': body},), daemon=True).start()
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
        code = ''.join(secrets.choice(LETTERS) for _ in range(10))
        self.code = code, time.monotonic() + CODE_SECONDS, CODE_TRIES
        return f'{code[:5]}-{code[5:]}'

    def cut(self, wanted):
        """As if the network had gone."""
        for socket in list(self.sockets):
            if wanted(socket):
                try:
                    socket.connection.shutdown(2)
                except OSError:
                    pass


def serve(engine=None, port=0, page=None, origins=(), pairing=False, certificate=None):
    server = Server(('127.0.0.1', port), Handler)
    server.engine, server.page, server.origins = engine or Engine(), page and Path(page).resolve(), set(origins)
    server.sockets, server.watches, server.sessions, server.tls = set(), set(), {}, bool(certificate)
    server.pairing, server.code, server.cookie = pairing, None, '__Host-cassist' if certificate else 'cassist'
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
