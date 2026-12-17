"""Exercise the matrix guard with local copies and synthetic schemas, not Emby."""

import hashlib
import json
import unittest

from check_parity import MATRIX, compare_reference, parse, validate


class ParityCheckTests(unittest.TestCase):
    def setUp(self):
        self.matrix = parse(MATRIX.read_bytes())
        self.rows = {row['id']: row for row in self.matrix['capabilities']}

    def test_checked_in_matrix(self):
        validate(self.matrix)

    def test_rejects_missing_duplicate_or_misplaced_capability(self):
        self.matrix['capabilities'].remove(self.rows['session-stop'])
        with self.assertRaisesRegex(ValueError, 'missing capability session-stop'):
            validate(self.matrix)
        self.matrix['capabilities'].append(self.rows['session-start'])
        with self.assertRaisesRegex(ValueError, 'duplicate capability'):
            validate(self.matrix)
        self.matrix['capabilities'][-1] = self.rows['session-stop']
        self.rows['session-stop']['domain'] = 'progress'
        with self.assertRaisesRegex(ValueError, 'missing capability session-stop'):
            validate(self.matrix)

    def test_rejects_missing_required_behavior_and_operation(self):
        del self.rows['session-progress']['obligations']['report-failure']
        with self.assertRaisesRegex(ValueError, 'session-progress: missing obligations'):
            validate(self.matrix)
        self.rows['session-progress']['operations'] = ['POST /Sessions/Playing']
        with self.assertRaisesRegex(ValueError, 'missing critical operations'):
            validate(self.matrix)

    def test_rejects_unsubstantiated_status_version_and_evidence(self):
        row = self.rows['session-progress']
        row['status'] = 'verified'
        with self.assertRaisesRegex(ValueError, 'unsupported status'):
            validate(self.matrix)
        row['status'] = 'not_implemented'
        row['evidence'] = ['claimed-pass']
        with self.assertRaisesRegex(ValueError, 'unsupported status or evidence'):
            validate(self.matrix)
        row['evidence'] = []
        self.matrix['conformance_target']['tested_versions'] = ['4.10.3.0']
        with self.assertRaisesRegex(ValueError, 'no server conformance evidence'):
            validate(self.matrix)

    def test_rejects_dangling_source_and_duplicate_json_key(self):
        self.rows['session-stop']['sources'].append('typo')
        with self.assertRaisesRegex(ValueError, 'invalid citations'):
            validate(self.matrix)
        with self.assertRaisesRegex(ValueError, 'duplicate JSON key'):
            parse(b'{"key":1,"key":2}')

    def test_reference_digest_version_and_missing_method(self):
        spec = {'info': {'version': '0.0.0.0'}, 'paths': {'/Example': {'get': {}}}}
        raw = json.dumps(spec).encode()
        matrix = {'reference': {'version': '0.0.0.0', 'sha256': hashlib.sha256(raw).hexdigest()},
                  'capabilities': [{'id': 'example', 'operations': ['GET /Example']}]}
        compare_reference(matrix, raw)
        with self.assertRaisesRegex(ValueError, 'drifted'):
            compare_reference(matrix, raw + b' ')
        matrix['reference']['version'] = '1.0.0.0'
        with self.assertRaisesRegex(ValueError, 'version mismatch'):
            compare_reference(matrix, raw)
        matrix['reference']['version'] = '0.0.0.0'
        matrix['capabilities'][0]['operations'] = ['POST /Example']
        with self.assertRaisesRegex(ValueError, 'POST /Example is absent'):
            compare_reference(matrix, raw)


if __name__ == '__main__':
    unittest.main()
