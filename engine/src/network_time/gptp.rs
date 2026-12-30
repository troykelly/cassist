// SPDX-License-Identifier: Apache-2.0
//! gPTP (IEEE 802.1AS), the clock of AVB and Milan. Only to follow, never as a master.
//!
//! It goes from one device to its neighbour over plain Ethernet, and each neighbour first has
//! to find out how far the other one is. So this side asks for that and also answers. Only
//! [`run`] has a socket and reads clocks.

mod card;
mod follower;
mod line;
mod message;
mod peer;
mod run;

pub use follower::Status as GptpStatus;
pub use message::Announce as GptpAnnounce;
pub use peer::{Link, Neighbour};
pub use run::GptpSettings;
pub(super) use run::{clear_shown, follow, shown, Shown};
