//! What the engine remembers about a player controller between connections: the
//! opaque identifiers it gave out. They last for one run at most.
//!
//! Lock order: the authority, then this table. Nothing here locks anything
//! else. No stored value is dropped while the table is locked, because a value
//! may own something that is slow to release.

use crate::lan::ControllerId;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{de::Error as _, Deserialize, Deserializer, Serialize, Serializer};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    hash::Hash,
    sync::{Arc, Mutex, MutexGuard},
};

pub(super) mod flight;
pub(super) mod orders;
pub(super) mod pages;
#[cfg(target_os = "linux")]
pub(super) mod remote;
#[cfg(test)]
pub(super) mod tests;
pub(super) mod watch;

/// One for each connection, so that nobody who is connected is refused.
const MAX_CONTROLLERS: usize = super::ws::MAX_SOCKETS;
const MAX_IDENTIFIERS: usize = 4096;
/// The names of one controller.
const MAX_BYTES: usize = 2 * 1024 * 1024;
/// What an identifier costs apart from its name: its places in four tables, which
/// can be half empty or a little more, and its allocations. Calculated, not measured.
const FIXED_COST: usize = 400;
/// All identifiers of the engine, with their fixed cost. Only if every device that can
/// be paired has read lists of the longest names. Usually it is far less.
const MAX_TOTAL: usize = 36 * 1024 * 1024;
/// A controller does not lose its newest identifiers to others as long as it has
/// no more than this. The longest list needs less, with its folder and their paths.
const KEPT: usize = 1024 * 1024;
const LONGEST_LIST: usize = (1024 + 1) * (64 + 255 + FIXED_COST) + 2 * (4096 + 16);
const _: () = assert!(LONGEST_LIST <= KEPT);
// So there is always room for one full controller beside all others.
const _: () =
    assert!((MAX_CONTROLLERS - 1) * KEPT + MAX_BYTES + MAX_IDENTIFIERS * FIXED_COST <= MAX_TOTAL);

/// A name in the library of the player. The player exists only on Linux, but the
/// service on other systems too.
#[derive(PartialEq, Eq, Hash)]
pub(super) enum Entry {
    #[cfg(target_os = "linux")]
    Player(crate::local_player::remote::Entry),
    #[cfg(test)]
    Test(tests::Item),
    /// Nothing makes one. An empty type would make code that uses it unreachable.
    #[cfg(not(any(target_os = "linux", test)))]
    Absent,
}

impl Entry {
    /// The same place once more, to give out an identifier for it.
    pub(super) fn again(&self) -> Self {
        match self {
            #[cfg(target_os = "linux")]
            Self::Player(entry) => Self::Player(entry.clone()),
            #[cfg(test)]
            Self::Test(item) => Self::Test(item.again()),
            #[cfg(not(any(target_os = "linux", test)))]
            Self::Absent => Self::Absent,
        }
    }
}

impl Stored for Entry {
    fn memory(&self) -> Memory {
        match self {
            #[cfg(target_os = "linux")]
            Self::Player(entry) => Memory {
                own: entry.own_bytes(),
                shared: Some(Shared {
                    id: entry.path_id(),
                    bytes: entry.path_bytes(),
                }),
            },
            #[cfg(test)]
            Self::Test(item) => item.memory(),
            #[cfg(not(any(target_os = "linux", test)))]
            Self::Absent => Memory {
                own: 0,
                shared: None,
            },
        }
    }
}

impl Named for Entry {
    fn title(&self) -> Option<&str> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Player(entry) => entry.title(),
            #[cfg(test)]
            Self::Test(item) => item.title(),
            #[cfg(not(any(target_os = "linux", test)))]
            Self::Absent => None,
        }
    }

    fn is_folder(&self) -> bool {
        match self {
            #[cfg(target_os = "linux")]
            Self::Player(entry) => entry.kind() == crate::local_player::remote::EntryKind::Folder,
            #[cfg(test)]
            Self::Test(item) => item.is_folder(),
            #[cfg(not(any(target_os = "linux", test)))]
            Self::Absent => true,
        }
    }
}

/// The player, and what its controllers have open. A clone shares both. The service
/// can only get a clone of the one in `remote::PlayerLink`, which outlives it: the
/// fields and `new` are private to this module.
#[derive(Clone)]
pub(super) struct Linked {
    player: Arc<dyn flight::Player>,
    controllers: Arc<orders::Controllers>,
}

impl Linked {
    fn new(player: impl flight::Player + 'static) -> Self {
        Self {
            player: Arc::new(player),
            controllers: Arc::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn for_test(player: impl flight::Player + 'static) -> Self {
        Self::new(player)
    }

    pub(super) fn player(&self) -> &dyn flight::Player {
        &*self.player
    }

    pub(super) fn controllers(&self) -> &Arc<orders::Controllers> {
        &self.controllers
    }
}

/// The memory that a value keeps alive for as long as it is stored.
#[derive(Clone, Copy)]
pub(super) struct Memory {
    /// Its own bytes, freed with this value.
    pub(super) own: usize,
    /// Memory that other values may share, such as the path of their folder.
    pub(super) shared: Option<Shared>,
}

#[derive(Clone, Copy)]
pub(super) struct Shared {
    /// The same for two values exactly if they share this memory. Its address
    /// will do, since a stored value keeps it alive. So forget it before the last
    /// value that has it is dropped: the address can then mean something else.
    pub(super) id: usize,
    pub(super) bytes: usize,
}

/// Equal values mean the same place, and get the same identifier. Comparing,
/// hashing and measuring happen under a lock, so they must not wait. The limit
/// in bytes covers what `memory` reports, not the small fixed cost of an entry.
pub(super) trait Stored: Eq + Hash {
    fn memory(&self) -> Memory;
}

/// What a client may see of a value.
pub(super) trait Named {
    /// `None` only for the root of the library.
    fn title(&self) -> Option<&str>;
    fn is_folder(&self) -> bool;
}

/// 128 random bits. It says nothing about the value.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(test, derive(Debug))]
pub(super) struct Identifier([u8; 16]);

impl Identifier {
    pub(super) fn wire(self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        let mut id = [0; 16];
        (text.len() == 22 && URL_SAFE_NO_PAD.decode_slice(text, &mut id).ok() == Some(16))
            .then_some(Self(id))
    }
}

impl<'de> Deserialize<'de> for Identifier {
    fn deserialize<D: Deserializer<'de>>(text: D) -> Result<Self, D::Error> {
        let text = String::deserialize(text)?;
        Self::parse(&text).ok_or_else(|| D::Error::custom("identifier"))
    }
}

impl Serialize for Identifier {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&self.wire())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(super) enum Refused {
    /// These values alone exceed what one controller may keep.
    TooLarge,
    /// Every place belongs to another controller that is connected. The service
    /// has no more connections than places, so it never sees this.
    Full,
    /// No randomness.
    Unavailable,
}

/// Values that are no longer stored. Drop it only after every lock is released,
/// also that of the authority.
#[must_use]
pub(super) struct Discarded<V> {
    _values: Vec<Arc<V>>,
    _sets: Vec<Set<V>>,
}

struct Slot<V> {
    value: Arc<V>,
    memory: Memory,
    used: u64,
}

/// The identifiers of one controller, under one revision of its binding.
struct Set<V> {
    controller: ControllerId,
    revision: u64,
    used: u64,
    slots: HashMap<Identifier, Slot<V>>,
    names: HashMap<Arc<V>, Identifier>,
    /// Oldest first.
    order: BTreeMap<u64, Identifier>,
    /// How many values use each shared memory, and its size.
    shared: HashMap<usize, (usize, usize)>,
    bytes: usize,
}

struct Table<V> {
    sets: Vec<Set<V>>,
    connected: Vec<ControllerId>,
    clock: u64,
    /// Removed under the authority lock, and dropped by `sweep`.
    removed: Vec<Set<V>>,
}

pub(super) struct Identifiers<V>(Mutex<Table<V>>);

impl<V> Default for Identifiers<V> {
    fn default() -> Self {
        Self(Mutex::new(Table {
            sets: Vec::new(),
            connected: Vec::new(),
            clock: 0,
            removed: Vec::new(),
        }))
    }
}

impl<V: Stored> Set<V> {
    fn new(controller: ControllerId, revision: u64) -> Self {
        Self {
            controller,
            revision,
            used: 0,
            slots: HashMap::new(),
            names: HashMap::new(),
            order: BTreeMap::new(),
            shared: HashMap::new(),
            bytes: 0,
        }
    }

    fn count(&mut self, memory: Memory) {
        self.bytes += memory.own;
        if let Some(Shared { id, bytes }) = memory.shared {
            let (users, _) = self.shared.entry(id).or_insert((0, bytes));
            if *users == 0 {
                self.bytes += bytes;
            }
            *users += 1;
        }
    }

    fn uncount(&mut self, memory: Memory) {
        self.bytes -= memory.own;
        if let Some(Shared { id, .. }) = memory.shared {
            if let Some((users, bytes)) = self.shared.get_mut(&id) {
                *users -= 1;
                if *users == 0 {
                    self.bytes -= *bytes;
                    self.shared.remove(&id);
                }
            }
        }
    }

    /// Stores a value as the newest. One that is equal to it is replaced and
    /// keeps its identifier, so that the values of one list share their memory.
    fn put(
        &mut self,
        (value, memory): (Arc<V>, Memory),
        fresh: Identifier,
        now: u64,
        discarded: &mut Vec<Arc<V>>,
    ) -> Identifier {
        let id = self.names.remove::<V>(&value).unwrap_or(fresh);
        self.names.insert(Arc::clone(&value), id);
        self.order.insert(now, id);
        self.count(memory);
        let slot = Slot {
            value,
            memory,
            used: now,
        };
        if let Some(old) = self.slots.insert(id, slot) {
            self.order.remove(&old.used);
            self.uncount(old.memory);
            discarded.push(old.value);
        }
        id
    }

    fn trim(&mut self, discarded: &mut Vec<Arc<V>>) {
        let before = self.slots.len();
        while self.slots.len() > MAX_IDENTIFIERS || self.bytes > MAX_BYTES {
            if !self.forget_oldest(discarded) {
                break;
            }
        }
        if self.slots.len() < before {
            self.shrink();
        }
    }

    fn forget_oldest(&mut self, discarded: &mut Vec<Arc<V>>) -> bool {
        let Some((_, id)) = self.order.pop_first() else {
            return false;
        };
        if let Some(old) = self.slots.remove(&id) {
            self.names.remove::<V>(&old.value);
            self.uncount(old.memory);
            discarded.push(old.value);
        }
        true
    }

    fn cost(&self) -> usize {
        self.bytes + self.slots.len() * FIXED_COST
    }

    /// Tables do not shrink by themselves. They keep room for the next page and for
    /// the marks that removed entries leave, or each page could make them grow and
    /// shrink again. So one can have up to about 2.5 times the places it needs.
    fn shrink(&mut self) {
        let count = self.slots.len();
        if count * 2 < self.slots.capacity() {
            let room = count + count / 4 + pages::ITEMS + 1;
            self.slots.shrink_to(room);
            self.names.shrink_to(room);
        }
    }
}

impl<V: Stored> Table<V> {
    /// Makes room for what `controller` has just received: first at the cost of
    /// those without a connection, then of whatever is the longest unused beyond
    /// what each may keep.
    fn trim(
        &mut self,
        controller: ControllerId,
        discarded: &mut Vec<Arc<V>>,
        ended: &mut Vec<Set<V>>,
    ) {
        let mut trimmed = false;
        while self.sets.iter().map(Set::cost).sum::<usize>() > MAX_TOTAL {
            let connected = &self.connected;
            let idle = self
                .sets
                .iter()
                .enumerate()
                .filter(|(_, set)| {
                    set.controller != controller && !connected.contains(&set.controller)
                })
                .min_by_key(|(_, set)| set.used)
                .map(|(at, _)| at);
            if let Some(at) = idle {
                ended.push(self.sets.swap_remove(at));
                continue;
            }
            let oldest = self
                .sets
                .iter_mut()
                .filter(|set| set.cost() > KEPT)
                .min_by_key(|set| set.order.first_key_value().map(|(used, _)| *used));
            // There is one, as all together may keep less than the limit.
            if !oldest.is_some_and(|set| set.forget_oldest(discarded)) {
                break;
            }
            trimmed = true;
        }
        if trimmed {
            self.sets.iter_mut().for_each(Set::shrink);
        }
    }
}

/// Whether one controller could keep all of these at once.
fn fit<V>(values: &[(Arc<V>, Memory)]) -> bool {
    let mut seen = HashSet::new();
    let bytes = values.iter().fold(0usize, |sum, (_, memory)| {
        let shared = memory
            .shared
            .filter(|shared| seen.insert(shared.id))
            .map_or(0, |shared| shared.bytes);
        sum.saturating_add(memory.own).saturating_add(shared)
    });
    values.len() <= MAX_IDENTIFIERS && bytes <= MAX_BYTES
}

fn draw(count: usize) -> Option<Vec<Identifier>> {
    let mut random = vec![[0; 16]; count];
    getrandom::fill(random.as_flattened_mut()).ok()?;
    Some(random.into_iter().map(Identifier).collect())
}

impl<V: Stored> Identifiers<V> {
    fn lock(&self) -> MutexGuard<'_, Table<V>> {
        self.0.lock().unwrap_or_else(|poison| {
            // A half-made change may not be trusted. Clients browse again.
            let mut table = poison.into_inner();
            let sets = std::mem::take(&mut table.sets);
            table.removed.extend(sets);
            self.0.clear_poison();
            table
        })
    }

    /// While connected, a controller keeps its newest identifiers, see `KEPT`.
    pub(super) fn connect(&self, controller: ControllerId) {
        self.lock().connected.push(controller);
    }

    pub(super) fn disconnect(&self, controller: ControllerId) {
        let mut table = self.lock();
        if let Some(at) = table.connected.iter().position(|id| *id == controller) {
            table.connected.swap_remove(at);
        }
    }

    /// Gives each value its identifier, in the same order. Call it under the
    /// authority lock, right after checking the right, so that no identifier is
    /// issued after a revocation. Then release that lock before dropping the
    /// second result, whether or not the call was refused. A refusal changes
    /// nothing.
    pub(super) fn issue(
        &self,
        controller: ControllerId,
        revision: u64,
        values: Vec<V>,
    ) -> (Result<Vec<Identifier>, Refused>, Discarded<V>) {
        let values: Vec<_> = values
            .into_iter()
            .map(|value| {
                let memory = value.memory();
                (Arc::new(value), memory)
            })
            .collect();
        let refuse = |reason, values: Vec<(Arc<V>, Memory)>| {
            let discarded = Discarded {
                _values: values.into_iter().map(|(value, _)| value).collect(),
                _sets: Vec::new(),
            };
            (Err(reason), discarded)
        };
        if !fit(&values) {
            return refuse(Refused::TooLarge, values);
        }
        let Some(drawn) = draw(values.len()) else {
            return refuse(Refused::Unavailable, values);
        };

        let mut guard = self.lock();
        let table = &mut *guard;
        let known = table
            .sets
            .iter()
            .position(|set| set.controller == controller);
        let current = known.filter(|&at| table.sets[at].revision == revision);
        if current.is_some_and(|at| {
            let slots = &table.sets[at].slots;
            drawn.iter().any(|id| slots.contains_key(id))
        }) {
            // Never in practice. It must not replace what another one means.
            return refuse(Refused::Unavailable, values);
        }
        let mut ended = Vec::new();
        let at = match current {
            Some(at) => at,
            None => {
                // An older binding of the same controller ends here.
                let leaving = match known {
                    None if table.sets.len() == MAX_CONTROLLERS => {
                        let connected = &table.connected;
                        let idle = table
                            .sets
                            .iter()
                            .enumerate()
                            .filter(|(_, set)| !connected.contains(&set.controller))
                            .min_by_key(|(_, set)| set.used);
                        match idle {
                            Some((at, _)) => Some(at),
                            None => return refuse(Refused::Full, values),
                        }
                    }
                    known => known,
                };
                ended.extend(leaving.map(|at| table.sets.swap_remove(at)));
                table.sets.push(Set::new(controller, revision));
                table.sets.len() - 1
            }
        };
        let set = &mut table.sets[at];
        let mut discarded = Vec::new();
        let mut identifiers = Vec::with_capacity(values.len());
        for (value, fresh) in values.into_iter().zip(drawn) {
            table.clock += 1;
            identifiers.push(set.put(value, fresh, table.clock, &mut discarded));
        }
        set.used = table.clock;
        // These values fit, so only older ones have to go, here and below.
        set.trim(&mut discarded);
        table.trim(controller, &mut discarded, &mut ended);
        drop(guard);
        let discarded = Discarded {
            _values: discarded,
            _sets: ended,
        };
        (Ok(identifiers), discarded)
    }

    /// What the identifier stands for, if this controller has it. Release every
    /// lock before dropping the result, as it may be the last one.
    pub(super) fn resolve(
        &self,
        controller: ControllerId,
        revision: u64,
        id: Identifier,
    ) -> Option<Arc<V>> {
        let mut guard = self.lock();
        let table = &mut *guard;
        let set = table
            .sets
            .iter_mut()
            .find(|set| set.controller == controller && set.revision == revision)?;
        let slot = set.slots.get_mut(&id)?;
        table.clock += 1;
        set.order.remove(&slot.used);
        set.order.insert(table.clock, id);
        slot.used = table.clock;
        set.used = table.clock;
        Some(Arc::clone(&slot.value))
    }

    /// Forgets every controller whose binding ended. The authority may be
    /// locked. Call `sweep` once it no longer is, which frees the memory.
    pub(super) fn retain(&self, mut live: impl FnMut(ControllerId, u64) -> bool) {
        let mut guard = self.lock();
        let table = &mut *guard;
        let ended = table
            .sets
            .extract_if(.., |set| !live(set.controller, set.revision));
        table.removed.extend(ended);
    }

    /// Never call this with the authority locked.
    pub(super) fn sweep(&self) {
        let removed = std::mem::take(&mut self.lock().removed);
        drop(removed);
    }
}
