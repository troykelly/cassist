// SPDX-License-Identifier: Apache-2.0
//! Configured generic L16 multicast output; no RTSP or reference clock.
use crate::io::Registry;

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod output;

pub(super) fn register(_registry: &mut Registry) {
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    _registry.add_output(crate::io::Reason::new("rtp"), output::Kind);
}
