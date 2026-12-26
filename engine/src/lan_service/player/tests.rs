use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

type OnDrop = Box<dyn Fn() + Send + Sync>;

/// A synthetic name in a synthetic folder.
pub(in crate::lan_service) struct Item {
    folder: Arc<str>,
    name: String,
    on_drop: Option<OnDrop>,
}

impl Item {
    pub(in crate::lan_service) fn new(name: &str, on_drop: Option<OnDrop>) -> Self {
        Self {
            folder: "synthetic".into(),
            name: name.into(),
            on_drop,
        }
    }
}

impl Item {
    pub(super) fn again(&self) -> Self {
        Self {
            folder: Arc::clone(&self.folder),
            name: self.name.clone(),
            on_drop: None,
        }
    }
}

impl Entry {
    pub(in crate::lan_service) fn new(name: &str, on_drop: Option<OnDrop>) -> Self {
        Self::Test(Item::new(name, on_drop))
    }
}

impl Drop for Item {
    fn drop(&mut self) {
        if let Some(on_drop) = &self.on_drop {
            on_drop();
        }
    }
}

impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        (&self.folder, &self.name) == (&other.folder, &other.name)
    }
}
impl Eq for Item {}
impl Hash for Item {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (&self.folder, &self.name).hash(state);
    }
}
impl Stored for Item {
    fn memory(&self) -> Memory {
        Memory {
            own: self.name.len(),
            shared: Some(Shared {
                id: self.folder.as_ptr() as usize,
                bytes: self.folder.len(),
            }),
        }
    }
}

/// No name is the root, and a folder ends with a slash.
impl Named for Item {
    fn title(&self) -> Option<&str> {
        let name = self.name.trim_end_matches('/');
        (!name.is_empty()).then_some(name)
    }
    fn is_folder(&self) -> bool {
        self.name.is_empty() || self.name.ends_with('/')
    }
}

type Items = Identifiers<Item>;

/// As many controllers as there is a place for.
const ALL: u8 = MAX_CONTROLLERS as u8;

fn controller(n: u8) -> ControllerId {
    ControllerId::parse(&URL_SAFE_NO_PAD.encode([n; 16])).unwrap()
}

fn list(folder: &Arc<str>, names: impl IntoIterator<Item = String>) -> Vec<Item> {
    names
        .into_iter()
        .map(|name| Item {
            folder: Arc::clone(folder),
            name,
            on_drop: None,
        })
        .collect()
}

fn numbered(folder: &Arc<str>, numbers: std::ops::Range<usize>) -> Vec<Item> {
    list(folder, numbers.map(|n| format!("item {n}")))
}

fn issue(items: &Items, controller: ControllerId, values: Vec<Item>) -> Vec<Identifier> {
    items.issue(controller, 1, values).0.unwrap()
}

fn one(items: &Items, controller: ControllerId, name: &str) -> Identifier {
    issue(items, controller, vec![Item::new(name, None)])[0]
}

fn known(items: &Items, controller: ControllerId, id: Identifier) -> bool {
    items.resolve(controller, 1, id).is_some()
}

impl<V: Stored> Identifiers<V> {
    /// Whether anything is stored for this controller, under any revision.
    pub(in crate::lan_service) fn holds(&self, controller: ControllerId) -> bool {
        let table = self.lock();
        table.sets.iter().any(|set| set.controller == controller)
    }
}

/// Identifiers and bytes of the only controller.
fn size(items: &Items) -> (usize, usize) {
    let table = items.lock();
    let [set] = &table.sets[..] else {
        panic!("one controller")
    };
    assert_eq!(set.slots.len(), set.names.len());
    assert_eq!(set.slots.len(), set.order.len());
    (set.slots.len(), set.bytes)
}

#[test]
fn an_identifier_is_opaque_and_its_text_is_canonical() {
    let items = Items::default();
    let id = one(&items, controller(1), "a");
    let text = id.wire();
    assert_eq!(text.len(), 22);
    assert_eq!(Identifier::parse(&text), Some(id));
    assert_ne!(one(&Items::default(), controller(1), "a"), id, "random");
    let zero = "A".repeat(22);
    assert_eq!(Identifier::parse(&zero), Some(Identifier([0; 16])));
    let trailing_bits = format!("{}B", "A".repeat(21));
    for bad in [&zero[..21], &format!("{zero}A"), &trailing_bits, "", "/"] {
        assert_eq!(Identifier::parse(bad), None, "{bad}");
    }
}

#[test]
fn an_identifier_belongs_to_one_controller_and_one_binding() {
    let items = Items::default();
    let (a, b) = (controller(1), controller(2));
    let id = one(&items, a, "a");
    let other = one(&items, b, "a");
    assert_ne!(id, other, "the same place, but not the same identifier");
    assert!(known(&items, a, id) && known(&items, b, other));
    assert!(!known(&items, b, id) && !known(&items, a, other));
    assert!(!known(&items, controller(3), id));
    assert!(items.resolve(a, 2, id).is_none());

    // A new revision of the binding starts again.
    let (issued, _discarded) = items.issue(a, 2, vec![Item::new("a", None)]);
    assert_ne!(issued.unwrap()[0], id);
    assert!(!known(&items, a, id));
    assert_eq!(items.lock().sets.len(), 2);
}

#[test]
fn a_reconnect_keeps_identifiers_and_a_second_listing_repeats_them() {
    let items = Items::default();
    let a = controller(1);
    items.connect(a);
    let folder: Arc<str> = "folder".into();
    let first = issue(&items, a, numbered(&folder, 0..64));
    let before = size(&items);
    items.disconnect(a);
    items.connect(a);
    assert!(first.iter().all(|id| known(&items, a, *id)));

    // The same names from a later reading, which has its own copy of the path.
    let later: Arc<str> = "folder".into();
    assert_eq!(issue(&items, a, numbered(&later, 0..64)), first);
    assert_eq!(size(&items), before);
    assert_eq!(Arc::strong_count(&folder), 1, "the old copy is free");
    let twice = issue(
        &items,
        a,
        numbered(&later, 0..1)
            .into_iter()
            .chain(numbered(&later, 0..1))
            .collect(),
    );
    assert_eq!(twice, [first[0], first[0]]);
    assert_eq!(size(&items), before);
}

#[test]
fn the_oldest_unused_identifier_is_forgotten_first() {
    let items = Items::default();
    let a = controller(1);
    let folder: Arc<str> = "folder".into();
    let ids = issue(&items, a, numbered(&folder, 0..MAX_IDENTIFIERS));
    assert_eq!(size(&items).0, MAX_IDENTIFIERS);
    assert!(known(&items, a, ids[0]), "used, so no longer the oldest");
    issue(&items, a, numbered(&folder, 1..2)); // Received again.
    let new = issue(
        &items,
        a,
        numbered(&folder, MAX_IDENTIFIERS..MAX_IDENTIFIERS + 2),
    );
    assert_eq!(size(&items).0, MAX_IDENTIFIERS);
    let gone: Vec<_> = (0..ids.len())
        .filter(|&n| !known(&items, a, ids[n]))
        .collect();
    assert_eq!(gone, [2, 3]);
    assert!(new.iter().all(|id| known(&items, a, *id)));
}

#[test]
fn shared_memory_counts_once_and_the_limit_in_bytes_holds() {
    let items = Items::default();
    let a = controller(1);
    let folder: Arc<str> = "f".repeat(1000).into();
    let names = |c: &str| [c.repeat(10), c.repeat(20)];
    let first = issue(&items, a, list(&folder, names("a")));
    assert_eq!(size(&items), (2, 1030));

    // Exactly full, then one byte more.
    let rest: Arc<str> = "r".repeat(MAX_BYTES - 1030 - 10).into();
    let big = issue(&items, a, list(&rest, ["b".repeat(10)]));
    assert_eq!(size(&items), (3, MAX_BYTES));
    issue(&items, a, list(&rest, ["c".into()]));
    assert_eq!(size(&items), (3, MAX_BYTES - 9));
    assert!(!known(&items, a, first[0]));
    assert!(known(&items, a, first[1]) && known(&items, a, big[0]));

    // The path is freed with the last value that shares it.
    issue(&items, a, list(&rest, ["d".repeat(11)]));
    assert_eq!(size(&items), (2, MAX_BYTES - 1019));
    assert_eq!(Arc::strong_count(&folder), 1);
}

#[test]
fn values_that_cannot_fit_are_refused_and_change_nothing() {
    let items = Items::default();
    let a = controller(1);
    let id = one(&items, a, "a");
    let folder: Arc<str> = "f".repeat(MAX_BYTES).into();
    let (issued, _discarded) = items.issue(a, 1, list(&folder, ["b".into()]));
    assert_eq!(issued, Err(Refused::TooLarge));
    let folder: Arc<str> = "folder".into();
    let (issued, _discarded) = items.issue(a, 1, numbered(&folder, 0..MAX_IDENTIFIERS + 1));
    assert_eq!(issued, Err(Refused::TooLarge));
    assert_eq!(size(&items).0, 1);
    assert!(known(&items, a, id));
}

#[test]
fn a_further_controller_replaces_only_one_that_is_not_connected() {
    let items = Items::default();
    let ids: Vec<_> = (1..=ALL).map(|n| one(&items, controller(n), "a")).collect();
    let holds = |n: u8| known(&items, controller(n), ids[usize::from(n) - 1]);
    items.connect(controller(1));
    assert!(holds(2)); // Used, so 3 is now the longest unused without a connection.
    one(&items, controller(ALL + 1), "a");
    assert_eq!(items.lock().sets.len(), MAX_CONTROLLERS);
    assert!(!holds(3));
    assert!((1..=ALL).filter(|n| *n != 3).all(holds));

    for n in (2..=ALL + 1).filter(|n| *n != 3) {
        items.connect(controller(n));
    }
    let (issued, _discarded) = items.issue(controller(ALL + 2), 1, vec![Item::new("a", None)]);
    assert_eq!(issued, Err(Refused::Full));
    assert!((1..=ALL).filter(|n| *n != 3).all(holds));
    items.disconnect(controller(4));
    one(&items, controller(ALL + 2), "a");
    assert!(!holds(4));
}

/// 1,024 names of 255 bytes in a folder of its own, given out page by page.
fn longest_list(items: &Items, to: ControllerId, folder: &str) -> Vec<Identifier> {
    let folder: Arc<str> = folder.into();
    let names: Vec<_> = (0..1024).map(|n| format!("{n:0>255}")).collect();
    let pages = names.chunks(64);
    pages
        .flat_map(|page| issue(items, to, list(&folder, page.iter().cloned())))
        .collect()
}

fn total(items: &Items) -> usize {
    items.lock().sets.iter().map(Set::cost).sum()
}

#[test]
fn connected_controllers_share_the_memory_and_keep_their_newest_list() {
    let items = Items::default();
    let mut lists = Vec::new();
    for n in 1..=ALL {
        items.connect(controller(n));
    }
    // Four each would need more than there is.
    for round in 0..4 {
        lists.clear();
        for n in 1..=ALL {
            let folder = format!("folder {round}");
            lists.push(longest_list(&items, controller(n), &folder));
            assert!(total(&items) <= MAX_TOTAL);
        }
    }
    assert!(total(&items) > MAX_TOTAL - KEPT, "the memory is used");
    // Now one takes all that it can get.
    for round in 4..12 {
        longest_list(&items, controller(ALL), &format!("folder {round}"));
    }
    assert!(total(&items) <= MAX_TOTAL);
    for (n, list) in (1..ALL).zip(&lists) {
        assert!(
            list.iter().all(|id| known(&items, controller(n), *id)),
            "{n}"
        );
    }
    for set in &items.lock().sets {
        assert!(set.slots.capacity() <= 4 * set.slots.len());
        assert_eq!(set.slots.len(), set.order.len());
        assert_eq!(set.slots.len(), set.names.len());
    }
}

#[test]
fn those_without_a_connection_lose_their_identifiers_first() {
    let items = Items::default();
    let cost = {
        let items = Items::default();
        longest_list(&items, controller(1), "folder 0");
        total(&items)
    };
    // So many lists fit. Two are those of controllers without a connection.
    let fit = MAX_TOTAL / cost;
    let connected = u8::try_from((fit - 2) / 3).unwrap();
    let idle = [connected + 1, connected + 2];
    for n in 1..=connected {
        items.connect(controller(n));
    }
    let idle_list = idle.map(|n| longest_list(&items, controller(n), "folder")[0]);
    let mut first = Vec::new();
    for round in 0..3 {
        for n in 1..=connected {
            let list = longest_list(&items, controller(n), &format!("folder {round}"));
            if round == 0 {
                first.push(list);
            }
        }
    }
    assert_eq!(items.lock().sets.len(), usize::from(connected) + 2);
    let more = |n| drop(longest_list(&items, controller(n), "one more"));
    let mut free = fit - 3 * usize::from(connected) - 2;
    for n in 1.. {
        more(n);
        if free == 0 {
            break;
        }
        free -= 1;
    }
    assert_eq!(items.lock().sets.len(), usize::from(connected) + 1);
    assert!(!known(&items, controller(idle[0]), idle_list[0]));
    more(connected - 1);
    assert!(!known(&items, controller(idle[1]), idle_list[1]));
    for (n, list) in (1..).zip(&first) {
        assert!(known(&items, controller(n), list[0]), "{n}");
    }
    // Only now a connected one has to give up what it has not used for longest.
    more(connected - 2);
    assert!(known(&items, controller(1), first[0][0]), "used just now");
    assert!(!known(&items, controller(1), first[0][1]));
    assert!(known(
        &items,
        controller(connected),
        first[usize::from(connected) - 1][1]
    ));
    assert!(total(&items) <= MAX_TOTAL);
}

#[test]
fn an_ended_binding_is_forgotten_at_once_and_freed_by_the_sweep() {
    let items = Items::default();
    let (a, b) = (controller(1), controller(2));
    let dropped = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&dropped);
    let on_drop: OnDrop = Box::new(move || {
        count.fetch_add(1, Ordering::Relaxed);
    });
    let id = issue(&items, a, vec![Item::new("a", Some(on_drop))])[0];
    let other = one(&items, b, "a");
    items.retain(|id, revision| id != a && revision == 1);
    assert!(!known(&items, a, id));
    assert!(known(&items, b, other));
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
    items.sweep();
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
}

#[test]
fn no_value_is_dropped_while_the_table_is_locked() {
    let items = Arc::new(Items::default());
    let dropped = Arc::new(AtomicUsize::new(0));
    let item = |name: &str| {
        let table = Arc::downgrade(&items);
        let dropped = Arc::clone(&dropped);
        let check = move || {
            if let Some(table) = table.upgrade() {
                assert!(table.0.try_lock().is_ok());
                dropped.fetch_add(1, Ordering::Relaxed);
            }
        };
        Item::new(name, Some(Box::new(check)))
    };
    let drops = || dropped.swap(0, Ordering::Relaxed);
    let a = controller(1);
    issue(&items, a, vec![item("a")]);
    assert_eq!(drops(), 0);
    issue(&items, a, vec![item("a")]);
    assert_eq!(drops(), 1, "replaced by an equal one");
    let folder: Arc<str> = "folder".into();
    issue(&items, a, numbered(&folder, 0..MAX_IDENTIFIERS));
    assert_eq!(drops(), 1, "pushed out");
    let mut many = numbered(&folder, 0..MAX_IDENTIFIERS);
    many.push(item("a"));
    assert!(items.issue(a, 1, many).0.is_err());
    assert_eq!(drops(), 1, "refused");
    issue(&items, a, vec![item("a")]);
    drop(items.issue(a, 2, vec![item("b")]));
    assert_eq!(drops(), 1, "an older binding");
    items.retain(|_, _| false);
    assert_eq!(drops(), 0);
    items.sweep();
    assert_eq!(drops(), 1, "revoked");
}

#[test]
fn a_poisoned_table_forgets_everything_and_works_again() {
    let items = Items::default();
    let a = controller(1);
    let id = one(&items, a, "a");
    let failed = std::thread::scope(|scope| {
        let failing = scope.spawn(|| {
            let _table = items.0.lock().unwrap();
            panic!("synthetic");
        });
        failing.join().is_err()
    });
    assert!(failed);
    assert!(!known(&items, a, id));
    let id = one(&items, a, "a");
    assert!(known(&items, a, id));
}

/// Many short names, then a few with long paths, which push the others out.
#[test]
fn a_table_does_not_stay_large_after_its_names_are_gone() {
    let items = Items::default();
    let a = controller(1);
    issue(&items, a, numbered(&"folder".into(), 0..MAX_IDENTIFIERS));
    for n in 0..600 {
        let folder: Arc<str> = format!("{n:0>4000}").into();
        issue(&items, a, list(&folder, ["a".into()]));
    }
    let (count, bytes) = size(&items);
    assert!(count < 600 && bytes <= MAX_BYTES);
    let table = items.lock();
    let set = &table.sets[0];
    assert!(set.slots.capacity() <= 4 * count);
    assert!(set.names.capacity() <= 4 * count);
}

/// With as many entries as a table of 4,096 places just holds, or a few less.
#[test]
fn a_full_table_keeps_its_size_from_page_to_page() {
    for (length, expected) in [(590, 3_520..3_584), (599, 3_460..3_520)] {
        let items = Items::default();
        let a = controller(1);
        let folder: Arc<str> = "folder".into();
        // The number of entries, and whether each table has more than 4,096 places.
        // The exact capacity varies, as removed entries leave marks.
        let page = |n: usize| {
            let names = (n * 64..(n + 1) * 64).map(|n| format!("{n:0>length$}"));
            issue(&items, a, list(&folder, names));
            let table = items.lock();
            let set = &table.sets[0];
            let large = |capacity: usize| capacity > 3_584;
            (
                set.slots.len(),
                [set.slots.capacity(), set.names.capacity()].map(large),
            )
        };
        let mut before = page(0);
        for n in 1..70 {
            before = page(n);
        }
        assert!(expected.contains(&before.0), "{length}: {}", before.0);
        let mut changes = [0; 2];
        for n in 70..90 {
            let now = page(n);
            for table in 0..2 {
                changes[table] += usize::from(now.1[table] != before.1[table]);
            }
            before = now;
        }
        assert!(
            changes.iter().all(|&count| count <= 1),
            "{length}: {changes:?}"
        );
    }
}
