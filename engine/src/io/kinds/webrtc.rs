// SPDX-License-Identifier: Apache-2.0
//! WebRTC with Opus, 48 kHz stereo. An input is a WHIP endpoint (RFC 9725), to which one
//! sender at a time sends. An output is a WHEP endpoint (draft-ietf-wish-whep), at which any
//! number of listeners listen. Each has one address, one port for TCP and UDP, one token and
//! one thread. Everything stays in the local network: there is no STUN, no TURN, no relay,
//! and other addresses are ignored.
// The clock of the engine is read only on Linux so far.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

#[cfg(target_os = "linux")]
mod clock;
mod crypto;
#[cfg(target_os = "linux")]
mod endpoint;
mod http;
mod sdp;
mod settings;
#[cfg(target_os = "linux")]
mod sound;

use crate::io::Registry;

#[cfg(target_os = "linux")]
pub(super) fn register(registry: &mut Registry) {
    const WEBRTC: crate::io::Reason = crate::io::Reason::new("webrtc");
    registry.add_input(WEBRTC, endpoint::Whip);
    registry.add_output(WEBRTC, endpoint::Whep);
}

#[cfg(not(target_os = "linux"))]
pub(super) fn register(_: &mut Registry) {}
