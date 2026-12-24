// SPDX-License-Identifier: Apache-2.0
//! What others on the network can see of this Cassist, and the switches for it. Being
//! hidden protects nothing: whoever knows an address can still use it.

use crate::dns_sd::{Advert, Card, DnsSd, Service};
use std::{
    collections::BTreeMap,
    io,
    net::IpAddr,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};
use tokio::sync::watch;

/// Who missed the goodbye can show an entry for so long: the life time of its records.
const FORGOTTEN_AFTER: Duration = Duration::from_secs(4_500);
/// Version of the router API, for clients to know whether they can use this engine.
const ROUTER_VERSION: &str = "1";
pub const CASSIST: &str = "cassist";
const DEFAULT_NAME: &str = "Cassist";

/// The name for this computer's addresses, never shown to people. Not the one that the
/// system uses, which often holds the name of a person. `key` is the hash of the
/// engine's public key.
pub fn host_name(key: &[u8; 32]) -> String {
    let digits: String = key[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("cassist-{digits}")
}

/// Cassist itself. `id` is the hash of its public key as in a pairing code.
pub fn cassist(name: Option<&str>, id: &str, port: u16) -> Service {
    let txt = [("txtvers", "1"), ("id", id), ("protovers", ROUTER_VERSION)];
    Service {
        name: name.unwrap_or(DEFAULT_NAME).to_owned(),
        kind: "_cassist._tcp".to_owned(),
        subtypes: Vec::new(),
        port,
        txt: txt.map(|(k, v)| (k.to_owned(), v.to_owned())).into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Asking whether the name is free, less than a second as a rule.
    Checking,
    Visible,
    /// Switched off, but some may still show it.
    Leaving,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    NoInterface,
    /// Somebody else has the name, so ours got a number.
    NameTaken,
    /// Others claim the name again and again, so nobody can see this entry.
    NameDisputed,
}

/// One entry as others see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visible {
    /// [`CASSIST`], or the id of a stream.
    pub id: String,
    pub state: State,
    pub problem: Option<Problem>,
    /// What others see, once it is certain.
    pub name: Option<String>,
    pub wanted_name: String,
    pub kind: String,
    pub port: u16,
    pub details: Vec<(String, String)>,
    /// How long ago it was hidden, while it is [`State::Leaving`].
    pub off_for: Option<Duration>,
    /// The owner's own switch, whatever the one for everything says.
    pub on: bool,
    pub needs_confirm: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// It is protected or private: only with the owner's second yes.
    ConfirmNeeded,
    Unknown,
}

struct Told {
    advert: Advert,
    name: watch::Receiver<Option<String>>,
}

struct Entry {
    service: Service,
    on: bool,
    needs_confirm: bool,
    told: Option<Told>,
    off_since: Option<Instant>,
}

impl Entry {
    fn hide(&mut self) {
        if let Some(told) = self.told.take() {
            // Nobody can still show what was never told.
            if told.name.borrow().is_some() {
                self.off_since = Some(Instant::now());
            }
        }
    }
}

/// All entries. Changes take effect at once.
pub struct Visibility {
    dns: DnsSd,
    everything: bool,
    cards: Vec<(u32, Vec<(IpAddr, u8)>)>,
    entries: BTreeMap<String, Entry>,
}

impl Visibility {
    /// Nothing is told before [`Visibility::put`] and [`Visibility::set_cards`].
    pub fn new(dns: DnsSd, everything: bool) -> Self {
        Self {
            dns,
            everything,
            cards: Vec::new(),
            entries: BTreeMap::new(),
        }
    }

    /// See [`DnsSd::set_cards`].
    pub fn set_cards(&mut self, cards: Vec<Card>) -> io::Result<Receiver<()>> {
        let usable = |c: &&Card| (c.v4.is_some() || c.v6.is_some()) && !c.addresses.is_empty();
        let seen = cards.iter().filter(usable);
        let seen = seen.map(|c| (c.index, c.addresses.clone()));
        let seen = seen.collect();
        let done = self.dns.set_cards(cards)?;
        self.cards = seen;
        Ok(done)
    }

    /// The cards in use, with the addresses that others are told there.
    pub fn cards(&self) -> &[(u32, Vec<(IpAddr, u8)>)] {
        &self.cards
    }

    /// Something that can be seen from now on, or what changed about it. `on` and
    /// `needs_confirm` count only for something new; later, use [`Visibility::set_on`].
    pub fn put(
        &mut self,
        id: &str,
        service: Service,
        on: bool,
        needs_confirm: bool,
    ) -> io::Result<()> {
        let old = self.entries.remove(id);
        let mut entry = old.unwrap_or_else(|| Entry {
            service: service.clone(),
            on,
            needs_confirm,
            told: None,
            off_since: None,
        });
        let only_details = Service {
            txt: service.txt.clone(),
            ..entry.service.clone()
        } == service;
        let result = match &entry.told {
            Some(told) if only_details => {
                if entry.service.txt == service.txt {
                    Ok(())
                } else {
                    told.advert.set_txt(service.txt.clone())
                }
            }
            _ => {
                // First the new one, so that something wrong changes nothing.
                let told = self.tell(&service, entry.on);
                told.map(|told| {
                    entry.hide();
                    entry.told = told;
                })
            }
        };
        if result.is_ok() {
            entry.service = service;
        }
        if result.is_ok() || entry.told.is_some() {
            self.entries.insert(id.to_owned(), entry);
        }
        result
    }

    /// It does not exist any more.
    pub fn remove(&mut self, id: &str) {
        self.entries.remove(id);
    }

    pub fn set_on(&mut self, id: &str, on: bool, confirmed: bool) -> Result<(), Refused> {
        let entry = self.entries.get_mut(id).ok_or(Refused::Unknown)?;
        if on && !entry.on && entry.needs_confirm && !confirmed {
            return Err(Refused::ConfirmNeeded);
        }
        entry.on = on;
        self.apply();
        Ok(())
    }

    /// The switch above all others. They keep their own position.
    pub fn set_everything(&mut self, on: bool) {
        self.everything = on;
        self.apply();
    }

    pub fn everything(&self) -> bool {
        self.everything
    }

    fn tell(&self, service: &Service, on: bool) -> io::Result<Option<Told>> {
        if !(on && self.everything) {
            return Ok(None);
        }
        let advert = self.dns.advertise(service.clone())?;
        let name = advert.name();
        Ok(Some(Told { advert, name }))
    }

    fn apply(&mut self) {
        for id in self.entries.keys().cloned().collect::<Vec<_>>() {
            let Some(mut entry) = self.entries.remove(&id) else {
                continue;
            };
            if entry.on && self.everything {
                if entry.told.is_none() {
                    // It was valid when it was put here.
                    entry.told = self.tell(&entry.service, true).ok().flatten();
                }
                entry.off_since = None;
            } else {
                entry.hide();
            }
            self.entries.insert(id, entry);
        }
    }

    /// All entries, also those that nobody sees, by their id.
    pub fn list(&self) -> Vec<Visible> {
        self.entries
            .iter()
            .map(|(id, e)| self.show(id, e))
            .collect()
    }

    fn show(&self, id: &str, entry: &Entry) -> Visible {
        let name = entry.told.as_ref().and_then(|t| t.name.borrow().clone());
        let off_for = entry
            .off_since
            .map(|at| at.elapsed())
            .filter(|gone| entry.told.is_none() && *gone < FORGOTTEN_AFTER);
        let (state, problem) = match (&entry.told, &name) {
            (Some(_), _) if self.cards.is_empty() => (State::Checking, Some(Problem::NoInterface)),
            (Some(told), None) => {
                let disputed = told.advert.is_disputed();
                (State::Checking, disputed.then_some(Problem::NameDisputed))
            }
            (Some(_), Some(name)) => {
                let taken = *name != crate::dns_sd::composed(&entry.service.name);
                (State::Visible, taken.then_some(Problem::NameTaken))
            }
            (None, _) if off_for.is_some() => (State::Leaving, None),
            (None, _) => (State::Off, None),
        };
        Visible {
            id: id.to_owned(),
            state,
            problem,
            name,
            wanted_name: entry.service.name.clone(),
            kind: entry.service.kind.clone(),
            port: entry.service.port,
            details: entry.service.txt.clone(),
            off_for,
            on: entry.on,
            needs_confirm: entry.needs_confirm,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A card whose sockets lead nowhere: names become certain, and nothing goes to any
    /// network.
    fn card() -> Card {
        let socket = || std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let (receive, send, nobody) = (socket(), socket(), socket());
        send.connect(nobody.local_addr().unwrap()).unwrap();
        Card {
            index: 7,
            addresses: vec![(IpAddr::from([192, 0, 2, 1]), 24)],
            v4: Some(crate::dns_sd::Pair { receive, send }),
            v6: None,
        }
    }

    fn start(everything: bool) -> Visibility {
        let dns = DnsSd::start("cassist-test").unwrap();
        let mut all = Visibility::new(dns, everything);
        let _ = all.set_cards(vec![card()]).unwrap();
        all
    }

    fn one(all: &Visibility, id: &str) -> Visible {
        all.list().into_iter().find(|v| v.id == id).unwrap()
    }

    fn wait(all: &Visibility, id: &str, state: State) -> Visible {
        let start = Instant::now();
        loop {
            let entry = one(all, id);
            if entry.state == state {
                return entry;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "{entry:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn id() -> String {
        "A".repeat(43)
    }

    fn stream(name: &str) -> Service {
        Service {
            name: name.into(),
            kind: "_rtsp._tcp".into(),
            subtypes: Vec::new(),
            port: 8554,
            txt: vec![("path".into(), "/a".into())],
        }
    }

    #[test]
    fn cassist_says_little_and_nothing_about_the_computer() {
        let service = cassist(None, &id(), 8443);
        assert_eq!((service.name.as_str(), service.port), ("Cassist", 8443));
        let bytes: usize = service.txt.iter().map(|(k, v)| k.len() + v.len() + 2).sum();
        assert_eq!(bytes, 69);
        let keys: Vec<_> = service.txt.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["txtvers", "id", "protovers"]);
        assert_eq!(cassist(Some("Küche"), &id(), 1).name, "Küche");
        let mut key = [0; 32];
        key[..4].copy_from_slice(&[0, 0xab, 0x10, 0xff]);
        assert_eq!(host_name(&key), "cassist-00ab10ff");
    }

    #[test]
    fn switches_hide_and_show() {
        let mut all = start(true);
        all.put(CASSIST, cassist(None, &id(), 8443), true, false)
            .unwrap();
        all.put("s1", stream("One"), false, false).unwrap();
        let shown = wait(&all, CASSIST, State::Visible);
        assert_eq!(shown.name.as_deref(), Some("Cassist"));
        assert_eq!((shown.problem, shown.off_for), (None, None));
        // A stream is not told before the owner says so, and then nobody can still know it.
        assert_eq!(one(&all, "s1").state, State::Off);
        all.set_on("s1", true, false).unwrap();
        wait(&all, "s1", State::Visible);

        all.set_everything(false);
        for id in [CASSIST, "s1"] {
            let entry = one(&all, id);
            assert_eq!((entry.state, entry.on), (State::Leaving, true));
            assert!(entry.off_for.is_some() && entry.name.is_none());
        }
        // Its own switch is remembered.
        all.set_on("s1", false, false).unwrap();
        all.set_everything(true);
        wait(&all, CASSIST, State::Visible);
        assert_eq!(one(&all, "s1").state, State::Leaving);
        all.remove("s1");
        assert_eq!(all.list().len(), 1);
        assert_eq!(all.set_on("s1", true, true), Err(Refused::Unknown));
    }

    #[test]
    fn something_protected_needs_a_second_yes() {
        let mut all = start(true);
        all.put("s1", stream("Bedroom"), false, true).unwrap();
        let refused = all.set_on("s1", true, false);
        assert_eq!(refused, Err(Refused::ConfirmNeeded));
        assert_eq!(one(&all, "s1").state, State::Off);
        all.set_on("s1", true, true).unwrap();
        wait(&all, "s1", State::Visible);
        // No second yes to keep it or to hide it.
        all.set_on("s1", true, false).unwrap();
        all.set_on("s1", false, false).unwrap();
        assert_eq!(all.set_on("s1", true, false), refused);
    }

    #[test]
    fn a_new_name_is_told_and_a_wrong_one_changes_nothing() {
        let mut all = start(true);
        let with = |name: &str| cassist(Some(name), &id(), 8443);
        all.put(CASSIST, with("Desk"), true, false).unwrap();
        wait(&all, CASSIST, State::Visible);
        let long = "x".repeat(64);
        assert!(all.put(CASSIST, with(&long), true, false).is_err());
        let entry = one(&all, CASSIST);
        assert_eq!(
            (entry.state, entry.wanted_name.as_str()),
            (State::Visible, "Desk")
        );
        all.put(CASSIST, with("Ku\u{308}che"), true, false).unwrap();
        let entry = wait(&all, CASSIST, State::Visible);
        assert_eq!(entry.name.as_deref(), Some("K\u{fc}che"));
        assert_eq!(entry.problem, None, "another spelling is no other name");
        // The same again is no change, so it is not checked anew.
        all.put(CASSIST, with("Ku\u{308}che"), true, false).unwrap();
        assert_eq!(one(&all, CASSIST).state, State::Visible);
        // Something wrong from the start is not kept.
        assert!(all.put("s1", stream(""), true, false).is_err());
        assert_eq!(all.list().len(), 1);
    }

    #[test]
    fn a_taken_name_and_a_missing_card_are_said() {
        let mut all = start(true);
        all.put("s1", stream("Same"), true, false).unwrap();
        wait(&all, "s1", State::Visible);
        all.put("s2", stream("Same"), true, false).unwrap();
        let second = wait(&all, "s2", State::Visible);
        assert_eq!(second.name.as_deref(), Some("Same (2)"));
        assert_eq!(second.problem, Some(Problem::NameTaken));
        let _ = all.set_cards(Vec::new()).unwrap();
        assert_eq!(one(&all, "s1").problem, Some(Problem::NoInterface));
        assert!(all.cards().is_empty());
    }
}
