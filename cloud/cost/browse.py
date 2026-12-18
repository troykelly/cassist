# SPDX-License-Identifier: LicenseRef-Aperim-Commercial
"""Landed headless operation counts plus explicit, partial billing projections.

The relay forwards capabilities only. Applying WSS and R2 tariffs to the browse
composition is hypothetical; no deployment or provider usage is inferred.
"""
from dataclasses import dataclass

from model import Estimate, estimate


@dataclass(frozen=True)
class Accounting:
    select_statements: int
    search_probes: int
    write_operations: int
    modeled_units: dict[str, int]


def accounting(*, cold=0, warm=0, upgrades=0, cold_authority_loads=0,
               authority_updates=0, denied_before_authority=0, outbound_frames=0):
    """Scale observed per-path counts; leave provider SQL rows and CPU unknown.

    Use distinct events for a cold authority load and a cache fill. A single
    event can cause both a cold load and a spent upgrade or snapshot update.
    Pre-authority denial here means an established operation reaching the DO
    but denied before the metered browse admission (one inbound app frame).
    """
    values = (cold, warm, upgrades, cold_authority_loads, authority_updates,
              denied_before_authority, outbound_frames)
    if any(type(value) is not int or value < 0 for value in values):
        raise ValueError("operation counts must be nonnegative integers")
    # Projection: one app request plus 3/2 engine proof replies per operation.
    # Outbound DO challenges and results do not add DO requests. Worker upgrades
    # and DO upgrades are different meters; established frames skip Worker fees.
    return Accounting(
        7*cold + 5*warm + cold_authority_loads,
        9*cold + 8*warm + cold_authority_loads,
        6*cold + 2*warm + upgrades + authority_updates,
        {"worker_requests": upgrades,
         "do_http_rpc_alarms": upgrades,
         "do_ws_incoming": 4*cold + 3*warm + denied_before_authority,
         "do_ws_outgoing": outbound_frames,
         "r2_a": cold, "r2_b": warm},
    )


@dataclass(frozen=True)
class BrowseScenario:
    name: str
    before: Estimate
    comparison: Estimate | None = None
    comparison_label: str = ""


def browse_scenarios():
    # Billing-cycle totals for sum-only Paid meters. Not a daily traffic profile.
    traffic = accounting(cold=1_000_000, warm=12_000_000)
    yield BrowseScenario("Stable established browse (partial)",
                         estimate("paid", [traffic.modeled_units]))

    # Explicit row-parity sensitivity: one billed row per write operation, ignoring
    # index entries, failures, cleanup and authority. Quota debits are mandatory;
    # the reference removes their cost for attribution, not as a design option.
    other = [{"do_rows_written": 25_000_000}]
    quota_writes = 2 * 13_000_000
    yield BrowseScenario("Quota mutations at modeled row parity",
                         estimate("paid", [{"do_rows_written": traffic.write_operations}], other),
                         estimate("paid", [{"do_rows_written": traffic.write_operations - quota_writes}], other),
                         "reference without required quota (not a design option)")

    # Assume one million earliest lookups and one million reserve/delete cycles.
    # Assume a full scan of the 1,024 - 8 = 1,016 current entries per baseline
    # lookup versus one index entry per new lookup. The probe prints no visit
    # counts. Treat those hypothetical visits and explicit index mutations as
    # billable rows for sensitivity only, not as measured DO cursor statistics.
    exhausted = [{"do_rows_read": 25_000_000_000, "do_rows_written": 50_000_000}]
    base = {"do_rows_read": 1_016_000_000}
    indexed = {"do_rows_read": 1_000_000, "do_rows_written": 2_000_000}
    yield BrowseScenario("Cleanup index read/write tradeoff",
                         estimate("paid", [base], exhausted), estimate("paid", [indexed], exhausted),
                         "indexed (adds cost under this assumption)")

    # The quota README's measured synthetic 24-op mutation fixture compares
    # 24 packed singleton updates to 24 insert + 16 delete table mutations and
    # 40 explicit index mutations. Repeat independent copies of this trace.
    # Only the row meter is projected; the packed BLOB costs different bytes.
    exhausted_writes = [{"do_rows_written": 50_000_000}]
    yield BrowseScenario("Packed versus timestamp-indexed quota trace",
                         estimate("paid", [{"do_rows_written": 80_000}], exhausted_writes),
                         estimate("paid", [{"do_rows_written": 24_000}], exhausted_writes),
                         "packed (conditional row-parity reduction)")

    # Off-path snapshots + genuine reconnect upgrades, not polling. Shared paid
    # write inclusion is already used; this is optional sensitivity, not a
    # recommendation to suppress effective updates or omit durable lease spends.
    churn = accounting(upgrades=20_000, cold_authority_loads=10_000,
                       authority_updates=10_000)
    yield BrowseScenario("Authority churn at modeled row parity",
                         estimate("paid", [dict(churn.modeled_units,
                                                do_rows_written=churn.write_operations)],
                                  [{"do_rows_written": 50_000_000}]))
