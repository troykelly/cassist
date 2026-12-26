// SPDX-License-Identifier: Apache-2.0
//! What others on the network said, as far as somebody here looks for it.

use super::super::wire::{Data, Name, Question, Record};
use super::SECOND;
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
};

const MAX_RECORDS: usize = 4_096;
const MAX_BYTES: usize = 2 << 20;
/// One sender cannot hide the others by filling everything.
const MAX_RECORDS_EACH: usize = MAX_RECORDS / 4;
const MAX_BYTES_EACH: usize = MAX_BYTES / 8;
/// Services, of which each has about four records. With each question for the list goes all
/// that is known of it (section 7.1), so false services would make our questions long.
const MAX_SERVICES: usize = MAX_RECORDS / 4;
const MAX_SERVICES_EACH: usize = MAX_RECORDS_EACH / 4;
/// Records under one name, apart from lists of services. Real ones have a handful.
const MAX_UNDER_A_NAME: usize = 16;
/// Refresh queries at 80, 85, 90 and 95 % of the life time (RFC 6762, section 5.2).
const REFRESHES: u64 = 4;
/// Records with a shorter life are not asked for again. The RFC recommends 120 seconds,
/// and very short lives would make us ask without end.
const SHORTEST: u64 = 30 * SECOND;
/// The longest life that the RFC recommends. False records must not stay for a day.
const LONGEST: u32 = 4_500;

/// The card and [`Name::key`].
type Key = (u32, Vec<u8>);

pub(super) struct Cached {
    pub record: Record,
    pub received: u64,
    pub expires: u64,
    refreshed: u64,
    /// Up to 2 % of the life time, so that not everybody asks at the same moment.
    later: u64,
    pub from: IpAddr,
}

impl Cached {
    fn refresh_at(&self) -> u64 {
        let life = self.expires - self.received;
        if self.refreshed < REFRESHES {
            self.received + life * (800 + 50 * self.refreshed + self.later) / 1_000
        } else {
            self.expires
        }
    }

    fn due(&self) -> u64 {
        self.refresh_at().min(self.expires)
    }

    /// The name that this leads to. Details are kept only while a pointer leads to them, and
    /// addresses while a server does, so nothing can keep itself.
    fn target(&self) -> Option<&Name> {
        match &self.record.data {
            Data::Ptr(name) | Data::Srv { target: name, .. } => Some(name),
            _ => None,
        }
    }

    /// About what it takes in memory.
    fn size(&self) -> usize {
        let strings = match &self.record.data {
            Data::Txt(strings) => strings.len() * 40,
            _ => 0,
        };
        200 + self.record.name.len() * 2 + self.record.data.bytes().len() * 2 + strings
    }
}

/// How many pointers and how many servers lead to a name.
#[derive(Clone, Copy, Default)]
struct Ways {
    pointers: usize,
    servers: usize,
}

impl Ways {
    fn of(&mut self, data: &Data) -> &mut usize {
        match data {
            Data::Ptr(_) => &mut self.pointers,
            _ => &mut self.servers,
        }
    }

    fn lead_to(self, data: &Data) -> bool {
        match data {
            Data::Srv { .. } | Data::Txt(_) => self.pointers > 0,
            Data::A(_) | Data::Aaaa(_) => self.servers > 0,
            Data::Nsec(..) => self.pointers + self.servers > 0,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Use {
    records: usize,
    services: usize,
    bytes: usize,
}

/// The places under a name are shared: the sender with the most gives his last one, if the new
/// one has fewer all the same afterwards. So one sender cannot keep out the others. Two are
/// left to everybody, the server and the details, so that many senders with one each cannot
/// push out an honest one.
fn place_of_the_greediest(list: &[Cached], new: IpAddr) -> Option<usize> {
    let count = |of: IpAddr| list.iter().filter(|c| c.from == of).count();
    let last = (0..list.len()).rev();
    let goes = last.max_by_key(|at| (count(list[*at].from), *at))?;
    (count(list[goes].from) > (count(new) + 1).max(2)).then_some(goes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Learnt {
    /// Known already, unwanted, or no place for this sender.
    Nothing,
    New,
    /// It was full, and others had to go.
    MadeRoom,
}

#[derive(Default)]
pub(super) struct Cache {
    names: HashMap<Key, Vec<Cached>>,
    targets: HashMap<Key, Ways>,
    all: Use,
    each: HashMap<IpAddr, Use>,
    /// Nothing is due before this. It can be too early, never too late.
    next: Option<u64>,
    /// Services that a stream is connected to, by its number, with the address that answered
    /// it. A name alone protects nothing: anybody can say it.
    in_use: Vec<(u64, Name, SocketAddr)>,
    /// When something was last left out because of a limit.
    left_out: Option<u64>,
}

impl Cache {
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.all.records
    }

    pub fn get(&self, card: u32, name: &Name) -> &[Cached] {
        let list = self.names.get(&(card, name.key()));
        list.map_or(&[], Vec::as_slice)
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, &Cached)> {
        let lists = self.names.iter();
        lists.flat_map(|((card, _), list)| list.iter().map(|c| (*card, c)))
    }

    pub fn next(&self) -> Option<u64> {
        self.next
    }

    pub fn left_out(&self) -> Option<u64> {
        self.left_out
    }

    /// The stream `id` is connected to `address`, and got it as this service.
    pub fn connected(&mut self, id: u64, instance: Name, address: SocketAddr) {
        self.release(id);
        self.in_use.push((id, instance, address));
    }

    pub fn release(&mut self, id: u64) {
        self.in_use.retain(|(of, ..)| *of != id);
    }

    /// The servers of a service that is in use, whatever else is said under its name, each
    /// with the address that answered. Two streams can have it from two computers.
    pub fn used_servers<'a, 'b>(
        &'a self,
        card: u32,
        instance: &'b Name,
    ) -> impl Iterator<Item = (u16, &'a Name, IpAddr)> + use<'a, 'b> {
        let used = self
            .in_use
            .iter()
            .filter(move |(_, name, _)| name == instance);
        used.filter_map(move |(.., address)| {
            let (port, host) = self.server_at(card, instance, *address)?;
            Some((port, host, address.ip()))
        })
    }

    /// The server that has this port, on a computer that has this address.
    pub fn server_at(&self, card: u32, instance: &Name, at: SocketAddr) -> Option<(u16, &Name)> {
        let mut records = self.get(card, instance).iter();
        records.find_map(|c| match &c.record.data {
            Data::Srv { port, target, .. }
                if *port == at.port() && self.has(card, target, at.ip()) =>
            {
                Some((*port, target))
            }
            _ => None,
        })
    }

    fn has(&self, card: u32, host: &Name, address: IpAddr) -> bool {
        self.get(card, host).iter().any(|c| match c.record.data {
            Data::A(ip) => address == ip,
            Data::Aaaa(ip) => address == ip,
            _ => false,
        })
    }

    /// Whether this is the name of a service in use, or of the computer that it is on.
    pub fn is_in_use(&self, card: u32, name: &Name) -> bool {
        self.in_use.iter().any(|(_, instance, _)| {
            let mut servers = self.used_servers(card, instance);
            servers.any(|(_, host, _)| instance == name || host == name)
        })
    }

    fn soon(&mut self, at: u64) {
        self.next = Some(self.next.map_or(at, |next| next.min(at)));
    }

    /// Old values under the name and type of `record` end soon (section 10.2).
    pub fn replace(&mut self, card: u32, record: &Record, now: u64) {
        let mut soon = false;
        if let Some(list) = self.names.get_mut(&(card, record.name.key())) {
            for old in list {
                if old.record.data.kind() == record.data.kind() && old.received + SECOND < now {
                    old.expires = old.expires.min(now + SECOND);
                    old.refreshed = REFRESHES;
                    soon = true;
                }
            }
        }
        if soon {
            self.soon(now + SECOND);
        }
    }

    /// `browsed`: somebody asked for exactly this name. `chance`: any number.
    pub fn learn(
        &mut self,
        card: u32,
        from: IpAddr,
        record: Record,
        (browsed, chance): (bool, u64),
        now: u64,
    ) -> Learnt {
        let key = (card, record.name.key());
        let known = self
            .names
            .get_mut(&key)
            .and_then(|list| list.iter_mut().find(|c| c.record.data == record.data));
        if record.ttl == 0 {
            if let Some(old) = known {
                old.expires = old.expires.min(now + SECOND);
                old.refreshed = REFRESHES;
                self.soon(now + SECOND);
            }
            return Learnt::Nothing;
        }
        // Nobody needs to be asked again whether something does not exist.
        let once = record.ttl < (SHORTEST / SECOND) as u32 || matches!(record.data, Data::Nsec(..));
        let refreshed = if once { REFRESHES } else { 0 };
        let expires = now + u64::from(record.ttl.min(LONGEST)) * SECOND;
        if let Some(old) = known {
            (old.received, old.expires, old.refreshed) = (now, expires, refreshed);
            let due = old.due();
            self.soon(due);
            return Learnt::Nothing;
        }
        let wanted = match &record.data {
            Data::Ptr(_) => browsed,
            data => self.targets.get(&key).is_some_and(|w| w.lead_to(data)),
        };
        if !wanted {
            return Learnt::Nothing;
        }
        let new = Cached {
            record,
            received: now,
            expires,
            refreshed,
            later: chance % 21,
            from,
        };
        let size = new.size();
        let each = self.each.get(&from).copied().unwrap_or_default();
        let service = usize::from(matches!(new.record.data, Data::Ptr(_)));
        let too_many = each.records >= MAX_RECORDS_EACH
            || each.bytes + size > MAX_BYTES_EACH
            || each.services + service > MAX_SERVICES_EACH;
        if too_many {
            self.left_out = Some(now);
            return Learnt::Nothing;
        }
        // Also for a service in use, which never has to go: its name is public.
        let under_name = self.names.get(&key).map_or(&[][..], Vec::as_slice);
        if service == 0 && under_name.len() >= MAX_UNDER_A_NAME {
            self.left_out = Some(now);
            let Some(goes) = place_of_the_greediest(under_name, from) else {
                return Learnt::Nothing;
            };
            if let Some(list) = self.names.get_mut(&key) {
                let gone = list.remove(goes);
                self.removed(vec![(card, gone)]);
            }
        }
        let full = |all: Use| {
            all.records >= MAX_RECORDS
                || all.bytes + size > MAX_BYTES
                || all.services + service > MAX_SERVICES
        };
        let made_room = full(self.all);
        if made_room {
            self.left_out = Some(now);
            // An eighth, by chance: whoever fills it cannot choose who has to go.
            let mut chance = chance | 1;
            let cards: HashSet<_> = self.names.keys().map(|(card, _)| *card).collect();
            let used: HashSet<Key> = (self.in_use.iter())
                .flat_map(|(_, name, _)| cards.iter().map(move |card| (*card, name)))
                .filter(|(card, name)| self.used_servers(*card, name).next().is_some())
                .map(|(card, name)| (card, name.key()))
                .collect();
            self.remove(|card, c| {
                chance ^= chance << 13;
                chance ^= chance >> 7;
                chance ^= chance << 17;
                chance % 8 == 0
                    && matches!(&c.record.data, Data::Ptr(name) if !used.contains(&(card, name.key())))
            });
            let wanted = browsed || {
                let ways = self.targets.get(&key);
                ways.is_some_and(|w| w.lead_to(&new.record.data))
            };
            if full(self.all) || !wanted {
                return Learnt::MadeRoom;
            }
        }
        for used in [&mut self.all, self.each.entry(from).or_default()] {
            used.records += 1;
            used.services += service;
            used.bytes += size;
        }
        if let Some(target) = new.target() {
            let ways = self.targets.entry((card, target.key())).or_default();
            *ways.of(&new.record.data) += 1;
        }
        self.soon(new.due());
        self.names.entry(key).or_default().push(new);
        if made_room {
            Learnt::MadeRoom
        } else {
            Learnt::New
        }
    }

    /// Without `gone`, and without what nothing leads to any more. `true` if that changed
    /// something.
    fn remove(&mut self, mut gone: impl FnMut(u32, &Cached) -> bool) -> bool {
        let mut removed = Vec::new();
        for ((card, _), list) in &mut self.names {
            let old = list.extract_if(.., |c| gone(*card, c));
            removed.extend(old.map(|c| (*card, c)));
        }
        if removed.is_empty() {
            return false;
        }
        self.names.retain(|_, list| !list.is_empty());
        self.removed(removed);
        true
    }

    /// Counts these no more, and removes what nothing leads to without them.
    fn removed(&mut self, mut removed: Vec<(u32, Cached)>) {
        while let Some((card, old)) = removed.pop() {
            let size = old.size();
            let service = usize::from(matches!(old.record.data, Data::Ptr(_)));
            self.all.records -= 1;
            self.all.services -= service;
            self.all.bytes -= size;
            if let Some(each) = self.each.get_mut(&old.from) {
                each.records -= 1;
                each.services -= service;
                each.bytes -= size;
                if each.records == 0 {
                    self.each.remove(&old.from);
                }
            }
            let Some(target) = old.target() else { continue };
            let key = (card, target.key());
            let Some(ways) = self.targets.get_mut(&key) else {
                continue;
            };
            *ways.of(&old.record.data) -= 1;
            let left = *ways;
            if left.pointers + left.servers == 0 {
                self.targets.remove(&key);
            }
            if let Some(list) = self.names.get_mut(&key) {
                let old = list.extract_if(.., |c| {
                    !matches!(c.record.data, Data::Ptr(_)) && !left.lead_to(&c.record.data)
                });
                removed.extend(old.map(|c| (card, c)));
                if list.is_empty() {
                    self.names.remove(&key);
                }
            }
        }
    }

    /// Everything that was heard on this card.
    pub fn forget(&mut self, card: u32) {
        for ((_, _), list) in self.names.iter_mut().filter(|((of, _), _)| *of == card) {
            for cached in list {
                cached.expires = 0;
            }
        }
        self.remove(|_, c| c.expires == 0);
    }

    /// Keep only what these names lead to.
    pub fn keep(&mut self, browsed: impl Fn(&Name) -> bool) {
        self.remove(|_, c| matches!(c.record.data, Data::Ptr(_)) && !browsed(&c.record.name));
    }

    /// Removes what is over. `true` if that was something.
    pub fn expire(&mut self, now: u64) -> bool {
        self.next.is_some_and(|next| next <= now) && self.remove(|_, c| c.expires <= now)
    }

    /// Questions about what is over soon, with the card and who told it. Call after
    /// [`Cache::expire`].
    pub fn refresh(&mut self, now: u64) -> Vec<(u32, IpAddr, Question)> {
        let mut questions = Vec::new();
        if self.next.is_none_or(|next| next > now) {
            return questions;
        }
        self.next = None;
        let mut next = None;
        for ((card, _), list) in &mut self.names {
            let mut kinds = Vec::new();
            for cached in list {
                if cached.refreshed < REFRESHES && cached.refresh_at() <= now {
                    while cached.refreshed < REFRESHES && cached.refresh_at() <= now {
                        cached.refreshed += 1;
                    }
                    let kind = cached.record.data.kind();
                    if !kinds.contains(&kind) {
                        kinds.push(kind);
                        let question = Question {
                            name: cached.record.name.clone(),
                            kind,
                            unicast: false,
                        };
                        questions.push((*card, cached.from, question));
                    }
                }
                let due = cached.due();
                next = Some(next.map_or(due, |n: u64| n.min(due)));
            }
        }
        self.next = next;
        questions
    }
}
