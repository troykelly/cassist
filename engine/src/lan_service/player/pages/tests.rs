use super::*;
use serde_json::{json, Value};

struct List(usize, usize);

impl Listing for List {
    fn folder(&self) -> Entry {
        Entry::new("", None)
    }
    fn len(&self) -> usize {
        self.0
    }
    fn page(&self, first: usize, count: usize) -> Vec<Entry> {
        let names = (first..self.0).take(count).map(|n| match n {
            0 => "album/".to_owned(),
            n => format!("\"{n}\""),
        });
        names.map(|name| Entry::new(&name, None)).collect()
    }
    fn truncated(&self) -> bool {
        true
    }
    fn held_bytes(&self) -> usize {
        self.1
    }
}

const FOLDER: Identifier = Identifier([255; 16]);

fn pages(len: usize, now: Instant) -> Pages {
    Pages::new(Box::new(List(len, LIST)), None, now).unwrap()
}

/// The page and its next cursor.
fn page(pages: &mut Pages, first: usize) -> (Value, Option<Identifier>) {
    let mut ids = vec![FOLDER];
    let count = pages.entries(first).len() - 1;
    ids.extend((0..count).map(|n| Identifier([n as u8; 16])));
    let result: Value = serde_json::from_str(&pages.result(7, first, &ids).unwrap()).unwrap();
    assert_eq!(
        (&result["type"], &result["id"]),
        (&json!("result"), &json!(7))
    );
    let body = result["body"].clone();
    let next = body["nextCursor"]
        .as_str()
        .map(|text| Identifier::parse(text).unwrap());
    (body, next)
}

#[test]
fn every_item_is_on_exactly_one_page() {
    let now = Instant::now();
    let mut pages = pages(2 * ITEMS + 1, now);
    let (first, second) = page(&mut pages, 0);
    assert_eq!(first["id"], json!(FOLDER));
    assert_eq!(first["title"], Value::Null);
    assert_eq!(first["truncated"], json!(true));
    assert_eq!(first["items"].as_array().unwrap().len(), ITEMS);
    let id = Identifier([0; 16]);
    assert_eq!(
        first["items"][0],
        json!({"id":id,"kind":"folder","title":"album"})
    );
    assert_eq!(first["items"][1]["kind"], "track");
    assert_eq!(first["items"][1]["title"], "\"1\"");

    let at = pages.find(FOLDER, second.unwrap(), now).unwrap();
    assert_eq!(at, ITEMS);
    let (_, third) = page(&mut pages, at);
    let at = pages.find(FOLDER, third.unwrap(), now).unwrap();
    let (last, end) = page(&mut pages, at);
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(end, None);
    // A cursor can be used again.
    assert_eq!(pages.find(FOLDER, second.unwrap(), now), Some(ITEMS));
}

#[test]
fn a_cursor_names_one_place_in_one_list_for_five_minutes() {
    let now = Instant::now();
    let mut list = pages(2 * ITEMS, now);
    assert!(!list.is_only_one());
    let cursor = page(&mut list, 0).1.unwrap();
    assert_eq!(list.find(Identifier([1; 16]), cursor, now), None);
    let end = now + Duration::from_secs(300);
    assert_eq!(list.until(), end);
    let before = end - Duration::from_nanos(1);
    assert_eq!(list.find(FOLDER, cursor, before), Some(ITEMS));
    assert_eq!(list.find(FOLDER, cursor, end), None);
    for byte in 0..16 {
        let mut other = cursor;
        other.0[byte] ^= 1;
        assert_eq!(list.find(FOLDER, other, now), None, "{byte}");
    }
    // The end of the list is no page.
    assert_eq!(page(&mut list, ITEMS).1, None);
    let mut other = pages(2 * ITEMS, now);
    page(&mut other, 0);
    assert_eq!(other.find(FOLDER, cursor, now), None);
}

#[test]
fn a_list_that_is_larger_than_its_reservation_is_refused() {
    assert!(Pages::new(Box::new(List(1, LIST + 1)), None, Instant::now()).is_none());
    let mut empty = pages(0, Instant::now());
    assert!(empty.is_only_one());
    assert_eq!(page(&mut empty, 0).0["items"], json!([]));
}
