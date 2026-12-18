# SPDX-License-Identifier: LicenseRef-Aperim-Commercial
"""Synthetic comparisons, not measured cloud traffic. Run with Python 3.13+.

Every comparison is a separate account counterfactual, not an additive saving.
"""
from decimal import Decimal
from browse import browse_scenarios
from lifecycle import lifecycle_scenarios
from model import estimate, RATES, first_penny


def day_series(**usage):
    return [usage] * 30


def comparisons():
    def compare(name, before, after, plan="paid"):
        return name, estimate(plan, before), estimate(plan, after)

    no_usage = day_series()
    yield compare("LAN only", no_usage, no_usage, "free")
    # 100 idle registered engines: one persistent connection each, no traffic.
    # 0.1 s to accept; 24h pinned object counterfactual with same connection.
    connect = {"worker_requests": 100, "do_http_rpc_alarms": 100,
               "worker_cpu_ms": 500, "do_active_ms": 10_000}
    yield compare("Idle registered engines", [dict(connect, do_active_ms=100*86_400_000)]
                  + day_series(do_active_ms=100*86_400_000)[1:], [connect] + no_usage[1:])
    # Legacy HTTP counterfactual (not current WSS design): 100 customers,
    # 20 commands daily: 1 HTTP + 1 DO request + one inbound result.
    # Two fresh authority reads per leg, one durable admission, no periodic work.
    commands = 2_000
    remote = dict(worker_requests=commands, worker_cpu_ms=commands*5,
                  do_http_rpc_alarms=commands, do_ws_incoming=commands,
                  do_ws_outgoing=commands, do_active_ms=commands*20,
                  do_rows_read=commands*4, do_rows_written=commands)
    yield compare("Paid remote (small)", day_series(**remote), day_series(**remote))
    # 2M commands/d, 1 unnecessary Worker public HTTP hop per command, same CPU.
    remote = {k: v*1000 for k, v in remote.items()}
    yield compare("Paid remote (service binding)", day_series(**dict(remote, worker_requests=4_000_000)),
                  day_series(**remote))
    # 100 clients online remotely 8 h/day; one necessary daily open each.
    # Regression: local reprobes every 22.5 s tear down healthy remote WSS,
    # causing another Worker/DO upgrade even though local is still absent.
    # No new app work in after case; genuine path/security transitions remain.
    # Illustrative 5 ms Worker CPU, 100 ms DO active and 2 SQL rows per upgrade.
    probes = 100 * (8 * 3_600_000 // 22_500)
    def upgrades(count):
        return day_series(worker_requests=count, worker_cpu_ms=count*5,
                          do_http_rpc_alarms=count, do_active_ms=count*100,
                          do_rows_read=count*2)
    yield compare("Local reprobe while stably remote", upgrades(100 + probes), upgrades(100))
    # 1 burst day: 80k genuine requests; 40k unnecessary polling requests.
    yield compare("Free: concentrated burst", [{"worker_requests": 120_000}] + no_usage[1:],
                  [{"worker_requests": 80_000}] + no_usage[1:], "free")
    # Legacy HTTP counterfactual: 20k viewers x 20 thumbnail loads/d;
    # 10% cold fills; keep checks unchanged.
    # Conditional single GET vs HEAD+GET on all lookups. Private object storage.
    art = dict(worker_requests=400_000, worker_cpu_ms=2_000_000,
               r2_a=40_000, r2_b=400_000, r2_standard_peak_bytes=1_000_000_000,
               do_http_rpc_alarms=400_000, do_ws_incoming=400_000,
               do_active_ms=8_000_000, do_rows_read=1_600_000)
    yield compare("Artwork: one GET", day_series(**dict(art, r2_b=800_000)), day_series(**art))
    # Short TTL payloads, 20GB peak baseline; bounded live set 12GB safe only
    # if no additional refill churn (not assumed in the artwork comparison).
    yield compare("Storage: identical reads/fills, smaller peak", day_series(r2_standard_peak_bytes=20_000_000_000),
                  day_series(r2_standard_peak_bytes=12_000_000_000))
    # One million indexed point reads/day vs 2,000 scanned rows/query;
    # 100k additional indexed writes per day, with baseline 100k writes/day.
    yield compare("Queries: targeted index", day_series(d1_rows_read=2_000_000_000, d1_rows_written=100_000),
                  day_series(d1_rows_read=1_000_000, d1_rows_written=200_000))
    # Non-sensitive hypothetical service logs only. 75 GB/cycle at steady rate
    # including enriched attributes, seven-day retention, carry-in/out steady.
    yield compare("Observability: fewer benign events", day_series(observability_ingested_bytes=2_500_000_000,
                  observability_peak_bytes=17_500_000_000), day_series(observability_ingested_bytes=500_000_000,
                  observability_peak_bytes=3_500_000_000))


def usd(value):
    if value is None:
        return "limit exceeded (not a bill)"
    return f"${Decimal(value.numerator)/Decimal(value.denominator):.2f}"


if __name__ == "__main__":
    print("2026-12-18 rates; synthetic 30-day account comparisons, USD")
    for name, before, after in comparisons():
        delta = None if before.total is None or after.total is None else before.total - after.total
        print(f"{name}: {usd(before.total)} -> {usd(after.total)}; saving {usd(delta)}")
    print("\nLanded operation shape; partial counterfactual projections (not bills):")
    for case in (*browse_scenarios(), *lifecycle_scenarios()):
        if case.comparison is None:
            print(f"{case.name}: {usd(case.before.total)}")
        else:
            print(f"{case.name}: {usd(case.before.total)}; {case.comparison_label}: "
                  f"{usd(case.comparison.total)}")
    print("\nFirst >=$0.01 above exhausted inclusion (integer modeled units):")
    for name in RATES:
        unit = (" byte-days" if name.endswith("peak_bytes") else
                " active object-ms" if name == "do_duration_gb_s" else
                " bytes" if name.endswith("_bytes") else "")
        print(f"{name}: {first_penny(name):,}{unit}")
