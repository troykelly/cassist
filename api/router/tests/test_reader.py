# SPDX-License-Identifier: Apache-2.0
"""Small messages: the reference reader, the shared sequences, and a made-up engine that sends only what changed."""
import copy
import json
import random
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).parents[1]
sys.path.insert(0, str(ROOT))
import reader  # noqa: E402

EXAMPLES = json.loads((ROOT / 'examples.json').read_text())


def size(message):
    return len(json.dumps(message, separators=(',', ':'), ensure_ascii=False).encode())


def small(kind, entry):
    """A whole entry as an engine sends it: without what is usual."""
    kept = {name: value for name, value in entry.items() if name not in reader.USUAL[kind] or value != reader.USUAL[kind][name]}
    if kept.get('player'):
        kept['player'] = {name: value for name, value in kept['player'].items() if value is not None}
    return {**kept, 'whole': True}


class Engine:
    """Holds the truth, and follows the text. Of a client it knows nothing but the count in its `at`."""

    def __init__(self, seed, lists=reader.LISTS):
        self.random, self.count, self.number, self.lists = random.Random(seed), 0, 0, lists
        self.now, self.changed_at, self.gone = {kind: {} for kind in reader.LISTS}, {}, []

    def put(self, kind, id):
        entry = {'id': id, 'name': f'Synthetic {id}', 'revision': 'r0', **({'state': 'stopped'} if kind != 'groups' else {}), 'health': {'state': 'ok'}}
        if kind == 'inputs':
            entry['player'] = {'modes': {'repeat': 'off'}}
        self.now[kind][id] = reader.whole(kind, entry)

    def turn(self):
        """One change by somebody."""
        kind = self.random.choice(reader.LISTS)
        known, choice = list(self.now[kind]), self.random.random()
        if not known or choice < .15:
            again = [id for _, where, id in self.gone if where == kind and id not in self.now[kind]]
            self.number += 1
            self.put(kind, self.random.choice(again) if again and choice < .1 else f'{kind[0]}{self.number}')
            return
        entry = self.now[kind][self.random.choice(known)]
        if choice < .25:
            del self.now[kind][entry['id']]
        elif kind == 'outputs':
            entry.update(self.random.choice(({'volume': self.random.randrange(101)}, {'volume': None}, {'reason': None}, {'reason': 'other_app'}, {'sync': 'joining', 'syncInSeconds': 9}, {'sync': 'in_sync', 'syncInSeconds': None}, {'stillHeard': {'ms': None}}, {'stillHeard': {'ms': 4000}}, {'stillHeard': None},
                                             {'health': {'state': 'gaps', 'forMs': 1, 'message': 'x'}}, {'health': {'state': 'ok', 'forMs': None, 'message': None}})))
        elif kind == 'routes':
            entry.update(self.random.choice(({'mute': True}, {'mute': False}, {'gain': self.random.randrange(-900, 121)}, {'fade': None}, {'fade': {'to': None, 'leftMs': 5, 'curve': 'linear'}})), revision=f'r{self.random.random()}')
        elif kind == 'inputs':
            part = self.random.choice(({'track': None}, {'track': {'trackInstance': self.number, 'title': 'x', 'partOf': None, 'positionMs': 0, 'sampleAgeMs': 0, 'durationMs': None, 'skip': 'track', 'skipSeconds': 30, 'keepsPlace': False, 'canGoBack': False, 'placeBefore': None}}, {'tags': None},
                                       {'tags': {'title': 'y', 'artist': None, 'album': None}}, {'queue': {'position': 1, 'length': 2, 'truncated': False, 'item': None, 'revision': None}}, {'queue': {'position': 1, 'length': 2, 'truncated': False, 'item': 'i1', 'revision': 'q1'}}, {'sleep': None}, {'sleep': {'leftMs': 60000}}, {'preparing': {'id': 'b', 'title': 'z', 'state': 'copying', 'percent': None, 'error': None, 'heldBy': None}},
                                       {'preparing': {'id': 'b', 'title': 'z', 'state': 'failed', 'percent': None, 'error': 'source_no_space', 'heldBy': [{'input': 'i1', 'title': 'x'}]}}))
            entry['player'] = {**entry['player'], **part}
            state = self.random.choice(('playing', 'paused', 'waiting', 'starting'))
            waits, soon = self.random.choice(((None, 700), (['o1'], None), (['o1', 'o2'], None))) if state == 'starting' else (None, None)
            entry.update(waitsFor=waits, startsInMs=soon)
            entry.update(state=state, forMs=self.random.choice((None, 7)) if state != entry['state'] else entry['forMs'], can=self.random.choice(([], ['play'])))
        else:
            entry.update(name=f'Synthetic {self.random.randrange(9)}', revision=f'r{self.random.random()}')

    def step(self, turns=1):
        """What happens within 100 ms: one event, in one or two parts, or None if nothing that this client sees has changed."""
        before, start = copy.deepcopy(self.now), self.count
        for _ in range(turns):
            self.turn()
        changed, removed = {}, {}
        for kind in self.lists:
            entries = []
            for id, entry in self.now[kind].items():
                old = before[kind].get(id)
                if old is None:
                    entries.append(small(kind, entry))
                elif old != entry:
                    change = {name: value for name, value in entry.items() if old[name] != value}
                    if change.get('player') is not None:
                        change['player'] = {name: value for name, value in entry['player'].items() if old['player'][name] != value}
                    for age, names in (('forMs', ('state', 'reason')), ('waitsFor', ('state',)), ('startsInMs', ('state',)), ('syncInSeconds', ('sync',))):
                        if age in entry and entry[age] is not None and set(names) & set(change):
                            change[age] = entry[age]
                        elif change.get(age, 0) is None and set(names) & set(change):
                            del change[age]  # Left out: then it is null.
                    entries.append({'id': id, **change})
            gone = [id for id in before[kind] if id not in self.now[kind]]
            if entries:
                changed[kind] = entries
            if gone:
                removed[kind] = gone
        if not changed and not removed:
            return []
        self.count += 1
        for kind, entries in changed.items():
            for entry in entries:
                self.changed_at[kind, entry['id']] = self.count
        self.gone += [(self.count, kind, id) for kind, ids in removed.items() for id in ids]
        parts = [{**({'changed': {kind: entries}} if entries else {})} for kind, entries in changed.items()] if self.random.random() < .4 else [{'changed': changed} if changed else {}]
        parts = parts or [{}]
        if removed:
            parts[0]['removed'] = removed
        return copy.deepcopy([{'from': str(self.count if place else start), 'at': str(self.count), **part, **({'more': True} if place < len(parts) - 1 else {})} for place, part in enumerate(parts)])

    def since(self, at, keeps=1000):
        """The answer of `watch`. Everything, if the list of removed ids does not reach back."""
        gone = self.gone[-keeps:]
        reaches = at is not None and (len(gone) == len(self.gone) or gone and gone[0][0] <= int(at))
        body = {'engineInstance': 'engine-1', 'sequence': 0, 'at': str(self.count)}
        changed = {kind: [small(kind, entry) for id, entry in self.now[kind].items() if not reaches or self.changed_at[kind, id] > int(at)] for kind in self.lists}
        if changed := {kind: entries for kind, entries in changed.items() if entries}:
            body['changed'] = changed
        if reaches:
            body.update({'from': at, 'resumed': True})
            removed = {}
            for count, kind, id in gone:
                if count > int(at) and id not in self.now[kind] and id not in removed.get(kind, []):
                    removed.setdefault(kind, []).append(id)
            if removed:
                body['removed'] = removed
        return copy.deepcopy(body)

    def truth(self):
        return {kind: self.now[kind] if kind in self.lists else {} for kind in reader.LISTS}


class Small(unittest.TestCase):
    def test_the_shared_sequences(self):
        for case in EXAMPLES['sequences']:
            with self.subTest(case['note']):
                client = reader.Reader()
                for step in case['steps']:
                    before = copy.deepcopy(client.lists)
                    if step.get('again'):
                        with self.assertRaises(reader.Again):
                            client.take(step['take'])
                        self.assertEqual(client.lists, before)
                    elif 'begin' in step:
                        client.begin(step['begin'])
                    else:
                        client.take(step['take'])
                then = {'at': client.at, 'safe': client.safe, **{kind: list(known.values()) for kind, known in client.lists.items() if known}}
                self.assertEqual(then, case['then'])

    def test_output_health_fault_and_recovery_leave_peer_unchanged(self):
        client = reader.Reader()
        client.begin({'engineInstance': 'engine-1', 'at': 'a0', 'sequence': 0, 'changed': {'outputs': [
            {'id': 'out-cast', 'name': 'Synthetic speaker', 'kind': 'cast_device',
             'revision': 'cast-0', 'whole': True, 'health': {'state': 'ok'}},
            {'id': 'out-multicast', 'name': 'Synthetic multicast', 'kind': 'aes67',
             'revision': 'multicast-0', 'whole': True, 'health': {'state': 'unknown'}},
        ]}})
        outputs = client.lists['outputs']
        peer = copy.deepcopy(outputs['out-multicast'])
        fault = {'state': 'unreachable', 'forMs': 8000, 'message': 'Check the power and network connection.'}
        for sequence, report, expected in (
            (1, fault, fault),
            (2, {'state': 'ok'}, {'state': 'ok', 'forMs': None, 'message': None}),
        ):
            with self.subTest(state=report['state']):
                client.take({'from': f'a{sequence - 1}', 'at': f'a{sequence}', 'sequence': sequence,
                             'changed': {'outputs': [{'id': 'out-cast', 'revision': f'cast-{sequence}',
                                                      'health': report}]}})
                outputs = client.lists['outputs']
                self.assertEqual(outputs['out-cast']['health'], expected)
                self.assertEqual(outputs['out-multicast'], peer)
                self.assertEqual(outputs['out-multicast']['health']['state'], 'unknown')

    def test_changes_step_by_step_are_the_whole_state(self):
        """Also with lost messages, a connection that ends between two parts, a message that comes twice or late, and clients that were away."""
        seen = dict.fromkeys(('begun', 'resumed', 'everything', 'torn', 'late', 'middle'), 0)
        for seed in range(80):
            engine = Engine(seed, reader.LISTS if seed % 3 else ('outputs', 'groups'))
            dice, clients = engine.random, [reader.Reader() for _ in range(3)]
            for client in clients:
                client.begin(engine.since(None))
            away, old, number = [0, 0, 0], None, [0, 0, 0]
            for _ in range(120):
                parts = engine.step(dice.choice((1, 1, 1, 5)))
                for place, client in enumerate(clients):
                    if not parts:
                        continue
                    if not away[place] and dice.random() < .1:
                        away[place] = dice.choice((1, 1, 25))
                    if away[place]:
                        away[place] -= 1
                        continue
                    if old and old['from'] != client.at and dice.random() < .1:  # An older message comes once more.
                        before, at = copy.deepcopy(client.lists), client.at
                        with self.assertRaises(reader.Again):
                            client.take(old)
                        self.assertEqual((client.lists, client.at), (before, at))
                        seen['late'] += 1
                    broken = len(parts) > 1 and dice.random() < .3
                    middle = len(parts) > 2 and not broken and dice.random() < .3  # One part in the middle is missing.
                    try:
                        for count, part in enumerate(parts[:1] if broken else parts, 1):
                            if not (middle and count == 2):
                                client.take({'sequence': number[place] + count, **part})
                        self.assertFalse(middle)
                        number[place] += len(parts)
                        if broken:
                            seen['torn'] += 1
                            raise reader.Again
                    except reader.Again:
                        seen['begun'] += 1
                        seen['middle'] += middle
                        number[place] = 0
                        answer = engine.since(client.safe, dice.choice((1000, 1)))
                        seen['resumed' if 'resumed' in answer else 'everything'] += 1
                        client.begin(answer)
                    self.assertEqual((client.lists, client.at, client.safe), (engine.truth(), str(engine.count), str(engine.count)), seed)
                if parts and len(parts) == 1:
                    old = parts[0]
        self.assertGreater(min(seen.values()), 50, seen)

    def test_pages_of_state(self):
        engine, client = Engine(5), reader.Reader()
        for _ in range(60):
            engine.step()
        entries = [(kind, {name: value for name, value in small(kind, entry).items() if name != 'whole'}) for kind in reader.LISTS for entry in engine.now[kind].values()]
        for place in range(0, len(entries), 4):
            page = {'at': str(engine.count), **({'nextCursor': 'p'} if place + 4 < len(entries) else {})}
            for kind, entry in entries[place:place + 4]:
                page.setdefault(kind, []).append(entry)
            self.assertIsNone(client.safe)
            client.state(page)
        self.assertEqual((client.lists, client.at, client.safe), (engine.now, str(engine.count), str(engine.count)))
        client.take(engine.step(9)[0])

    def test_what_is_usual_inside_an_object(self):
        """What may be left out of an object inside an entry has a usual value, as the description says."""
        defs = json.loads((ROOT / 'operations.json').read_text())['defs']
        for name, usual in reader.INSIDE.items():
            part = defs['fading' if name == 'fade' else name]
            part = next((one for one in part.get('anyOf', []) if one.get('type') == 'object'), part)
            self.assertEqual(set(part['properties']) - set(part['required']), set(usual), name)
            for field, value in usual.items():
                inner = part['properties'][field]
                expected = {'track.skip': 'track', 'track.skipSeconds': 30}.get(f'{name}.{field}', None if 'anyOf' in inner or 'anyOf' in defs.get(inner.get('$ref', '')[7:], {}) else {'boolean': False, 'integer': 0}.get(inner.get('type')))
                self.assertEqual((type(value), value), (type(expected), expected), f'{name}.{field}')

    def test_two_clients_drag_the_same_slider(self):
        for seed in range(40):
            engine = Engine(seed)
            engine.put('outputs', 'o1')
            engine.changed_at['outputs', 'o1'] = 0
            clients = [reader.Reader(), reader.Reader()]
            for client in clients:
                client.begin(engine.since(None))
            waiting = [value + 50 * who for value in range(20) for who in (0, 1)]
            engine.random.shuffle(waiting)  # Late.
            for value in waiting:
                if engine.random.random() < .2 or engine.now['outputs']['o1']['volume'] == value:
                    continue  # Lost, or nothing new.
                engine.now['outputs']['o1']['volume'] = value
                engine.count += 1
                engine.changed_at['outputs', 'o1'] = engine.count
                for client in clients:
                    if engine.random.random() < .9:
                        try:
                            client.take({'from': str(engine.count - 1), 'at': str(engine.count), 'changed': {'outputs': [{'id': 'o1', 'volume': value}]}})
                        except reader.Again:
                            client.begin(engine.since(client.safe))
            for client in clients:
                client.begin(engine.since(client.safe))
                self.assertEqual(client.lists, engine.now)

    def test_the_usual_values_are_those_of_the_description(self):
        """What may be left out has a usual value, and what is always sent has none."""
        defs = json.loads((ROOT / 'operations.json').read_text())['defs']
        for kind, name in zip(reader.LISTS, ('input', 'bus', 'output', 'group', 'route')):
            optional = set(defs[name]['properties']) - set(defs[name]['required']) - {'whole'}
            self.assertEqual(set(reader.USUAL[kind]) - set(defs[name]['required']), optional, name)
            for field, value in reader.USUAL[kind].items():
                expected = {'media': ['audio'], 'channels': 2, 'available': True}.get(field)
                if expected is None:
                    part = defs[name]['properties'][field]
                    part = defs[part['$ref'][7:]] if '$ref' in part else part
                    expected = None if 'anyOf' in part else {'boolean': False, 'array': [], 'integer': 0}[part['type']]
                self.assertEqual((type(value), value), (type(expected), expected), f'{name}.{field}')
        self.assertEqual(set(reader.PLAYER) | {'modes'}, set(defs['player']['properties']))

    def test_a_message_that_does_not_fit_changes_nothing(self):
        client = reader.Reader()
        client.begin({'at': '1', 'changed': {'outputs': [{'id': 'o1', 'whole': True, 'volume': 1, 'health': {'state': 'ok'}}]}})
        with self.assertRaises(reader.Again):
            client.take({'from': '1', 'at': '2', 'changed': {'outputs': [{'id': 'o1', 'volume': 9}, {'id': 'o2', 'volume': 9}]}})
        self.assertEqual((client.at, client.lists['outputs']['o1']['volume']), ('1', 1))

    def test_only_a_first_answer_may_have_no_from(self):
        for body in ({'at': '2', 'changed': {'outputs': [{'id': 'o1', 'whole': True, 'health': {'state': 'ok'}}]}}, {'at': '2', 'removed': {'outputs': ['o1']}}, {'at': '2'}, {'at': '1', 'resync': True}):
            client = reader.Reader()
            client.begin({'at': '1'})
            with self.assertRaises(reader.Again):
                client.take(body)
            client.take({'at': '1'})  # An answer of `changes` without news.
            self.assertEqual((client.at, client.safe), ('1', '1'))

    def test_messages_stay_small(self):
        def find(operation, side, note):
            return next(case['body'] for case in EXAMPLES[operation][side]['valid'] if case['note'] == note)
        for limit, message in ((125, find('watch', 'event', 'Somebody turned a volume')), (16, find('changes', 'answer', 'No news')),
                               (115, find('messages', 'request', 'A step of a slider, which also confirms')), (40, find('messages', 'watchAck', 'The first part was read'))):
            self.assertLessEqual(size(message), limit, message)


if __name__ == '__main__':
    unittest.main()
