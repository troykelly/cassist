// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::local_player::Scratch;

fn found(format: Format, bytes: &[u8]) -> Tags {
    let scratch = Scratch::new();
    let path = scratch.0.join("file");
    std::fs::write(&path, bytes).unwrap();
    read(&File::open(path).unwrap(), format)
}

fn tags(title: &str, artist: &str, album: &str) -> Tags {
    let value = |text: &str| (!text.is_empty()).then(|| text.to_owned());
    Tags {
        title: value(title),
        artist: value(artist),
        album: value(album),
    }
}

/// Every shorter file is handled, and never names anything else.
fn assert_cuts(format: Format, bytes: &[u8], expected: &Tags) {
    assert_eq!(&found(format, bytes), expected);
    let same = |found: &Option<String>, expected: &Option<String>| match (found, expected) {
        (Some(found), Some(expected)) => expected.starts_with(found.trim_end_matches('\u{fffd}')),
        (found, _) => found.is_none(),
    };
    for end in 0..bytes.len() {
        let cut = found(format, &bytes[..end]);
        assert!(same(&cut.title, &expected.title), "{end}: {cut:?}");
        assert!(same(&cut.artist, &expected.artist), "{end}: {cut:?}");
        assert!(same(&cut.album, &expected.album), "{end}: {cut:?}");
    }
}

fn seven(size: usize) -> [u8; 4] {
    [21, 14, 7, 0].map(|shift| (size >> shift & 0x7f) as u8)
}

fn id3(major: u8, flags: u8, frames: &[u8]) -> Vec<u8> {
    [
        &b"ID3"[..],
        &[major, 0, flags],
        &seven(frames.len()),
        frames,
    ]
    .concat()
}

fn frame(major: u8, name: &str, content: &[u8]) -> Vec<u8> {
    let size = content.len() as u32;
    match major {
        2 => [name.as_bytes(), &size.to_be_bytes()[1..], content].concat(),
        3 => [name.as_bytes(), &size.to_be_bytes(), &[0, 0], content].concat(),
        _ => [name.as_bytes(), &seven(content.len()), &[0, 0], content].concat(),
    }
}

fn wide(text: &str) -> Vec<u8> {
    let units = text.encode_utf16().flat_map(u16::to_le_bytes);
    [1, 0xff, 0xfe].into_iter().chain(units).collect()
}

#[test]
fn mp3_names_are_read_in_every_version_and_encoding() {
    let expected = tags("Lied \u{fc}ber \u{5d0}", "K\u{fc}nstler", "Album");
    let four = id3(
        4,
        0,
        &[
            frame(4, "TXXX", &[0; 300]),
            frame(4, "TIT2", "\u{3}Lied \u{fc}ber \u{5d0}".as_bytes()),
            frame(4, "TPE1", b"\0K\xfcnstler\0Another"),
            frame(4, "TALB", b"\x02\0A\0l\0b\0u\0m"),
            vec![0; 40],
        ]
        .concat(),
    );
    assert_cuts(Format::Mp3, &four, &expected);
    assert_eq!(found(Format::Aac, &four), expected);
    let three = id3(
        3,
        0,
        &[
            frame(3, "TIT2", &wide("Lied \u{fc}ber \u{5d0}\0more")),
            frame(3, "TPE1", b"\0K\xfcnstler"),
            frame(3, "TALB", b"\0Album"),
        ]
        .concat(),
    );
    assert_cuts(Format::Mp3, &three, &expected);
    // As old programs shift it: a zero after each 0xff, over the whole tag.
    let mut shifted = Vec::new();
    for byte in &three[10..] {
        shifted.push(*byte);
        if *byte == 0xff {
            shifted.push(0);
        }
    }
    assert_eq!(found(Format::Mp3, &id3(3, 0x80, &shifted)), expected);
    let extended = [&[0, 0, 0, 6, 0, 0, 0, 0, 0, 0][..], &three[10..]].concat();
    assert_eq!(found(Format::Mp3, &id3(3, 0x40, &extended)), expected);
    let two = [frame(2, "TT2", b"\0Song"), frame(2, "TP1", b"\0Band")].concat();
    assert_eq!(
        found(Format::Mp3, &id3(2, 0, &two)),
        tags("Song", "Band", "")
    );
    assert_eq!(found(Format::Mp3, b"\xff\xfb\x90\0no tag"), Tags::NONE);
}

#[test]
fn a_frame_larger_than_its_tag_ends_the_search() {
    let mut frames = [frame(3, "TIT2", b"\0Good"), frame(3, "TPE1", b"\0Bad")].concat();
    let at = frames.len() - 10;
    frames[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(
        found(Format::Mp3, &id3(3, 0, &frames)),
        tags("Good", "", "")
    );
}

fn field(text: &[u8]) -> Vec<u8> {
    [&(text.len() as u32).to_le_bytes(), text].concat()
}

#[test]
fn flac_names_are_read() {
    let comments = [
        field(b"an encoder"),
        4_u32.to_le_bytes().to_vec(),
        field(b"no name"),
        field("title=Lied \u{fc}ber".as_bytes()),
        field(b"ARTIST=First"),
        field(b"Artist=Second"),
        field(b"ALBUM=  "),
    ]
    .concat();
    let size = (comments.len() as u32).to_be_bytes();
    let flac = [
        &b"fLaC\0\0\0\x22"[..],
        &[0; 34],
        &[0x84],
        &size[1..],
        &comments,
    ]
    .concat();
    assert_eq!(
        found(Format::Flac, &flac),
        tags("Lied \u{fc}ber", "First", "")
    );
    for end in 0..flac.len() {
        found(Format::Flac, &flac[..end]);
    }
    // A picture alone, and no comments after it.
    assert_eq!(found(Format::Flac, b"fLaC\x86\0\0\x01x"), Tags::NONE);
}

fn atom(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
    let size = content.len() as u32 + 8;
    [&size.to_be_bytes()[..], kind, content].concat()
}

#[test]
fn mp4_names_are_read() {
    let item = |kind: &[u8; 4], sort: u8, text: &[u8]| {
        let data = [&[0, 0, 0, sort, 0, 0, 0, 0][..], text].concat();
        atom(kind, &atom(b"data", &data))
    };
    let list = [
        item(b"covr", 13, &[7; 50]),
        item(b"\xa9nam", 1, "Lied \u{fc}ber".as_bytes()),
        item(b"\xa9ART", 21, b"a number"),
        item(b"\xa9alb", 1, b"Album"),
    ]
    .concat();
    let meta = [&[0; 4][..], &atom(b"hdlr", &[0; 25]), &atom(b"ilst", &list)].concat();
    let movie = [
        atom(b"mvhd", &[0; 100]),
        atom(b"udta", &atom(b"meta", &meta)),
    ]
    .concat();
    let file = [atom(b"ftyp", b"M4A "), atom(b"moov", &movie)].concat();
    assert_eq!(
        found(Format::Mp4, &file),
        tags("Lied \u{fc}ber", "", "Album")
    );
    for end in 0..file.len() {
        found(Format::Mp4, &file[..end]);
    }
}

#[test]
fn wav_names_are_read() {
    let chunk = |kind: &[u8], content: &[u8]| {
        let size = (content.len() as u32).to_le_bytes();
        let pad = &[0][..content.len() % 2];
        [kind, &size, content, pad].concat()
    };
    let info = [
        &b"INFO"[..],
        &chunk(b"INAM", b"Song\0"),
        &chunk(b"IART", b"K\xfcnstler\0"),
    ]
    .concat();
    let tag = id3(3, 0, &frame(3, "TALB", b"\0Album"));
    let file = [
        b"RIFF\0\0\0\0WAVE".to_vec(),
        chunk(b"data", &[1; 7]),
        chunk(b"LIST", &info),
        chunk(b"id3 ", &tag),
    ]
    .concat();
    assert_cuts(Format::Wav, &file, &tags("Song", "K\u{fc}nstler", "Album"));
}

#[test]
fn a_value_can_do_no_harm_in_a_terminal_or_a_message() {
    let mut names = tags("", "", "");
    names.put(Name::Title, "\u{1b}[2J \u{202e}a\nb\u{0}");
    assert_eq!(names.title.as_deref(), Some("[2J ab"));
    names.put(Name::Artist, "\u{200f}\u{7f} ");
    assert_eq!(names.artist, None);
    names.put(Name::Artist, &"\u{fc}".repeat(200));
    assert_eq!(names.artist.unwrap().len(), 254);
}

#[test]
fn a_book_is_named_in_the_title() {
    let shown = |book: &str, part: Option<&str>, title: Option<&str>| {
        let origin = Origin {
            title: book.into(),
            is_episode: false,
            part: part.map(str::to_owned),
        };
        let tags = origin.complete(Tags {
            title: title.map(str::to_owned),
            artist: Some("Someone".into()),
            album: Some("Disc 1".into()),
        });
        assert_eq!(tags.artist.as_deref(), Some("Someone"));
        (tags.title.unwrap(), tags.album.unwrap())
    };
    let both = |title: &str| (title.to_owned(), "A Book".to_owned());
    assert_eq!(shown("A Book", Some("01"), None), both("A Book: 01"));
    let named = shown("A Book", Some("01"), Some("Chapter 1"));
    assert_eq!(named, both("A Book: Chapter 1"));
    let named = shown("A Book", Some("01"), Some("A Book - Chapter 1"));
    assert_eq!(named, both("A Book - Chapter 1"));
    // Each file has only the title of the book, or a word that begins like it.
    assert_eq!(
        shown("A Book", Some("01"), Some("A Book")),
        both("A Book: 01")
    );
    let (title, _) = shown("It", Some("01"), Some("Itinerary"));
    assert_eq!(title, "It: Itinerary");
    // It has only this file.
    assert_eq!(shown("A Book", None, Some("Track 1")), both("A Book"));

    // The end stays readable, and the album whole.
    let long = "\u{e4}".repeat(127);
    let (title, album) = shown(&long, Some("Chapter 1"), None);
    assert!(title.len() <= MAX_VALUE && title.len() > MAX_VALUE - 4);
    assert!(title.ends_with("\u{e4}\u{2026}: Chapter 1"), "{title}");
    assert_eq!(album, long);
    let (title, _) = shown("A Book", Some(&long), None);
    assert_eq!(title, long);
    // Nothing that could mislead, also if the label was changed.
    let (title, _) = shown("A\u{202e} Book\n", Some("1"), None);
    assert_eq!(title, "A Book: 1");

    let episode = Origin {
        title: "A Talk".into(),
        is_episode: true,
        part: None,
    };
    let tags = episode.complete(Tags {
        title: Some("x".into()),
        artist: None,
        album: Some("A Show".into()),
    });
    let shown = (tags.title.as_deref(), tags.album.as_deref());
    assert_eq!(shown, (Some("A Talk"), Some("A Show")));
}
