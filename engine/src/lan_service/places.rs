// SPDX-License-Identifier: Apache-2.0
//! Who may wait for a handshake or a first request, if there are more than fit.
//!
//! This is only about being served at all. It is never a right: every request still
//! needs its pairing. Nobody can be recognised before the handshake, so all that counts
//! here is the address of the sender and how far the connection has come.
//!
//! - Connections from this computer have places and a rate of their own.
//! - An address from which a paired device was served lately goes before others.
//! - One address holds only a few silent connections. A further one ends its own oldest.
//! - If all places are taken, a silent connection ends first, of the address that holds
//!   the most. So a new one nearly always gets in, and only those who say nothing lose.
//! - Once a request has begun to arrive, its connection is never ended for another one.
//!   One address can hold only a few of these.
//!
//! A connection that has proved its pairing leaves this list, and counts elsewhere.

use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    time::Duration,
};
use tokio::time::Instant;

/// Bounds the memory of connections that have proved nothing. Paired devices that are
/// connected do not count, however many there are.
const WAITING: usize = 64;
const HERE: usize = 8;
/// Of one address without a request, before or after the handshake. Browsers open some
/// connections before they need them.
const SILENT_EACH: usize = 6;
/// With a request on its way. A further one of the same address is refused.
const ASKING_EACH: usize = 8;
/// Handshakes begun in a second, for each group by itself: the signature costs CPU. More
/// than that wait for their turn.
const RATE: usize = 32;
const SECOND: Duration = Duration::from_secs(1);
/// How long and how many addresses of paired devices are remembered, only in memory.
const REMEMBERED: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_REMEMBERED: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Group {
    Other,
    /// A paired device was served at this address lately.
    Known,
    /// This computer.
    Here,
}

/// How far a connection has come. Later ones are kept longer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stage {
    /// The handshake is not complete.
    Silent,
    /// It is, but no byte of a request has come.
    Speaking,
    /// A request has begun to arrive, so it is never ended for somebody else: the client
    /// could not know whether a pairing code was used. The time limit for a whole
    /// request still ends it.
    Asking,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Id(u64);

struct Place {
    id: Id,
    address: IpAddr,
    group: Group,
    stage: Stage,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Answer {
    /// Serve it, after ending the other one, if any.
    Take { id: Id, ends: Option<Id> },
    /// Close it at once.
    Refuse,
}

fn is_here(peer: IpAddr, own: IpAddr) -> bool {
    peer.is_loopback() || peer == own
}

pub(super) struct Places {
    /// Whether the sender is this computer. Only tests replace it.
    pub(super) is_here: fn(IpAddr, IpAddr) -> bool,
    /// In the order of their arrival.
    waiting: Vec<Place>,
    known: HashMap<IpAddr, Instant>,
    begun: HashMap<Group, VecDeque<Instant>>,
    next: u64,
}

impl Default for Places {
    fn default() -> Self {
        Self {
            is_here,
            waiting: Vec::new(),
            known: HashMap::new(),
            begun: HashMap::new(),
            next: 0,
        }
    }
}

impl Places {
    /// `own` is the address of this computer that the connection came to.
    pub(super) fn arrive(&mut self, peer: IpAddr, own: IpAddr, now: Instant) -> Answer {
        let (address, own) = (peer.to_canonical(), own.to_canonical());
        let group = if (self.is_here)(address, own) {
            Group::Here
        } else if self.is_known(address, now) {
            Group::Known
        } else {
            Group::Other
        };
        let ends = match self.victim(address, group) {
            Ok(ends) => ends,
            Err(()) => return Answer::Refuse,
        };
        if let Some(ends) = ends {
            self.leave(ends);
        }
        self.next += 1;
        let id = Id(self.next);
        self.waiting.push(Place {
            id,
            address,
            group,
            stage: Stage::Silent,
        });
        Answer::Take { id, ends }
    }

    /// The handshake is complete.
    pub(super) fn speaks(&mut self, id: Id) {
        if let Some(place) = self.waiting.iter_mut().find(|place| place.id == id) {
            place.stage = Stage::Speaking;
        }
    }

    /// The first byte of a request has come. `false` if this address has too many of
    /// these: then nothing of it may be used, and the connection ends.
    pub(super) fn asks(&mut self, id: Id) -> bool {
        let Some(at) = self.waiting.iter().position(|place| place.id == id) else {
            return false;
        };
        let (address, group) = (self.waiting[at].address, self.waiting[at].group);
        let is_asking = |place: &&Place| place.stage == Stage::Asking && place.address == address;
        let asking = self.waiting.iter().filter(is_asking).count();
        if group != Group::Here && asking >= ASKING_EACH {
            self.leave(id);
            return false;
        }
        self.waiting[at].stage = Stage::Asking;
        true
    }

    /// It has ended, or it counts elsewhere from now on.
    pub(super) fn leave(&mut self, id: Id) {
        self.waiting.retain(|place| place.id != id);
    }

    /// A paired device has proved itself there. Call this only after its token was
    /// checked.
    pub(super) fn proved(&mut self, peer: IpAddr, now: Instant) {
        let address = peer.to_canonical();
        if !self.known.contains_key(&address) && self.known.len() >= MAX_REMEMBERED {
            let oldest = self.known.iter().min_by_key(|(_, at)| **at);
            if let Some(oldest) = oldest.map(|(address, _)| *address) {
                self.known.remove(&oldest);
            }
        }
        self.known.insert(address, now);
    }

    fn is_known(&self, address: IpAddr, now: Instant) -> bool {
        let at = self.known.get(&address);
        at.is_some_and(|at| now.saturating_duration_since(*at) < REMEMBERED)
    }

    /// Call this before the handshake. `Some` says when to ask again: too many of the
    /// same group have begun within a second. It keeps its place meanwhile.
    pub(super) fn begins(&mut self, id: Id, now: Instant) -> Option<Instant> {
        let group = self.waiting.iter().find(|place| place.id == id)?.group;
        let begun = self.begun.entry(group).or_default();
        while begun
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= SECOND)
        {
            begun.pop_front();
        }
        if begun.len() < RATE {
            begun.push_back(now);
            return None;
        }
        begun.front().map(|at| *at + SECOND)
    }

    /// Who has to go for a new one, or nobody. `Err` if there is no place for it.
    fn victim(&self, address: IpAddr, group: Group) -> Result<Option<Id>, ()> {
        let is_here = group == Group::Here;
        let own = || {
            let is_idle = |place: &&Place| place.stage != Stage::Asking;
            let places = self.waiting.iter().filter(is_idle);
            places.filter(|place| place.address == address)
        };
        if !is_here && own().count() >= SILENT_EACH {
            let first = own().min_by_key(|place| place.stage);
            return Ok(first.map(|place| place.id));
        }
        // The two parts never take a place from each other.
        let part = || {
            let places = self.waiting.iter();
            places.filter(|place| (place.group == Group::Here) == is_here)
        };
        if part().count() < if is_here { HERE } else { WAITING } {
            return Ok(None);
        }
        let mut held = HashMap::<IpAddr, usize>::new();
        for place in part() {
            *held.entry(place.address).or_default() += 1;
        }
        // The first of equal ones, so the oldest.
        let may_end = |place: &&Place| place.group <= group && place.stage != Stage::Asking;
        let first = part().filter(may_end).min_by_key(|place| {
            let most = usize::MAX - held[&place.address];
            (place.stage, place.group, most)
        });
        first.map(|place| Some(place.id)).ok_or(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: [u8; 4] = [192, 168, 1, 20];

    fn at(last: u8) -> IpAddr {
        [192, 168, 1, last].into()
    }

    fn take(places: &mut Places, peer: IpAddr, now: Instant) -> (Id, Option<Id>) {
        match places.arrive(peer, OWN.into(), now) {
            Answer::Take { id, ends } => (id, ends),
            Answer::Refuse => panic!("refused {peer}"),
        }
    }

    /// Fills all places from many addresses, slowly enough for the rate.
    fn full(now: &mut Instant) -> Places {
        let mut places = Places::default();
        for last in 0..WAITING {
            *now += SECOND / 16;
            let (_, ends) = take(&mut places, at(100 + last as u8), *now);
            assert_eq!(ends, None);
        }
        places
    }

    #[test]
    fn one_address_only_hurts_itself() {
        let mut now = Instant::now();
        let mut places = Places::default();
        let (quiet, _) = take(&mut places, at(7), now);
        for _ in 0..500 {
            now += SECOND / 16;
            let (_, ends) = take(&mut places, at(66), now);
            assert_ne!(ends, Some(quiet));
        }
        assert_eq!(places.waiting.len(), 1 + SILENT_EACH);
    }

    /// The handshake alone must not buy more places.
    #[test]
    fn who_only_shakes_hands_holds_no_more_than_who_is_silent() {
        let mut now = Instant::now();
        let mut places = Places::default();
        let (new, _) = take(&mut places, at(7), now);
        for _ in 0..500 {
            now += SECOND / 100;
            let (id, ends) = take(&mut places, at(66), now);
            assert_ne!(ends, Some(new));
            places.speaks(id);
        }
        assert_eq!(places.waiting.len(), 1 + SILENT_EACH);
    }

    #[test]
    fn a_new_one_gets_in_and_a_silent_one_goes() {
        let mut now = Instant::now();
        let mut places = full(&mut now);
        let first = places.waiting[0].id;
        places.speaks(first);
        now += SECOND;
        // The oldest silent one, not the oldest that has said something.
        let second = places.waiting[1].id;
        assert_eq!(take(&mut places, at(7), now).1, Some(second));
        assert_eq!(places.waiting.len(), WAITING);
    }

    #[test]
    fn who_holds_the_most_loses_first() {
        let mut now = Instant::now();
        let mut places = Places::default();
        for last in 0..WAITING - 3 {
            now += SECOND / 16;
            take(&mut places, at(100 + last as u8), now);
        }
        now += SECOND;
        let greedy: Vec<_> = (0..3).map(|_| take(&mut places, at(66), now).0).collect();
        assert_eq!(take(&mut places, at(7), now).1, Some(greedy[0]));
    }

    #[test]
    fn a_paired_device_goes_before_strangers_and_never_the_other_way() {
        let mut now = Instant::now();
        let mut places = full(&mut now);
        now += SECOND;
        for place in &mut places.waiting {
            place.stage = Stage::Speaking;
        }
        places.proved(at(7), now);
        // It may even end a stranger that has said something.
        let first = places.waiting[0].id;
        assert_eq!(take(&mut places, at(7), now).1, Some(first));
        // Only paired devices are left: a stranger must wait, another device need not.
        for place in &mut places.waiting {
            place.group = Group::Known;
        }
        assert_eq!(places.arrive(at(8), OWN.into(), now), Answer::Refuse);
        take(&mut places, at(7), now);
        // Forgotten after a while.
        assert!(places.is_known(at(7), now));
        assert!(!places.is_known(at(7), now + REMEMBERED));
    }

    /// Or a client could not know whether its pairing code was used.
    #[test]
    fn a_request_on_its_way_is_never_ended_for_another() {
        let mut now = Instant::now();
        let mut places = full(&mut now);
        now += SECOND;
        let first = places.waiting[0].id;
        assert!(places.asks(first));
        for number in 0..500 {
            now += SECOND / 16;
            let peer = at(100 + (number % 100) as u8);
            if let Answer::Take { ends, .. } = places.arrive(peer, OWN.into(), now) {
                assert_ne!(ends, Some(first));
            }
        }
        assert!(places.waiting.iter().any(|place| place.id == first));

        // Nor can one address hold all places in that way.
        let mut places = Places::default();
        for number in 0..40 {
            now += SECOND / 16;
            let (id, _) = take(&mut places, at(66), now);
            places.speaks(id);
            assert_eq!(places.asks(id), number < ASKING_EACH, "{number}");
        }
        assert_eq!(places.waiting.len(), ASKING_EACH);
        // One that is gone cannot come back.
        places.leave(first);
        assert!(!places.asks(first));
    }

    #[test]
    fn this_computer_has_places_and_a_rate_of_its_own() {
        let mut now = Instant::now();
        let mut places = full(&mut now);
        now += SECOND;
        // Strangers use up their rate, and one has to wait for a second at most.
        let waiting: Vec<_> = places.waiting.iter().map(|place| place.id).collect();
        for (number, id) in waiting.into_iter().enumerate() {
            let again = places.begins(id, now);
            assert_eq!(again, (number >= RATE).then_some(now + SECOND));
        }
        for peer in ["127.0.0.1", "::1", "::ffff:127.0.0.1", "192.168.1.20"] {
            let (_, ends) = take(&mut places, peer.parse().unwrap(), now);
            assert_eq!(ends, None, "{peer}");
            let id = places.waiting.last().unwrap().id;
            assert_eq!(places.begins(id, now), None);
        }
        // Its own connections take places only from each other.
        let strangers = |places: &Places| {
            let waiting = places.waiting.iter();
            waiting.filter(|place| place.group != Group::Here).count()
        };
        let before = strangers(&places);
        for _ in 0..HERE {
            take(&mut places, at(20), now);
        }
        assert_eq!(strangers(&places), before);
        assert_eq!(places.waiting.len(), before + HERE);
    }

    #[test]
    fn remembers_only_so_many_addresses() {
        let now = Instant::now();
        let mut places = Places::default();
        for number in 0..MAX_REMEMBERED as u32 + 50 {
            let address = IpAddr::from((0x0a00_0000 + number).to_be_bytes());
            places.proved(address, now + Duration::from_secs(number.into()));
        }
        assert_eq!(places.known.len(), MAX_REMEMBERED);
        assert!(!places.known.contains_key(&IpAddr::from([10, 0, 0, 0])));
    }
}
