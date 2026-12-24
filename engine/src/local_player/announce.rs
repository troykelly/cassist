// SPDX-License-Identifier: Apache-2.0
//! Announces this player in its network, so that Home Assistant and the app find it. Only
//! with `--announce`, a first step for tests in a closed network: off by default, and not in
//! the installer.
//!
//! The certificate and the check of `Host` know one address so far. All addresses of a card
//! must be announced (RFC 6762, section 6.2), so a card with more than one is refused.

use crate::{
    dns_sd::{Card, DnsSd, Pair},
    visibility::{cassist, host_name, Visibility, CASSIST},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

pub(super) const FAILED: &str = "announce_failed";
/// How long the goodbye may take at the end.
const GOODBYE: Duration = Duration::from_millis(500);
/// Every computer listens to this group on each card.
const ALL_HOSTS: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 1);

/// Why this player cannot be announced. Each is final: the owner has to change something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// Without network control there is nothing to find.
    NeedsAddress,
    Loopback,
    /// Only IPv4 for now.
    NotIpv4,
    SeveralAddresses,
    /// The system does not tell which addresses the card has.
    CardUnknown,
}

impl Refused {
    pub(super) fn category(self) -> &'static str {
        match self {
            Self::NeedsAddress => "announce_needs_lan_address",
            Self::Loopback => "announce_not_on_loopback",
            Self::NotIpv4 => "announce_needs_ipv4",
            Self::SeveralAddresses => "announce_several_addresses",
            Self::CardUnknown => "announce_card_unknown",
        }
    }
}

/// Announced until dropped. Then everybody is told that it is gone.
pub(super) struct Announced {
    all: Visibility,
}

impl Announced {
    /// `pin` is the hash of the public key that TLS shows at `address`, as in a pairing code.
    pub(super) fn start(address: SocketAddr, pin: &str) -> io::Result<Self> {
        let refused = |why: Refused| io::Error::other(why.category());
        let card = card_of(address.ip()).map_err(refused)?;
        let key = URL_SAFE_NO_PAD.decode(pin).ok();
        let key = key.and_then(|key| <[u8; 32]>::try_from(key).ok());
        let key = key.ok_or(io::ErrorKind::InvalidInput)?;
        let mut all = Visibility::new(DnsSd::start(&host_name(&key))?, true);
        all.put(CASSIST, cassist(None, pin, address.port()), true, false)?;
        let sockets = Pair::open(&card.name, card.index, address.ip())?;
        let _ = all.set_cards(vec![Card {
            index: card.index,
            addresses: vec![(address.ip(), card.length)],
            v4: Some(sockets),
            v6: None,
        }])?;
        Ok(Self { all })
    }

    /// Blocks until the goodbye was sent, for a moment at most.
    pub(super) fn end(mut self) {
        self.all.set_everything(false);
        // The answer comes after all that was asked before, so after the goodbye.
        if let Ok(sent) = self.all.set_cards(Vec::new()) {
            let _ = sent.recv_timeout(GOODBYE);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct OwnCard {
    name: String,
    index: u32,
    length: u8,
}

/// Before anything else is started: whether this address can be announced at all.
pub(super) fn check(address: IpAddr) -> Result<(), Refused> {
    match card_of(address) {
        // Perhaps the card is not there yet. The player waits for the address itself.
        Err(Refused::CardUnknown) | Ok(_) => Ok(()),
        Err(refused) => Err(refused),
    }
}

fn card_of(address: IpAddr) -> Result<OwnCard, Refused> {
    let IpAddr::V4(address) = address else {
        return Err(Refused::NotIpv4);
    };
    if address.is_loopback() {
        return Err(Refused::Loopback);
    }
    let read = |path: &str| std::fs::read_to_string(path).map_err(|_| Refused::CardUnknown);
    let (routes, v4, v6) = (
        read("/proc/net/route")?,
        read("/proc/net/fib_trie")?,
        // Not there if the computer has no IPv6.
        std::fs::read_to_string("/proc/net/if_inet6").unwrap_or_default(),
    );
    let same_card = |other| on_one_card(address, other);
    let (name, length) = only_address(address, &routes, &v4, &v6, same_card)?;
    let index = read(&format!("/sys/class/net/{name}/ifindex"))?;
    Ok(OwnCard {
        index: index.trim().parse().map_err(|_| Refused::CardUnknown)?,
        name,
        length,
    })
}

/// The name of the card with `address`, and the length of its network, if that is its only
/// address. `same_card` says whether another address of this computer is on the same card.
fn only_address(
    address: Ipv4Addr,
    routes: &str,
    v4: &str,
    v6: &str,
    same_card: impl Fn(Ipv4Addr) -> io::Result<bool>,
) -> Result<(String, u8), Refused> {
    let own = own_v4(v4);
    if !own.contains(&address) {
        return Err(Refused::CardUnknown);
    }
    let (name, length) = crate::dns_sd::find_route(routes, address).ok_or(Refused::CardUnknown)?;
    // The last field of each line is the name of the card.
    if v6
        .lines()
        .any(|line| line.split_whitespace().last() == Some(&name))
    {
        return Err(Refused::SeveralAddresses);
    }
    for other in own.into_iter().filter(|other| *other != address) {
        if same_card(other).map_err(|_| Refused::CardUnknown)? {
            return Err(Refused::SeveralAddresses);
        }
    }
    Ok((name, length))
}

/// Without those of loopback. The table is described at `lists_v4` in `lan.rs`.
fn own_v4(table: &str) -> Vec<Ipv4Addr> {
    let (mut leaf, mut own) = (None, Vec::new());
    for line in table.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix("|-- ") {
            leaf = name.parse::<Ipv4Addr>().ok();
        } else if line == "/32 host LOCAL" {
            own.extend(leaf.filter(|ip| !ip.is_loopback() && !own.contains(ip)));
        }
    }
    own
}

/// Whether two addresses of this computer are on one card. A socket can join a group only
/// once on each card, and the system says so the second time. Nothing is sent to do this.
fn on_one_card(first: Ipv4Addr, second: Ipv4Addr) -> io::Result<bool> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.join_multicast_v4(&ALL_HOSTS, &first)?;
    match socket.join_multicast_v4(&ALL_HOSTS, &second) {
        Ok(()) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => Ok(true),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTES: &str = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
        eth0\t004DA8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\n\
        eth1\t0000000A\t00000000\t0001\t0\t0\t0\t000000FF\n";
    const HOME: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 20);

    fn trie(own: &[&str]) -> String {
        let leaf = |ip: &&str| format!("           |-- {ip}\n              /32 host LOCAL\n");
        let network = "     |-- 192.168.77.0\n        /24 link UNICAST\n";
        // The system shows all of them twice.
        let once: String = own.iter().chain(&["127.0.0.1"]).map(leaf).collect();
        format!("Main:\n{network}{once}Local:\n{network}{once}")
    }

    fn never(_: Ipv4Addr) -> io::Result<bool> {
        Ok(false)
    }

    #[test]
    #[cfg(target_endian = "little")]
    fn one_address_on_the_card_is_needed() {
        let ask = |own: &[&str], v6: &str, same: fn(Ipv4Addr) -> io::Result<bool>| {
            only_address(HOME, ROUTES, &trie(own), v6, same)
        };
        let lo = "00000000000000000000000000000001 01 80 10 80       lo\n";
        let other = "fe800000000000008c8799fffe8249c4 0b 40 20 80     eth1\n";
        let ours = "fe800000000000008c8799fffe8249c5 0a 40 20 80     eth0\n";
        let fine = Ok(("eth0".to_owned(), 24));
        assert_eq!(ask(&["192.168.77.20"], lo, never), fine);
        // Another card can have as many as it likes.
        let two = ["192.168.77.20", "10.0.0.1"];
        assert_eq!(ask(&two, &format!("{lo}{other}"), never), fine);
        assert_eq!(ask(&two, lo, |_| Ok(true)), Err(Refused::SeveralAddresses));
        // Also a link-local IPv6 address, which most cards have by themselves.
        let v6 = format!("{lo}{ours}");
        assert_eq!(
            ask(&["192.168.77.20"], &v6, never),
            Err(Refused::SeveralAddresses)
        );
        // In doubt it is not announced.
        let broken = |_| Err(io::ErrorKind::Other.into());
        assert_eq!(ask(&two, lo, broken), Err(Refused::CardUnknown));
        assert_eq!(ask(&["10.0.0.1"], lo, never), Err(Refused::CardUnknown));
        assert_eq!(ask(&[], "", never), Err(Refused::CardUnknown));
    }

    #[test]
    fn only_a_real_ipv4_address() {
        assert_eq!(check("127.0.0.1".parse().unwrap()), Err(Refused::Loopback));
        assert_eq!(check("fd00::1".parse().unwrap()), Err(Refused::NotIpv4));
        // Not ours: the player itself waits for it.
        assert_eq!(check("192.0.2.1".parse().unwrap()), Ok(()));
        let start = |address: &str, pin: &str| Announced::start(address.parse().unwrap(), pin);
        assert!(start("192.0.2.1:8443", &"A".repeat(43)).is_err());
        assert!(start("127.0.0.1:8443", &"A".repeat(43)).is_err());
    }
}
