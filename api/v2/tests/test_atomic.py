# SPDX-License-Identifier: Apache-2.0
"""Synthetic contract oracle only; this is not an engine or HTTP handler."""
from dataclasses import dataclass, replace
import unittest


@dataclass(frozen=True)
class Binding:
    controller: str = 'controller'
    instance: str = 'engine'
    session: str = 'session'
    revision: int = 1
    entry: str = 'entry'
    source: str = 'source'
    profile: str = 'provider_profile'
    item: str = 'episode'
    variant: str = 'version_track'
    layout: str = 'layout'
    evidence: str = 'checkpoint'
    source_frame: int = 640


class Oracle:
    def __init__(self):
        self.current = Binding()
        self.allowed = True
        self.capability = 'available'
        self.output_available = True
        self.rendered = ('old_generation', 20)
        self.playhead = 100
        self.pending = None
        self.events = []
        self.receipts = {}
        self.observed = None

    def accept(self, proof, request, *, key='key', expires=30, now=10, prepared=True):
        c = self.current
        if not self.allowed or request.controller != c.controller:
            return 403
        if request.instance != c.instance:
            return 409
        if key in self.receipts:
            binding, receipt = self.receipts[key]
            return receipt if binding == (proof, request) else 409
        if request.revision != c.revision:
            return 412
        if self.capability != 'available':
            return 503 if self.capability == 'unavailable' else 409
        if (now >= expires or request != proof or request != c or not self.output_available):
            return 409
        if not prepared:
            return 503
        receipt = ('accepted', c.revision + 1, 'new_generation')
        self.pending = ('new_generation', proof.source_frame)
        self.current = replace(c, revision=c.revision + 1)
        self.observed = None
        self.events.append(receipt)
        self.receipts[key] = ((proof, request), receipt)
        return receipt

    def boundary(self):
        if self.pending:
            self.rendered, self.pending = self.pending, None

    def present(self, generation, frame):
        if self.pending is None and (generation, frame) == self.rendered:
            self.observed = (generation, frame)


class AtomicSemantics(unittest.TestCase):
    def test_wrong_or_changed_position_binding_never_mutates(self):
        for field in ('session', 'entry', 'source', 'profile', 'item', 'variant', 'layout', 'evidence'):
            with self.subTest(field=field):
                o = Oracle()
                proof = o.current
                o.current = replace(proof, **{field: 'changed'})
                self.assertEqual(o.accept(proof, proof), 409)
                self.assertEqual(o.rendered, ('old_generation', 20))
                self.assertIsNone(o.pending)
                self.assertEqual(o.events, [])

    def test_queue_race_expiry_capability_and_prepare_leave_old_audio(self):
        o = Oracle()
        proof = o.current
        self.assertEqual(o.accept(proof, proof, now=30), 409)
        self.assertEqual(o.accept(proof, proof, prepared=False), 503)
        o.capability = 'unsupported'
        self.assertEqual(o.accept(proof, proof), 409)
        o.capability = 'unavailable'
        self.assertEqual(o.accept(proof, proof), 503)
        o.capability = 'available'
        o.output_available = False
        self.assertEqual(o.accept(proof, proof), 409)
        o.output_available = True
        o.current = replace(proof, revision=2)
        self.assertEqual(o.accept(proof, proof), 412)
        self.assertEqual(o.events, [])
        self.assertEqual(o.rendered, ('old_generation', 20))

    def test_single_boundary_and_replay_without_second_effect(self):
        o = Oracle()
        o.current = proof = replace(o.current, source_frame=961)
        accepted = o.accept(proof, proof)
        self.assertEqual(accepted, ('accepted', 2, 'new_generation'))
        self.assertEqual(o.rendered, ('old_generation', 20))
        o.present('new_generation', 961)
        self.assertIsNone(o.observed)
        o.boundary()
        self.assertEqual(o.rendered, ('new_generation', 961))
        o.present('old_generation', 20)
        self.assertIsNone(o.observed)
        o.present('new_generation', 961)
        self.assertEqual(o.observed, ('new_generation', 961))
        self.assertEqual(o.playhead, 100)
        self.assertEqual(o.accept(proof, proof, now=31), accepted)
        self.assertEqual(o.events, [accepted])
        self.assertIsNone(o.pending)
        o.allowed = False
        self.assertEqual(o.accept(proof, proof), 403)
        o.allowed = True
        o.current = replace(o.current, instance='new_engine')
        self.assertEqual(o.accept(proof, proof), 409)
        self.assertEqual(o.events, [accepted])
