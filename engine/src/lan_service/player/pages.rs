//! The pages of one folder. A connection holds at most one list, which was read
//! once, so its pages never mix two states of the folder.

use super::{
    flight::{Listing, Reservation, LIST},
    Entry, Identifier, Named,
};
use serde::Serialize;
use std::{io::Write as _, sync::Arc, time::Duration};
use tokio::time::Instant;

#[cfg(test)]
mod tests;

pub(in crate::lan_service) const ITEMS: usize = 64;
/// A title of 255 bytes, all of them escaped, and the other fields.
const ITEM_BYTES: usize = 600;
/// How long the cursors last after the first page.
const HOLD: Duration = Duration::from_secs(5 * 60);

pub(in crate::lan_service) struct Pages {
    list: Box<dyn Listing>,
    /// Random, and part of every cursor. The rest is the position.
    key: [u8; 14],
    until: Instant,
    folder: Option<Identifier>,
    _memory: Option<Arc<Reservation>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Item<'a> {
    id: Identifier,
    kind: &'static str,
    title: Option<&'a str>,
}

/// The body of a result.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Body<'a> {
    id: Identifier,
    title: Option<&'a str>,
    items: Vec<Item<'a>>,
    next_cursor: Option<Identifier>,
    truncated: bool,
}

impl Pages {
    /// `None` if the list keeps more memory than was reserved, or if there is no
    /// randomness.
    pub(in crate::lan_service) fn new(
        list: Box<dyn Listing>,
        memory: Option<Arc<Reservation>>,
        now: Instant,
    ) -> Option<Self> {
        let mut key = [0; 14];
        getrandom::fill(&mut key).ok()?;
        (list.held_bytes() <= LIST).then_some(Self {
            list,
            key,
            until: now + HOLD,
            folder: None,
            _memory: memory,
        })
    }

    pub(in crate::lan_service) fn until(&self) -> Instant {
        self.until
    }

    pub(in crate::lan_service) fn is_only_one(&self) -> bool {
        self.list.len() <= ITEMS
    }

    /// The folder, then the items of the page that begins at `first`. All of them
    /// need an identifier.
    pub(in crate::lan_service) fn entries(&self, first: usize) -> Vec<Entry> {
        let mut entries = vec![self.list.folder()];
        entries.extend(self.list.page(first, ITEMS));
        entries
    }

    /// Where the page of this cursor begins.
    pub(in crate::lan_service) fn find(
        &self,
        folder: Identifier,
        cursor: Identifier,
        now: Instant,
    ) -> Option<usize> {
        let (key, at) = cursor.0.split_at(self.key.len());
        let at = usize::from(u16::from_be_bytes(at.try_into().ok()?));
        let valid = now < self.until
            && self.folder == Some(folder)
            && key == self.key
            && at > 0
            && at.is_multiple_of(ITEMS)
            && at < self.list.len();
        valid.then_some(at)
    }

    fn cursor(&self, at: usize) -> Option<Identifier> {
        let position = u16::try_from(at).ok().filter(|_| at < self.list.len())?;
        let mut cursor = [0; 16];
        cursor[..14].copy_from_slice(&self.key);
        cursor[14..].copy_from_slice(&position.to_be_bytes());
        Some(Identifier(cursor))
    }

    /// The whole result for one page. `ids` are those of `entries(first)`.
    pub(in crate::lan_service) fn result(
        &mut self,
        request: u32,
        first: usize,
        ids: &[Identifier],
    ) -> Option<String> {
        let (&id, ids) = ids.split_first()?;
        self.folder.get_or_insert(id);
        let entries = self.entries(first);
        let (folder, entries) = entries.split_first()?;
        let items = entries.iter().zip(ids).map(|(entry, &id)| Item {
            id,
            kind: if entry.is_folder() { "folder" } else { "track" },
            title: entry.title(),
        });
        let body = Body {
            id,
            title: folder.title(),
            items: items.collect(),
            next_cursor: self.cursor(first + ITEMS),
            truncated: self.list.truncated(),
        };
        // Written once and at its full size, so that it stays within the budget.
        let mut message = Vec::with_capacity(entries.len() * ITEM_BYTES + 2 * ITEM_BYTES);
        write!(message, r#"{{"type":"result","id":{request},"body":"#).ok()?;
        serde_json::to_writer(&mut message, &body).ok()?;
        message.push(b'}');
        String::from_utf8(message).ok()
    }
}
