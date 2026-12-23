// SPDX-License-Identifier: Apache-2.0
//! The server as folders, for paired devices.
//!
//! A path here begins with [`ROOT`], and each further part is a letter for the kind
//! and an ID of the server. No path in the library begins with a slash. Only the
//! service reads these paths; the player gets titles, kinds and names of copies.

use super::{
    cache::{self, Cache, Label},
    fetch::may_play,
    plain,
};
use crate::audiobookshelf::{Client, Error, Id, MediaType, Target, Track};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

pub(in crate::local_player) const ROOT: &str = "/audiobookshelf";
pub(in crate::local_player) const TITLE: &str = "Audiobookshelf";
/// As many as one folder of the library may show.
const MAX_ROWS: usize = 1_024;
/// Names and titles of one list. A paired device may hold 320 KiB, with more for each.
const MAX_BYTES: usize = 200 * 1024;
/// Name and title together, as for a file.
const MAX_NAME: usize = 255;
const PAGE: u32 = 100;
/// No further page is asked for after this. The last one still needs a part of the time
/// that the service has for all of them.
const LIST_LIMIT: Duration = Duration::from_millis(900);

/// Names that the player and the contract for devices know.
pub(super) type Refusal = &'static str;
const NOT_FOUND: Refusal = "not_found";
pub(super) const BUSY: Refusal = "library_busy";
pub(super) const FAILED: Refusal = "library_io";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::local_player) struct Row {
    pub(in crate::local_player) name: String,
    pub(in crate::local_player) title: String,
    pub(in crate::local_player) directory: bool,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::local_player) struct Rows {
    pub(in crate::local_player) rows: Vec<Row>,
    pub(in crate::local_player) truncated: bool,
    #[serde(skip)]
    seen: HashSet<String>,
    #[serde(skip)]
    bytes: usize,
}

impl Rows {
    fn add_copies(&mut self) {
        self.add('c', "copies", Some("Already copied"), true);
    }

    fn add_files(&mut self, label: &Label) {
        for (id, title) in &label.files {
            if !self.add('t', id, Some(title), false) {
                break;
            }
        }
    }

    /// `false` if there is no room for it. What is there already is left out: a page of
    /// the server can repeat the end of the one before, if something was just added.
    fn add(&mut self, kind: char, id: &str, title: Option<&str>, directory: bool) -> bool {
        let name = format!("{kind}-{id}");
        if self.seen.contains(&name) {
            return true;
        }
        let title = cut(title, MAX_NAME.saturating_sub(name.len()));
        let bytes = self.bytes + name.len() + title.len();
        if self.rows.len() == MAX_ROWS || bytes > MAX_BYTES {
            self.truncated = true;
            return false;
        }
        self.bytes = bytes;
        self.seen.insert(name.clone());
        self.rows.push(Row {
            name,
            title,
            directory,
        });
        true
    }
}

/// One name, as devices accept it: not empty, and with nothing that a file name could
/// not have or that could mislead a reader.
pub(super) fn clean(title: Option<&str>) -> String {
    cut(title, MAX_NAME)
}

fn cut(title: Option<&str>, most: usize) -> String {
    let title = title.unwrap_or_default();
    // A tab or a line break still separates two words.
    let spaced: String = title
        .chars()
        .map(|c| match c {
            '/' => '-',
            '\t' | '\n' | '\r' => ' ',
            c => c,
        })
        .collect();
    let title = plain(&spaced);
    let title = title.trim();
    let title = title[..title.floor_char_boundary(most)].trim_end();
    if title.is_empty() {
        "Untitled".to_owned()
    } else {
        title.to_owned()
    }
}

enum Place {
    Root,
    Books(Id),
    Podcasts(Id),
    Podcast(Id),
    /// With one of its files. Not with its number, which could mean another file once
    /// the server has changed.
    Item(Target, Option<Id>),
    /// Those that are copied already. They need no server.
    Copies,
    /// The name of its folder, and one of its files.
    Copy(String, Option<Id>),
}

fn place(path: &str) -> Option<Place> {
    let rest = path.strip_prefix(ROOT)?;
    if rest.is_empty() {
        return Some(Place::Root);
    }
    let mut parts = Vec::new();
    for part in rest.strip_prefix('/')?.split('/') {
        let (kind, id) = part.split_once('-')?;
        parts.push((kind, Id::new(id).ok()?));
    }
    let kinds: Vec<_> = parts.iter().map(|(kind, _)| *kind).collect();
    let id = |index: usize| parts[index].1.clone();
    Some(match kinds.as_slice() {
        ["c"] => Place::Copies,
        ["c", "x"] if cache::is_name(id(1).as_str()) => {
            Place::Copy(id(1).as_str().to_owned(), None)
        }
        ["c", "x", "t"] if cache::is_name(id(1).as_str()) => {
            Place::Copy(id(1).as_str().to_owned(), Some(id(2)))
        }
        ["b"] => Place::Books(id(0)),
        ["p"] => Place::Podcasts(id(0)),
        ["b", "i"] => Place::Item(Target::book(id(1)), None),
        ["b", "i", "t"] => Place::Item(Target::book(id(1)), Some(id(2))),
        ["p", "i"] => Place::Podcast(id(1)),
        ["p", "i", "e"] => Place::Item(Target::episode(id(1), id(2)), None),
        ["p", "i", "e", "t"] => {
            let target = Target::episode(id(1), id(2));
            Place::Item(target, Some(id(3)))
        }
        _ => return None,
    })
}

/// What to copy for a play, and which file of it.
pub(super) fn target(path: &str) -> Result<(Target, Option<Id>), Refusal> {
    match place(path) {
        Some(Place::Item(target, file)) => Ok((target, file)),
        // As for a folder that has only folders.
        Some(_) => Err("nothing_playable"),
        None => Err(NOT_FOUND),
    }
}

/// The copy that a play means, if it names one.
pub(super) fn copy(path: &str) -> Option<(String, Option<Id>)> {
    match place(path)? {
        Place::Copy(name, file) => Some((name, file)),
        _ => None,
    }
}

/// `None` if the server is needed, or at least asked first.
pub(super) async fn list_copies(cache: &Cache, path: &str) -> Option<Result<Rows, Refusal>> {
    let mut found = Rows::default();
    match place(path)? {
        Place::Copies => {
            for (name, label) in cache.labels().await {
                if !found.add('x', &name, Some(&label.title), true) {
                    break;
                }
            }
        }
        Place::Copy(name, None) => {
            let labels = cache.labels().await;
            let Some((_, label)) = labels.iter().find(|(known, _)| *known == name) else {
                return Some(Err(NOT_FOUND));
            };
            found.add_files(label);
        }
        _ => return None,
    }
    Some(Ok(found))
}

/// What can be shown without the server, if it does not answer.
pub(super) async fn list_without_server(cache: &Cache, path: &str) -> Option<Rows> {
    let labels = cache.labels().await;
    let mut found = Rows::default();
    match place(path)? {
        Place::Root if !labels.is_empty() => found.add_copies(),
        Place::Item(target, None) => {
            let (_, label) = labels.iter().find(|(_, label)| label.is_for(&target))?;
            found.add_files(label);
        }
        _ => return None,
    }
    Some(found)
}

pub(super) fn check(tracks: &[Track]) -> Result<(), Refusal> {
    let playable = |track: &Track| may_play(track.mime_type.as_deref());
    tracks
        .iter()
        .all(playable)
        .then_some(())
        .ok_or("unsupported_type")
}

/// `copies` says whether there are any.
pub(super) async fn list(client: &Client, path: &str, copies: bool) -> Result<Rows, Refusal> {
    let mut found = Rows::default();
    match place(path).ok_or(NOT_FOUND)? {
        Place::Root => {
            let libraries = client.libraries().await.map_err(refusal)?;
            if copies {
                found.add_copies();
            }
            for library in libraries {
                let kind = match library.media_type {
                    MediaType::Book => 'b',
                    MediaType::Podcast => 'p',
                    MediaType::Other => continue,
                };
                found.add(kind, library.id.as_str(), Some(&library.name), true);
            }
        }
        Place::Books(library) | Place::Podcasts(library) => {
            let end = Instant::now() + LIST_LIMIT;
            let mut next = Some(0);
            while let Some(page) = next {
                // Better a part of the list than none.
                if page > 0 && Instant::now() >= end {
                    found.truncated = true;
                    break;
                }
                let items = match client.items(&library, page, PAGE).await {
                    Ok(items) => items,
                    Err(_) if page > 0 => {
                        found.truncated = true;
                        break;
                    }
                    Err(error) => return Err(refusal(error)),
                };
                let mut rows = items.items.iter().filter(|item| !item.unavailable);
                if !rows.all(|item| found.add('i', item.id.as_str(), item.title.as_deref(), true)) {
                    break;
                }
                next = items.next_page;
            }
        }
        Place::Podcast(podcast) => {
            for episode in client.episodes(&podcast).await.map_err(refusal)? {
                if !found.add('e', episode.id.as_str(), episode.title.as_deref(), true) {
                    break;
                }
            }
        }
        // Its files are listed before they are copied, or nobody could play them.
        Place::Item(target, None) => {
            let originals = match client.originals(target).await {
                Ok(originals) => originals,
                // A book that is only text, for example. The folder is empty then.
                Err(Error::Unplayable) => return Ok(found),
                Err(error) => return Err(refusal(error)),
            };
            for track in originals.tracks() {
                let title = track.title.as_deref().map(without_extension);
                if !found.add('t', track.id.as_str(), title, false) {
                    break;
                }
            }
        }
        Place::Item(_, Some(_)) | Place::Copies | Place::Copy(..) => return Err(NOT_FOUND),
    }
    Ok(found)
}

/// The title of a file in a book is its name.
pub(super) fn without_extension(title: &str) -> &str {
    match title.rsplit_once('.') {
        Some((stem, end)) if !stem.is_empty() && (3..=4).contains(&end.len()) => stem,
        _ => title,
    }
}

pub(super) fn refusal(error: Error) -> Refusal {
    match error {
        Error::NotFound | Error::Unsupported | Error::Identifier => NOT_FOUND,
        Error::Unplayable => "nothing_playable",
        Error::Busy | Error::RateLimited => BUSY,
        _ => FAILED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_of_a_server_become_single_names() {
        for (title, expected) in [
            ("Either/Or", "Either-Or"),
            ("a\tb\nc", "a b c"),
            ("a\u{202e}b\u{200f}\u{1b}[2J", "ab[2J"),
            ("  Vol. 2 ", "Vol. 2"),
            ("", "Untitled"),
            (" \n\u{202e} ", "Untitled"),
        ] {
            assert_eq!(clean(Some(title)), expected, "{title:?}");
        }
        let long = clean(Some(&"\u{3042}".repeat(100)));
        assert_eq!(long, "\u{3042}".repeat(85));
        let mut rows = Rows::default();
        assert!(rows.add('i', &"x".repeat(128), Some(&"\u{3042}".repeat(100)), true));
        let row = &rows.rows[0];
        assert!(row.name.len() + row.title.len() <= MAX_NAME);
    }

    /// Two equal ones would get the same identifier, and a device refuses that.
    #[test]
    fn a_list_names_nothing_twice() {
        let mut rows = Rows::default();
        for id in ["1", "2", "2", "3", "1"] {
            assert!(rows.add('i', id, Some("x"), true));
        }
        let names: Vec<_> = rows.rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["i-1", "i-2", "i-3"]);
        assert!(!rows.truncated);
    }

    #[test]
    fn a_list_has_a_limit() {
        let title = "x".repeat(300);
        let mut rows = Rows::default();
        let count = (0..2_000).take_while(|id| rows.add('i', &id.to_string(), Some(&title), true));
        let count = count.count();
        assert!(count < MAX_ROWS && rows.truncated && rows.rows.len() == count);
        let mut rows = Rows::default();
        let count = (0..2_000).take_while(|id| rows.add('i', &id.to_string(), Some("x"), true));
        assert_eq!(count.count(), MAX_ROWS);
    }

    #[test]
    fn only_items_and_their_files_can_be_played() {
        let played = |path: &str| {
            target(&format!("{ROOT}{path}")).map(|(target, file)| {
                let file = file.map(|file| file.as_str().to_owned());
                (target.item_id().as_str().to_owned(), file)
            })
        };
        assert_eq!(played("/b-1/i-2"), Ok(("2".into(), None)));
        assert_eq!(played("/b-1/i-2/t-3"), Ok(("2".into(), Some("3".into()))));
        assert_eq!(
            played("/p-1/i-2/e-4/t-1"),
            Ok(("2".into(), Some("1".into())))
        );
        for path in ["", "/b-1", "/p-1", "/p-1/i-2", "/c-copies"] {
            assert_eq!(played(path), Err("nothing_playable"), "{path}");
        }
        for path in [
            "/",
            "/i-2",
            "/b-1/i-2/t-",
            "/b-1/i-..",
            "/b-1/e-2",
            "x",
            "/b-1//i-2",
        ] {
            assert_eq!(played(path), Err(NOT_FOUND), "{path}");
        }
    }

    #[test]
    fn a_copy_is_named_only_by_its_folder() {
        let name = "0a".repeat(16);
        let copied = |path: &str| copy(&format!("{ROOT}{path}"));
        assert!(copied(&format!("/c-copies/x-{name}")) == Some((name.clone(), None)));
        let file = Some(Id::new("11").unwrap());
        assert!(copied(&format!("/c-copies/x-{name}/t-11")) == Some((name.clone(), file)));
        for path in ["/c-copies", "/c-copies/x-..", "/c-copies/x-0A", "/b-1/i-2"] {
            assert!(copied(path).is_none(), "{path}");
        }
    }
}
