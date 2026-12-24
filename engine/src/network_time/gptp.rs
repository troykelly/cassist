// SPDX-License-Identifier: Apache-2.0
//! gPTP (IEEE 802.1AS), the clock of AVB and Milan. Only to follow, never as a master.
//!
//! It goes from one device to its neighbour over plain Ethernet, and each neighbour first has
//! to find out how far the other one is. So this side asks for that and also answers. No
//! sockets and no clocks in here.

#![allow(dead_code, reason = "the sockets are not built yet")]

mod follower;
mod line;
mod message;
mod peer;
