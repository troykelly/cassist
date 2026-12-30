// SPDX-License-Identifier: Apache-2.0
//! The time of day of this computer. Not for sound: somebody can set it at any moment.

use crate::io::RawTime;
use std::{io, time::SystemTime};

/// An older time stamp is not believed: the time of day was set.
const OLDEST_NS: u64 = 1_000_000_000;

/// Nanoseconds since the start of 1970.
pub(super) fn utc_now() -> io::Result<u64> {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let since = since.map_err(io::Error::other)?;
    u64::try_from(since.as_nanos()).map_err(io::Error::other)
}

/// The local time of a time stamp of the kernel, which is in the time of day. That can be set at any
/// moment, so only the age counts, and only if it is a possible one.
#[cfg(target_os = "linux")]
pub(super) fn local_of(stamp_ns: u64) -> io::Result<Option<u64>> {
    let before = RawTime::now().ns();
    let now = utc_now()?;
    let after = RawTime::now().ns();
    Ok(local_at(stamp_ns, now, before + (after - before) / 2))
}

fn local_at(stamp_ns: u64, now_ns: u64, local_ns: u64) -> Option<u64> {
    let age = now_ns.checked_sub(stamp_ns);
    local_ns.checked_sub(age.filter(|age| *age < OLDEST_NS)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_stamp_counts_only_if_its_age_is_possible() {
        const DAY: u64 = 1_800_000_000_000_000_000;
        assert_eq!(local_at(DAY - 70, DAY, 5_000), Some(4_930));
        // The time of day was set forward or back since then.
        assert_eq!(local_at(DAY - OLDEST_NS, DAY, 5 * OLDEST_NS), None);
        assert_eq!(
            local_at(DAY - 65_536 * OLDEST_NS, DAY, 70_000 * OLDEST_NS),
            None
        );
        assert_eq!(local_at(DAY + 1, DAY, 5_000), None);
        let now = RawTime::now().ns();
        let local = local_of(utc_now().unwrap()).unwrap();
        // This very test can stand still, or the time of day be set right here.
        assert!(local.is_none_or(|local| local >= now - OLDEST_NS));
    }
}
