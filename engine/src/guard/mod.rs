// SPDX-License-Identifier: Apache-2.0
//! What keeps the engine's key and its pairings safe: the closed folder, the limits of helper
//! programs, the sockets that systemd passes, network control, and the owner's commands.
//!
//! The local player uses it today, and the router will. Until the player is gone, both lend
//! each other their names here and in `local_player/mod.rs`.

pub(crate) mod addresses;
pub(crate) mod announce;
pub(crate) mod confine;
pub(crate) mod confirm;
pub(crate) mod identity;
pub(crate) mod lan;
pub(crate) mod listener;
pub(crate) mod owner;
pub(crate) mod stopped;

use crate::local_player::{
    audio, backup, client, listens_everywhere, private_address, protocol, server, volume,
    LanListener, LanOptions,
};
#[cfg(test)]
use crate::local_player::{fixture, Scratch};
