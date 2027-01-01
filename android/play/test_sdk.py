"""Synthetic release metadata only. No Android tools or signing inputs."""

import subprocess
import sys
import unittest
from pathlib import Path

from sdk import levels

HERE = Path(__file__).resolve().parent
MIN = "sdkVersion:'31'"
TARGET = "targetSdkVersion:'36'"


class ReleaseSdk(unittest.TestCase):
    def check_rows(self, rows, expected=None):
        run = subprocess.run([sys.executable, '-B', HERE / 'sdk.py'],
                             input="package: name='example.synthetic.release'\n" + '\n'.join(rows),
                             capture_output=True, text=True, check=False)
        if expected is None:
            self.assertNotEqual(run.returncode, 0)
            self.assertEqual(run.stdout, '')
            self.assertEqual(run.stderr, 'Unexpected release SDK levels\n')
        else:
            self.assertEqual((run.returncode, run.stdout, run.stderr), (0, expected, ''))

    def test_both_minimum_spellings_match_the_app(self):
        for key in ('sdkVersion', 'minSdkVersion'):
            self.check_rows([f"{key}:'31'", "application-label:'Synthetic'", TARGET], '31 36\n')

    def test_no_maximum_sdk_even_if_the_row_is_malformed(self):
        for row in ("maxSdkVersion:'36'", 'maxSdkVersion:', '  maxSdkVersion malformed'):
            with self.subTest(row=row):
                self.check_rows([MIN, TARGET, row])

    def test_changed_config_must_match_and_be_unambiguous(self):
        config = 'minSdk = 32\ntargetSdk = 37'
        rows = "sdkVersion:'32'\ntargetSdkVersion:'37'"
        self.assertEqual(levels(config, rows), ('32', '37'))
        with self.assertRaises(ValueError):
            levels(config, MIN + '\n' + TARGET)
        for invalid in ('minSdk = 32', config + '\nminSdk = 32', config.replace('37', 'other')):
            with self.assertRaises(ValueError):
                levels(invalid, rows)

    def test_refuse_missing_duplicate_malformed_or_wrong_levels(self):
        for rows in ([], [MIN], [TARGET], [MIN, MIN, TARGET], [MIN, "minSdkVersion:'31'", TARGET],
                     [MIN, TARGET, TARGET], [MIN, TARGET, "targetSdkVersion:'35'"],
                     ["sdkVersion:'30'", TARGET], [MIN, "targetSdkVersion:'35'"],
                     [MIN, TARGET, ' sdkVersion:bad'], [MIN, TARGET, 'targetSdkVersion:'],
                     ["sdkVersion:'031'", TARGET], [MIN, "targetSdkVersion:'36' extra"]):
            with self.subTest(rows=rows):
                self.check_rows(rows)


if __name__ == '__main__':
    unittest.main()
