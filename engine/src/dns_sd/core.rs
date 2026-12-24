// SPDX-License-Identifier: Apache-2.0
//! Multicast DNS (RFC 6762) and service discovery (RFC 6763) without sockets or a
//! clock: messages and times come in, messages go out. Times are milliseconds.

use super::wire::{self, Data, Message, Name, Question, Record};
use super::{Found, Service};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

const HOST_TTL: u32 = 120;
const OTHER_TTL: u32 = 4_500;
const LEGACY_TTL: u32 = 10;
const PROBE_MS: u64 = 250;
const SECOND: u64 = 1_000;
const HOUR: u64 = 3_600 * SECOND;
/// Records of others that are kept. New ones are ignored beyond that.
const MAX_CACHE: usize = 2_048;
/// Questions about incomplete instances that are open at once.
const MAX_MISSING: usize = 256;
/// How long new records are collected before anybody looks at all of them. So the work does
/// not grow with the number of messages.
const SETTLE_MS: u64 = 20;
/// Answers that wait to be sent, and answers whose time of sending is remembered.
const MAX_WAITING: usize = 256;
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

    fn unique(&self, host: &Name) -> [Record; 2] {
        let name = service_name(&self.service.kind).under(&[&self.label()]);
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

struct Cached {
    interface: usize,
    record: Record,
    received: u64,
    expires: u64,
    /// Refresh queries sent, at 80, 85, 90 and 95 % of the life time.
    refreshed: u64,
}

impl Cached {
    fn refresh_at(&self) -> u64 {
        let life = self.expires - self.received;
        if self.refreshed < 4 {
            self.received + life * (80 + 5 * self.refreshed) / 100
        } else {
            self.expires
        }
    }
}

struct Waiting {
    at: u64,
    out: Outgoing,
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
    cache: Vec<Cached>,
    missing: Vec<Missing>,
    /// When to look at the records again.
    settle_at: Option<u64>,
    revision: u64,
    waiting: Vec<Waiting>,
    sent: HashMap<(usize, Vec<u8>), u64>,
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

impl Core {
    pub fn new(host: String, interfaces: Vec<Ipv4Addr>, seed: u64) -> Self {
        Self {
            interfaces,
            host,
            host_number: 1,
            host_claim: Claim::new(0),
            adverts: Vec::new(),
            browses: Vec::new(),
            cache: Vec::new(),
            missing: Vec::new(),
            settle_at: None,
            revision: 0,
            waiting: Vec::new(),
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
        let at = now + self.random(PROBE_MS);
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

    pub fn withdraw(&mut self, id: u64, out: &mut Vec<Outgoing>) {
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
        for waiting in &mut self.waiting {
            let message = &mut waiting.out.message;
            for section in [&mut message.answers, &mut message.additional] {
                section.retain(|r| {
                    !records
                        .iter()
                        .any(|gone| gone.name == r.name && gone.data == r.data)
                });
            }
        }
        self.waiting.retain(|w| !w.out.message.answers.is_empty());
        for interface in 0..self.interfaces.len() {
            send(out, interface, To::Group, records.clone());
        }
    }

    pub fn withdraw_all(&mut self, out: &mut Vec<Outgoing>) {
        for id in self.adverts.iter().map(|a| a.id).collect::<Vec<_>>() {
            self.withdraw(id, out);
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
        let wanted: Vec<_> = self.cache.iter().map(|c| self.wanted(&c.record)).collect();
        let mut wanted = wanted.into_iter();
        self.cache.retain(|_| wanted.next().unwrap_or(false));
        self.missing.clear();
        self.settle_at = Some(0);
    }

    /// Changes when [`Core::found`] may give something else.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// All records by interface and name.
    fn index(&self) -> HashMap<(usize, Vec<u8>), Vec<&Record>> {
        let mut index: HashMap<_, Vec<_>> = HashMap::with_capacity(self.cache.len());
        for cached in &self.cache {
            let key = (cached.interface, cached.record.name.key());
            index.entry(key).or_default().push(&cached.record);
        }
        index
    }

    /// Everything complete that a browse has found, in a fixed order.
    pub fn found(&self, id: u64) -> Vec<Found> {
        let Some(browse) = self.browses.iter().find(|b| b.id == id) else {
            return Vec::new();
        };
        let index = self.index();
        let of = |at: usize, name: &Name| {
            let records = index.get(&(at, name.key()));
            records.map_or(&[][..], Vec::as_slice)
        };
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
                    .iter()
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

    /// Only what a browse can use is kept, so others cannot fill the memory.
    fn wanted(&self, record: &Record) -> bool {
        match &record.data {
            Data::Ptr(_) => self.browses.iter().any(|b| b.question == record.name),
            Data::Srv { .. } | Data::Txt(_) => self
                .cache
                .iter()
                .any(|c| matches!(&c.record.data, Data::Ptr(name) if *name == record.name)),
            Data::A(_) | Data::Aaaa(_) => self.cache.iter().any(
                |c| matches!(&c.record.data, Data::Srv { target, .. } if *target == record.name),
            ),
            Data::Other(..) => false,
        }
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
                self.learn(interface, message, now);
            }
        } else {
            self.contest(&message, now);
            self.answer(interface, from, message, now, out);
        }
    }

    fn learn(&mut self, interface: usize, message: Message, now: u64) {
        let mut records = message.answers;
        records.extend(message.additional);
        self.conflicts(&records, now);
        // First what makes the others wanted.
        records.sort_by_key(|r| match r.data {
            Data::Ptr(_) => 0,
            Data::Srv { .. } => 1,
            _ => 2,
        });
        for record in &records {
            if record.flush {
                // Old values under the same name end soon (section 10.2).
                for old in &mut self.cache {
                    if old.interface == interface
                        && old.record.name == record.name
                        && old.record.data.kind() == record.data.kind()
                        && old.received + SECOND < now
                    {
                        old.expires = old.expires.min(now + SECOND);
                    }
                }
            }
        }
        for record in records {
            let known = self.cache.iter().position(|c| {
                c.interface == interface
                    && c.record.name == record.name
                    && c.record.data == record.data
            });
            if record.ttl == 0 {
                if let Some(old) = known.map(|i| &mut self.cache[i]) {
                    old.expires = old.expires.min(now + SECOND);
                    old.refreshed = 4;
                }
                continue;
            }
            // A day at most: a broken sender must not stay for years.
            let expires = now + u64::from(record.ttl.min(86_400)) * SECOND;
            match known {
                Some(i) => {
                    let old = &mut self.cache[i];
                    (old.received, old.expires, old.refreshed) = (now, expires, 0);
                }
                None if self.cache.len() < MAX_CACHE && self.wanted(&record) => {
                    self.cache.push(Cached {
                        interface,
                        record,
                        received: now,
                        expires,
                        refreshed: 0,
                    });
                }
                None => {}
            }
        }
        self.unsettled(now);
    }

    /// Ask for what a found instance still lacks.
    fn complete(&mut self, now: u64) {
        let index = self.index();
        let has = |at: usize, name: &Name, kinds: &[u16]| {
            let records = index.get(&(at, name.key()));
            records.is_some_and(|all| all.iter().any(|r| kinds.contains(&r.data.kind())))
        };
        let mut wants = HashMap::new();
        for cached in &self.cache {
            let at = cached.interface;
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
        if !self.host_claim.ours() {
            return;
        }
        let host = self.host_name();
        let mut answers: Vec<Record> = Vec::new();
        let mut additional: Vec<Record> = Vec::new();
        for q in &message.questions {
            let asked =
                |r: &Record| r.name == q.name && (q.kind == wire::ANY || q.kind == r.data.kind());
            let address = self.address(interface);
            for advert in self.adverts.iter().filter(|a| a.claim.ours()) {
                let unique = advert.unique(&host);
                let shared: Vec<_> = advert.shared().into_iter().filter(asked).collect();
                let direct: Vec<_> = unique.iter().filter(|r| asked(r)).cloned().collect();
                let instance = shared
                    .iter()
                    .any(|r| matches!(&r.data, Data::Ptr(name) if *name == unique[0].name));
                if instance {
                    additional.extend(unique);
                }
                if instance || !direct.is_empty() {
                    additional.push(address.clone());
                }
                answers.extend(shared);
                answers.extend(direct);
            }
            if !self.adverts.is_empty() && asked(&address) {
                answers.push(address);
            }
        }
        // What the asker knows for long enough needs no answer (section 7.1).
        answers.retain(|r| {
            !message
                .answers
                .iter()
                .any(|k| k.name == r.name && k.data == r.data && k.ttl >= r.ttl / 2)
        });
        dedup(&mut answers);
        if answers.is_empty() {
            return;
        }
        additional.retain(|r| !answers.contains(r));
        dedup(&mut additional);
        let mut reply = Message {
            response: true,
            ..Message::default()
        };
        if from.port() != super::PORT {
            // A simple resolver: it wants an ordinary answer (section 6.7).
            for record in answers.iter_mut().chain(&mut additional) {
                record.flush = false;
                record.ttl = record.ttl.min(LEGACY_TTL);
            }
            reply.id = message.id;
            reply.questions = message.questions;
            (reply.answers, reply.additional) = (answers, additional);
            out.push(Outgoing {
                interface,
                to: To::One(from),
                message: reply,
            });
            return;
        }
        let probe = !message.authority.is_empty();
        if !probe && message.questions.iter().all(|q| q.unicast) {
            (reply.answers, reply.additional) = (answers, additional);
            out.push(Outgoing {
                interface,
                to: To::One(from),
                message: reply,
            });
            return;
        }
        if !probe {
            // Once a second is enough for everybody (section 6).
            answers.retain(|r| self.due(interface, r, now));
            if answers.is_empty() {
                return;
            }
        }
        let unique = answers.iter().all(|r| r.flush);
        (reply.answers, reply.additional) = (answers, additional);
        let outgoing = Outgoing {
            interface,
            to: To::Group,
            message: reply,
        };
        if unique {
            out.push(outgoing);
        } else if self.waiting.len() < MAX_WAITING {
            let at = now + 20 + self.random(100);
            self.waiting.push(Waiting { at, out: outgoing });
        }
    }

    fn due(&mut self, interface: usize, record: &Record, now: u64) -> bool {
        self.sent.retain(|_, at| *at + SECOND > now);
        let key = (interface, identity(record));
        if self.sent.contains_key(&key) || self.sent.len() >= MAX_WAITING {
            return false;
        }
        self.sent.insert(key, now);
        true
    }

    /// Do what is due. Call at [`Core::wake`] and after every change.
    pub fn poll(&mut self, now: u64, out: &mut Vec<Outgoing>) {
        self.claims(now, out);
        let mut index = 0;
        while index < self.waiting.len() {
            if self.waiting[index].at <= now {
                out.push(self.waiting.swap_remove(index).out);
            } else {
                index += 1;
            }
        }
        let before = self.cache.len();
        self.cache.retain(|c| c.expires > now);
        if self.cache.len() != before {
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
        let probe = |name: &Name, records: &[Record], interface, out: &mut Vec<Outgoing>| {
            out.push(Outgoing {
                interface,
                to: To::Group,
                message: Message {
                    questions: vec![Question {
                        name: name.clone(),
                        kind: wire::ANY,
                        // Section 8.1. The replies we need come to the group as well.
                        unicast: false,
                    }],
                    authority: records.to_vec(),
                    ..Message::default()
                },
            });
        };
        if step(&mut self.host_claim, now) {
            for (i, address) in addresses.iter().enumerate() {
                match self.host_claim.phase {
                    Phase::Probing(_) => probe(&host, std::slice::from_ref(address), i, out),
                    _ => send(out, i, To::Group, vec![address.clone()]),
                }
            }
        }
        for advert in &mut self.adverts {
            // Nothing is announced that points to a host name we may lose.
            if !self.host_claim.ours() {
                advert.claim.at = advert.claim.at.max(self.host_claim.at + 1);
                continue;
            }
            if !step(&mut advert.claim, now) {
                continue;
            }
            let unique = advert.unique(&host);
            for (i, address) in addresses.iter().enumerate() {
                if let Phase::Probing(_) = advert.claim.phase {
                    probe(&unique[0].name, &unique, i, out);
                } else {
                    let mut records = advert.shared();
                    records.extend(unique.iter().cloned());
                    records.push(address.clone());
                    send(out, i, To::Group, records);
                }
            }
        }
    }

    fn ask(&mut self, now: u64, out: &mut Vec<Outgoing>) {
        for interface in 0..self.interfaces.len() {
            let mut questions: Vec<Question> = Vec::new();
            let mut known = Vec::new();
            for browse in self.browses.iter().filter(|b| b.at <= now) {
                questions.push(Question {
                    name: browse.question.clone(),
                    kind: wire::PTR,
                    unicast: false,
                });
                for c in self
                    .cache
                    .iter()
                    .filter(|c| c.interface == interface && c.record.name == browse.question)
                {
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
            for cached in &mut self.cache {
                if cached.interface == interface
                    && cached.refreshed < 4
                    && cached.refresh_at() <= now
                {
                    cached.refreshed += 1;
                    questions.push(Question {
                        name: cached.record.name.clone(),
                        kind: cached.record.data.kind(),
                        unicast: false,
                    });
                }
            }
            questions.dedup();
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
            .chain(self.cache.iter().map(|c| c.refresh_at().min(c.expires)))
            .min()
    }
}

/// Advance a claim that is due. The new phase says what to send.
fn step(claim: &mut Claim, now: u64) -> bool {
    if claim.phase == Phase::Settled || claim.at > now {
        return false;
    }
    (claim.phase, claim.at) = match claim.phase {
        Phase::Probing(sent) if sent < 3 => (Phase::Probing(sent + 1), now + PROBE_MS),
        Phase::Probing(_) | Phase::Announcing(0) => (Phase::Announcing(1), now + SECOND),
        _ => (Phase::Settled, now),
    };
    true
}

fn dedup(records: &mut Vec<Record>) {
    let mut seen: Vec<Record> = Vec::with_capacity(records.len());
    records.retain(|r| {
        let new = !seen.contains(r);
        if new {
            seen.push(r.clone());
        }
        new
    });
}

fn send(out: &mut Vec<Outgoing>, interface: usize, to: To, answers: Vec<Record>) {
    for message in split(
        Message {
            response: true,
            answers,
            ..Message::default()
        },
        MAX_MESSAGE,
    ) {
        out.push(Outgoing {
            interface,
            to,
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
