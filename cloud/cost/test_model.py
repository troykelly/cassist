# SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import unittest
from fractions import Fraction as F

from model import estimate, first_penny
from scenarios import comparisons
from browse import accounting, browse_scenarios
from lifecycle import cleanup_counts, claim_alarm_counts, owner_counts, lifecycle_scenarios


class PricingTests(unittest.TestCase):
    def test_account_pooling_and_separate_products(self):
        day = {"worker_requests": 5_000_001, "d1_rows_written": 49_000_000,
               "do_rows_written": 49_000_000, "r2_a": 500_001,
               "observability_ingested_bytes": 30_000_000_000}
        result = estimate("paid", [day], [day])
        self.assertEqual(result.lines, {"subscription": F(5),
                                        "worker_requests": F("0.0000006"),
                                        "d1_rows_written": F(48), "do_rows_written": F(48),
                                        "r2_a": F("4.50"),
                                        "observability_ingested_bytes": F("2.50")})

    def test_free_daily_limits_do_not_roll_over(self):
        result = estimate("free", [{}, {"worker_requests": 90_000}],
                          [{}, {"worker_requests": 10_001}])
        self.assertEqual(result.exceeded, [(2, "worker_requests", F(1))])
        self.assertIsNone(result.total)
        self.assertEqual(estimate("free", [{"worker_requests": 90_000}] * 30).total, 0)

    def test_do_wall_clock_and_message_ratio(self):
        inside = {"do_http_rpc_alarms": 999_999, "do_ws_incoming": 20,
                  "do_active_ms": 3_125_000_000}
        self.assertEqual(estimate("paid", [inside]).total, 5)
        outside = dict(inside, do_ws_incoming=21, do_active_ms=3_125_000_001)
        self.assertEqual(estimate("paid", [outside]).total, F("17.65"))

    def test_r2_storage_uses_daily_peaks_and_rounded_overage(self):
        daily = [{"r2_standard_peak_bytes": 10_000_000_001}] * 30
        self.assertEqual(estimate("paid", daily).lines["r2_standard_peak_bytes"], F("0.015"))
        self.assertEqual(estimate("paid", daily, r2_rate="new").lines["r2_standard_peak_bytes"], F("0.0185"))
        self.assertEqual(estimate("free", daily, r2_rate="new").total, F("0.0185"))
        self.assertEqual(estimate("paid", daily[:29] + [{}]).total, 5)

    def test_r2_ia_has_no_allowance_but_buckets_are_shared(self):
        day = {"r2_ia_a": 1, "r2_ia_b": 1, "r2_ia_retrieved_bytes": 1,
               "r2_ia_billed_peak_bytes": 30, "r2_buckets": 100_001}
        self.assertEqual(estimate("free", [day]).total, F("10.02"))

    def test_observability_example_and_carry_in(self):
        daily = [{"observability_ingested_bytes": 2_500_000_000,
                  "observability_peak_bytes": 17_500_000_000}] * 30
        self.assertEqual(estimate("paid", daily).total, 12)
        self.assertEqual(estimate("free", [{"observability_ingested_bytes": 500_000_001}]).exceeded,
                         [(1, "observability_ingested_bytes", F(1))])
        self.assertEqual(estimate("paid", [{"observability_ingested_bytes": 5_000_000_000_001}]).exceeded,
                         [(1, "observability_ingested_bytes", F(1))])

    def test_official_compute_examples_and_no_free_meter_double_charge(self):
        self.assertEqual(estimate("paid", [{"worker_requests": 15_000_000,
                                          "worker_cpu_ms": 105_000_000}]).total, 8)
        self.assertEqual(estimate("paid", [{"do_http_rpc_alarms": 150_000,
                                          "do_ws_incoming": 72_000_000,
                                          "do_active_ms": 86_400_000_000}]).total, F("142.95"))
        day = {"static_requests": 1_000_000_000, "email_inbound": 10_000_000,
               "email_verified_outbound": 10_000_000, "do_ws_outgoing": 99_999,
               "protocol_pings": 99_999}
        self.assertEqual(estimate("free", [day]).total, 0)
        self.assertEqual(estimate("paid", [day]).total, 5)

    def test_after_allowance_delta_can_be_zero_or_jump(self):
        def r2(ops):
            return estimate("paid", [{"r2_a": ops}]).total
        self.assertEqual(r2(999_999) - r2(999_998), 0)
        self.assertEqual(r2(1_000_001) - r2(1_000_000), F("4.50"))
        self.assertEqual(r2(1_000_002) - r2(1_000_001), 0)

    def test_first_cent_uses_exact_prices_and_rounding(self):
        for meter, count in {"worker_requests": 33_334, "worker_cpu_ms": 500_000,
                             "do_requests": 1, "do_duration_gb_s": 1, "r2_b": 1,
                             "d1_rows_read": 10_000_000, "d1_peak_bytes": 400_000_000,
                             "observability_peak_bytes": 3_000_000_000,
                             "observability_ingested_bytes": 40_000_000,
                             "email_outbound": 29}.items():
            with self.subTest(meter=meter):
                self.assertEqual(first_penny(meter), count)

    def test_bad_inputs_fail_closed(self):
        for day in [{"worker_requests": -1}, {"worker_requests": True},
                    {"worker_requests": 1.5}, {"typo": 3}, {"do_requests": 1}]:
            with self.subTest(day=day), self.assertRaises(ValueError):
                estimate("paid", [day])
        with self.assertRaises(ValueError):
            estimate("free", [{}], [{}, {}])
        with self.assertRaises(ValueError):
            estimate("other", [{}])

    def test_local_counts_are_not_provider_rows(self):
        usage = accounting(cold=1, warm=1, upgrades=2, cold_authority_loads=1,
                           authority_updates=1, outbound_frames=7)
        self.assertEqual((usage.select_statements, usage.search_probes,
                          usage.write_operations), (13, 18, 11))
        self.assertEqual(usage.modeled_units, {
            "worker_requests": 2, "do_http_rpc_alarms": 2,
            "do_ws_incoming": 7, "do_ws_outgoing": 7, "r2_a": 1, "r2_b": 1,
        })
        self.assertNotIn("do_rows_read", usage.modeled_units)
        self.assertNotIn("do_rows_written", usage.modeled_units)
        denial = accounting(denied_before_authority=3, outbound_frames=3)
        self.assertEqual((denial.select_statements, denial.search_probes, denial.write_operations), (0, 0, 0))
        self.assertEqual(denial.modeled_units["do_ws_incoming"], 3)
        self.assertEqual(denial.modeled_units["worker_requests"], 0)
        idle = accounting()
        self.assertEqual(set(idle.modeled_units.values()), {0})
        with self.assertRaises(ValueError):
            accounting(cold=-1)

    def test_actual_shape_projections_and_index_tradeoff(self):
        cases = {case.name: case for case in browse_scenarios()}
        session = cases["Stable established browse (partial)"]
        self.assertEqual(session.before.lines, {"subscription": F(5),
                                                "do_requests": F("0.15"), "r2_b": F("0.72")})
        self.assertEqual(session.before.total, F("5.87"))
        ledger = cases["Quota mutations at modeled row parity"]
        self.assertEqual((ledger.before.total, ledger.comparison.total), (10, 5))
        index = cases["Cleanup index read/write tradeoff"]
        self.assertEqual(index.before.total - index.comparison.total, F("-0.985"))
        packed = cases["Packed versus timestamp-indexed quota trace"]
        self.assertEqual(packed.before.total - packed.comparison.total, F("0.056"))
        authority = cases["Authority churn at modeled row parity"]
        self.assertEqual(authority.before.lines["do_rows_written"], F("0.03"))

    def test_cleanup_mutation_shape(self):
        counts = cleanup_counts(1_000_000)
        self.assertEqual((counts.before_statements, counts.after_statements), (10_000_000, 7_000_000))
        self.assertEqual((counts.before_logical_mutations, counts.after_logical_mutations),
                         (18_000_000, 15_000_000))
        self.assertEqual((counts.puts, counts.deletes), (1_000_000, 1_000_000))

    def test_pending_due_cohorts(self):
        for size in range(1, 9):
            with self.subTest(size=size):
                distinct = claim_alarm_counts(size, distinct=True)
                equal = claim_alarm_counts(size, distinct=False)
                self.assertEqual(distinct.before_sets, size)
                self.assertEqual(distinct.after_sets, min(size, 2))
                self.assertEqual(equal.before_sets, equal.after_sets)
                self.assertEqual((distinct.foreground_sets, distinct.deliveries, distinct.clears), (1, 1, 0))
        self.assertRaises(ValueError, claim_alarm_counts, 9, distinct=True)
        self.assertRaises(ValueError, claim_alarm_counts, 0, distinct=False)

    def test_owner_operations_and_idle(self):
        for n in (1, 2, 4):
            with self.subTest(n=n):
                counts = owner_counts(n)
                self.assertEqual((counts.cold_selects, counts.hot_selects, counts.idle_operations), (n+1, 0, 0))
                self.assertEqual((counts.revoke_selects, counts.revoke_updates, counts.tag_lookups), (n+1, 1, 4*n))
                self.assertEqual((counts.replay_selects, counts.replay_updates, counts.replay_app_closes), (n+1, 0, n))
        self.assertRaises(ValueError, owner_counts, 0)
        self.assertRaises(ValueError, cleanup_counts, -1)

    def test_lifecycle_pooling_and_model_boundaries(self):
        cases = {case.name: case for case in lifecycle_scenarios()}
        self.assertEqual(cases["Clean expiry: assumed row parity"].before.total -
                         cases["Clean expiry: assumed row parity"].comparison.total, F(3))
        self.assertEqual(cases["Distinct due claim sets"].before.total -
                         cases["Distinct due claim sets"].comparison.total, F("0.01"))
        self.assertEqual(cases["Tenant-wide paid update (fanout reference)"].before.total -
                         cases["Tenant-wide paid update (fanout reference)"].comparison.total, F("0.03"))

    def test_scenario_witnesses(self):
        cases = {name: (before.total, after.total) for name, before, after in comparisons()}
        self.assertEqual(cases["LAN only"], (0, 0))
        self.assertEqual(cases["Paid remote (small)"], (5, 5))
        self.assertEqual(cases["Local reprobe while stably remote"], (F("5.45"), 5))
        self.assertGreater(cases["Idle registered engines"][0] - cases["Idle registered engines"][1], 0)
        self.assertGreaterEqual(cases["Artwork: one GET"][0] - cases["Artwork: one GET"][1], F("0.36"))
        self.assertGreaterEqual(cases["Queries: targeted index"][0] - cases["Queries: targeted index"][1], F("0.01"))
        self.assertIsNone(cases["Free: concentrated burst"][0])
        self.assertEqual(cases["Free: concentrated burst"][1], 0)
