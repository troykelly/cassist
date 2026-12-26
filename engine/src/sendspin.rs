// SPDX-License-Identifier: Apache-2.0
//! Sendspin, an open protocol of the Open Home Foundation for music in several rooms.
//! See `engine/sendspin.md`, which also names the edition of the specification, and what is
//! there so far.
//!
//! Numbers such as §10.7 are the sections of that edition. **Nothing in the engine uses this
//! yet.**

pub mod clock;
pub mod connection;
pub mod noise;
pub mod pairing;
pub mod rules;
#[cfg(target_os = "linux")]
pub mod store;
pub mod wire;
