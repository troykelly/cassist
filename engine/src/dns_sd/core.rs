// SPDX-License-Identifier: Apache-2.0
//! Multicast DNS (RFC 6762) and service discovery (RFC 6763) without sockets or a
//! clock: messages and times come in, messages go out. Times are milliseconds.

mod cache;

use self::cache::Cache;
use super::wire::{self, Data, Message, Name, Question, Record};
use super::{Found, Service};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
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
/// Askers whose list of known answers is waited for.
const MAX_WAITING: usize = 64;
/// Answers a second for simple resolvers, on each interface. They go to one address, which
/// can be forged, so they must never become a flood for somebody else.
const MAX_SIMPLE: u32 = 10;
/// Keeps one message inside an Ethernet frame.
const MAX_MESSAGE: usize = 1_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum To {
    Group,
    One(SocketAddr),
}

#[derive(Debug)]
pub(super) struct Outgoing {
    pub interface: usize,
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
    claim: Claim,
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

    fn instance(&self) -> Name {
        service_name(&self.service.kind).under(&[&self.label()])
    }

    fn unique(&self, host: &Name) -> [Record; 2] {
        let name = self.instance();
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
        let kind = service_name(&self.service.kind);
        let instance = kind.under(&[&self.label()]);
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
            kind,
        ));
        records
    }
}

struct Browse {
    id: u64,
    /// What is asked for, with a subtype in front if there is one.
    question: Name,
    kind: Name,
    at: u64,
    interval: u64,
}

/// Answers for the group, collected so that they go together.
struct Waiting {
    at: u64,
    interface: usize,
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
    interface: usize,
    question: Question,
    at: u64,
    interval: u64,
}

pub(super) struct Core {
    interfaces: Vec<Ipv4Addr>,
    host: String,
    host_number: u32,
    host_claim: Claim,
    adverts: Vec<Advert>,
    browses: Vec<Browse>,
    cache: Cache,
    missing: Vec<Missing>,
    /// When to look at the records again.
    settle_at: Option<u64>,
    revision: u64,
    waiting: Vec<Waiting>,
    farewells: Vec<Farewell>,
    /// When our records went to the group.
    sent: HashMap<(usize, Vec<u8>), u64>,
    /// The second, and the answers for simple resolvers in it.
    simple: Vec<(u64, u32)>,
    random: u64,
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

/// Under a name that is ours, there is nothing but these types, given in rising order
/// (section 6.1 and RFC 4034, section 4.1).
fn nothing_but(name: &Name, kinds: &[u16]) -> Record {
    let mut bits = Vec::new();
    for kind in kinds {
        let at = usize::from(kind / 8);
        if bits.len() <= at {
            bits.resize(at + 1, 0);
        }
        bits[at] |= 0x80 >> (kind % 8);
    }
    let mut data = Data::Ptr(name.clone()).bytes();
    data.extend([0, bits.len() as u8]);
    data.extend(bits);
    Record {
        name: name.clone(),
        flush: true,
        ttl: HOST_TTL,
        data: Data::Other(wire::NSEC, data),
    }
}

impl Core {
    pub fn new(host: String, interfaces: Vec<Ipv4Addr>, seed: u64) -> Self {
        Self {
            simple: vec![(0, 0); interfaces.len()],
            interfaces,
            host,
            host_number: 1,
            host_claim: Claim::new(0),
            adverts: Vec::new(),
            browses: Vec::new(),
            cache: Cache::default(),
            missing: Vec::new(),
            settle_at: None,
            revision: 0,
            waiting: Vec::new(),
            farewells: Vec::new(),
            sent: HashMap::new(),
            random: seed | 1,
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

    fn host_name(&self) -> Name {
        if self.host_number == 1 {
            Name::new([self.host.as_str(), "local"])
        } else {
            Name::new([
                format!("{}-{}", self.host, self.host_number).as_str(),
                "local",
            ])
        }
    }

    fn address(&self, interface: usize) -> Record {
        Record {
            name: self.host_name(),
            flush: true,
            ttl: HOST_TTL,
            data: Data::A(self.interfaces[interface]),
        }
    }

    pub fn advertise(&mut self, service: Service, now: u64) -> u64 {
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
            number: 1,
            claim: Claim::new(at),
        });
        id
    }

    pub fn set_txt(&mut self, id: u64, txt: Vec<(String, String)>, now: u64) {
        if let Some(advert) = self.adverts.iter_mut().find(|a| a.id == id) {
            if advert.service.txt != txt {
                advert.service.txt = txt;
                if advert.claim.ours() {
                    advert.claim.phase = Phase::Announcing(0);
                    advert.claim.at = now;
                }
            }
        }
    }

    /// The name in use, once nobody objected to it.
    pub fn advertised(&self, id: u64) -> Option<String> {
        let advert = self.adverts.iter().find(|a| a.id == id)?;
        (advert.claim.ours() && self.host_claim.ours()).then(|| advert.label())
    }

    pub fn withdraw(&mut self, id: u64, now: u64, out: &mut Vec<Outgoing>) {
        let Some(index) = self.adverts.iter().position(|a| a.id == id) else {
            return;
        };
        let advert = self.adverts.swap_remove(index);
        if !advert.claim.ours() {
            return;
        }
        // Others may still offer the same kind.
        let mut records: Vec<_> = advert.shared();
        records.pop();
        records.extend(advert.unique(&self.host_name()));
        for record in &mut records {
            record.ttl = 0;
        }
        // An answer that still waits must not bring it back.
        let stays = |r: &Record| {
            let mut gone = records.iter();
            !gone.any(|gone| gone.name == r.name && gone.data == r.data)
        };
        for waiting in &mut self.waiting {
            waiting.answers.retain(stays);
            waiting.additional.retain(stays);
        }
        for interface in 0..self.interfaces.len() {
            send(out, interface, records.clone());
        }
        self.farewells.push(Farewell {
            at: now + SECOND,
            instance: records[records.len() - 1].name.clone(),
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
        let of = |at: usize, name: &Name| self.cache.get(at, name).iter().map(|c| &c.record);
        let mut found = Vec::new();
        for (at, interface) in self.interfaces.iter().enumerate() {
            for pointer in of(at, &browse.question) {
                let Data::Ptr(instance) = &pointer.data else {
                    continue;
                };
                let Some(name) = instance.child_of(&browse.kind) else {
                    continue;
                };
                let (mut server, mut txt) = (None, None);
                for record in of(at, instance) {
                    match &record.data {
                        Data::Srv { port, target, .. } => server = Some((*port, target)),
                        Data::Txt(strings) => txt = Some(strings),
                        _ => {}
                    }
                }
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
                    interface: *interface,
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

    pub fn receive(
        &mut self,
        interface: usize,
        from: SocketAddr,
        message: Message,
        now: u64,
        out: &mut Vec<Outgoing>,
    ) {
        if message.code != 0 {
            return;
        }
        if message.response {
            // Answers from another port are not multicast DNS (section 6).
            if from.port() == super::PORT {
                self.learn(interface, from.ip(), message, now);
            }
        } else {
            self.contest(&message, now);
            self.answer(interface, from, message, now, out);
        }
    }

    fn learn(&mut self, interface: usize, from: IpAddr, message: Message, now: u64) {
        let mut records = message.answers;
        records.extend(message.additional);
        self.conflicts(&records, now);
        if self.browses.is_empty() {
            return;
        }
        // First what makes the others wanted.
        records.sort_by_key(|r| match r.data {
            Data::Ptr(_) => 0,
            Data::Srv { .. } => 1,
            _ => 2,
        });
        for record in records.iter().filter(|r| r.flush) {
            self.cache.replace(interface, record, now);
        }
        for record in records {
            let browsed = self.browses.iter().any(|b| b.question == record.name);
            self.cache.learn(interface, from, record, browsed, now);
        }
        self.unsettled(now);
    }

    /// Ask for what a found instance still lacks.
    fn complete(&mut self, now: u64) {
        let has = |at: usize, name: &Name, kinds: &[u16]| {
            let mut records = self.cache.get(at, name).iter();
            records.any(|c| kinds.contains(&c.record.data.kind()))
        };
        let mut wants = HashMap::new();
        for (at, cached) in self.cache.iter() {
            let mut want = |name: &Name, kind| {
                if wants.len() < MAX_MISSING {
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
            let key = (m.interface, m.question.kind, m.question.name.key());
            wants.remove(&key).is_some()
        });
        for ((interface, kind, _), name) in wants {
            self.missing.push(Missing {
                interface,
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
        self.settle_at.get_or_insert(now + SETTLE_MS);
    }

    /// Somebody else uses our name with other data: take another name.
    fn conflicts(&mut self, records: &[Record], now: u64) {
        let host = self.host_name();
        if records.iter().any(|r| {
            r.ttl > 0
                && r.name == host
                && matches!(r.data, Data::A(ip) if !self.interfaces.contains(&ip))
        }) {
            self.rename_host(now);
        }
        let host = self.host_name();
        for advert in &mut self.adverts {
            let ours = advert.unique(&host);
            if records.iter().any(|r| {
                r.ttl > 0
                    && ours
                        .iter()
                        .any(|o| o.name == r.name && o.data.kind() == r.data.kind())
                    && !ours.iter().any(|o| o.name == r.name && o.data == r.data)
            }) {
                if advert.claim.ours() {
                    // First defend the name; the loser of the new probe renames.
                    advert.claim.phase = Phase::Probing(0);
                    advert.claim.at = now;
                } else {
                    advert.number += 1;
                    advert.claim.retry(now);
                }
            }
        }
    }

    fn rename_host(&mut self, now: u64) {
        self.host_number += 1;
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
                .filter(|r| r.name == ours[0].name)
                .cloned()
                .collect();
            !theirs.is_empty() && list(&theirs) > list(ours)
        };
        if !self.host_claim.ours() && !self.interfaces.is_empty() {
            let ours: Vec<_> = (0..self.interfaces.len())
                .map(|i| self.address(i))
                .collect();
            // Our own probe on another interface carries another of our addresses.
            let own = message
                .authority
                .iter()
                .any(|r| matches!(r.data, Data::A(ip) if self.interfaces.contains(&ip)));
            if !own && ours.iter().all(|o| compare(std::slice::from_ref(o))) {
                self.host_claim.phase = Phase::Probing(0);
                self.host_claim.at = now + SECOND;
            }
        }
        let host = self.host_name();
        for advert in &mut self.adverts {
            if !advert.claim.ours() && compare(&advert.unique(&host)) {
                advert.claim.phase = Phase::Probing(0);
                advert.claim.at = now + SECOND;
            }
        }
    }

    fn answer(
        &mut self,
        interface: usize,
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
        let (mut answers, mut additional) = self.answers(interface, &message.questions);
        forget_known(&mut answers, &message.answers);
        if answers.is_empty() {
            return;
        }
        additional.retain(|r| !answers.contains(r));
        if from.port() != super::PORT {
            self.answer_simply(interface, from, message, answers, additional, now, out);
            return;
        }
        let probe = !message.authority.is_empty();
        let unique = answers.iter().all(|r| r.flush);
        if message.truncated && !probe {
            if self.waiting.len() < MAX_WAITING {
                let at = now + 400 + self.random(100);
                self.waiting.push(Waiting {
                    at,
                    interface,
                    answers,
                    additional,
                    asker: Some((from, now + 2 * SECOND)),
                });
            }
        } else if unique {
            // Who begins with a name waits only 250 ms for the one who has it.
            let gap = if probe { PROBE_MS } else { SECOND };
            self.send_answers(interface, answers, additional, gap, now, out);
        } else {
            let waiting = self.waiting.iter().position(|w| {
                // Who asks for a unicast answer gets it here as well: the group is heard by
                // all, and nobody can have it sent to somebody else.
                w.interface == interface && w.asker.is_none()
            });
            let at = now + 20 + self.random(100);
            let index = waiting.unwrap_or_else(|| {
                self.waiting.push(Waiting {
                    at,
                    interface,
                    answers: Vec::new(),
                    additional: Vec::new(),
                    asker: None,
                });
                self.waiting.len() - 1
            });
            add(&mut self.waiting[index].answers, answers);
            add(&mut self.waiting[index].additional, additional);
        }
    }

    /// Our records that answer the questions, and those that save the next question.
    fn answers(&self, interface: usize, questions: &[Question]) -> (Vec<Record>, Vec<Record>) {
        let host = self.host_name();
        let address = self.address(interface);
        let only_address = nothing_but(&host, &[wire::A]);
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
        for advert in self.adverts.iter().filter(|a| a.claim.ours()) {
            let unique = advert.unique(&host);
            let shared: Vec<_> = advert.shared().into_iter().filter(asked).collect();
            let instance = shared
                .iter()
                .any(|r| matches!(&r.data, Data::Ptr(name) if *name == unique[0].name));
            let direct: Vec<_> = unique.iter().filter(|r| asked(r)).cloned().collect();
            if instance || !direct.is_empty() {
                add(&mut additional, [address.clone(), only_address.clone()]);
            }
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
        if in_vain(&host, &[wire::A]) {
            add(&mut answers, [only_address]);
        }
        if asked(&address) {
            add(&mut answers, [address]);
        }
        (answers, additional)
    }

    /// An ordinary answer for a simple resolver (section 6.7).
    #[allow(clippy::too_many_arguments)]
    fn answer_simply(
        &mut self,
        interface: usize,
        from: SocketAddr,
        message: Message,
        answers: Vec<Record>,
        additional: Vec<Record>,
        now: u64,
        out: &mut Vec<Outgoing>,
    ) {
        let (second, count) = &mut self.simple[interface];
        if *second != now / SECOND {
            (*second, *count) = (now / SECOND, 0);
        }
        if *count >= MAX_SIMPLE {
            return;
        }
        *count += 1;
        let mut reply = Message {
            id: message.id,
            response: true,
            questions: message.questions,
            answers,
            additional,
            ..Message::default()
        };
        // Only of use to somebody who remembers it.
        reply.additional.retain(|r| r.data.kind() != wire::NSEC);
        for record in reply.answers.iter_mut().chain(&mut reply.additional) {
            record.flush = false;
            record.ttl = record.ttl.min(LEGACY_TTL);
        }
        while reply.write().len() > MAX_MESSAGE {
            // The additional ones only save a question.
            if reply.additional.pop().is_none() && reply.answers.pop().is_none() {
                return;
            }
        }
        out.push(Outgoing {
            interface,
            to: To::One(from),
            message: reply,
        });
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
        interface: usize,
        mut answers: Vec<Record>,
        mut additional: Vec<Record>,
        gap: u64,
        now: u64,
        out: &mut Vec<Outgoing>,
    ) {
        let sent = &mut self.sent;
        sent.retain(|_, at| *at + SECOND > now);
        let mut due = |r: &Record| {
            let last = sent.get(&(interface, identity(r)));
            last.is_none_or(|at| at + gap <= now)
        };
        answers.retain(&mut due);
        if answers.is_empty() {
            return;
        }
        additional.retain(|r| due(r) && !answers.contains(r));
        for record in answers.iter().chain(&additional) {
            sent.insert((interface, identity(record)), now);
        }
        let reply = Message {
            response: true,
            answers,
            additional,
            ..Message::default()
        };
        if reply.write().len() <= MAX_MESSAGE {
            out.push(Outgoing {
                interface,
                to: To::Group,
                message: reply,
            });
        } else {
            let mut records = reply.answers;
            records.extend(reply.additional);
            send(out, interface, records);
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
                interface,
                answers,
                additional,
                ..
            } = waiting;
            self.send_answers(interface, answers, additional, SECOND, now, out);
        }
        for farewell in self.farewells.extract_if(.., |f| f.at <= now) {
            // Unless it is back.
            let mut names = self.adverts.iter().map(Advert::instance);
            if !names.any(|name| name == farewell.instance) {
                for interface in 0..self.interfaces.len() {
                    send(out, interface, farewell.records.clone());
                }
            }
        }
        if self.cache.expire(now) {
            self.unsettled(now);
        }
        if self.settle_at.is_some_and(|at| at <= now) {
            self.settle_at = None;
            self.revision += 1;
            self.complete(now);
        }
        self.ask(now, out);
    }

    fn claims(&mut self, now: u64, out: &mut Vec<Outgoing>) {
        if self.adverts.is_empty() {
            return;
        }
        let host = self.host_name();
        let count = self.interfaces.len();
        let addresses: Vec<_> = (0..count).map(|i| self.address(i)).collect();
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
            for (i, address) in addresses.iter().enumerate() {
                if let Phase::Probing(_) = self.host_claim.phase {
                    probes[i].push((question(&host), vec![address.clone()]));
                } else {
                    news[i].push(address.clone());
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
            for (i, address) in addresses.iter().enumerate() {
                if let Phase::Probing(_) = advert.claim.phase {
                    probes[i].push((question(&unique[0].name), unique.to_vec()));
                } else {
                    add(&mut news[i], advert.shared());
                    add(&mut news[i], unique.iter().cloned());
                    add(&mut news[i], [address.clone()]);
                }
            }
        }
        for (interface, probes) in probes.into_iter().enumerate() {
            send_probes(out, interface, probes);
        }
        for (interface, news) in news.into_iter().enumerate() {
            for record in &news {
                self.sent.insert((interface, identity(record)), now);
            }
            if !news.is_empty() {
                send(out, interface, news);
            }
        }
    }

    fn ask(&mut self, now: u64, out: &mut Vec<Outgoing>) {
        let refresh = self.cache.refresh(now);
        for interface in 0..self.interfaces.len() {
            let mut questions: Vec<Question> = Vec::new();
            let mut known = Vec::new();
            for browse in self.browses.iter().filter(|b| b.at <= now) {
                questions.push(Question {
                    name: browse.question.clone(),
                    kind: wire::PTR,
                    unicast: false,
                });
                for c in self.cache.get(interface, &browse.question) {
                    let left = c.expires.saturating_sub(now);
                    // Only with more than half of its life left (section 7.1).
                    if left * 2 > c.expires - c.received {
                        known.push(Record {
                            ttl: (left / SECOND) as u32,
                            ..c.record.clone()
                        });
                    }
                }
            }
            for missing in self.missing.iter().filter(|m| m.at <= now) {
                if missing.interface == interface {
                    questions.push(missing.question.clone());
                }
            }
            for (at, question) in &refresh {
                if *at == interface && !questions.contains(question) {
                    questions.push(question.clone());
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
                    interface,
                    to: To::Group,
                    message: chunk,
                });
            }
        }
        for browse in self.browses.iter_mut().filter(|b| b.at <= now) {
            browse.at = now + browse.interval;
            browse.interval = (browse.interval * 2).min(HOUR);
        }
        for missing in self.missing.iter_mut().filter(|m| m.at <= now) {
            missing.at = now + missing.interval;
            missing.interval = (missing.interval * 2).min(HOUR);
        }
    }

    /// When [`Core::poll`] is due next.
    pub fn wake(&self) -> Option<u64> {
        let claims = (!self.adverts.is_empty()).then(|| {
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

/// What the asker knows for long enough needs no answer (section 7.1).
fn forget_known(answers: &mut Vec<Record>, known: &[Record]) {
    answers.retain(|r| {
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

/// Records for the group.
fn send(out: &mut Vec<Outgoing>, interface: usize, answers: Vec<Record>) {
    let message = Message {
        response: true,
        answers,
        ..Message::default()
    };
    out.extend(
        split(message, MAX_MESSAGE)
            .into_iter()
            .map(|message| Outgoing {
                interface,
                to: To::Group,
                message,
            }),
    );
}

/// Each question stays in one message with the records that we want to use.
fn send_probes(out: &mut Vec<Outgoing>, interface: usize, probes: Vec<(Question, Vec<Record>)>) {
    let mut message = Message::default();
    for (question, records) in probes {
        let mut longer = message.clone();
        longer.questions.push(question.clone());
        longer.authority.extend(records.iter().cloned());
        if !message.questions.is_empty() && longer.write().len() > MAX_MESSAGE {
            out.push(Outgoing {
                interface,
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
            interface,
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
