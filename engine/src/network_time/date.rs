// SPDX-License-Identifier: Apache-2.0
//! The time of day of this computer. Not for sound: somebody can set it at any moment.

use std::{io, time::SystemTime};

/// Nanoseconds since the start of 1970.
pub(super) fn utc_now() -> io::Result<u64> {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let since = since.map_err(io::Error::other)?;
    u64::try_from(since.as_nanos()).map_err(io::Error::other)
}
