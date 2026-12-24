// SPDX-License-Identifier: Apache-2.0
//! Who is at home, and may talk to the listener at all. Decided before TLS, from what
//! this computer knows about its own network, and never from anything that a client says.
//!
//! - **Private IPv4 and unique local IPv6:** home if the sender is in a network that is
//!   directly connected to a card of this computer.
//! - **Link-local:** home on the card that it came in by.
//! - **Public IPv6:** many phones prefer it at home. It counts only within a directly
//!   connected prefix of 64 bits or longer, if the connection came to an address of that
//!   same card, and the card also has a private address. On a rented server, a directly
//!   connected public network belongs to strangers.
//! - **Public IPv4 neighbours** never count, for the same reason.
//! - **VPNs, mobile and other cards that are no Ethernet or Wi-Fi, and bridges that hold
//!   only containers** never count. Neither
//!   does anything behind a router, until the owner adds that network.
//!
//! Being at home allows nothing but a handshake. Every request still needs its pairing.
//!
//! Known limit: a rented server with a private network on the same card as its public
//! one looks like a home. Its neighbours could then try a handshake.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::Path,
};

/// Of Linux, for `/sys/class/net/*/type` and `flags`, and `/proc/net/ipv6_route`.
const ETHERNET: u32 = 1;
const POINT_TO_POINT: u32 = 0x10;
const LOOPBACK: u32 = 0x8;
const ROUTE_UP: u32 = 0x1;
const ROUTE_GATEWAY: u32 = 0x2;
const ROUTE_REJECT: u32 = 0x200;
const ROUTE_LOCAL: u32 = 0x8000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Network {
    address: IpAddr,
    length: u8,
}

impl Network {
    /// `None` if the prefix is longer than the address.
    pub(super) fn new(address: IpAddr, length: u8) -> Option<Self> {
        let most = if address.is_ipv4() { 32 } else { 128 };
        (length <= most).then_some(Self { address, length })
    }

    fn contains(&self, other: IpAddr) -> bool {
        let same = |own: u128, other: u128, bits: u8| {
            // The bits that belong to a single computer.
            let host = u32::from(bits - self.length);
            own.checked_shr(host) == other.checked_shr(host)
        };
        match (self.address, other) {
            (IpAddr::V4(own), IpAddr::V4(other)) => {
                same(u32::from(own).into(), u32::from(other).into(), 32)
            }
            (IpAddr::V6(own), IpAddr::V6(other)) => same(own.into(), other.into(), 128),
            _ => false,
        }
    }
}

#[derive(Debug, Default)]
struct Card {
    index: u32,
    /// Ethernet or Wi-Fi with hardware behind it, and no tunnel.
    is_local: bool,
    /// Directly connected, so without a router in between.
    networks: Vec<Network>,
    /// Its own IPv6 addresses.
    addresses: Vec<Ipv6Addr>,
}

impl Card {
    fn has_private_address(&self) -> bool {
        // A network of IPv4 is only listed for a card that has an address in it.
        let v4 = self.networks.iter().any(|network| match network.address {
            IpAddr::V4(address) => address.is_private(),
            IpAddr::V6(_) => false,
        });
        v4 || self.addresses.iter().any(Ipv6Addr::is_unique_local)
    }
}

/// The network of this computer at one moment.
#[derive(Debug, Default)]
pub(super) struct Home {
    cards: Vec<Card>,
    /// What the owner added.
    added: Vec<Network>,
}

impl Home {
    /// Reads it again. What cannot be read is left out, so fewer are at home then.
    pub(super) fn look(added: Vec<Network>) -> Self {
        let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
        let number = |name: &str, what: &str| {
            let path = Path::new("/sys/class/net").join(name).join(what);
            let text = std::fs::read_to_string(path).ok()?;
            let text = text.trim();
            match text.strip_prefix("0x") {
                Some(digits) => u32::from_str_radix(digits, 16).ok(),
                None => text.parse().ok(),
            }
        };
        let describe = |name: &str| {
            let is_real = is_real(Path::new("/sys/class/net"), name, 0);
            Some(Description {
                index: number(name, "ifindex")?,
                kind: number(name, "type")?,
                flags: number(name, "flags")?,
                is_real,
            })
        };
        Self::parse(
            &read("/proc/net/route"),
            &read("/proc/net/ipv6_route"),
            &read("/proc/net/if_inet6"),
            describe,
            added,
        )
    }

    fn parse(
        v4: &str,
        v6: &str,
        addresses: &str,
        describe: impl Fn(&str) -> Option<Description>,
        added: Vec<Network>,
    ) -> Self {
        let mut cards = HashMap::<&str, Card>::new();
        for (name, network) in v4.lines().skip(1).filter_map(route_v4) {
            cards.entry(name).or_default().networks.push(network);
        }
        for (name, network) in v6.lines().filter_map(route_v6) {
            cards.entry(name).or_default().networks.push(network);
        }
        for (name, address) in addresses.lines().filter_map(own_v6) {
            cards.entry(name).or_default().addresses.push(address);
        }
        let cards = cards.into_iter().filter_map(|(name, mut card)| {
            let found = describe(name)?;
            card.index = found.index;
            card.is_local = found.kind == ETHERNET
                && found.flags & (POINT_TO_POINT | LOOPBACK) == 0
                && found.is_real;
            Some(card)
        });
        Self {
            cards: cards.collect(),
            added,
        }
    }

    /// `own` is the address of this computer that the connection came to.
    pub(super) fn admits(&self, peer: SocketAddr, own: SocketAddr) -> bool {
        let (sender, reached) = (peer.ip().to_canonical(), own.ip().to_canonical());
        if sender.is_loopback() {
            return true;
        }
        if self.added.iter().any(|network| network.contains(sender)) {
            return true;
        }
        let mut cards = self.cards.iter().filter(|card| card.is_local);
        let is_connected = |card: &Card, longest_host: u8| {
            card.networks.iter().any(|network| {
                let bits = if network.address.is_ipv4() { 32 } else { 128 };
                bits - network.length <= longest_host && network.contains(sender)
            })
        };
        match sender {
            IpAddr::V4(address) if address.is_private() || address.is_link_local() => {
                cards.any(|card| is_connected(card, 32))
            }
            IpAddr::V4(_) => false,
            IpAddr::V6(address) if address.is_unicast_link_local() => {
                let scope = match peer {
                    SocketAddr::V6(peer) => peer.scope_id(),
                    SocketAddr::V4(_) => 0,
                };
                scope != 0 && cards.any(|card| card.index == scope)
            }
            IpAddr::V6(address) if address.is_unique_local() => {
                cards.any(|card| is_connected(card, 64))
            }
            IpAddr::V6(_) => cards.any(|card| {
                let is_reached = |own: &Ipv6Addr| reached == IpAddr::V6(*own);
                is_connected(card, 64)
                    && card.has_private_address()
                    && card.addresses.iter().any(is_reached)
            }),
        }
    }
}

struct Description {
    index: u32,
    kind: u32,
    flags: u32,
    /// There is hardware behind it, see `is_real`.
    is_real: bool,
}

/// Whether there is hardware behind a card, or behind one that it is built on, as with a
/// VLAN, a bond, or a bridge that holds a real card. Some tunnels call themselves
/// Ethernet, and a bridge for containers has only virtual cards. What cannot be told is
/// not real, so fewer are at home then.
fn is_real(cards: &Path, name: &str, depth: usize) -> bool {
    const MAX_DEPTH: usize = 4;
    let card = cards.join(name);
    if card.join("device").exists() {
        return true;
    }
    if depth == MAX_DEPTH || card.join("tun_flags").exists() {
        return false;
    }
    let entries = std::fs::read_dir(&card).into_iter().flatten().flatten();
    let names = entries.filter_map(|entry| entry.file_name().into_string().ok());
    let mut below = names.filter_map(|name| name.strip_prefix("lower_").map(str::to_owned));
    below.any(|name| is_real(cards, &name, depth + 1))
}

/// `eth0 0001A8C0 00000000 0001 0 0 100 00FFFFFF ...`: the bytes as they are in memory.
fn route_v4(line: &str) -> Option<(&str, Network)> {
    let fields: Vec<_> = line.split_whitespace().collect();
    let number = |at: usize| u32::from_str_radix(fields.get(at)?, 16).ok();
    let (target, gateway, flags, mask) = (number(1)?, number(2)?, number(3)?, number(7)?);
    let mask = u32::from_be_bytes(mask.to_ne_bytes());
    let is_whole = mask.leading_ones() + mask.trailing_zeros() == 32;
    // A route for a single computer says nothing about its neighbours.
    let is_network = is_whole && (1..32).contains(&mask.leading_ones());
    if !is_network || !is_direct(flags) || gateway != 0 {
        return None;
    }
    let target = Ipv4Addr::from(target.to_ne_bytes());
    let length = u8::try_from(mask.leading_ones()).ok()?;
    Some((fields[0], Network::new(target.into(), length)?))
}

/// Target, its length, source, its length, router, metric, two counters, flags, name.
fn route_v6(line: &str) -> Option<(&str, Network)> {
    let fields: Vec<_> = line.split_whitespace().collect();
    let address = |at: usize| u128::from_str_radix(fields.get(at)?, 16).ok();
    let (target, router) = (Ipv6Addr::from(address(0)?), address(4)?);
    let length = u8::from_str_radix(fields.get(1)?, 16).ok()?;
    let flags = u32::from_str_radix(fields.get(8)?, 16).ok()?;
    let name = fields.get(9)?;
    if !is_direct(flags) || router != 0 || !(1..128).contains(&length) || target.is_multicast() {
        return None;
    }
    Some((name, Network::new(target.into(), length)?))
}

fn is_direct(flags: u32) -> bool {
    flags & ROUTE_UP != 0 && flags & (ROUTE_GATEWAY | ROUTE_REJECT | ROUTE_LOCAL) == 0
}

/// Address, number of the card, length, scope, flags, name.
fn own_v6(line: &str) -> Option<(&str, Ipv6Addr)> {
    let fields: Vec<_> = line.split_whitespace().collect();
    let address = u128::from_str_radix(fields.first()?, 16).ok()?;
    Some((fields.get(5)?, address.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cards with their own addresses, written as `NAME ADDRESS/LENGTH`.
    fn home(cards: &[(&str, &str)], added: &[&str]) -> Home {
        let network = |text: &str| {
            let (address, length) = text.split_once('/').unwrap();
            let address: IpAddr = address.parse().unwrap();
            (address, length.parse::<u8>().unwrap())
        };
        let (mut v4, mut v6, mut own) = (String::from("Iface\n"), String::new(), String::new());
        for (name, text) in cards {
            match network(text) {
                (IpAddr::V4(address), length) => {
                    let mask = u32::MAX << (32 - u32::from(length));
                    let bytes = |value: u32| u32::from_ne_bytes(value.to_be_bytes());
                    let (target, mask) = (bytes(u32::from(address) & mask), bytes(mask));
                    v4 += &format!(
                        "{name}\t{target:08X}\t00000000\t0001\t0\t0\t0\t{mask:08X}\t0\t0\t0\n"
                    );
                    v4 += &format!(
                        "{name}\t00000000\t{target:08X}\t0003\t0\t0\t0\t00000000\t0\t0\t0\n"
                    );
                }
                (IpAddr::V6(address), length) => {
                    let whole = u128::from(address);
                    let target = whole & (u128::MAX << (128 - u32::from(length)));
                    let (zero, router) =
                        ("0".repeat(32), format!("{:032x}", 0xfe80_u128 << 112 | 1));
                    v6 += &format!(
                        "{target:032x} {length:02x} {zero} 00 {zero} 100 1 0 00000001 {name}\n"
                    );
                    v6 += &format!("{whole:032x} 80 {zero} 00 {zero} 0 1 0 80200001 {name}\n");
                    v6 += &format!("{zero} 00 {zero} 00 {router} 400 1 0 00000003 {name}\n");
                    own += &format!("{whole:032x} 02 {length:02x} 00 80 {name}\n");
                }
            }
        }
        let describe = |name: &str| {
            let (index, kind, flags) = match name {
                "lo" => (1, 772, 0x9),
                "eth0" => (2, 1, 0x1003),
                "wlan0" => (3, 1, 0x1003),
                "docker0" => (4, 1, 0x1003),
                "eth0.20" => (5, 1, 0x1003),
                "wg0" => (6, 65534, 0x91),
                "ppp0" => (7, 512, 0x10d1),
                "tap0" => (8, 1, 0x1003),
                "wwan0" => (9, 519, 0x10c1),
                _ => return None,
            };
            let is_real = !matches!(name, "tap0" | "docker0");
            Some(Description {
                index,
                kind,
                flags,
                is_real,
            })
        };
        let added = added.iter().map(|text| {
            let (address, length) = network(text);
            Network::new(address, length).unwrap()
        });
        Home::parse(&v4, &v6, &own, describe, added.collect())
    }

    fn admits(home: &Home, peer: &str, own: &str) -> bool {
        let address = |text: &str| -> SocketAddr {
            text.parse()
                .unwrap_or_else(|_| SocketAddr::new(text.parse().unwrap(), 5000))
        };
        home.admits(address(peer), address(own))
    }

    #[test]
    fn an_ordinary_home() {
        let home = home(
            &[
                ("eth0", "192.168.1.20/24"),
                ("eth0", "2001:db8:1:2::20/64"),
                ("eth0", "fe80::20/64"),
            ],
            &[],
        );
        let v4 = "192.168.1.20";
        for (peer, own, expected) in [
            ("192.168.1.77", v4, true),
            ("::ffff:192.168.1.77", "::ffff:192.168.1.20", true),
            ("127.0.0.1", "127.0.0.1", true),
            ("::1", "::1", true),
            ("2001:db8:1:2::77", "2001:db8:1:2::20", true),
            ("[fe80::77%2]:5000", "[fe80::20%2]:8443", true),
            // Another card, or none.
            ("[fe80::77%3]:5000", "[fe80::20%2]:8443", false),
            ("[fe80::77]:5000", "[fe80::20%2]:8443", false),
            // Behind a router, however private.
            ("192.168.2.77", v4, false),
            ("10.0.0.1", v4, false),
            ("fd00::77", "2001:db8:1:2::20", false),
            // From outside.
            ("203.0.113.9", v4, false),
            ("::ffff:203.0.113.9", "::ffff:192.168.1.20", false),
            ("2001:db8:1:3::77", "2001:db8:1:2::20", false),
            ("2001:db8:9::1", "2001:db8:1:2::20", false),
        ] {
            assert_eq!(admits(&home, peer, own), expected, "{peer}");
        }
    }

    /// The provider changes the prefix. The old one may stay for a while.
    #[test]
    fn a_new_prefix_counts_as_soon_as_it_is_read() {
        let v4 = ("eth0", "192.168.1.20/24");
        let before = home(&[v4, ("eth0", "2001:db8:1:2::20/64")], &[]);
        let after = home(&[v4, ("eth0", "2001:db8:7:7::20/64")], &[]);
        let (peer, own) = ("2001:db8:7:7::77", "2001:db8:7:7::20");
        assert!(!admits(&before, peer, own) && admits(&after, peer, own));
        assert!(!admits(&after, "2001:db8:1:2::77", own));
    }

    #[test]
    fn a_rented_server_has_no_home() {
        let server = home(
            &[("eth0", "203.0.113.20/24"), ("eth0", "2001:db8:1:2::20/64")],
            &[],
        );
        assert!(!admits(&server, "203.0.113.77", "203.0.113.20"));
        assert!(!admits(&server, "2001:db8:1:2::77", "2001:db8:1:2::20"));
        assert!(admits(&server, "127.0.0.1", "127.0.0.1"));
        // Its private network is on another card, which does not help the public one.
        let two = home(
            &[
                ("eth0", "203.0.113.20/24"),
                ("eth0", "2001:db8:1:2::20/64"),
                ("wlan0", "10.0.0.5/16"),
            ],
            &[],
        );
        assert!(!admits(&two, "2001:db8:1:2::77", "2001:db8:1:2::20"));
        assert!(!admits(&two, "203.0.113.77", "203.0.113.20"));
        assert!(admits(&two, "10.0.9.9", "10.0.0.5"));
        // A wider prefix is the network of a provider.
        let wide = home(
            &[("eth0", "192.168.1.20/24"), ("eth0", "2001:db8::20/48")],
            &[],
        );
        assert!(!admits(&wide, "2001:db8:0:9::1", "2001:db8::20"));
    }

    #[test]
    fn two_cards_vlans_and_containers() {
        let home = home(
            &[
                ("eth0", "192.168.1.20/24"),
                ("eth0", "2001:db8:1:2::20/64"),
                ("eth0.20", "192.168.20.1/24"),
                ("wlan0", "192.168.9.20/24"),
                ("wlan0", "2001:db8:1:9::20/64"),
                ("docker0", "172.17.0.1/16"),
            ],
            &[],
        );
        for peer in ["192.168.1.7", "192.168.20.7", "192.168.9.7"] {
            assert!(admits(&home, peer, "192.168.1.20"), "{peer}");
        }
        assert!(!admits(&home, "192.168.21.7", "192.168.1.20"));
        // A container, until the owner adds its network.
        assert!(!admits(&home, "172.17.0.2", "172.17.0.1"));
        // A public sender only at the card that it is connected to.
        assert!(admits(&home, "2001:db8:1:9::7", "2001:db8:1:9::20"));
        assert!(!admits(&home, "2001:db8:1:9::7", "2001:db8:1:2::20"));
    }

    #[test]
    fn tunnels_count_only_if_the_owner_adds_them() {
        let cards = [
            ("wg0", "10.8.0.1/24"),
            ("ppp0", "10.9.0.1/24"),
            ("tap0", "10.10.0.1/24"),
            ("wwan0", "10.11.0.1/24"),
            ("unknown", "10.12.0.1/24"),
        ];
        let peers = [
            "10.8.0.7",
            "10.9.0.7",
            "10.10.0.7",
            "10.11.0.7",
            "10.12.0.7",
        ];
        let alone = home(&cards, &[]);
        for peer in peers {
            assert!(!admits(&alone, peer, "10.8.0.1"), "{peer}");
        }
        let added = home(&cards, &["10.8.0.0/24", "192.168.50.0/24"]);
        assert!(admits(&added, "10.8.0.7", "10.8.0.1"));
        assert!(admits(&added, "192.168.50.3", "10.8.0.1"));
        assert!(!admits(&added, "10.9.0.7", "10.8.0.1"));
    }

    #[test]
    fn a_card_needs_hardware_somewhere_below_it() {
        let scratch = crate::local_player::Scratch::new();
        let make = |path: &str| std::fs::create_dir_all(scratch.0.join(path)).unwrap();
        for path in [
            "eth0/device",
            "eth0.20/lower_eth0",
            "bond0/lower_eth0",
            "br0/lower_bond0",
            "br0/lower_veth1",
            "docker0/lower_veth1",
            "veth1",
            "gretap0",
            "tap0/tun_flags",
            "tap0/lower_eth0",
            "ring1/lower_ring2",
            "ring2/lower_ring1",
        ] {
            make(path);
        }
        for (name, expected) in [
            ("eth0", true),
            ("eth0.20", true),
            ("bond0", true),
            ("br0", true),
            ("docker0", false),
            ("veth1", false),
            ("gretap0", false),
            ("tap0", false),
            // Built on each other, which must end.
            ("ring1", false),
            ("missing", false),
        ] {
            assert_eq!(is_real(&scratch.0, name, 0), expected, "{name}");
        }
    }

    #[test]
    fn nothing_known_means_nobody() {
        for text in [
            "",
            "nonsense",
            "a b c d e f g h i j",
            "\u{e9} 1 2 3 4 5 6 7 8 9",
        ] {
            let home = Home::parse(text, text, text, |_| None, Vec::new());
            assert!(!admits(&home, "192.168.1.7", "192.168.1.20"));
            assert!(admits(&home, "127.0.0.1", "127.0.0.1"));
        }
        let everybody = Network::new([0, 0, 0, 0].into(), 0).unwrap();
        assert!(everybody.contains([203, 0, 113, 9].into()));
        assert!(Network::new([0, 0, 0, 0].into(), 33).is_none());
        let _ = Home::look(Vec::new());
    }
}
