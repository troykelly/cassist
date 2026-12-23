// SPDX-License-Identifier: Apache-2.0
//! The server as folders, for paired devices.
//!
//! A path here begins with [`ROOT`], and each further part is a letter for the kind
//! and an ID of the server. No path in the library begins with a slash. Only the
//! service reads these paths; the player gets titles, kinds and names of copies.

use super::{fetch::may_play, plain};
use crate::audiobookshelf::{Client, Error, Id, MediaType, Target, Track};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

pub(in crate::local_player) const ROOT: &str = "/audiobookshelf";
pub(in crate::local_player) const TITLE: &str = "Audiobookshelf";
/// As many as one folder of the library may show.
const MAX_ROWS: usize = 1_024;
/// Names and titles of one list. A paired device may hold 320 KiB, with more for each.
const MAX_BYTES: usize = 200 * 1024;
/// Name and title together, as for a file.
const MAX_NAME: usize = 255;
const PAGE: u32 = 100;
/// For all pages of one list. A device waits for 5 seconds at most.
const LIST_LIMIT: Duration = Duration::from_secs(2);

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
}

impl Rows {
    /// `false` if there is no room for it.
    fn add(&mut self, kind: char, id: &str, title: Option<&str>, directory: bool) -> bool {
        let name = format!("{kind}-{id}");
        let title = clean(
            title.unwrap_or_default(),
            MAX_NAME.saturating_sub(name.len()),
        );
        let bytes: usize = self
            .rows
            .iter()
            .map(|row| row.name.len() + row.title.len())
            .sum();
        if self.rows.len() == MAX_ROWS || bytes + name.len() + title.len() > MAX_BYTES {
            self.truncated = true;
            return false;
        }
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
fn clean(title: &str, most: usize) -> String {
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
    /// With the number of one file, from 1.
    Item(Target, Option<usize>),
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
    let number = |id: &Id| id.as_str().parse().ok().filter(|number| *number > 0);
    let kinds: Vec<_> = parts.iter().map(|(kind, _)| *kind).collect();
    let id = |index: usize| parts[index].1.clone();
    Some(match kinds.as_slice() {
        ["b"] => Place::Books(id(0)),
        ["p"] => Place::Podcasts(id(0)),
        ["b", "i"] => Place::Item(Target::book(id(1)), None),
        ["b", "i", "t"] => Place::Item(Target::book(id(1)), Some(number(&parts[2].1)?)),
        ["p", "i"] => Place::Podcast(id(1)),
        ["p", "i", "e"] => Place::Item(Target::episode(id(1), id(2)), None),
        ["p", "i", "e", "t"] => {
            let target = Target::episode(id(1), id(2));
            Place::Item(target, Some(number(&parts[3].1)?))
        }
        _ => return None,
    })
}

/// What to copy for a play, and which file of it, from 1.
pub(super) fn target(path: &str) -> Result<(Target, Option<usize>), Refusal> {
    match place(path) {
        Some(Place::Item(target, number)) => Ok((target, number)),
        // As for a folder that has only folders.
        Some(_) => Err("nothing_playable"),
        None => Err(NOT_FOUND),
    }
}

pub(super) fn check(tracks: &[Track]) -> Result<(), Refusal> {
    let playable = |track: &Track| may_play(track.mime_type.as_deref());
    tracks
        .iter()
        .all(playable)
        .then_some(())
        .ok_or("unsupported_type")
}

pub(super) async fn list(client: &Client, path: &str) -> Result<Rows, Refusal> {
    let mut found = Rows::default();
    match place(path).ok_or(NOT_FOUND)? {
        Place::Root => {
            for library in client.libraries().await.map_err(refusal)? {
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
                let items = client.items(&library, page, PAGE).await.map_err(refusal)?;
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
            let originals = client.originals(target).await.map_err(refusal)?;
            for (index, track) in originals.tracks().iter().enumerate() {
                let title = track.title.as_deref().map(without_extension);
                if !found.add('t', &(index + 1).to_string(), title, false) {
                    break;
                }
            }
        }
        Place::Item(_, Some(_)) => return Err(NOT_FOUND),
    }
    Ok(found)
}

/// The title of a file in a book is its name.
fn without_extension(title: &str) -> &str {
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
            assert_eq!(clean(title, MAX_NAME), expected, "{title:?}");
        }
        let long = clean(&"\u{3042}".repeat(100), MAX_NAME);
        assert_eq!(long, "\u{3042}".repeat(85));
        let mut rows = Rows::default();
        assert!(rows.add('i', &"x".repeat(128), Some(&"\u{3042}".repeat(100)), true));
        let row = &rows.rows[0];
        assert!(row.name.len() + row.title.len() <= MAX_NAME);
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
            target(&format!("{ROOT}{path}"))
                .map(|(target, number)| (target.item_id().as_str().to_owned(), number))
        };
        assert_eq!(played("/b-1/i-2"), Ok(("2".into(), None)));
        assert_eq!(played("/b-1/i-2/t-3"), Ok(("2".into(), Some(3))));
        assert_eq!(played("/p-1/i-2/e-4/t-1"), Ok(("2".into(), Some(1))));
        for path in ["", "/b-1", "/p-1", "/p-1/i-2"] {
            assert_eq!(played(path), Err("nothing_playable"), "{path}");
        }
        for path in [
            "/",
            "/i-2",
            "/b-1/i-2/t-0",
            "/b-1/i-..",
            "/b-1/e-2",
            "x",
            "/b-1//i-2",
        ] {
            assert_eq!(played(path), Err(NOT_FOUND), "{path}");
        }
    }
}
