//! Linux synthetic acquisition tests, without an engine dependency or runtime.
#![forbid(unsafe_code)]

// Compile the actual implementation and its existing monotonic clock helper
// in an isolated fixture. No copy, alternate parser, or alternate clock.
#[cfg(all(test, target_os = "linux"))]
#[path = "../../../engine/src/broadcast_clock/ptp/linux/association.rs"]
mod association;
#[cfg(all(test, target_os = "linux"))]
#[path = "../../../engine/src/broadcast_clock/ptp/linux/sample.rs"]
mod sample;
