// SPDX-License-Identifier: Apache-2.0
//! The length of a track, as its own header states it. Never an estimate.
//!
//! `ffprobe` may not be installed, and `ffmpeg` would guess from the bit rate
//! where a header is silent. This makes a few small reads and decodes nothing.
//! The files are untrusted: every offset is checked, and reads are limited.

use super::{linux::MAX_POSITION_MS, Format};
use std::{
    fs::File,
    os::unix::fs::FileExt,
    time::{Duration, Instant},
};

mod tags;

pub(super) use tags::read as tags;
pub(in crate::local_player) use tags::{Origin, Tags};

const MAX_READS: usize = 512;
/// Looked at between reads. A read that hangs is not interrupted.
const TIME_LIMIT: Duration = Duration::from_secs(5);

/// `None` if the header does not say, or contradicts the size of the file.
pub(super) fn milliseconds(file: &File, format: Format) -> Option<u64> {
    let mut input = Input::new(file)?;
    let (units, rate) = match format {
        Format::Flac => input.flac(),
        Format::Mp3 => input.mp3(),
        Format::Mp4 => input.mp4(),
        Format::Wav => input.wav(),
        // ADTS has no header for the whole file.
        Format::Aac => None,
    }?;
    if units == 0 || rate == 0 {
        return None;
    }
    let rate = u128::from(rate);
    let milliseconds = (u128::from(units) * 1000 + rate / 2) / rate;
    u64::try_from(milliseconds)
        .ok()
        .filter(|length| *length <= MAX_POSITION_MS)
}

struct Input<'a> {
    file: &'a File,
    size: u64,
    reads: usize,
    deadline: Instant,
}

/// A box of an MP4 file: its type, and where its content begins and ends.
struct Atom {
    kind: [u8; 4],
    start: u64,
    end: u64,
}

impl<'a> Input<'a> {
    fn new(file: &'a File) -> Option<Self> {
        Some(Self {
            file,
            size: file.metadata().ok()?.len(),
            reads: MAX_READS,
            deadline: Instant::now() + TIME_LIMIT,
        })
    }
}

impl Input<'_> {
    fn read<const N: usize>(&mut self, at: u64) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        self.read_into(&mut bytes, at)?;
        Some(bytes)
    }

    fn read_into(&mut self, bytes: &mut [u8], at: u64) -> Option<()> {
        self.reads = self.reads.checked_sub(1)?;
        if Instant::now() >= self.deadline {
            return None;
        }
        // Reads at an offset leave the cursor of the shared file alone.
        self.file.read_exact_at(bytes, at).ok()
    }

    fn u32(&mut self, at: u64) -> Option<u64> {
        self.read(at)
            .map(|bytes| u64::from(u32::from_be_bytes(bytes)))
    }

    /// Where the audio begins after any ID3v2 tags.
    fn after_tags(&mut self) -> Option<u64> {
        let mut at = 0;
        loop {
            let tag: [u8; 10] = self.read(at)?;
            if !tag.starts_with(b"ID3") {
                return Some(at);
            }
            let size = tag[6..]
                .iter()
                .fold(0_u64, |size, byte| (size << 7) | u64::from(byte & 0x7f));
            let footer = if tag[5] & 0x10 == 0 { 0 } else { 10 };
            at += 10 + size + footer;
        }
    }

    /// Samples and rate from STREAMINFO, which always comes first.
    fn flac(&mut self) -> Option<(u64, u64)> {
        let start = self.after_tags()?;
        let head: [u8; 8] = self.read(start)?;
        if !head.starts_with(b"fLaC") || head[4] & 0x7f != 0 || head[5..] != [0, 0, 34] {
            return None;
        }
        let packed = u64::from_be_bytes(self.read(start + 18)?);
        Some((packed & ((1 << 36) - 1), packed >> 44))
    }

    /// Uncompressed audio: the size of the data divided by that of a frame.
    fn wav(&mut self) -> Option<(u64, u64)> {
        let head: [u8; 12] = self.read(0)?;
        if !head.starts_with(b"RIFF") || !head.ends_with(b"WAVE") {
            return None;
        }
        let mut layout = None;
        let mut at = 12;
        loop {
            let chunk: [u8; 8] = self.read(at)?;
            let [a, b, c, d, size @ ..] = chunk;
            let size = u64::from(u32::from_le_bytes(size));
            match &[a, b, c, d] {
                b"fmt " => {
                    let [t0, t1, c0, c1, r0, r1, r2, r3, _, _, _, _, a0, a1, b0, b1]: [u8; 16] =
                        self.read(at + 8)?;
                    let tag = u16::from_le_bytes([t0, t1]);
                    let channels = u64::from(u16::from_le_bytes([c0, c1]));
                    let rate = u64::from(u32::from_le_bytes([r0, r1, r2, r3]));
                    let frame = u64::from(u16::from_le_bytes([a0, a1]));
                    let bits = u64::from(u16::from_le_bytes([b0, b1]));
                    // PCM, float, A-law, mu-law, or one of them by a GUID.
                    if !matches!(tag, 1 | 3 | 6 | 7 | 0xfffe)
                        || frame == 0
                        || frame * 8 != channels * bits
                    {
                        return None;
                    }
                    layout = Some((frame, rate));
                }
                b"data" => {
                    let (frame, rate) = layout?;
                    // Truncated, or written to a pipe without a real size.
                    if at + 8 + size > self.size {
                        return None;
                    }
                    return Some((size / frame, rate));
                }
                _ => {}
            }
            at += 8 + size + (size & 1);
        }
    }

    /// The frame count in a Xing or Info header, if it covers the whole file.
    /// Without one, only reading every frame would tell.
    fn mp3(&mut self) -> Option<(u64, u64)> {
        let start = self.after_tags()?;
        let [sync, version, rate, mode]: [u8; 4] = self.read(start)?;
        // Layer III only.
        if sync != 0xff || version & 0xe0 != 0xe0 || version & 0x06 != 0x02 {
            return None;
        }
        let rate = *[44_100, 48_000, 32_000].get(usize::from((rate >> 2) & 3))?;
        let mono = mode >> 6 == 3;
        let (rate, samples, side) = match (version >> 3) & 3 {
            3 => (rate, 1152, if mono { 17 } else { 32 }),
            2 => (rate / 2, 576, if mono { 9 } else { 17 }),
            0 => (rate / 4, 576, if mono { 9 } else { 17 }),
            _ => return None,
        };
        let mut at = start + 4 + side;
        let head: [u8; 8] = self.read(at)?;
        let flags = head[7];
        // It must state both the frames and the bytes.
        if !(head.starts_with(b"Xing") || head.starts_with(b"Info")) || flags & 3 != 3 {
            return None;
        }
        let frames = self.u32(at + 8)?;
        let end = start + self.u32(at + 12)?;
        if !self.only_tags_from(end)? {
            return None;
        }
        at += 16;
        at += if flags & 4 == 0 { 0 } else { 100 };
        at += if flags & 8 == 0 { 0 } else { 4 };
        // Padding that these encoders record, and `ffmpeg` removes.
        let encoder: [u8; 24] = self.read(at)?;
        let padding = if matches!(&encoder[..4], b"LAME" | b"Lavf" | b"Lavc") {
            let [a, b, c] = [encoder[21], encoder[22], encoder[23]];
            let packed = u64::from(u32::from_be_bytes([0, a, b, c]));
            (packed >> 12) + (packed & 0xfff)
        } else {
            0
        };
        Some(((frames * samples).checked_sub(padding)?, rate))
    }

    /// Whether nothing but an APEv2 tag and an ID3v1 tag follows, or nothing at
    /// all. Anything else could be more audio.
    fn only_tags_from(&mut self, mut at: u64) -> Option<bool> {
        if at < self.size {
            let head: [u8; 16] = self.read(at)?;
            if head.starts_with(b"APETAGEX") {
                let [.., a, b, c, d] = head;
                at += 32 + u64::from(u32::from_le_bytes([a, b, c, d]));
            }
        }
        if at + 128 == self.size {
            let tag: [u8; 3] = self.read(at)?;
            return Some(tag == *b"TAG");
        }
        Some(at == self.size)
    }

    fn atom(&mut self, at: u64, end: u64) -> Option<Atom> {
        let [s0, s1, s2, s3, kind @ ..]: [u8; 8] = self.read(at)?;
        let (size, header) = match u32::from_be_bytes([s0, s1, s2, s3]) {
            0 => (end.checked_sub(at)?, 8),
            1 => (u64::from_be_bytes(self.read(at + 8)?), 16),
            size => (u64::from(size), 8),
        };
        let atom = Atom {
            kind,
            start: at + header,
            end: at.checked_add(size)?,
        };
        (atom.start <= atom.end && atom.end <= end).then_some(atom)
    }

    /// The length of the first audio track after its edits, in the time scale
    /// of the whole movie.
    fn mp4(&mut self) -> Option<(u64, u64)> {
        let mut movie = self.atom(0, self.size)?;
        while movie.kind != *b"moov" {
            movie = self.atom(movie.end, self.size)?;
        }
        let (mut scale, mut length) = (None, None);
        let mut at = movie.start;
        while at < movie.end {
            let atom = self.atom(at, movie.end)?;
            match &atom.kind {
                b"mvhd" => {
                    let [version]: [u8; 1] = self.read(atom.start)?;
                    let offset = if version == 0 { 12 } else { 20 };
                    scale = Some(self.u32(atom.start + offset)?);
                }
                b"trak" if length.is_none() => length = self.audio_track(&atom)?,
                // In fragments, of which the header tells nothing.
                b"mvex" => return None,
                _ => {}
            }
            at = atom.end;
        }
        Some((length?, scale?))
    }

    /// The inner `None` is a track of another kind, such as cover art.
    fn audio_track(&mut self, track: &Atom) -> Option<Option<u64>> {
        let (mut length, mut audio) = (None, false);
        let mut at = track.start;
        while at < track.end {
            let atom = self.atom(at, track.end)?;
            match &atom.kind {
                b"tkhd" => {
                    let [version]: [u8; 1] = self.read(atom.start)?;
                    length = if version == 0 {
                        Some(self.u32(atom.start + 20)?).filter(|length| *length != 0xffff_ffff)
                    } else {
                        Some(u64::from_be_bytes(self.read(atom.start + 28)?))
                    };
                }
                b"mdia" => {
                    let mut at = atom.start;
                    while at < atom.end {
                        let inner = self.atom(at, atom.end)?;
                        if inner.kind == *b"hdlr" {
                            let kind: [u8; 4] = self.read(inner.start + 8)?;
                            audio = kind == *b"soun";
                        }
                        at = inner.end;
                    }
                }
                _ => {}
            }
            at = atom.end;
        }
        if audio {
            length.map(Some)
        } else {
            Some(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::Scratch;

    fn length(format: Format, bytes: &[u8]) -> Option<u64> {
        let scratch = Scratch::new();
        let path = scratch.0.join("file");
        std::fs::write(&path, bytes).unwrap();
        milliseconds(&File::open(path).unwrap(), format)
    }

    fn join(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    /// Every shorter file is handled, and never gives another length.
    fn assert_cuts(format: Format, bytes: &[u8], expected: u64) {
        assert_eq!(length(format, bytes), Some(expected));
        for end in 0..bytes.len() {
            let cut = length(format, &bytes[..end]);
            assert!(cut.is_none_or(|cut| cut == expected), "{end}: {cut:?}");
        }
    }

    #[test]
    fn flac_states_its_samples() {
        let flac = |samples: u64| {
            let packed = (44_100_u64 << 44) | (1 << 41) | (15 << 36) | samples;
            let packed = packed.to_be_bytes();
            join(&[b"fLaC\x80\0\0\x22", &[0; 10], &packed, &[0; 16]])
        };
        assert_cuts(Format::Flac, &flac(44_100 * 90 + 22_050), 90_500);
        let tagged = join(&[b"ID3\x04\0\0\0\0\x01\x02", &[7; 130], &flac(44_100)]);
        assert_eq!(length(Format::Flac, &tagged), Some(1_000));
        // Zero means that the encoder did not know.
        assert_eq!(length(Format::Flac, &flac(0)), None);
        // Longer than any real track.
        assert_eq!(length(Format::Flac, &flac((1 << 36) - 1)), None);
        assert_eq!(length(Format::Flac, b"not audio at all"), None);
    }

    fn wav(tag: u16, bits: u16, size: u32, data: &[u8]) -> Vec<u8> {
        let frame = 2 * bits / 8;
        join(&[
            b"RIFF\0\0\0\0WAVELIST\x03\0\0\0abc\0fmt \x10\0\0\0",
            &tag.to_le_bytes(),
            &2_u16.to_le_bytes(),
            &8_000_u32.to_le_bytes(),
            &(8_000 * u32::from(frame)).to_le_bytes(),
            &frame.to_le_bytes(),
            &bits.to_le_bytes(),
            b"data",
            &size.to_le_bytes(),
            data,
        ])
    }

    #[test]
    fn wav_length_follows_from_its_size() {
        assert_cuts(Format::Wav, &wav(1, 16, 1_600, &[0; 1_600]), 50);
        assert_eq!(
            length(Format::Wav, &wav(3, 32, 1_600, &[0; 1_600])),
            Some(25)
        );
        // Compressed, cut off, or written to a pipe.
        assert_eq!(length(Format::Wav, &wav(2, 16, 1_600, &[0; 1_600])), None);
        assert_eq!(length(Format::Wav, &wav(1, 16, 1_600, &[0; 1_599])), None);
        assert_eq!(
            length(Format::Wav, &wav(1, 16, u32::MAX, &[0; 1_600])),
            None
        );
        // Chunks without end are given up on.
        let endless = join(&[b"RIFF\0\0\0\0WAVE", &b"junk\0\0\0\0".repeat(10_000)]);
        assert_eq!(length(Format::Wav, &endless), None);
    }

    fn mp3(name: &[u8; 4], frames: u32, size: u32) -> Vec<u8> {
        let mut file = join(&[
            // MPEG 1 layer III, 44.1 kHz, stereo.
            &[0xff, 0xfb, 0x90, 0],
            &[0; 32],
            name,
            &[0, 0, 0, 15],
            &frames.to_be_bytes(),
            &size.to_be_bytes(),
            &[0; 104],
            b"LAME3.100",
            &[0; 12],
            // 576 frames before the audio and 1,000 after it.
            &[0x24, 0x03, 0xe8],
        ]);
        file.resize(1_000, 0);
        file
    }

    #[test]
    fn mp3_is_known_only_from_a_header_for_the_whole_file() {
        let expected = (100 * 1152 - 1_576) * 1000 / 44_100 + 1;
        for name in [b"Xing", b"Info"] {
            let file = mp3(name, 100, 1_000);
            assert_cuts(Format::Mp3, &file, expected);
            let tagged = join(&[b"ID3\x04\0\0\0\0\0\x05", &[0; 5], &file, b"TAG", &[0; 125]]);
            assert_eq!(length(Format::Mp3, &tagged), Some(expected));
            // Cut off, or two files joined, with or without a tag between.
            assert_eq!(length(Format::Mp3, &file[..999]), None);
            assert_eq!(length(Format::Mp3, &join(&[&file, &file])), None);
            assert_eq!(length(Format::Mp3, &join(&[&file, b"ID3", &file])), None);
            let old = join(&[b"TAG", &[0; 125]]);
            assert_eq!(length(Format::Mp3, &join(&[&file, &old, &file])), None);
            // An APEv2 tag: its header, and 40 bytes with the footer.
            let ape = join(&[b"APETAGEX\xd0\x07\0\0\x28\0\0\0", &[0; 56]]);
            let both = join(&[&file, &ape, &old]);
            assert_eq!(length(Format::Mp3, &both), Some(expected));
            assert_eq!(length(Format::Mp3, &join(&[&file, &ape, &file])), None);
        }
        assert_eq!(length(Format::Mp3, &mp3(b"\0\0\0\0", 100, 1_000)), None);
        // Less audio than padding.
        assert_eq!(length(Format::Mp3, &mp3(b"Info", 1, 1_000)), None);
    }

    fn atom(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let size = u32::try_from(content.len() + 8).unwrap();
        join(&[&size.to_be_bytes(), kind, content])
    }

    fn track(kind: &[u8; 4], length: u32) -> Vec<u8> {
        let head = join(&[&[0; 20], &length.to_be_bytes(), &[0; 60]]);
        let handler = atom(b"hdlr", &join(&[&[0; 8], kind, &[0; 12]]));
        let media = atom(b"mdia", &join(&[&atom(b"mdhd", &[0; 24]), &handler]));
        atom(b"trak", &join(&[&atom(b"tkhd", &head), &media]))
    }

    #[test]
    fn mp4_states_the_length_of_its_first_audio_track() {
        let head = atom(
            b"mvhd",
            &join(&[&[0; 12], &600_u32.to_be_bytes(), &[0; 84]]),
        );
        let picture = track(b"vide", 1);
        let (first, second) = (track(b"soun", 5_400), track(b"soun", 9));
        let movie = atom(b"moov", &join(&[&head, &picture, &first, &second]));
        let data = atom(b"mdat", &[9; 100]);
        // The index may come first or last.
        assert_cuts(Format::Mp4, &join(&[&data, &movie]), 9_000);
        assert_cuts(Format::Mp4, &join(&[&movie, &data]), 9_000);

        let unknown = atom(b"moov", &join(&[&head, &track(b"soun", u32::MAX)]));
        let silent = atom(b"moov", &join(&[&head, &picture]));
        let extended = atom(b"mvex", &[]);
        let fragments = atom(b"moov", &join(&[&head, &first, &extended]));
        // A box that claims to contain more than its parent holds.
        let mut false_size = movie.clone();
        false_size[8] = 0x7f;
        for file in [unknown, silent, fragments, false_size, data] {
            assert_eq!(length(Format::Mp4, &file), None);
        }
    }

    #[test]
    fn raw_aac_never_states_a_length() {
        assert_eq!(length(Format::Aac, &[0xff, 0xf1, 0x50, 0x80]), None);
    }
}
