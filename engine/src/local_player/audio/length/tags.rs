// SPDX-License-Identifier: Apache-2.0
//! Title, artist and album as the file itself names them. The same limits apply as for the
//! length: a few reads, and nothing is believed without a check.

use super::{Atom, Format, Input};
use std::fs::File;

/// Longest value, in bytes of UTF-8. The rest is cut off.
const MAX_VALUE: usize = 255;
/// Most that is read of one value: it can be longer in the file than what is kept.
const MAX_FIELD: u64 = 4 * 1024;
/// Most that is read of a block that must be read whole.
const MAX_BLOCK: u64 = 256 * 1024;

/// Untrusted text for display. Without control and text-direction characters, and never
/// empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tags {
    pub(crate) title: Option<String>,
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
}

#[derive(Clone, Copy)]
enum Name {
    Title,
    Artist,
    Album,
}

/// What was found before anything broke off.
pub(in crate::local_player::audio) fn read(file: &File, format: Format) -> Tags {
    let mut tags = Tags::NONE;
    if let Some(mut input) = Input::new(file) {
        let _ = match format {
            Format::Flac => input.vorbis(&mut tags),
            Format::Mp3 | Format::Aac => input.id3(0, &mut tags),
            Format::Mp4 => input.item_list(&mut tags),
            Format::Wav => input.info(&mut tags),
        };
    }
    tags
}

impl Tags {
    pub(in crate::local_player) const NONE: Self = Self {
        title: None,
        artist: None,
        album: None,
    };

    /// The first usable value of a name counts.
    fn put(&mut self, name: Name, text: &str) {
        let place = match name {
            Name::Title => &mut self.title,
            Name::Artist => &mut self.artist,
            Name::Album => &mut self.album,
        };
        if place.is_none() {
            *place = usable(text);
        }
    }
}

/// What a music server says of the item that a file belongs to. Untrusted, too.
#[derive(Clone)]
pub(in crate::local_player) struct Origin {
    pub(in crate::local_player) title: String,
    /// Of a podcast. Otherwise it is a book.
    pub(in crate::local_player) is_episode: bool,
    /// The name of the file, unless it is the only one.
    pub(in crate::local_player) part: Option<String>,
}

impl Origin {
    /// Many clients show nothing but the title, so that of a book has to be in there.
    pub(in crate::local_player::audio) fn complete(&self, mut tags: Tags) -> Tags {
        const BETWEEN: &str = ": ";
        const CUT: &str = "\u{2026}";
        let Some(book) = usable(&self.title) else {
            return tags;
        };
        if self.is_episode {
            tags.title = Some(book);
            return tags;
        }
        let part = self.part.as_deref();
        // Many books have their own title in every file, which tells none apart.
        let own = tags.title.take().filter(|title| *title != book);
        let part = part.and_then(|name| own.or_else(|| usable(name)));
        let names_it = |part: &str| {
            let rest = part.strip_prefix(book.as_str());
            rest.is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
        };
        tags.title = Some(match part {
            None => book.clone(),
            Some(part) if names_it(&part) => part,
            Some(part) => {
                let room = MAX_VALUE.saturating_sub(BETWEEN.len() + part.len());
                if book.len() <= room {
                    format!("{book}{BETWEEN}{part}")
                } else {
                    let start = &book[..book.floor_char_boundary(room.saturating_sub(CUT.len()))];
                    match start.trim_end() {
                        "" => part,
                        start => format!("{start}{CUT}{BETWEEN}{part}"),
                    }
                }
            }
        });
        tags.album = Some(book);
        tags
    }
}

fn usable(text: &str) -> Option<String> {
    let hidden = |character: char| {
        character.is_control()
            || matches!(character, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}')
    };
    let mut kept = String::new();
    for character in text.trim().chars().filter(|character| !hidden(*character)) {
        if kept.len() + character.len_utf8() > MAX_VALUE {
            break;
        }
        kept.push(character);
    }
    let kept = kept.trim();
    (!kept.is_empty()).then(|| kept.to_owned())
}

fn latin(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| char::from(*byte)).collect()
}

/// For fields that state no encoding.
fn utf8_or_latin(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|byte| *byte == 0);
    let bytes = &bytes[..end.unwrap_or(bytes.len())];
    std::str::from_utf8(bytes).map_or_else(|_| latin(bytes), str::to_owned)
}

/// The first of the values in a text frame of ID3v2.
fn id3_text(content: &[u8]) -> Option<String> {
    let (encoding, bytes) = content.split_first()?;
    let wide = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let (units, _) = bytes.as_chunks::<2>();
        let units = units.iter().map(|raw| unit(*raw));
        let first: Vec<u16> = units.take_while(|unit| *unit != 0).collect();
        String::from_utf16_lossy(&first)
    };
    let end = bytes.iter().position(|byte| *byte == 0);
    let narrow = &bytes[..end.unwrap_or(bytes.len())];
    Some(match (encoding, bytes) {
        (0, _) => latin(narrow),
        (1, [0xff, 0xfe, bytes @ ..]) => wide(bytes, u16::from_le_bytes),
        (1, [0xfe, 0xff, bytes @ ..]) | (2, bytes) => wide(bytes, u16::from_be_bytes),
        (3, _) => String::from_utf8_lossy(narrow).into_owned(),
        _ => return None,
    })
}

/// Undoes the zero that was put after each 0xff.
fn synchronised(bytes: &[u8]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(bytes.len());
    let mut after = false;
    for byte in bytes {
        if !(after && *byte == 0) {
            plain.push(*byte);
        }
        after = *byte == 0xff;
    }
    plain
}

/// The next field of a comment block, with its length before it.
fn field<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (size, after) = rest.split_first_chunk::<4>()?;
    let size = usize::try_from(u32::from_le_bytes(*size)).ok()?;
    let (field, after) = after.split_at_checked(size)?;
    *rest = after;
    Some(field)
}

fn seven_bits(bytes: [u8; 4]) -> u64 {
    let bytes = bytes.into_iter().map(|byte| u64::from(byte & 0x7f));
    bytes.fold(0, |size, byte| (size << 7) | byte)
}

/// Reads `length` bytes at an offset, or as many as there are up to its own limit.
type Read<'a> = dyn FnMut(u64, u64) -> Option<Vec<u8>> + 'a;

/// The frames of an ID3v2 tag that begin at `at`.
fn frames(read: &mut Read<'_>, mut at: u64, end: u64, major: u8, all: bool, tags: &mut Tags) {
    let header = if major == 2 { 6 } else { 10 };
    while at + header < end {
        let Some(head) = read(at, header).filter(|head| head.len() as u64 == header) else {
            return;
        };
        let (size, flags) = match (major, head.as_slice()) {
            (2, [_, _, _, a, b, c]) => (u64::from(u32::from_be_bytes([0, *a, *b, *c])), 0),
            (4, [_, _, _, _, a, b, c, d, _, flags]) => (seven_bits([*a, *b, *c, *d]), *flags),
            (_, [_, _, _, _, a, b, c, d, _, flags]) => {
                (u64::from(u32::from_be_bytes([*a, *b, *c, *d])), *flags)
            }
            _ => return,
        };
        let start = at + header;
        // Padding, or damage.
        if head[0] == 0 || size == 0 || start + size > end {
            return;
        }
        at = start + size;
        let name = match &head[..if major == 2 { 3 } else { 4 }] {
            b"TIT2" | b"TT2" => Name::Title,
            b"TPE1" | b"TP1" => Name::Artist,
            b"TALB" | b"TAL" => Name::Album,
            _ => continue,
        };
        let Some(mut content) = read(start, size.min(MAX_FIELD)) else {
            return;
        };
        if major == 4 {
            // Compressed or encrypted.
            if flags & 0x0c != 0 {
                continue;
            }
            // Its group, and its length once more.
            let extra = usize::from(flags & 0x40 != 0) + if flags & 1 == 0 { 0 } else { 4 };
            content.drain(..extra.min(content.len()));
            if all || flags & 2 != 0 {
                content = synchronised(&content);
            }
        } else if flags != 0 {
            continue;
        }
        if let Some(text) = id3_text(&content) {
            tags.put(name, &text);
        }
    }
}

impl Input<'_> {
    fn bytes(&mut self, at: u64, length: u64) -> Option<Vec<u8>> {
        let there = self.size.checked_sub(at)?;
        let mut bytes = vec![0; usize::try_from(length.min(there)).ok()?];
        self.read_into(&mut bytes, at)?;
        Some(bytes)
    }

    /// A tag of ID3v2 that begins at `start`.
    fn id3(&mut self, start: u64, tags: &mut Tags) -> Option<()> {
        let [i, d, three, major, _, flags, size @ ..]: [u8; 10] = self.read(start)?;
        if [i, d, three] != *b"ID3" || !matches!(major, 2..=4) || (major == 2 && flags & 0x40 != 0)
        {
            return None;
        }
        let (first, size) = (start + 10, seven_bits(size));
        let whole = flags & 0x80 != 0;
        // Before version 4, this shifts everything in the tag.
        if whole && major < 4 {
            let plain = synchronised(&self.bytes(first, size.min(MAX_BLOCK))?);
            let length = plain.len() as u64;
            let mut read = |at: u64, wanted: u64| {
                let end = at.checked_add(wanted)?.min(length);
                let range = usize::try_from(at).ok()?..usize::try_from(end).ok()?;
                plain.get(range).map(<[u8]>::to_vec)
            };
            let begin = extended(&mut read, 0, major, flags)?;
            frames(&mut read, begin, length, major, false, tags);
            return Some(());
        }
        let end = (first + size).min(self.size);
        let mut read = |at: u64, wanted: u64| self.bytes(at, wanted);
        let begin = extended(&mut read, first, major, flags)?;
        frames(&mut read, begin, end, major, whole, tags);
        Some(())
    }

    /// The comments of a FLAC file.
    fn vorbis(&mut self, tags: &mut Tags) -> Option<()> {
        let mut at = self.after_tags()?;
        if self.read(at)? != *b"fLaC" {
            return None;
        }
        at += 4;
        let block = loop {
            let [kind, a, b, c]: [u8; 4] = self.read(at)?;
            let size = u64::from(u32::from_be_bytes([0, a, b, c]));
            if kind & 0x7f == 4 {
                break self.bytes(at + 4, size.min(MAX_BLOCK))?;
            }
            if kind & 0x80 != 0 {
                return None;
            }
            at += 4 + size;
        };
        let mut rest = block.as_slice();
        // The encoder's name. What follows is the number of comments.
        field(&mut rest)?;
        rest = rest.get(4..)?;
        while let Some(field) = field(&mut rest) {
            let field = &field[..field.len().min(MAX_FIELD as usize)];
            let text = String::from_utf8_lossy(field);
            let Some((name, value)) = text.split_once('=') else {
                continue;
            };
            let name = match name.to_ascii_uppercase().as_str() {
                "TITLE" => Name::Title,
                "ARTIST" => Name::Artist,
                "ALBUM" => Name::Album,
                _ => continue,
            };
            tags.put(name, value);
        }
        Some(())
    }

    fn inside(&mut self, mut at: u64, end: u64, kind: [u8; 4]) -> Option<Atom> {
        while at < end {
            let atom = self.atom(at, end)?;
            if atom.kind == kind {
                return Some(atom);
            }
            at = atom.end;
        }
        None
    }

    /// The list that iTunes began, and that every program for MP4 writes now.
    fn item_list(&mut self, tags: &mut Tags) -> Option<()> {
        let movie = self.inside(0, self.size, *b"moov")?;
        let user = self.inside(movie.start, movie.end, *b"udta")?;
        let meta = self.inside(user.start, user.end, *b"meta")?;
        // After its version and flags.
        let list = self.inside(meta.start + 4, meta.end, *b"ilst")?;
        let mut at = list.start;
        while at < list.end {
            let item = self.atom(at, list.end)?;
            at = item.end;
            let name = match &item.kind {
                b"\xa9nam" => Name::Title,
                b"\xa9ART" => Name::Artist,
                b"\xa9alb" => Name::Album,
                _ => continue,
            };
            let Some(data) = self.inside(item.start, item.end, *b"data") else {
                continue;
            };
            let length = data.end - data.start;
            // UTF-8 has the number 1. Then the language.
            if length <= 8 || self.read(data.start)? != [0, 0, 0, 1] {
                continue;
            }
            let text = self.bytes(data.start + 8, (length - 8).min(MAX_FIELD))?;
            tags.put(name, &String::from_utf8_lossy(&text));
        }
        Some(())
    }

    fn info(&mut self, tags: &mut Tags) -> Option<()> {
        let head: [u8; 12] = self.read(0)?;
        if !head.starts_with(b"RIFF") || !head.ends_with(b"WAVE") {
            return None;
        }
        let mut at = 12;
        loop {
            let [a, b, c, d, size @ ..]: [u8; 8] = self.read(at)?;
            let size = u64::from(u32::from_le_bytes(size));
            let start = at + 8;
            match &[a, b, c, d] {
                b"LIST" if self.read(start) == Some(*b"INFO") => {
                    self.info_fields(start + 4, start + size, tags)?;
                }
                b"id3 " | b"ID3 " => {
                    let _ = self.id3(start, tags);
                }
                _ => {}
            }
            at = start + size + (size & 1);
        }
    }

    fn info_fields(&mut self, mut at: u64, end: u64, tags: &mut Tags) -> Option<()> {
        while at + 8 <= end {
            let [a, b, c, d, size @ ..]: [u8; 8] = self.read(at)?;
            let size = u64::from(u32::from_le_bytes(size));
            let name = match &[a, b, c, d] {
                b"INAM" => Some(Name::Title),
                b"IART" => Some(Name::Artist),
                b"IPRD" => Some(Name::Album),
                _ => None,
            };
            if let Some(name) = name {
                let text = self.bytes(at + 8, size.min(MAX_FIELD))?;
                tags.put(name, &utf8_or_latin(&text));
            }
            at += 8 + size + (size & 1);
        }
        Some(())
    }
}

/// Where the frames begin, after an extended header.
fn extended(read: &mut Read<'_>, first: u64, major: u8, flags: u8) -> Option<u64> {
    if major == 2 || flags & 0x40 == 0 {
        return Some(first);
    }
    let size: [u8; 4] = read(first, 4)?.try_into().ok()?;
    Some(if major == 4 {
        first + seven_bits(size)
    } else {
        first + 4 + u64::from(u32::from_be_bytes(size))
    })
}

#[cfg(test)]
mod tests;
