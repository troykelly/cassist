# SPDX-License-Identifier: Apache-2.0
"""The fake engine keeps the rules of api/router/README.md, over WebSocket and HTTP."""
import base64
import http.client
import json
import os
import socket
import struct
import threading
import unittest
from pathlib import Path

import schema
import server as fake
from model import API, LISTS, Engine, call

EXAMPLES = json.loads((Path(__file__).parents[2] / 'api/router/examples.json').read_text())
RID = {'requestId': 'req-1', 'engineInstance': 'engine-1'}


def play(output='out-kitchen', source='tide', **more):
    return {'kind': 'playHere', 'output': output, 'source': {'id': source}, **more}


class Rules(unittest.TestCase):
    def setUp(self):
        self.now = 1000.0
        self.engine = Engine(clock=lambda: self.now)

    def ask(self, operation, body, client='client-1'):
        good, answer = call(self.engine, operation, body, client)
        part = API['operations'][operation]['answer'] if good else {'$ref': '#/defs/error'}
        self.assertIsNone(schema.problem(part, answer, API['defs']))
        return answer

    def apply(self, *changes, **more):
        return self.ask('apply', {'changes': list(changes), **more})

    def state(self):
        state = self.ask('state', {})
        return {name: {one['id']: one for one in state[name]} for name in LISTS}

    def heard(self, output):
        return sorted(route['from'] for route in self.state()['routes'].values() if route['to'] == output)

    def test_it_takes_and_refuses_the_shared_requests(self):
        for operation, sides in EXAMPLES.items():
            if operation in ('errors', 'messages'):
                continue
            part = API['operations'][operation]['request']
            for case in sides['request']['valid']:
                self.assertIsNone(schema.problem(part, case['body'], API['defs']), case['note'])
            for case in sides['request']['invalid']:
                if case['rule'] == 'schema':
                    self.assertIsNotNone(schema.problem(part, case['body'], API['defs']), case['note'])

    def test_play_here_makes_one_player_and_uses_it_again(self):
        first = self.apply(play())['results'][0]['id']
        self.assertEqual(self.state()['inputs'][first]['name'], 'Synthetic kitchen player')
        self.assertEqual(self.apply(play(source='night'))['code'], 'output_busy')
        self.assertEqual(self.apply(play(source='night', ifBusy='mix'))['code'], 'output_busy')
        self.assertEqual(self.apply(play(source='night', ifBusy='replace'))['results'][0]['id'], first)
        self.apply({'kind': 'setRoutes', 'to': 'out-kitchen', 'from': ['in-studio']})
        self.assertEqual(self.state()['inputs'][first]['reason'], 'no_output')
        self.assertEqual(self.apply(play(ifBusy='replace'))['results'][0]['id'], first)
        self.assertEqual(self.heard('out-kitchen'), [first])

    def test_joined_rooms_stay_together(self):
        self.apply({'kind': 'playHere', 'output': 'out-kitchen', 'ref': 'a'}, {'kind': 'setRoutes', 'to': 'out-living', 'from': ['ref:a']})
        self.apply(play('out-living'))
        self.assertEqual(self.heard('out-kitchen'), self.heard('out-living'))
        self.assertEqual(self.state()['outputs']['out-kitchen']['connection'], 'connected')

    def test_all_or_none(self):
        before = self.ask('state', {})
        answer = self.apply(play(), {'kind': 'route', 'from': 'in-studio', 'to': 'out-nowhere'})
        self.assertEqual((answer['code'], answer['change'], answer['id']), ('not_found', 1, 'out-nowhere'))
        self.assertEqual(self.ask('state', {}), before)
        self.assertEqual(self.apply(play(), check=True)['wouldEnd'], [])
        self.assertEqual(self.ask('state', {}), before)

    def test_a_circle_is_refused(self):
        a, b = (one['id'] for one in self.apply({'kind': 'createBus', 'name': 'A'}, {'kind': 'createBus', 'name': 'B'})['results'])
        self.assertEqual(self.apply({'kind': 'route', 'from': a, 'to': b}, {'kind': 'route', 'from': b, 'to': a})['code'], 'loop')
        self.assertEqual(self.apply({'kind': 'route', 'from': a, 'to': a})['code'], 'loop')

    def test_the_same_request_acts_once(self):
        self.apply(play())
        body = {'input': 'in-1', 'action': 'next', **RID}
        self.assertNotIn('repeated', self.ask('transport', body))
        title = self.state()['inputs']['in-1']['player']['track']['title']
        self.assertTrue(self.ask('transport', body)['repeated'])
        self.assertEqual(self.state()['inputs']['in-1']['player']['track']['title'], title)
        self.assertEqual(self.ask('transport', {**body, 'action': 'previous'})['code'], 'request_id_reused')
        self.assertEqual(self.ask('transport', {**body, 'requestId': 'req-2', 'ask': True})['code'], 'not_received')
        self.assertFalse(self.ask('transport', body, 'client-2').get('repeated', False))
        self.now += 601
        self.assertNotIn('repeated', self.ask('transport', body))
        self.engine.restart()
        self.assertEqual(self.ask('transport', body)['code'], 'outcome_unknown')

    def test_after_a_restart_players_stop_and_lines_go_on(self):
        self.apply(play(), {'kind': 'route', 'from': 'in-studio', 'to': 'out-living'})
        self.engine.restart()
        state = self.state()
        self.assertEqual({state['inputs'][one]['state'] for one in ('in-1', 'in-studio')}, {'stopped', 'playing'})
        self.assertEqual(self.heard('out-kitchen'), ['in-1'])

    def test_a_book_pauses_when_nobody_hears_it(self):
        self.apply(play())
        self.now += 60
        self.engine.pretend('out-kitchen', available=False)
        one = self.state()['inputs']['in-1']
        self.assertEqual((one['state'], one['reason'], one['player']['track']['positionMs']), ('paused', 'no_output', 60_000))
        self.engine.pretend('out-kitchen', available=True)
        self.assertEqual(self.state()['inputs']['in-1']['state'], 'paused')

    def test_the_folder_ends_and_repeats(self):
        self.apply(play('out-kitchen', 'night'))
        for _ in range(3):
            self.now += 200
            self.engine.tick()
        self.assertEqual(self.state()['inputs']['in-1']['state'], 'stopped')

    def test_a_group_is_one_thing(self):
        group = self.apply({'kind': 'createGroup', 'name': 'Down', 'outputs': ['out-kitchen', 'out-living']})['results'][0]['id']
        self.apply(play(group))
        self.assertEqual(self.heard('out-kitchen'), self.heard('out-living'))
        for percent, volumes in ((80, (80, 50)), (0, (0, 0)), (40, (40, 25))):
            self.ask('output', {'id': group, 'percent': percent})
            self.assertEqual(tuple(self.state()['outputs'][one]['volume'] for one in ('out-kitchen', 'out-living')), volumes)
        self.apply({'kind': 'setGroup', 'group': group, 'take': ['out-living']})
        self.assertEqual((self.heard('out-living'), len(self.heard('out-kitchen'))), ([], 1))

    def test_somebody_else_uses_the_speaker(self):
        self.engine.pretend('out-kitchen', other_app=True)
        self.assertEqual(self.apply(play())['code'], 'output_in_use')
        route = self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen'})['results'][0]['id']
        self.assertEqual(self.state()['routes'][route]['reason'], 'other_app')

    def test_somebody_was_faster(self):
        seen = self.state()['outputs']['out-kitchen']['revision']
        self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen'})
        self.assertEqual(self.apply({'kind': 'setRoutes', 'to': 'out-kitchen', 'from': []}, expect={'out-kitchen': seen})['code'], 'stale')

    def test_addresses(self):
        for url, code in (('https://radio.example.invalid/live', None), ('https://192.168.1.9/x', 'host_not_allowed'), ('file:///etc/passwd', 'not_playable'),
                          ('https://user:' + 'synthetic' + '@radio.example.invalid/', 'credentials_in_address')):
            answer = self.apply({'kind': 'playHere', 'output': 'out-kitchen', 'source': {'url': url}, 'ifBusy': 'replace'})
            self.assertEqual(answer.get('code'), code, url)


class Client:
    def __init__(self, port, headers=()):
        self.socket = socket.create_connection(('127.0.0.1', port), timeout=5)
        key = base64.b64encode(os.urandom(16)).decode()
        head = ['GET /v1/app HTTP/1.1', f'Host: 127.0.0.1:{port}', 'Upgrade: websocket', 'Connection: Upgrade', f'Sec-WebSocket-Key: {key}',
                'Sec-WebSocket-Version: 13', 'Sec-WebSocket-Protocol: cassist.app.v1', 'Cassist-Router: 1', *headers]
        self.socket.sendall(('\r\n'.join(head) + '\r\n\r\n').encode())
        self.file, self.id = self.socket.makefile('rb'), 0
        self.status = int(self.file.readline().split()[1])
        while self.file.readline() not in (b'\r\n', b''):
            pass
        self.hello = self.read() if self.status == 101 else None

    def read(self):
        head = self.file.read(2)
        if len(head) < 2:
            raise EOFError
        size = head[1] & 127
        if size > 125:
            size = int.from_bytes(self.file.read(2 if size == 126 else 8), 'big')
        data = self.file.read(size)
        assert head[0] == 129 and len(data) <= 64 * 1024
        return json.loads(data)

    def send(self, message):
        data, mask = json.dumps(message).encode(), os.urandom(4)
        head = bytes([129, 128 | len(data)]) if len(data) < 126 else struct.pack('!BBH', 129, 254, len(data))
        self.socket.sendall(head + mask + bytes(one ^ mask[place % 4] for place, one in enumerate(data)))

    def request(self, op, body):
        self.id += 1
        self.send({'type': 'request', 'id': self.id, 'op': f'router.{op}', 'timeoutMs': 5000, 'body': body})
        return self.id

    def acknowledge(self, part):
        self.send({'type': 'watchAck', 'watchId': part['watchId'], 'sequence': part['sequence']})

    def close(self):
        self.file.close()
        self.socket.close()


class Wire(unittest.TestCase):
    def begin(self, home='home', **options):
        self.server = fake.serve(Engine(home=home), **options)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        return self.server.server_port

    def connect(self, *headers):
        client = Client(self.server.server_port, headers)
        self.addCleanup(client.close)
        return client

    def http(self, method, path, body=None, headers=None):
        connection = http.client.HTTPConnection('127.0.0.1', self.server.server_port, timeout=5)
        self.addCleanup(connection.close)
        connection.request(method, path, None if body is None else json.dumps(body), headers or {})
        answer = connection.getresponse()
        return answer, json.loads(answer.read() or b'{}')

    def test_a_watch_brings_everything_and_then_changes(self):
        self.begin('crowded')
        client = self.connect()
        self.assertEqual(client.hello['engineInstance'], 'engine-1')
        client.request('watch', {})
        part, seen, parts = client.read()['body'], set(), 1
        while True:
            seen |= {one['id'] for one in part['changed']['outputs']}
            client.acknowledge(part)
            if not part['more']:
                break
            part, parts = client.read(), parts + 1
        self.assertEqual((len(seen), parts > 3), (200, True))
        client.request('apply', {'changes': [{'kind': 'setVolume', 'output': 'out-1', 'percent': 99}]})
        messages = {one['type']: one for one in (client.read(), client.read())}
        self.assertEqual([one['volume'] for one in messages['watchEvent']['changed']['outputs']], [99])

    def test_no_news_without_acknowledgement(self):
        self.begin()
        client = self.connect()
        client.request('watch', {})
        first = client.read()['body']
        for percent in (10, 20, 30):
            client.request('output', {'id': 'out-kitchen', 'percent': percent})
            self.assertEqual(client.read()['type'], 'result')
        client.acknowledge(first)
        self.assertEqual([one['volume'] for one in client.read()['changed']['outputs']], [30])

    def test_an_error_has_its_envelope(self):
        self.begin()
        client = self.connect()
        client.request('apply', {'changes': [], 'colour': 'blue'})
        answer = client.read()
        self.assertIsNone(schema.problem(API['messages']['error'], answer, API['defs']))
        self.assertIn(answer['error']['code'], ('invalid_request', 'unknown_field'))

    def test_faults_on_demand(self):
        self.begin()
        client = self.connect()
        client.request('watch', {})
        client.acknowledge(client.read()['body'])
        self.http('POST', '/fake/fail', {'code': 'no_capacity'})
        client.request('apply', {'changes': [play()]})
        self.assertEqual(client.read()['error']['code'], 'no_capacity')
        self.http('POST', '/fake/resync', {})
        self.assertEqual(client.read()['code'], 'resync_required')
        self.http('POST', '/fake/disconnect', {})
        with self.assertRaises((EOFError, ConnectionError)):
            client.read()

    def test_http(self):
        self.begin()
        _, state = self.http('GET', '/router/state')
        _, answer = self.http('POST', '/router/apply', {'changes': [play()]})
        self.assertTrue(answer['changed'])
        _, news = self.http('GET', f"/router/changes?at={state['at']}&timeoutMs=1000")
        self.assertEqual(len(news['changed']['routes']), 1)
        response, answer = self.http('POST', '/router/apply', {'changes': [play(source='night')]})
        self.assertEqual((response.status, answer['error']['code']), (409, 'output_busy'))

    def test_only_its_own_page_may_use_it(self):
        port = self.begin()
        self.assertEqual(self.connect('Origin: https://evil.example.invalid').status, 403)
        self.assertEqual(self.connect(f'Origin: http://127.0.0.1:{port}').status, 101)
        response, _ = self.http('POST', '/router/apply', {'changes': [play()]}, {'Origin': 'https://evil.example.invalid'})
        self.assertEqual(response.status, 403)

    def test_a_browser_pairs_once_and_can_be_removed(self):
        self.begin(pairing=True)
        self.assertEqual((self.connect().status, self.http('GET', '/router/state')[0].status), (401, 401))
        code = self.server.code
        response, _ = self.http('POST', '/pair', {'code': code})
        cookie = response.getheader('Set-Cookie')
        self.assertIn('HttpOnly; SameSite=Strict', cookie)
        self.assertEqual(self.http('POST', '/pair', {'code': code})[0].status, 403)
        client = self.connect(f"Cookie: {cookie.partition(';')[0]}")
        self.assertEqual(client.status, 101)
        self.http('POST', '/fake/remove-sessions', {})
        with self.assertRaises((EOFError, ConnectionError)):
            client.read()
        self.assertEqual(self.connect(f"Cookie: {cookie.partition(';')[0]}").status, 401)


if __name__ == '__main__':
    unittest.main()
