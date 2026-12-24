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
    """Holds the truth, one count, and in each entry the count of its last change. Nothing about its clients."""

    def __init__(self, seed):
        self.random, self.count, self.number = random.Random(seed), 0, 0
        self.now, self.changed_at, self.gone = {kind: {} for kind in reader.LISTS}, {}, []

    def add(self, kind):
        self.number += 1
        id = f'{kind[0]}{self.number}'
        entry = {'id': id, 'name': f'Synthetic {id}', **({'state': 'stopped'} if kind in ('inputs', 'routes') else {}), 'health': {'state': 'ok'}}
        if kind == 'inputs':
            entry['player'] = {'modes': {'repeat': 'off'}}
        self.now[kind][id] = reader.whole(kind, entry)
        return kind, id

    def turn(self):
        """One change by somebody. Returns the entries before it."""
        before = copy.deepcopy(self.now)
        kind = self.random.choice(('inputs', 'outputs', 'routes'))
        known = list(self.now[kind])
        choice = self.random.random()
        if not known or choice < .15:
            self.add(kind)
        elif choice < .25:
            del self.now[kind][self.random.choice(known)]
        else:
            entry = self.now[kind][self.random.choice(known)]
            if kind == 'outputs':
                entry.update(self.random.choice(({'volume': self.random.randrange(101)}, {'volume': None}, {'reason': None}, {'reason': 'other_app'}, {'health': {'state': 'gaps', 'forMs': 1, 'message': None}})))
            elif kind == 'routes':
                entry.update(self.random.choice(({'mute': True}, {'mute': False}, {'gain': self.random.randrange(-900, 121)}, {'gain': 0})))
            else:
                part = self.random.choice(({'track': None}, {'track': {'trackInstance': self.number, 'title': 'x', 'positionMs': 0, 'sampleAgeMs': 0, 'durationMs': None}}, {'tags': None},
                                           {'tags': {'title': 'y', 'artist': None, 'album': None}}))
                entry['player'] = {**entry['player'], **part}
        return before

    def step(self, turns=1):
        """What happens within 100 ms goes into one event, and nothing for a change that was taken back."""
        before, start = copy.deepcopy(self.now), self.count
        for _ in range(turns):
            self.turn()
        event = {'changed': {}, 'removed': {}}
        for kind in reader.LISTS:
            entries = []
            for id, entry in self.now[kind].items():
                old = before[kind].get(id)
                if old is None:
                    entries.append(small(kind, entry))
                elif old != entry:
                    change = {name: value for name, value in entry.items() if old[name] != value}
                    if change.get('player') is not None:
                        change['player'] = {name: value for name, value in entry['player'].items() if old['player'][name] != value}
                    entries.append({'id': id, **change})
            gone = [id for id in before[kind] if id not in self.now[kind]]
            if entries:
                event['changed'][kind] = entries
            if gone:
                event['removed'][kind] = gone
        event = {name: value for name, value in event.items() if value}
        if not event:
            return None
        self.count += 1
        for kind, entries in event.get('changed', {}).items():
            for entry in entries:
                self.changed_at[kind, entry['id']] = self.count
        self.gone += [(self.count, kind, id) for kind, ids in event.get('removed', {}).items() for id in ids]
        return copy.deepcopy({'from': str(start), 'at': str(self.count), **event})

    def since(self, at, keeps=1000):
        """For a client that comes back or was slow. Everything, if the list of removed ids does not reach back."""
        gone = self.gone[-keeps:]
        reaches = at is not None and (len(gone) == len(self.gone) or gone and gone[0][0] <= int(at))
        body = {'engineInstance': 'engine-1', 'sequence': 0, 'at': str(self.count)}
        changed = {kind: [small(kind, entry) for id, entry in entries.items() if not reaches or self.changed_at[kind, id] > int(at)] for kind, entries in self.now.items()}
        if changed := {kind: entries for kind, entries in changed.items() if entries}:
            body['changed'] = changed
        if reaches:
            body['resumed'] = True
            removed = {}
            for count, kind, id in gone:
                if count > int(at):
                    removed.setdefault(kind, []).append(id)
            if removed:
                body['removed'] = removed
        return copy.deepcopy(body)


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
                then = {'at': client.at, **{kind: list(known.values()) for kind, known in client.lists.items() if known}}
                self.assertEqual(then, case['then'])

    def test_changes_step_by_step_are_the_whole_state(self):
        """Also with lost messages, slow clients, and clients that go away and come back."""
        begun = resumed = everything = 0
        for seed in range(60):
            engine, clients = Engine(seed), [reader.Reader() for _ in range(3)]
            for client in clients:
                client.begin(engine.since(None))
            away = [0, 0, 0]
            for _ in range(120):
                event = engine.step(engine.random.choice((1, 1, 1, 5)))
                for place, client in enumerate(clients):
                    if event is None:
                        continue
                    if not away[place] and engine.random.random() < .1:
                        away[place] = engine.random.choice((1, 1, 25))  # One message is lost, or the client is away for long.
                    if away[place]:
                        away[place] -= 1
                        continue
                    try:
                        client.take(event)
                    except reader.Again:
                        begun += 1
                        answer = engine.since(client.at, engine.random.choice((1000, 1)))
                        resumed, everything = resumed + ('resumed' in answer), everything + ('resumed' not in answer)
                        client.begin(answer)
                    self.assertEqual(client.lists, engine.now, seed)
            for client in clients:
                client.begin(engine.since(client.at))
                self.assertEqual(client.lists, engine.now, seed)
        self.assertGreater(min(begun, resumed, everything), 50)

    def test_two_clients_drag_the_same_slider(self):
        for seed in range(40):
            engine = Engine(seed)
            _, id = engine.add('outputs')
            engine.changed_at['outputs', id] = 0
            clients = [reader.Reader(), reader.Reader()]
            for client in clients:
                client.begin(engine.since(None))
            waiting = [(who, value) for value in range(20) for who in (0, 1)]
            engine.random.shuffle(waiting)  # Late.
            for who, value in waiting:
                if engine.random.random() < .2:
                    continue  # Lost.
                before = engine.now['outputs'][id]['volume']
                engine.now['outputs'][id]['volume'] = value + 50 * who
                if before == value + 50 * who:
                    continue
                engine.count += 1
                engine.changed_at['outputs', id] = engine.count
                event = {'from': str(engine.count - 1), 'at': str(engine.count), 'changed': {'outputs': [{'id': id, 'volume': value + 50 * who}]}}
                for client in clients:
                    if engine.random.random() < .9:
                        try:
                            client.take(event)
                        except reader.Again:
                            client.begin(engine.since(client.at))
            for client in clients:
                client.begin(engine.since(client.at))
                self.assertEqual(client.lists['outputs'][id]['volume'], engine.now['outputs'][id]['volume'])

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
        client.begin({'at': '1', 'changed': {'outputs': [{'id': 'o1', 'whole': True, 'volume': 1}]}})
        with self.assertRaises(reader.Again):
            client.take({'from': '1', 'at': '2', 'changed': {'outputs': [{'id': 'o1', 'volume': 9}, {'id': 'o2', 'volume': 9}]}})
        self.assertEqual((client.at, client.lists['outputs']['o1']['volume']), ('1', 1))

    def test_messages_stay_small(self):
        def find(operation, side, note):
            return next(case['body'] for case in EXAMPLES[operation][side]['valid'] if case['note'] == note)
        for limit, message in ((125, find('watch', 'event', 'Somebody turned a volume')), (16, find('changes', 'answer', 'No news')),
                               (115, find('messages', 'request', 'A step of a slider, which also confirms')), (40, find('messages', 'watchAck', 'The first part was read'))):
            self.assertLessEqual(size(message), limit, message)


if __name__ == '__main__':
    unittest.main()
