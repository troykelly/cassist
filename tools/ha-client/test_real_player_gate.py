#!/usr/bin/env python3
"""The gate refuses everything but a complete run."""

import re
import unittest
from pathlib import Path

import real_player_gate as gate

COMMIT = "0123456789abcdef" * 4
GOOD = {"RESULT_ENGINE": "success", "COMMIT": COMMIT, "EXPECTED_COMMIT": COMMIT} | {
    f"{name}_{version}": value for version in gate.VERSIONS
    for name, value in (("RESULT", "success"), ("TESTS_RUN", str(gate.MINIMUM)), ("TESTS_SKIPPED", "0"))
}


class GateTest(unittest.TestCase):
    def test_a_complete_run_passes(self):
        self.assertEqual(gate.faults(GOOD), [])

    def test_each_missing_or_wrong_value_is_refused(self):
        for name in GOOD:
            for value in (None, "", "failure", "cancelled", "skipped", str(gate.MINIMUM - 1), "37.0", "-37", " 37", "٣٧"):
                changed = {key: one for key, one in GOOD.items() if key != name}
                if value is not None:
                    changed[name] = value
                with self.subTest(name=name, value=value):
                    self.assertNotEqual(gate.faults(changed), [])
        self.assertNotEqual(gate.faults({}), [])

    def test_the_minimum_is_that_of_the_tests(self):
        tests = Path(__file__).parents[2] / "custom_components/cassist/tests/test_real_engine.py"
        self.assertEqual(re.findall(r"^MINIMUM = (\d+)$", tests.read_text(encoding="utf-8"), re.MULTILINE), [str(gate.MINIMUM)])


if __name__ == "__main__":
    unittest.main()
