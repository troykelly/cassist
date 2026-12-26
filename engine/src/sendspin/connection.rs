// SPDX-License-Identifier: Apache-2.0
//! What may come and go on a connection now, for both sides (§8 to §10, §15). Only the order: no
//! network, clock or encryption, and no sound.
//!
//! A [`Fault`](super::wire::Fault) means: close the connection.

mod client;
mod server;
#[cfg(test)]
mod tests;

pub use client::{Applied, Client};
pub use server::{Server, Sound};

use super::wire::{Role, Set, Stream};

fn role_of(stream: Stream) -> Role {
    match stream {
        Stream::Player => Role::Player,
        Stream::Artwork => Role::Artwork,
        Stream::Visualizer => Role::Visualizer,
    }
}

/// Those streams that cannot go on with these roles, and without playback.
fn lost(streams: Set<Stream>, roles: Set<Role>, plays: bool) -> Set<Stream> {
    let mut lost = Set::default();
    for stream in streams.iter() {
        if !roles.has(role_of(stream)) || !plays && stream != Stream::Artwork {
            lost.add(stream);
        }
    }
    lost
}
