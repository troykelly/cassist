#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""The fake engine over WebSocket and HTTP. See README.md beside it.

    tools/fake-engine/server.py [--port 8787] [--page FOLDER] [--world home] [--need-pairing]
"""
import argparse
import base64
import hashlib
import json
import secrets
import ssl
import struct
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qsl, urlsplit

from model import API, LISTS, Engine, call

PROTOCOL = 'cassist.app.v1'
LIMIT, PART = 8 * 1024, 16 * 1024
STATUS = {'unknown_field': 400, 'invalid_request': 400, 'forbidden': 403, 'not_found': 404, 'rate_limited': 429, 'unavailable': 503}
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
            self.writer.write(head + data)
            self.writer.flush()

    def send(self, message):
        self._send(1, json.dumps(message).encode())


class Watch:
    """One part without acknowledgement at a time. The rest is only known as: newer than this."""

    def __init__(self, engine, socket, id, request):
        self.engine, self.socket, self.id, self.request = engine, socket, id, request
        self.count, self.sequence, self.free, self.open = -1, -1, True, True
        self.waiting = []  # Parts of the present news.

    def parts(self, changed, removed, at):
        """Cuts news into messages. Both ends of a route come before or with it."""
        rest = [('removed', name, id) for name in LISTS for id in removed[name]] + [('changed', name, one) for name in LISTS for one in changed[name]]
        while True:
            part = {'at': at, 'changed': {name: [] for name in LISTS}, 'removed': {name: [] for name in LISTS}, 'more': False}
            size = 400
            while rest and (size := size + len(json.dumps(rest[0][2])) + 2) < PART:
                where, name, one = rest.pop(0)
                part[where][name].append(one)
            part['more'] = bool(rest)
            yield part
            if not rest:
                return

    def run(self):
        engine = self.engine
        try:
            while self.open:
                with engine.lock:
                    engine.tick()
                    if not self.free or not self.waiting and self.count == engine.count:
                        engine.lock.wait(0.25)
                        continue
                    if not self.waiting:
                        changed, removed = engine.since(self.count)
                        if self.count < 0:
                            removed = {name: [] for name in LISTS}
                        self.count = engine.count
                        self.waiting = list(self.parts(changed, removed, engine._at()))
                    part, self.free, self.sequence = self.waiting.pop(0), False, self.sequence + 1
                body = {'watchId': self.id, 'sequence': self.sequence, **part}
                if self.sequence == 0:
                    self.socket.send({'type': 'result', 'id': self.request, 'body': {'engineInstance': engine.instance, **body}})
                else:
                    self.socket.send({'type': 'watchEvent', **body})
        except (OSError, ValueError):
            pass  # The connection has ended.

    def acknowledge(self, sequence):
        with self.engine.lock:
            if sequence == self.sequence:
                self.free = True
                self.engine.lock.notify_all()

    def end(self, code):
        self.close()
        self.socket.send({'type': 'watchEnd', 'watchId': self.id, 'code': code})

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
        if not self.server.code:
            return 'browser'
        cookies = dict(one.strip().partition('=')[::2] for one in self.headers.get('Cookie', '').split(';'))
        return self.server.sessions.get(cookies.get('cassist'))

    def allowed(self):
        origin = self.headers.get('Origin')
        return origin is None or origin in self.server.origins or urlsplit(origin).netloc == self.headers.get('Host')

    def reply(self, status, body, kind='application/json', cookie=None):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(status)
        self.send_header('Content-Type', kind)
        self.send_header('Content-Length', str(len(data)))
        self.send_header('Cache-Control', 'no-store')
        if cookie:
            self.send_header('Set-Cookie', cookie)
        if self.headers.get('Origin') in self.server.origins:
            self.send_header('Access-Control-Allow-Origin', self.headers['Origin'])
            self.send_header('Access-Control-Allow-Headers', 'Content-Type, Authorization')
        self.end_headers()
        self.wfile.write(data)

    def error(self, code):
        self.reply(STATUS.get(code, 409), {'error': {'code': code, **API['errors'][code], 'change': None, 'field': None, 'id': None, 'current': None, 'retryAfterMs': None}})

    def do_OPTIONS(self):
        self.reply(200 if self.allowed() else 403, {})

    def do_GET(self):
        path = urlsplit(self.path)
        if not self.allowed():
            return self.error('forbidden')
        api = path.path == '/v1/app' or path.path.startswith('/router/')
        if api and not self.client():
            return self.reply(401, {})
        if path.path == '/v1/app' and self.headers.get('Upgrade', '').lower() == 'websocket':
            return self.talk()
        if name := PATHS.get(('GET', path.path)):
            body = dict(parse_qsl(path.query, keep_blank_values=True))
            known = API['operations'][name]['request']['properties']
            for key, value in body.items():
                if known.get(key, {}).get('type') == 'integer' and value.isdigit():
                    body[key] = int(value)
            return self.answer(name, body)
        self.page(path.path)

    def do_POST(self):
        size = self.headers.get('Content-Length', '')
        if not size.isdigit() or int(size) > LIMIT:
            self.close_connection = True
            return self.error('invalid_request')
        raw = self.rfile.read(int(size))
        if not self.allowed():
            return self.error('forbidden')
        try:
            body = json.loads(raw)
        except ValueError:
            return self.error('invalid_request')
        if self.path == '/pair' and isinstance(body, dict):
            return self.pair(body)
        if self.path.startswith('/fake/') and isinstance(body, dict):
            return self.pretend(body)
        if not self.client():
            return self.reply(401, {})
        name = PATHS.get(('POST', self.path))
        return self.answer(name, body) if name else self.error('not_found')

    def answer(self, name, body):
        good, answer = call(self.engine, name, body, self.client())
        self.reply(200 if good else STATUS.get(answer['code'], 409), answer if good else {'error': answer})

    def pair(self, body):
        """A code works once. The page never sees the session: scripts cannot read this cookie."""
        with self.engine.lock:
            if not self.server.code or not secrets.compare_digest(str(body.get('code')), self.server.code):
                return self.reply(403, {})
            self.server.code = secrets.token_hex(8)
            session = secrets.token_urlsafe(32)
            self.server.sessions[session] = f'browser-{len(self.server.sessions) + 1}'
        safe = '; Secure' if self.server.tls else ''
        self.reply(200, {}, cookie=f'cassist={session}; HttpOnly; SameSite=Strict; Path=/{safe}')

    def pretend(self, body):
        """Only the fake has this: what a home does by itself."""
        try:
            if self.path == '/fake/restart':
                self.engine.restart()
            elif self.path == '/fake/fail':
                self.engine.fail = body['code'] if body['code'] in API['errors'] else None
            elif self.path == '/fake/disconnect':
                self.server.cut(lambda socket: True)
            elif self.path == '/fake/remove-sessions':
                self.server.sessions.clear()
                self.server.cut(lambda socket: socket.browser)
            elif self.path == '/fake/resync':
                for watch in list(self.server.watches):
                    watch.end('resync_required')
            else:
                self.engine.pretend(**body)
        except (KeyError, TypeError):
            return self.error('invalid_request')
        self.reply(200, {})

    def page(self, path):
        folder = self.server.page
        file = folder and (folder / (path.lstrip('/') or 'index.html')).resolve()
        if not file or folder not in file.parents or not file.is_file():
            return self.error('not_found')
        self.reply(200, file.read_bytes(), TYPES.get(file.suffix, 'application/octet-stream'))

    # WebSocket

    def talk(self):
        key = self.headers.get('Sec-WebSocket-Key', '')
        offered = [one.strip() for one in self.headers.get('Sec-WebSocket-Protocol', '').split(',')]
        self.close_connection = True
        if PROTOCOL not in offered or not key:
            return self.error('invalid_request')
        self.send_response(101)
        self.send_header('Upgrade', 'websocket')
        self.send_header('Connection', 'Upgrade')
        self.send_header('Sec-WebSocket-Accept', base64.b64encode(hashlib.sha1((key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()).decode())
        self.send_header('Sec-WebSocket-Protocol', PROTOCOL)
        if self.headers.get('Cassist-Router') == '1':
            self.send_header('Cassist-Router', '1')
        self.end_headers()
        socket, watch, last, open_ones = Socket(self.rfile, self.wfile), None, 0, set()
        socket.connection = self.connection
        socket.send({'type': 'hello', 'version': 1, 'engineInstance': self.engine.instance, 'connectionId': 'connection-1', 'binding': 'direct_tls', 'maxInFlight': 4})
        socket.browser, client = 'Authorization' not in self.headers, self.client()
        self.server.sockets.add(socket)

        def work(message):
            good, answer = call(self.engine, message['op'].removeprefix('router.'), message['body'], client)
            open_ones.discard(message['id'])
            try:
                socket.send({'type': 'result', 'id': message['id'], 'body': answer} if good else {'type': 'error', 'id': message['id'], 'error': answer})
            except (OSError, ValueError):
                pass

        try:
            while True:
                message = json.loads(socket.receive())
                kind = message.get('type') if isinstance(message, dict) else None
                if kind == 'watchAck' and watch and message.get('watchId') == watch.id:
                    watch.acknowledge(message.get('sequence'))
                elif kind == 'watchClose' and watch and message.get('watchId') == watch.id:
                    watch.close()
                    watch = None
                elif kind == 'request':
                    id = message.get('id')
                    if type(id) is not int or id <= last or not isinstance(message.get('op'), str):
                        raise Gone
                    last = id
                    if message['op'] == 'router.watch' and message.get('body') == {}:
                        if watch:
                            watch.close()
                            self.server.watches.discard(watch)
                        watch = Watch(self.engine, socket, f'watch-{id}', id)
                        self.server.watches.add(watch)
                        threading.Thread(target=watch.run, daemon=True).start()
                        continue
                    body = message.get('body')
                    stop = message['op'] == 'router.transport' and isinstance(body, dict) and body.get('action') == 'stop'
                    if len(open_ones) >= (4 if stop else 3):
                        error = {'code': 'rate_limited', **API['errors']['rate_limited'], 'change': None, 'field': None, 'id': None, 'current': None, 'retryAfterMs': 1000}
                        socket.send({'type': 'error', 'id': id, 'error': error})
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
        if not isinstance(sys.exc_info()[1], (ConnectionError, TimeoutError)):
            super().handle_error(request, client_address)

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
    server.code = secrets.token_hex(8) if pairing else None
    if certificate:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(certificate)
        server.socket = context.wrap_socket(server.socket, server_side=True)
    return server


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='A made-up Cassist engine, for tests of clients. It plays nothing.')
    parser.add_argument('--port', type=int, default=8787)
    parser.add_argument('--page', help='a folder with a web page to serve')
    parser.add_argument('--world', choices=('empty', 'home', 'studio', 'crowded'), default='home')
    parser.add_argument('--need-pairing', action='store_true', help='a browser needs a code first')
    parser.add_argument('--certificate', help='a PEM file with a certificate and its key, for HTTPS')
    parser.add_argument('--allow-origin', action='append', default=[], help='another address that a page may come from')
    options = parser.parse_args()
    server = serve(Engine(home=options.world), options.port, options.page, options.allow_origin, options.need_pairing, options.certificate)
    print(f'Fake engine on http{"s" if server.tls else ""}://127.0.0.1:{server.server_port}. It plays nothing. Stop it with Ctrl-C.', flush=True)
    if server.code:
        print(f'Code for the first browser: {server.code}', flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
