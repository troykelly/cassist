#!/usr/bin/env python3
"""Refuse unless the tests with the real player ran completely, on this commit.

Reads what the jobs of ha-real-player.yml say from the environment. A result
that is missing counts as a failure, so that "did not run" is never green.
"""

import os
import re
import sys

VERSIONS = ("2026_12_2", "2026_10_4")
MINIMUM = 35  # for each version; as in test_real_engine.py


def faults(environment):
    """What is wrong, in words; nothing if all is well."""
    found = [f"job {job}: {environment.get(f'RESULT_{job}') or 'no result'}"
             for job in ("ENGINE", *VERSIONS) if environment.get(f"RESULT_{job}") != "success"]
    commit, expected = environment.get("COMMIT", ""), environment.get("EXPECTED_COMMIT", "")
    if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", commit) or commit != expected:
        found.append(f"tested commit {commit or 'unknown'}, expected {expected or 'unknown'}")
    for version in VERSIONS:
        run, skipped = (environment.get(f"{name}_{version}", "") for name in ("TESTS_RUN", "TESTS_SKIPPED"))
        if not re.fullmatch(r"[0-9]{1,6}", run) or int(run) < MINIMUM:
            found.append(f"{version}: {run or 'no number of'} tests, at least {MINIMUM} needed")
        if skipped != "0":
            found.append(f"{version}: {skipped or 'an unknown number of'} tests skipped")
    return found


if __name__ == "__main__":
    wrong = faults(os.environ)
    for one in wrong:
        print(f"::error title=Tests with the real player::{one}")
    sys.exit(bool(wrong))
