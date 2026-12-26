// SPDX-License-Identifier: Apache-2.0
//! Which addresses of this computer the LAN service answers to, and which one it gives to
//! new devices.

use super::owner::is_plain;
use crate::cards::{Card, Cards, Seen};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Each needs a certificate. More than that is no home.
const MOST: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) address: IpAddr,
    /// It comes back after a restart, so its certificate is worth storing.
    pub(crate) is_stable: bool,
}

/// Whether a listener on this address, which stands for all, takes connections to `address`.
/// One for IPv6 always takes IPv4 too: see `bind` and `listener::check`.
fn takes(listener: IpAddr, address: IpAddr) -> bool {
    listener.is_ipv6() || address.is_ipv4()
}

/// This computer itself, and what its real cards have. Not a public IPv4 address, as nobody
/// is let in there, and no link-local IPv6 address, which means nothing without its card.
/// The one for new devices comes first, by `own` with the same `before`, so that it is never
/// among those that are too many.
pub(crate) fn wanted(cards: &Cards, listener: IpAddr, before: Option<IpAddr>) -> Vec<Wanted> {
    let itself = [IpAddr::V4(Ipv4Addr::LOCALHOST), Ipv6Addr::LOCALHOST.into()];
    let mut all: Vec<_> = itself
        .into_iter()
        .filter(|own| takes(listener, *own))
        .chain(own(cards, listener, before))
        .map(|address| Wanted {
            address,
            is_stable: true,
        })
        .collect();
    let found = local(cards).flat_map(|card| &card.addresses);
    let mut found: Vec<_> = found
        .filter(|own| match own.address {
            IpAddr::V4(address) => address.is_private() || address.is_link_local(),
            IpAddr::V6(address) => !address.is_unicast_link_local(),
        })
        .filter(|own| takes(listener, own.address))
        .map(|own| Wanted {
            address: own.address,
            is_stable: !own.temporary,
        })
        .collect();
    found.sort_by_key(|wanted| !wanted.is_stable);
    for wanted in found {
        let is_known = all.iter().any(|known| known.address == wanted.address);
        if !is_known && all.len() < MOST {
            all.push(wanted);
        }
    }
    all
}

/// An address to announce, on the card that has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Reachable {
    /// The present number of the card. Never store it.
    pub(crate) card: u32,
    pub(crate) address: IpAddr,
    /// Whether a browser or an app can open it. A link-local IPv6 address only carries the
    /// announcement.
    pub(crate) is_usable: bool,
}

/// What the service answers at now, where `shown` are the addresses with a certificate.
pub(crate) fn reachable(cards: &Cards, shown: &[IpAddr]) -> Vec<Reachable> {
    let of_card = |card: &'_ Card| {
        let index = card.index;
        let own = card.addresses.iter().map(|own| own.address);
        let own = own.filter_map(move |address| {
            let is_link = matches!(address, IpAddr::V6(v6) if v6.is_unicast_link_local());
            let is_usable = shown.contains(&address);
            (is_link || is_usable).then_some(Reachable {
                card: index,
                address,
                is_usable,
            })
        });
        own.collect::<Vec<_>>()
    };
    // A card without any usable address has nothing to announce.
    let all = local(cards).map(of_card);
    all.filter(|of| of.iter().any(|one| one.is_usable))
        .flatten()
        .collect()
}

/// Why no new device can be paired now. `status` and the codes both ask this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoHome {
    /// There is no list, or the home may be on a card that could not be judged.
    Unknown,
    /// All is known: only tunnels, virtual cards or a public address.
    Elsewhere,
    /// There is a card of the home, but no private address that stays, for example without its
    /// cable. Neighbours may still get in, as with 169.254/16.
    NotConnected,
}

/// `None` if there is an address for new devices, by the same `own` that the codes use.
pub(crate) fn no_home(cards: &Cards, listener: IpAddr) -> Option<NoHome> {
    let Some(list) = cards.as_deref() else {
        return Some(NoHome::Unknown);
    };
    if own(cards, listener, None).is_some() {
        return None;
    }
    // Every card has a link-local IPv6 address, also one that is connected to nothing.
    let of = |card: &Card| -> Vec<IpAddr> {
        let own = card.addresses.iter().map(|own| own.address);
        own.filter(|own| !matches!(own, IpAddr::V6(v6) if v6.is_unicast_link_local()))
            .collect()
    };
    let is_private = |own: &IpAddr| match own {
        IpAddr::V4(own) => own.is_private(),
        IpAddr::V6(own) => own.is_unique_local(),
    };
    let is_public =
        |own: &IpAddr| !is_private(own) && !matches!(own, IpAddr::V4(own) if own.is_link_local());
    let has_card = local(cards).next().is_some();
    let at_home: Vec<IpAddr> = local(cards).flat_map(of).collect();
    let may_be_home = |card: &Card| {
        let own = of(card);
        own.iter().any(is_private) || (at_home.is_empty() && !(has_card && own.is_empty()))
    };
    if list
        .iter()
        .any(|card| is_unclear(card) && may_be_home(card))
    {
        return Some(NoHome::Unknown);
    }
    let is_elsewhere = !has_card || (!at_home.is_empty() && at_home.iter().all(is_public));
    Some(match is_elsewhere {
        true => NoHome::Elsewhere,
        false => NoHome::NotConnected,
    })
}

/// What this computer has in place of a home, for the owner: fixed words, each once.
pub(crate) fn saw(cards: &Cards) -> Vec<&'static str> {
    let mut words: Vec<_> = cards
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter_map(|card| match card.seen {
            Seen::Virtual => Some("virtual"),
            Seen::Tunnel => Some("tunnel"),
            Seen::Mobile => Some("mobile"),
            // Without an address, a card tells the owner nothing.
            Seen::Home => (!card.addresses.is_empty()).then_some("public_address"),
            Seen::Loopback | Seen::Other | Seen::Unclear => None,
        })
        .collect();
    words.sort_unstable();
    words.dedup();
    words
}

/// The names of the cards that could not be judged. Only this computer gets in over them.
/// Linux allows signs in a name that could control a terminal or turn text round. Each of
/// them becomes `?`, so that the card is still named.
pub(crate) fn unclear(cards: &Cards) -> Vec<String> {
    let cards = cards.as_deref().unwrap_or_default().iter();
    let unclear = cards.filter(|card| is_unclear(card));
    unclear.map(|card| cleaned(&card.name)).collect()
}

/// Each bridge that one port keeps closed, with the name of that port.
pub(crate) fn closed(cards: &Cards) -> Vec<(String, String)> {
    let cards = cards.as_deref().unwrap_or_default().iter();
    let closed = cards.filter_map(|card| Some((&card.name, card.closed_by.as_ref()?)));
    closed
        .map(|(bridge, port)| (cleaned(bridge), cleaned(port)))
        .collect()
}

fn cleaned(name: &str) -> String {
    let shown = |c: char| match is_plain(c.encode_utf8(&mut [0; 4])) {
        true => c,
        false => '?',
    };
    name.chars().map(shown).collect()
}

fn is_unclear(card: &Card) -> bool {
    card.seen == Seen::Unclear
}

/// The address for new devices: the one from before if it is still there, else private
/// IPv4, else unique local IPv6.
pub(crate) fn own(cards: &Cards, listener: IpAddr, before: Option<IpAddr>) -> Option<IpAddr> {
    let stable = local(cards)
        .flat_map(|card| &card.addresses)
        .filter(|own| !own.temporary && !own.deprecated)
        .map(|own| own.address)
        .filter(|own| takes(listener, *own));
    let v4 = |address: &IpAddr| matches!(address, IpAddr::V4(v4) if v4.is_private());
    let v6 = |address: &IpAddr| matches!(address, IpAddr::V6(v6) if v6.is_unique_local());
    let mut private = stable.clone().filter(|address| v4(address) || v6(address));
    private
        .find(|address| Some(*address) == before)
        .or_else(|| stable.clone().find(v4))
        .or_else(|| stable.clone().find(v6))
}

fn local(cards: &Cards) -> impl Iterator<Item = &Card> + Clone {
    let cards = cards.as_deref().unwrap_or_default();
    cards.iter().filter(|card| card.is_local())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cards::{Address, Seen};

    const EVERYTHING: IpAddr = IpAddr::V6(Ipv6Addr::UNSPECIFIED);

    fn card(local: bool, addresses: &[(&str, bool, bool)]) -> Card {
        let address = |(address, temporary, deprecated): &(&str, bool, bool)| Address {
            address: address.parse().unwrap(),
            length: 64,
            temporary: *temporary,
            deprecated: *deprecated,
            up: 1,
        };
        Card {
            index: 2,
            name: "eth0".into(),
            up: 1,
            addresses: addresses.iter().map(address).collect(),
            networks: Vec::new(),
            elsewhere: Vec::new(),
            closed_by: None,
            seen: if local { Seen::Home } else { Seen::Tunnel },
        }
    }

    fn cards(cards: &[Card]) -> Cards {
        Some(cards.into())
    }

    fn names(cards: &Cards) -> Vec<String> {
        let wanted = wanted(cards, EVERYTHING, None).into_iter();
        wanted.map(|wanted| wanted.address.to_string()).collect()
    }

    #[test]
    fn answers_where_somebody_can_come_from() {
        assert_eq!(names(&None), ["127.0.0.1", "::1"]);
        let home = cards(&[
            card(
                true,
                &[
                    ("2001:db8::9", true, false),
                    ("192.168.1.20", false, false),
                    ("203.0.113.9", false, false),
                    ("fe80::1", false, false),
                    ("2001:db8::20", false, true),
                ],
            ),
            card(false, &[("172.17.0.1", false, false)]),
            card(true, &[("192.168.1.20", false, false)]),
        ]);
        let expected = [
            "127.0.0.1",
            "::1",
            "192.168.1.20",
            "2001:db8::20",
            "2001:db8::9",
        ];
        assert_eq!(names(&home), expected);
        let all = wanted(&home, EVERYTHING, None);
        assert!(!all[4].is_stable && all[3].is_stable);
        // Without IPv6.
        let v4 = wanted(&home, Ipv4Addr::UNSPECIFIED.into(), None);
        assert!(v4.len() == 2 && v4.iter().all(|wanted| wanted.address.is_ipv4()));
        // The stable ones stay if there are too many.
        let texts: Vec<_> = (0..99).map(|at| format!("2001:db8::{at:x}")).collect();
        let many: Vec<_> = texts
            .iter()
            .enumerate()
            .map(|(at, text)| (text.as_str(), at < 90, false))
            .collect();
        let many = wanted(&cards(&[card(true, &many)]), EVERYTHING, None);
        assert_eq!(many.len(), MOST);
        assert_eq!(many.iter().filter(|wanted| wanted.is_stable).count(), 11);
        // The one that new devices have is served, wherever it stands.
        let texts: Vec<_> = (0..99).map(|at| format!("10.0.0.{at}")).collect();
        let many: Vec<_> = texts
            .iter()
            .map(|text| (text.as_str(), false, false))
            .collect();
        let many = cards(&[card(true, &many)]);
        let last: IpAddr = [10, 0, 0, 98].into();
        assert_eq!(own(&many, EVERYTHING, Some(last)), Some(last));
        let served = wanted(&many, EVERYTHING, Some(last));
        assert_eq!(served.len(), MOST);
        assert!(served.iter().any(|wanted| wanted.address == last));
    }

    #[test]
    fn announces_only_what_answers() {
        let one = |index, addresses: &[(&str, bool, bool)]| Card {
            index,
            ..card(true, addresses)
        };
        let home = cards(&[
            one(
                2,
                &[
                    ("192.168.1.20", false, false),
                    ("fe80::1", false, false),
                    ("2001:db8::9", true, false),
                    ("203.0.113.9", false, false),
                ],
            ),
            one(3, &[("fe80::1", false, false)]),
            card(false, &[("172.17.0.1", false, false)]),
        ]);
        let found = |shown: &[&str]| -> Vec<_> {
            let shown: Vec<IpAddr> = shown.iter().map(|own| own.parse().unwrap()).collect();
            let found = reachable(&home, &shown).into_iter();
            found
                .map(|one| (one.card, one.address.to_string(), one.is_usable))
                .collect()
        };
        assert_eq!(found(&[]), []);
        assert_eq!(found(&["127.0.0.1", "172.17.0.1"]), []);
        let expected = [
            (2, "192.168.1.20".to_owned(), true),
            (2, "fe80::1".to_owned(), false),
        ];
        assert_eq!(found(&["127.0.0.1", "192.168.1.20"]), expected);
        assert_eq!(found(&["192.168.1.20", "2001:db8::9"]).len(), 3);
    }

    #[test]
    fn says_why_no_new_device_can_be_paired() {
        use NoHome::{Elsewhere, NotConnected, Unknown};
        let one = |seen, addresses: &[(&str, bool, bool)]| Card {
            seen,
            ..card(false, addresses)
        };
        let public = [("203.0.113.9", false, false), ("fe80::1", false, false)];
        let homes = [
            ("none", None),
            ("no address", Some(one(Seen::Home, &[]))),
            ("fe80", Some(one(Seen::Home, &[("fe80::1", false, false)]))),
            (
                "169.254",
                Some(one(Seen::Home, &[("169.254.7.7", false, false)])),
            ),
            (
                "private",
                Some(one(Seen::Home, &[("192.168.1.21", false, false)])),
            ),
            (
                "temporary",
                Some(one(Seen::Home, &[("fd00::7", true, false)])),
            ),
            ("public", Some(one(Seen::Home, &public))),
        ];
        let unclear_ones = [
            None,
            Some(one(Seen::Unclear, &[("fe80::2", false, false)])),
            Some(one(Seen::Unclear, &[("192.168.9.9", false, false)])),
        ];
        // The home card downwards, the unclear one across: none, without an address, private.
        let expected = [
            [Some(Elsewhere), Some(Unknown), Some(Unknown)],
            [Some(NotConnected), Some(NotConnected), Some(Unknown)],
            [Some(NotConnected), Some(NotConnected), Some(Unknown)],
            [Some(NotConnected), Some(NotConnected), Some(Unknown)],
            [None, None, None],
            [Some(NotConnected), Some(NotConnected), Some(Unknown)],
            [Some(Elsewhere), Some(Elsewhere), Some(Unknown)],
        ];
        let tunnel = one(Seen::Tunnel, &[("10.8.0.1", false, false)]);
        for ((name, home), row) in homes.iter().zip(expected) {
            for (unclear, expected) in unclear_ones.iter().zip(row) {
                let both = home.iter().chain(unclear).cloned();
                let list: Vec<_> = both.chain([tunnel.clone()]).collect();
                let list = cards(&list);
                let found = no_home(&list, EVERYTHING);
                assert_eq!(found, expected, "{name}, {unclear:?}");
                // Exactly if nothing is said, there is an address for the codes.
                assert_eq!(found.is_none(), own(&list, EVERYTHING, None).is_some());
            }
        }
        assert_eq!(no_home(&None, EVERYTHING), Some(Unknown));
        assert_eq!(no_home(&cards(&[]), EVERYTHING), Some(Elsewhere));
        // Only IPv4 is served, and the home has none.
        let v6 = cards(&[one(Seen::Home, &[("fd00::7", false, false)])]);
        assert_eq!(
            no_home(&v6, Ipv4Addr::UNSPECIFIED.into()),
            Some(NotConnected)
        );
        assert_eq!(no_home(&v6, EVERYTHING), None);

        let rented = cards(&[tunnel, one(Seen::Home, &public)]);
        assert_eq!(saw(&rented), ["public_address", "tunnel"]);
        assert!(saw(&None).is_empty());

        let unclear_card = || one(Seen::Unclear, &[("192.168.1.20", false, false)]);
        let both = cards(&[card(true, &[]), unclear_card()]);
        assert_eq!(unclear(&both), ["eth0"]);
        assert!(unclear(&None).is_empty());
        let odd = Card {
            name: "e\u{1b}[2J\u{202e}0".into(),
            ..unclear_card()
        };
        assert_eq!(unclear(&cards(&[odd])), ["e?[2J?0"]);
        let bridge = Card {
            name: "br0".into(),
            closed_by: Some("vx\u{202e}0".into()),
            ..unclear_card()
        };
        let both = cards(&[bridge, unclear_card()]);
        assert_eq!(unclear(&both), ["br0", "eth0"]);
        assert_eq!(closed(&both), [("br0".to_owned(), "vx?0".to_owned())]);
    }

    #[test]
    fn new_devices_get_a_private_address_that_stays() {
        let of = |addresses: &[(&str, bool, bool)], before: Option<&str>| {
            let before = before.map(|before| before.parse().unwrap());
            own(&cards(&[card(true, addresses)]), EVERYTHING, before).map(|own| own.to_string())
        };
        let all = [
            ("2001:db8::20", false, false),
            ("fd00::9", true, false),
            ("fd00::8", false, true),
            ("fd00::20", false, false),
            ("10.0.0.20", false, false),
            ("192.168.1.20", false, false),
        ];
        assert_eq!(of(&all, None).unwrap(), "10.0.0.20");
        assert_eq!(of(&all, Some("192.168.1.20")).unwrap(), "192.168.1.20");
        assert_eq!(of(&all, Some("fd00::20")).unwrap(), "fd00::20");
        for gone in ["192.168.1.21", "fd00::9", "2001:db8::20"] {
            assert_eq!(of(&all, Some(gone)).unwrap(), "10.0.0.20", "{gone}");
        }
        assert_eq!(of(&all[..4], None).unwrap(), "fd00::20");
        assert_eq!(of(&all[..3], None), None);
        let only_v4 = |addresses| own(&cards(&[card(true, addresses)]), [0, 0, 0, 0].into(), None);
        assert_eq!(only_v4(&all[..4]), None);
        assert_eq!(only_v4(&all[..]), Some([10, 0, 0, 20].into()));
        assert_eq!(own(&None, EVERYTHING, None), None);
        let container = cards(&[card(false, &[("172.17.0.1", false, false)])]);
        assert_eq!(own(&container, EVERYTHING, None), None);
    }
}
