// SPDX-License-Identifier: Apache-2.0
//! Who may wait for a handshake or a first request, if there are more than fit.
//!
//! This is only about being served at all. It is never a right: every request still
//! needs its pairing. Nobody can be recognised before the handshake, so all that counts
//! here is the address of the sender and how far the connection has come.
//!
//! - Connections from this computer have places and a rate of their own.
//! - So has each address at which a paired device was served lately. Nobody else can take
//!   these, not even another paired device. They go when the device is removed.
//! - All others share the rest. One address holds only a few connections without a request.
//!   A further one ends its own oldest.
//! - If the shared places are all taken, one without a request ends, of the address that
//!   holds the most.
//! - Once a request has begun to arrive, its connection is never ended for another one.
//!
//! A connection that has proved its pairing leaves this list, and counts elsewhere.

use crate::lan::ControllerId;
use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    time::Duration,
};
use tokio::time::Instant;

/// Shared by everybody who has no place of his own.
const SHARED: usize = 64;
const HERE: usize = 8;
/// Of each address of a paired device, for itself alone.
const OWN_EACH: usize = 2;
/// The latest addresses of one device, for example at home by cable and by Wi-Fi. No more,
/// or one paired device could hold places without end.
const ADDRESSES_EACH: usize = 2;
const MAX_KNOWN: usize = 64;
#[cfg(target_os = "linux")]
const _: () = assert!(MAX_KNOWN >= ADDRESSES_EACH * crate::lan::MAX_PAIRINGS);
/// Connected devices do not count, however many there are.
pub(super) const ALL: usize = SHARED + HERE + OWN_EACH * MAX_KNOWN;
/// Of one address without a request, before or after the handshake. Browsers open some
/// connections before they need them.
const SILENT_EACH: usize = 6;
/// With a request on its way. A further one of the same address is refused.
const ASKING_EACH: usize = 8;
/// Handshakes begun in a second, for each group by itself: the signature costs CPU. More
/// than that wait for their turn.
const RATE: usize = 32;
/// Of one address, so that nobody uses up the turns of all others.
const RATE_EACH: usize = 8;
const SECOND: Duration = Duration::from_secs(1);
/// How long an address is remembered, only in memory.
const REMEMBERED: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Id(u64);

struct Place {
    id: Id,
    address: IpAddr,
    group: Group,
    stage: Stage,
    /// One of those that only this address can take.
    is_own: bool,
    /// Its handshake has begun.
    has_begun: bool,
}

/// Where a paired device was served.
struct Known {
    address: IpAddr,
    controller: ControllerId,
    revision: u64,
    at: Instant,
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
    known: Vec<Known>,
    /// Makes the next connection fail inside its task.
    #[cfg(test)]
    pub(super) panics: bool,
    begun: HashMap<Group, VecDeque<(Instant, IpAddr)>>,
    next: u64,
}

impl Default for Places {
    fn default() -> Self {
        Self {
            is_here,
            waiting: Vec::new(),
            known: Vec::new(),
            #[cfg(test)]
            panics: false,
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
        let Ok((is_own, ends)) = self.find(address, group) else {
            return Answer::Refuse;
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
            is_own,
            has_begun: false,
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

    /// A paired device has proved itself there. Call this only while the authority is
    /// locked and still has this binding, or an address could outlive it.
    pub(super) fn proved(
        &mut self,
        peer: IpAddr,
        controller: ControllerId,
        revision: u64,
        now: Instant,
    ) {
        let address = peer.to_canonical();
        self.known
            .retain(|known| (known.controller, known.address) != (controller, address));
        // The latest ones stand at the end. One goes only while nothing holds its places, or
        // a device could fill places at address after address. If all are in use, the new
        // address has to wait until the next time.
        let of_it = |known: &Known| known.controller == controller;
        if self.known.iter().filter(|known| of_it(known)).count() >= ADDRESSES_EACH
            && !self.drop_unused(of_it)
        {
            return;
        }
        if self.known.len() >= MAX_KNOWN && !self.drop_unused(|_| true) {
            return;
        }
        self.known.push(Known {
            address,
            controller,
            revision,
            at: now,
        });
    }

    /// Forgets the oldest of these addresses whose places are all free.
    fn drop_unused(&mut self, of: impl Fn(&Known) -> bool) -> bool {
        let is_used = |address: IpAddr| {
            let mut places = self.waiting.iter();
            places.any(|place| place.is_own && place.address == address)
        };
        let mut known = self.known.iter();
        let Some(at) = known.position(|known| of(known) && !is_used(known.address)) else {
            return false;
        };
        self.known.remove(at);
        true
    }

    /// Forgets the addresses of bindings that have ended.
    pub(super) fn forget(&mut self, mut ended: impl FnMut(ControllerId, u64) -> bool) {
        self.known
            .retain(|known| !ended(known.controller, known.revision));
    }

    pub(super) fn is_known(&self, address: IpAddr, now: Instant) -> bool {
        self.known.iter().any(|known| {
            known.address == address && now.saturating_duration_since(known.at) < REMEMBERED
        })
    }

    /// Call this before the handshake. `Some` says when its turn comes at the earliest: ask
    /// again then. In the order of arrival, but nobody waits behind an address that has used
    /// up its own share.
    pub(super) fn begins(&mut self, id: Id, now: Instant) -> Option<Instant> {
        let at = self.waiting.iter().position(|place| place.id == id)?;
        let (address, group) = (self.waiting[at].address, self.waiting[at].group);
        let begun = self.begun.entry(group).or_default();
        while begun
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= SECOND)
        {
            begun.pop_front();
        }
        let of = |other: IpAddr| begun.iter().filter(move |(_, address)| *address == other);
        let is_bound = group != Group::Here;
        let before = || {
            let places = self.waiting[..at].iter();
            places.filter(|place| place.group == group && !place.has_begun)
        };
        if is_bound {
            let own = before().filter(|place| place.address == address).count();
            if let Some(turn) = turn(of(address), own, RATE_EACH, now) {
                return Some(turn);
            }
        }
        let others = before().filter(|place| !is_bound || of(place.address).count() < RATE_EACH);
        if let Some(turn) = turn(begun.iter(), others.count(), RATE, now) {
            return Some(turn);
        }
        begun.push_back((now, address));
        self.waiting[at].has_begun = true;
        None
    }

    /// Whether a new one gets a place of its own, and who has to go for it. `Err` if there
    /// is no place for it.
    fn find(&self, address: IpAddr, group: Group) -> Result<(bool, Option<Id>), ()> {
        let is_idle = |place: &&Place| place.stage != Stage::Asking;
        let of = |group: Group| {
            self.waiting
                .iter()
                .filter(move |place| place.group == group)
        };
        if group == Group::Here {
            if of(Group::Here).count() < HERE {
                return Ok((false, None));
            }
            // The first of equal ones, so the oldest.
            let first = of(Group::Here)
                .filter(is_idle)
                .min_by_key(|place| place.stage);
            return first.map(|place| (false, Some(place.id))).ok_or(());
        }
        let own = || {
            let places = self.waiting.iter();
            places.filter(|place| place.is_own && place.address == address)
        };
        if group == Group::Known && own().count() < OWN_EACH {
            return Ok((true, None));
        }
        let shared = || {
            let places = self.waiting.iter();
            places.filter(|place| place.group != Group::Here && !place.is_own)
        };
        let of_it = || {
            shared()
                .filter(is_idle)
                .filter(|place| place.address == address)
        };
        if of_it().count() >= SILENT_EACH {
            let first = of_it().min_by_key(|place| place.stage);
            return Ok((false, first.map(|place| place.id)));
        }
        if shared().count() < SHARED {
            return Ok((false, None));
        }
        let mut held = HashMap::<IpAddr, usize>::new();
        for place in shared() {
            *held.entry(place.address).or_default() += 1;
        }
        let first = shared()
            .filter(is_idle)
            .min_by_key(|place| (usize::MAX - held[&place.address], place.stage));
        if let Some(first) = first {
            return Ok((false, Some(first.id)));
        }
        // Only its own ones are left, for example of a phone whose Wi-Fi was gone.
        let first = own().filter(is_idle).min_by_key(|place| place.stage);
        first.map(|place| (true, Some(place.id))).ok_or(())
    }
}

/// When the next turn comes, if `begun` were within the last second and `ahead` others take
/// one first. `None` if it is now.
fn turn<'a>(
    begun: impl Iterator<Item = &'a (Instant, IpAddr)> + Clone,
    ahead: usize,
    rate: usize,
    now: Instant,
) -> Option<Instant> {
    let missing = (begun.clone().count() + ahead + 1).checked_sub(rate)?;
    let which = missing.checked_sub(1)?;
    let at = begun.clone().nth(which).or(begun.last());
    Some(at.map_or(now, |(at, _)| *at) + SECOND)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: [u8; 4] = [192, 168, 1, 20];

    fn device(n: u8) -> ControllerId {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        ControllerId::parse(&URL_SAFE_NO_PAD.encode([n; 16])).unwrap()
    }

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
        for last in 0..SHARED {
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
        assert_eq!(places.waiting.len(), SHARED);
    }

    #[test]
    fn who_holds_the_most_loses_first() {
        let mut now = Instant::now();
        let mut places = Places::default();
        for last in 0..SHARED - 3 {
            now += SECOND / 16;
            take(&mut places, at(100 + last as u8), now);
        }
        now += SECOND;
        let greedy: Vec<_> = (0..3).map(|_| take(&mut places, at(66), now).0).collect();
        assert_eq!(take(&mut places, at(7), now).1, Some(greedy[0]));
    }

    /// All requests that can be on their way, of strangers and of paired devices.
    fn only_requests(now: &mut Instant, from: impl Iterator<Item = IpAddr>) -> Places {
        let mut places = Places::default();
        for guest in from {
            *now += SECOND / 16;
            if let Answer::Take { id, .. } = places.arrive(guest, OWN.into(), *now) {
                places.speaks(id);
                places.asks(id);
            }
        }
        places
    }

    /// Eight addresses are enough to hold all shared places with requests, which nobody may
    /// end, and one guest can have that many.
    #[test]
    fn every_paired_device_gets_in_while_strangers_hold_all_shared_places() {
        let mut now = Instant::now();
        let guests = (0..400).map(|round| at(100 + (round % 20) as u8));
        let mut places = only_requests(&mut now, guests);
        assert_eq!(places.waiting.len(), SHARED);
        assert_eq!(places.arrive(at(99), OWN.into(), now), Answer::Refuse);
        for n in 0..32 {
            places.proved(at(n), device(n), 1, now);
        }
        // All of them at once, as after a loss of the Wi-Fi, and none for another one.
        let ids: Vec<_> = (0..32)
            .map(|n| {
                let (id, ends) = take(&mut places, at(n), now);
                assert_eq!(ends, None, "{n}");
                id
            })
            .collect();
        assert!(ids.into_iter().all(|id| places.asks(id)));
    }

    /// Of a guest who was paired once, or who uses the address of a phone that is out.
    #[test]
    fn known_addresses_take_nothing_from_each_other() {
        let mut now = Instant::now();
        let mut places = Places::default();
        for n in 0..32 {
            places.proved(at(n), device(n), 1, now);
        }
        for round in 0..2000 {
            now += SECOND / 100;
            let guest = at(1 + (round % 31) as u8);
            if let Answer::Take { id, .. } = places.arrive(guest, OWN.into(), now) {
                places.speaks(id);
                places.asks(id);
            }
        }
        for _ in 0..OWN_EACH {
            let (id, ends) = take(&mut places, at(0), now);
            assert_eq!(ends, None);
            places.speaks(id);
        }
        // A further one ends its own silent one, if nothing else is left.
        let (_, ends) = take(&mut places, at(0), now);
        assert!(ends.is_some());
        assert_eq!(places.arrive(at(99), OWN.into(), now), Answer::Refuse);
    }

    /// Otherwise it could fill the engine so that not even this computer gets in.
    #[test]
    fn one_device_holds_only_the_places_of_two_addresses() {
        let mut now = Instant::now();
        let mut places = Places::default();
        let own = |places: &Places| places.waiting.iter().filter(|place| place.is_own).count();
        for n in (0..200).filter(|n| at(*n) != IpAddr::from(OWN)) {
            now += SECOND / 16;
            places.proved(at(n), device(1), 1, now);
            for _ in 0..2 {
                let _ = places.arrive(at(n), OWN.into(), now);
            }
            assert!(own(&places) <= OWN_EACH * ADDRESSES_EACH, "{n}");
            assert!(places.waiting.len() <= SHARED + OWN_EACH * ADDRESSES_EACH);
        }
        for peer in [IpAddr::from(OWN), "::1".parse().unwrap()] {
            assert_eq!(take(&mut places, peer, now).1, None);
        }
        // Once its old places are free, its latest address counts again.
        places.waiting.clear();
        places.proved(at(250), device(1), 1, now);
        assert!(places.is_known(at(250), now));
        assert_eq!(places.known.len(), ADDRESSES_EACH);
    }

    #[test]
    fn an_address_is_forgotten_with_its_device_and_in_time() {
        let now = Instant::now();
        let mut places = Places::default();
        places.proved(at(7), device(1), 1, now);
        places.proved(at(7), device(2), 1, now);
        places.forget(|id, _| id == device(1));
        assert!(places.is_known(at(7), now), "another device is there too");
        assert!(!places.is_known(at(7), now + REMEMBERED));
        places.forget(|id, revision| (id, revision) == (device(2), 2));
        assert!(places.is_known(at(7), now));
        places.forget(|id, revision| (id, revision) == (device(2), 1));
        assert!(!places.is_known(at(7), now));
    }

    #[test]
    fn one_device_pushes_no_other_out_of_the_memory() {
        let now = Instant::now();
        let mut places = Places::default();
        places.proved(at(7), device(1), 1, now);
        for n in 0..200 {
            places.proved(at(n), device(2), 1, now);
        }
        assert!(places.is_known(at(7), now));
        assert_eq!(places.known.len(), 1 + ADDRESSES_EACH);
        // Its latest ones count.
        assert!(places.is_known(at(199), now) && places.is_known(at(198), now));
        assert!(!places.is_known(at(197), now));
        for n in 0..=255 {
            places.proved(at(n), device(n), 1, now);
        }
        assert_eq!(places.known.len(), MAX_KNOWN);
    }

    #[test]
    fn one_address_does_not_use_up_the_turns_of_others() {
        let mut now = Instant::now();
        let mut places = Places::default();
        let mut turns = 0;
        for _ in 0..200 {
            now += SECOND / 200;
            let (id, _) = take(&mut places, at(66), now);
            turns += usize::from(places.begins(id, now).is_none());
        }
        assert!(turns <= RATE_EACH, "{turns}");
        let (new, _) = take(&mut places, at(7), now);
        assert_eq!(places.begins(new, now), None);
        // Its own next turn comes when its first one is a second old.
        let (id, _) = take(&mut places, at(66), now);
        let turn = places.begins(id, now).unwrap();
        assert!(turn > now && turn <= now + SECOND);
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
        // Those who came first then have their turn first.
        let next = |places: &Places| {
            let mut waiting = places.waiting.iter();
            let next = waiting.find(|place| !place.has_begun && place.group == Group::Other);
            next.unwrap().id
        };
        let last = places.waiting.last().unwrap().id;
        let first = next(&places);
        now += SECOND;
        assert_eq!(places.begins(last, now), None, "there is enough for all");
        assert_eq!(places.begins(first, now), None);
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
}
