# SPDX-License-Identifier: Apache-2.0
"""The fake engine keeps the rules of api/router/README.md, over WebSocket and HTTP."""
import base64
import http.client
import json
import os
import random
import re
import shutil
import socket
import ssl
import struct
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

import schema
import server as fake
from model import API, CHAPTER_MS, LISTS, Delay, Engine, call, reader

EXAMPLES = json.loads((Path(__file__).parents[2] / 'api/router/examples.json').read_text())


def play(output='out-kitchen', source='tide', **more):
    return {'kind': 'playHere', 'output': output, 'source': {'id': source}, **more}


class Rules(unittest.TestCase):
    def setUp(self):
        self.now = 1000.0
        self.engine = Engine(clock=lambda: self.now)

    def ask(self, operation, body, client='client-1', late=0, line=None):
        good, answer = call(self.engine, operation, body, client, late=late, line=line)
        part = API['operations'][operation]['answer'] if good else {'$ref': '#/defs/error'}
        self.assertIsNone(schema.problem(part, answer, API['defs']))
        return answer

    def apply(self, *changes, client='client-1', **more):
        return self.ask('apply', {'changes': list(changes), **more}, client)

    def state(self):
        client = reader.Reader()
        client.state(self.ask('state', {}))
        return client.lists

    def heard(self, output):
        return sorted(route['from'] for route in self.state()['routes'].values() if route['to'] == output)

    def test_it_takes_and_refuses_the_shared_requests(self):
        for operation, sides in EXAMPLES.items():
            if operation not in API['operations']:  # Errors, messages, sequences, and the paths of a browser.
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
        self.assertEqual(self.apply(play(source='night', ifBusy='mix'))['code'], 'unsupported')
        self.assertEqual(self.apply(play(source='night', ifBusy='replace'))['results'][0]['id'], first)
        self.apply({'kind': 'setRoutes', 'to': 'out-kitchen', 'from': ['in-studio']})
        self.assertEqual(self.state()['inputs'][first]['reason'], 'no_output')
        other = self.apply(play(ifBusy='replace'))['results'][0]['id']  # The paused one is left alone.
        self.assertEqual((self.heard('out-kitchen'), self.state()['inputs'][first]['state']), ([other], 'paused'))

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

    def test_input_expect_tracks_rooms_through_a_bus(self):
        source = 'in-studio'
        revision = lambda: self.state()['inputs'][source]['revision']
        bus = self.apply({'kind': 'createBus', 'name': 'Test bus'})['results'][0]['id']
        before = revision()
        self.assertNotIn('code', self.apply({'kind': 'route', 'from': source, 'to': bus}, expect={source: before}))
        self.assertEqual(revision(), before)  # An unwired bus adds no room.
        route = {'kind': 'route', 'from': bus, 'to': 'out-kitchen'}
        snapshot = self.ask('state', {})
        self.assertNotIn('code', self.apply(route, expect={source: before}, check=True))
        self.assertEqual(self.ask('state', {}), snapshot)
        self.assertNotIn('code', self.apply(route, expect={source: before}))
        after = revision()
        self.assertNotEqual(after, before)
        snapshot = self.ask('state', {})
        refused = self.apply({'kind': 'createBus', 'name': 'Must not be created'}, expect={source: before})
        self.assertEqual((refused['code'], refused['id']), ('stale', source))
        self.assertEqual(refused['current'], {
            'state': next(one['state'] for one in snapshot['inputs'] if one['id'] == source),
            'outputs': ['out-kitchen'], 'revision': after,
        })
        self.assertEqual(self.ask('state', {}), snapshot)

    def test_input_revision_ignores_next_but_changes_on_pause(self):
        source = self.apply(play())['results'][0]['id']
        before = self.state()['inputs'][source]
        self.assertNotIn('code', self.ask('transport', {'input': source, 'action': 'next'}))
        after = self.state()['inputs'][source]
        self.assertNotEqual(after['player']['track']['title'], before['player']['track']['title'])
        self.assertEqual(after['revision'], before['revision'])
        self.assertNotIn('code', self.ask('transport', {'input': source, 'action': 'pause'}))
        paused = self.state()['inputs'][source]
        self.assertEqual(paused['state'], 'paused')
        self.assertNotEqual(paused['revision'], after['revision'])

    def test_pause_and_resume_in_one_list_revise_the_input_once(self):
        source = self.apply(play())['results'][0]['id']
        pause = {'kind': 'transport', 'input': source, 'action': 'pause'}
        resume = {'kind': 'transport', 'input': source, 'action': 'resume'}
        before = self.state()
        revision = before['inputs'][source]['revision']
        count = self.engine.count

        self.assertFalse(self.apply(resume)['changed'])  # Already playing.
        self.assertFalse(self.apply(pause, resume, check=True)['changed'])
        self.assertEqual(self.apply(pause, resume, {'kind': 'route', 'from': source, 'to': 'out-nowhere'})['code'], 'not_found')
        self.assertEqual((self.state(), self.engine.count), (before, count))

        answer = self.apply(pause, resume, expect={source: revision})
        self.assertEqual(answer['results'], [{'id': source}, {'id': source}])
        after = self.state()
        current = after['inputs'][source]
        self.assertNotEqual(current['revision'], revision)
        self.assertEqual(self.engine.count, count + 1)
        self.assertEqual(current['state'], 'playing')
        self.assertEqual(current['player']['track'], before['inputs'][source]['player']['track'])
        self.assertEqual(after['routes'], before['routes'])

        refused = self.apply({'kind': 'createBus', 'name': 'Must not be created'}, expect={source: revision})
        self.assertEqual((refused['code'], refused['id']), ('stale', source))
        self.assertEqual(refused['current'], {'state': 'playing', 'outputs': ['out-kitchen'], 'revision': current['revision']})
        self.assertEqual(self.state(), after)

    def test_input_revision_does_not_change_when_next_ends_the_list(self):
        source = self.apply(play())['results'][0]['id']
        before = self.state()['inputs'][source]['revision']
        for _ in range(3):
            self.assertNotIn('code', self.ask('transport', {'input': source, 'action': 'next'}))
        ended = self.state()['inputs'][source]
        self.assertEqual((ended['state'], ended['revision']), ('stopped', before))

    def test_input_revision_counts_deferred_pause_after_next(self):
        source = self.apply(play())['results'][0]['id']
        self.assertNotIn('code', self.apply(
            {'kind': 'setInput', 'input': source, 'whenUnheard': 'continue'},
            {'kind': 'unroute', 'from': source, 'to': 'out-kitchen'},
        ))
        before = self.state()['inputs'][source]
        self.assertEqual(before['state'], 'playing')
        self.assertNotIn('code', self.apply(
            {'kind': 'setInput', 'input': source, 'whenUnheard': 'pause'},
            {'kind': 'transport', 'input': source, 'action': 'next'},
        ))
        after = self.state()['inputs'][source]
        self.assertEqual((after['state'], after['reason']), ('paused', 'no_output'))
        self.assertNotEqual(after['revision'], before['revision'])

    def test_input_revision_changes_at_fade_boundaries_not_during_fade(self):
        self.engine.real_fades = True
        source, room = 'in-studio', 'out-kitchen'
        def revision():
            return self.state()['inputs'][source]['revision']
        self.assertNotIn('code', self.apply({'kind': 'route', 'from': source, 'to': room}))
        before = revision()
        self.assertNotIn('code', self.apply({'kind': 'fade', 'from': source, 'to': room, 'gain': -120, 'ms': 2000}))
        started = revision()
        self.assertNotEqual(started, before)
        self.now += 1
        self.assertEqual(revision(), started)
        self.assertNotIn('code', self.apply({'kind': 'fade', 'from': source, 'to': room, 'gain': -240, 'ms': 2000}))
        replaced = revision()
        self.assertNotEqual(replaced, started)
        self.now += 3
        self.assertNotEqual(revision(), replaced)
        ended = revision()
        self.engine.pretend(room, available=False)
        self.assertEqual(revision(), ended)

    def test_a_circle_is_refused(self):
        a, b = (one['id'] for one in self.apply({'kind': 'createBus', 'name': 'A'}, {'kind': 'createBus', 'name': 'B'})['results'])
        self.assertEqual(self.apply({'kind': 'route', 'from': a, 'to': b}, {'kind': 'route', 'from': b, 'to': a})['code'], 'loop')
        self.assertEqual(self.apply({'kind': 'route', 'from': a, 'to': a})['code'], 'loop')

    def test_the_same_request_acts_once(self):
        self.apply(play())
        body = {'input': 'in-1', 'action': 'next', 'requestId': 'req-1', 'engineInstance': self.engine.instance, 'ageMs': 0}
        self.assertNotIn('repeated', self.ask('transport', body))
        title = self.state()['inputs']['in-1']['player']['track']['title']
        self.assertTrue(self.ask('transport', body)['repeated'])
        self.assertEqual(self.state()['inputs']['in-1']['player']['track']['title'], title)
        self.assertEqual(self.ask('transport', {**body, 'action': 'previous'})['code'], 'request_id_reused')
        self.assertEqual(self.ask('transport', {**body, 'requestId': 'req-2', 'ask': True})['code'], 'not_received')
        self.assertEqual(self.ask('transport', {**body, 'requestId': 'req-2'})['code'], 'cancelled')
        self.assertFalse(self.ask('transport', body, 'client-2').get('repeated', False))
        self.now += 601
        self.assertNotIn('repeated', self.ask('transport', body))
        self.engine.restart()
        self.assertEqual(self.ask('transport', body)['code'], 'outcome_unknown')

    def test_missing_age_does_not_reserve_a_request_or_hide_a_repeat(self):
        request = {'requestId': 'req-age', 'engineInstance': self.engine.instance}
        self.assertEqual(self.apply(play(), **request, ask=True)['code'], 'invalid_request')
        refused = self.apply(play(), **request)
        self.assertEqual((refused['code'], refused['field']), ('invalid_request', 'ageMs'))
        self.assertEqual(self.heard('out-kitchen'), [])
        self.assertEqual(self.apply(play(), **request, ageMs=0)['results'][0]['id'], 'in-1')
        self.assertTrue(self.apply(play(), **request)['repeated'])
        stop = {'kind': 'transport', 'input': 'in-1', 'action': 'stop'}
        answer = self.apply(stop, **{**request, 'requestId': 'req-stop'})
        self.assertEqual(answer['results'][0]['warning']['code'], 'age_missing')
        self.assertEqual(self.state()['inputs']['in-1']['state'], 'stopped')

    def test_muting_does_not_exempt_a_gain_increase_from_the_age_check(self):
        request = {'requestId': 'req-mute', 'engineInstance': self.engine.instance}
        ends = {'from': 'in-studio', 'to': 'out-kitchen'}
        route = self.apply({'kind': 'route', **ends})['results'][0]['id']
        before = self.ask('state', {})
        mute = {'kind': 'setRoute', **ends, 'mute': True}
        refused = self.apply({**mute, 'gain': 10}, **request)
        self.assertEqual((refused['code'], refused['field']), ('invalid_request', 'ageMs'))
        self.assertEqual(self.ask('state', {}), before)
        self.assertEqual(self.apply(mute, **request)['results'][0]['warning']['code'], 'age_missing')
        self.assertTrue(self.state()['routes'][route]['mute'])

    def test_missing_age_cannot_interrupt_a_falling_fade_or_restore_a_muted_route(self):
        self.engine.real_fades = True
        request = {'requestId': 'req-age', 'engineInstance': self.engine.instance}
        ends = {'from': 'in-studio', 'to': 'out-kitchen'}
        route = self.apply({'kind': 'route', **ends})['results'][0]['id']
        self.assertNotIn('code', self.apply({'kind': 'fade', **ends, 'gain': -600, 'ms': 2000}))
        before = self.ask('state', {})
        self.assertEqual(self.apply({'kind': 'setRoute', **ends, 'gain': -300}, **request)['code'], 'invalid_request')
        self.assertEqual(self.apply({'kind': 'fade', **ends, 'mute': True, 'ms': 60000}, **request)['code'], 'invalid_request')
        self.assertEqual(self.ask('state', {}), before)
        self.assertNotIn('code', self.apply({'kind': 'setRoute', **ends, 'mute': True}))
        group = self.apply({'kind': 'createGroup', 'name': 'Down', 'outputs': ['out-kitchen', 'out-living']})['results'][0]['id']
        self.assertNotIn('code', self.apply({'kind': 'route', 'from': ends['from'], 'to': 'out-living'}))
        before = self.ask('state', {})
        restore = {'kind': 'setRoutes', 'to': ends['to'], 'from': [ends['from']]}
        for remove in ({'kind': 'unroute', 'route': route}, {'kind': 'transport', 'output': ends['to'], 'action': 'stop'},
                       {'kind': 'setGroup', 'group': group, 'take': [ends['to']]},
                       {'kind': 'setRoutes', 'to': ends['to'], 'from': []}):
            with self.subTest(remove=remove['kind']):
                request['requestId'] = 'req-' + remove['kind']
                self.assertEqual(self.apply(remove, restore, **request)['code'], 'invalid_request')
                self.assertEqual(self.ask('state', {}), before)
                self.assertEqual(self.apply(remove, restore, **request, ageMs=12000)['code'], 'not_received')
                self.assertEqual(self.ask('state', {}), before)
        quiet = self.apply({'kind': 'setRoute', **ends, 'mute': True}, {'kind': 'unroute', 'route': route},
                           **{**request, 'requestId': 'req-quiet'})
        self.assertEqual(quiet['results'][0]['warning']['code'], 'age_missing')
        self.assertEqual(self.heard(ends['to']), [])

    def test_quiet_batch_stops_a_fading_player_even_without_a_timely_age(self):
        self.engine.real_fades = True
        for age in ({}, {'ageMs': 12000}):
            with self.subTest(age=age):
                self.apply(play())
                route = next(iter(self.state()['routes']))
                self.assertNotIn('code', self.apply({'kind': 'fade', 'route': route, 'mute': True, 'ms': 60000}))
                self.now += 55
                answer = self.apply({'kind': 'transport', 'output': 'out-kitchen', 'action': 'stop'},
                                    {'kind': 'setVolume', 'output': 'out-kitchen', 'percent': 5},
                                    requestId=f'stop-{len(age)}', engineInstance=self.engine.instance, **age)
                self.assertNotIn('code', answer)
                self.assertEqual(self.state()['inputs']['in-1']['state'], 'stopped')

    def test_a_delayed_batch_cannot_undo_another_clients_mute(self):
        ends = {'from': 'in-studio', 'to': 'out-kitchen'}
        route = self.apply({'kind': 'route', **ends})['results'][0]['id']
        self.apply({'kind': 'setRoute', 'route': route, 'mute': True}, client='other')
        before = self.ask('state', {})
        changes = ({'kind': 'unroute', 'route': route}, {'kind': 'setRoutes', 'to': ends['to'], 'from': [ends['from']]})
        self.assertEqual(self.apply(*changes, **self.old('restore'))['code'], 'newer_command')
        self.assertEqual(self.ask('state', {}), before)

    def test_refused_and_checked_batches_do_not_move_a_bookmark(self):
        self.apply(play(source='novel'))
        self.now += 1
        self.engine.tick()  # Before the first automatic bookmark at three seconds.
        before = dict(self.engine.places)
        stop = {'kind': 'transport', 'input': 'in-1', 'action': 'stop'}
        self.assertNotIn('code', self.apply(stop, check=True))
        self.assertEqual(self.engine.places, before)
        self.assertEqual(self.apply(stop, {'kind': 'transport', 'input': 'in-missing', 'action': 'stop'})['code'], 'not_found')
        self.assertEqual(self.engine.places, before)

    def test_stale_expect_precedes_batch_errors_and_is_remembered(self):
        revision = self.state()['outputs']['out-kitchen']['revision']
        self.apply(play())
        changes = ({'kind': 'transport', 'input': 'in-missing', 'action': 'stop'},
                   {'kind': 'setVolume', 'output': 'out-kitchen', 'percent': 5})
        request = {'requestId': 'stale-list', 'engineInstance': self.engine.instance, 'expect': {'out-kitchen': revision}}
        answer = self.apply(*changes, **request)
        self.assertEqual(answer['code'], 'stale')
        self.assertEqual(self.apply(*changes, **request, ageMs=1), answer)
        self.assertEqual(self.apply(play(), **request, ageMs=1)['code'], 'request_id_reused')

    def test_the_shared_repeats(self):
        for case in EXAMPLES['repeats']['engine']:
            with self.subTest(case['note']):
                self.setUp()
                self.apply(play())
                if case['begins'] == 'third':
                    self.ask('transport', {'input': 'in-1', 'action': 'next'})
                    self.ask('transport', {'input': 'in-1', 'action': 'next'})
                elif case['begins'] != 'playing':
                    self.ask('transport', {'input': 'in-1', 'action': 'pause' if case['begins'] == 'paused' else 'stop'})
                self.now += 0 if case['begins'] == 'third' else 100
                track = self.state()['inputs']['in-1']['player']['track']
                self.engine.slow = 6 if case['begins'] == 'slow' else 0
                fill = {'@player': 'in-1', '@kitchen': 'out-kitchen', '@engine': self.engine.instance, '@track': track and track['trackInstance'], '@album': 'tide', '@other': 'out-garden'}
                if '"@all"' in json.dumps(case):
                    self.apply({'kind': 'createGroup', 'name': 'All', 'outputs': ['out-kitchen', 'out-garden']})
                    fill['@all'], = self.state()['groups']
                begin = self.now
                for step in case['steps']:
                    self.now = begin + step['atMs'] / 1000
                    body = json.loads(re.sub('"(@[a-z]+)"', lambda found: json.dumps(fill[found[1]]), json.dumps(step['body'])))
                    answer = self.ask(step['op'], body, step['client'], step.get('lateMs', 0))
                    gives = answer.get('code') or ('repeated' if answer.get('repeated') else 'done' if answer.get('changed', True) else 'unchanged')
                    self.assertEqual(gives, step['gives'], step)
                one = self.state()['inputs']['in-1']
                self.assertEqual(one['state'], case['then']['state'])
                if 'volume' in case['then']:
                    self.assertEqual(self.state()['outputs']['out-kitchen']['volume'], case['then']['volume'])
                if 'rooms' in case['then']:
                    self.assertEqual([route['to'] for route in self.state()['routes'].values() if route['from'] == 'in-1'], [fill[room] for room in case['then']['rooms']])
                if 'sameTrack' in case['then']:
                    self.assertEqual(one['player']['track']['trackInstance'], track['trackInstance'])
                    self.assertGreaterEqual(one['player']['track']['positionMs'], 100_000)  # It played so long before the steps.
                if 'position' in case['then']:
                    self.assertEqual(one['player']['queue']['position'], case['then']['position'])

    def test_how_much_later_than_usual(self):
        def delays(*pairs):
            delay = Delay(clock=lambda: self.now)
            result, begin = [], self.now
            for at, sent in pairs:
                self.now = begin + at
                result.append(round(delay.of(int(sent * 1000)) / 1000, 1))
            return result
        self.assertEqual(delays((0.1, 0), (10.1, 10), (20.1, 15), (21.9, 20), (30.1, 30)), [0, 0, 5.1, 0, 0])
        self.assertEqual(delays((5.1, 0), (6.1, 6), (15.1, 10)), [5.1, 0, 5.1])  # Also the first one shows that it was stuck.
        self.assertEqual(delays((5, 0), (5, 0.1)), [5, 4.9])
        self.assertEqual(delays((10, 900), (20, 20), (30, 25)), [0, 0, 5])  # A false number spoils nothing.
        self.assertEqual(delays((0.1, 0), (100_020, 100_000), (100_030, 100_009)), [0, 0, 0])  # A clock that runs 0.02 % slower is no delay.
        self.assertEqual(delays((0.1, 0), (100_025, 100_000)), [0, 5.0])  # After a day of silence it is only guessed.
        self.assertEqual(delays((0.1, 0), (3600.1, 0.5), (3601.1, 1.5)), [0, 3598.9, 3598.9])  # A clock that slept: in doubt old.
        delay = Delay(clock=lambda: self.now)
        for number in range(500):
            self.now += 1
            delay.of(int(self.now * 1000) + number % 7)
        self.assertLess(len(delay.seen), 20)

    def test_a_search_that_is_ended_is_quiet_but_newer(self):
        kinds = {action: self.engine._wishes([{'kind': 'transport', 'input': 'in-1', 'action': action}])[0][0] for action in ('play', 'stop', 'cancel_preparing')}
        self.assertEqual(kinds, {'play': 'loud', 'stop': 'quiet', 'cancel_preparing': 'quiet'})

    def test_a_newer_command_counts_through_a_group_and_a_bus(self):
        old = {'requestId': 'req-1', 'engineInstance': self.engine.instance, 'ageMs': 3000}
        self.apply({'kind': 'createGroup', 'name': 'Downstairs', 'outputs': ['out-kitchen', 'out-living'], 'ref': 'g'})
        group = next(iter(self.state()['groups']))
        self.now += 100
        self.ask('transport', {'output': group, 'action': 'stop'}, 'other')
        self.assertEqual(self.apply(play('out-living'), **old)['code'], 'newer_command')
        self.assertNotIn('code', self.apply(play('out-garden'), **{**old, 'requestId': 'req-2'}))
        self.apply({'kind': 'createBus', 'name': 'Mix', 'ref': 'b'}, {'kind': 'route', 'from': 'ref:b', 'to': 'out-kitchen'})
        bus = next(iter(self.state()['buses']))
        self.now += 100
        self.ask('transport', {'output': 'out-kitchen', 'action': 'pause'}, 'other')  # Nothing plays there, and it counts all the same.
        self.assertEqual(self.apply({'kind': 'route', 'from': 'in-studio', 'to': bus}, **{**old, 'requestId': 'req-3'})['code'], 'newer_command')

    def old(self, id, **more):
        return {'requestId': id, 'engineInstance': self.engine.instance, 'ageMs': 3000, **more}

    def test_a_newer_command_counts_in_other_ways_too(self):
        make = {'kind': 'createGroup', 'name': 'Up', 'outputs': ['out-garden'], 'ref': 'g'}, {'kind': 'playHere', 'output': 'ref:g', 'source': {'id': 'night'}}
        self.ask('transport', {'output': 'out-garden', 'action': 'stop'}, 'other')
        self.assertEqual(self.apply(*make, **self.old('r0'))['code'], 'newer_command')  # The group is made by the same list.
        self.now += 100
        self.apply(*make)
        self.assertEqual(self.apply(play('out-garden', ifBusy='replace'), client='other', **self.old('r1'))['code'], 'newer_command')
        group, = self.state()['groups']
        for place, (change, room, held) in enumerate((({'name': 'Downstairs'}, 'out-garden', None), ({'add': ['out-garden']}, 'out-garden', None), ({'add': ['out-living']}, 'out-living', 'newer_command'),
                                                      ({'outputs': ['out-garden', 'out-kitchen']}, 'out-kitchen', 'newer_command'))):
            self.now += 100
            self.apply({'kind': 'setGroup', 'group': group, **change})
            self.assertEqual(self.apply(play(room, ifBusy='replace'), client='other', **self.old(f'g{place}')).get('code'), held, change)
        for place, change in enumerate(({'add': ['out-living']}, {'outputs': ['out-garden', 'out-living']})):
            self.apply({'kind': 'setGroup', 'group': group, 'outputs': ['out-garden']})
            self.now += 100
            self.ask('transport', {'output': 'out-living', 'action': 'stop'}, 'other')
            self.assertEqual(self.apply({'kind': 'setGroup', 'group': group, 'ifBusy': 'replace', **change}, **self.old(f'h{place}'))['code'], 'newer_command')
        self.now += 100
        ended = next(id for id, one in self.state()['routes'].items() if one['to'] == 'out-garden')
        self.apply({'kind': 'unroute', 'route': ended})  # Afterwards nobody can see any more which room it was.
        self.assertEqual(self.apply(play('out-garden'), client='other', **self.old('h9'))['code'], 'newer_command')
        self.now += 100
        self.apply(play(ifBusy='replace'), check=True)
        self.assertNotIn('code', self.apply(play(ifBusy='replace'), client='other', **self.old('r3')))  # A check is no command.

    def test_a_google_group_and_its_members_are_the_same_rooms(self):
        self.engine.data['outputs']['out-garden']['members'] = ['out-kitchen', 'out-living']
        for stopped, asked in (('out-living', 'out-garden'), ('out-garden', 'out-kitchen')):
            self.now += 100
            self.ask('transport', {'output': stopped, 'action': 'stop'}, 'other')
            self.assertEqual(self.apply(play(asked), requestId=f'r-{asked}', engineInstance=self.engine.instance, ageMs=3000)['code'], 'newer_command')
        self.now += 100
        self.ask('transport', {'output': 'out-living', 'action': 'stop'}, 'other')
        self.assertNotIn('code', self.apply(play('out-kitchen'), requestId='r', engineInstance=self.engine.instance, ageMs=3000))  # Two members are two rooms.

    def test_a_player_without_its_room_is_still_the_same_player(self):
        for number in range(2):
            self.setUp()
            old = {'input': 'in-1', 'action': 'play', 'engineInstance': self.engine.instance, 'ageMs': 3000}
            self.apply(play())
            self.now += 100
            route, = self.state()['routes']
            if number:
                self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'}, 'other')
                self.apply({'kind': 'unroute', 'route': route})
            else:
                self.apply({'kind': 'unroute', 'route': route}, client='other')
            self.assertEqual(self.ask('transport', {**old, 'requestId': f'r{number}'})['code'], 'newer_command')

    def test_only_what_can_start_sound_has_a_margin(self):
        self.apply(play())
        route, = self.state()['routes']
        for place, (change, held) in enumerate((({'kind': 'setVolume', 'output': 'out-kitchen', 'percent': 90}, False), ({'kind': 'setRoutes', 'to': 'out-living', 'from': ['in-1']}, True), ({'kind': 'setRoutes', 'to': 'out-kitchen', 'from': ['in-1']}, False),
                                               ({'kind': 'unroute', 'route': route}, False), ({'kind': 'setRoutes', 'to': 'out-kitchen', 'from': []}, False))):
            self.now += 100
            self.apply({'kind': 'setVolume', 'output': 'out-kitchen', 'percent': 50}, {'kind': 'route', 'from': 'in-1', 'to': 'out-kitchen'}, {'kind': 'unroute', 'from': 'in-1', 'to': 'out-living'}, client='other')
            self.now += 4  # A second before the wish.
            self.assertEqual(self.apply(change, **self.old(f'r{place}')).get('code'), 'newer_command' if held else None, change)

    def test_a_newer_value_wins_but_quieter_always(self):
        self.apply({'kind': 'createGroup', 'name': 'Up', 'outputs': ['out-kitchen', 'out-living']})
        group, = self.state()['groups']
        self.apply({'kind': 'playHere', 'output': group, 'source': {'id': 'tide'}})
        route, player = next((id, one['from']) for id, one in self.state()['routes'].items() if one['to'] == 'out-kitchen')
        room, whole = {'route': route}, {'from': player, 'to': group}
        cases = ((('setVolume', {'output': 'out-kitchen', 'percent': 30}), ('setVolume', {'output': 'out-kitchen', 'percent': 80}), True),
                 (('setVolume', {'output': 'out-kitchen', 'percent': 30}), ('setVolume', {'output': group, 'percent': 80}), True),
                 (('setVolume', {'output': group, 'percent': 30}), ('setVolume', {'output': 'out-living', 'percent': 80}), True),
                 (('setVolume', {'output': 'out-living', 'percent': 30}), ('setVolume', {'output': 'out-kitchen', 'percent': 80}), False),
                 (('setVolume', {'output': 'out-kitchen', 'percent': 80}), ('setVolume', {'output': 'out-kitchen', 'percent': 5}), False),
                 (('setRoute', {**room, 'mute': True}), ('setRoute', {**whole, 'mute': False}), True), (('setRoute', {**whole, 'mute': False}), ('setRoute', {**room, 'mute': True}), False),
                 (('setRoute', {**whole, 'mute': True}), ('fade', {**room, 'gain': -10, 'ms': 10}), True), (('setRoute', {**room, 'mute': True}), ('route', {**whole, 'mute': False}), True),
                 (('setRoute', {**room, 'mute': True}), ('setRoute', {**room, 'gain': 10}), False),
                 (('setRoute', {**room, 'gain': -300}), ('setRoute', {**room, 'gain': -30}), True), (('setRoute', {**room, 'gain': -300}), ('setRoute', {**room, 'gain': -600}), False))
        for place, ((newer, by), (older, late), held) in enumerate(cases):
            with self.subTest(newer=by, older=late):
                self.now += 100
                self.apply({'kind': newer, **by}, client='other')
                self.assertEqual(self.apply({'kind': older, **late}, **self.old(f'r{place}')).get('code'), 'newer_command' if held else None)
        self.now += 100
        self.ask('transport', {'input': player, 'action': 'repeat', 'mode': 'off'}, 'other')
        self.assertEqual(self.ask('transport', {'input': player, 'action': 'repeat', 'mode': 'all', **self.old('m1')})['code'], 'newer_command')
        self.assertNotIn('code', self.ask('transport', {'input': player, 'action': 'shuffle', 'on': True, **self.old('m2')}))

    def test_wishes_can_arrive_in_another_order(self):
        self.apply(play())
        self.now += 100
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'}, 'other')
        self.ask('output', {'id': 'out-kitchen', 'percent': 30}, 'other')
        self.now += 2
        late = {'engineInstance': self.engine.instance, 'ageMs': 9000}
        self.ask('transport', {'output': 'out-kitchen', 'action': 'pause', 'requestId': 'a', **late}, 'other')
        self.ask('output', {'id': 'out-kitchen', 'percent': 10, 'requestId': 'b', **late}, 'other')
        self.assertEqual(self.ask('transport', {'input': 'in-1', 'action': 'play', **self.old('c')})['code'], 'newer_command')
        self.assertEqual(self.ask('output', {'id': 'out-kitchen', 'percent': 80, **self.old('d')})['code'], 'newer_command')

    def test_a_group_that_is_turned_down_is_never_held_up(self):
        self.apply({'kind': 'createGroup', 'name': 'Up', 'outputs': ['out-kitchen', 'out-living']})  # 40 and 25.
        group, = self.state()['groups']
        self.ask('output', {'id': 'out-living', 'percent': 26}, 'other')
        self.assertNotIn('code', self.ask('output', {'id': group, 'percent': 30, **self.old('a')}))
        self.now += 100
        self.assertNotIn('code', self.ask('output', {'id': group, 'percent': 29, **{**self.old('b'), 'ageMs': 12000}}))

    def test_a_fade_without_a_length_ends_after_the_whole_list(self):
        self.apply(play())
        self.now += 100
        self.apply({'kind': 'createInput', 'inputKind': 'player', 'name': 'New', 'ref': 'n'},
                   {'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'ref:n', 'ms': 1000}, {'kind': 'transport', 'input': 'ref:n', 'action': 'play', 'source': {'id': 'night'}},
                   {'kind': 'unroute', 'from': 'ref:n', 'to': 'out-kitchen'})
        self.assertEqual((self.heard('out-kitchen'), self.state()['inputs']['in-1']['state']), (['in-1'], 'playing'))

    def test_a_question_that_was_overtaken_lowers_nothing(self):
        for age, ask, code in ((5000, True, 'not_received'), (2000, True, 'not_received'), (4000, None, 'cancelled'), (5000, None, 'cancelled')):
            self.assertEqual(self.apply(play(), **{**self.old('r0'), 'ageMs': age, **({'ask': True} if ask else {})})['code'], code)

    def test_in_one_connection_the_order_of_sending_counts(self):
        self.apply(play('out-living'))
        player, = [id for id, one in self.state()['inputs'].items() if one['player']]
        self.now += 100
        self.ask('transport', {'output': 'out-living', 'action': 'pause'}, line=('a', 100_000))
        self.now += 0.7
        self.assertNotIn('code', self.ask('transport', {'input': player, 'action': 'resume'}, late=2079, line=('a', 100_500)))
        self.ask('transport', {'output': 'out-living', 'action': 'stop'}, line=('a', 200_000))
        self.assertEqual(self.ask('transport', {'input': player, 'action': 'play'}, line=('a', 199_900))['code'], 'newer_command')
        self.assertNotIn('code', self.ask('transport', {'input': player, 'action': 'play'}, line=('b', 10)))

    def test_two_tabs_of_one_browser_do_not_hide_each_other(self):
        self.apply(play())
        self.now += 100
        act = lambda action, *line: self.ask('transport', {'input': 'in-1', 'action': action}, line=line)
        act('stop', 'a', 10_400)
        self.now += 0.1
        act('pause', 'b', 5)
        self.now += 0.1
        self.assertEqual(act('play', 'a', 10_300)['code'], 'newer_command')
        self.assertNotIn('code', act('play', 'a', 10_500))
        self.assertNotIn('code', act('stop', 'a', 10_450))  # Overtaken, and done all the same.
        self.assertEqual(self.state()['inputs']['in-1']['state'], 'stopped')

    def test_in_one_connection_a_wish_that_waited_is_older_than_it_was_sent(self):
        self.apply(play())
        self.now += 100
        self.ask('transport', {'input': 'in-1', 'action': 'stop'}, line=('a', 100_000))
        old = {'requestId': 'r1', 'engineInstance': self.engine.instance}
        self.assertEqual(self.ask('transport', {'input': 'in-1', 'action': 'play', **old, 'ageMs': 3000}, line=('a', 101_000))['code'], 'newer_command')  # Wished at 98.
        self.assertNotIn('code', self.ask('transport', {'input': 'in-1', 'action': 'play', **old, 'requestId': 'r2', 'ageMs': 500}, line=('a', 101_000)))

    def test_what_was_stuck_too_long_is_not_done_also_without_an_id(self):
        self.apply(play())
        self.ask('transport', {'input': 'in-1', 'action': 'stop'})
        self.now += 100
        for operation, body in (('output', {'id': 'out-kitchen', 'percent': 90}), ('transport', {'input': 'in-1', 'action': 'play'})):
            self.assertEqual(self.ask(operation, body, late=11_000)['code'], 'not_received')
        self.assertNotIn('code', self.ask('output', {'id': 'out-kitchen', 'percent': 3}, late=11_000))
        self.assertNotIn('code', self.apply(play(), check=True))

    def test_a_greater_age_than_the_question_is_a_new_try(self):
        for age, ask, code in ((5000, True, 'not_received'), (2000, True, 'not_received'), (4000, None, 'cancelled'), (5000, None, 'cancelled')):
            self.assertEqual(self.apply(play(), **{**self.old('r1'), 'ageMs': age, **({'ask': True} if ask else {})})['code'], code)
        self.assertNotIn('code', self.apply(play(), **{**self.old('r1'), 'ageMs': 5001}))
        self.assertEqual(self.apply(play('out-garden'), **{**self.old('r2'), 'ask': True})['code'], 'not_received')
        body = {'changes': [play('out-garden')], **self.old('r2')}
        self.assertEqual(self.ask('apply', body, late=4000)['code'], 'cancelled')  # What it was stuck does not make it a new try.

    def book(self):
        return self.state()['inputs']['in-1']['player']

    def jump(self, **where):
        return self.ask('transport', {'input': 'in-1', 'action': 'seek', 'trackInstance': self.book()['track']['trackInstance'], **where})

    def test_a_book_keeps_its_place(self):
        self.apply(play(source='novel'))
        track = self.book()['track']
        self.assertEqual((track['skip'], track['keepsPlace'], track['positionMs']), ('time', True, 0))
        self.jump(placeMs=CHAPTER_MS + 100_000)
        self.now += 20
        self.ask('transport', {'input': 'in-1', 'action': 'stop'})
        self.assertEqual([one.get('placeMs') for one in self.ask('browse', {'id': 'books'})['items']], [CHAPTER_MS + 120_000, None])
        self.apply(play('out-garden', 'novel'))
        other, = {id for id, one in self.state()['inputs'].items() if one['player']} - {'in-1'}
        self.assertEqual(self.state()['inputs'][other]['player']['track']['positionMs'], 120_000)
        self.ask('transport', {'input': other, 'action': 'stop'})
        self.engine.restart()
        self.now += 100
        self.ask('transport', {'input': 'in-1', 'action': 'play'})
        self.assertEqual((self.book()['track']['title'], self.book()['track']['positionMs']), ('Chapter 2', 115_000))
        self.ask('transport', {'input': 'in-1', 'action': 'play', 'source': {'id': 'novel', 'begin': 'start'}})
        self.assertEqual(self.book()['track']['title'], 'Chapter 1')
        self.now += 1
        self.assertGreater(self.ask('browse', {'id': 'books'})['items'][0]['placeMs'], CHAPTER_MS)  # Only a second was heard.
        self.jump(positionMs=200_000)
        self.now += 5
        self.ask('transport', {'input': 'in-1', 'action': 'stop'})
        self.ask('transport', {'input': 'in-1', 'action': 'play'})
        self.assertEqual((self.book()['track']['positionMs'], self.book()['track']['canGoBack']), (205_000, False))  # `begin` counted once.
        self.jump(placeMs=3 * CHAPTER_MS - 20_000)
        self.now += 5
        self.ask('transport', {'input': 'in-1', 'action': 'stop'})
        self.assertNotIn('placeMs', self.ask('browse', {'id': 'books'})['items'][0])  # Finished.
        self.ask('transport', {'input': 'in-1', 'action': 'play', 'source': {'id': 'tide'}})
        self.assertEqual({key: self.book()['track'][key] for key in ('skip', 'keepsPlace', 'canGoBack')}, {'skip': 'track', 'keepsPlace': False, 'canGoBack': False})

    def test_jumps_of_thirty_seconds(self):
        self.apply(play(source='novel'))
        first = self.book()['track']['trackInstance']
        self.jump(placeMs=CHAPTER_MS - 10_000)
        for title, position in (('Chapter 2', 20_000), ('Chapter 2', 50_000)):
            self.jump(byMs=30_000, trackInstance=first)  # The second tap still names the file before.
            self.assertEqual((self.book()['track']['title'], self.book()['track']['positionMs']), (title, position))
        self.jump(byMs=-60_000)
        self.assertEqual((self.book()['track']['title'], self.book()['track']['positionMs']), ('Chapter 1', CHAPTER_MS - 10_000))
        self.jump(byMs=-3_600_000)
        self.assertEqual(self.book()['track']['positionMs'], 0)
        self.assertEqual(self.jump(positionMs=0, trackInstance=first)['code'], 'stale_track')
        self.ask('transport', {'input': 'in-1', 'action': 'play', 'source': {'id': 'tide'}})
        self.jump(byMs=-30_000)
        self.assertEqual((self.book()['queue']['position'], self.book()['track']['positionMs']), (1, 0))
        self.assertEqual(self.jump(placeMs=1)['code'], 'unsupported')
        old = self.book()['track']['trackInstance']
        self.apply(play(source='novel', ifBusy='replace'))
        self.assertEqual(self.jump(byMs=1000, trackInstance=old)['code'], 'stale_track')

    def test_a_place_is_kept_only_once_it_was_heard(self):
        def kept():
            return self.ask('browse', {'id': 'books'})['items'][0].get('placeMs')
        self.apply(play(source='novel'))
        self.now += 90
        self.assertEqual(kept(), 90_000)
        self.jump(placeMs=2 * CHAPTER_MS)
        self.now += 2
        self.assertEqual(kept(), 90_000)
        self.now += 2
        self.assertEqual(kept(), 2 * CHAPTER_MS + 4000)
        self.ask('transport', {'input': 'in-1', 'action': 'pause'})
        self.jump(placeMs=500_000)
        self.ask('transport', {'input': 'in-1', 'action': 'stop'})
        self.assertEqual(kept(), 500_000)  # A person jumped there.
        self.ask('transport', {'input': 'in-1', 'action': 'play', 'source': {'id': 'novel', 'begin': 'start'}})
        self.ask('transport', {'input': 'in-1', 'action': 'stop'})
        self.assertEqual(kept(), 500_000)

    def test_a_jump_is_kept_also_when_the_player_is_removed(self):
        self.apply(play(source='novel'))
        self.ask('transport', {'input': 'in-1', 'action': 'pause'})
        self.jump(placeMs=700_000)
        self.apply({'kind': 'remove', 'id': 'in-1'})
        self.assertEqual(self.ask('browse', {'id': 'books'})['items'][0]['placeMs'], 700_000)

    def test_next_in_a_book_is_a_far_jump(self):
        self.apply(play(source='novel'))
        self.now += 90
        self.ask('transport', {'input': 'in-1', 'action': 'next'})
        self.assertEqual((self.book()['queue']['position'], self.book()['track']['canGoBack']), (2, True))
        self.jump(back=True)
        self.assertEqual((self.book()['queue']['position'], self.book()['track']['positionMs']), (1, 90_000))

    def test_back_after_a_wrong_jump(self):
        self.apply(play(source='novel'))
        self.now += 90
        self.jump(byMs=30_000)
        self.assertFalse(self.book()['track']['canGoBack'])  # One alone sets none.
        self.jump(byMs=30_000)
        self.assertFalse(self.book()['track']['canGoBack'])
        self.jump(byMs=30_000)
        self.assertEqual((self.book()['track']['canGoBack'], self.book()['track']['placeBefore']), (True, 90_000))
        self.now += 10
        self.jump(placeMs=2 * CHAPTER_MS)
        self.assertEqual(self.book()['track']['placeBefore'], 90_000)  # Nobody heard a minute in between.
        self.jump(back=True)
        self.assertEqual((self.book()['track']['positionMs'], self.book()['track']['canGoBack']), (90_000, False))
        self.assertEqual(self.jump(back=True)['code'], 'not_active')
        self.now += 60
        self.jump(placeMs=2 * CHAPTER_MS)
        self.now += 299
        self.assertTrue(self.book()['track']['canGoBack'])
        self.now += 2
        self.assertFalse(self.book()['track']['canGoBack'])
        self.jump(placeMs=0)
        self.assertTrue(self.book()['track']['canGoBack'])
        self.ask('transport', {'input': 'in-1', 'action': 'stop'})
        self.ask('transport', {'input': 'in-1', 'action': 'play'})
        self.assertFalse(self.book()['track']['canGoBack'])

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
        self.now += 9
        self.assertEqual(self.state()['inputs']['in-1']['state'], 'playing')  # Ten seconds of grace.
        self.now += 2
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

    def room(self, action, output, **more):
        return self.ask('transport', {'action': action, 'output': output, **more})

    def test_stop_and_pause_by_room(self):
        self.assertEqual(self.room('stop', 'out-kitchen'), {'changed': False})
        self.assertEqual(self.room('pause', 'out-kitchen'), {'changed': False})
        self.apply({'kind': 'createGroup', 'name': 'Synthetic floor', 'outputs': ['out-kitchen', 'out-living']})
        group = next(iter(self.state()['groups']))
        self.apply(play(group))
        player = lambda: next(one for one in self.state()['inputs'].values() if one['kind'] == 'player')
        self.assertEqual(self.room('pause', 'out-kitchen'), {})
        self.assertEqual(player()['state'], 'paused')
        self.assertEqual(self.room('pause', group), {'changed': False})
        self.assertEqual(self.room('stop', group), {})
        self.assertEqual(player()['state'], 'stopped')
        self.assertEqual(self.heard('out-kitchen'), [player()['id']])  # It keeps its route.
        self.assertEqual(self.room('stop', group), {'changed': False})
        self.assertEqual(self.ask('log', {})['entries'][0]['changes'], [{'kind': 'transport', 'id': player()['id'], 'from': None, 'to': None}])
        for wrong in ('nowhere', player()['id']):
            self.assertEqual(self.room('stop', wrong)['code'], 'not_found')

    def test_live_sound_by_room(self):
        line = next(id for id, one in self.state()['inputs'].items() if not one['player'])
        self.apply({'kind': 'route', 'from': line, 'to': 'out-kitchen'}, {'kind': 'route', 'from': line, 'to': 'out-living'})
        self.assertEqual(self.room('pause', 'out-kitchen')['code'], 'unsupported')
        self.apply({'kind': 'createInput', 'inputKind': 'player', 'name': 'Synthetic player', 'ref': 'p'}, {'kind': 'route', 'from': 'ref:p', 'to': 'out-kitchen', 'ifBusy': 'mix'},
                   {'kind': 'transport', 'input': 'ref:p', 'action': 'play', 'source': {'id': 'tide'}})
        self.assertEqual(self.room('pause', 'out-kitchen')['warning']['code'], 'live_goes_on')
        self.assertEqual(self.room('stop', 'out-kitchen'), {})
        self.assertNotIn(line, self.heard('out-kitchen'))
        self.assertEqual(self.heard('out-living'), [line])

    def test_a_bus_alone_is_no_live_sound(self):
        self.apply({'kind': 'createBus', 'name': 'Synthetic mix', 'ref': 'b'}, {'kind': 'route', 'from': 'ref:b', 'to': 'out-kitchen'})
        bus = next(iter(self.state()['buses']))
        self.assertEqual(self.room('pause', 'out-kitchen'), {'changed': False})
        self.apply({'kind': 'createInput', 'inputKind': 'player', 'name': 'Synthetic player', 'ref': 'p'}, {'kind': 'route', 'from': 'ref:p', 'to': bus},
                   {'kind': 'transport', 'input': 'ref:p', 'action': 'play', 'source': {'id': 'tide'}})
        self.assertEqual(self.room('pause', 'out-kitchen'), {})
        self.assertEqual([one['state'] for one in self.state()['inputs'].values() if one['name'] == 'Synthetic player'], ['paused'])
        self.assertEqual(self.room('stop', 'out-kitchen'), {})
        self.assertEqual(self.heard('out-kitchen'), [])

    def test_stop_in_a_fade_leaves_the_louder_end(self):
        self.engine.real_fades = True
        self.apply(play())
        route = next(iter(self.state()['routes'].values()))
        self.apply({'kind': 'fade', 'route': route['id'], 'mute': True, 'ms': 60000})
        self.now += 55
        self.room('stop', 'out-kitchen')
        after = self.state()['routes'][route['id']]
        self.assertEqual((after['gain'], after['mute'], after['fade']), (0, False, None))

    def test_only_the_new_side_of_a_crossfade_is_paused(self):
        self.engine.real_fades = True
        self.apply(play())
        old = self.heard('out-kitchen')[0]
        self.apply({'kind': 'createInput', 'inputKind': 'player', 'name': 'Synthetic new', 'ref': 'n'},
                   {'kind': 'crossfade', 'to': 'out-kitchen', 'out': old, 'in': 'ref:n', 'ms': 60000}, {'kind': 'transport', 'input': 'ref:n', 'action': 'play', 'source': {'id': 'tide'}})
        new = next(one for one in self.heard('out-kitchen') if one != old)
        self.now += 5
        self.room('pause', 'out-kitchen')
        self.assertEqual([self.state()['inputs'][one]['state'] for one in (old, new)], ['playing', 'paused'])
        self.room('stop', 'out-kitchen')
        self.assertEqual(self.state()['inputs'][new]['state'], 'stopped')
        self.assertEqual(self.heard('out-kitchen'), [new])

    def mixed(self, **fade):
        """Two players in the kitchen, mixed; the older one comes in, in a crossfade."""
        self.engine.real_fades = True
        for ref in ('a', 'b'):
            self.apply({'kind': 'createInput', 'inputKind': 'player', 'name': f'Synthetic {ref}', 'ref': ref}, {'kind': 'route', 'from': f'ref:{ref}', 'to': 'out-kitchen', 'ifBusy': 'mix'},
                       {'kind': 'transport', 'input': f'ref:{ref}', 'action': 'play', 'source': {'id': 'tide'}})
        new, old = (next(id for id, one in self.state()['inputs'].items() if one['name'] == f'Synthetic {ref}') for ref in 'ab')
        self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': old, 'in': new, 'ms': 60000})
        self.now += 30
        return new, old

    def between(self, source, to='out-kitchen'):
        return next(one for one in self.state()['routes'].values() if (one['from'], one['to']) == (source, to))

    def test_stop_in_a_crossfade_does_not_depend_on_the_order(self):
        new, old = self.mixed()
        self.room('stop', 'out-kitchen')
        self.assertEqual(self.heard('out-kitchen'), [new])
        self.assertEqual([self.state()['inputs'][one]['state'] for one in (new, old)], ['stopped', 'paused'])  # Nobody stopped the old one; it only lost its room.

    def test_the_old_sound_comes_back_if_the_new_one_ends(self):
        for change in ({'kind': 'unroute'}, {'kind': 'setRoute', 'gain': -100}):
            with self.subTest(change['kind']):
                self.setUp()
                new, old = self.mixed()
                self.apply({**change, 'route': self.between(new)['id']})
                self.assertEqual((self.between(old)['gain'], self.between(old)['fade'], self.state()['inputs'][old]['state']), (0, None, 'playing'))

    def bell(self, *routes):
        self.apply({'kind': 'createBus', 'name': 'Synthetic mix', 'ref': 'b'}, {'kind': 'route', 'from': 'ref:b', 'to': 'out-kitchen'},
                   {'kind': 'createInput', 'inputKind': 'announcement', 'name': 'Synthetic bell', 'source': {'id': 't1'}, 'ref': 'n'},
                   *({'kind': 'route', 'from': 'ref:n', 'to': to, 'ifBusy': 'mix'} for to in routes),
                   {'kind': 'transport', 'input': 'ref:n', 'action': 'play'})

    def bells(self):
        return [one['state'] for one in self.state()['inputs'].values() if one['kind'] == 'announcement']

    def test_a_bell_ends_with_its_last_room(self):
        self.bell('ref:b')
        self.assertEqual(self.room('pause', 'out-kitchen'), {'changed': False})
        self.assertEqual(self.bells(), ['playing'])
        self.room('stop', 'out-kitchen')
        self.assertEqual(self.bells(), [])
        self.setUp()
        self.bell('out-kitchen', 'out-living')
        self.room('stop', 'out-kitchen')
        self.assertEqual(self.bells(), ['playing'])
        self.ask('transport', {'input': next(id for id, one in self.state()['inputs'].items() if one['kind'] == 'announcement'), 'action': 'stop'})
        self.assertEqual(self.bells(), [])

    def test_a_bell_that_nobody_starts_goes_after_ten_minutes(self):
        self.apply({'kind': 'createInput', 'inputKind': 'announcement', 'name': 'Synthetic bell', 'source': {'id': 't1'}})
        self.state()
        self.now += 599
        self.assertEqual(self.bells(), ['stopped'])
        self.now += 2
        self.assertEqual(self.bells(), [])

    def test_stop_for_a_google_group_reaches_its_members(self):
        self.engine.data['outputs']['out-garden']['members'] = ['out-kitchen']
        line = next(id for id, one in self.state()['inputs'].items() if not one['player'])
        self.apply({'kind': 'route', 'from': line, 'to': 'out-kitchen'})
        self.assertEqual(self.room('stop', 'out-garden'), {})
        self.assertEqual(self.heard('out-kitchen'), [])

    def test_only_this_here_counts_for_a_route_that_exists(self):
        new, old = self.mixed()
        self.now += 60
        self.apply({'kind': 'route', 'from': old, 'to': 'out-kitchen', 'ifBusy': 'mix'})
        self.apply({'kind': 'route', 'from': new, 'to': 'out-kitchen', 'ifBusy': 'mix'})
        self.assertEqual(self.heard('out-kitchen'), sorted([new, old]))
        self.apply({'kind': 'route', 'from': new, 'to': 'out-kitchen', 'ifBusy': 'replace'})
        self.assertEqual(self.heard('out-kitchen'), [new])

    def radio(self, kind='url', **more):
        """A made-up stream to the kitchen."""
        return self.apply({'kind': 'createInput', 'inputKind': kind, 'name': 'Synthetic radio', 'source': {'url': 'https://sound.example.invalid/radio'}, 'ref': 'r', **more},
                          {'kind': 'route', 'from': 'ref:r', 'to': 'out-kitchen', 'ifBusy': 'mix'}, {'kind': 'transport', 'input': 'ref:r', 'action': 'play'})

    def radio_is(self):
        return next((one['state'] for one in self.state()['inputs'].values() if one['name'] == 'Synthetic radio'), None)

    def test_only_a_stream_waits_for_a_missing_speaker(self):
        self.engine.pretend('out-kitchen', available=False)
        self.assertEqual(self.radio('announcement')['code'], 'output_unavailable')
        self.apply({'kind': 'createInput', 'inputKind': 'player', 'name': 'Synthetic player', 'ref': 'p'}, {'kind': 'route', 'from': 'ref:p', 'to': 'out-kitchen'})
        player = next(id for id, one in self.state()['inputs'].items() if one['player'])
        self.assertEqual(self.ask('transport', {'input': player, 'action': 'play', 'source': {'url': 'https://sound.example.invalid/radio'}})['code'], 'output_unavailable')
        self.radio()
        radio = next(id for id, one in self.state()['inputs'].items() if one['name'] == 'Synthetic radio')
        self.assertEqual((self.between(radio)['state'], self.between(radio)['reason']), ('waiting', 'unreachable'))
        for hours, state in ((11, 'playing'), (2, 'paused')):
            self.now += hours * 3600
            self.assertEqual(self.radio_is(), state)
        self.engine.pretend('out-kitchen', available=True)
        self.now += 1
        self.assertEqual(self.radio_is(), 'paused')  # Days later nothing starts by itself.

    def test_a_stream_goes_on_when_its_speaker_is_back(self):
        self.radio()
        for hours, state in ((1, 'playing'), (13, 'paused')):  # It has no end of its own.
            self.now += 7200
            self.assertEqual(self.radio_is(), 'playing')
            self.engine.pretend('out-kitchen', available=False)
            self.now += hours * 3600
            self.assertEqual(self.radio_is(), state)
            self.engine.pretend('out-kitchen', available=True)
            self.assertEqual(self.radio_is(), state)
            if state == 'playing':
                track = next(one for one in self.state()['inputs'].values() if one['name'] == 'Synthetic radio')['player']['track']
                self.assertLess(track['positionMs'], 1000)  # From now on.
                self.assertIsNone(track['durationMs'])
        self.setUp()
        self.engine.pretend('out-kitchen', available=False)
        self.radio(temporary=True)
        self.now += 13 * 3600
        self.assertIsNone(self.radio_is())

    def test_what_works_now_is_right_after_what_happens_by_itself(self):
        self.apply(play())
        player = self.heard('out-kitchen')[0]
        can = lambda: self.state()['inputs'][player]['can']
        self.assertIn('pause', can())
        self.engine.pretend('out-kitchen', available=False)
        self.now += 11
        self.assertEqual((self.state()['inputs'][player]['state'], 'pause' in can(), 'resume' in can()), ('paused', False, True))
        self.engine.restart()
        self.assertEqual((self.state()['inputs'][player]['state'], 'resume' in can(), 'play' in can()), ('stopped', False, True))

    def test_play_looks_again_also_for_a_radio_that_counts_as_playing(self):
        self.radio()
        radio = next(id for id, one in self.state()['inputs'].items() if one['name'] == 'Synthetic radio')
        self.engine.pretend('out-kitchen', other_app=True)
        self.engine.pretend('out-kitchen', other_app=False)
        self.assertEqual((self.radio_is(), self.between(radio)['reason']), ('playing', 'not_taken'))
        self.ask('transport', {'input': radio, 'action': 'play'})
        self.assertEqual(self.between(radio)['state'], 'playing')

    def test_a_stream_waits_twelve_hours_through_a_bus_too(self):
        self.engine.pretend('out-kitchen', available=False)
        self.apply({'kind': 'createBus', 'name': 'Synthetic mix', 'ref': 'b'}, {'kind': 'route', 'from': 'ref:b', 'to': 'out-kitchen'},
                   {'kind': 'createInput', 'inputKind': 'url', 'name': 'Synthetic radio', 'source': {'url': 'https://sound.example.invalid/radio'}, 'ref': 'r'},
                   {'kind': 'route', 'from': 'ref:r', 'to': 'ref:b'}, {'kind': 'transport', 'input': 'ref:r', 'action': 'play'})
        for hours, state in ((11, 'playing'), (2, 'paused')):
            self.now += hours * 3600
            self.assertEqual(self.radio_is(), state)

    def test_play_through_a_bus_looks_at_its_speakers(self):
        self.apply({'kind': 'createBus', 'name': 'Synthetic mix', 'ref': 'b'}, {'kind': 'route', 'from': 'ref:b', 'to': 'out-kitchen'},
                   {'kind': 'createInput', 'inputKind': 'player', 'name': 'Synthetic player', 'ref': 'p'}, {'kind': 'route', 'from': 'ref:p', 'to': 'ref:b'})
        player = next(id for id, one in self.state()['inputs'].items() if one['player'])
        ask = lambda: self.ask('transport', {'input': player, 'action': 'play', 'source': {'id': 'tide'}})
        self.engine.pretend('out-kitchen', other_app=True)
        self.assertEqual(ask()['code'], 'output_in_use')
        self.engine.pretend('out-kitchen', other_app=False)
        ask()
        bus = next(iter(self.state()['buses']))
        self.assertEqual((self.between(bus)['state'], self.state()['inputs'][player]['state']), ('playing', 'playing'))

    def test_a_temporary_input_that_failed_can_be_read_for_a_minute(self):
        id = self.ask('allow_address', {'host': '192.168.1.9'})['id']
        self.radio(temporary=True, source={'url': 'http://192.168.1.9/radio'})
        self.ask('remove_address', {'id': id})
        self.assertEqual(self.radio_is(), 'failed')
        self.now += 59
        self.assertEqual(self.radio_is(), 'failed')
        self.now += 2
        self.assertIsNone(self.radio_is())

    def test_a_crossfade_that_waits_ends_with_a_stop(self):
        self.apply(play(), {'kind': 'createInput', 'inputKind': 'player', 'name': 'Synthetic new', 'ref': 'n'})
        old = self.heard('out-kitchen')[0]
        new = next(id for id, one in self.state()['inputs'].items() if one['name'] == 'Synthetic new')
        self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': old, 'in': new, 'ms': 1000})
        self.room('stop', 'out-kitchen')
        for one in (old, new):
            self.ask('transport', {'input': one, 'action': 'play', 'source': {'id': 'tide'}})
        self.assertEqual(self.heard('out-kitchen'), sorted([old, new]))

    def test_each_volume_is_remembered(self):
        self.apply({'kind': 'createGroup', 'name': 'Synthetic floor', 'outputs': ['out-kitchen', 'out-living']})
        group = next(iter(self.state()['groups']))
        volumes = lambda: [self.state()['outputs'][one]['volume'] for one in ('out-kitchen', 'out-living')]
        for id, percent, expected in (('out-kitchen', 40, [40, 25]), ('out-living', 20, [40, 20]), (group, 60, [60, 30]), (group, 0, [0, 0]), ('out-kitchen', 10, [10, 0]), (group, 45, [15, 45]), (group, 0, [0, 0]), (group, 45, [15, 45])):
            self.ask('output', {'id': id, 'percent': percent})
            self.assertEqual(volumes(), expected, (id, percent))

    def test_a_single_file_and_a_restart(self):
        self.apply(play(source='t1'))
        player = next(id for id, one in self.state()['inputs'].items() if one['player'])
        self.ask('transport', {'input': player, 'action': 'repeat', 'mode': 'all'})
        self.ask('transport', {'input': player, 'action': 'next'})
        self.assertEqual(self.state()['inputs'][player]['state'], 'stopped')
        self.engine.restart()
        self.assertEqual(self.state()['inputs'][player]['player']['modes']['repeat'], 'off')

    def test_addresses_are_in_the_log(self):
        id = self.ask('allow_address', {'host': 'nas.example.invalid'})['id']
        self.ask('remove_address', {'id': id})
        self.assertEqual([(one['operation'], one['changes'][0]['id']) for one in self.ask('log', {})['entries'][:2]], [('remove_address', id), ('allow_address', id)])

    def test_a_google_group(self):
        line = next(id for id, one in self.state()['inputs'].items() if not one['player'])
        for members, warning in ((['out-living', 'out-garden'], 'whole_group'), ('unknown', 'may_still_play')):
            self.engine.data['outputs']['out-kitchen']['members'] = members
            self.apply({'kind': 'route', 'from': line, 'to': 'out-kitchen'})
            self.assertEqual(self.room('stop', 'out-living')['warning']['code'], warning)
            self.assertEqual(self.heard('out-kitchen'), [] if warning == 'whole_group' else [line])
            self.apply({'kind': 'route', 'from': line, 'to': 'out-kitchen'})
            body = {'output': 'out-living', 'action': 'stop', 'requestId': warning, 'engineInstance': self.engine.instance}
            answer = self.ask('transport', body)
            self.assertEqual(answer['warning']['code'], warning)
            self.assertEqual(self.ask('transport', body), {**answer, 'repeated': True})

    def test_somebody_else_uses_the_speaker(self):
        self.engine.pretend('out-kitchen', other_app=True)
        self.assertEqual(self.apply(play())['code'], 'output_in_use')
        route = self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen'})['results'][0]['id']
        self.assertEqual(self.state()['routes'][route]['reason'], 'other_app')

    def test_looking_again_whether_a_speaker_is_free(self):
        self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen'})
        for again in ({'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen'}, {'kind': 'setRoutes', 'to': 'out-kitchen', 'from': ['in-studio']}):
            self.engine.pretend('out-kitchen', other_app=True)
            self.assertFalse(self.apply(again)['changed'])
            self.engine.pretend('out-kitchen', other_app=False)
            self.assertEqual([one['reason'] for one in self.state()['routes'].values()], ['not_taken'])
            self.assertNotIn('changed', self.apply(again))
            self.assertEqual([one['reason'] for one in self.state()['routes'].values()], [None])

    def test_changes_work_in_order(self):
        self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen'})
        self.assertNotIn('changed', self.apply({'kind': 'unroute', 'from': 'in-studio', 'to': 'out-kitchen'}, play())['results'][0])
        self.assertEqual(self.apply({'kind': 'remove', 'id': 'in-1', 'ifBusy': 'replace'}, {'kind': 'route', 'from': 'in-1', 'to': 'out-living'})['code'], 'not_found')

    def test_the_table_of_play_here(self):
        self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen'})
        self.assertEqual(self.apply(play())['code'], 'output_busy')
        own = self.apply(play(ifBusy='mix'))['results'][0]['id']
        self.assertEqual(self.heard('out-kitchen'), sorted([own, 'in-studio']))
        self.assertEqual(self.apply(play(ifBusy='mix'))['code'], 'unsupported')
        self.assertFalse(self.apply({'kind': 'playHere', 'output': 'out-kitchen'})['changed'])
        self.assertEqual(self.apply(play(ifBusy='replace'))['results'][0]['id'], own)
        self.assertEqual(self.heard('out-kitchen'), [own])
        self.assertEqual(self.apply({'kind': 'playHere', 'output': 'out-kitchen', 'ifBusy': 'replace'})['code'], 'invalid_request')

    def test_a_check_says_which_music_would_stop(self):
        self.apply(play())
        answer = self.apply(play(source='night', ifBusy='replace'), check=True)
        self.assertEqual((answer['wouldEnd'], answer['wouldInterrupt']), ([], ['in-1']))

    def test_rights(self):
        self.engine.right = 'control'
        self.assertEqual(self.apply({'kind': 'rename', 'id': 'in-studio', 'name': 'New'})['code'], 'forbidden')
        self.apply(play())
        self.assertNotIn('changed', self.apply({'kind': 'rename', 'id': 'in-1', 'name': 'New'}))
        self.engine.right = 'view'
        self.assertEqual(self.apply(play())['code'], 'forbidden')

    def fading(self):
        self.engine.real_fades = True
        self.apply(play())
        return next(iter(self.state()['routes']))

    def route(self, id):
        one = self.state()['routes'][id]
        return one['gain'], one['mute'], one['fade'] and (one['fade']['to'], one['fade']['leftMs'])

    def test_a_fade_takes_its_time(self):
        id = self.fading()
        revision = self.state()['outputs']['out-kitchen']['revision']
        self.apply({'kind': 'fade', 'route': id, 'mute': True, 'ms': 4000})
        self.assertEqual(self.route(id), (0, False, (None, 4000)))
        self.assertNotEqual(self.state()['outputs']['out-kitchen']['revision'], revision)
        count = self.engine.count
        self.now += 2
        self.assertEqual(self.route(id), (-60, False, (None, 2000)))  # Half as loud.
        self.assertEqual(self.engine.count, count)  # The time alone is no news.
        self.apply({'kind': 'fade', 'route': id, 'gain': 0, 'ms': 1000})  # A second one begins where the first one is.
        self.assertEqual(self.route(id), (-60, False, (0, 1000)))
        self.now += 1
        self.assertEqual(self.route(id), (0, False, None))
        self.assertGreater(self.engine.count, count)

    def test_silence_keeps_the_gain_for_later(self):
        id = self.fading()
        self.apply({'kind': 'setRoute', 'route': id, 'gain': -30})
        self.apply({'kind': 'fade', 'route': id, 'mute': True, 'ms': 1000})
        self.now += 0.5
        self.apply({'kind': 'fade', 'route': id, 'mute': True, 'ms': 1000})
        self.now += 1
        self.assertEqual(self.route(id), (-30, True, None))

    def test_setting_a_gain_ends_a_fade(self):
        id = self.fading()
        self.apply({'kind': 'fade', 'route': id, 'gain': -200, 'ms': 1000})
        self.apply({'kind': 'setRoute', 'route': id, 'gain': -10})
        self.assertEqual(self.route(id), (-10, False, None))

    def test_only_late_removal_holds_the_outgoing_gain(self):
        for batch in (False, True):
            for age, line, gain in ((0, None, 0), (0, ('ws', 4000), 0), (3000, None, 0), (5000, None, -70), (None, None, -70), (12000, None, -70)):
                with self.subTest(batch=batch, age=age, line=line):
                    self.setUp()
                    old = self.fading()
                    incoming = self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'in-studio', 'ms': 5000})['results'][0]['id']
                    self.now += 4
                    changes = [{'kind': 'unroute', 'route': incoming}]
                    if batch:
                        changes.append({'kind': 'setVolume', 'output': 'out-kitchen', 'percent': 5})
                    body = {'changes': changes, 'requestId': 'remove', 'engineInstance': self.engine.instance}
                    if age is not None:
                        body['ageMs'] = age
                    self.assertNotIn('code', self.ask('apply', body, line=line))
                    self.assertEqual(self.route(old), (gain, False, None))

    def test_output_expect_only_compares_revision_when_volume_would_rise(self):
        room = 'out-kitchen'
        self.ask('output', {'id': room, 'percent': 10})
        revision = self.state()['outputs'][room]['revision']
        request = {'id': room, 'from': {room: 10}, 'expect': {room: 'wrong'}}
        at = self.ask('state', {})['at']
        answer = self.ask('output', {**request, 'percent': 20})
        self.assertEqual((answer['code'], answer['id']), ('stale', room))
        self.assertEqual(self.ask('state', {})['at'], at)
        self.assertEqual(self.ask('output', {**request, 'percent': 5})['volumes'], {room: 5})
        self.assertEqual(self.ask('output', {**request, 'from': {room: 5}, 'expect': {room: revision}, 'percent': 20})['volumes'], {room: 20})

    def test_volume_from_rejects_stale_steps_and_rolls_back_the_batch(self):
        room = 'out-kitchen'
        self.ask('output', {'id': room, 'percent': 10})
        request = {'id': room, 'percent': 20, 'expect': {room: self.state()['outputs'][room]['revision']}}
        answer = self.ask('output', {**request, 'from': {room: 13}})
        self.assertEqual((answer['code'], answer['id'], answer['current']['volume']), ('stale', room, 10))
        self.assertEqual(self.ask('output', {**request, 'from': {}})['code'], 'invalid_request')
        step = {'kind': 'setVolume', 'output': room}
        rolled_back = self.apply({**step, 'percent': 5}, {**step, 'percent': 20, 'from': {room: 10}}, expect=request['expect'])
        self.assertEqual((rolled_back['code'], rolled_back['current']['volume']), ('stale', 10))
        self.assertEqual(self.state()['outputs'][room]['volume'], 10)
        self.assertEqual(self.ask('output', {**request, 'from': {room: 12}})['volumes'], {room: 20})
        self.engine.pretend(room, volume=None)
        unknown = self.apply({**step, 'percent': 5}, {**step, 'percent': 20, 'from': {room: 10}}, expect=request['expect'])
        self.assertEqual(unknown['code'], 'stale')
        self.assertNotIn('volume', unknown['current'])
        self.assertIsNone(self.state()['outputs'][room]['volume'])

    def test_volume_answers_capture_each_step_and_replay_the_original_levels(self):
        room = 'out-kitchen'
        step = {'kind': 'setVolume', 'output': room}
        answers = self.apply({**step, 'percent': 15}, {**step, 'percent': 5})['results']
        self.assertEqual([one['volumes'] for one in answers], [{room: 15}, {room: 5}])
        request = {'id': room, 'percent': 20, 'onlyDown': True, **self.old('quiet-step')}
        answer = self.ask('output', request)
        self.assertEqual(answer['volumes'], {room: 5})
        self.ask('output', {'id': room, 'percent': 2}, client='other')
        self.assertEqual(self.ask('output', request)['volumes'], {room: 5})
        self.assertEqual(self.state()['outputs'][room]['volume'], 2)

    def test_group_step_checks_the_silent_room_even_when_the_loudest_room_gets_quieter(self):
        quiet, loud = 'out-kitchen', 'out-garden'
        group = self.apply({'kind': 'createGroup', 'name': 'Pair rooms', 'outputs': [quiet, loud]})['results'][0]['id']
        self.assertEqual(self.ask('output', {'id': group, 'percent': 0})['volumes'], {quiet: 0, loud: 0})
        self.assertEqual(self.ask('output', {'id': loud, 'percent': 60})['volumes'], {loud: 60})
        state = self.state()
        revisions = {room: state['outputs'][room]['revision'] for room in (quiet, loud)}
        revisions[group] = state['groups'][group]['revision']
        request = {'id': group, 'percent': 30, 'from': {quiet: 0, loud: 60}, 'expect': revisions}
        at = self.ask('state', {})['at']
        for field, values, code in [('expect', {**revisions, quiet: 'wrong'}, 'stale'),
                                    ('from', {quiet: 3, loud: 60}, 'stale'), ('from', {loud: 60}, 'invalid_request')]:
            with self.subTest(field=field, values=values):
                answer = self.ask('output', {**request, field: values})
                self.assertEqual((answer['code'], answer['field'], answer['id']), (code, field, quiet))
                self.assertEqual(self.ask('state', {})['at'], at)
                self.assertEqual([self.state()['outputs'][room]['volume'] for room in (quiet, loud)], [0, 60])
        self.assertEqual(self.ask('output', request)['volumes'], {quiet: 20, loud: 30})

    def test_group_volume_replies_omit_unknown_and_unavailable_rooms(self):
        self.engine.pretend('out-living', available=False)
        rooms = ['out-kitchen', 'out-living', 'out-studio']
        group = self.apply({'kind': 'createGroup', 'name': 'Mixed rooms', 'outputs': rooms})['results'][0]['id']
        step = {'kind': 'setVolume', 'output': group, 'percent': 20}
        at = self.ask('state', {})['at']
        self.assertEqual(self.apply(step, check=True)['results'][0]['volumes'], {'out-kitchen': 20})
        self.assertEqual(self.ask('state', {})['at'], at)
        self.assertEqual(self.state()['outputs']['out-kitchen']['volume'], 40)
        self.assertEqual(self.ask('output', {'id': group, 'percent': 20})['volumes'], {'out-kitchen': 20})

    def test_only_down_cannot_raise_a_room_or_restore_a_silent_group(self):
        group = self.apply({'kind': 'createGroup', 'name': 'Pair rooms', 'outputs': ['out-kitchen', 'out-garden']})['results'][0]['id']
        self.ask('output', {'id': 'out-kitchen', 'percent': 5}, client='other')
        self.assertNotIn('code', self.ask('output', {'id': 'out-kitchen', 'percent': 30, 'onlyDown': True, **self.old('lower')}))
        self.assertEqual(self.state()['outputs']['out-kitchen']['volume'], 5)
        self.ask('output', {'id': group, 'percent': 0})
        self.assertNotIn('code', self.apply({'kind': 'setVolume', 'output': group, 'percent': 30, 'onlyDown': True}))
        self.assertEqual([self.state()['outputs'][id]['volume'] for id in ('out-kitchen', 'out-garden')], [0, 0])

    def test_only_down_preserves_group_rounding_and_accepts_late_steps(self):
        group = self.apply({'kind': 'createGroup', 'name': 'Pair rooms', 'outputs': ['out-kitchen', 'out-garden']})['results'][0]['id']
        for room, percent in [('out-kitchen', 31), ('out-garden', 7)]:
            self.assertNotIn('code', self.ask('output', {'id': room, 'percent': percent}, client='other'))
        for age, percent, expected in [({}, 20, [20, 5]), ({'ageMs': 12000}, 10, [10, 2])]:
            request = {'requestId': f'down-{percent}', 'engineInstance': self.engine.instance, **age}
            self.assertNotIn('code', self.apply({'kind': 'setVolume', 'output': group, 'percent': percent, 'onlyDown': True}, **request))
            self.assertEqual([self.state()['outputs'][id]['volume'] for id in ('out-kitchen', 'out-garden')], expected)

    def test_lowering_a_falling_fade_reports_the_new_curve_and_invalidates_expect(self):
        room = self.fading()
        bus, line = self.apply({'kind': 'createBus', 'name': 'Mix', 'ref': 'b'},
                               {'kind': 'route', 'from': 'in-studio', 'to': 'ref:b'})['results']
        for where, target, route in [('buses', bus['id'], line['id']), ('outputs', 'out-kitchen', room)]:
            with self.subTest(target=target):
                self.assertNotIn('code', self.apply({'kind': 'fade', 'route': route, 'gain': -600, 'ms': 4000}))
                self.now += 1
                revision = self.state()[where][target]['revision']
                at = self.ask('state', {})['at']
                step = {'kind': 'setRoute', 'route': route, 'gain': -200, 'onlyDown': True}
                self.assertTrue(self.apply(step).get('changed', True))
                news = self.ask('changes', {'at': at, 'timeoutMs': 0})['changed']
                update, = news['routes']
                self.assertEqual((update['id'], update['gain'], update['fade']['leftMs']), (route, -200, 3000))
                self.assertNotEqual(self.state()[where][target]['revision'], revision)
                self.assertEqual(self.apply({'kind': 'setRoute', 'route': route, 'gain': 0}, expect={target: revision})['code'], 'stale')
                self.assertFalse(self.apply(step)['changed'])

    def test_only_down_holds_mute_and_keeps_a_falling_fade_on_time(self):
        route = self.fading()
        def lower(gain):
            self.assertNotIn('code', self.apply({'kind': 'setRoute', 'route': route, 'gain': gain, 'onlyDown': True}))
        self.apply({'kind': 'setRoute', 'route': route, 'mute': True, 'gain': -50})
        lower(-10)
        self.assertEqual(self.route(route), (-50, True, None))
        self.apply({'kind': 'setRoute', 'route': route, 'mute': False, 'gain': 0})
        self.apply({'kind': 'fade', 'route': route, 'gain': -600, 'ms': 4000})
        self.now += 1
        lower(-200)
        self.assertEqual(self.route(route), (-200, False, (-600, 3000)))
        self.now += 3
        self.assertEqual(self.route(route), (-600, False, None))
        self.apply({'kind': 'fade', 'route': route, 'gain': 0, 'ms': 4000})
        self.now += 2
        gain = self.route(route)[0]
        lower(0)
        self.assertEqual(self.route(route), (gain, False, None))

    def test_only_down_on_the_incoming_route_does_not_restore_the_outgoing_one(self):
        old = self.fading()
        new = self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'in-studio', 'ms': 4000})['results'][0]['id']
        self.now += 2
        self.assertNotIn('code', self.apply({'kind': 'setRoute', 'route': new, 'gain': -90, 'onlyDown': True}, **self.old('down', ageMs=12000)))
        self.assertEqual(self.route(old), (-30, False, (None, 2000)))
        self.now += 2
        self.assertNotIn(old, self.state()['routes'])
        self.assertEqual(self.route(new), (-90, False, None))

    def test_crossfade_wishes_are_specific_to_the_pair(self):
        for related in (False, True, 'group', 'route'):
            self.setUp()
            old = self.fading()
            incoming = self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'in-studio', 'ms': 20000})['results'][0]['id']
            self.now += 15
            wishes = [{'kind': 'setRoutes', 'to': 'out-kitchen', 'from': ['in-1', 'in-studio']}] if related else [
                {'kind': 'createInput', 'inputKind': 'player', 'name': 'Third', 'ref': 'p'},
                {'kind': 'route', 'from': 'ref:p', 'to': 'out-kitchen', 'ifBusy': 'mix'}]
            if related == 'group':
                group = self.apply({'kind': 'createGroup', 'name': 'Pair rooms', 'outputs': ['out-kitchen', 'out-garden']})['results'][0]['id']
                wishes[0]['to'] = group
            elif related == 'route':
                wishes = [{'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen', 'ifBusy': 'mix'}]
            self.assertNotIn('code', self.apply(*wishes, client='other'))
            self.now += 1
            self.assertNotIn('code', self.apply({'kind': 'unroute', 'route': incoming}, **self.old('remove')))
            self.assertEqual(self.route(old), (-70 if related else 0, False, None))

    def test_waiting_crossfade_to_a_same_batch_group_records_the_wish(self):
        old = self.fading()
        self.assertNotIn('code', self.apply({'kind': 'route', 'from': 'in-1', 'to': 'out-garden'}))
        self.engine.pretend('in-studio', sending=False)
        self.assertNotIn('code', self.apply(
            {'kind': 'createGroup', 'name': 'Pair rooms', 'outputs': ['out-kitchen', 'out-garden'], 'ref': 'pair'},
            {'kind': 'crossfade', 'to': 'ref:pair', 'out': 'in-1', 'in': 'in-studio', 'ms': 4000}))
        self.assertIsNone(self.route(old)[2])
        self.now += 1
        self.engine.pretend('in-studio', sending=True)
        self.assertEqual(self.route(old)[2], (None, 4000))
        self.now += 1
        self.assertNotIn('code', self.apply({'kind': 'unroute', 'from': 'in-studio', 'to': 'out-kitchen'}, **self.old('remove')))
        self.assertEqual(self.route(old), (-12, False, None))

    def test_unrelated_crossfade_does_not_execute_superseded_play(self):
        self.fading()
        self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'in-studio', 'ms': 20000})
        self.room('stop', 'out-garden', requestId='stop', engineInstance=self.engine.instance, ageMs=0)
        self.now += 1
        radio = {**play('out-garden'), 'source': {'url': 'http://nas:8000/live'}}
        self.assertEqual(self.apply(radio, client='other', **self.old('late'))['code'], 'newer_command')
        self.assertEqual(self.ask('addresses', {})['refused'], [])

    def test_late_stop_and_mixed_list_hold_the_outgoing_gain(self):
        for age in (None, 12000, 8000):
            with self.subTest(age=age):
                self.setUp()
                old = self.fading()
                created = self.apply({'kind': 'createInput', 'inputKind': 'player', 'name': 'New', 'ref': 'n', 'temporary': True},
                                     {'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'ref:n', 'ms': 20000},
                                     {'kind': 'transport', 'input': 'ref:n', 'action': 'play', 'source': {'id': 'tide'}})['results']
                request = {'requestId': 'end', 'engineInstance': self.engine.instance}
                if age is not None:
                    request['ageMs'] = age
                if age == 8000:
                    self.now += 5
                    answer = self.apply({'kind': 'unroute', 'route': created[1]['id']},
                                        {'kind': 'setVolume', 'output': 'out-kitchen', 'percent': 80}, **request)
                    self.assertEqual(self.state()['outputs']['out-kitchen']['volume'], 80)
                else:
                    self.now += 16
                    answer = self.ask('transport', {'input': created[0]['id'], 'action': 'stop', **request})
                self.assertNotIn('code', answer)
                self.assertEqual(self.route(old), (-12 if age == 8000 else -70, False, None))

    def test_a_crossfade_takes_its_time(self):
        old = self.fading()
        new = self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'in-studio', 'ms': 4000})['results'][0]['id']
        self.now += 2
        self.assertEqual((self.route(old), self.route(new)), ((-30, False, (None, 2000)), (-30, False, (0, 2000))))
        self.now += 2
        self.assertEqual((self.heard('out-kitchen'), self.route(new)), (['in-studio'], (0, False, None)))
        self.assertEqual(self.state()['inputs']['in-1']['reason'], 'no_output')

    def test_only_down_limits_a_separate_fade_while_waiting_for_sound(self):
        for target in (-600, 60):
            with self.subTest(target=target):
                self.setUp()
                old = self.fading()
                self.engine.pretend('in-studio', sending=False)
                new = self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'in-studio', 'ms': 1000})['results'][0]['id']
                self.assertNotIn('code', self.apply({'kind': 'fade', 'route': new, 'gain': target, 'ms': 4000}))
                self.now += 1
                self.assertNotIn('code', self.apply({'kind': 'setRoute', 'route': new, 'gain': -300, 'onlyDown': True}))
                self.assertEqual(self.route(new), (-300, False, (-600, 3000) if target < 0 else None))
                self.engine.pretend('in-studio', sending=True)
                self.assertEqual(self.route(new), (-900, False, (-300, 1000)))
                self.now += 1
                self.assertNotIn(old, self.state()['routes'])
                self.assertEqual(self.route(new), (-300, False, None))

    def test_only_down_preserves_a_waiting_crossfade(self):
        old = self.fading()
        self.engine.pretend('in-studio', sending=False)
        new = self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'in-studio', 'ms': 1000})['results'][0]['id']
        step = {'kind': 'setRoute', 'route': new, 'onlyDown': True}
        self.assertFalse(self.apply({**step, 'gain': 50})['changed'])
        self.assertNotIn('code', self.apply({**step, 'gain': -90}))
        self.engine.pretend('in-studio', sending=True)
        self.assertEqual(self.route(new)[2], (-90, 1000))
        self.now += 1
        self.assertNotIn(old, self.state()['routes'])
        self.assertEqual(self.route(new), (-90, False, None))

    def test_a_crossfade_begins_when_the_new_sound_is_there(self):
        self.fading()
        self.engine.pretend('in-studio', sending=False)
        self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'in-studio', 'ms': 1000})
        self.now += 60
        self.assertEqual({one['fade'] for one in self.state()['routes'].values()}, {None})
        self.engine.pretend('in-studio', sending=True)
        self.assertEqual({one['fade']['leftMs'] for one in self.state()['routes'].values()}, {1000})
        self.now += 1
        self.assertEqual(self.heard('out-kitchen'), ['in-studio'])

    def test_stopping_a_crossfade_holds_both_sounds(self):
        old = self.fading()
        new = self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'in-studio', 'ms': 4000})['results'][0]['id']
        self.now += 2
        self.apply({'kind': 'setRoute', 'route': new, 'mute': False})
        self.now += 60
        self.assertEqual((self.route(old), self.route(new)), ((-30, False, None), (-30, False, None)))

    def test_a_missing_speaker_that_comes_back(self):
        self.engine.pretend('out-kitchen', available=False)
        self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen'})
        self.assertEqual([one['reason'] for one in self.state()['routes'].values()], ['unreachable'])
        self.engine.pretend('out-kitchen', available=True)  # Live sound starts by itself.
        self.assertEqual([one['state'] for one in self.state()['routes'].values()], ['playing'])
        self.engine.pretend('out-kitchen', other_app=True)  # But never after another app.
        self.engine.pretend('out-kitchen', other_app=False)
        self.assertEqual([one['reason'] for one in self.state()['routes'].values()], ['not_taken'])

    def test_play_without_a_speaker_is_refused(self):
        self.apply(play())
        self.ask('transport', {'input': 'in-1', 'action': 'pause'})
        self.engine.pretend('out-kitchen', other_app=True)
        self.assertEqual(self.ask('transport', {'input': 'in-1', 'action': 'resume'})['code'], 'output_in_use')

    def test_an_announcement_only_plays_and_stops(self):
        bell = {'kind': 'createInput', 'inputKind': 'announcement', 'name': 'Bell', 'source': {'id': 't1'}, 'duck': {'gain': -150}, 'ref': 'a'}
        id = self.apply(bell, {'kind': 'route', 'from': 'ref:a', 'to': 'out-kitchen'}, {'kind': 'transport', 'input': 'ref:a', 'action': 'play'})['results'][0]['id']
        one = self.state()['inputs'][id]
        self.assertEqual((one['duck'], one['can'], one['temporary']), ({'gain': -150, 'downMs': 300, 'upMs': 1000}, ['stop'], True))
        self.assertEqual(self.ask('transport', {'input': id, 'action': 'pause'})['code'], 'unsupported')

    def test_allowed_addresses(self):
        radio = play(source=None) | {'source': {'url': 'http://nas:8000/live'}}
        self.assertEqual(self.apply(radio)['code'], 'host_not_allowed')
        self.assertEqual([(one['host'], one['port']) for one in self.ask('addresses', {})['refused']], [('nas', 8000)])
        for host, code in (('localhost', 'address_never_allowed'), ('127.0.0.1', 'address_never_allowed'), ('192.0.2.1', 'address_not_needed'), ('a..b', 'not_an_address')):
            self.assertEqual(self.ask('allow_address', {'host': host})['code'], code, host)
        setup, id = self.ask('state', {})['setupAt'], self.ask('allow_address', {'host': 'NAS.', 'port': 8000})['id']
        self.assertNotEqual(self.ask('state', {})['setupAt'], setup)
        self.assertEqual(self.ask('allow_address', {'host': 'nas', 'port': 8000}), {'changed': False, 'id': id})
        player = self.apply(radio)['results'][0]['id']
        before = self.state()['inputs'][player]['revision']
        self.assertEqual(self.ask('remove_address', {'id': id, 'check': True}), {'changed': False, 'interrupted': [player]})
        self.ask('remove_address', {'id': id})
        self.assertEqual(self.state()['inputs'][player]['reason'], 'host_not_allowed')
        self.assertNotEqual(self.state()['inputs'][player]['revision'], before)
        self.engine.right = 'control'
        self.assertEqual(self.ask('addresses', {})['code'], 'forbidden')

    def test_a_restart_ends_a_fade(self):
        id = self.fading()
        self.apply({'kind': 'fade', 'route': id, 'gain': -200, 'ms': 60000})
        self.engine.restart()
        self.assertEqual(self.route(id), (-200, False, None))

    def test_a_crossfade_never_ends_in_silence(self):
        self.apply(play())
        self.engine.pretend('in-studio', sending=False)
        self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': 'in-1', 'in': 'in-studio', 'ms': 1000})
        self.assertEqual(self.heard('out-kitchen'), ['in-1', 'in-studio'])

    def test_somebody_was_faster(self):
        seen = self.state()['outputs']['out-kitchen']['revision']
        self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen'})
        self.assertEqual(self.apply({'kind': 'setRoutes', 'to': 'out-kitchen', 'from': []}, expect={'out-kitchen': seen})['code'], 'stale')

    def test_addresses(self):
        for url, code in (('https://radio.example.invalid/live', None), ('https://192.168.1.9/x', 'host_not_allowed'), ('file:///etc/passwd', 'invalid_request'),
                          ('https://user:' + 'synthetic' + '@radio.example.invalid/', 'credentials_in_address')):
            answer = self.apply(play(source=None, ifBusy='replace') | {'source': {'url': url}})
            self.assertEqual(answer.get('code'), code, url)


class Lines(Rules):
    """Section 13. The rules of `Rules` do not run again here."""

    def lines(self):
        return {one['id']: one for one in self.ask('lines', {})['lines']}

    def add(self, **more):
        return self.ask('add_line', {'kind': 'vban', 'direction': 'input', 'name': 'Synthetic desk', 'settings': {'sender': '192.0.2.10'}, **more})

    def camera(self, **settings):
        return self.ask('add_line', {'kind': 'synthetic_camera', 'direction': 'input', 'name': 'Synthetic door', 'settings': {'url': 'rtsp://192.0.2.31/a', **settings}})

    def codes(self, answer):
        self.assertEqual(answer['code'], 'fields_invalid')
        return {one.get('key'): one['code'] for one in answer['fields']}

    def test_the_kinds_pass_their_own_check(self):
        for kind in self.ask('line_kinds', {})['kinds']:
            fields = {one['key']: one for one in kind['fields']}
            for field in fields.values():
                self.assertIn(field['type'], API['words']['field.type'])
                self.assertFalse(field.get('keepsSecret') and (field['type'] in ('address', 'text', 'long_text') or field['key'] in ('port', 'way')), field)
            wanted = {key: one['example'] for key, one in fields.items() if one.get('required') and 'default' not in one}
            found, _ = self.engine.faults(kind, wanted, {}, {}, [])
            self.assertEqual(found, [], kind['label'])

    def test_every_output_and_line_input_is_a_line(self):
        self.apply(play())
        self.assertEqual(set(self.lines()), {'in-studio', *self.state()['outputs']})

    def test_add_and_change(self):
        at = self.engine.setup_at()
        one = self.add()
        self.assertEqual((one['line']['settings'], one['line']['waitingFor'][:23], self.state()['inputs'][one['id']]['state']), ({'sender': '192.0.2.10'}, 'Waiting for sound from ', 'waiting'))
        self.assertNotEqual(self.engine.setup_at(), at)
        again = self.add(name='Another name')
        self.assertEqual((again['code'], again['id']), ('already_there', one['id']))
        self.assertEqual(self.add(settings={'sender': '192.0.2.10', 'stream': 'Stream1'})['code'], 'already_there')  # The default, written out.
        old = one['line']['revision']
        new = self.ask('change_line', {'id': one['id'], 'revision': old, 'settings': {'delay': 100}})['line']
        self.assertEqual(new['settings'], {'sender': '192.0.2.10', 'delay': 100})
        stale = self.ask('change_line', {'id': one['id'], 'revision': old, 'settings': {'delay': 200}})
        self.assertEqual((stale['code'], stale['current']['line']), ('stale', new))
        self.assertNotIn('delay', self.ask('change_line', {'id': one['id'], 'revision': new['revision'], 'settings': {'delay': None}})['line']['settings'])

    def test_every_wrong_field_at_once_and_nothing_is_changed(self):
        before = self.ask('state', {}), self.lines()
        answer = self.add(settings={'delay': 1, 'channels': 65, 'stream': 'x' * 17, 'colour': 'blue'})
        self.assertEqual(self.codes(answer), {'sender': 'missing', 'delay': 'too_small', 'channels': 'too_large', 'stream': 'too_long', None: 'unknown'})
        self.assertNotIn('colour', json.dumps(answer))
        self.assertEqual(self.codes(self.add(settings={'sender': 'kitchen', 'channels': 'many'})), {'sender': 'not_an_address', 'channels': 'wrong_type'})
        self.assertEqual(self.add(settings={'sender': '192.0.2.10', 'channels': 'as_sender'}, check=True), {'changed': False})
        self.assertEqual((self.ask('state', {}), self.lines()), before)
        self.assertEqual(self.ask('add_line', {'kind': 'milan', 'direction': 'output', 'name': 'A'})['code'], 'kind_unavailable')
        self.assertEqual(self.ask('add_line', {'kind': 'cast_device', 'direction': 'output', 'name': 'A'})['code'], 'kind_unavailable')

    def test_a_field_that_goes_with_a_choice(self):
        ask = lambda **more: self.ask('add_line', {'kind': 'rtp', 'direction': 'input', 'name': 'A', 'settings': {'url': 'rtsp://192.0.2.30/a', **more}})
        self.assertEqual(self.codes(ask(way='tcp', port=6000)), {'port': 'not_now'})
        self.assertEqual(self.codes(ask(way='other')), {'way': 'not_a_choice'})
        one = ask(port=6000)
        self.assertNotIn('port', self.ask('change_line', {'id': one['id'], 'revision': one['line']['revision'], 'settings': {'way': 'tcp'}})['line']['settings'])

    def test_a_question_to_the_person(self):
        body = {'kind': 'rtp', 'direction': 'input', 'name': 'A', 'settings': {'url': 'rtsp://192.0.2.30/a?channel=1'}}
        first = self.ask('add_line', body)
        self.assertEqual((self.codes(first), first['fields'][0]['confirm']), ({'url': 'hidden_part'}, 'hidden_part'))
        self.assertNotIn('channel=1', json.dumps(first))
        one = self.ask('add_line', {**body, 'confirm': ['hidden_part']})
        self.assertEqual(one['line']['warnings'], ['hidden_part'])
        change = {'id': one['id'], 'revision': one['line']['revision']}
        self.assertEqual(self.codes(self.ask('change_line', {**change, 'settings': {'url': 'rtsp://192.0.2.30/a?channel=2'}})), {'url': 'hidden_part'})  # Each other address asks again.
        self.assertNotIn('code', self.ask('change_line', {**change, 'settings': {'way': 'tcp'}}))
        word = 'SYNTHETIC-1'
        login = self.ask('add_line', {**body, 'settings': {'url': f'rtsp://{"me"}:{word}{chr(64)}192.0.2.30/a'}})
        self.assertEqual((self.codes(login), 'confirm' in login['fields'][0], word in json.dumps(login)), ({'url': 'no_passwords_yet'}, False, False))

    def test_a_secret_never_comes_back(self):
        mark = 'SYNTHETIC-SECRET-1'
        one = self.camera(password=mark)
        self.assertEqual(one['line']['secrets'], ['password'])
        change = lambda **more: self.ask('change_line', {'id': one['id'], 'revision': self.lines()[one['id']]['revision'], **more})
        answers = [one, change(name='Another name'), change(settings={'delay': 90}), change(enabled=False), change(enabled=True)]
        self.assertEqual(answers[-1]['line']['secrets'], ['password'])  # None of these forgets it.
        self.assertEqual(answers[2]['line']['settings']['delay'], 90)
        moved = change(settings={'url': 'rtsp://192.0.2.32/a'})
        self.assertEqual(self.codes(moved), {'password': 'secret_needed'})
        answers += [moved, change(settings={'user': 'someone'}), change(settings={'url': 'rtsp://192.0.2.32/a', 'password': mark}), change(settings={'password': None})]
        self.assertEqual(self.codes(answers[-3]), {'password': 'secret_needed'})
        self.assertNotIn('secrets', answers[-1]['line'])
        everything = [*answers, self.ask('lines', {}), self.ask('state', {}), self.ask('log', {}), self.ask('details', {'id': one['id']})]
        self.assertNotIn(mark, json.dumps(everything))

    def test_a_right_guess_looks_like_a_wrong_one(self):
        self.engine.offers = {}
        seen = []
        for guess in ('SYNTHETIC-SECRET-1', 'SYNTHETIC-SECRET-2'):
            one = self.camera(password='SYNTHETIC-SECRET-1', url=f'rtsp://192.0.2.3{len(seen)}/a')
            self.apply({'kind': 'route', 'from': one['id'], 'to': 'out-studio', 'ifBusy': 'mix'})
            self.engine.pretend(one['id'], sending=True)
            body = {'id': one['id'], 'revision': one['line']['revision'], 'settings': {'password': guess}}
            checked, busy, done = self.ask('change_line', {**body, 'check': True}), self.ask('change_line', body), self.ask('change_line', {**body, 'ifBusy': 'replace'})
            self.assertNotEqual(done['line']['revision'], one['line']['revision'])
            seen.append((checked['interrupts'] == [one['id']], busy['code'], set(done), done['interrupts'] == [one['id']], self.engine.setup_at() != ''))
        self.assertEqual(seen, [(True, 'in_use', {'line', 'interrupts'}, True, True)] * 2)

    def test_a_secret_that_is_made_is_said_once(self):
        one = self.camera(token=None)
        made = one['made']['token']
        self.assertGreater(len(made), 20)
        self.assertNotIn(made, json.dumps([one['line'], self.ask('lines', {}), self.ask('state', {}), self.ask('log', {})]))
        again = self.ask('change_line', {'id': one['id'], 'revision': one['line']['revision'], 'settings': {'token': None}})
        self.assertNotEqual(again['made']['token'], made)
        self.assertNotEqual(again['line']['revision'], one['line']['revision'])

    def test_what_sounds_is_not_ended_by_accident(self):
        self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-studio'})
        for id in ('in-studio', 'out-studio'):
            seen = {'id': id, 'revision': self.lines()[id]['revision']}
            self.assertEqual(self.ask('change_line', {**seen, 'enabled': False, 'check': True}), {'changed': False, 'interrupts': [id]})
            self.assertEqual(self.ask('change_line', {**seen, 'enabled': False})['code'], 'in_use')
            self.assertEqual(self.ask('remove_line', seen)['code'], 'in_use')
            self.assertNotIn('code', self.ask('change_line', {**seen, 'name': f'Another {id}'}))
        self.assertEqual(self.state()['inputs']['in-studio']['state'], 'playing')

    def test_switched_off_and_on(self):
        self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-studio'})
        change = lambda **more: self.ask('change_line', {'id': 'out-studio', 'revision': self.lines()['out-studio']['revision'], 'ifBusy': 'replace', **more})
        change(enabled=False)
        out, route, = self.state()['outputs']['out-studio'], *self.state()['routes'].values()
        self.assertEqual((out['available'], out['reason'], route['state'], route['reason']), (False, 'switched_off', 'waiting', 'switched_off'))
        change(enabled=True)
        self.assertEqual([one['state'] for one in self.state()['routes'].values()], ['playing'])
        self.assertEqual(change(enabled=True)['changed'], False)

    def test_removed(self):
        self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-studio'}, {'kind': 'createGroup', 'name': 'G', 'outputs': ['out-studio']})
        gone = {'id': 'out-studio', 'revision': self.lines()['out-studio']['revision']}
        self.assertEqual(self.ask('remove_line', {**gone, 'check': True}), {'changed': False, 'interrupts': ['out-studio']})
        self.assertEqual(self.ask('remove_line', {**gone, 'ifBusy': 'replace'}), {'interrupts': ['out-studio']})
        state = self.state()
        self.assertEqual((state['routes'], state['groups'], 'out-studio' in state['outputs']), ({}, {}, False))
        self.assertEqual(self.ask('remove_line', gone)['code'], 'not_found')

    def test_found_devices_are_offered(self):
        self.assertNotIn('offersWaiting', self.ask('state', {}))
        self.engine.offers = json.loads(json.dumps(fake.lines.OFFERS))
        self.assertTrue(self.ask('state', {})['offersWaiting'])
        before = set(self.state()['outputs'])
        one = self.ask('add_line', {'offer': 'of-1'})
        self.assertEqual((one['line']['name'], set(self.state()['outputs']) - before), ('Synthetic hall', {one['id']}))
        self.assertEqual((self.ask('add_line', {'offer': 'of-1'})['code'], self.ask('add_line', {'offer': 'of-9'})['code']), ('already_there', 'not_found'))
        twin = self.ask('add_line', {'offer': 'of-3'})
        self.assertEqual((twin['code'], twin['id']), ('already_there', one['id']))
        self.assertEqual(self.ask('add_line', {'offer': 'of-2', 'startOn': 'out-kitchen'})['code'], 'invalid_request')
        self.assertEqual(self.ask('leave_offer', {'offer': 'of-2', 'left': True}), {})
        self.assertEqual(self.ask('leave_offer', {'offer': 'of-2', 'left': True}), {'changed': False})
        self.assertEqual(self.ask('leave_offer', {'offer': 'of-4', 'left': True})['code'], 'unsupported')
        self.assertTrue(self.ask('state', {})['offersWaiting'])
        self.ask('add_line', {'offer': 'of-4'})
        self.assertNotIn('offersWaiting', self.ask('state', {}))  # The twin of the first one does not count.
        self.ask('remove_line', {'id': one['id'], 'revision': self.lines()[one['id']]['revision']})
        self.assertTrue(self.ask('state', {})['offersWaiting'])

    def test_a_device_that_was_found_twice_is_set_up_once(self):
        for first, second in (('of-1', 'of-3'), ('of-3', 'of-1')):
            self.setUp()
            self.engine.offers = json.loads(json.dumps(fake.lines.OFFERS))
            id = self.ask('add_line', {'offer': first})['id']
            again = self.ask('add_line', {'offer': second})
            self.assertEqual((again['code'], again['id']), ('already_there', id))

    def test_searching_finds_one_more_and_is_news(self):
        self.assertNotIn('looking', self.ask('offers', {}))
        self.assertTrue(self.ask('offers', {'look': True})['looking'])
        at = self.ask('state', {})['at']
        self.now += 3
        news = self.ask('changes', {'at': at, 'timeoutMs': 0})
        self.assertEqual((news['offersWaiting'], 'setupAt' in news), (True, True))
        self.now += 30
        self.assertNotIn('looking', self.ask('offers', {}))

    def test_settings_that_cannot_be_kept(self):
        self.engine.kept = 'not_reachable'
        self.assertEqual(self.ask('state', {})['settingsKept'], 'not_reachable')
        self.assertEqual([self.add()['code'], self.ask('add_folder', {'path': '/srv/music'})['code'], self.ask('remove_line', {'id': 'in-studio', 'revision': self.lines()['in-studio']['revision']})['code']], ['settings_not_kept'] * 3)
        self.assertEqual(self.add(check=True)['code'], 'settings_not_kept')
        self.assertNotIn('code', self.apply(play()))  # Music goes on.
        self.engine.kept = None
        one = self.camera(password='SYNTHETIC-SECRET-1')
        self.engine.secrets_work = False
        for guess in ('SYNTHETIC-SECRET-1', 'SYNTHETIC-SECRET-2'):
            for check in (True, False):
                self.assertEqual(self.ask('change_line', {'id': one['id'], 'revision': one['line']['revision'], 'settings': {'password': guess}, 'check': check})['code'], 'secret_not_kept')
        self.assertNotIn('code', self.ask('change_line', {'id': one['id'], 'revision': one['line']['revision'], 'settings': {'password': None}}))

    def test_music_folders(self):
        look = lambda path, **more: self.ask('look_in_folder', {'path': path, **more})
        self.assertEqual([look(path)['code'] for path in ('/', '/etc', '/srvs', '/srv/../etc', '/srv/', '/srv//music', '/srv/none', '/srv/closed', '/media/drive')],
                         ['place_not_allowed'] * 6 + ['folder_missing', 'not_readable', 'not_reachable'])
        page, names = look('/srv/many'), []
        while True:
            names += [one['name'] for one in page['folders']]
            if 'nextCursor' not in page:
                break
            page = look('/srv/many', cursor=page['nextCursor'])
        self.assertEqual((len(names), len(set(names)), page['music']), (450, 450, 'not_sure'))
        self.assertEqual([one['name'] for one in look('/srv', find='MUS')['folders']], ['music'])
        one = self.ask('add_folder', {'path': '/srv/music'})
        self.assertEqual([self.ask('add_folder', {'path': path}).get('id') for path in ('/srv/music', '/srv/music/Early tide', '/srv')], [one['id']] * 3)
        self.assertNotIn('code', self.ask('add_folder', {'path': '/srv/books', 'books': True}))
        self.assertEqual([(one['name'], one.get('added', False)) for one in look('/srv')['folders']], [('books', True), ('closed', False), ('many', False), ('music', True)])
        self.assertEqual(self.ask('change_folder', {'id': one['id'], 'books': False}), {'changed': False})
        self.assertEqual(self.ask('change_folder', {'id': one['id'], 'name': 'Songs'}), {})
        self.assertEqual([(one['name'], one.get('books', False)) for one in self.ask('folders', {})['folders']], [('Songs', False), ('books', True)])
        self.assertEqual(self.ask('remove_folder', {'id': one['id']}), {})
        self.assertEqual(self.ask('remove_folder', {'id': one['id']})['code'], 'not_found')

    def test_with_control_only_one_kind_of_notice(self):
        self.engine.notes = [{'id': 'n-1', 'kind': 'update_went_back', 'time': 1, 'cause': 'crashed'}, {'id': 'n-2', 'kind': 'setup_code_made', 'time': 1}, {'id': 'n-3', 'kind': 'synthetic_kind', 'time': 1}]
        self.assertEqual(len(self.ask('notices', {})['notices']), 3)
        self.engine.right = 'control'
        self.assertEqual([one['id'] for one in self.ask('notices', {})['notices']], ['n-1'])
        wrong = [self.ask('confirm_notice', {'id': id}) for id in ('n-2', 'n-3', 'n-9')]
        self.assertEqual([{**one, 'id': None} for one in wrong], [{**wrong[2], 'id': None}] * 3)
        self.assertEqual((self.ask('confirm_notice', {'id': 'n-1'}), self.ask('confirm_notice', {'id': 'n-1'})), ({}, {'changed': False}))
        self.assertEqual((self.ask('notices', {})['notices'], len(self.ask('notices', {}, 'client-2')['notices'])), ([], 1))
        self.engine.right = 'view'
        self.assertEqual((self.ask('notices', {})['code'], self.ask('confirm_notice', {'id': 'n-1'})['code'], self.ask('lines', {})['code']), ('forbidden',) * 3)

    def test_only_setup_sees_the_lines(self):
        self.engine.right = 'control'
        for operation in lines_of_setup():
            self.assertEqual(self.ask(operation, {})['code'], 'forbidden', operation)

    def begins(self, **more):
        id = self.add(startOn='out-kitchen', **more)['id']
        self.engine.pretend(id, sending=True)
        return id

    def again(self, id, away=1):
        self.engine.pretend(id, sending=False)
        self.now += away
        self.engine.pretend(id, sending=True)
        return self.heard('out-kitchen')

    def paused(self, id):
        return self.state()['inputs'][id]['pausedByStop']

    def test_a_line_that_begins_by_itself(self):
        id = self.begins()
        self.assertEqual(self.heard('out-kitchen'), [id])
        other = self.begins(name='Another', settings={'sender': '192.0.2.77'})
        self.assertEqual((self.heard('out-kitchen'), self.paused(other)), ([id], None))  # It never interrupts.

    def test_stop_keeps_a_line_silent(self):
        id = self.begins()
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})
        self.assertEqual((self.heard('out-kitchen'), self.paused(id)), ([], ['out-kitchen']))
        self.assertEqual(self.again(id), [])
        self.apply(play())
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})
        self.apply({'kind': 'setRoutes', 'to': 'out-kitchen', 'from': []})
        self.assertEqual((self.again(id, 599), self.paused(id)), ([], ['out-kitchen']))  # What played meanwhile does not end it.
        self.assertEqual((self.again(id, 400), self.again(id, 400)), ([], []))  # Without a break.
        self.assertEqual((self.again(id, 600), self.paused(id)), ([id], None))

    def test_who_ends_that(self):
        for way in ({'kind': 'route', 'from': '@', 'to': 'out-kitchen'}, {'kind': 'setRoutes', 'to': 'out-kitchen', 'from': ['@']}, {'startOn': 'out-kitchen'}, {'enabled': True}):
            self.setUp()
            id = self.begins()
            self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})
            self.apply({'kind': 'route', 'from': id, 'to': 'out-garden'})
            self.assertEqual(self.paused(id), ['out-kitchen'], 'another room')
            if 'kind' in way:
                self.apply(json.loads(json.dumps(way).replace('"@"', f'"{id}"')))
            else:
                self.ask('change_line', {'id': id, 'revision': self.lines()[id]['revision'], **way})
            self.assertIsNone(self.paused(id), way)

    def test_a_line_that_is_heard_through_a_bus(self):
        id = self.begins()
        mix, = (one['id'] for one in self.apply({'kind': 'createBus', 'name': 'Mix'})['results'])
        self.apply({'kind': 'unroute', 'from': id, 'to': 'out-kitchen'})
        self.assertIsNone(self.paused(id))
        self.apply({'kind': 'route', 'from': id, 'to': mix}, {'kind': 'route', 'from': mix, 'to': 'out-kitchen'})
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})
        self.assertEqual((self.paused(id), self.again(id)), (['out-kitchen'], []))
        self.apply({'kind': 'route', 'from': mix, 'to': 'out-kitchen'})  # The line still goes into it.
        self.assertIsNone(self.paused(id))
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})
        self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen'})
        self.assertEqual(self.paused(id), ['out-kitchen'], 'another line')
        self.apply({'kind': 'unroute', 'from': id, 'to': mix}, {'kind': 'route', 'from': mix, 'to': 'out-kitchen', 'ifBusy': 'mix'})
        self.assertEqual(self.paused(id), ['out-kitchen'], 'a bus without the line')
        self.apply({'kind': 'route', 'from': id, 'to': mix})  # Into the bus, and so into the room.
        self.assertIsNone(self.paused(id))

    def test_stop_on_a_group_reaches_every_room(self):
        self.apply({'kind': 'createGroup', 'name': 'G', 'outputs': ['out-kitchen', 'out-garden']})
        group, = self.state()['groups']
        id = self.add(startOn=group)['id']
        self.engine.pretend(id, sending=True)
        self.assertEqual((self.heard('out-kitchen'), self.heard('out-garden')), ([id], [id]))
        self.apply({'kind': 'unroute', 'from': id, 'to': 'out-garden'})
        self.ask('transport', {'output': group, 'action': 'stop'})
        self.assertEqual(self.paused(id), ['out-garden', 'out-kitchen'])
        self.ask('remove_line', {'id': 'out-garden', 'revision': self.lines()['out-garden']['revision']})
        self.assertEqual(self.paused(id), ['out-kitchen'])

    def test_a_line_that_is_being_faded_out(self):
        self.engine.real_fades = True
        id = self.begins()
        player = self.apply(play('out-garden'))['results'][0]['id']
        self.apply({'kind': 'crossfade', 'to': 'out-kitchen', 'out': id, 'in': player, 'ms': 10_000})
        self.now += 2
        self.assertEqual(sorted(self.heard('out-kitchen')), sorted([id, player]))
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})
        self.assertEqual((self.paused(id), id in self.again(id)), (['out-kitchen'], False))

    def test_a_restart_is_no_break_of_a_moment(self):
        id = self.begins()
        self.engine.pretend(id, sending=False)
        self.now += 300
        self.engine.restart()
        self.now += 5
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})
        self.assertIsNone(self.paused(id))

    def test_what_holds_a_line_up(self):
        self.apply(play())
        for action, begins in (('pause', False), ('stop', True)):
            self.ask('transport', {'input': 'in-1', 'action': action})
            id = self.begins(name=action, settings={'sender': '192.0.2.10' if begins else '192.0.2.11'})
            self.assertEqual(id in self.heard('out-kitchen'), begins, action)

    def test_input_revision_changes_when_line_is_disabled(self):
        id = self.begins()
        before = self.state()['inputs'][id]['revision']
        self.assertNotIn('code', self.ask('change_line', {
            'id': id, 'revision': self.lines()[id]['revision'], 'enabled': False, 'ifBusy': 'replace',
        }))
        after = self.state()['inputs'][id]
        self.assertEqual(after['reason'], 'switched_off')
        self.assertNotEqual(after['revision'], before)

    def test_switched_off_counts_as_away(self):
        id = self.begins()
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})
        change = lambda **more: self.ask('change_line', {'id': id, 'revision': self.lines()[id]['revision'], **more})
        self.assertNotIn('changed', change(enabled=True))  # It was on already, but this ends the pause.
        self.assertEqual(change(enabled=True)['changed'], False)
        self.assertEqual(self.again(id), [id])
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})
        change(enabled=False)
        self.now += 599
        self.assertEqual(self.paused(id), ['out-kitchen'])
        self.now += 1
        self.assertIsNone(self.paused(id))

    def test_a_chapter_names_its_book(self):
        self.apply(play(source='novel'))
        track = self.state()['inputs']['in-1']['player']['track']
        self.assertEqual((track['title'], track['partOf']), ('Chapter 1', 'Synthetic novel'))
        self.apply(play(ifBusy='replace'))
        self.assertIsNone(self.state()['inputs']['in-1']['player']['track']['partOf'])

    def test_a_restart_does_not_end_it_and_a_silent_line_is_not_touched(self):
        id = self.begins()
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})
        self.engine.pretend(id, sending=False)
        self.now += 500
        self.engine.restart()
        self.now += 500
        self.assertEqual(self.paused(id), ['out-kitchen'])
        self.now += 100
        self.assertIsNone(self.paused(id))
        self.engine.pretend(id, sending=True)
        self.engine.pretend(id, sending=False)
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})
        self.assertEqual(self.paused(id), ['out-kitchen'])  # It broke off a moment ago.
        self.assertEqual(self.again(id, 600), [id])
        self.engine.pretend(id, sending=False)
        self.now += 30
        self.ask('transport', {'output': 'out-kitchen', 'action': 'stop'})  # The doorbell was silent then.
        self.assertIsNone(self.paused(id))
        self.assertEqual(self.again(id), [id])

    def test_what_is_still_heard(self):
        self.engine.pretend('out-kitchen', stillHeard={'ms': 4000})
        self.assertEqual(self.state()['outputs']['out-kitchen']['stillHeard'], {'ms': 4000})
        self.engine.pretend('out-kitchen', stillHeard={})
        self.assertEqual(self.state()['outputs']['out-kitchen']['stillHeard'], {'ms': None})
        self.engine.pretend('out-kitchen', stillHeard=None)
        self.assertIsNone(self.state()['outputs']['out-kitchen']['stillHeard'])
        with self.assertRaises(TypeError):
            self.engine.pretend('out-kitchen', stillHeard='soon')

    def test_a_start_that_waits_for_a_room(self):
        self.apply(play())
        begin = lambda: self.engine.pretend('in-1', starting=['out-kitchen'])
        begin()
        one = self.state()['inputs']['in-1']
        self.assertEqual((one['state'], one['waitsFor'], one['startsInMs'], self.engine.data['outputs']['out-kitchen']['connection']), ('starting', ['out-kitchen'], None, 'idle'))
        self.assertEqual([one['state'] for one in self.state()['routes'].values()], ['waiting'])
        self.now += 60
        self.assertEqual(self.state()['inputs']['in-1']['player']['track']['positionMs'], 0)
        self.assertEqual(self.ask('transport', {'input': 'in-1', 'action': 'start_now'}), {})
        self.assertEqual(self.ask('transport', {'input': 'in-1', 'action': 'start_now'}), {'changed': False})
        self.assertEqual((self.state()['inputs']['in-1']['state'], self.state()['inputs']['in-1']['waitsFor']), ('playing', None))
        for action, state in (('pause', 'paused'), ('stop', 'stopped')):
            self.ask('transport', {'input': 'in-1', 'action': 'play'})
            begin()
            self.ask('transport', {'output': 'out-kitchen', 'action': action})
            one = self.state()['inputs']['in-1']
            self.assertEqual((one['state'], one['waitsFor']), (state, None))

    def test_a_volume_that_was_not_known(self):
        self.engine.pretend('out-kitchen', volume=35, volumeUnread=True, exactSync='cannot')
        out = self.state()['outputs']['out-kitchen']
        self.assertEqual((out['volume'], out['volumeUnread'], out['exactSync']), (35, True, 'cannot'))
        self.assertEqual(self.ask('output', {'id': 'out-kitchen', 'percent': 35}), {'volumes': {'out-kitchen': 35}})
        self.assertFalse(self.state()['outputs']['out-kitchen']['volumeUnread'])
        self.engine.pretend('out-kitchen', volumeUnread=True)
        self.apply({'kind': 'createGroup', 'name': 'G', 'outputs': ['out-kitchen', 'out-garden']})
        group, = self.state()['groups']
        self.ask('output', {'id': group, 'percent': 60})
        self.assertFalse(self.state()['outputs']['out-kitchen']['volumeUnread'])


for name in [name for name in dir(Rules) if name.startswith('test_') and name not in vars(Lines)]:
    setattr(Lines, name, None)


def lines_of_setup():
    return [name for name in fake.lines.LOOKED if API['operations'][name]['right'] == 'setup']


class Lists(Rules):
    """The list of a player, search, sleep. The rules of `Rules` do not run again here."""

    def setUp(self):
        super().setUp()
        self.engine.right = 'control'
        self.apply(play())  # Three songs.

    def list(self):
        return self.ask('queue', {'input': 'in-1'})

    def titles(self):
        return [one['title'] for one in self.list()['items']]

    def one(self):
        return self.state()['inputs']['in-1']

    def add(self, source, at='end', **more):
        return self.apply({'kind': 'enqueue', **({} if 'output' in more else {'input': 'in-1'}), 'source': {'id': source}, 'at': at, **more})

    def do(self, action, **more):
        return self.ask('transport', {'input': 'in-1', 'action': action, **more})

    def test_where_something_is_added(self):
        now = self.one()['player']['track']
        self.add('n1')
        self.add('n2', 'next')
        self.assertEqual(self.titles(), ['1 Morning light', '2 Slow lights', '2 Harbor notes', '3 Quiet orbit', '1 First signal'])
        self.assertEqual(self.one()['player']['track'], now)  # What plays does not notice.
        self.now += 30
        self.add('novel', 'now')
        self.assertEqual((self.titles()[:2], self.one()['player']['track']['title']), (['Synthetic novel', '2 Slow lights'], 'Chapter 1'))
        self.add('night')
        self.assertEqual(len(self.titles()), 7)

    def test_the_place_is_said_by_neighbour(self):
        first, second, third = (one['item'] for one in self.list()['items'])
        move = lambda item, after: self.apply({'kind': 'moveQueued', 'input': 'in-1', 'item': item, 'after': after})
        move(third, None)
        self.assertEqual([one['item'] for one in self.list()['items']], [first, third, second])
        revision = self.list()['revision']
        self.assertEqual(move(third, first)['changed'], False)
        self.assertEqual(self.list()['revision'], revision)
        self.assertEqual((move(first, third)['code'], move(third, 'i99')['code'], move('i99', None)['code']), ('already_begun', 'not_found', 'not_found'))
        out = lambda *items: self.apply({'kind': 'dequeue', 'input': 'in-1', 'items': list(items)})
        self.assertNotIn('code', out(third))
        self.assertEqual((out(third)['changed'], out(second, first)['code'], len(self.titles())), (False, 'already_begun', 2))

    def test_two_people_at_once(self):
        seen = self.list()['revision']
        self.assertNotIn('code', self.add('n1'))
        clear = {'kind': 'dequeue', 'input': 'in-1', 'all': True}
        refused = self.apply({**clear, 'revision': seen}, client='client-2')
        self.assertEqual((refused['code'], refused['current']['revision']), ('stale', self.list()['revision']))
        self.apply({**clear, 'revision': self.list()['revision']}, client='client-2')
        self.assertEqual((self.titles(), self.one()['state']), (['1 Morning light'], 'playing'))

    def test_what_is_prepared_stays(self):
        second, third = (one['item'] for one in self.list()['items'][1:])
        self.now += 175
        self.assertEqual([one.get('begun', False) for one in self.list()['items']], [True, True, False])
        self.assertEqual(self.apply({'kind': 'dequeue', 'input': 'in-1', 'items': [second]})['code'], 'already_begun')
        self.add('n1', 'next')
        self.assertEqual(self.titles(), ['1 Morning light', '2 Harbor notes', '1 First signal', '3 Quiet orbit'])
        self.apply({'kind': 'moveQueued', 'input': 'in-1', 'item': third, 'after': self.list()['items'][0]['item']})
        self.assertEqual(self.titles(), ['1 Morning light', '2 Harbor notes', '3 Quiet orbit', '1 First signal'])  # As near as it still can.
        self.apply({'kind': 'dequeue', 'input': 'in-1', 'all': True, 'revision': self.list()['revision']})
        self.assertEqual(len(self.titles()), 2)

    def test_play_this_one_now(self):
        items = [one['item'] for one in self.list()['items']]
        self.assertEqual(self.do('next', item=items[0]), {'changed': False})
        self.assertEqual(self.do('next', item=items[2]), {})
        self.assertEqual((self.one()['player']['track']['title'], self.do('next', item=items[1])['code']), ('3 Quiet orbit', 'not_found'))
        self.do('pause')
        self.do('next', item=items[2])
        self.assertEqual(self.one()['state'], 'playing')

    def test_the_next_title_is_no_change_of_the_list(self):
        before = self.one()['player']['queue']
        self.now += 181
        after = self.one()['player']['queue']
        self.assertEqual((before['revision'], before['position'] + 1), (after['revision'], after['position']))
        self.assertEqual(after['item'], self.list()['items'][0]['item'])
        self.do('shuffle', on=True)
        self.assertNotEqual(self.one()['player']['queue']['revision'], after['revision'])
        self.assertEqual(self.list()['items'][0]['item'], after['item'])
        self.do('shuffle', on=False)
        self.assertEqual(self.titles(), ['2 Harbor notes', '3 Quiet orbit'])

    def test_a_list_that_grows_again_has_a_new_revision(self):
        self.now += 1
        seen = [self.list()['revision']]
        for action, count in (('next', 2), ('previous', 3), ('next', 2), ('next', 1)):
            self.do(action)
            seen.append(self.list()['revision'])
            self.assertEqual(len(self.titles()), count)
        self.assertEqual((seen[0] == seen[1], seen[1] == seen[2], seen[2] == seen[3] == seen[4]), (True, False, True))
        self.do('repeat', mode='all')
        self.do('next')
        self.assertEqual((len(self.titles()), self.list()['revision'] in seen), (3, False))
        self.do('repeat', mode='off')
        last = self.list()['revision']
        for _ in range(3):
            self.do('next')
        self.assertEqual((self.titles(), self.list()['revision'] == last, self.one()['player']['queue']['revision'] == last), ([], False, False))
        self.do('play')
        self.assertEqual(len(self.titles()), 3)

    def test_shuffle_leaves_what_is_prepared(self):
        for _ in range(5):
            self.add('tide')
        self.do('next')
        self.now += 175
        first, second = self.list()['items'][:2]
        self.assertTrue(second['begun'])
        self.do('shuffle', on=True)
        self.assertEqual(self.list()['items'][:2], [first, second])
        self.assertEqual([one.get('begun', False) for one in self.list()['items'][2:]], [False] * 16)  # Also what was played before.
        self.do('shuffle', on=False)
        self.assertEqual((self.list()['items'][:2], len(self.titles())), ([first, second], 17))

    def test_a_title_begins_between_two_pages(self):
        for _ in range(30):
            self.add('tide')
        all_ = [one['item'] for one in self.list()['items']]
        first = self.list()
        self.now += 181
        self.one()
        second = self.ask('queue', {'input': 'in-1', 'cursor': first['nextCursor']})
        self.assertEqual(len(all_ + [one['item'] for one in second['items']]), 93)
        self.assertEqual(len(set(all_ + [one['item'] for one in second['items']])), 93)

    def test_next_in_a_stopped_player_is_the_very_first(self):
        self.do('next')
        self.do('stop')
        self.add('n1', 'next')
        self.assertEqual(self.titles(), ['1 First signal', '2 Harbor notes', '3 Quiet orbit'])
        self.do('play')
        self.assertEqual(self.one()['player']['track']['title'], '1 First signal')

    def test_what_was_played_does_not_fill_the_list(self):
        for _ in range(340):
            self.add('tide')
        for _ in range(5):
            self.do('next')
        self.assertNotIn('code', self.add('night'))
        self.assertNotIn('code', self.add('tide'))
        self.assertEqual(self.one()['player']['queue']['length'], 1024)
        self.assertEqual(self.one()['player']['track']['title'], '3 Quiet orbit')

    def test_a_late_timer_does_not_beat_somebody_who_is_awake(self):
        late = {'requestId': 'r1', 'engineInstance': self.engine.instance, 'ageMs': 5000}
        self.now += 60
        for action in ('pause', 'resume'):
            self.ask('transport', {'input': 'in-1', 'action': action}, client='client-2')
        self.assertEqual(self.do('sleep', afterMs=60_000, **late)['code'], 'newer_command')
        self.now += 60
        self.assertNotIn('code', self.do('sleep', afterMs=60_000, **{**late, 'requestId': 'r2', 'ageMs': 8000}))
        self.assertEqual(self.one()['player']['sleep'], {'leftMs': 52_000})

    def test_stop_keeps_the_list_and_a_restart_does_not(self):
        self.do('next')
        self.do('stop')
        self.assertEqual(self.titles(), ['2 Harbor notes', '3 Quiet orbit'])
        self.add('n1')
        self.assertEqual(self.one()['state'], 'stopped')  # Nobody wanted to hear it now.
        self.do('play')
        self.assertEqual(self.one()['player']['track']['title'], '2 Harbor notes')
        self.do('stop')
        self.add('n2', 'now')
        self.assertEqual(self.titles(), ['2 Slow lights', '2 Harbor notes', '3 Quiet orbit', '1 First signal'])
        self.engine.restart()
        self.assertEqual((self.one()['player']['queue'], self.titles()), (None, []))

    def test_a_stopped_list_that_somebody_empties(self):
        self.do('next')
        self.do('stop')
        self.apply({'kind': 'dequeue', 'input': 'in-1', 'all': True, 'revision': self.list()['revision']})
        self.assertEqual(self.titles(), [])
        self.add('n1')
        self.assertEqual((self.one()['state'], self.titles()), ('playing', ['1 First signal']))

    def test_a_list_that_has_run_out(self):
        for _ in range(3):
            self.now += 181
            self.one()
        self.assertEqual((self.one()['state'], self.titles()), ('stopped', []))
        self.add('n1')
        self.assertEqual((self.one()['state'], self.titles()), ('playing', ['1 First signal']))
        self.do('next')
        self.do('play')
        self.assertEqual(self.one()['player']['track']['title'], '1 Morning light')

    def test_a_book_is_one_item(self):
        self.apply({'kind': 'dequeue', 'input': 'in-1', 'all': True, 'revision': self.list()['revision']})
        self.add('novel')
        self.add('n1')
        self.do('repeat', mode='one')
        self.do('next')
        self.assertEqual((self.one()['player']['queue']['length'], len(self.titles())), (3, 2))
        for chapter in ('Chapter 2', 'Chapter 3'):
            self.now += 1201
            self.assertEqual(self.one()['player']['track']['title'], chapter)
        self.now += 1201
        self.assertEqual(self.one()['player']['track']['title'], '1 First signal')  # The book does not repeat.
        self.do('previous')
        self.assertEqual(self.one()['player']['track']['title'], 'Chapter 1')

    def test_adding_to_a_room(self):
        self.add('n1', output='out-kitchen')
        self.assertEqual(self.titles()[-1], '1 First signal')
        other = self.add('night', output='out-garden')['results'][0]['id']
        self.assertEqual((self.state()['inputs'][other]['state'], self.heard('out-garden')), ('playing', [other]))
        self.engine.right = 'setup'
        self.apply({'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen', 'ifBusy': 'mix'})
        self.assertEqual(self.add('n1', output='out-kitchen')['code'], 'output_busy')
        self.assertNotIn('code', self.add('n1', output='out-kitchen', ifBusy='mix'))
        self.assertEqual(self.heard('out-kitchen'), ['in-1', 'in-studio'])
        self.assertNotIn('code', self.add('n1', output='out-kitchen', ifBusy='replace'))
        self.assertEqual(self.heard('out-kitchen'), ['in-1'])

    def test_a_full_list(self):
        for _ in range(340):
            self.add('tide')
        self.assertEqual((self.add('tide')['code'], self.add('night')['code']), ('queue_full', 'queue_full'))  # 1,023 are there.
        self.assertNotIn('code', self.add('t1'))
        page, count = self.list(), 0
        while True:
            count += len(page['items'])
            if 'nextCursor' not in page:
                break
            last, page = page['nextCursor'], self.ask('queue', {'input': 'in-1', 'cursor': page['nextCursor']})
        self.assertEqual(count, 1024)
        self.apply({'kind': 'dequeue', 'input': 'in-1', 'all': True, 'revision': page['revision']})
        self.assertEqual(self.ask('queue', {'input': 'in-1', 'cursor': last})['code'], 'cursor_expired')

    def test_a_late_wish_does_not_come_back_after_the_list_was_emptied(self):
        old = lambda id: {'requestId': id, 'engineInstance': self.engine.instance, 'ageMs': 5000}
        change = {'kind': 'enqueue', 'input': 'in-1', 'source': {'id': 'n1'}, 'at': 'end'}
        self.assertNotIn('code', self.apply({**change, 'source': {'id': 'n2'}}, client='client-2'))
        self.assertNotIn('code', self.apply(change, **old('a')))  # Somebody else has added something: that is no reason.
        self.apply({'kind': 'dequeue', 'input': 'in-1', 'all': True, 'revision': self.list()['revision']}, client='client-2')
        self.assertEqual(self.apply(change, **old('b'))['code'], 'newer_command')

    def test_the_sleep_timer(self):
        self.assertIn('sleep', self.one()['can'])
        self.do('repeat', mode='all')
        volume = self.state()['outputs']['out-kitchen']['volume']
        self.do('sleep', afterMs=60_000)
        self.now += 20
        self.assertEqual(self.one()['player']['sleep'], {'leftMs': 40_000})
        self.do('sleep', afterMs=None)
        self.now += 60
        self.assertEqual((self.one()['state'], self.one()['player']['sleep']), ('playing', None))
        self.do('sleep', afterMs=60_000)
        self.now += 61
        self.assertEqual((self.one()['state'], self.one()['player']['sleep'], self.state()['outputs']['out-kitchen']['volume']), ('stopped', None, volume))
        self.assertEqual(self.do('sleep', afterMs=60_000)['code'], 'not_active')
        for action, more in (('stop', {}), ('pause', {}), ('next', {}), ('previous', {}), ('play', {'source': {'id': 'tide'}})):
            self.do('play')
            self.do('sleep', afterMs=60_000)
            self.do(action, **more)
            self.assertIsNone(self.one()['player']['sleep'], action)
        self.engine.sleeps = False
        self.assertEqual(self.do('sleep', afterMs=60_000)['code'], 'unsupported')

    def test_a_book_keeps_the_place_where_sleep_began(self):
        self.do('play', source={'id': 'novel'})
        self.do('sleep', afterMs=600_000)
        self.now += 900
        self.assertEqual(self.one()['state'], 'stopped')
        self.assertEqual(self.engine.places['novel'][:2], (1, 600_000))

    def search(self, text, **more):
        return {one['source']: one for one in self.ask('search', {'text': text, **more})['sources']}

    def test_the_order_of_a_search(self):
        titles = lambda text: [(one['title'], one['match']) for one in self.search(text)['src-folders']['items']]
        self.assertEqual(titles('  EARLY  tídé '), [('Early tide', 'exact')])
        self.assertEqual(titles('ea'), [('Early tide', 'begins')])
        self.assertEqual(titles('li'), [('1 Morning light', 'word'), ('2 Slow lights', 'word')])
        self.assertEqual(titles('igh'), [('1 Morning light', 'contains'), ('2 Slow lights', 'contains'), ('Night signals', 'contains')])
        self.assertEqual([(one['title'], one['match'], one['in']) for one in self.search('harbor')['src-server']['items']], [('Synthetic guide', 'related', 'Synthetic Ben Harbor')])
        self.assertNotIn('Early', json.dumps(self.ask('log', {})))

    def test_more_than_one_page(self):
        self.engine.search_many = True
        found, names = self.search('synthetic song'), []
        self.assertEqual((found['src-server'].get('truncated'), found['src-server']['items']), (None, []))
        page = found['src-folders']
        while True:
            names += [one['id'] for one in page['items']]
            if 'nextCursor' not in page:
                break
            page = self.search('synthetic song', source='src-folders', cursor=page['nextCursor'])['src-folders']
        self.assertEqual((len(names), len(set(names))), (45, 45))
        server = self.search('synthetic')['src-server']
        self.assertEqual((len(server['items']), server['truncated'], 'nextCursor' in server), (20, True, False))
        self.assertNotIn('code', self.add(names[7]))

    def test_a_slow_server_holds_up_nothing_and_typing_on_ends_the_old_one(self):
        self.engine.search_slow = 1.5
        begun = time.monotonic()
        first = self.search('synthetic')
        self.assertEqual((first['src-folders']['state'], first['src-server']['state']), ('done', 'searching'))
        self.assertEqual(self.search('synthetic', source='src-server')['src-server']['state'], 'done')
        self.assertLess(time.monotonic() - begun, 1.9)  # The first search went on; it was not begun anew.
        got = []
        waits = threading.Thread(target=lambda: got.append(self.search('orbit')))
        waits.start()
        time.sleep(0.2)
        self.search('orbit', source='src-folders')  # The same text: it ends nothing.
        waits.join(3)
        self.assertEqual([one['src-server']['state'] for one in got], ['searching'])
        self.assertEqual(self.ask('search', {'text': '  '})['code'], 'invalid_request')
        self.engine.search_slow, got = 30, []
        old = threading.Thread(target=lambda: got.append(self.ask('search', {'text': 'early'})))
        old.start()
        time.sleep(0.2)
        self.assertNotIn('code', self.ask('output', {'id': 'out-kitchen', 'percent': 10}))
        self.engine.search_slow = 0
        self.search('early t')
        old.join(0.5)
        self.assertEqual([one.get('code') for one in got], ['cancelled'])


for name in [name for name in dir(Rules) if name.startswith('test_') and name not in vars(Lists)]:
    setattr(Lists, name, None)


class Client:
    def __init__(self, port, headers=(), path='/v1/app'):
        self.socket = socket.create_connection(('127.0.0.1', port), timeout=5)
        key = base64.b64encode(os.urandom(16)).decode()
        head = [f'GET {path} HTTP/1.1', f'Host: 127.0.0.1:{port}', 'Upgrade: websocket', 'Connection: Upgrade', f'Sec-WebSocket-Key: {key}',
                'Sec-WebSocket-Version: 13', 'Sec-WebSocket-Protocol: cassist.app.v1', 'Cassist-Router: 1', *headers]
        self.socket.sendall(('\r\n'.join(head) + '\r\n\r\n').encode())
        self.file, self.id = self.socket.makefile('rb'), 0
        self.status = int(self.file.readline().split()[1])
        self.headers = set()
        while (line := self.file.readline()) not in (b'\r\n', b''):
            self.headers.add(line.decode().partition(':')[0].lower())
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
        self.send({'type': 'watchAck', 'sequence': part['sequence']})

    def until(self, wanted):
        """Reads until `wanted` is true of a message."""
        while not wanted(message := self.read()):
            pass
        return message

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

    def connect(self, *headers, path='/v1/app'):
        client = Client(self.server.server_port, headers, path)
        self.addCleanup(client.close)
        return client

    def http(self, method, path, body=None, headers=None):
        connection = http.client.HTTPConnection('127.0.0.1', self.server.server_port, timeout=5)
        self.addCleanup(connection.close)
        connection.request(method, path, None if body is None else json.dumps(body), headers or {})
        answer = connection.getresponse()
        return answer, json.loads(answer.read() or b'{}')

    def begin_watch(self, client, view, **body):
        """Reads the first messages, as a client does."""
        client.request('watch', body)
        view.begin(part := client.read()['body'])
        parts = 1
        while part.get('more'):
            client.acknowledge(part)
            view.take(part := client.read())
            parts += 1
        client.acknowledge(part)
        return parts

    def truth(self):
        view = reader.Reader()
        view.state(self.server.engine.state())
        return view.lists

    def test_a_watch_brings_everything_and_then_only_what_changed(self):
        self.begin('crowded')
        client, view = self.connect(), reader.Reader()
        self.assertEqual(client.hello['engineInstance'], self.server.engine.instance)
        for name in ('engineInstance', 'connectionId'):
            self.assertRegex(client.hello[name], r'^[A-Za-z0-9_-]{22}$')
        self.assertEqual(client.headers, {'upgrade', 'connection', 'sec-websocket-accept', 'sec-websocket-protocol', 'cassist-router'})
        self.assertGreater(self.begin_watch(client, view), 2)
        self.assertEqual((len(view.lists['outputs']), view.lists), (200, self.truth()))
        client.request('output', {'id': 'out-1', 'percent': 99})
        event = client.until(lambda one: one['type'] == 'watchEvent')
        self.assertEqual(event['changed'], {'outputs': [{'id': 'out-1', 'volume': 99}]})
        self.assertLess(len(json.dumps(event)), 150)
        view.take(event)
        self.assertEqual(view.lists, self.truth())

    def test_what_everybody_is_told_of_the_setup(self):
        self.begin()
        self.assertEqual(self.http('POST', '/fake/found', {'works': True})[0].status, 200)
        client = self.connect()
        client.request('watch', {})
        first = client.read()['body']
        self.assertEqual((first['offersWaiting'], 'settingsKept' in first), (True, False))
        client.acknowledge(first)
        self.http('POST', '/fake/settings', {'kept': 'not_reachable'})
        event = client.until(lambda one: one['type'] == 'watchEvent')
        self.assertEqual((event['offersWaiting'], event['settingsKept'], 'setupAt' in event), (True, 'not_reachable', True))
        client.acknowledge(event)
        self.http('POST', '/fake/found', {'works': True, 'moved': True})
        found = {one['offer']: one['settings'] for one in self.http('POST', '/v1/router/offers', {})[1]['offers']}
        self.assertEqual(('of-4' in found, found['of-6']), (False, {'address': '239.0.0.99'}))  # Another address is another offer.
        self.http('POST', '/fake/found', {'works': False})
        self.http('POST', '/fake/settings', {'kept': None})
        event = client.until(lambda one: one['type'] == 'watchEvent' and 'settingsKept' not in one)
        self.assertNotIn('offersWaiting', event)
        self.assertEqual(self.http('POST', '/fake/notice', {'kind': 'No word'})[0].status, 400)
        self.http('POST', '/fake/notice', {'kind': 'update_went_back', 'cause': 'restarts', 'from': '26.1.1', 'to': '26.1.0'})
        self.assertEqual(self.http('GET', '/v1/router/notices')[1]['notices'][0]['cause'], 'restarts')

    def test_a_search_has_a_place_of_its_own(self):
        self.begin()
        self.http('POST', '/v1/router/apply', {'changes': [play()]})
        self.http('POST', '/fake/search', {'slow': 30})
        client = self.connect()
        search = client.request('search', {'text': 'early'})
        others = {client.request('changes', {'at': self.server.engine.at(), 'timeoutMs': 900}) for _ in range(4)}
        volume = client.request('output', {'id': 'out-kitchen', 'percent': 3})
        self.assertEqual(client.until(lambda one: one.get('id') == volume)['error']['code'], 'rate_limited')  # Four are open, without the search.
        newer = client.request('search', {'text': 'early t'})
        self.assertEqual(client.until(lambda one: one.get('id') == search)['error']['code'], 'cancelled')
        self.assertNotIn(newer, others)
        self.http('POST', '/fake/sleep', {'works': False})
        inputs = self.http('GET', '/v1/router/state')[1]['inputs']
        self.assertEqual([one['state'] for one in inputs], ['playing', 'playing'])
        self.assertFalse([one['id'] for one in inputs if 'sleep' in one.get('can', [])])

    def test_a_slow_client_gets_only_the_end_and_whole(self):
        self.begin()
        client, view = self.connect(), reader.Reader()
        self.begin_watch(client, view)
        events = []
        for percent in range(12):  # Nothing is confirmed.
            answer = client.request('output', {'id': 'out-kitchen', 'percent': percent})
            came = {'result'} if len(events) == 8 else {'result', 'watchEvent'}  # After eight, no more events come.
            while came:
                message = client.read()
                came.remove(message['type'])
                if message['type'] == 'watchEvent':
                    events.append(message)
                else:
                    self.assertEqual(message['id'], answer)
        self.assertEqual(len(events), 8)
        for event in events:
            view.take(event)
        client.acknowledge(events[-1])  # One confirms all.
        event = client.until(lambda one: one['type'] == 'watchEvent')
        self.assertEqual(event['from'], events[-1]['at'])
        self.assertEqual([(one['whole'], one['volume']) for one in event['changed']['outputs']], [(True, 11)])
        view.take(event)
        self.assertEqual(view.lists, self.truth())

    def test_a_request_can_confirm_too(self):
        self.begin()
        client, view = self.connect(), reader.Reader()
        self.begin_watch(client, view)
        client.request('output', {'id': 'out-kitchen', 'percent': 1})
        event = client.until(lambda one: one['type'] == 'watchEvent')
        watch, = self.server.watches
        self.assertEqual(len(watch.unread), 1)
        client.id += 1
        client.send({'type': 'request', 'id': client.id, 'op': 'router.browse', 'timeoutMs': 5000, 'seen': event['sequence'], 'body': {}})
        client.until(lambda one: one['type'] == 'result' and one['id'] == client.id)
        self.assertEqual(watch.unread, [])

    def test_going_on_where_it_was(self):
        self.begin()
        client, view = self.connect(), reader.Reader()
        self.begin_watch(client, view)
        client.close()
        self.server.engine.pretend('out-garden', volume=None)
        call(self.server.engine, 'apply', {'changes': [{'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen', 'mute': True}]})
        again = self.connect()
        again.request('watch', {'at': view.at, 'engineInstance': self.server.engine.instance})
        body = again.read()['body']
        self.assertEqual((body['resumed'], body['from'], sorted(body['changed'])), (True, view.safe, ['outputs', 'routes']))
        view.begin(body)
        self.assertEqual(view.lists, self.truth())
        for other in ({'lists': ['outputs']}, {'engineInstance': 'engine-1'}):  # Then everything comes, never a part.
            again.request('watch', {'at': view.at, 'engineInstance': self.server.engine.instance, **other})
            self.assertNotIn('resumed', again.until(lambda one: one['type'] == 'result')['body'])

    def test_a_client_learns_what_it_may_do(self):
        self.begin()
        client = self.connect()
        client.request('watch', {})
        self.assertEqual(client.read()['body']['right'], 'setup')
        self.http('POST', '/fake/right', {'right': 'view'})
        with self.assertRaises((EOFError, ConnectionError)):
            client.read()
        client = self.connect()
        client.request('watch', {})
        self.assertEqual(client.read()['body']['right'], 'view')
        self.assertEqual(self.http('GET', '/v1/router/state')[1]['right'], 'view')

    def test_only_the_lists_that_were_asked_for(self):
        self.begin()
        client, view = self.connect(), reader.Reader()
        self.begin_watch(client, view, lists=['outputs'])
        self.assertEqual([name for name in LISTS if view.lists[name]], ['outputs'])
        client.request('apply', {'changes': [{'kind': 'createBus', 'name': 'Mix'}, {'kind': 'setVolume', 'output': 'out-kitchen', 'percent': 3}]})
        self.assertEqual(client.until(lambda one: one['type'] == 'watchEvent')['changed'], {'outputs': [{'id': 'out-kitchen', 'volume': 3}]})
        _, state = self.http('GET', '/v1/router/state?lists=outputs,groups')
        self.assertEqual({'inputs', 'outputs'} & set(state), {'outputs'})

    def test_many_changes_end_in_the_whole_state(self):
        self.begin()
        client, view, dice = self.connect(), reader.Reader(), random.Random(1)
        self.begin_watch(client, view)
        engine, rooms = self.server.engine, ('out-kitchen', 'out-living', 'out-garden')
        for _ in range(150):
            room = dice.choice(rooms)
            change = dice.choice((play(room, ifBusy='replace'), {'kind': 'setVolume', 'output': room, 'percent': dice.randrange(101)}, {'kind': 'setRoutes', 'to': room, 'from': dice.choice(([], ['in-studio']))},
                                  {'kind': 'transport', 'input': 'in-1', 'action': dice.choice(('pause', 'resume', 'next', 'stop'))}, {'kind': 'setRoute', 'from': 'in-studio', 'to': room, 'gain': dice.choice((0, -50)), 'mute': dice.random() < .5}))
            call(engine, 'apply', {'changes': [change]})
            if dice.random() < .1:
                engine.pretend(room, available=dice.random() < .5)
            time.sleep(dice.choice((0, 0, 0.02)))
        with engine.lock:
            end = engine.at()
        while view.at != end:
            view.take(event := client.until(lambda one: one['type'] == 'watchEvent'))
            client.acknowledge(event)
        now, then = self.truth(), view.lists
        for lists in (now, then):  # The position runs on.
            for one in lists['inputs'].values():
                if one['player'] and one['player']['track']:
                    one['player']['track']['positionMs'] = 0
        self.assertEqual(then, now)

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
        _, state = self.http('GET', '/v1/router/state')
        _, answer = self.http('POST', '/v1/router/apply', {'changes': [play()]})
        self.assertNotIn('changed', answer)
        _, news = self.http('GET', f"/v1/router/changes?at={state['at']}&timeoutMs=1000")
        self.assertEqual((news['from'], len(news['changed']['routes'])), (state['at'], 1))
        _, news = self.http('GET', f"/v1/router/changes?at={news['at']}&timeoutMs=0")
        self.assertEqual(list(news), ['at'])
        self.assertTrue(self.http('GET', '/v1/router/changes?at=old.1.v&timeoutMs=0')[1]['resync'])
        response, answer = self.http('POST', '/v1/router/apply', {'changes': [play(source='night')]})
        self.assertEqual((response.status, answer['error']['code'], answer['type']), (409, 'output_busy', '/problems/output_busy'))
        self.assertIsNone(schema.problem({'$ref': '#/defs/error'}, answer['error'], API['defs']))

    def test_only_its_own_page_may_use_it(self):
        port = self.begin()
        self.assertEqual(self.connect('Origin: https://evil.example.invalid').status, 403)
        self.assertEqual(self.connect(f'Origin: http://127.0.0.1:{port}').status, 101)
        response, _ = self.http('POST', '/v1/router/apply', {'changes': [play()]}, {'Origin': 'https://evil.example.invalid'})
        self.assertEqual(response.status, 403)

    # Browsers

    def begin_page(self, **options):
        port = self.begin(**options)
        self.page, self.closes = {'Origin': f'http://127.0.0.1:{port}'}, []

    def send(self, name, body=None, headers=None):
        """What a page sends. Every answer and error has the form of operations.json."""
        response, answer = self.http('POST', f'/v1/browser/{name}', {} if body is None else body, headers or self.page)
        if response.status == 200 and name in API['browser']:
            self.assertIsNone(schema.problem(API['browser'][name]['answer'], answer, API['defs']), answer)
        return response, answer if response.status == 200 else answer['error']['code']

    def ask(self, op, **body):
        return self.send('request', {'op': f'router.{op}', 'body': body})

    def stream(self, tab='SYNTHETIC-TAB-1', **body):
        connection = http.client.HTTPConnection('127.0.0.1', self.server.server_port, timeout=5)
        connection.request('POST', '/v1/browser/watch', json.dumps({'tab': tab, **body}), self.page)
        line, answer = connection.sock, connection.getresponse()

        def close():
            try:
                line.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            answer.close()
            connection.close()
        self.closes.append(close)
        self.addCleanup(close)
        self.assertEqual((answer.status, answer.getheader('Content-Type')), (200, 'application/x-ndjson'))
        return answer

    @staticmethod
    def chunk(stream):
        """The next chunk; empty after a proper end. A cut is an error, as in a browser. The client of Python hides the difference."""
        if not (size := stream.fp.readline()):
            raise ConnectionError('cut')
        return stream.fp.read(int(size, 16) + 2)[:-2]

    def line(self, stream):
        """The next line, or None at the end."""
        if not (raw := self.chunk(stream)):
            return None
        message = json.loads(raw)
        form = API['browser']['watch']['answer' if message['type'] == 'watch' else 'line']
        self.assertIsNone(schema.problem(form, message, API['defs']), message)
        return message

    def ends(self, stream):
        """The word with which it ends, or None if it was cut."""
        code = None
        try:
            while message := self.line(stream):
                code = message.get('code')
        except ConnectionError:
            self.assertIsNone(code)
        else:
            self.assertIsNotNone(code)
        return code

    def pair(self):
        nonce = base64.urlsafe_b64encode(os.urandom(32)).decode().rstrip('=')
        body = {'code': self.server.new_code(), 'retryNonce': nonce, 'name': 'Synthetic browser'}
        response, answer = self.send('pair', body)
        self.assertEqual(answer, {'paired': True, 'right': 'setup'})
        self.page['Cookie'] = response.getheader('Set-Cookie').partition(';')[0]
        return body, response

    def test_it_refuses_the_shared_wrong_requests_of_a_page(self):
        self.begin_page()
        for name, forms in EXAMPLES['browser'].items():
            for one in forms['request']['invalid']:
                with self.subTest(name=name, note=one['note']):
                    self.assertIn(self.send(name, one['body'])[1], ('invalid_request', 'unknown_field', 'unsupported_operation'))

    def test_a_browser_pairs_once_and_can_leave(self):
        self.begin_page(pairing=True)
        self.assertEqual(self.send('session')[1], {'paired': False})
        for name, body in (('watch', {'tab': 'a'}), ('request', {'op': 'router.state', 'body': {}}), ('move', {'to': 'name'})):
            self.assertEqual(self.send(name, body)[1], 'not_paired')
        body, response = self.pair()
        self.assertRegex(body['code'], r'^\w{4}-\w{4}$')
        self.assertIn('HttpOnly; SameSite=Strict; Path=/', response.getheader('Set-Cookie'))
        self.assertEqual(self.send('pair', body)[0].getheader('Set-Cookie'), response.getheader('Set-Cookie'))  # Its answer was lost.
        other = base64.urlsafe_b64encode(b'x' * 32).decode().rstrip('=')
        self.assertEqual(self.send('pair', {**body, 'retryNonce': other})[1], 'code_not_valid')
        self.assertEqual(self.send('pair', {**body, 'code': 'x' * 200, 'name': 'y' * 200})[1], 'code_not_valid')
        self.assertEqual(self.send('session')[1], {'paired': True, 'right': 'setup'})
        self.assertEqual(self.http('GET', '/v1/router/state', None, {'Cookie': self.page['Cookie']})[0].status, 401)
        self.assertEqual(self.connect(*(f'{name}: {value}' for name, value in self.page.items())).status, 401)  # That is the way in of the app.
        stream = self.stream()
        self.assertEqual(self.line(stream)['type'], 'watch')
        response, answer = self.send('leave')
        self.assertEqual((answer, response.getheader('Set-Cookie').startswith('cassist=;')), ({'saved': 'saved'}, True))
        self.assertEqual(self.ends(stream), 'removed')
        self.assertEqual(self.send('session')[1], {'paired': False})
        self.assertEqual(self.send('pair', body)[1], 'code_not_valid')  # Removed is removed, also for a repeated request.

    def test_one_that_is_not_paired_ends_no_stream(self):
        self.begin_page(pairing=True)
        self.pair()
        self.line(stream := self.stream())
        self.send('leave', None, {'Origin': self.page['Origin']})
        self.server.engine.pretend('out-kitchen', volume=41)
        self.assertEqual(self.line(stream)['type'], 'watchEvent')

    def test_wrong_codes_end_no_code_but_have_a_limit(self):
        self.begin_page(pairing=True)
        code, nonce = self.server.new_code(), 'SYNTHETICnonce1234567890123456789012345678A'
        for _ in range(5):
            self.assertEqual(self.send('pair', {'code': 'WRONG', 'retryNonce': nonce})[1], 'code_not_valid')
        self.server.times['codes'] = [time.monotonic() + 60] * fake.CODE_TRIES
        response, error = self.send('pair', {'code': code, 'retryNonce': nonce})
        self.assertEqual((error, response.getheader('Retry-After')), ('rate_limited', '1'))
        self.server.times.clear()
        self.assertEqual(self.send('pair', {'code': code, 'retryNonce': nonce})[0].status, 200)

    def test_only_a_good_request_keeps_the_connection(self):
        self.begin_page(pairing=True)
        self.pair()
        origin = self.page['Origin']
        for name, body, headers, closes in (
                ('session', {}, self.page, False),
                ('request', {'op': 'router.transport', 'body': {'input': 'nothing', 'action': 'pause'}}, self.page, False),
                ('request', {'op': 'router.watch', 'body': {}}, self.page, True),
                ('session', {'x': 1}, self.page, True),
                ('session', {}, {'Origin': origin}, True),
                ('session', {}, {'Cookie': self.page['Cookie']}, True),
                ('session', {}, {**self.page, 'Origin': 'https://evil.example.invalid'}, True),
                ('session', {}, {**self.page, 'Cookie': f"{self.page['Cookie']}; {self.page['Cookie']}"}, True),
                ('leave', {}, self.page, True)):
            with self.subTest(name=name, body=body, headers=list(headers)):
                self.assertEqual(self.send(name, body, headers)[0].getheader('Connection') == 'close', closes)

    def test_a_stream_brings_the_truth_and_the_number_of_a_change(self):
        self.begin_page()
        stream, view = self.stream(), reader.Reader()
        first = self.line(stream)
        self.assertEqual(first['aliveSeconds'], 15)
        view.begin(first)
        self.assertNotIn('change', self.ask('state')[1])
        number = self.ask('apply', changes=[play()])[1]['change']
        self.assertGreater(number, first['change'])
        while (message := self.line(stream))['change'] < number:
            view.take(message)
        view.take(message)
        truth = self.truth()
        for lists in (view.lists, truth):  # The position runs on.
            for one in lists['inputs'].values():
                if one['player'] and one['player']['track']:
                    one['player']['track']['positionMs'] = 0
        self.assertEqual(view.lists, truth)

    def test_a_change_that_a_stream_does_not_show_still_has_its_number(self):
        self.begin_page()
        first = self.line(stream := self.stream(lists=['groups']))
        number = self.ask('output', id='out-kitchen', percent=41)[1]['change']
        self.assertEqual(self.line(stream), {'type': 'watchEvent', 'from': first['at'], 'at': first['at'], 'change': number})

    def test_a_split_answer_has_its_number_only_at_the_end(self):
        self.begin_page(home='crowded')
        stream, view = self.stream(), reader.Reader()
        view.begin(message := self.line(stream))
        parts = [message]
        while message.get('more'):
            view.take(message := self.line(stream))
            parts.append(message)
        self.assertGreater(len(parts), 1)
        self.assertEqual({one['change'] for one in parts[:-1]}, {0})
        self.assertEqual((parts[-1]['change'], view.lists), (self.server.engine.count, self.truth()))

    def test_a_stream_goes_on_where_it_was(self):
        self.begin_page()
        first = self.line(stream := self.stream())
        self.assertTrue(first['changed'])
        self.http('POST', '/fake/disconnect', {})
        self.assertIsNone(self.ends(stream))
        self.server.engine.pretend('out-kitchen', volume=41)
        again = self.line(self.stream(at=first['at'], engineInstance=first['engineInstance']))
        self.assertEqual((again['resumed'], [one['id'] for one in again['changed']['outputs']]), (True, ['out-kitchen']))
        self.http('POST', '/fake/restart', {})
        self.assertNotIn('resumed', self.line(self.stream(at=first['at'], engineInstance=first['engineInstance'])))

    def test_four_streams_and_one_for_each_tab(self):
        self.begin_page()
        streams = [self.stream(f'tab-{number}') for number in range(4)]
        for one in streams:
            self.line(one)
        self.assertEqual(self.send('watch', {'tab': 'tab-5'})[1], 'too_many_windows')
        self.line(self.stream('tab-1'))
        self.assertEqual(self.ends(streams[1]), 'replaced')
        self.line(self.stream('tab-5', takeOver=True))
        self.assertEqual(self.ends(streams[0]), 'taken_over')
        self.closes[2]()  # A tab that is closed gives its place back at once, or a reload would fail.
        self.line(self.stream('tab-6'))

    def test_alive_and_silence(self):
        self.begin_page()
        self.server.alive = 0.3
        stream = self.stream()
        self.assertEqual([self.line(stream)['type'] if place else json.loads(self.chunk(stream))['type'] for place in range(3)], ['watch', 'alive', 'alive'])
        self.http('POST', '/fake/silent', {})
        self.server.engine.pretend('out-kitchen', volume=41)
        time.sleep(1)
        self.http('POST', '/fake/end', {'code': 'moved'})  # A silent one can be cut even then.
        self.http('POST', '/fake/disconnect', {})
        with self.assertRaises(ConnectionError):
            while line := self.chunk(stream):  # An `alive` may have been under way.
                self.assertEqual(json.loads(line), {'type': 'alive'})

    def test_the_ends_of_a_stream(self):
        for path, body, code in (('end', {'code': 'moved'}, 'moved'), ('end', {'code': 'taken_over'}, 'taken_over'), ('resync', {}, 'resync_required'),
                                 ('right', {'right': 'view'}, 'right_changed'), ('remove-sessions', {}, 'removed'), ('disconnect', {}, None), ('restart', {}, None)):
            with self.subTest(path=path, code=code):
                self.begin_page(pairing=True)
                self.pair()
                self.line(stream := self.stream())
                self.assertEqual(self.http('POST', f'/fake/{path}', body)[0].status, 200)
                self.assertEqual(self.ends(stream), code)
                self.assertEqual(self.send('session')[1]['paired'], code != 'removed')

    def test_a_lost_answer_and_a_lost_request(self):
        self.begin_page()
        wish = {'op': 'router.apply', 'body': {'changes': [play()], 'requestId': 'req-1', 'engineInstance': self.server.engine.instance, 'ageMs': 0}}
        for what, done in (('request', False), ('answer', True)):
            self.http('POST', '/fake/lose', {'what': what})
            with self.assertRaises((http.client.HTTPException, ConnectionError)):
                self.send('request', wish)
            self.assertEqual(any(one['kind'] == 'player' for one in self.server.engine.state().get('inputs', [])), done)
        again = self.send('request', wish)[1]
        self.assertEqual((again['body']['repeated'], again['change']), (True, self.server.engine.count))

    def test_a_page_has_a_limit_but_not_for_stop(self):
        self.begin_page()
        self.server.times['browser'] = [time.monotonic() + 60] * fake.ASKED
        self.assertEqual(self.ask('state')[1], 'rate_limited')
        self.server.times = {'browser browse': [time.monotonic() + 60] * fake.BROWSED}
        self.assertEqual(self.ask('browse')[1], 'rate_limited')
        self.assertIn('body', self.ask('state')[1])
        self.server.times = {'browser': [time.monotonic() + 60] * fake.ASKED}
        self.assertEqual(self.ask('transport', output='out-kitchen', action='stop')[1], {'body': {'changed': False}})

    def test_a_lost_answer_to_the_code(self):
        self.begin_page(pairing=True)
        body = {'code': self.server.new_code(), 'retryNonce': 'SYNTHETICnonce1234567890123456789012345678A', 'name': 'Synthetic tablet'}
        self.http('POST', '/fake/lose', {'what': 'answer'})
        with self.assertRaises((http.client.HTTPException, ConnectionError)):
            self.send('pair', body)
        response, answer = self.send('pair', body)
        self.assertEqual(answer, {'paired': True, 'right': 'setup'})
        self.page['Cookie'] = response.getheader('Set-Cookie').partition(';')[0]
        self.assertEqual(self.send('session')[0].getheader('Set-Cookie'), response.getheader('Set-Cookie'))
        self.ask('apply', changes=[play()])
        self.assertEqual(self.ask('log')[1]['body']['entries'][0]['clientName'], 'Synthetic tablet')
        code, (session, _) = next(iter(self.server.repeats)), next(iter(self.server.repeats.values()))
        self.server.repeats[code] = session, time.monotonic() - 1
        self.assertEqual(self.send('pair', body)[1], 'code_not_valid')
        late = self.server.new_code()
        self.server.code = self.server.code[0], time.monotonic() - 1
        self.assertEqual(self.send('pair', {**body, 'code': late})[1], 'code_not_valid')
        body['code'] = self.server.new_code()
        self.assertEqual(self.send('pair', {**body, 'code': chr(0xd800)})[1], 'code_not_valid')
        self.http('POST', '/fake/restart', {})
        self.assertEqual(self.send('pair', body)[1], 'code_not_valid')
        self.assertTrue(self.send('session')[1]['paired'])

    def test_a_removal_that_was_not_saved_does_not_survive_a_restart(self):
        self.begin_page(pairing=True)
        self.pair()
        self.http('POST', '/fake/disk', {'works': False})
        self.assertEqual(self.send('leave', {})[1], {'saved': 'not_on_disk'})
        self.assertEqual(self.send('session', {})[1], {'paired': False, 'leaving': True})
        self.http('POST', '/fake/restart', {})
        self.assertEqual(self.send('session', {})[1], {'paired': True, 'right': 'setup'})

    def test_leaving_while_the_disk_does_not_work(self):
        self.begin_page(pairing=True)
        self.pair()
        self.line(stream := self.stream())
        self.http('POST', '/fake/disk', {'works': False})
        for _ in range(2):
            response, answer = self.send('leave')
            self.assertEqual((answer, response.getheader('Set-Cookie')), ({'saved': 'not_on_disk'}, None))
            self.assertEqual(self.send('session')[1], {'paired': False, 'leaving': True})
            self.assertEqual(self.ask('state')[1], 'not_paired')
        self.assertEqual(self.ends(stream), 'removed')
        self.http('POST', '/fake/disk', {'works': True})
        response, answer = self.send('leave')
        self.assertEqual((answer, response.getheader('Set-Cookie').startswith('cassist=;')), ({'saved': 'saved'}, True))
        self.assertEqual(self.send('session')[1], {'paired': False})
        response, answer = self.send('leave')
        self.assertEqual((answer, response.getheader('Set-Cookie').startswith('cassist=;')), ({'changed': False, 'saved': 'saved'}, True))

    def test_a_page_whose_request_was_stuck(self):
        self.begin_page()
        first = self.line(stream := self.stream('a'))['stream']
        self.server.streams()[0].delay.greeted -= 60  # A minute ago.
        self.ask('apply', changes=[play()])
        self.assertEqual(self.send('request', {'op': 'router.transport', 'stream': first, 'sentMs': 59_000, 'body': {'output': 'out-kitchen', 'action': 'pause'}})[0].status, 200)

        def turn(percent, sent, line=first):
            response, answer = self.send('request', {'op': 'router.output', 'stream': line, 'sentMs': sent, 'body': {'id': 'out-kitchen', 'percent': percent}})
            return response.status if response.status == 200 else answer
        self.assertEqual(turn(5, 60_000), 200)
        self.assertEqual(turn(90, 55_000), 'newer_command')
        self.assertEqual(turn(90, 60_100), 200)
        self.assertEqual(turn(95, 60_050), 'newer_command')  # Overtaken in the browser: no delay, but sent before.
        second = self.line(self.stream('a'))['stream']  # The line broke, and the same tab has a new stream.
        self.assertNotEqual(first, second)
        self.assertEqual(turn(95, 60_200), 'not_received')
        self.assertEqual(turn(3, 60_200), 200)  # What makes it quieter is always done.
        self.assertEqual(turn(40, 10, second), 200)
        self.assertEqual(self.send('request', {'op': 'router.state', 'stream': first, 'sentMs': 1, 'body': {}})[0].status, 200)
        stream.close()

    def test_nothing_plays_after_a_stop_that_names_no_stream(self):
        self.begin_page()
        old, other = self.stream('a'), self.stream('b')
        first, second = self.line(old)['stream'], self.line(other)['stream']
        self.ask('apply', changes=[play()])
        send = lambda action, **more: self.send('request', {'op': 'router.transport', 'body': {'input': 'in-1', 'action': action}, **more})
        self.assertEqual(send('stop')[0].status, 200)  # After a sleep the page trusts its clock no more.
        for stream in (first, second):
            self.assertEqual(send('play', stream=stream, sentMs=1)[1], 'not_received')
        self.assertEqual((self.ends(old), self.ends(other)), ('resync_required', 'resync_required'))
        new = self.line(self.stream('a'))['stream']
        self.assertEqual(send('play', stream=new, sentMs=1)[0].status, 200)
        self.assertEqual(send('stop', stream=new, sentMs=2)[0].status, 200)
        self.assertEqual(len(self.server.streams()), 1)
        engine = {'engineInstance': self.server.engine.instance}
        for more in ({'requestId': 'r2', **engine, 'ask': True, 'ageMs': 1000}, {'requestId': 'r3', 'engineInstance': 'another'}, {'requestId': 'r2', **engine, 'ageMs': 2000}):
            self.send('request', {'op': 'router.transport', 'body': {'input': 'in-1', 'action': 'stop', **more}})
            self.assertEqual(len(self.server.streams()), 0 if more.get('ageMs') == 2000 else 1, more)  # Whoever only asks ends nothing, but the Stop after the question does.
        self.line(self.stream('a'))
        self.assertTrue(self.send('request', {'op': 'router.transport', 'body': {'input': 'in-1', 'action': 'stop', 'requestId': 'r2', **engine}})[1]['body']['repeated'])
        self.assertEqual(len(self.server.streams()), 1)  # Nor does a repeated one.
        self.send('request', {'op': 'router.apply', 'body': {'changes': [{'kind': 'transport', 'input': 'in-1', 'action': 'stop'}]}})
        self.assertEqual(len(self.server.streams()), 0)

    def test_a_stop_that_overtakes_a_play_without_a_stream(self):
        self.begin_page()
        self.ask('apply', changes=[play()])
        send = lambda action, **more: self.send('request', {'op': 'router.transport', 'body': {'input': 'in-1', 'action': action}, **more})
        self.assertEqual(send('stop')[0].status, 200)
        self.assertEqual(send('play')[1], 'not_received')  # Sent before or after the Stop? In doubt it is silent.
        self.assertEqual(send('stop')[0].status, 200)
        stream = self.line(self.stream('a'))['stream']
        self.assertEqual(send('play', stream=stream, sentMs=1)[0].status, 200)  # With a stream it is clear.
        self.assertEqual(send('stop', stream=stream, sentMs=2)[0].status, 200)
        self.assertEqual(send('play')[1], 'not_received')  # Stuck since before the stream began: also after a Stop with a stream.
        self.assertEqual(self.send('request', {'op': 'router.apply', 'body': {'changes': [play()], 'check': True}})[0].status, 200)
        self.assertEqual(send('pause')[0].status, 200)
        self.server.stopped['browser'] -= 10
        self.assertEqual(send('play')[0].status, 200)
        self.line(self.stream('a'))
        self.assertEqual(self.send('request', {'op': 'router.transport', 'body': {'input': 'nobody', 'action': 'stop'}})[1], 'not_found')
        self.assertEqual(len(self.server.streams()), 1)
        self.assertEqual(send('play')[0].status, 200)  # Nor does a Stop that was refused.

    def test_a_pause_counts_like_a_stop(self):
        for named in (True, False):
            self.begin_page()
            self.ask('apply', changes=[play()])
            send = lambda action, **more: self.send('request', {'op': 'router.transport', 'body': {'input': 'in-1', 'action': action}, **more})
            stream = self.line(self.stream('a'))['stream']
            self.assertEqual(send('pause', **({'stream': stream, 'sentMs': 1} if named else {}))[0].status, 200)
            self.assertEqual(len(self.server.streams()), 1 if named else 0)
            for action in ('play', 'resume'):
                self.assertEqual(send(action)[1], 'not_received')  # Stuck since before, or a later wish? In doubt it is silent.
            self.assertEqual(self.server.engine.state()['inputs'][-1]['state'], 'paused')
            stream = stream if named else self.line(self.stream('a'))['stream']
            self.assertEqual(send('resume', stream=stream, sentMs=2)[0].status, 200)  # With a stream it is clear.

    def test_a_pause_that_is_refused_begins_nothing(self):
        self.begin_page()
        self.ask('apply', changes=[play('out-garden'), {'kind': 'route', 'from': 'in-studio', 'to': 'out-kitchen'}])
        self.line(self.stream('a'))
        self.assertEqual(self.send('request', {'op': 'router.transport', 'body': {'output': 'out-kitchen', 'action': 'pause'}})[1], 'unsupported')
        self.assertEqual(len(self.server.streams()), 1)
        self.assertEqual(self.send('request', {'op': 'router.transport', 'body': {'input': 'in-1', 'action': 'play'}})[0].status, 200)

    def test_a_play_that_was_stuck_before_the_stream_began(self):
        self.begin_page()
        self.ask('apply', changes=[play()])
        send = lambda action, **more: self.send('request', {'op': 'router.transport', 'body': {'input': 'in-1', 'action': action}, **more})
        stream = self.line(self.stream('a'))['stream']
        self.assertEqual(send('stop', stream=stream, sentMs=1)[0].status, 200)
        self.assertEqual(send('play')[1], 'not_received')
        self.assertEqual(self.server.engine.state()['inputs'][-1]['state'], 'stopped')
        self.assertEqual(len(self.server.streams()), 1)  # A Stop with its stream ends none.

    def test_the_stream_of_another_browser_says_nothing(self):
        self.begin_page(pairing=True)
        self.pair()
        other = self.line(self.stream('a'))['stream']
        self.page = {**self.page}
        del self.page['Cookie']
        self.pair()
        mine = self.line(self.stream('b'))['stream']
        louder = lambda line: self.send('request', {'op': 'router.output', 'stream': line, 'sentMs': 1, 'body': {'id': 'out-kitchen', 'percent': 90}})
        self.assertEqual(louder(other)[1], 'not_received')
        self.assertEqual(louder(mine)[0].status, 200)

    def test_a_lost_answer_is_found_without_a_try_left(self):
        self.begin_page(pairing=True)
        body, _ = self.pair()
        paired = dict(self.page)
        del self.page['Cookie']
        wrong = {**body, 'code': 'AAAA-AAAA'}
        said = [self.send('pair', wrong)[1] for _ in range(fake.CODE_TRIES + 1)]
        self.assertEqual((said[0], said[-1]), ('code_not_valid', 'rate_limited'))
        response, answer = self.send('pair', body)
        self.assertEqual(answer, {'paired': True, 'right': 'setup'})
        self.assertEqual(response.getheader('Set-Cookie').partition(';')[0], paired['Cookie'])
        self.assertEqual(self.send('pair', {**body, 'retryNonce': 'A' * 43})[1], 'rate_limited')

    def test_pairing_again_ends_the_old_pairing(self):
        self.begin_page(pairing=True)
        self.pair()
        old = self.page['Cookie']
        self.line(stream := self.stream())
        self.pair()
        self.assertEqual(self.ends(stream), 'removed')
        self.assertEqual(self.send('session', {}, {**self.page, 'Cookie': old})[1], {'paired': False})

    def test_removed_while_its_request_was_under_way(self):
        self.begin_page(pairing=True)
        self.pair()
        for name, body in (('request', {'op': 'router.apply', 'body': {'changes': [play()]}}), ('watch', {'tab': 'a'})):
            with mock.patch.object(fake.Handler, 'browser', side_effect=['browser-1', None]):
                self.assertEqual(self.send(name, body)[1], 'not_paired')
        self.assertEqual((self.server.engine.count, self.server.streams()), (1, []))

    def test_the_streams_of_another_browser_do_not_count(self):
        self.begin_page(pairing=True)
        first = {'Origin': self.page['Origin']}
        self.pair()
        for number in range(4):
            self.line(self.stream(f'tab-{number}'))
        self.page = first
        self.pair()
        self.line(self.stream('tab-0'))
        self.assertEqual(len(self.server.streams()), 5)

    def test_a_split_message_is_finished_before_the_end(self):
        real = fake.Stream.next

        def first_then_end(stream):
            message = real(stream)
            stream.end('replaced')
            return message
        self.begin_page(home='crowded')
        with mock.patch.object(fake.Stream, 'next', first_then_end):
            stream = self.stream()
            lines = [self.line(stream)]
            while lines[-1]:
                lines.append(self.line(stream))
        self.assertEqual([one.get('more', False) for one in lines[:-2]], [True] * (len(lines) - 3) + [False])
        self.assertEqual(lines[-2]['code'], 'replaced')

    def test_after_a_restart_the_numbers_begin_again(self):
        self.begin_page()
        self.assertGreater(self.ask('apply', changes=[play()])[1]['change'], 1)
        self.http('POST', '/fake/restart', {})
        self.assertEqual(self.line(self.stream())['change'], 0)
        self.assertEqual(self.ask('output', id='out-kitchen', percent=41)[1]['change'], 1)

    def test_a_page_from_a_development_server(self):
        self.begin_page(origins=['http://127.0.0.1:5173'])
        self.page = {'Origin': 'http://127.0.0.1:5173'}
        for answer in (self.stream(), self.send('session')[0]):
            self.assertEqual((answer.getheader('Access-Control-Allow-Origin'), answer.getheader('Access-Control-Allow-Credentials')), ('http://127.0.0.1:5173', 'true'))

    def test_a_body_has_one_length(self):
        port = self.begin()
        for more in ('Content-Length: 2\r\nContent-Length: 2', 'Content-Length: 2\r\nTransfer-Encoding: chunked', 'Transfer-Encoding: chunked'):
            with socket.create_connection(('127.0.0.1', port), timeout=5) as line:
                line.sendall(f'POST /v1/browser/session HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n{more}\r\n\r\n{{}}'.encode())
                self.assertTrue(line.makefile('rb').readline().startswith(b'HTTP/1.1 400'), more)

    def test_the_setup_of_cassist_is_not_there(self):
        self.begin_page()
        self.assertEqual(self.ask('pairings')[1], 'unsupported_operation')

    def test_another_name_for_this_address_is_refused(self):
        port = self.begin()
        headers = {'Host': f'evil.example.invalid:{port}', 'Origin': f'http://evil.example.invalid:{port}'}
        self.assertEqual(self.http('POST', '/v1/router/apply', {'changes': [play()]}, headers)[0].status, 403)

    def test_commands_of_one_connection_keep_their_order(self):
        """The first one takes its time, and the second is there already."""
        self.begin()
        client, real = self.connect(), fake.call

        def call(engine, operation, body, *more, **others):
            if operation == 'output' and body['percent'] == 90:
                engine.lock.wait(0.3)  # Lets others in.
            return real(engine, operation, body, *more, **others)
        with mock.patch.object(fake, 'call', call):
            for percent in (90, 10):
                client.request('output', {'id': 'out-kitchen', 'percent': percent})
            self.assertEqual([client.read()['type'] for _ in range(2)], ['result', 'result'])
        self.assertEqual(self.server.engine.data['outputs']['out-kitchen']['volume'], 10)

    def test_a_command_that_was_stuck(self):
        self.begin()
        client = self.connect()
        ids = {'engineInstance': self.server.engine.instance, 'ageMs': 0}
        time.sleep(0.1)
        for number, (percent, sent, code) in enumerate(((5, 60_000, None), (90, 55_000, 'newer_command'), (80, 60_000, None)), 1):
            client.send({'type': 'request', 'id': number, 'op': 'router.output', 'sentMs': sent, 'body': {'id': 'out-kitchen', 'percent': percent, 'requestId': f'r{number}', **ids}})
            self.assertEqual(client.read().get('error', {}).get('code'), code)

    def test_a_wrong_message_ends_the_connection(self):
        self.begin()
        good = {'type': 'request', 'id': 1, 'op': 'router.state', 'body': {}}
        client = self.connect()
        for id, (bad, code) in enumerate((({**good, 'extra': 1}, 'unknown_field'), ({**good, 'timeoutMs': 0}, 'invalid_request'), ({'type': 'request', 'op': 'router.state'}, 'invalid_request')), 1):
            client.send({**bad, 'id': id})
            answer = client.read()
            self.assertEqual((answer['id'], answer['error']['code']), (id, code))
        client.send({**good, 'id': 4})
        self.assertIn('outputs', client.read()['body'])
        for bad in ({**good, 'id': 0}, {**good, 'id': 'x'}, {'type': 'watchAck'}, {'type': 'watchAck', 'sequence': 1, 'x': 1}, {'type': 'later'}):
            client = self.connect()
            client.send(bad)
            with self.assertRaises((EOFError, OSError, AssertionError), msg=bad):
                client.read()
        client = self.connect()
        for id, op in enumerate(('state', 'localplayer.watch', 'router.later'), 1):
            client.send({**good, 'id': id, 'op': op})
            self.assertEqual(client.read()['error']['code'], 'unsupported_operation')

    def test_a_long_message_is_named(self):
        self.begin()
        client = self.connect()
        client.send({'type': 'request', 'id': 1, 'op': 'router.apply', 'body': {'changes': [], 'x': 'x' * 9000}})
        self.assertEqual(client.file.read(4), b'\x88\x02' + struct.pack('!H', 1009))

    @unittest.skipUnless(shutil.which('openssl'), 'needs openssl')
    def test_a_silent_connection_holds_up_nobody(self):
        with tempfile.TemporaryDirectory() as folder:
            pem = Path(folder) / 'synthetic.pem'
            subprocess.run(['openssl', 'req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1', '-nodes', '-days', '2', '-subj', '/CN=synthetic',
                            '-addext', 'subjectAltName=IP:127.0.0.1', '-keyout', folder + '/key', '-out', folder + '/cert'], check=True, capture_output=True)
            pem.write_text((Path(folder) / 'cert').read_text() + (Path(folder) / 'key').read_text())
            port = self.begin(certificate=str(pem))
            silent = socket.create_connection(('127.0.0.1', port), timeout=5)
            self.addCleanup(silent.close)
            context = ssl.create_default_context(cafile=str(pem))
            connection = http.client.HTTPSConnection('127.0.0.1', port, timeout=5, context=context)
            self.addCleanup(connection.close)
            connection.request('GET', '/v1/router/state')
            self.assertEqual(connection.getresponse().status, 200)

    def test_hidden_files_stay_hidden(self):
        with tempfile.TemporaryDirectory() as folder:
            for name in ('index.html', '.env', '.git/config'):
                (Path(folder) / name).parent.mkdir(exist_ok=True)
                (Path(folder) / name).write_text('{}')
            self.begin(page=folder)
            for path, status in (('/', 200), ('/.env', 404), ('/.git/config', 404)):
                self.assertEqual(self.http('GET', path)[0].status, status, path)
            self.assertEqual(self.http('GET', '/', headers={'Sec-Fetch-Site': 'cross-site'})[0].status, 404)
            page = self.http('GET', '/')[0]
            self.assertIn("default-src 'none'; script-src 'self'", page.getheader('Content-Security-Policy'))
            self.assertEqual(page.getheader('Connection'), 'close')

    def test_a_refusal_for_now_says_when_to_come_again(self):
        self.begin()
        for code in ('rate_limited', 'unavailable'):
            self.http('POST', '/fake/fail', {'code': code})
            self.assertEqual(self.http('GET', '/v1/router/state')[0].getheader('Retry-After'), '1')
        self.assertEqual(self.http('POST', '/fake/pretend', {'id': 'out-kitchen', 'volume': 'loud'})[0].status, 400)

    def test_state_comes_in_pages(self):
        self.begin('crowded')
        seen, query = set(), ''
        while True:
            response, page = self.http('GET', f'/v1/router/state{query}')
            self.assertLess(int(response.getheader('Content-Length')), 64 * 1024)
            seen |= {one['id'] for one in page.get('outputs', [])}
            if not page.get('nextCursor'):
                break
            query = f"?cursor={page['nextCursor']}"
        self.assertEqual(len(seen), 200)
        self.assertEqual(self.http('GET', '/v1/router/state?cursor=old.1')[1]['error']['code'], 'cursor_expired')


if __name__ == '__main__':
    unittest.main()
