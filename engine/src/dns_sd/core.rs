// SPDX-License-Identifier: Apache-2.0
//! Multicast DNS (RFC 6762) and service discovery (RFC 6763) without sockets or a
//! clock: messages and times come in, messages go out. Times are milliseconds.

mod cache;

use self::cache::Cache;
use super::wire::{self, Data, Message, Name, Question, Record};
use super::{Found, Service};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
};

const HOST_TTL: u32 = 120;
const OTHER_TTL: u32 = 4_500;
const LEGACY_TTL: u32 = 10;
const PROBES: u8 = 3;
const PROBE_MS: u64 = 250;
const SECOND: u64 = 1_000;
const HOUR: u64 = 3_600 * SECOND;
/// Questions about incomplete instances that are open at once.
const MAX_MISSING: usize = 256;
/// How long new records are collected before anybody looks at all of them. So the work does
/// not grow with the number of messages.
const SETTLE_MS: u64 = 20;
/// At least between two such looks, if much is going on.
const REST_MS: u64 = 200;
/// Questions a second about records that are missing or soon over. Enough for hundreds of
/// services, and an end to what false records can make us ask.
const MAX_ASKED: usize = 150;
/// Networks can bring our own messages back so much later.
const ECHO_MS: u64 = 10 * SECOND;
/// Askers whose list of known answers is waited for.
const MAX_WAITING: usize = 64;
/// Answers a second that go to one address alone, for each link and for each asker. An
/// address can be forged, so they must never become a flood for somebody else.
const MAX_DIRECT: usize = 20;
const MAX_DIRECT_EACH: usize = 5;
/// Ten changes a minute at most (section 8.3).
const CHANGE_MS: u64 = 6 * SECOND;
/// Keeps one message inside an Ethernet frame.
const MAX_MESSAGE: usize = 1_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum To {
    Group,
    One(SocketAddr),
}

/// A network card, by the number that the system gives it, in one of the two worlds of
/// addresses (section 20).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Link {
    pub card: u32,
    pub v6: bool,
}

/// A card that is used, with its addresses and the length of their networks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub card: u32,
    pub v4: bool,
    pub v6: bool,
    pub addresses: Vec<(IpAddr, u8)>,
}

impl Place {
    fn links(&self) -> impl Iterator<Item = Link> {
        let card = self.card;
        let worlds = [(self.v4, false), (self.v6, true)];
        let used = worlds.into_iter().filter(|(used, _)| *used);
        used.map(move |(_, v6)| Link { card, v6 })
    }

    /// Whether somebody is in a network of this card, not behind a router.
    fn is_near(&self, ip: IpAddr) -> bool {
        self.addresses
            .iter()
            .any(|(ours, length)| match (ours, ip) {
                (IpAddr::V4(ours), IpAddr::V4(ip)) => {
                    let mask = u32::MAX.checked_shl(32 - u32::from(*length).min(32));
                    (u32::from(*ours) ^ u32::from(ip)) & mask.unwrap_or(0) == 0
                }
                (IpAddr::V6(ours), IpAddr::V6(ip)) => {
                    let mask = u128::MAX.checked_shl(128 - u32::from(*length).min(128));
                    (u128::from(*ours) ^ u128::from(ip)) & mask.unwrap_or(0) == 0
                }
                _ => false,
            })
            || matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local())
    }
}

/// Answers to one address alone: sent, and refused because there were too many.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Direct {
    pub sent: u64,
    pub refused: u64,
}

#[derive(Debug)]
pub(super) struct Outgoing {
    pub link: Link,
    pub to: To,
    pub message: Message,
}

/// What must happen before a unique name is ours (RFC 6762, section 8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Probing(u8),
    Announcing(u8),
    Settled,
}

struct Claim {
    phase: Phase,
    at: u64,
    conflicts: u32,
}

impl Claim {
    fn new(at: u64) -> Self {
        Self {
            phase: Phase::Probing(0),
            at,
            conflicts: 0,
        }
    }
    fn ours(&self) -> bool {
        !matches!(self.phase, Phase::Probing(_))
    }
    fn wake(&self) -> Option<u64> {
        (self.phase != Phase::Settled).then_some(self.at)
    }
    /// Another name after a conflict. Slower after many of them (section 8.1).
    fn retry(&mut self, now: u64) {
        self.conflicts += 1;
        self.phase = Phase::Probing(0);
        self.at = now + if self.conflicts > 14 { 5 * SECOND } else { 0 };
    }
}

struct Advert {
    id: u64,
    service: Service,
    number: u32,
    kind: Name,
    /// Follows from the kind, the name and the number.
    instance: Name,
    claim: Claim,
    /// When it was last announced, and when the last change of its details was due.
    told: Option<u64>,
    changed: Option<u64>,
}

impl Advert {
    /// `Name (2)` after a conflict, within the 63 bytes of a label.
    fn label(&self) -> String {
        if self.number == 1 {
            return self.service.name.clone();
        }
        let suffix = format!(" ({})", self.number);
        let mut end = self.service.name.len().min(63 - suffix.len());
        while !self.service.name.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}{suffix}", &self.service.name[..end])
    }

    /// The next name. Nobody has heard of it yet.
    fn next_number(&mut self) {
        self.number += 1;
        self.instance = self.kind.under(&[&self.label()]);
        self.told = None;
    }

    fn unique(&self, host: &Name) -> [Record; 2] {
        let name = &self.instance;
        let record = |ttl, data| Record {
            name: name.clone(),
            flush: true,
            ttl,
            data,
        };
        [
            record(
                HOST_TTL,
                Data::Srv {
                    priority: 0,
                    weight: 0,
                    port: self.service.port,
                    target: host.clone(),
                },
            ),
            record(OTHER_TTL, Data::Txt(self.service.txt_strings())),
        ]
    }

    fn shared(&self) -> Vec<Record> {
        let (kind, instance) = (&self.kind, &self.instance);
        let pointer = |name, target| Record {
            name,
            flush: false,
            ttl: OTHER_TTL,
            data: Data::Ptr(target),
        };
        let mut records = vec![pointer(kind.clone(), instance.clone())];
        for subtype in &self.service.subtypes {
            records.push(pointer(kind.under(&[subtype, "_sub"]), instance.clone()));
        }
        records.push(pointer(
            Name::new(["_services", "_dns-sd", "_udp", "local"]),
            kind.clone(),
        ));
        records
    }
}

struct Browse {
    id: u64,
    /// Where somebody else asked the same, and when.
    heard: Vec<(Link, u64)>,
    /// What is asked for, with a subtype in front if there is one.
    question: Name,
    kind: Name,
    at: u64,
    interval: u64,
}

/// Answers for the group, collected so that they go together.
struct Waiting {
    at: u64,
    link: Link,
    answers: Vec<Record>,
    additional: Vec<Record>,
    /// Who has more known answers to tell, and how long we wait at most (section 7.2).
    asker: Option<(SocketAddr, u64)>,
}

/// A second goodbye, since the first can get lost.
struct Farewell {
    at: u64,
    instance: Name,
    records: Vec<Record>,
}

/// A question for a record that a found instance still lacks.
struct Missing {
    card: u32,
    question: Question,
    at: u64,
    interval: u64,
}

pub(super) struct Core {
    places: Vec<Place>,
    host: String,
    host_number: u32,
    host_claim: Claim,
    host_name: Name,
    /// Our addresses were told under this name.
    host_told: bool,
    adverts: Vec<Advert>,
    browses: Vec<Browse>,
    cache: Cache,
    missing: Vec<Missing>,
    /// When to look at the records again.
    settle_at: Option<u64>,
    settled: Option<u64>,
    /// A second, and the questions in it that count for the limit.
    asked: (u64, usize),
    revision: u64,
    waiting: Vec<Waiting>,
    farewells: Vec<Farewell>,
    /// What we said lately, in questions too, and when.
    said: HashMap<Vec<u8>, u64>,
    /// When our records went to the group, and how long that matters.
    sent: HashMap<(Link, Vec<u8>), (u64, u64)>,
    /// A second, and who got answers of his own in it.
    direct: (u64, Vec<(Link, IpAddr)>),
    counts: Direct,
    random: u64,
    /// Chooses among equal servers.
    taste: u64,
    next_id: u64,
}

pub(super) fn service_name(kind: &str) -> Name {
    Name::new(kind.split('.').chain(["local"]))
}

fn identity(record: &Record) -> Vec<u8> {
    let mut key = record.name.key();
    key.extend(record.data.kind().to_be_bytes());
    key.extend(record.data.bytes());
    key
}

/// Under a name that is ours, there is nothing but these types (section 6.1).
fn nothing_but(name: &Name, kinds: &[u16]) -> Record {
    Record {
        name: name.clone(),
        flush: true,
        ttl: HOST_TTL,
        data: Data::Nsec(name.clone(), kinds.to_vec()),
    }
}

/// `Name (2)` is the name and its number.
fn split_number(name: &mut String) -> u32 {
    let number = name
        .strip_suffix(')')
        .and_then(|n| n.rsplit_once(" ("))
        .filter(|(rest, digits)| !rest.is_empty() && !digits.starts_with(['0', '+']))
        .and_then(|(rest, digits)| Some((rest.len(), digits.parse().ok()?)))
        .filter(|(_, number)| (2..10_000).contains(number));
    let Some((end, number)) = number else {
        return 1;
    };
    name.truncate(end);
    number
}

impl Core {
    pub fn new(host: String, seed: u64) -> Self {
        Self {
            places: Vec::new(),
            direct: (0, Vec::new()),
            counts: Direct::default(),
            host_name: Name::new([host.as_str(), "local"]),
            host,
            host_number: 1,
            host_claim: Claim::new(0),
            host_told: false,
            adverts: Vec::new(),
            browses: Vec::new(),
            cache: Cache::default(),
            missing: Vec::new(),
            settle_at: None,
            settled: None,
            asked: (0, 0),
            revision: 0,
            waiting: Vec::new(),
            farewells: Vec::new(),
            said: HashMap::new(),
            sent: HashMap::new(),
            random: seed | 1,
            taste: seed >> 8,
            next_id: 0,
        }
    }

    /// Spreads answers of many hosts over time; nothing secret depends on it.
    fn random(&mut self, below: u64) -> u64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.random % below
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Whether a record is our own message that came back, perhaps from before a change.
    fn is_echo(&self, record: &Record, now: u64) -> bool {
        let said = self.said.get(&identity(record));
        said.is_some_and(|at| at + ECHO_MS > now)
    }

    fn remember<'a>(&mut self, records: impl IntoIterator<Item = &'a Record>, now: u64) {
        self.said.retain(|_, at| *at + ECHO_MS > now);
        for record in records {
            self.said.insert(identity(record), now);
        }
    }

    fn uses(&self, link: Link) -> bool {
        self.places
            .iter()
            .any(|p| p.card == link.card && if link.v6 { p.v6 } else { p.v4 })
    }

    /// Whether we would still say this now.
    fn is_current(&self, card: u32, record: &Record) -> bool {
        let known = |all: &[Record], kinds: &[u16]| {
            all.contains(record) || *record == nothing_but(&record.name, kinds)
        };
        if record.name == self.host_name {
            let addresses = self.addresses(card);
            return self.host_claim.ours() && known(&addresses, &kinds_of(&addresses));
        }
        let mut ours = self.adverts.iter().filter(|a| a.claim.ours());
        ours.any(|a| {
            a.shared().contains(record)
                || (a.instance == record.name
                    && known(&a.unique(&self.host_name), &[wire::TXT, wire::SRV]))
        })
    }

    fn links(&self) -> Vec<Link> {
        self.places.iter().flat_map(Place::links).collect()
    }

    /// All that is valid on this card, and nothing else (section 6.2).
    fn addresses(&self, card: u32) -> Vec<Record> {
        let name = self.host_name.clone();
        let place = self.places.iter().find(|p| p.card == card);
        let addresses = place.map_or(&[][..], |p| &p.addresses);
        addresses
            .iter()
            .map(|(ip, _)| address_record(&name, *ip))
            .collect()
    }

    fn is_our_address(&self, data: &Data) -> bool {
        let ip = match data {
            Data::A(ip) => IpAddr::V4(*ip),
            Data::Aaaa(ip) => IpAddr::V6(*ip),
            _ => return false,
        };
        let mut all = self.places.iter().flat_map(|p| &p.addresses);
        all.any(|(ours, _)| *ours == ip)
    }

    pub fn counts(&self) -> Direct {
        self.counts
    }

    /// The cards to use from now on. Also call it if one of them was without its network
    /// for a time. What goes out must still go through the cards of before.
    pub fn set_places(&mut self, places: Vec<Place>, now: u64, out: &mut Vec<Outgoing>) {
        let old = std::mem::take(&mut self.places);
        for before in &old {
            let after = places.iter().find(|p| p.card == before.card);
            let mut last = Vec::new();
            if self.host_told && !self.adverts.is_empty() {
                for (ip, _) in &before.addresses {
                    let mut record = address_record(&self.host_name, *ip);
                    // Those that stay go along, since a part would end them as well.
                    if !after.is_some_and(|p| p.addresses.iter().any(|(a, _)| a == ip)) {
                        record.ttl = 0;
                    }
                    last.push(record);
                }
            }
            if after.is_none() {
                self.cache.forget(before.card);
                for advert in self.adverts.iter().filter(|a| a.told.is_some()) {
                    add(&mut last, advert.shared());
                    add(&mut last, advert.unique(&self.host_name));
                }
                for record in &mut last {
                    record.ttl = 0;
                }
            }
            if last.iter().any(|r| r.ttl == 0) {
                for link in before.links() {
                    send(out, link, last.clone());
                }
            }
        }
        self.places = places;
        let links = self.links();
        self.waiting.retain(|w| links.contains(&w.link));
        self.sent.retain(|(link, _), _| links.contains(link));
        self.missing.clear();
        self.unsettled(now);
        // Section 8: on a new network, everything begins again.
        let at = now + self.random(PROBE_MS);
        for claim in self.adverts.iter_mut().map(|a| &mut a.claim) {
            (claim.phase, claim.at) = (Phase::Probing(0), at);
        }
        (self.host_claim.phase, self.host_claim.at) = (Phase::Probing(0), at);
        let at = now + 20 + self.random(100);
        for browse in &mut self.browses {
            (browse.at, browse.interval) = (at, SECOND);
            browse.heard.clear();
        }
    }

    pub fn advertise(&mut self, mut service: Service, now: u64) -> u64 {
        // A name that was kept from the last time goes on where it was.
        let number = split_number(&mut service.name);
        let kind = service.kind.clone();
        let id = self.id();
        if self.adverts.is_empty() {
            // Nobody has defended the host name while it was not in use.
            self.host_claim = Claim::new(now + self.random(PROBE_MS));
        }
        // Together with others that begin, which saves messages.
        let begins = |c: &Claim| (c.phase == Phase::Probing(0) && c.at >= now).then_some(c.at);
        let at = begins(&self.host_claim)
            .or_else(|| self.adverts.iter().find_map(|a| begins(&a.claim)))
            .unwrap_or_else(|| now + self.random(PROBE_MS));
        self.adverts.push(Advert {
            id,
            service,
            number: number - 1,
            instance: Name::default(),
            kind: service_name(&kind),
            claim: Claim::new(at),
            told: None,
            changed: None,
        });
        let index = self.adverts.len() - 1;
        self.adverts[index].next_number();
        self.number_apart(index);
        id
    }

    /// Two services of our own can have the same name. Nobody on the network tells us.
    fn number_apart(&mut self, index: usize) {
        while (self.adverts.iter().enumerate())
            .any(|(at, a)| at != index && a.instance == self.adverts[index].instance)
        {
            self.adverts[index].next_number();
        }
    }

    pub fn set_txt(&mut self, id: u64, txt: Vec<(String, String)>, now: u64) {
        if let Some(advert) = self.adverts.iter_mut().find(|a| a.id == id) {
            if advert.service.txt != txt {
                advert.service.txt = txt;
                let waits = advert.claim.phase == Phase::Announcing(0);
                if advert.claim.ours() && !waits {
                    let last = advert.changed.map(|at| at + CHANGE_MS);
                    let told = advert.told.map(|at| at + SECOND);
                    let at = now.max(last.unwrap_or(0)).max(told.unwrap_or(0));
                    advert.changed = Some(at);
                    advert.claim.phase = Phase::Announcing(0);
                    advert.claim.at = at;
                }
            }
        }
    }

    /// The name in use, once nobody objected to it.
    pub fn advertised(&self, id: u64) -> Option<String> {
        let advert = self.adverts.iter().find(|a| a.id == id)?;
        let ours = advert.claim.ours() && self.host_claim.ours();
        (ours && !self.places.is_empty()).then(|| advert.label())
    }

    pub fn withdraw(&mut self, id: u64, now: u64, out: &mut Vec<Outgoing>) {
        let Some(index) = self.adverts.iter().position(|a| a.id == id) else {
            return;
        };
        let advert = self.adverts.swap_remove(index);
        // Nobody has heard of it.
        if advert.told.is_none() {
            return;
        }
        // Others may still offer the same kind.
        let mut records: Vec<_> = advert.shared();
        records.pop();
        records.extend(advert.unique(&self.host_name.clone()));
        for record in &mut records {
            record.ttl = 0;
        }
        for link in self.links() {
            send(out, link, records.clone());
        }
        self.farewells.push(Farewell {
            at: now + SECOND,
            instance: advert.instance,
            records,
        });
    }

    pub fn withdraw_all(&mut self, now: u64, out: &mut Vec<Outgoing>) {
        for id in self.adverts.iter().map(|a| a.id).collect::<Vec<_>>() {
            self.withdraw(id, now, out);
        }
    }

    pub fn browse(&mut self, kind: &str, subtype: Option<&str>, now: u64) -> u64 {
        let id = self.id();
        self.unsettled(now);
        let kind = service_name(kind);
        let question = match subtype {
            Some(subtype) => kind.under(&[subtype, "_sub"]),
            None => kind.clone(),
        };
        let at = now + 20 + self.random(100);
        self.browses.push(Browse {
            id,
            heard: Vec::new(),
            question,
            kind,
            at,
            interval: SECOND,
        });
        id
    }

    pub fn stop(&mut self, id: u64) {
        self.browses.retain(|b| b.id != id);
        let browses = &self.browses;
        self.cache
            .keep(|name| browses.iter().any(|b| b.question == *name));
        self.missing.clear();
        self.settle_at = Some(0);
    }

    /// Changes when [`Core::found`] may give something else.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Everything complete that a browse has found, in a fixed order.
    pub fn found(&self, id: u64) -> Vec<Found> {
        let Some(browse) = self.browses.iter().find(|b| b.id == id) else {
            return Vec::new();
        };
        let of = |at: u32, name: &Name| self.cache.get(at, name).iter().map(|c| &c.record);
        let mut found = Vec::new();
        for at in self.places.iter().map(|p| p.card) {
            for pointer in of(at, &browse.question) {
                let Data::Ptr(instance) = &pointer.data else {
                    continue;
                };
                let Some(name) = instance.child_of(&browse.kind) else {
                    continue;
                };
                let txt = of(at, instance).find_map(|r| match &r.data {
                    Data::Txt(strings) => Some(strings),
                    _ => None,
                });
                let server = self.server(at, instance);
                let (Some((port, target)), Some(txt)) = (server, txt) else {
                    continue;
                };
                let mut addresses: Vec<IpAddr> = of(at, target)
                    .filter_map(|r| match r.data {
                        Data::A(ip) => Some(ip.into()),
                        Data::Aaaa(ip) => Some(ip.into()),
                        _ => None,
                    })
                    .collect();
                if addresses.is_empty() {
                    continue;
                }
                addresses.sort_unstable();
                addresses.dedup();
                found.push(Found {
                    name,
                    card: at,
                    host: target.text(),
                    addresses,
                    port,
                    txt: txt
                        .iter()
                        .filter_map(|s| {
                            let text = String::from_utf8_lossy(s);
                            let (key, value) = text.split_once('=').unwrap_or((&text, ""));
                            (!key.is_empty()).then(|| (key.to_ascii_lowercase(), value.to_owned()))
                        })
                        .collect(),
                });
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    /// The one to use, if there are several: the lowest priority, and among equals by
    /// chance after their weight, but always the same one here (RFC 6763, section 5).
    fn server(&self, card: u32, instance: &Name) -> Option<(u16, &Name)> {
        let mut servers: Vec<_> = self
            .cache
            .get(card, instance)
            .iter()
            .filter_map(|c| match &c.record.data {
                Data::Srv {
                    priority,
                    weight,
                    port,
                    target,
                } => Some((*priority, u64::from(*weight), c.received, *port, target)),
                _ => None,
            })
            .collect();
        let best = servers.iter().map(|s| s.0).min()?;
        servers.retain(|s| s.0 == best);
        let total: u64 = servers.iter().map(|s| s.1).sum();
        if total == 0 {
            let newest = servers.iter().max_by_key(|s| s.2)?;
            return Some((newest.3, newest.4));
        }
        servers.sort_by_key(|s| (s.3, s.4.key()));
        let mut left = self.taste % total;
        for (_, weight, _, port, target) in servers {
            if left < weight {
                return Some((port, target));
            }
            left -= weight;
        }
        None
    }

    pub fn receive(
        &mut self,
        link: Link,
        from: SocketAddr,
        message: Message,
        now: u64,
        out: &mut Vec<Outgoing>,
    ) {
        if message.code != 0 || !self.uses(link) {
            return;
        }
        if message.response {
            // Answers from another port are not multicast DNS (section 6).
            if from.port() == super::PORT {
                self.learn(link, from.ip(), message, now);
            }
        } else {
            self.contest(&message, now);
            // Answers to a simple resolver go to him alone.
            if from.port() == super::PORT {
                self.hear(link, from.ip(), &message, now);
            }
            self.answer(link, from, message, now, out);
        }
    }

    /// Somebody else asks what we want to ask, and knows no more: the answers come to us
    /// as well (section 7.3).
    fn hear(&mut self, link: Link, from: IpAddr, message: &Message, now: u64) {
        let mut ours = self.places.iter().flat_map(|p| &p.addresses);
        if self.browses.is_empty() || message.truncated || ours.any(|(ip, _)| *ip == from) {
            return;
        }
        for browse in &mut self.browses {
            let mut asked = message.questions.iter();
            let known = |r: &Record| {
                let mut cached = self.cache.get(link.card, &r.name).iter();
                r.name != browse.question || cached.any(|c| c.record.data == r.data)
            };
            if asked.any(|q| !q.unicast && q.kind == wire::PTR && q.name == browse.question)
                && message.answers.iter().all(known)
            {
                browse.heard.retain(|(of, _)| *of != link);
                browse.heard.push((link, now));
            }
        }
    }

    /// Somebody tells a record of ours as if it were soon over: tell it again (section 6.6).
    fn rescue(&mut self, link: Link, records: &[Record], now: u64) {
        if self.adverts.is_empty() || !self.host_claim.ours() {
            return;
        }
        let host = &self.host_name;
        // Another card of ours in the same network has told its addresses. For all others
        // that ends ours, so tell them as well (section 10.2).
        let from_other_card =
            |r: &Record| r.flush && r.ttl > 0 && r.name == *host && self.is_our_address(&r.data);
        let short = |r: &Record| match r.data {
            Data::Ptr(_) | Data::Txt(_) => r.ttl < OTHER_TTL / 2,
            _ => r.ttl < HOST_TTL / 2,
        };
        if !records.iter().any(|r| short(r) || from_other_card(r)) {
            return;
        }
        let own = self.addresses(link.card);
        let mut all = own.clone();
        for advert in self.adverts.iter().filter(|a| a.claim.ours()) {
            all.extend(advert.shared());
            all.extend(advert.unique(host));
        }
        let mut ours = Vec::new();
        for told in records {
            if short(told) {
                let same = |r: &&Record| r.name == told.name && r.data == told.data;
                add(&mut ours, all.iter().filter(same).cloned());
            } else if from_other_card(told) && !own.iter().any(|o| o.data == told.data) {
                add(&mut ours, own.iter().cloned());
            }
        }
        if !ours.is_empty() {
            self.answer_later(link, ours, Vec::new(), now);
        }
    }

    fn learn(&mut self, link: Link, from: IpAddr, message: Message, now: u64) {
        let mut records = message.answers;
        records.extend(message.additional);
        self.conflicts(&records, now);
        self.rescue(link, &records, now);
        // Somebody else has just given the same answer (section 7.4).
        for waiting in self.waiting.iter_mut().filter(|w| w.link == link) {
            keep(&mut waiting.answers, |ours| {
                let same = |r: &Record| r.name == ours.name && r.data == ours.data;
                !records.iter().any(|r| r.ttl >= ours.ttl && same(r))
            });
        }
        if self.browses.is_empty() {
            return;
        }
        // First what makes the others wanted.
        records.sort_by_key(|r| match r.data {
            Data::Ptr(_) => 0,
            Data::Srv { .. } => 1,
            _ => 2,
        });
        // A list that many share is never the whole truth of one (section 10.2).
        let whole = |r: &&Record| r.flush && !matches!(r.data, Data::Ptr(_));
        for record in records.iter().filter(whole) {
            self.cache.replace(link.card, record, now);
        }
        let mut new = false;
        for record in records {
            let browsed = self.browses.iter().any(|b| b.question == record.name);
            let later = self.random(21);
            new |= self
                .cache
                .learn(link.card, from, record, (browsed, later), now);
        }
        if new {
            self.unsettled(now);
        }
    }

    /// Ask for what a found instance still lacks.
    fn complete(&mut self, now: u64) {
        // Somebody who has the name says that it lacks this.
        let lacks = |at: u32, name: &Name, kind: u16| {
            let mut records = self.cache.get(at, name).iter();
            records.any(|c| matches!(&c.record.data, Data::Nsec(_, all) if !all.contains(&kind)))
        };
        let has = |at: u32, name: &Name, kinds: &[u16]| {
            let mut records = self.cache.get(at, name).iter();
            records.any(|c| kinds.contains(&c.record.data.kind()))
        };
        let mut wants = HashMap::new();
        for (at, cached) in self.cache.iter() {
            let mut want = |name: &Name, kind| {
                if wants.len() < MAX_MISSING && !lacks(at, name, kind) {
                    wants.insert((at, kind, name.key()), name.clone());
                }
            };
            match &cached.record.data {
                Data::Ptr(instance) => {
                    for kind in [wire::SRV, wire::TXT] {
                        if !has(at, instance, &[kind]) {
                            want(instance, kind);
                        }
                    }
                }
                Data::Srv { target, .. } if !has(at, target, &[wire::A, wire::AAAA]) => {
                    want(target, wire::A);
                    want(target, wire::AAAA);
                }
                _ => {}
            }
        }
        self.missing.retain(|m| {
            let key = (m.card, m.question.kind, m.question.name.key());
            wants.remove(&key).is_some()
        });
        for ((card, kind, _), name) in wants {
            self.missing.push(Missing {
                card,
                question: Question {
                    name,
                    kind,
                    unicast: false,
                },
                at: now,
                interval: SECOND,
            });
        }
    }

    fn unsettled(&mut self, now: u64) {
        let rested = self.settled.map_or(0, |at| at + REST_MS);
        self.settle_at.get_or_insert((now + SETTLE_MS).max(rested));
    }

    /// Somebody else uses our name with other data (section 9).
    fn conflicts(&mut self, records: &[Record], now: u64) {
        // While we ask whether a name is free, any record of it means no, and what came
        // before the first question does not count (section 8.1).
        let against = |phase: Phase, name: &Name, ours: &dyn Fn(&Data) -> bool, kinds: &[u16]| {
            phase != Phase::Probing(0)
                && records.iter().any(|r| {
                    r.ttl > 0
                        && r.name == *name
                        && !ours(&r.data)
                        && !self.is_echo(r, now)
                        && (matches!(phase, Phase::Probing(_)) || kinds.contains(&r.data.kind()))
                })
        };
        if self.adverts.is_empty() {
            return;
        }
        let ours = |data: &Data| self.is_our_address(data);
        let addresses = [wire::A, wire::AAAA];
        let host_lost = against(self.host_claim.phase, &self.host_name, &ours, &addresses);
        let host = &self.host_name;
        let lost: Vec<_> = (self.adverts.iter().enumerate())
            .filter(|(_, advert)| {
                let phase = advert.claim.phase;
                phase != Phase::Probing(0) && records.iter().any(|r| r.name == advert.instance) && {
                    let unique = advert.unique(host);
                    let ours = |data: &Data| unique.iter().any(|r| r.data == *data);
                    against(phase, &advert.instance, &ours, &[wire::SRV, wire::TXT])
                }
            })
            .map(|(index, _)| index)
            .collect();
        if host_lost {
            if self.host_claim.ours() {
                (self.host_claim.phase, self.host_claim.at) = (Phase::Probing(0), now);
            } else {
                self.rename_host(now);
            }
        }
        for index in lost {
            let advert = &mut self.adverts[index];
            if advert.claim.ours() {
                // First defend the name; the loser of the new probe renames.
                advert.claim.phase = Phase::Probing(0);
                advert.claim.at = now;
            } else if advert.claim.phase != Phase::Probing(0) {
                advert.next_number();
                advert.claim.retry(now);
                self.number_apart(index);
            }
        }
    }

    fn rename_host(&mut self, now: u64) {
        self.host_number += 1;
        let host = format!("{}-{}", self.host, self.host_number);
        self.host_name = Name::new([host.as_str(), "local"]);
        self.host_told = false;
        self.host_claim.retry(now);
        for advert in &mut self.adverts {
            advert.claim.phase = Phase::Probing(0);
            advert.claim.at = now;
        }
    }

    /// Two hosts probe for one name at once: the greater data wins, the other waits
    /// and then sees the winner (section 8.2).
    fn contest(&mut self, message: &Message, now: u64) {
        if message.authority.is_empty() {
            return;
        }
        let compare = |ours: &[Record]| {
            let list = |records: &[Record]| {
                let mut list: Vec<_> = records
                    .iter()
                    .map(|r| (r.data.kind(), r.data.bytes()))
                    .collect();
                list.sort_unstable();
                list
            };
            let theirs: Vec<_> = message
                .authority
                .iter()
                .filter(|r| r.name == ours[0].name && !self.is_echo(r, now))
                .cloned()
                .collect();
            !theirs.is_empty() && list(&theirs) > list(ours)
        };
        let mut host_lost = false;
        if !self.host_claim.ours() && !self.places.is_empty() {
            // Our own probe on another card carries other addresses of ours.
            let own = message
                .authority
                .iter()
                .any(|r| self.is_our_address(&r.data));
            let mut all = self.places.iter().map(|p| self.addresses(p.card));
            if !own && all.all(|ours| !ours.is_empty() && compare(&ours)) {
                host_lost = true;
            }
        }
        let asked = |a: &Advert| message.authority.iter().any(|r| r.name == a.instance);
        let lost: Vec<_> = (self.adverts.iter())
            .map(|a| !a.claim.ours() && asked(a) && compare(&a.unique(&self.host_name)))
            .collect();
        if host_lost {
            self.host_claim.phase = Phase::Probing(0);
            self.host_claim.at = now + SECOND;
        }
        for (advert, _) in self.adverts.iter_mut().zip(lost).filter(|(_, lost)| *lost) {
            advert.claim.phase = Phase::Probing(0);
            advert.claim.at = now + SECOND;
        }
    }

    fn answer(
        &mut self,
        link: Link,
        from: SocketAddr,
        message: Message,
        now: u64,
        out: &mut Vec<Outgoing>,
    ) {
        if message.questions.is_empty() {
            self.more_known(from, &message, now);
            return;
        }
        if self.adverts.is_empty() || !self.host_claim.ours() {
            return;
        }
        let (mut answers, mut additional) = self.answers(link.card, &message.questions);
        forget_known(&mut answers, &message.answers);
        if answers.is_empty() {
            return;
        }
        additional.retain(|r| !answers.contains(r));
        let place = self.places.iter().find(|p| p.card == link.card);
        let near = place.is_some_and(|p| p.is_near(from.ip()));
        if from.port() != super::PORT {
            // A simple resolver: it wants an ordinary answer (section 6.7).
            if near && self.may_answer_directly(link, from.ip(), now) {
                out.extend(simple_answer(link, from, message, answers, additional));
            }
            return;
        }
        let probe = !message.authority.is_empty();
        // Section 5.4: only to the asker, if all others have heard it not long ago.
        if near
            && !message.truncated
            && message.questions.iter().all(|q| q.unicast)
            && (probe || answers.iter().all(|r| self.is_well_known(link, r, now)))
            && self.may_answer_directly(link, from.ip(), now)
        {
            let whole = split(response(answers.clone(), additional.clone()), MAX_MESSAGE);
            if let [_] = &whole[..] {
                out.extend(whole.into_iter().map(|message| Outgoing {
                    link,
                    to: To::One(from),
                    message,
                }));
                return;
            }
        }
        let unique = answers.iter().all(|r| r.flush);
        if message.truncated && !probe {
            if self.waiting.len() < MAX_WAITING {
                let at = now + 400 + self.random(100);
                self.waiting.push(Waiting {
                    at,
                    link,
                    answers,
                    additional,
                    asker: Some((from, now + 2 * SECOND)),
                });
            }
        } else if probe || (unique && message.questions.len() == 1) {
            // Who begins with a name waits only 250 ms for the one who has it.
            let gap = if probe { PROBE_MS } else { SECOND };
            self.send_answers(link, answers, additional, gap, now, out);
        } else {
            self.answer_later(link, answers, additional, now);
        }
    }

    /// Together with others that are due soon.
    fn answer_later(
        &mut self,
        link: Link,
        answers: Vec<Record>,
        additional: Vec<Record>,
        now: u64,
    ) {
        let at = now + 20 + self.random(100);
        let mut all = self.waiting.iter();
        let index = all
            .position(|w| w.link == link && w.asker.is_none())
            .unwrap_or_else(|| {
                self.waiting.push(Waiting {
                    at,
                    link,
                    answers: Vec::new(),
                    additional: Vec::new(),
                    asker: None,
                });
                self.waiting.len() - 1
            });
        add(&mut self.waiting[index].answers, answers);
        add(&mut self.waiting[index].additional, additional);
    }

    /// Everybody has heard it within a quarter of its life time.
    fn is_well_known(&self, link: Link, record: &Record, now: u64) -> bool {
        let sent = self.sent.get(&(link, identity(record)));
        sent.is_some_and(|(at, matters)| at + matters > now)
    }

    fn may_answer_directly(&mut self, link: Link, asker: IpAddr, now: u64) -> bool {
        let (second, askers) = &mut self.direct;
        if *second != now / SECOND {
            *second = now / SECOND;
            askers.clear();
        }
        let all = askers.iter().filter(|(of, _)| *of == link).count();
        let same = askers.iter().filter(|(_, ip)| *ip == asker).count();
        let may = all < MAX_DIRECT && same < MAX_DIRECT_EACH;
        if may {
            askers.push((link, asker));
            self.counts.sent += 1;
        } else {
            self.counts.refused += 1;
        }
        may
    }

    /// Our records that answer the questions, and those that save the next question.
    fn answers(&self, card: u32, questions: &[Question]) -> (Vec<Record>, Vec<Record>) {
        let host = self.host_name.clone();
        let addresses = self.addresses(card);
        let kinds = kinds_of(&addresses);
        let (mut answers, mut additional) = (Vec::new(), Vec::new());
        let asked = |r: &Record| {
            questions
                .iter()
                .any(|q| (q.kind == wire::ANY || q.kind == r.data.kind()) && q.name == r.name)
        };
        // Asked for a type that a name of ours does not have.
        let in_vain = |name: &Name, kinds: &[u16]| {
            questions
                .iter()
                .any(|q| q.kind != wire::ANY && !kinds.contains(&q.kind) && q.name == *name)
        };
        let mut with_addresses = false;
        let all_kinds = Name::new(["_services", "_dns-sd", "_udp", "local"]);
        let concerned = |a: &&Advert| {
            let mut names = questions.iter().map(|q| &q.name);
            a.claim.ours() && names.any(|n| n.ends_like(&a.kind) || *n == all_kinds)
        };
        for advert in self.adverts.iter().filter(concerned) {
            let unique = advert.unique(&host);
            let shared: Vec<_> = advert.shared().into_iter().filter(asked).collect();
            let instance = shared
                .iter()
                .any(|r| matches!(&r.data, Data::Ptr(name) if *name == unique[0].name));
            let direct: Vec<_> = unique.iter().filter(|r| asked(r)).cloned().collect();
            with_addresses |= instance || !direct.is_empty();
            if in_vain(&unique[0].name, &[wire::TXT, wire::SRV]) {
                let nothing = nothing_but(&unique[0].name, &[wire::TXT, wire::SRV]);
                add(&mut answers, [nothing]);
            }
            if instance {
                add(&mut additional, unique);
            }
            add(&mut answers, shared);
            add(&mut answers, direct);
        }
        if in_vain(&host, &kinds) {
            add(&mut answers, [nothing_but(&host, &kinds)]);
        }
        let given = addresses.iter().filter(|r| asked(r)).cloned();
        let before = answers.len();
        add(&mut answers, given);
        // Who learns one address learns all, and what there is not (section 6.2).
        if with_addresses || answers.len() > before {
            add(&mut additional, addresses);
            if kinds.len() == 1 {
                add(&mut additional, [nothing_but(&host, &kinds)]);
            }
        }
        (answers, additional)
    }

    /// The rest of a long list of known answers (section 7.2).
    fn more_known(&mut self, from: SocketAddr, message: &Message, now: u64) {
        let pause = 400 + self.random(100);
        for waiting in &mut self.waiting {
            if let Some((_, last)) = waiting.asker.filter(|(asker, _)| *asker == from) {
                forget_known(&mut waiting.answers, &message.answers);
                if message.truncated {
                    waiting.at = (now + pause).min(last);
                }
            }
        }
    }

    /// To the group, but no record again within `gap` (section 6).
    fn send_answers(
        &mut self,
        link: Link,
        mut answers: Vec<Record>,
        mut additional: Vec<Record>,
        gap: u64,
        now: u64,
        out: &mut Vec<Outgoing>,
    ) {
        let sent = &mut self.sent;
        sent.retain(|_, (at, matters)| *at + *matters > now);
        let due = |r: &Record| {
            let last = sent.get(&(link, identity(r)));
            last.is_none_or(|(at, _)| at + gap <= now)
        };
        keep(&mut answers, due);
        if answers.is_empty() {
            return;
        }
        keep(&mut additional, due);
        additional.retain(|r| !answers.contains(r));
        for record in answers.iter().chain(&additional) {
            sent.insert((link, identity(record)), (now, quarter(record)));
        }
        self.remember(answers.iter().chain(&additional), now);
        let reply = response(answers, additional);
        if reply.write().len() <= MAX_MESSAGE {
            out.push(Outgoing {
                link,
                to: To::Group,
                message: reply,
            });
        } else {
            let mut records = reply.answers;
            records.extend(reply.additional);
            send(out, link, records);
        }
    }

    /// Do what is due. Call at [`Core::wake`] and after every change.
    pub fn poll(&mut self, now: u64, out: &mut Vec<Outgoing>) {
        self.claims(now, out);
        for waiting in self
            .waiting
            .extract_if(.., |w| w.at <= now)
            .collect::<Vec<_>>()
        {
            let Waiting {
                link,
                mut answers,
                mut additional,
                ..
            } = waiting;
            // Something can have changed since the question.
            answers.retain(|r| self.is_current(link.card, r));
            additional.retain(|r| self.is_current(link.card, r));
            self.send_answers(link, answers, additional, SECOND, now, out);
        }
        let links = self.links();
        for farewell in self.farewells.extract_if(.., |f| f.at <= now) {
            // Unless it is back.
            let mut names = self.adverts.iter().map(|a| &a.instance);
            if !names.any(|name| *name == farewell.instance) {
                for link in &links {
                    send(out, *link, farewell.records.clone());
                }
            }
        }
        if self.cache.expire(now) {
            self.unsettled(now);
        }
        if self.settle_at.is_some_and(|at| at <= now) {
            self.settle_at = None;
            self.settled = Some(now);
            self.revision += 1;
            self.complete(now);
        }
        self.ask(now, out);
    }

    fn claims(&mut self, now: u64, out: &mut Vec<Outgoing>) {
        if self.adverts.is_empty() || self.places.is_empty() {
            return;
        }
        let host = self.host_name.clone();
        let links = self.links();
        let count = links.len();
        let addresses: Vec<_> = links.iter().map(|l| self.addresses(l.card)).collect();
        // One message for all that is due at the same moment.
        let mut probes: Vec<Vec<(Question, Vec<Record>)>> = vec![Vec::new(); count];
        let mut news: Vec<Vec<Record>> = vec![Vec::new(); count];
        let question = |name: &Name| Question {
            name: name.clone(),
            kind: wire::ANY,
            // Section 8.1. The replies we need come to the group as well.
            unicast: false,
        };
        if step(&mut self.host_claim, now) {
            self.host_told |= self.host_claim.ours();
            for (i, addresses) in addresses.iter().enumerate() {
                if let Phase::Probing(_) = self.host_claim.phase {
                    probes[i].push((question(&host), addresses.clone()));
                } else {
                    news[i].extend(addresses.iter().cloned());
                }
            }
        }
        for advert in &mut self.adverts {
            // Nothing is announced that points to a host name we may lose.
            let probing = matches!(advert.claim.phase, Phase::Probing(sent) if sent < PROBES);
            if !probing && !self.host_claim.ours() {
                advert.claim.at = advert.claim.at.max(self.host_claim.at);
                continue;
            }
            if !step(&mut advert.claim, now) {
                continue;
            }
            let unique = advert.unique(&host);
            if advert.claim.ours() {
                advert.told = Some(now);
            }
            for (i, addresses) in addresses.iter().enumerate() {
                if let Phase::Probing(_) = advert.claim.phase {
                    probes[i].push((question(&unique[0].name), unique.to_vec()));
                } else {
                    add(&mut news[i], advert.shared());
                    add(&mut news[i], unique.iter().cloned());
                    add(&mut news[i], addresses.iter().cloned());
                }
            }
        }
        let said = probes.iter().flatten().flat_map(|(_, records)| records);
        let said: Vec<_> = said.chain(news.iter().flatten()).cloned().collect();
        if !said.is_empty() {
            self.remember(&said, now);
        }
        for (link, probes) in links.iter().zip(probes) {
            send_probes(out, *link, probes);
        }
        for (link, news) in links.iter().zip(news) {
            for record in &news {
                let key = (*link, identity(record));
                self.sent.insert(key, (now, quarter(record)));
            }
            if !news.is_empty() {
                send(out, *link, news);
            }
        }
    }

    fn ask(&mut self, now: u64, out: &mut Vec<Outgoing>) {
        let (second, count) = &mut self.asked;
        if *second != now / SECOND {
            (*second, *count) = (now / SECOND, 0);
        }
        let next = (*second + 1) * SECOND;
        let mut may = || {
            *count += 1;
            *count <= MAX_ASKED
        };
        // First those that were complete already. One that has no place is asked for the next
        // time, or ends.
        let mut due = self.cache.refresh(now);
        due.retain(|_| may());
        for missing in self.missing.iter_mut().filter(|m| m.at <= now) {
            if may() {
                due.push((missing.card, missing.question.clone()));
                missing.at = now + missing.interval;
                missing.interval = (missing.interval * 2).min(HOUR);
            } else {
                missing.at = next;
            }
        }
        for link in self.links() {
            let mut questions: Vec<Question> = Vec::new();
            let mut known = Vec::new();
            for browse in self.browses.iter().filter(|b| b.at <= now) {
                if browse
                    .heard
                    .iter()
                    .any(|(of, at)| *of == link && at + SECOND > now)
                {
                    continue;
                }
                questions.push(Question {
                    name: browse.question.clone(),
                    kind: wire::PTR,
                    unicast: false,
                });
            }
            for (card, question) in &due {
                if *card == link.card && !questions.contains(question) {
                    questions.push(question.clone());
                }
            }
            for question in questions.iter().filter(|q| q.kind == wire::PTR) {
                for c in self.cache.get(link.card, &question.name) {
                    let left = c.expires.saturating_sub(now);
                    // Only with more than half of its life left (section 7.1).
                    if left * 2 > c.expires - c.received {
                        known.push(Record {
                            // Never set in a question (section 10.2).
                            flush: false,
                            ttl: (left / SECOND) as u32,
                            ..c.record.clone()
                        });
                    }
                }
            }
            if questions.is_empty() {
                continue;
            }
            for chunk in split(
                Message {
                    questions,
                    answers: known,
                    ..Message::default()
                },
                MAX_MESSAGE,
            ) {
                out.push(Outgoing {
                    link,
                    to: To::Group,
                    message: chunk,
                });
            }
        }
        for browse in self.browses.iter_mut().filter(|b| b.at <= now) {
            browse.at = now + browse.interval;
            browse.interval = (browse.interval * 2).min(HOUR);
        }
    }

    /// When [`Core::poll`] is due next.
    pub fn wake(&self) -> Option<u64> {
        let claims = (!self.adverts.is_empty() && !self.places.is_empty()).then(|| {
            self.adverts
                .iter()
                .map(|a| &a.claim)
                .chain([&self.host_claim])
                .filter_map(Claim::wake)
        });
        claims
            .into_iter()
            .flatten()
            .chain(self.browses.iter().map(|b| b.at))
            .chain(self.missing.iter().map(|m| m.at))
            .chain(self.waiting.iter().map(|w| w.at))
            .chain(self.settle_at)
            .chain(self.farewells.iter().map(|f| f.at))
            .chain(self.cache.next())
            .min()
    }
}

/// Advance a claim that is due. The new phase says what to send.
fn step(claim: &mut Claim, now: u64) -> bool {
    if claim.phase == Phase::Settled || claim.at > now {
        return false;
    }
    (claim.phase, claim.at) = match claim.phase {
        Phase::Probing(sent) if sent < PROBES => (Phase::Probing(sent + 1), now + PROBE_MS),
        Phase::Probing(_) | Phase::Announcing(0) => (Phase::Announcing(1), now + SECOND),
        _ => (Phase::Settled, now),
    };
    true
}

/// Keeps what `needed` says. Records that are ours alone stay together with all others of
/// their name and type, since the new ones replace the old ones (section 10.2).
fn keep(records: &mut Vec<Record>, needed: impl Fn(&Record) -> bool) {
    let kept: Vec<_> = records.iter().filter(|r| needed(r)).cloned().collect();
    records.retain(|r| {
        let same = |k: &Record| k.name == r.name && k.data.kind() == r.data.kind();
        kept.iter().any(|k| k == r || (r.flush && same(k)))
    });
}

/// What the asker knows for long enough needs no answer (section 7.1).
fn forget_known(answers: &mut Vec<Record>, known: &[Record]) {
    keep(answers, |r| {
        !known
            .iter()
            .any(|k| k.name == r.name && k.data == r.data && k.ttl >= r.ttl / 2)
    });
}

/// Each record once.
fn add(to: &mut Vec<Record>, records: impl IntoIterator<Item = Record>) {
    for record in records {
        if !to.contains(&record) {
            to.push(record);
        }
    }
}

fn kinds_of(records: &[Record]) -> Vec<u16> {
    let mut kinds: Vec<_> = records.iter().map(|r| r.data.kind()).collect();
    kinds.sort_unstable();
    kinds.dedup();
    kinds
}

/// How long after a record went to the group an answer to one asker alone is enough.
fn quarter(record: &Record) -> u64 {
    (u64::from(record.ttl) * SECOND / 4).max(SECOND)
}

fn address_record(name: &Name, ip: IpAddr) -> Record {
    Record {
        name: name.clone(),
        flush: true,
        ttl: HOST_TTL,
        data: match ip {
            IpAddr::V4(ip) => Data::A(ip),
            IpAddr::V6(ip) => Data::Aaaa(ip),
        },
    }
}

fn response(answers: Vec<Record>, additional: Vec<Record>) -> Message {
    Message {
        response: true,
        answers,
        additional,
        ..Message::default()
    }
}

/// An ordinary answer for a simple resolver (section 6.7).
fn simple_answer(
    link: Link,
    from: SocketAddr,
    message: Message,
    answers: Vec<Record>,
    additional: Vec<Record>,
) -> Option<Outgoing> {
    let mut reply = response(answers, additional);
    reply.id = message.id;
    reply.questions = message.questions;
    // Only of use to somebody who remembers it.
    reply.additional.retain(|r| r.data.kind() != wire::NSEC);
    for record in reply.answers.iter_mut().chain(&mut reply.additional) {
        record.flush = false;
        record.ttl = record.ttl.min(LEGACY_TTL);
    }
    while reply.write().len() > MAX_MESSAGE {
        // The additional ones only save a question.
        if reply.additional.pop().is_none() {
            reply.truncated = true;
            reply.answers.pop()?;
        }
    }
    Some(Outgoing {
        link,
        to: To::One(from),
        message: reply,
    })
}

/// Records for the group.
fn send(out: &mut Vec<Outgoing>, link: Link, answers: Vec<Record>) {
    let parts = split(response(answers, Vec::new()), MAX_MESSAGE);
    out.extend(parts.into_iter().map(|message| Outgoing {
        link,
        to: To::Group,
        message,
    }));
}

/// Each question stays in one message with the records that we want to use.
fn send_probes(out: &mut Vec<Outgoing>, link: Link, probes: Vec<(Question, Vec<Record>)>) {
    let mut message = Message::default();
    for (question, records) in probes {
        let mut longer = message.clone();
        longer.questions.push(question.clone());
        longer.authority.extend(records.iter().cloned());
        if !message.questions.is_empty() && longer.write().len() > MAX_MESSAGE {
            out.push(Outgoing {
                link,
                to: To::Group,
                message: std::mem::take(&mut message),
            });
            message.questions.push(question);
            message.authority = records;
        } else {
            message = longer;
        }
    }
    if !message.questions.is_empty() {
        out.push(Outgoing {
            link,
            to: To::Group,
            message,
        });
    }
}

/// Several messages, if one would be too long for a frame.
fn split(message: Message, limit: usize) -> Vec<Message> {
    let long = message.write().len() > limit;
    if !long || message.answers.len() + message.questions.len() < 2 {
        return vec![message];
    }
    let (mut first, mut second) = (message.clone(), message);
    if first.answers.len() > 1 {
        second.answers = first.answers.split_off(first.answers.len() / 2);
        // The questions go once, and more known answers follow (section 7.2).
        second.questions.clear();
        first.truncated = !first.response;
    } else {
        second.questions = first.questions.split_off(first.questions.len() / 2);
        second.answers.clear();
    }
    let mut parts = split(first, limit);
    parts.extend(split(second, limit));
    parts
}

#[cfg(test)]
mod tests;
