// SPDX-License-Identifier: Apache-2.0
//! Copies the files of one book or episode into a new folder.
//!
//! Everything goes into a folder with another name first. The folder gets its own
//! name only once all of it is there and on the disk.

use super::{explain, plain, removal, Problem};
use crate::{
    audiobookshelf::{Client, Error, Originals, Target},
    local_player::{library::MAX_NAME, owner::is_plain},
    url_source::{self, Limits, MAX_READ_BYTES},
};
use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// For all files of one item.
const MAX_BYTES: u64 = 32 << 30;
/// To connect, and for each further piece.
const WAIT: Duration = Duration::from_secs(30);
/// Enough of a file to see what it is.
const HEAD: usize = 12;
/// Leaves room for the number and the extension.
const MAX_TITLE: usize = 200;

const EXISTS: Problem = "The folder after --into exists already. Name a new one.";
const BAD_NAME: Problem = "The player could not show a folder with this name. Choose another.";
const NO_FOLDER: Problem = "\
The new folder cannot be made. The folder around it must exist, and you must be
allowed to write there.";
pub(super) const DISK: Problem = "The files could not be written. Nothing was kept.";
pub(super) const FULL: Problem = "The disk is full. Nothing was kept.";
pub(super) const TYPE: Problem = "\
At least one file is of a type that the player cannot play. It plays FLAC, MP3,
M4A, M4B, AAC and WAV. Nothing was kept.";
pub(super) const TOO_LARGE: Problem = "This is larger than 32 GiB. Nothing was kept.";
const NOT_SENT: Problem = "\
The server did not send a file. The user of this API key may not be allowed to
have it. Nothing was kept.";
const BROKEN: Problem = "\
The connection broke, or the server was too slow. Nothing was kept. Run this again.";

/// Removed again when this is dropped, unless it got its final name.
struct Staging(Option<PathBuf>);

/// Not a name that the player could play.
pub(in crate::local_player) const LABEL: &str = ".cassist-label.json";
pub(super) const INCOMPLETE: &str = ".cassist-incomplete-";

/// For a folder that is not a copy yet, or none any more.
pub(super) fn incomplete_name() -> Option<String> {
    let mut random = [0; 8];
    getrandom::fill(&mut random).ok()?;
    Some(format!("{INCOMPLETE}{:016x}", u64::from_ne_bytes(random)))
}

impl Staging {
    fn new(parent: &Path) -> Result<Self, Problem> {
        let path = parent.join(incomplete_name().ok_or(NO_FOLDER)?);
        std::fs::create_dir(&path).map_err(|_| NO_FOLDER)?;
        Ok(Self(Some(path)))
    }

    fn path(&self) -> &Path {
        self.0.as_deref().expect("only taken by `finish`")
    }

    fn finish(mut self, folder: &Path, parent: &Path) -> Result<(), Problem> {
        let sync = |path: &Path| File::open(path).and_then(|folder| folder.sync_all());
        sync(self.path()).map_err(disk)?;
        // Replaces nothing but an empty folder.
        std::fs::rename(self.path(), folder).map_err(|_| EXISTS)?;
        self.0 = None;
        // It is complete either way.
        let _ = sync(parent);
        Ok(())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let Some(path) = &self.0 else { return };
        let name = path.file_name().and_then(|name| name.to_str());
        if let Some((parent, name)) = path.parent().zip(name) {
            removal::remove(parent, name);
        }
    }
}

/// Returns the number of files.
pub(super) async fn fetch(
    client: &Client,
    target: Target,
    folder: &Path,
) -> Result<usize, Problem> {
    let name = folder.file_name().and_then(|name| name.to_str());
    if !name.is_some_and(|name| name.len() <= MAX_NAME && is_plain(name)) {
        return Err(BAD_NAME);
    }
    if folder.symlink_metadata().is_ok() {
        return Err(EXISTS);
    }
    let parent = match folder.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let originals = client.originals(target).await.map_err(explain)?;
    copy(&originals, folder, parent, None, async |_| Ok(())).await
}

/// `room` is asked before each piece is written. A `label` is for the cache alone, and
/// the player leaves it out.
pub(super) async fn copy(
    originals: &Originals<'_>,
    folder: &Path,
    parent: &Path,
    label: Option<&[u8]>,
    mut room: impl AsyncFnMut(u64) -> Result<(), Problem>,
) -> Result<usize, Problem> {
    let tracks = originals.tracks();
    // Before anything is copied, as far as the server tells.
    if !tracks
        .iter()
        .all(|track| may_play(track.mime_type.as_deref()))
    {
        return Err(TYPE);
    }
    let staging = Staging::new(parent)?;
    let mut left = MAX_BYTES;
    let mut block = vec![0; MAX_READ_BYTES];
    for (index, track) in tracks.iter().enumerate() {
        if left == 0 {
            return Err(TOO_LARGE);
        }
        let limits = Limits {
            open: WAIT,
            read: WAIT,
            body_bytes: left,
        };
        let source = originals.source(index, limits).map_err(explain)?;
        let mut stream = source.open().await.map_err(transfer)?;
        let mut filled = 0;
        while filled < HEAD {
            match stream.read(&mut block[filled..]).await.map_err(transfer)? {
                0 => break,
                count => filled += count,
            }
        }
        let extension = extension(&block[..filled], track.mime_type.as_deref()).ok_or(TYPE)?;
        let name = file_name(index, tracks.len(), track.title.as_deref(), extension);
        let mut file = File::create_new(staging.path().join(name)).map_err(disk)?;
        while filled > 0 {
            room(filled as u64).await?;
            file.write_all(&block[..filled]).map_err(disk)?;
            left = left.saturating_sub(filled as u64);
            filled = stream.read(&mut block).await.map_err(transfer)?;
        }
        // Can take long, and others are served meanwhile.
        on_disk(move || file.sync_all()).await?.map_err(disk)?;
    }
    if let Some(label) = label {
        let mut file = File::create_new(staging.path().join(LABEL)).map_err(disk)?;
        file.write_all(label).map_err(disk)?;
        file.sync_all().map_err(disk)?;
    }
    staging.finish(folder, parent)?;
    Ok(tracks.len())
}

/// Work that can take long, on a thread of its own. Giving up the wait does not end it.
pub(super) async fn on_disk<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Problem> {
    tokio::task::spawn_blocking(work).await.map_err(|_| DISK)
}

fn disk(error: io::Error) -> Problem {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => FULL,
        _ => DISK,
    }
}

fn transfer(error: url_source::Error) -> Problem {
    match error {
        url_source::Error::BodyLimit => TOO_LARGE,
        url_source::Error::RedirectLimit => explain(Error::Redirect),
        url_source::Error::Transport | url_source::Error::Timeout => BROKEN,
        _ => NOT_SENT,
    }
}

/// Whether the type that the server names leaves a chance. It calls every file that
/// it does not know `audio/mpeg`, WAV among them.
pub(super) fn may_play(mime: Option<&str>) -> bool {
    mime.is_none_or(|mime| {
        matches!(
            mime,
            "audio/mpeg" | "audio/mp4" | "audio/aac" | "audio/flac" | "audio/wav" | "audio/x-wav"
        )
    })
}

/// By what is in the file. Tags at the start hide that, and then the server's word
/// counts. A page of a login service, for example, is none of these.
fn extension(head: &[u8], mime: Option<&str>) -> Option<&'static str> {
    match head {
        [b'f', b'L', b'a', b'C', ..] => Some("flac"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => Some("wav"),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some("m4a"),
        [b'I', b'D', b'3', ..] => match mime {
            Some("audio/aac") => Some("aac"),
            Some("audio/flac") => Some("flac"),
            _ => Some("mp3"),
        },
        // Both begin with the same bits. The layer tells them apart: raw AAC has
        // none, and MP3 is the third.
        [0xff, second, ..] if second & 0xf6 == 0xf0 => Some("aac"),
        [0xff, second, ..] if second & 0xe6 == 0xe2 => Some("mp3"),
        _ => None,
    }
}

/// Sorts in the player as the server has it. The title is any text.
fn file_name(index: usize, count: usize, title: Option<&str>, extension: &str) -> String {
    let title = plain(title.unwrap_or_default()).replace(['/', '\\'], "_");
    let title = match title.rsplit_once('.') {
        // The title of a file in a book is its name.
        Some((stem, end))
            if ["flac", "mp3", "m4a", "m4b", "mp4", "aac", "wav"]
                .contains(&end.to_ascii_lowercase().as_str()) =>
        {
            stem
        }
        _ => title.as_str(),
    };
    let title = title[..title.floor_char_boundary(MAX_TITLE)].trim();
    let width = count.to_string().len();
    let number = index + 1;
    if title.is_empty() {
        format!("{number:0width$}.{extension}")
    } else {
        format!("{number:0width$} {title}.{extension}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_known_by_its_content() {
        const MPEG: Option<&str> = Some("audio/mpeg");
        let cases: [(&[u8], Option<&str>, Option<&str>); 14] = [
            (b"fLaC\0\0\0\x22\0\0\0\0", MPEG, Some("flac")),
            (b"RIFF\0\0\0\0WAVE", MPEG, Some("wav")),
            (b"RIFF\0\0\0\0AVI ", MPEG, None),
            (b"\0\0\0\x20ftypM4B ", Some("audio/mp4"), Some("m4a")),
            (b"ID3\x04\0\0\0\0\0\0\0\0", MPEG, Some("mp3")),
            (b"ID3\x04\0\0\0\0\0\0\0\0", Some("audio/aac"), Some("aac")),
            (b"ID3\x04\0\0\0\0\0\0\0\0", None, Some("mp3")),
            (b"\xff\xfb\x90\x64", MPEG, Some("mp3")),
            (b"\xff\xe3\x90\x64", MPEG, Some("mp3")),
            (b"\xff\xf1\x50\x80", MPEG, Some("aac")),
            (b"\xff\xf9\x50\x80", MPEG, Some("aac")),
            // MPEG layer II.
            (b"\xff\xfd\x90\x64", MPEG, None),
            (b"<!DOCTYPE html>", MPEG, None),
            (b"", MPEG, None),
        ];
        for (head, mime, expected) in cases {
            assert_eq!(extension(head, mime), expected, "{head:?} {mime:?}");
        }
        assert!(may_play(None) && may_play(MPEG));
        assert!(!may_play(Some("audio/ogg")));
    }

    #[test]
    fn names_are_safe_and_in_order() {
        let name = |index, count, title| file_name(index, count, title, "mp3");
        assert_eq!(name(0, 1, Some("One.MP3")), "1 One.mp3");
        assert_eq!(name(8, 120, Some("Vol. 2")), "009 Vol. 2.mp3");
        assert_eq!(name(0, 1, None), "1.mp3");
        assert_eq!(name(0, 1, Some("..")), "1 ...mp3");
        assert_eq!(name(0, 1, Some("../../etc")), "1 .._.._etc.mp3");
        assert_eq!(name(0, 1, Some("a\n\u{202e}b\u{1b}[2J")), "1 ab[2J.mp3");
        let long = name(4095, 4096, Some(&"\u{66f2}".repeat(1000)));
        assert!(long.len() <= MAX_NAME && long.ends_with(".mp3"), "{long}");
    }
}
