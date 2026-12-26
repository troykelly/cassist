// SPDX-License-Identifier: Apache-2.0
//! Multicast DNS (RFC 6762) and service discovery (RFC 6763) without sockets or a
//! clock: messages and times come in, messages go out. Times are milliseconds.

mod cache;

use self::cache::{Cache, Learnt};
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
/// How long new records are collected before anybody looks at all of them. So the work does
/// not grow with the number of messages.
const SETTLE_MS: u64 = 20;
/// At least between two such looks, if much is going on.
const REST_MS: u64 = 200;
/// Questions a second about records that are soon over, and as many about missing ones.
/// Enough for hundreds of services, and an end to what false records can make us ask.
const MAX_ASKED: usize = 100;
/// As many of these for each sender.
const MAX_ASKED_EACH: usize = 20;
/// A new search begins only for a reason, and not more often than this, whatever is heard.
const AGAIN_MS: u64 = 60 * SECOND;
/// If we hear somebody again after so long, the network was perhaps away.
const SILENCE_MS: u64 = 300 * SECOND;
/// So many rivals in a row, and we say that the name does not get free.
const MANY_RIVALS: u32 = 5;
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
    /// Where our own messages come from, if not from one of the addresses.
    pub sources: Vec<IpAddr>,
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
    /// Since it was settled the last time: names lost, and rivals of any kind.
    conflicts: u32,
    rivals: u32,
}

impl Claim {
    fn new(at: u64) -> Self {
        Self {
            phase: Phase::Probing(0),
            at,
            conflicts: 0,
            rivals: 0,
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
        self.rivals += 1;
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
    /// Only the details changed since everything was told.
    only_txt: bool,
    /// Its finished records: those that others can have too, and those of its name.
    shared: Vec<Record>,
    unique: Vec<Record>,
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
    fn next_number(&mut self, host: &Name) {
        self.number += 1;
        self.instance = self.kind.under(&[&self.label()]);
        self.told = None;
        self.build(host);
    }

    /// Whenever the name, the details or the host has changed.
    fn build(&mut self, host: &Name) {
        self.shared = self.make_shared();
        self.unique = self.make_unique(host);
    }

    fn make_unique(&self, host: &Name) -> Vec<Record> {
        let name = &self.instance;
        let record = |ttl, data| Record {
            name: name.clone(),
            flush: true,
            ttl,
            data,
        };
        vec![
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

    fn make_shared(&self) -> Vec<Record> {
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
    /// Where that saved our last question. It never saves two in a row.
    spared: Vec<Link>,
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
    /// Who told about it.
    from: IpAddr,
    question: Question,
    at: u64,
    tries: u8,
    asked: u64,
    /// It is kept for a while after the answer. So details that come and go do not begin the
    /// question anew each time.
    open: bool,
}

/// What we know of a card from others there.
struct Heard {
    card: u32,
    /// When somebody else was last heard.
    last: u64,
    /// Something ended without a new answer, or nothing is known yet. Only then is it a
    /// reason for a new search that somebody is heard again.
    unsure: bool,
}

/// A service that a stream looks for or is connected to.
struct Need {
    id: u64,
    instance: Name,
    /// Where it answered the stream. Only this gives it a preference, never its name.
    address: Option<SocketAddr>,
    /// The stream looks for it: once it is missing, that begins a search.
    looking: bool,
}

pub(super) struct Core {
    places: Vec<Place>,
    needs: Vec<Need>,
    /// The address records of each card.
    own: Vec<(u32, Vec<Record>)>,
    /// The name of the list of all kinds of services.
    kinds: Name,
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
    /// A second, and the questions in it: about records soon over, and missing ones.
    asked: (u64, usize, usize),
    /// The same second, for each sender.
    asked_each: HashMap<IpAddr, usize>,
    /// When the present search began, and when the next one may, if there is a reason.
    began: Option<u64>,
    again_at: Option<u64>,
    /// When a card last came or changed.
    changed: Option<u64>,
    heard: Vec<Heard>,
    revision: u64,
    waiting: Vec<Waiting>,
    farewells: Vec<Farewell>,
    /// What we said lately, in questions too, and when.
    said: HashMap<Vec<u8>, u64>,
    /// Addresses that we had, and until when.
    former: Vec<(IpAddr, u64)>,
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
            needs: Vec::new(),
            own: Vec::new(),
            kinds: Name::new(["_services", "_dns-sd", "_udp", "local"]),
            began: None,
            again_at: None,
            changed: None,
            heard: Vec::new(),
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
            asked: (0, 0, 0),
            asked_each: HashMap::new(),
            revision: 0,
            waiting: Vec::new(),
            farewells: Vec::new(),
            said: HashMap::new(),
            former: Vec::new(),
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

    /// Whether a record is our own message that came back, perhaps from before a change. Only
    /// from our own address: a copy of this computer says the same as we do.
    fn is_echo(&self, from: IpAddr, record: &Record, now: u64) -> bool {
        let mut former = self.former.iter();
        let ours = self.is_us(from) || former.any(|(ip, at)| *ip == from && at + ECHO_MS > now);
        let said = self.said.get(&identity(record));
        ours && said.is_some_and(|at| at + ECHO_MS > now)
    }

    fn remember<'a>(&mut self, records: impl IntoIterator<Item = &'a Record>, now: u64) {
        self.said.retain(|_, at| *at + ECHO_MS > now);
        self.sent.retain(|_, (at, matters)| *at + *matters > now);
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
            return self.host_claim.ours() && known(addresses, &kinds_of(addresses));
        }
        let mut ours = self.adverts.iter().filter(|a| a.claim.ours());
        ours.any(|a| {
            a.shared.contains(record)
                || (a.instance == record.name && known(&a.unique, &[wire::TXT, wire::SRV]))
        })
    }

    fn links(&self) -> Vec<Link> {
        self.places.iter().flat_map(Place::links).collect()
    }

    /// All that is valid on this card, and nothing else (section 6.2).
    fn addresses(&self, card: u32) -> &[Record] {
        let own = self.own.iter().find(|(of, _)| *of == card);
        own.map_or(&[], |(_, records)| records)
    }

    /// Whenever a card or the name of this computer has changed.
    fn build(&mut self) {
        let name = &self.host_name;
        let records = |p: &Place| {
            let all = p.addresses.iter().map(|(ip, _)| address_record(name, *ip));
            (p.card, all.collect())
        };
        self.own = self.places.iter().map(records).collect();
        for advert in &mut self.adverts {
            advert.build(&self.host_name);
        }
    }

    /// Whether a message comes from this computer.
    fn is_us(&self, ip: IpAddr) -> bool {
        self.places
            .iter()
            .any(|p| p.sources.contains(&ip) || p.addresses.iter().any(|(a, _)| *a == ip))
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
    pub fn set_places(&mut self, mut places: Vec<Place>, now: u64, out: &mut Vec<Outgoing>) {
        // Nothing can be told where there is no socket or no address.
        places.retain(|p| (p.v4 || p.v6) && !p.addresses.is_empty());
        let old = std::mem::take(&mut self.places);
        self.former.retain(|(_, at)| *at + ECHO_MS > now);
        let ips = |p: &Place| {
            let told = p.addresses.iter().map(|(ip, _)| *ip);
            told.chain(p.sources.iter().copied()).collect::<Vec<_>>()
        };
        self.former
            .extend(old.iter().flat_map(ips).map(|ip| (ip, now)));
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
                    add(&mut last, &advert.shared);
                    add(&mut last, &advert.unique);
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
        self.build();
        let links = self.links();
        self.waiting.retain(|w| links.contains(&w.link));
        self.sent.retain(|(link, _), _| links.contains(link));
        self.unsettled(now);
        // Section 8: on a new network, everything begins again.
        let at = now + self.random(PROBE_MS);
        for claim in self.adverts.iter_mut().map(|a| &mut a.claim) {
            (claim.phase, claim.at) = (Phase::Probing(0), at);
        }
        (self.host_claim.phase, self.host_claim.at) = (Phase::Probing(0), at);
        let before = std::mem::take(&mut self.heard);
        let known = |card| before.iter().find(|h| h.card == card);
        self.heard = (self.places.iter())
            .map(|p| Heard {
                card: p.card,
                last: known(p.card).map_or(now, |h| h.last),
                unsure: known(p.card).is_none_or(|h| h.unsure),
            })
            .collect();
        // Where a card only went, there is nobody new to ask.
        let only_gone =
            self.places.len() < old.len() && self.places.iter().all(|p| old.contains(p));
        if !only_gone {
            self.cards_changed(now);
        }
    }

    /// The first change begins a search at once. A card that comes and goes all the time (a
    /// loose cable, bad Wi-Fi) shares the limit of all other reasons, and the last change is
    /// followed by a search within a minute.
    fn cards_changed(&mut self, now: u64) {
        let quiet = self.changed.is_none_or(|at| at + AGAIN_MS <= now);
        // The cards at the start are no change.
        if self.began.is_some() {
            self.changed = Some(now);
        }
        if quiet {
            self.begin_search(now);
        } else {
            self.search_again(now);
        }
        self.all_unsure();
    }

    fn all_unsure(&mut self) {
        for heard in &mut self.heard {
            heard.unsure = true;
        }
    }

    /// Ask everything anew, with short pauses at first (section 5.2: within one search they
    /// double, up to an hour). Only for a reason: a card, a person, a network that is back, or
    /// records that had to go. A second reason within a minute waits.
    pub fn search_again(&mut self, now: u64) {
        if self.browses.is_empty() {
            return;
        }
        let may = self.began.map_or(now, |at| at + AGAIN_MS);
        if may > now {
            self.again_at = Some(may);
            return;
        }
        self.begin_search(now);
    }

    fn begin_search(&mut self, now: u64) {
        (self.began, self.again_at) = (Some(now), None);
        // Where nobody is heard, the network is perhaps away, and the reason stays.
        for heard in &mut self.heard {
            heard.unsure &= heard.last + SILENCE_MS <= now;
        }
        let at = now + 20 + self.random(100);
        for browse in &mut self.browses {
            (browse.at, browse.interval) = (at, SECOND);
            browse.heard.clear();
            browse.spared.clear();
        }
        for lack in &mut self.missing {
            (lack.at, lack.tries) = (at, 0);
        }
    }

    /// A stream is set up with `name` under `kind`.
    pub fn need(&mut self, id: u64, kind: &str, name: &str) {
        self.needs.push(Need {
            id,
            instance: service_name(kind).under(&[name]),
            address: None,
            looking: false,
        });
    }

    /// The stream got its service from this address. As long as the list agrees, that service
    /// does not have to go for others.
    pub fn connected(&mut self, id: u64, address: SocketAddr) {
        if let Some(need) = self.needs.iter_mut().find(|n| n.id == id) {
            need.address = Some(address);
            self.cache.connected(id, need.instance.clone(), address);
            // The list can show another server or address first now.
            self.settle_at = Some(0);
        }
    }

    pub fn release(&mut self, id: u64) {
        let was_connected = |need: &Need| need.id == id && need.address.is_some();
        if self.needs.iter().any(was_connected) {
            // The list can show another server or address first now.
            self.settle_at = Some(0);
        }
        self.needs.retain(|n| n.id != id);
        self.cache.release(id);
    }

    /// The stream has lost its sound, or was asked to play. If its service is missing, or as
    /// soon as it is, that is a reason for one new search.
    pub fn look_for(&mut self, id: u64, now: u64) {
        if let Some(need) = self.needs.iter_mut().find(|n| n.id == id) {
            need.looking = true;
            self.look(now);
        }
    }

    fn look(&mut self, now: u64) {
        let lost: Vec<_> = (self.needs.iter().enumerate())
            .filter(|(_, need)| need.looking && !self.is_there(need))
            .map(|(at, _)| at)
            .collect();
        for at in &lost {
            self.needs[*at].looking = false;
        }
        if !lost.is_empty() {
            self.search_again(now);
        }
    }

    /// In the list, and at the address that is known if there is one. A false one under the
    /// same name does not hide that it is lost.
    fn is_there(&self, need: &Need) -> bool {
        self.places.iter().any(|p| {
            let has = |name: &Name, kinds: &[u16]| {
                let mut records = self.cache.get(p.card, name).iter();
                records.any(|c| kinds.contains(&c.record.data.kind()))
            };
            let server = match need.address {
                Some(address) => self.cache.server_at(p.card, &need.instance, address),
                None => self.server(p.card, &need.instance),
            };
            server.is_some_and(|(_, host)| has(host, &[wire::A, wire::AAAA]))
                && has(&need.instance, &[wire::TXT])
        })
    }

    /// When services were last left out, because there are more than we keep.
    pub fn left_out(&self) -> Option<u64> {
        self.cache.left_out()
    }

    /// Somebody else is there. After a long silence, what was lost can be back.
    fn heard_somebody(&mut self, card: u32, now: u64) {
        let Some(heard) = self.heard.iter_mut().find(|h| h.card == card) else {
            return;
        };
        let silence = now.saturating_sub(std::mem::replace(&mut heard.last, now));
        let lost = heard.unsure || self.missing.iter().any(|m| m.open && m.card == card);
        if silence >= SILENCE_MS && lost && !self.browses.is_empty() {
            self.search_again(now);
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
            only_txt: false,
            shared: Vec::new(),
            unique: Vec::new(),
        });
        let index = self.adverts.len() - 1;
        self.adverts[index].next_number(&self.host_name);
        self.number_apart(index);
        id
    }

    /// Two services of our own can have the same name. Nobody on the network tells us.
    fn number_apart(&mut self, index: usize) {
        while (self.adverts.iter().enumerate())
            .any(|(at, a)| at != index && a.instance == self.adverts[index].instance)
        {
            self.adverts[index].next_number(&self.host_name);
        }
    }

    pub fn set_txt(&mut self, id: u64, txt: Vec<(String, String)>, now: u64) {
        if let Some(advert) = self.adverts.iter_mut().find(|a| a.id == id) {
            if advert.service.txt != txt {
                advert.service.txt = txt;
                advert.build(&self.host_name);
                let waits = advert.claim.phase == Phase::Announcing(0);
                if advert.claim.ours() && !waits {
                    let last = advert.changed.map(|at| at + CHANGE_MS);
                    let told = advert.told.map(|at| at + SECOND);
                    let at = now.max(last.unwrap_or(0)).max(told.unwrap_or(0));
                    advert.changed = Some(at);
                    advert.only_txt = advert.claim.phase == Phase::Settled || advert.only_txt;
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

    /// Others claim the name again and again, so it does not get free.
    pub fn disputed(&self, id: u64) -> bool {
        let advert = self.adverts.iter().find(|a| a.id == id);
        advert.is_some_and(|a| {
            let mut claims = [&a.claim, &self.host_claim].into_iter();
            claims.any(|c| !c.ours() && c.rivals >= MANY_RIVALS)
        })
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
        let mut records = advert.shared;
        records.pop();
        records.extend(advert.unique);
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
            spared: Vec::new(),
            question,
            kind,
            at,
            interval: SECOND,
        });
        if self.missing.iter().any(|m| m.open) {
            self.search_again(now);
        }
        id
    }

    pub fn stop(&mut self, id: u64) {
        self.browses.retain(|b| b.id != id);
        let browses = &self.browses;
        self.cache
            .keep(|name| browses.iter().any(|b| b.question == *name));
        if self.browses.is_empty() {
            self.again_at = None;
        }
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
                // Anybody can add an address, so the one that answered comes first.
                let used = self.cache.used_servers(at, instance).next();
                let answered = used.map(|(.., address)| address);
                addresses.sort_unstable_by_key(|ip| (Some(*ip) != answered, *ip));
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
        // Where a stream is connected, nobody else gets in between by the name.
        if let Some((port, host, _)) = self.cache.used_servers(card, instance).next() {
            return Some((port, host));
        }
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
        // One whose address nobody has told cannot be used: then the next one (RFC 2782).
        let has_address = |host: &Name| {
            let mut records = self.cache.get(card, host).iter();
            records.any(|c| matches!(c.record.data, Data::A(_) | Data::Aaaa(_)))
        };
        if servers.len() > 1 && servers.iter().any(|s| has_address(s.4)) {
            servers.retain(|s| has_address(s.4));
        }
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
        // Another program on this computer is heard also without a network.
        if !self.is_us(from.ip()) {
            self.heard_somebody(link.card, now);
        }
        if message.response {
            // Answers from another port are not multicast DNS (section 6).
            if from.port() == super::PORT {
                self.learn(link, from.ip(), message, now);
            }
        } else {
            self.contest(link.card, from.ip(), &message, now);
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
        let mut places = self.places.iter();
        let near = places.any(|p| p.card == link.card && p.is_near(from));
        if self.browses.is_empty() || message.truncated || !near || self.is_us(from) {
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
        let mut ours = Vec::new();
        for told in records {
            if short(told) {
                let same = |r: &&Record| r.name == told.name && r.data == told.data;
                add(&mut ours, own.iter().filter(same));
                for advert in self.adverts.iter().filter(|a| a.claim.ours()) {
                    let all = advert.shared.iter().chain(&advert.unique);
                    add(&mut ours, all.filter(same));
                }
            } else if from_other_card(told) && !own.iter().any(|o| o.data == told.data) {
                add(&mut ours, own);
            }
        }
        if !ours.is_empty() {
            self.answer_later(link, ours, Vec::new(), now);
        }
    }

    fn learn(&mut self, link: Link, from: IpAddr, message: Message, now: u64) {
        let mut records = message.answers;
        records.extend(message.additional);
        self.conflicts(from, &records, now);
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
            let chance = self.random(u64::MAX);
            let learnt = self
                .cache
                .learn(link.card, from, record, (browsed, chance), now);
            new |= learnt != Learnt::Nothing;
            if learnt == Learnt::MadeRoom {
                // Whoever had to go for false ones answers again. Others decide when this
                // happens, so it has no limit of its own but shares the one for everything.
                self.search_again(now);
            }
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
                if !lacks(at, name, kind) {
                    wants.insert((at, kind, name.key()), (name.clone(), cached.from));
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
        self.missing.retain_mut(|m| {
            let key = (m.card, m.question.kind, m.question.name.key());
            m.open = wants.remove(&key).is_some();
            m.open || (m.tries > 0 && m.asked + AGAIN_MS > now)
        });
        for ((card, kind, _), (name, from)) in wants {
            self.missing.push(Missing {
                card,
                from,
                question: Question {
                    name,
                    kind,
                    unicast: false,
                },
                at: now,
                tries: 0,
                asked: 0,
                open: true,
            });
        }
    }

    fn unsettled(&mut self, now: u64) {
        let rested = self.settled.map_or(0, |at| at + REST_MS);
        self.settle_at.get_or_insert((now + SETTLE_MS).max(rested));
    }

    /// Somebody else uses our name with other data (section 9).
    fn conflicts(&mut self, from: IpAddr, records: &[Record], now: u64) {
        // While we ask whether a name is free, any record of it means no, and what came
        // before the first question does not count (section 8.1).
        let against = |phase: Phase, name: &Name, ours: &dyn Fn(&Data) -> bool, kinds: &[u16]| {
            phase != Phase::Probing(0)
                && records.iter().any(|r| {
                    r.ttl > 0
                        && r.name == *name
                        && !ours(&r.data)
                        && !self.is_echo(from, r, now)
                        && (matches!(phase, Phase::Probing(_)) || kinds.contains(&r.data.kind()))
                })
        };
        if self.adverts.is_empty() {
            return;
        }
        let ours = |data: &Data| self.is_our_address(data);
        let addresses = [wire::A, wire::AAAA];
        let host_lost = against(self.host_claim.phase, &self.host_name, &ours, &addresses);
        let lost: Vec<_> = (self.adverts.iter().enumerate())
            .filter(|(_, advert)| {
                let phase = advert.claim.phase;
                let ours = |data: &Data| advert.unique.iter().any(|r| r.data == *data);
                against(phase, &advert.instance, &ours, &[wire::SRV, wire::TXT])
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
                advert.next_number(&self.host_name);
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
        self.build();
        self.host_claim.retry(now);
        for advert in &mut self.adverts {
            advert.claim.phase = Phase::Probing(0);
            advert.claim.at = now;
        }
    }

    /// Two hosts probe for one name at once: the greater data wins, the other waits
    /// and then sees the winner (section 8.2).
    fn contest(&mut self, card: u32, from: IpAddr, message: &Message, now: u64) {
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
                .filter(|r| r.name == ours[0].name && !self.is_echo(from, r, now))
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
            host_lost = !own && compare(self.addresses(card));
        }
        let asked = |a: &Advert| message.authority.iter().any(|r| r.name == a.instance);
        let lost: Vec<_> = (self.adverts.iter())
            .map(|a| !a.claim.ours() && asked(a) && compare(&a.unique))
            .collect();
        if host_lost {
            self.host_claim.phase = Phase::Probing(0);
            self.host_claim.at = now + SECOND;
            self.host_claim.rivals += 1;
        }
        for (advert, _) in self.adverts.iter_mut().zip(lost).filter(|(_, lost)| *lost) {
            advert.claim.phase = Phase::Probing(0);
            advert.claim.at = now + SECOND;
            advert.claim.rivals += 1;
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
            let at = now + 400 + self.random(100);
            let mut all = self.waiting.iter_mut();
            let same = |w: &&mut Waiting| w.link == link && w.asker.is_some_and(|a| a.0 == from);
            if let Some(waiting) = all.find(same) {
                add(&mut waiting.answers, &answers);
                add(&mut waiting.additional, &additional);
            } else if self.waiting.len() < MAX_WAITING {
                self.waiting.push(Waiting {
                    at,
                    link,
                    answers,
                    additional,
                    asker: Some((from, now + 2 * SECOND)),
                });
            } else {
                // Too many at once: then without waiting for what they know.
                self.answer_later(link, answers, additional, now);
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
        add(&mut self.waiting[index].answers, &answers);
        add(&mut self.waiting[index].additional, &additional);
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
        let host = &self.host_name;
        let concerned = |a: &&Advert| {
            let mut names = questions.iter().map(|q| &q.name);
            a.claim.ours() && names.any(|n| n.ends_like(&a.kind) || *n == self.kinds)
        };
        // Most questions at home are for others.
        if !questions.iter().any(|q| q.name == *host) && !self.adverts.iter().any(|a| concerned(&a))
        {
            return (Vec::new(), Vec::new());
        }
        let addresses = self.addresses(card);
        let kinds = kinds_of(addresses);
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
        for advert in self.adverts.iter().filter(concerned) {
            let unique = &advert.unique;
            let shared = || advert.shared.iter().filter(|r| asked(r));
            let instance =
                shared().any(|r| matches!(&r.data, Data::Ptr(name) if *name == advert.instance));
            with_addresses |= instance || unique.iter().any(&asked);
            if in_vain(&advert.instance, &[wire::TXT, wire::SRV]) {
                let nothing = nothing_but(&advert.instance, &[wire::TXT, wire::SRV]);
                add(&mut answers, &[nothing]);
            }
            if instance {
                add(&mut additional, unique);
            }
            add(&mut answers, shared());
            add(&mut answers, unique.iter().filter(|r| asked(r)));
        }
        if in_vain(host, &kinds) {
            add(&mut answers, &[nothing_but(host, &kinds)]);
        }
        let before = answers.len();
        add(&mut answers, addresses.iter().filter(|r| asked(r)));
        // Who learns one address learns all, and what there is not (section 6.2).
        if with_addresses || answers.len() > before {
            add(&mut additional, addresses);
            if kinds.len() == 1 {
                add(&mut additional, &[nothing_but(host, &kinds)]);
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

    /// Without what the group heard less than `gap` ago.
    fn keep_due(&self, link: Link, records: &mut Vec<Record>, gap: u64, now: u64) {
        keep(records, |r| {
            let last = self.sent.get(&(link, identity(r)));
            last.is_none_or(|(at, _)| at + gap <= now)
        });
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
        self.keep_due(link, &mut answers, gap, now);
        if answers.is_empty() {
            return;
        }
        self.keep_due(link, &mut additional, gap, now);
        additional.retain(|r| !answers.contains(r));
        for record in answers.iter().chain(&additional) {
            self.sent
                .insert((link, identity(record)), (now, quarter(record)));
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
        let over = self.farewells.iter().any(|f| f.at <= now);
        let links = if over { self.links() } else { Vec::new() };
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
            // On whichever card: where others are heard, there is no silence to end.
            self.all_unsure();
            self.unsettled(now);
        }
        if self.settle_at.is_some_and(|at| at <= now) {
            self.settle_at = None;
            self.settled = Some(now);
            self.revision += 1;
            self.complete(now);
            self.look(now);
        }
        if self.again_at.is_some_and(|at| at <= now) {
            self.search_again(now);
        }
        self.ask(now, out);
    }

    fn is_claim_due(&self, now: u64) -> bool {
        let claims = self.adverts.iter().map(|a| &a.claim);
        let mut wakes = claims.chain([&self.host_claim]).filter_map(Claim::wake);
        wakes.any(|at| at <= now)
    }

    fn claims(&mut self, now: u64, out: &mut Vec<Outgoing>) {
        if self.adverts.is_empty() || self.places.is_empty() || !self.is_claim_due(now) {
            return;
        }
        let host = self.host_name.clone();
        let links = self.links();
        let count = links.len();
        let addresses: Vec<_> = links
            .iter()
            .map(|l| self.addresses(l.card).to_vec())
            .collect();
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
            // Whoever checks a name again tells everything afterwards.
            advert.only_txt &= advert.claim.ours();
            // Nothing is announced that points to a host name we may lose.
            let probing = matches!(advert.claim.phase, Phase::Probing(sent) if sent < PROBES);
            if !probing && !self.host_claim.ours() {
                advert.claim.at = advert.claim.at.max(self.host_claim.at);
                continue;
            }
            if !step(&mut advert.claim, now) {
                continue;
            }
            let unique = &advert.unique;
            if advert.claim.ours() {
                advert.told = Some(now);
            }
            for (i, addresses) in addresses.iter().enumerate() {
                if let Phase::Probing(_) = advert.claim.phase {
                    probes[i].push((question(&unique[0].name), unique.to_vec()));
                } else {
                    if advert.only_txt {
                        let is_txt = |r: &&Record| matches!(r.data, Data::Txt(_));
                        add(&mut news[i], unique.iter().filter(is_txt));
                        continue;
                    }
                    add(&mut news[i], &advert.shared);
                    add(&mut news[i], unique);
                    add(&mut news[i], addresses);
                }
            }
            advert.only_txt &= advert.claim.phase != Phase::Settled;
        }
        for (link, news) in links.iter().zip(&mut news) {
            self.keep_due(*link, news, SECOND, now);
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
        let chance = self.random(u64::MAX);
        let (second, old, missing) = &mut self.asked;
        if *second != now / SECOND {
            (*second, *old, *missing) = (now / SECOND, 0, 0);
            self.asked_each.clear();
        }
        let next = (*second + 1) * SECOND;
        let each = &mut self.asked_each;
        let mut may = |count: &mut usize, from: IpAddr| {
            let of_this = each.entry(from).or_default();
            let may = *count < MAX_ASKED && *of_this < MAX_ASKED_EACH;
            if may {
                *count += 1;
                *of_this += 1;
            }
            may
        };
        // What is in use comes first and has no limit: false services must not use it up.
        let (first, mut soon_over): (Vec<_>, Vec<_>) = (self.cache.refresh(now).into_iter())
            .partition(|(card, _, q)| self.cache.is_in_use(*card, &q.name));
        if soon_over.len() > MAX_ASKED_EACH {
            // By chance, so that it is not always the same ones that have to wait.
            let start = chance as usize % soon_over.len();
            soon_over.rotate_left(start);
        }
        soon_over.retain(|(_, from, _)| may(old, *from));
        let mut due: Vec<_> = first
            .into_iter()
            .chain(soon_over)
            .map(|(card, _, q)| (card, q))
            .collect();
        for lack in self.missing.iter_mut().filter(|m| m.open && m.at <= now) {
            if self.cache.is_in_use(lack.card, &lack.question.name) || may(missing, lack.from) {
                due.push((lack.card, lack.question.clone()));
                lack.asked = now;
                lack.at = now + (SECOND << lack.tries).min(HOUR);
                // 4,096 s are more than an hour.
                lack.tries = (lack.tries + 1).min(12);
            } else {
                lack.at = next;
            }
        }
        if due.is_empty() && !self.browses.iter().any(|b| b.at <= now) {
            return;
        }
        for link in self.links() {
            let mut questions: Vec<Question> = Vec::new();
            let mut known = Vec::new();
            for browse in self.browses.iter_mut().filter(|b| b.at <= now) {
                let mut heard = browse.heard.iter();
                if heard.any(|(of, at)| *of == link && at + SECOND > now)
                    && !browse.spared.contains(&link)
                {
                    browse.spared.push(link);
                    continue;
                }
                browse.spared.retain(|of| *of != link);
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
            .chain(self.missing.iter().filter(|m| m.open).map(|m| m.at))
            .chain(self.again_at)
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
        _ => {
            (claim.conflicts, claim.rivals) = (0, 0);
            (Phase::Settled, now)
        }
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
fn add<'a>(to: &mut Vec<Record>, records: impl IntoIterator<Item = &'a Record>) {
    for record in records {
        if !to.contains(record) {
            to.push(record.clone());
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
