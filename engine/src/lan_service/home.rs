// SPDX-License-Identifier: Apache-2.0
//! Who is at home, and may talk to the listener at all. Decided before TLS, from what this
//! computer knows about its own network, and never from anything that a client says.
//!
//! - **Private IPv4 and unique local IPv6:** home if the sender is in a network that is
//!   directly connected to a card of this computer.
//! - **Link-local:** home on the card that it came in by.
//! - **Public IPv6:** many phones prefer it at home. It counts only within a directly
//!   connected prefix of 64 bits or longer, if the connection came to an address of that
//!   same card, and the card has a private address and no public IPv4 address. On a rented
//!   server, a directly connected public network belongs to strangers.
//! - **Public IPv4 neighbours** never count, for the same reason.
//! - **Tunnels, mobile cards and bridges that hold only containers** never count. Neither
//!   does anything behind a router, until the owner adds that network.
//!
//! Being at home allows nothing but a handshake. Every request still needs its pairing.
//!
//! Known limit: a rented server whose card has a private IPv4 address and a public IPv6
//! network, but no public IPv4 address, looks like a home. Its neighbours could then try a
//! handshake.
//!
//! Another one: a VPN set up by hand, whose own table is asked first and has only a default
//! route, is not seen. Its devices count as home if they have addresses of the home network.
//! `wg-quick` and Tailscale do not do that.
#![cfg(target_os = "linux")]
use crate::cards::{Card, Cards};
use std::{
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Network {
    address: IpAddr,
    length: u8,
}

impl Network {
    /// `None` if the prefix is longer than the address.
    pub(super) fn new(address: IpAddr, length: u8) -> Option<Self> {
        (length <= bits(address)).then_some(Self { address, length })
    }

    pub(super) fn length(self) -> u8 {
        self.length
    }

    /// Without the bits that belong to a single computer.
    pub(super) fn cleared(self) -> Self {
        let host = u32::from(bits(self.address) - self.length);
        let address = match self.address {
            IpAddr::V4(own) => {
                IpAddr::V4((u32::from(own) & u32::MAX.checked_shl(host).unwrap_or(0)).into())
            }
            IpAddr::V6(own) => {
                IpAddr::V6((u128::from(own) & u128::MAX.checked_shl(host).unwrap_or(0)).into())
            }
        };
        Self { address, ..self }
    }

    /// Whether all of `other` lies in it.
    pub(super) fn covers(&self, other: Self) -> bool {
        self.length <= other.length && self.contains(other.address)
    }

    pub(super) fn contains(&self, other: IpAddr) -> bool {
        // The bits that belong to a single computer.
        let host = u32::from(bits(self.address) - self.length);
        let same = |own: u128, other: u128| own.checked_shr(host) == other.checked_shr(host);
        match (self.address, other) {
            (IpAddr::V4(own), IpAddr::V4(other)) => {
                same(u32::from(own).into(), u32::from(other).into())
            }
            (IpAddr::V6(own), IpAddr::V6(other)) => same(own.into(), other.into()),
            _ => false,
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.address, self.length)
    }
}

fn bits(address: IpAddr) -> u8 {
    match address {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    }
}

/// Private IPv4 or unique local IPv6.
pub(super) fn is_private(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => address.is_private(),
        IpAddr::V6(address) => address.is_unique_local(),
    }
}

/// Reached from the internet, or not known to be anything else. What providers use between
/// their customers counts too.
fn is_public(address: Ipv4Addr) -> bool {
    !address.is_private()
        && !address.is_link_local()
        && !address.is_loopback()
        && !address.is_unspecified()
}

/// Why somebody is not let in, for the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// The network of this computer could not be read yet.
    Unknown,
    /// A network that is not directly connected, and that the owner did not add.
    OtherNetwork,
    /// A neighbour with a public IPv6 address, but the card has a public IPv4 address.
    PublicCard,
}

/// Why somebody is let in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum By {
    /// It is this computer, or in a network of its own.
    Itself,
    /// In a network that the owner added, whatever else would let it in.
    Added,
}

/// Without a list of cards, only this computer gets in, whatever the owner added.
///
/// `added` are the networks of the owner. `own` is the address of this computer that the
/// connection came to.
pub(super) fn admit(
    cards: &Cards,
    added: &[Network],
    peer: SocketAddr,
    own: SocketAddr,
) -> Result<By, Refused> {
    let (sender, reached) = (peer.ip().to_canonical(), own.ip().to_canonical());
    // Nobody else can use the address that he calls: he would not get the answer.
    if sender.is_loopback() || sender == reached {
        return Ok(By::Itself);
    }
    let cards = cards.as_deref().ok_or(Refused::Unknown)?;
    if added.iter().any(|network| network.contains(sender)) {
        return Ok(By::Added);
    }
    // A link-local address belongs to one card. On another one, somebody else can have it, and
    // gets the answer too.
    let is_of_a_link = match sender {
        IpAddr::V4(address) => address.is_link_local(),
        IpAddr::V6(address) => address.is_unicast_link_local(),
    };
    let is_ours = || {
        let mut own = cards.iter().flat_map(|card| &card.addresses);
        !is_of_a_link && own.any(|own| own.address == sender)
    };
    match neighbour(cards, peer, sender, reached) {
        Err(_) if is_ours() => Ok(By::Itself),
        found => found.map(|()| By::Itself),
    }
}

/// Whether the sender is in a network that a card of this computer is connected to.
fn neighbour(
    cards: &[Card],
    peer: SocketAddr,
    sender: IpAddr,
    reached: IpAddr,
) -> Result<(), Refused> {
    let mut local = cards.iter().filter(|card| card.is_local());
    let found = match sender {
        IpAddr::V6(address) if address.is_unicast_link_local() => {
            let scope = match peer {
                SocketAddr::V6(peer) => peer.scope_id(),
                SocketAddr::V4(_) => 0,
            };
            scope != 0 && local.any(|card| card.index == scope)
        }
        IpAddr::V4(address) => {
            (address.is_private() || address.is_link_local())
                && local.any(|card| is_connected(card, sender))
        }
        IpAddr::V6(address) if address.is_unique_local() => {
            local.any(|card| is_connected(card, sender))
        }
        IpAddr::V6(_) => {
            let has_reached = |card: &&Card| card.addresses.iter().any(|a| a.address == reached);
            let card = local
                .filter(has_reached)
                .find(|card| is_connected(card, sender));
            let Some(card) = card else {
                return Err(Refused::OtherNetwork);
            };
            if has_public_v4(card) {
                return Err(Refused::PublicCard);
            }
            card.addresses.iter().any(|own| is_private(own.address))
        }
    };
    found.then_some(()).ok_or(Refused::OtherNetwork)
}

/// Asks the card, because a part of its network can lead elsewhere, such as into a tunnel.
/// Public IPv6 only within 64 bits or longer: a wider one is the network of a provider. There
/// can be both, so any network that has the sender counts.
fn is_connected(card: &Card, sender: IpAddr) -> bool {
    let shortest = if is_private(sender) || sender.is_ipv4() {
        1
    } else {
        64
    };
    let mut networks = card.networks.iter();
    card.network_of(sender).is_some()
        && networks.any(|network| network.length >= shortest && network.has(sender))
}

/// Whether a public IPv4 address keeps out neighbours who would otherwise be let in.
pub(super) fn shuts_out_neighbours(cards: &Cards) -> bool {
    let is_global = |address: IpAddr| match address {
        IpAddr::V4(_) => false,
        IpAddr::V6(v6) => !v6.is_unique_local() && !v6.is_unicast_link_local(),
    };
    let mut local = cards.iter().flat_map(|cards| cards.iter());
    local.any(|card| {
        let mut networks = card.networks.iter();
        card.is_local()
            && has_public_v4(card)
            && card.addresses.iter().any(|own| is_private(own.address))
            && networks.any(|network| is_global(network.address) && network.length >= 64)
    })
}

/// Some servers have it as a single address, so without a network.
fn has_public_v4(card: &Card) -> bool {
    let addresses = card.addresses.iter().map(|own| own.address);
    let networks = card.networks.iter().map(|network| network.address);
    addresses.chain(networks).any(|address| match address {
        IpAddr::V4(address) => is_public(address),
        IpAddr::V6(_) => false,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::cards;

    /// Cards with their own addresses, as `NAME ADDRESS/LENGTH`. Those with an index are
    /// real. Each address brings its network, but for a single one and link-local IPv6.
    pub(in crate::lan_service) fn cards(own: &[(&str, &str)]) -> Cards {
        let mut found: Vec<Card> = Vec::new();
        for (name, text) in own {
            let (index, local) = match *name {
                "eth0" => (2, true),
                "wlan0" => (3, true),
                "eth0.20" => (4, true),
                "lo" => (1, false),
                _ => (9, false),
            };
            let (address, length) = text.split_once('/').unwrap();
            let address: IpAddr = address.parse().unwrap();
            let length: u8 = length.parse().unwrap();
            let at = found.iter().position(|card| card.name == *name);
            let at = at.unwrap_or_else(|| {
                found.push(Card {
                    index,
                    name: (*name).into(),
                    up: 1,
                    addresses: Vec::new(),
                    networks: Vec::new(),
                    elsewhere: Vec::new(),
                    closed_by: None,
                    seen: if local {
                        cards::Seen::Home
                    } else {
                        cards::Seen::Tunnel
                    },
                });
                found.len() - 1
            });
            found[at].addresses.push(cards::Address {
                address,
                length,
                temporary: false,
                deprecated: false,
                up: 1,
            });
            let is_link = matches!(address, IpAddr::V6(v6) if v6.is_unicast_link_local());
            if length < bits(address) && !is_link {
                let host = u32::from(bits(address) - length);
                let network = match address {
                    IpAddr::V4(v4) => {
                        IpAddr::V4((u32::from(v4) & u32::MAX.checked_shl(host).unwrap_or(0)).into())
                    }
                    IpAddr::V6(v6) => IpAddr::V6(
                        (u128::from(v6) & u128::MAX.checked_shl(host).unwrap_or(0)).into(),
                    ),
                };
                found[at].networks.push(cards::Network {
                    address: network,
                    length,
                });
            }
        }
        Some(found.into())
    }

    fn check(cards: &Cards, added: &[&str], peer: &str, own: &str) -> Result<(), Refused> {
        let address = |text: &str| -> SocketAddr {
            text.parse()
                .unwrap_or_else(|_| SocketAddr::new(text.parse().unwrap(), 5000))
        };
        let added: Vec<_> = added
            .iter()
            .map(|text| {
                let (address, length) = text.split_once('/').unwrap();
                Network::new(address.parse().unwrap(), length.parse().unwrap()).unwrap()
            })
            .collect();
        admit(cards, &added, address(peer), address(own)).map(|_| ())
    }

    const OTHER: Result<(), Refused> = Err(Refused::OtherNetwork);

    #[test]
    fn an_ordinary_home() {
        let home = cards(&[
            ("lo", "127.0.0.1/8"),
            ("eth0", "192.168.1.20/24"),
            ("eth0", "2001:db8:1:2::20/64"),
            ("eth0", "fe80::20/64"),
        ]);
        let v4 = "192.168.1.20";
        for (peer, own, expected) in [
            ("192.168.1.77", v4, Ok(())),
            ("::ffff:192.168.1.77", "::ffff:192.168.1.20", Ok(())),
            ("127.0.0.1", "127.0.0.1", Ok(())),
            ("::1", "::1", Ok(())),
            (v4, v4, Ok(())),
            ("2001:db8:1:2::77", "2001:db8:1:2::20", Ok(())),
            ("[fe80::77%2]:5000", "[fe80::20%2]:8443", Ok(())),
            // Another card, or none.
            ("[fe80::77%3]:5000", "[fe80::20%2]:8443", OTHER),
            ("[fe80::77]:5000", "[fe80::20%2]:8443", OTHER),
            // Behind a router, however private.
            ("192.168.2.77", v4, OTHER),
            ("10.0.0.1", v4, OTHER),
            ("fd00::77", "2001:db8:1:2::20", OTHER),
            // From outside.
            ("203.0.113.9", v4, OTHER),
            ("::ffff:203.0.113.9", "::ffff:192.168.1.20", OTHER),
            ("2001:db8:1:3::77", "2001:db8:1:2::20", OTHER),
            ("2001:db8:9::1", "2001:db8:1:2::20", OTHER),
        ] {
            assert_eq!(check(&home, &[], peer, own), expected, "{peer}");
        }
    }

    /// The provider changes the prefix. The old one may stay for a while.
    #[test]
    fn a_new_prefix_counts_as_soon_as_it_is_known() {
        let v4 = ("eth0", "192.168.1.20/24");
        let before = cards(&[v4, ("eth0", "2001:db8:1:2::20/64")]);
        let after = cards(&[v4, ("eth0", "2001:db8:7:7::20/64")]);
        let (peer, own) = ("2001:db8:7:7::77", "2001:db8:7:7::20");
        assert_eq!(check(&before, &[], peer, own), OTHER);
        assert_eq!(check(&after, &[], peer, own), Ok(()));
        assert_eq!(check(&after, &[], "2001:db8:1:2::77", own), OTHER);
    }

    #[test]
    fn a_rented_server_has_no_home() {
        let (v6, neighbour) = ("2001:db8:1:2::20", "2001:db8:1:2::77");
        let network = ("eth0", "2001:db8:1:2::20/64");
        let only_v6 = cards(&[network]);
        assert_eq!(check(&only_v6, &[], neighbour, v6), OTHER);
        // Also if the card has a private address too, and however its public one is written.
        for public in ["203.0.113.20/24", "203.0.113.20/32", "100.64.3.4/32"] {
            let server = cards(&[network, ("eth0", "10.0.0.5/16"), ("eth0", public)]);
            let refused = check(&server, &[], neighbour, v6);
            assert_eq!(refused, Err(Refused::PublicCard), "{public}");
            assert_eq!(check(&server, &[], "203.0.113.77", "203.0.113.20"), OTHER);
            // Its private and link-local neighbours count as before.
            assert_eq!(check(&server, &[], "10.0.9.9", "10.0.0.5"), Ok(()));
            assert_eq!(
                check(&server, &[], "[fe80::7%2]:1", "[fe80::1%2]:1"),
                Ok(())
            );
            assert_eq!(check(&server, &[], "127.0.0.1", "127.0.0.1"), Ok(()));
        }
        // A private network on another card does not help the public one.
        let two = cards(&[network, ("wlan0", "10.0.0.5/16")]);
        assert_eq!(check(&two, &[], neighbour, v6), OTHER);
        assert_eq!(check(&two, &[], "10.0.9.9", "10.0.0.5"), Ok(()));
        // A wider prefix is the network of a provider.
        let wide = cards(&[("eth0", "192.168.1.20/24"), ("eth0", "2001:db8::20/48")]);
        assert_eq!(check(&wide, &[], "2001:db8:0:9::1", "2001:db8::20"), OTHER);
    }

    #[test]
    fn two_cards_vlans_and_containers() {
        let home = cards(&[
            ("eth0", "192.168.1.20/24"),
            ("eth0", "2001:db8:1:2::20/64"),
            ("eth0.20", "192.168.20.1/24"),
            ("wlan0", "192.168.9.20/24"),
            ("wlan0", "2001:db8:1:9::20/64"),
            ("docker0", "172.17.0.1/16"),
        ]);
        for peer in ["192.168.1.7", "192.168.20.7", "192.168.9.7"] {
            assert_eq!(check(&home, &[], peer, "192.168.1.20"), Ok(()), "{peer}");
        }
        assert_eq!(check(&home, &[], "192.168.21.7", "192.168.1.20"), OTHER);
        // A container, until the owner adds its network.
        let (container, bridge) = ("172.17.0.2", "172.17.0.1");
        assert_eq!(check(&home, &[], container, bridge), OTHER);
        assert_eq!(check(&home, &["172.17.0.0/16"], container, bridge), Ok(()));
        // A public sender only at the card that it is connected to.
        let sender = "2001:db8:1:9::7";
        assert_eq!(check(&home, &[], sender, "2001:db8:1:9::20"), Ok(()));
        assert_eq!(check(&home, &[], sender, "2001:db8:1:2::20"), OTHER);
    }

    #[test]
    fn a_wider_network_hides_no_exact_one() {
        let home = cards(&[
            ("eth0", "192.168.1.20/24"),
            ("eth0", "2001:db8:1::20/56"),
            ("eth0", "2001:db8:1::20/64"),
            ("wlan0", "fd00:1::20/48"),
        ]);
        let own = "2001:db8:1::20";
        assert_eq!(check(&home, &[], "2001:db8:1::77", own), Ok(()));
        // Of the wider one alone, a public address does not count, but a private one does.
        assert_eq!(check(&home, &[], "2001:db8:1:1::77", own), OTHER);
        assert_eq!(check(&home, &[], "fd00:1:0:7::77", "fd00:1::20"), Ok(()));
        assert_eq!(check(&home, &[], "fd00:2::77", "fd00:1::20"), OTHER);
    }

    #[test]
    fn this_computer_gets_in_by_any_of_its_addresses() {
        let own = [
            ("eth0", "192.168.1.20/24"),
            ("eth0", "203.0.113.20/24"),
            ("docker0", "172.17.0.1/16"),
        ];
        for sender in ["203.0.113.20", "172.17.0.1"] {
            assert_eq!(check(&cards(&own), &[], sender, "192.168.1.20"), Ok(()));
        }
        assert_eq!(
            check(&cards(&own), &[], "203.0.113.21", "192.168.1.20"),
            OTHER
        );
    }

    /// On a card that is not at home, somebody takes the link-local address of another card.
    #[test]
    fn a_link_local_address_of_another_card_is_not_ours() {
        let home = cards(&[
            ("eth0", "192.168.1.20/24"),
            ("eth0", "fe80::1/64"),
            ("eth0", "169.254.3.4/32"),
            ("docker0", "fe80::2/64"),
            ("docker0", "172.17.0.1/16"),
        ]);
        for own in ["[fe80::2%9]:8443", "[fd00::1]:8443"] {
            assert_eq!(check(&home, &[], "[fe80::1%9]:5000", own), OTHER, "{own}");
        }
        assert_eq!(check(&home, &[], "169.254.3.4", "172.17.0.1"), OTHER);
        // This computer itself, and a neighbour at home.
        let own = "[fe80::2%9]:8443";
        assert_eq!(check(&home, &[], "[fe80::2%9]:5000", own), Ok(()));
        assert_eq!(
            check(&home, &[], "[fe80::7%2]:5000", "[fe80::1%2]:8443"),
            Ok(())
        );
    }

    /// The more exact route wins, always.
    #[test]
    fn a_part_that_leads_elsewhere_is_not_home() {
        let part = |address: &str, length| cards::Network {
            address: address.parse().unwrap(),
            length,
        };
        let whole = cards(&[
            ("eth0", "192.168.1.20/16"),
            ("eth0", "fd00::20/64"),
            ("eth0", "2001:db8:1:2::20/64"),
            ("wg0", "192.168.7.1/24"),
        ]);
        let mut list = whole.clone().unwrap().to_vec();
        list[0].elsewhere = vec![
            part("192.168.7.0", 24),
            part("fd00::7:0", 112),
            part("2001:db8:1:2::7:0", 112),
        ];
        let split = Some(list.into());
        for (peer, own) in [
            ("192.168.7.9", "192.168.1.20"),
            ("192.168.7.9", "192.168.7.1"),
            ("fd00::7:9", "fd00::20"),
            ("2001:db8:1:2::7:9", "2001:db8:1:2::20"),
        ] {
            assert_eq!(check(&split, &[], peer, own), OTHER, "{peer}");
            assert_eq!(check(&whole, &[], peer, own), Ok(()), "{peer} without it");
        }
        for (peer, own) in [
            ("192.168.8.9", "192.168.1.20"),
            ("fd00::8:9", "fd00::20"),
            ("2001:db8:1:2::8:9", "2001:db8:1:2::20"),
        ] {
            assert_eq!(check(&split, &[], peer, own), Ok(()), "{peer}");
        }
        // The owner can still let it in.
        let added = ["192.168.7.0/24"];
        assert_eq!(check(&split, &added, "192.168.7.9", "192.168.7.1"), Ok(()));
    }

    #[test]
    fn tunnels_count_only_if_the_owner_adds_them() {
        let home = cards(&[("wg0", "10.8.0.1/24"), ("wg0", "fd08::1/64")]);
        assert_eq!(check(&home, &[], "10.8.0.7", "10.8.0.1"), OTHER);
        assert_eq!(check(&home, &[], "fd08::7", "fd08::1"), OTHER);
        let added = ["10.8.0.0/24", "192.168.50.0/24"];
        assert_eq!(check(&home, &added, "10.8.0.7", "10.8.0.1"), Ok(()));
        assert_eq!(check(&home, &added, "192.168.50.3", "10.8.0.1"), Ok(()));
        assert_eq!(check(&home, &added, "10.9.0.7", "10.8.0.1"), OTHER);
    }

    #[test]
    fn nothing_known_means_nobody_else() {
        let unknown = Err(Refused::Unknown);
        assert_eq!(check(&None, &[], "192.168.1.7", "192.168.1.20"), unknown);
        let added = ["192.168.1.0/24"];
        assert_eq!(check(&None, &added, "192.168.1.7", "192.168.1.20"), unknown);
        assert_eq!(check(&None, &[], "127.0.0.1", "127.0.0.1"), Ok(()));
        assert_eq!(
            check(&cards(&[]), &[], "192.168.1.7", "192.168.1.20"),
            OTHER
        );
        assert!(Network::new([0, 0, 0, 0].into(), 33).is_none());
        // A route for everything is no neighbourhood.
        let odd = cards(&[("eth0", "192.168.1.20/0")]);
        assert_eq!(check(&odd, &[], "10.1.1.1", "192.168.1.20"), OTHER);
    }
}
