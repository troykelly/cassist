// SPDX-License-Identifier: Apache-2.0
//! What the player and its speakers agree on without asking each other.
//!
//! The owner names one address and port of the player's computer. Music comes from
//! there by multicast, as RTP with L16 stereo. The port after it answers questions
//! about the [`shared_time`](crate::shared_time).

use crate::{
    rtp::{Error, Group, Interface, L16},
    shared_time::SAMPLE_RATE,
};
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
};

/// From the range for one site. All players share it: a speaker takes only what
/// comes from the address and port of its own.
pub const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 67, 83);
pub const PAYLOAD_TYPE: u8 = 96;
/// 5 ms.
pub const PACKET_FRAMES: usize = 240;
/// Each packet is sent this long before its first sample is due. It has to cover
/// the network and everything a speaker queues for its sound card.
pub const LEAD_NS: u64 = 500_000_000;

/// The stream of one player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Address(SocketAddrV4);

impl Address {
    /// `None` unless it is a private IPv4 address and two unprivileged ports.
    pub fn new(address: SocketAddr) -> Option<Self> {
        let SocketAddr::V4(address) = address else {
            return None;
        };
        let ip = address.ip();
        let private = ip.is_private() || ip.is_loopback() || ip.is_link_local();
        (private && (1024..u16::MAX).contains(&address.port())).then_some(Self(address))
    }

    /// Where the music comes from.
    pub fn music(self) -> SocketAddr {
        self.0.into()
    }

    /// Where questions about the time go. A port of its own, so that answers to
    /// strangers cannot use up the room for music that waits to be sent.
    pub fn time(self) -> SocketAddr {
        SocketAddrV4::new(*self.0.ip(), self.0.port() + 1).into()
    }

    /// The group, seen from the network interface with the address `local`.
    pub fn group(self, local: Ipv4Addr) -> io::Result<Group> {
        Group::new((GROUP, self.0.port()).into(), Interface::V4(local))
    }
}

pub fn format() -> Result<L16, Error> {
    L16::new(PAYLOAD_TYPE, SAMPLE_RATE, 2, PACKET_FRAMES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_private_addresses_with_two_ports() {
        for (address, taken) in [
            ("192.168.1.20:5004", true),
            ("127.0.0.1:1024", true),
            ("10.0.0.1:65534", true),
            ("10.0.0.1:65535", false),
            ("10.0.0.1:1023", false),
            ("0.0.0.0:5004", false),
            ("192.0.2.1:5004", false),
            ("239.255.67.83:5004", false),
            ("[fd00::1]:5004", false),
        ] {
            let address = Address::new(address.parse().unwrap());
            assert_eq!(address.is_some(), taken, "{address:?}");
        }
        let address = Address::new("10.0.0.1:5004".parse().unwrap()).unwrap();
        assert_eq!(address.music(), "10.0.0.1:5004".parse().unwrap());
        assert_eq!(address.time(), "10.0.0.1:5005".parse().unwrap());
        assert!(address.group(Ipv4Addr::new(10, 0, 0, 2)).is_ok());
        assert!(format().is_ok());
    }
}
