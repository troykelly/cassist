// SPDX-License-Identifier: Apache-2.0
//! Sendspin, an open protocol of the Open Home Foundation for music in several rooms.
//! See `engine/sendspin.md`, which also names the edition of the specification.
//!
//! Numbers such as §10.7 are the sections of that edition. **Nothing in the engine uses this
//! yet:** so far there are the messages and the clock of a client.

pub mod clock;
pub mod wire;
