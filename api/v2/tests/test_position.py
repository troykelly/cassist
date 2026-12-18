# SPDX-License-Identifier: Apache-2.0
import json
import pathlib
import unittest

from jsonschema import Draft202012Validator, ValidationError
from openapi_spec_validator import validate
from semantic_rules import valid_snapshot

DOC = json.loads((pathlib.Path(__file__).parents[1] / 'openapi.json').read_text())


def check(name, value):
    Draft202012Validator({'$ref': f'#/components/schemas/{name}',
                            'components': DOC['components']}).validate(value)


def check_snapshot(path_session, value):
    check('Session', value)
    return path_session == value['id'] and valid_snapshot(value)


class Wire(unittest.TestCase):
    def test_document_and_fences(self):
        validate(DOC)
        post = DOC['paths']['/v2/sessions/{sessionId}']['post']
        self.assertEqual({p['name'] for p in post['parameters']},
                         {'If-Match', 'Idempotency-Key', 'Engine-Instance'})
        self.assertTrue(all(p['required'] for p in post['parameters']))
        self.assertTrue({'401', '403', '404', '409', '412', '428', '429', '503'} <= post['responses'].keys())
        self.assertEqual(DOC['security'], [{'ControllerBearer': []}])

    def test_no_raw_offsets_or_v1_controls(self):
        command = {'kind': 'playAtPosition', 'entryId': 'queue_1', 'positionProof': 'A' * 43}
        check('StartCommand', command)
        for bad in ({**command, 'positionMs': 1000}, {**command, 'sourceId': 'other'},
                    {**command, 'positionProof': 'A' * 42 + 'B'}, {**command, 'kind': 'play'},
                    {'kind': 'playAtPosition', 'entryId': 'queue_1'}):
            with self.subTest(bad=bad), self.assertRaises(ValidationError):
                check('StartCommand', bad)

    def test_options_distinguish_marker_and_resume_bases(self):
        option = {'kind': 'chapter', 'positionMs': 1000, 'positionProof': 'A' * 43,
                  'expiresInMs': 4000, 'markerId': 'chapter_2'}
        check('PositionOption', option)
        resume = {k: v for k, v in option.items() if k != 'markerId'}
        resume.update(kind='resume', basis='provider_checkpoint')
        check('PositionOption', resume)
        check('PositionOption', {**resume, 'basis': 'local_presentation'})
        for bad in ({**option, 'basis': 'provider_checkpoint'}, {**resume, 'basis': 'unconfirmed'},
                    {**resume, 'expiresInMs': 0}, {**resume, 'expiresInMs': 30001}):
            with self.subTest(bad=bad), self.assertRaises(ValidationError):
                check('PositionOption', bad)
        wrapper = {'sessionId': 'session', 'entryId': 'entry', 'engineInstance': 'engine',
                   'sessionRevision': '"v2r1"', 'options': [option, resume]}
        check('PositionOptions', wrapper)
        check('PositionOptions', {**wrapper, 'options': []})
        for bad in ({**wrapper, 'options': [option, {**option, 'markerId': 'another'}]},
                    {**wrapper, 'options': [resume, {**resume, 'basis': 'local_presentation'}]},
                    {**wrapper, 'positionProof': 'A' * 43}, {**wrapper, 'sourceId': 'source'},
                    {**wrapper, 'providerUrl': 'https://provider.invalid'}):
            with self.subTest(bad=bad), self.assertRaises(ValidationError):
                check('PositionOptions', bad)

    def test_visible_read_only_queue_and_semantic_identity(self):
        snap = {'id': 'session', 'targetSetId': 'target', 'cursor': 'cursor',
                'commandedState': 'playing', 'activeEntryId': 'one', 'contentGeneration': 'generation',
                'controlAllowed': False, 'queue': [{'id': 'one', 'sourceId': 'source'},
                                                   {'id': 'two', 'sourceId': 'source'}]}
        self.assertTrue(check_snapshot('session', snap))
        self.assertFalse(check_snapshot('foreign', snap))
        self.assertFalse(check_snapshot('session', {**snap, 'activeEntryId': 'missing'}))
        self.assertFalse(check_snapshot('session', {**snap, 'queue': [snap['queue'][0],
                                                                     {'id': 'one', 'sourceId': 'another'}]}))
        self.assertNotIn('403', DOC['paths']['/v2/sessions/{sessionId}']['get']['responses'])

    def test_receipt_is_not_presentation(self):
        receipt = {'sessionId': 'session_1', 'revision': '"revision_2"', 'cursor': 'cursor_2',
                   'entryId': 'queue_1', 'contentGeneration': 'new_content', 'state': 'accepted'}
        check('StartReceipt', receipt)
        with self.assertRaises(ValidationError):
            check('StartReceipt', {**receipt, 'state': 'confirmed'})
        with self.assertRaises(ValidationError):
            check('StartReceipt', {**receipt, 'observedPositionMs': 1000})

    def test_disabled_capability_and_canonical_conflict(self):
        cap = {'engineInstance': 'synthetic', 'permission': 'control'}
        for state in ('unsupported', 'unavailable', 'available'):
            check('Capabilities', {**cap, 'playAtPosition': state})
        with self.assertRaises(ValidationError):
            check('Capabilities', cap)
        conflict = {'type': '/problems/position_evidence_changed',
                    'title': 'Position evidence changed', 'status': 409}
        check('Problem409', conflict)
        with self.assertRaises(ValidationError):
            check('Problem409', {**conflict, 'title': 'Selection changed'})


if __name__ == '__main__':
    unittest.main()
