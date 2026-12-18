# SPDX-License-Identifier: LicenseRef-Aperim-Commercial
"""Offline qualification of the selected static-allocation meter units."""
from fractions import Fraction as F
from pathlib import Path
import json
import subprocess
import unittest

from model import INPUTS, estimate


class ServiceBudgetModelTests(unittest.TestCase):
    def test_vector_names_are_model_inputs(self):
        budget = Path(__file__).resolve().parents[1] / 'backend/service-budget/budget.mjs'
        names = json.loads(subprocess.check_output([
            'node', '--input-type=module', '-e',
            f'import {{meters}} from {json.dumps(budget.as_uri())}; console.log(JSON.stringify(meters))'
        ], text=True))
        self.assertEqual(len(names), len(set(names)))
        self.assertTrue(set(names) <= INPUTS)
        self.assertEqual(set(names), {
            'worker_requests', 'worker_cpu_ms', 'do_http_rpc_alarms',
            'do_ws_incoming', 'do_active_ms', 'do_rows_read', 'do_rows_written',
            'do_peak_bytes', 'r2_a', 'r2_b', 'r2_standard_peak_bytes',
        })

    def test_conservative_allocation_and_account_pooling(self):
        # Full daily peak charged each day; one-time operation caps charged on
        # one day (worst-case for Free). Not observed usage or a dollar promise.
        peak = {'do_peak_bytes': 1_000_000_000, 'r2_standard_peak_bytes': 1_000_000_000}
        day = dict(peak, worker_requests=1_000_000, worker_cpu_ms=10_000_000,
                   do_http_rpc_alarms=1_000_000, do_active_ms=234_375_000,
                   do_rows_read=10_000_000, do_rows_written=1_000_000,
                   r2_a=100_000, r2_b=1_000_000)
        batch = [day] + [peak] * 29
        self.assertEqual(estimate('paid', batch).total, F(5))
        self.assertIsNone(estimate('free', batch).total)
        exhausted = dict(worker_requests=10_000_000, worker_cpu_ms=30_000_000,
                         do_http_rpc_alarms=1_000_000, do_active_ms=3_125_000_000,
                         do_rows_read=25_000_000_000, do_rows_written=50_000_000,
                         do_peak_bytes=5_000_000_000, r2_a=1_000_000,
                         r2_b=10_000_000, r2_standard_peak_bytes=10_000_000_000)
        other = [exhausted] + [{k: exhausted[k] for k in peak}] * 29
        self.assertEqual(estimate('paid', batch, other, r2_rate='new').total -
                         estimate('paid', other, r2_rate='new').total, F('19.2385'))
