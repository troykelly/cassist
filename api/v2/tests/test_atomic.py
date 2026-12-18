# SPDX-License-Identifier: Apache-2.0
"""Synthetic state-transition vectors, not a handler, decoder or engine."""
from dataclasses import dataclass, replace
import unittest


@dataclass(frozen=True)
class Context:
    controller: str = 'controller'
    instance: str = 'engine'
    session: str = 'session'
    revision: int = 1
    entry: str = 'entry'
    authz_view: str = 'scope1'

    def tag(self, major):
        return f'"v{major}_{self.controller}_{self.session}_{self.revision}_{self.authz_view}"'


@dataclass(frozen=True)
class Selection:
    source: str = 'source'
    profile: str = 'provider_profile'
    account: str = 'provider_account'
    item: str = 'episode'
    variant: str = 'version_track'
    layout: str = 'layout'
    kind: str = 'resume'
    position_ref: str = 'provider_checkpoint'
    evidence: str = 'checkpoint'
    source_frame: int = 961


@dataclass(frozen=True)
class Request:
    controller: str
    instance: str
    path_session: str
    if_match: str
    entry: str
    token: str
    key: str


@dataclass(frozen=True)
class Proof:
    context: Context
    etag: str
    selection: Selection
    expiry: int = 30


class Oracle:
    def __init__(self):
        self.context = Context()
        self.selection = Selection()
        self.allowed = True
        self.output_available = True
        self.capability = 'available'
        self.active = 'entry'
        self.state = 'playing'
        self.rendered = ('old_generation', 20)
        self.playhead = 100
        self.pending = None
        self.events = []
        self.observed = None
        self.proofs = {}
        self.receipts = {}
        self.in_flight = {}

    def issue(self, token='position_proof', key='key'):
        c = self.context
        self.proofs[token] = Proof(c, c.tag(2), self.selection)
        return Request(c.controller, c.instance, c.session, c.tag(2), c.entry, token, key)

    def validate(self, request, now):
        c = self.context
        if not self.allowed or request.controller != c.controller:
            return (403, 'forbidden')
        if request.path_session != c.session:
            return (404, 'not_found')
        if request.instance != c.instance:
            return (409, 'engine_instance_changed')
        previous = self.receipts.get(request.key)
        if previous:
            given, receipt = previous
            return receipt if given == request else (409, 'idempotency_conflict')
        inflight = self.in_flight.get(request.key)
        if inflight:
            return (503, 'write_in_flight') if inflight == request else (409, 'idempotency_conflict')
        if request.if_match != c.tag(2):
            return (412, 'stale_revision')
        if self.capability != 'available':
            return (503, 'unavailable') if self.capability == 'unavailable' else (409, 'capability_unsupported')
        proof = self.proofs.get(request.token)
        if (not proof or now >= proof.expiry or proof.context != c or
                proof.etag != request.if_match or proof.context.entry != request.entry):
            return (409, 'position_proof_invalid')
        if proof.selection.evidence != self.selection.evidence:
            return (409, 'position_evidence_changed')
        if proof.selection != self.selection:
            return (409, 'selection_changed')
        if not self.output_available:
            return (409, 'invalid_state')
        return proof

    def stage(self, request, now=10, *, prepared=True):
        decision = self.validate(request, now)
        if not isinstance(decision, Proof):
            return decision
        return (request, decision) if prepared else (503, 'unavailable')

    def commit(self, staged, now=11):
        request, proof = staged
        decision = self.validate(request, now)
        if not isinstance(decision, Proof):
            return decision
        if proof != decision:
            return (409, 'position_proof_invalid')
        self.active = request.entry
        self.state = 'playing'
        self.advance()
        generation = f'generation_{self.context.revision}'
        self.pending = (generation, proof.selection.source_frame)
        self.observed = None
        receipt = ('accepted', self.context.revision, generation)
        self.receipts[request.key] = (request, receipt)
        return receipt

    def advance(self):
        self.context = replace(self.context, revision=self.context.revision + 1)
        self.events.append(self.context.revision)

    def v1_play(self, tag, entry):
        if tag != self.context.tag(1):
            return (412, 'stale_revision')
        if self.active == entry and self.state == 'playing':
            return (409, 'invalid_state')
        self.active = entry
        self.state = 'playing'
        self.advance()
        self.pending = (f'generation_{self.context.revision}', 0)
        return (200, 'accepted')

    def boundary(self):
        if self.pending:
            self.rendered, self.pending = self.pending, None
            return self.rendered

    def present(self, generation, frame):
        if self.pending is None and (generation, frame) == self.rendered:
            self.observed = (generation, frame)


def proof_frame(numerator, denominator, rate, exclusive_end):
    # Synthetic checked arithmetic vectors using a u128 working range.
    limit = (1 << 128) - 1
    if numerator < 0 or denominator <= 0 or rate <= 0 or numerator * rate > limit or denominator > limit:
        raise ValueError('invalid coordinate')
    q, remainder = divmod(numerator * rate, denominator)
    frame = q + (remainder >= denominator - remainder)
    if frame >= min(exclusive_end, 1 << 64):
        raise ValueError('outside layout')
    return frame


class AtomicSemantics(unittest.TestCase):
    def assert_unchanged(self, oracle):
        self.assertEqual(oracle.rendered, ('old_generation', 20))
        self.assertIsNone(oracle.pending)
        self.assertEqual(oracle.events, [])
        self.assertEqual(oracle.receipts, {})

    def test_proof_request_scope_mismatches(self):
        for field, error in (('controller', (403, 'forbidden')), ('instance', (409, 'engine_instance_changed')),
                             ('path_session', (404, 'not_found')), ('if_match', (412, 'stale_revision')),
                             ('entry', (409, 'position_proof_invalid')), ('token', (409, 'position_proof_invalid'))):
            with self.subTest(field=field):
                o = Oracle()
                request = o.issue()
                self.assertEqual(o.stage(replace(request, **{field: 'foreign'})), error)
                self.assert_unchanged(o)
        for field in ('session', 'entry', 'controller', 'instance'):
            with self.subTest(foreign_proof=field):
                o = Oracle()
                request = o.issue()
                proof = o.proofs[request.token]
                o.proofs[request.token] = replace(proof, context=replace(proof.context, **{field: 'foreign'}))
                self.assertEqual(o.stage(request), (409, 'position_proof_invalid'))
                self.assert_unchanged(o)

    def test_binding_rechecked_after_prepare(self):
        for field in Selection.__dataclass_fields__:
            with self.subTest(field=field):
                o = Oracle()
                staged = o.stage(o.issue())
                o.selection = replace(o.selection, **{field: 962 if field == 'source_frame' else 'changed'})
                expected = 'position_evidence_changed' if field == 'evidence' else 'selection_changed'
                self.assertEqual(o.commit(staged), (409, expected))
                self.assert_unchanged(o)

    def test_coordinate_checked_half_open_and_not_round_tripped(self):
        self.assertEqual(proof_frame(1, 96000, 48000, 100), 1)
        self.assertEqual(0 * 48000 // 1000, 0)  # Later v1 seek of displayed 0 ms.
        self.assertEqual(proof_frame(1, 2, 48000, 48000), 24000)
        for args in ((1, 1, 48000, 48000), (2, 1, 48000, 48000),
                     (-1, 1, 48000, 48000), (1 << 127, 1, 48000, 48000)):
            with self.subTest(args=args), self.assertRaises(ValueError):
                proof_frame(*args)

    def test_authorization_view_change_stales_tag_and_then_invalidates_proof(self):
        o = Oracle()
        req = o.issue()
        o.context = replace(o.context, authz_view='new_scope')
        self.assertEqual(o.stage(req), (412, 'stale_revision'))
        self.assertEqual(o.stage(replace(req, if_match=o.context.tag(2))), (409, 'position_proof_invalid'))
        self.assert_unchanged(o)

    def test_start_matrix_and_inflight_identity(self):
        for state, active in (('stopped', None), ('paused', 'entry'), ('playing', 'entry'), ('playing', 'other')):
            with self.subTest(state=state, active=active):
                o = Oracle()
                o.state, o.active = state, active
                req = o.issue()
                o.in_flight[req.key] = req
                self.assertEqual(o.stage(req), (503, 'write_in_flight'))
                self.assertEqual(o.stage(replace(req, token='other')), (409, 'idempotency_conflict'))
                del o.in_flight[req.key]
                self.assertEqual(o.commit(o.stage(req)), ('accepted', 2, 'generation_2'))
                self.assertEqual(o.rendered, ('old_generation', 20))
                self.assertEqual(o.boundary(), ('generation_2', 961))

    def test_preparation_failure_expiry_revoke_and_conflicting_owner(self):
        o = Oracle()
        request = o.issue()
        self.assertEqual(o.stage(request, prepared=False), (503, 'unavailable'))
        staged = o.stage(request, now=29)
        self.assertEqual(o.commit(staged, now=30), (409, 'position_proof_invalid'))
        o.output_available = False
        self.assertEqual(o.commit(staged, now=29), (409, 'invalid_state'))
        o.output_available = True
        o.capability = 'unavailable'
        self.assertEqual(o.commit(staged, now=29), (503, 'unavailable'))
        o.allowed = False
        self.assertEqual(o.commit(staged, now=29), (403, 'forbidden'))
        self.assert_unchanged(o)

    def test_v1_v2_share_revision_but_not_etag_or_same_entry_rules(self):
        o = Oracle()
        request = o.issue()
        v1_tag = o.context.tag(1)
        self.assertEqual(o.v1_play(v1_tag, 'entry'), (409, 'invalid_state'))
        self.assertEqual(o.stage(replace(request, if_match=v1_tag)), (412, 'stale_revision'))
        self.assertEqual(o.commit(o.stage(request)), ('accepted', 2, 'generation_2'))
        self.assertEqual(o.events, [2])
        self.assertEqual(o.v1_play(v1_tag, 'other'), (412, 'stale_revision'))
        self.assertEqual(o.v1_play(request.if_match, 'other'), (412, 'stale_revision'))
        request = o.issue('second_proof', 'second_key')
        staged = o.stage(request)
        self.assertEqual(o.v1_play(o.context.tag(1), 'other'), (200, 'accepted'))
        self.assertEqual(o.commit(staged), (412, 'stale_revision'))
        self.assertEqual(o.boundary(), ('generation_3', 0))  # Explicit v1 selection, not v2 fallback.
        self.assertEqual(o.events, [2, 3])

    def test_publication_supersession_and_authorized_replay_after_expiry(self):
        o = Oracle()
        first = o.issue()
        accepted = o.commit(o.stage(first))
        o.selection = replace(o.selection, source_frame=1221)
        second = o.issue('second_proof', 'second_key')
        self.assertEqual(o.commit(o.stage(second)), ('accepted', 3, 'generation_3'))
        self.assertEqual(o.rendered, ('old_generation', 20))
        o.present('generation_3', 1221)
        self.assertIsNone(o.observed)
        self.assertEqual(o.boundary(), ('generation_3', 1221))
        self.assertIsNone(o.boundary())
        for wrong in (('old_generation', 20), ('generation_2', 961), ('generation_3', 0)):
            o.present(*wrong)
            self.assertIsNone(o.observed)
        o.present('generation_3', 1221)
        self.assertEqual(o.observed, ('generation_3', 1221))
        self.assertEqual(o.playhead, 100)
        del o.proofs[first.token]  # Receipt replay cannot depend on a retained live proof.
        self.assertEqual(o.stage(first, now=31), accepted)
        self.assertEqual(o.stage(replace(first, token='different'), now=31), (409, 'idempotency_conflict'))
        o.allowed = False
        self.assertEqual(o.stage(first, now=31), (403, 'forbidden'))
        o.allowed = True
        o.context = replace(o.context, instance='new_engine')
        self.assertEqual(o.stage(first, now=31), (409, 'engine_instance_changed'))
        self.assertEqual(o.events, [2, 3])
