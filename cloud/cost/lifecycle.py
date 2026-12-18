# SPDX-License-Identifier: LicenseRef-Aperim-Commercial
"""Scale headless lifecycle witnesses; never infer provider rows from SQL counts."""
from dataclasses import dataclass

from browse import BrowseScenario
from model import estimate


def _integer(value, minimum=0, maximum=None):
    if type(value) is not int or value < minimum or (maximum is not None and value > maximum):
        raise ValueError("operation count outside supported fixture range")
    return value


@dataclass(frozen=True)
class CleanupCounts:
    before_statements: int
    after_statements: int
    before_logical_mutations: int
    after_logical_mutations: int
    puts: int
    deletes: int


def cleanup_counts(fills):
    """One successful equal-TTL clean lifecycle, not retries or quota charges.

    10→7 DML witnessed in the separate-work vs sparse descriptor fixture.
    18→15 logical mutations are a separate schema-level estimate including
    explicit index entries (not actual page accesses or Cloudflare rows).
    """
    n = _integer(fills)
    return CleanupCounts(10*n, 7*n, 18*n, 15*n, n, n)


@dataclass(frozen=True)
class AlarmCounts:
    foreground_sets: int
    before_sets: int
    after_sets: int
    deliveries: int
    clears: int


def claim_alarm_counts(size, *, distinct):
    """One synthetic delivered turn with 1–8 already-due clean descriptors.

    Assume all claims retain retry work (unknown delete receipts), no new work,
    no time crossing the subsequent retry deadline, and a coalesced initial
    foreground set; a pending overdue wake is not consumed during the turn.
    Sizes 1–8 were separately exercised offline on both local implementations.
    No subsequent retry or confirmation is included here.
    """
    n = _integer(size, 1, 8)
    if type(distinct) is not bool:
        raise ValueError("deadline relation must be boolean")
    return AlarmCounts(1, n if distinct else min(n, 2), min(n, 2), 1, 0)


@dataclass(frozen=True)
class OwnerCounts:
    cold_selects: int
    hot_selects: int
    idle_operations: int
    revoke_selects: int
    revoke_updates: int
    replay_selects: int
    replay_updates: int
    tag_lookups: int
    replay_app_closes: int


def owner_counts(registrations):
    """One app and engine per registration, lazy cold load, completed hot read,
    then cold paid revoke and exact cold replay after deliberately lost closes.
    n=1,2,4 were exercised; n=3 interpolates that bounded fixture shape.
    Runtime tag lookup counts are not SQL or provider-billed requests.
    """
    n = _integer(registrations, 1, 4)
    return OwnerCounts(n+1, 0, 0, n+1, 1, n+1, 0, 4*n, n)


def lifecycle_scenarios():
    # Each comparison is a separate account sensitivity. Hold other meter usage
    # fixed and assume DO writes are exhausted; never add these totals together.
    exhausted = [{"do_rows_written": 50_000_000}]
    cleanup = cleanup_counts(1_000_000)
    yield BrowseScenario("Clean expiry: assumed row parity",
                         estimate("paid", [{"do_rows_written": cleanup.before_logical_mutations}], exhausted),
                         estimate("paid", [{"do_rows_written": cleanup.after_logical_mutations}], exhausted),
                         "sparse descriptor, conditional row-parity reduction")
    # 10k independent copies of the *observed* three-distinct-deadline claim
    # trace. Only non-null replacement→setAlarm parity is assumed; the one
    # initial set and one delivered invocation per trace are common. Later
    # retries or clears are unknown and excluded, not asserted free.
    trace = claim_alarm_counts(3, distinct=True)
    def alarm_usage(claim_sets):
        return [{"do_rows_written": 10_000*(trace.foreground_sets + claim_sets),
                 "do_http_rpc_alarms": 10_000*trace.deliveries}]
    yield BrowseScenario("Distinct due claim sets",
                         estimate("paid", alarm_usage(trace.before_sets), exhausted),
                         estimate("paid", alarm_usage(trace.after_sets), exhausted),
                         "preserved pending wake, conditional setAlarm parity")
    # A hypothetical equivalent per-registration verified paid snapshot fanout,
    # not a measured baseline. Other costs of reauthorization, cold loads,
    # socket closure, callbacks and any future multi-owner barrier are unknown.
    n = 4
    owner = owner_counts(n)
    yield BrowseScenario("Tenant-wide paid update (fanout reference)",
                         estimate("paid", [{"do_rows_written": 10_000*n}], exhausted),
                         estimate("paid", [{"do_rows_written": 10_000*owner.revoke_updates}], exhausted),
                         "one tenant update, conditional row parity")
