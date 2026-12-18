# SPDX-License-Identifier: LicenseRef-Aperim-Commercial
"""Cloudflare public PAYG price snapshot, reviewed 2026-12-18.

Input is one sequence of UTC-day usage records per co-billed workload. Peaks
must be simultaneous or supplied as conservative upper bounds. No live API.
"""
from dataclasses import dataclass
from fractions import Fraction as F
from math import ceil

M = 1_000_000
G = 1_000_000_000


@dataclass(frozen=True)
class Rate:
    included: int
    price: str
    unit: int = M
    round_units: bool = False
    free_daily: int | None = None

    def charge(self, usage):
        units = max(F(0), F(usage - self.included, self.unit))
        return (ceil(units) if self.round_units else units) * F(self.price)


# Storage keys retain input names; monthly normalized quantities are GB-month.
RATES = {
    "worker_requests": Rate(10*M, ".30", free_daily=100_000),
    "worker_cpu_ms": Rate(30*M, ".02"),
    "do_requests": Rate(M, ".15", round_units=True, free_daily=100_000),
    "do_duration_gb_s": Rate(400_000, "12.50", round_units=True, free_daily=13_000),
    "do_rows_read": Rate(25_000*M, ".001", free_daily=5*M),
    "do_rows_written": Rate(50*M, "1", free_daily=100_000),
    "do_peak_bytes": Rate(5, ".20", 1),
    "d1_rows_read": Rate(25_000*M, ".001", free_daily=5*M),
    "d1_rows_written": Rate(50*M, "1", free_daily=100_000),
    "d1_peak_bytes": Rate(5, ".75", 1),
    "d1_databases": Rate(100_000, ".10", 1),
    "kv_reads": Rate(10*M, ".50", free_daily=100_000),
    "kv_writes": Rate(M, "5", free_daily=1_000),
    "kv_deletes": Rate(M, "5", free_daily=1_000),
    "kv_lists": Rate(M, "5", free_daily=1_000),
    "kv_peak_bytes": Rate(1, ".50", 1),
    "kv_namespaces": Rate(1_000, ".10", 1),
    "r2_a": Rate(M, "4.50", round_units=True),
    "r2_b": Rate(10*M, ".36", round_units=True),
    "r2_standard_peak_bytes": Rate(10, ".015", 1, True),
    "r2_ia_a": Rate(0, "9", round_units=True),
    "r2_ia_b": Rate(0, ".90", round_units=True),
    "r2_ia_billed_peak_bytes": Rate(0, ".01", 1, True),
    "r2_ia_retrieved_bytes": Rate(0, ".01", G, True),
    "r2_buckets": Rate(100_000, ".10", 1),
    "queue_operations": Rate(M, ".40", free_daily=10_000),
    "queue_count": Rate(10_000, ".10", 1),
    "observability_ingested_bytes": Rate(50*G, ".25", G, free_daily=G//2),
    "observability_peak_bytes": Rate(10, ".10", 1),
    "trace_logpush_requests": Rate(10*M, ".05"),
    "email_outbound": Rate(3_000, ".35", 1_000),
}
STORAGE = {name for name in RATES if name.endswith("peak_bytes")}
COUNTS = {"d1_databases", "kv_namespaces", "r2_buckets", "queue_count"}
DERIVED = {"do_requests", "do_duration_gb_s"}
INPUTS = (set(RATES) - DERIVED) | {
    "do_http_rpc_alarms", "do_ws_incoming", "do_active_ms",
    "static_requests", "do_ws_outgoing", "protocol_pings", "email_inbound",
    "email_verified_outbound", "worker_max_cpu_ms",
}
FREE_PEAKS = {"do_peak_bytes": 5*G, "d1_peak_bytes": 5*G,
              "kv_peak_bytes": G, "d1_databases": 10, "kv_namespaces": 1_000,
              "queue_count": 10_000, "worker_max_cpu_ms": 10,
              "trace_logpush_requests": 0, "email_outbound": 0}


@dataclass(frozen=True)
class Estimate:
    lines: dict[str, F]
    exceeded: list[tuple[int, str, F]]

    @property
    def total(self):
        return None if self.exceeded else sum(self.lines.values(), F(0))


def estimate(plan, *workloads, r2_rate="december"):
    """Aggregate account usage before allowances; 1–31 UTC days, no proration.

    Free limits report an infeasible workload, not an automatic paid upgrade.
    Paid ingest beyond documented daily cap is also infeasible as written.
    Count resources once, not once per component or per day.
    """
    if plan not in ("free", "paid") or r2_rate not in ("december", "new"):
        raise ValueError("unsupported plan or rate")
    if not workloads or not 1 <= len(workloads[0]) <= 31 or any(
            len(w) != len(workloads[0]) for w in workloads):
        raise ValueError("workloads need matching sequences of 1–31 UTC days")
    totals = {name: F(0) for name in RATES}
    exceeded = []
    for i, days in enumerate(zip(*workloads), 1):
        day = {name: 0 for name in INPUTS}
        for record in days:
            for key, value in record.items():
                if key not in INPUTS or type(value) is not int or value < 0:
                    raise ValueError(f"invalid meter or value: {key}")
                if key == "worker_max_cpu_ms":
                    day[key] = max(day[key], value)
                else:
                    day[key] += value
        day["do_requests"] = F(day["do_ws_incoming"], 20) + day["do_http_rpc_alarms"]
        # 128 MB billed per DO, 0.128 GB, independent of actual memory.
        day["do_duration_gb_s"] = F(day["do_active_ms"] * 128, 1_000_000)
        limits = {} if plan == "paid" else {
            **{k: v.free_daily for k, v in RATES.items() if v.free_daily is not None},
            **FREE_PEAKS,
        }
        if plan == "paid":
            limits["observability_ingested_bytes"] = 5_000*G
        for name, limit in sorted(limits.items()):
            if day[name] > limit:
                exceeded.append((i, name, F(day[name] - limit)))
        for name in totals:
            if name in COUNTS:
                totals[name] = max(totals[name], day[name])
            elif name in STORAGE:
                # Daily maximum, divided by 30 days per storage GB-month.
                totals[name] += F(day[name], 30*G)
            else:
                totals[name] += day[name]
    lines = {"subscription": F(5)} if plan == "paid" else {}
    for name, usage in totals.items():
        if plan == "free" and not name.startswith("r2_"):
            continue
        rate = RATES[name]
        if name == "r2_standard_peak_bytes" and r2_rate == "new":
            rate = Rate(10, ".0185", 1, True)
        amount = rate.charge(usage)
        if amount:
            lines[name] = amount
    return Estimate(lines, exceeded)


def first_penny(meter):
    """Smallest integer metered quantity above exhausted inclusion for >=1¢.

    For rounded meters this is a boundary crossing, not a per-unit price.
    Storage uses byte-days of daily peaks; DO duration uses active object-ms.
    """
    rate = RATES[meter]
    scale = F(30*G) if meter in STORAGE else (
        F(1_000_000, 128) if meter == "do_duration_gb_s" else F(1))
    target = F(".01") * rate.unit * scale / F(rate.price)
    if rate.round_units:
        blocks = ceil(F(".01") / F(rate.price)) - 1
        return int(blocks * rate.unit * scale) + 1
    return ceil(target)
