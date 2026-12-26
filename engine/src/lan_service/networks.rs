// SPDX-License-Identifier: Apache-2.0
//! The networks that the owner lets in besides the own ones, and from where senders were
//! refused.

use super::home::Network;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Of the stored list.
pub(crate) const MOST_BYTES: usize = 16 * 1024;
const MOST_REFUSED: usize = 32;
const REMEMBERED: u64 = 24 * 60 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    NotANetwork,
    NeverAllowed,
    /// The list is as long as it may be.
    Full,
    NotFound,
    Damaged,
}

/// An address and a length, with a slash. What belongs to a single computer is cleared.
fn parse(text: &str) -> Option<Network> {
    let (address, digits) = text.split_once('/')?;
    let length: u8 = digits.parse().ok()?;
    // Neither "+24" nor "024".
    if length.to_string() != digits {
        return None;
    }
    Some(Network::new(address.parse().ok()?, length)?.cleared())
}

/// Never a public network, nor one that contains a public part.
fn may_be_added(network: Network) -> bool {
    let is_in = |address: IpAddr, length| {
        Network::new(address, length).is_some_and(|whole| whole.covers(network))
    };
    let v4 = |address: [u8; 4], length| is_in(Ipv4Addr::from(address).into(), length);
    v4([10, 0, 0, 0], 8)
        || v4([172, 16, 0, 0], 12)
        || v4([192, 168, 0, 0], 16)
        || is_in(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0).into(), 7)
        || (network.length() >= 16 && is_between_customers(network))
}

/// 100.64.0.0/10, which some VPNs use too.
fn is_between_customers(network: Network) -> bool {
    let whole = Network::new(Ipv4Addr::new(100, 64, 0, 0).into(), 10);
    whole.is_some_and(|whole| whole.covers(network))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Added {
    pub(crate) id: u64,
    #[serde(with = "as_text")]
    pub(crate) range: Network,
    /// The name of the device that added it.
    pub(crate) by: String,
    /// In Unix seconds.
    pub(crate) time: u64,
}

mod as_text {
    use super::Network;
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(network: &Network, to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(network)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Network, D::Error> {
        let text = String::deserialize(from)?;
        let network = super::parse(&text).filter(|network| super::may_be_added(*network));
        // Only the form that is written here.
        network
            .filter(|network| network.to_string() == text)
            .ok_or_else(|| D::Error::custom("no such network"))
    }
}

/// What `add` did, or would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Outcome {
    /// Of the one that covers it now. `None` if it was only checked.
    pub(crate) id: Option<u64>,
    pub(crate) range: Network,
    pub(crate) has_changed: bool,
    /// Internet providers use such addresses between their customers.
    pub(crate) is_doubtful: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Networks {
    /// The highest id that was ever given.
    last: u64,
    networks: Vec<Added>,
}

impl Networks {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MOST_BYTES {
            return Err(Error::Damaged);
        }
        let list: Self = serde_json::from_slice(bytes).map_err(|_| Error::Damaged)?;
        let mut last = 0;
        for added in &list.networks {
            // In the order in which they were added.
            if added.id <= last || added.id > list.last {
                return Err(Error::Damaged);
            }
            last = added.id;
        }
        Ok(list)
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>, Error> {
        let bytes = serde_json::to_vec(self).map_err(|_| Error::Damaged)?;
        (bytes.len() <= MOST_BYTES)
            .then_some(bytes)
            .ok_or(Error::Full)
    }

    pub(crate) fn all(&self) -> &[Added] {
        &self.networks
    }

    pub(super) fn ranges(&self) -> Vec<Network> {
        self.networks.iter().map(|added| added.range).collect()
    }

    /// Networks become one only if one lies inside the other, so nothing ever counts that
    /// nobody named. With `check`, or after an error, nothing changes.
    pub(crate) fn add(
        &mut self,
        text: &str,
        by: &str,
        time: u64,
        check: bool,
    ) -> Result<Outcome, Error> {
        let range = parse(text).ok_or(Error::NotANetwork)?;
        if !may_be_added(range) {
            return Err(Error::NeverAllowed);
        }
        let is_doubtful = is_between_customers(range);
        let mut covering = self.networks.iter();
        if let Some(known) = covering.find(|known| known.range.covers(range)) {
            return Ok(Outcome {
                id: Some(known.id),
                range: known.range,
                has_changed: false,
                is_doubtful,
            });
        }
        let mut new = self.clone();
        new.networks.retain(|known| !range.covers(known.range));
        new.last = new.last.checked_add(1).ok_or(Error::Full)?;
        new.networks.push(Added {
            id: new.last,
            range,
            by: by.to_owned(),
            time,
        });
        new.encode()?;
        let id = (!check).then_some(new.last);
        if !check {
            *self = new;
        }
        Ok(Outcome {
            id,
            range,
            has_changed: !check,
            is_doubtful,
        })
    }

    pub(crate) fn remove(&mut self, id: u64) -> Result<(), Error> {
        let at = self.networks.iter().position(|added| added.id == id);
        self.networks.remove(at.ok_or(Error::NotFound)?);
        Ok(())
    }
}

/// From where senders were refused in the last day, never from which address.
#[derive(Debug, Default)]
pub(super) struct RefusedSenders(Vec<RefusedFrom>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RefusedFrom {
    /// `None` stands for the whole internet.
    pub(crate) range: Option<Network>,
    pub(crate) count: u64,
    /// In Unix seconds.
    pub(crate) last: u64,
}

impl RefusedSenders {
    pub(super) fn note(&mut self, sender: IpAddr, now: u64) {
        let sender = sender.to_canonical();
        let (length, is_of_a_link) = match sender {
            IpAddr::V4(address) => (24, address.is_link_local()),
            IpAddr::V6(address) => (64, address.is_unicast_link_local()),
        };
        // Nobody could add that.
        if is_of_a_link {
            return;
        }
        let range = Network::new(sender, length)
            .map(Network::cleared)
            .filter(|range| may_be_added(*range));
        let known = self.0.iter().position(|known| known.range == range);
        let count = known.map_or(0, |at| self.0.remove(at).count);
        // The latest one stands at the end.
        if self.0.len() >= MOST_REFUSED {
            self.0.remove(0);
        }
        self.0.push(RefusedFrom {
            range,
            count: count.saturating_add(1),
            last: now,
        });
    }

    /// The latest first.
    pub(super) fn list(&mut self, now: u64) -> Vec<RefusedFrom> {
        self.0
            .retain(|known| now.saturating_sub(known.last) < REMEMBERED);
        self.0.iter().rev().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(ranges: &[&str]) -> Networks {
        let mut list = Networks::default();
        for range in ranges {
            assert!(list.add(range, "A phone", 7, false).unwrap().has_changed);
        }
        list
    }

    fn shown(list: &Networks) -> Vec<(u64, String)> {
        let one = |added: &Added| (added.id, added.range.to_string());
        list.all().iter().map(one).collect()
    }

    #[test]
    fn takes_only_private_networks() {
        for (text, stored, is_doubtful) in [
            ("10.20.0.5/24", "10.20.0.0/24", false),
            ("10.0.0.0/8", "10.0.0.0/8", false),
            ("172.31.255.255/12", "172.16.0.0/12", false),
            ("192.168.7.9/32", "192.168.7.9/32", false),
            ("fd08::7/64", "fd08::/64", false),
            ("fc00::/7", "fc00::/7", false),
            ("100.64.9.9/16", "100.64.0.0/16", true),
            ("100.127.1.1/32", "100.127.1.1/32", true),
        ] {
            let mut list = Networks::default();
            let checked = list.add(text, "A phone", 7, true).unwrap();
            assert_eq!((checked.id, checked.has_changed), (None, false));
            assert_eq!(list, Networks::default(), "a check changes nothing");
            let added = list.add(text, "A phone", 7, false).unwrap();
            assert_eq!((added.id, added.has_changed), (Some(1), true));
            assert_eq!(added.range.to_string(), stored);
            assert_eq!(added.is_doubtful, is_doubtful);
        }
        for text in [
            "0.0.0.0/0",
            "::/0",
            "10.0.0.0/7",
            "10.0.0.0/0",
            "172.16.0.0/11",
            "192.168.0.0/15",
            "100.64.0.0/10",
            "100.64.0.0/15",
            "100.128.0.0/16",
            "203.0.113.0/24",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "2001:db8::/64",
            "fe80::/64",
            "fc00::/6",
            "::ffff:10.0.0.0/120",
        ] {
            let refused = Networks::default().add(text, "", 0, false);
            assert_eq!(refused.unwrap_err(), Error::NeverAllowed, "{text}");
        }
        for text in [
            "",
            "10.0.0.0",
            "10.0.0.0/",
            "10.0.0.0/33",
            "10.0.0.0/+8",
            "10.0.0.0/08",
            "10.0.0/8",
            "010.0.0.0/8",
            "fd00::/129",
            "fd00::%2/64",
            " 10.0.0.0/8",
            "10.0.0.0/8/8",
            "house/24",
        ] {
            let refused = Networks::default().add(text, "", 0, false);
            assert_eq!(refused.unwrap_err(), Error::NotANetwork, "{text}");
        }
    }

    #[test]
    fn joins_only_what_lies_inside() {
        let mut both = list(&["10.20.0.0/24", "10.20.1.0/24", "10.9.0.0/24"]);
        assert_eq!(both.all().len(), 3, "neighbours stay two");
        let inside = both.add("10.20.0.7/32", "", 0, false).unwrap();
        assert_eq!((inside.id, inside.has_changed), (Some(1), false));
        assert_eq!(inside.range.to_string(), "10.20.0.0/24");
        // A wider one takes the place of those in it, with an id of its own.
        assert_eq!(both.add("10.20.0.0/16", "", 0, false).unwrap().id, Some(4));
        let expected = [
            (3, "10.9.0.0/24".to_owned()),
            (4, "10.20.0.0/16".to_owned()),
        ];
        assert_eq!(shown(&both), expected);
        assert_eq!(both.remove(1), Err(Error::NotFound));
        assert_eq!(both.remove(4), Ok(()));
        assert_eq!(both.remove(4), Err(Error::NotFound));
        // No id is ever used again.
        assert_eq!(both.add("10.20.0.0/16", "", 0, false).unwrap().id, Some(5));
    }

    #[test]
    fn the_stored_list_is_read_again_exactly_or_not_at_all() {
        let stored = list(&["10.20.0.0/24", "fd08::/64"]).encode().unwrap();
        let read = Networks::decode(&stored).unwrap();
        assert_eq!(read, list(&["10.20.0.0/24", "fd08::/64"]));
        let text = String::from_utf8(stored).unwrap();
        for (from, to) in [
            ("10.20.0.0/24", "10.20.0.5/24"),
            ("10.20.0.0/24", "0.0.0.0/0"),
            ("fd08::/64", "2001:db8::/64"),
            ("\"id\":2", "\"id\":1"),
            ("\"id\":2", "\"id\":3"),
            ("\"by\"", "\"to\""),
        ] {
            let changed = text.replacen(from, to, 1);
            assert_ne!(changed, text);
            let read = Networks::decode(changed.as_bytes());
            assert_eq!(read, Err(Error::Damaged), "{to}");
        }
        assert_eq!(Networks::decode(b""), Err(Error::Damaged));
        assert_eq!(
            Networks::decode(&vec![b' '; MOST_BYTES + 1]),
            Err(Error::Damaged)
        );
    }

    #[test]
    fn a_full_list_stays_as_it_is() {
        let mut full = Networks::default();
        let error = (0..=u16::MAX).find_map(|at| {
            let [high, low] = at.to_be_bytes();
            full.add(&format!("10.{high}.{low}.0/24"), "A phone", 7, false)
                .err()
        });
        assert_eq!(error, Some(Error::Full));
        assert!(full.all().len() > 200, "{}", full.all().len());
        assert!(full.encode().unwrap().len() <= MOST_BYTES);
        let before = full.clone();
        assert_eq!(full.add("192.168.0.0/24", "", 0, false), Err(Error::Full));
        assert_eq!(full, before);
        // One that takes the place of others still fits.
        assert!(full.add("10.0.0.0/8", "", 0, false).unwrap().has_changed);
        assert_eq!(full.all().len(), 1);
    }

    #[test]
    fn refused_senders_are_counted_by_network_for_a_day() {
        let mut refused = RefusedSenders::default();
        for (at, sender) in [
            (10, "10.30.0.7"),
            (11, "10.30.0.8"),
            (12, "::ffff:10.30.0.9"),
            (13, "203.0.113.7"),
            (14, "2001:db8::7"),
            (15, "fd09::7"),
            (16, "fe80::7"),
            (17, "169.254.1.1"),
        ] {
            refused.note(sender.parse().unwrap(), at);
        }
        let mut shown = |now| -> Vec<_> {
            let list = refused.list(now).into_iter();
            list.map(|known| {
                let range = known.range.map(|range| range.to_string());
                (range, known.count, known.last)
            })
            .collect()
        };
        let named = |range: &str| Some(range.to_owned());
        let expected = [
            (named("fd09::/64"), 1, 15),
            (None, 2, 14),
            (named("10.30.0.0/24"), 3, 12),
        ];
        assert_eq!(shown(20), expected);
        assert_eq!(shown(14 + REMEMBERED), expected[..1]);
        for at in 0..100 {
            refused.note([10, 30, at, 7].into(), 20);
        }
        let list = refused.list(20);
        assert_eq!(list.len(), MOST_REFUSED);
        assert_eq!(list[0].range.unwrap().to_string(), "10.30.99.0/24");
    }
}
