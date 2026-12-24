// SPDX-License-Identifier: Apache-2.0
//! What others on the network said, as far as somebody here looks for it.

use super::super::wire::{Data, Name, Question, Record};
use super::SECOND;
use std::{collections::HashMap, net::IpAddr};

const MAX_RECORDS: usize = 4_096;
const MAX_BYTES: usize = 2 << 20;
/// One sender cannot hide the others by filling everything.
const MAX_RECORDS_EACH: usize = MAX_RECORDS / 4;
const MAX_BYTES_EACH: usize = MAX_BYTES / 8;
/// Refresh queries at 80, 85, 90 and 95 % of the life time (RFC 6762, section 5.2).
const REFRESHES: u64 = 4;
/// Records with a shorter life are not asked for again. The RFC recommends 120 seconds,
/// and very short lives would make us ask without end.
const SHORTEST: u64 = 30 * SECOND;

/// The card and [`Name::key`].
type Key = (u32, Vec<u8>);

pub(super) struct Cached {
    pub record: Record,
    pub received: u64,
    pub expires: u64,
    refreshed: u64,
    /// Up to 2 % of the life time, so that not everybody asks at the same moment.
    later: u64,
    from: IpAddr,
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

    /// The name that this leads to. It is kept only as long as something leads to it.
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

#[derive(Clone, Copy, Default)]
struct Use {
    records: usize,
    bytes: usize,
}

#[derive(Default)]
pub(super) struct Cache {
    names: HashMap<Key, Vec<Cached>>,
    /// How many records lead to a name.
    targets: HashMap<Key, usize>,
    all: Use,
    each: HashMap<IpAddr, Use>,
    /// Nothing is due before this. It can be too early, never too late.
    next: Option<u64>,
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

    /// `browsed`: somebody asked for exactly this name. `later`: 0 to 20, by chance.
    /// `true` if it was not known before.
    pub fn learn(
        &mut self,
        card: u32,
        from: IpAddr,
        record: Record,
        (browsed, later): (bool, u64),
        now: u64,
    ) -> bool {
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
            return false;
        }
        // Nobody needs to be asked again whether something does not exist.
        let once = record.ttl < (SHORTEST / SECOND) as u32 || matches!(record.data, Data::Nsec(..));
        let refreshed = if once { REFRESHES } else { 0 };
        // A day at most: a broken sender must not stay for years.
        let expires = now + u64::from(record.ttl.min(86_400)) * SECOND;
        if let Some(old) = known {
            (old.received, old.expires, old.refreshed) = (now, expires, refreshed);
            let due = old.due();
            self.soon(due);
            return false;
        }
        let wanted = match &record.data {
            Data::Ptr(_) => browsed,
            Data::Other(..) => false,
            _ => self.targets.contains_key(&key),
        };
        if !wanted {
            return false;
        }
        let new = Cached {
            record,
            received: now,
            expires,
            refreshed,
            later,
            from,
        };
        let size = new.size();
        let each = self.each.get(&from).copied().unwrap_or_default();
        if self.all.records >= MAX_RECORDS
            || self.all.bytes + size > MAX_BYTES
            || each.records >= MAX_RECORDS_EACH
            || each.bytes + size > MAX_BYTES_EACH
        {
            return false;
        }
        for used in [&mut self.all, self.each.entry(from).or_default()] {
            used.records += 1;
            used.bytes += size;
        }
        if let Some(target) = new.target() {
            *self.targets.entry((card, target.key())).or_default() += 1;
        }
        self.soon(new.due());
        self.names.entry(key).or_default().push(new);
        true
    }

    /// Without `gone`, and without what nothing leads to any more. `true` if that changed
    /// something.
    fn remove(&mut self, gone: impl Fn(&Cached) -> bool) -> bool {
        let mut removed = Vec::new();
        for ((card, _), list) in &mut self.names {
            let old = list.extract_if(.., |c| gone(c));
            removed.extend(old.map(|c| (*card, c)));
        }
        let changed = !removed.is_empty();
        while let Some((card, old)) = removed.pop() {
            let size = old.size();
            self.all.records -= 1;
            self.all.bytes -= size;
            if let Some(each) = self.each.get_mut(&old.from) {
                each.records -= 1;
                each.bytes -= size;
                if each.records == 0 {
                    self.each.remove(&old.from);
                }
            }
            let Some(target) = old.target() else { continue };
            let key = (card, target.key());
            if let Some(count) = self.targets.get_mut(&key) {
                *count -= 1;
                if *count > 0 {
                    continue;
                }
                self.targets.remove(&key);
            }
            if let Some(list) = self.names.get_mut(&key) {
                let old = list.extract_if(.., |c| !matches!(c.record.data, Data::Ptr(_)));
                removed.extend(old.map(|c| (card, c)));
            }
        }
        if changed {
            self.names.retain(|_, list| !list.is_empty());
        }
        changed
    }

    /// Everything that was heard on this card.
    pub fn forget(&mut self, card: u32) {
        for ((_, _), list) in self.names.iter_mut().filter(|((of, _), _)| *of == card) {
            for cached in list {
                cached.expires = 0;
            }
        }
        self.remove(|c| c.expires == 0);
    }

    /// Keep only what these names lead to.
    pub fn keep(&mut self, browsed: impl Fn(&Name) -> bool) {
        self.remove(|c| matches!(c.record.data, Data::Ptr(_)) && !browsed(&c.record.name));
    }

    /// Removes what is over. `true` if that was something.
    pub fn expire(&mut self, now: u64) -> bool {
        self.next.is_some_and(|next| next <= now) && self.remove(|c| c.expires <= now)
    }

    /// Questions about what is over soon. Call after [`Cache::expire`].
    pub fn refresh(&mut self, now: u64) -> Vec<(u32, Question)> {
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
                        questions.push((*card, question));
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
