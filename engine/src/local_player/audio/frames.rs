// SPDX-License-Identifier: Apache-2.0
//! Where the sound of a long MP3 lies in its file.
//!
//! An MP3 has no exact index of its own: the table in its header can be minutes off. So
//! this reads the header of every frame once, and notes where every tenth second or so
//! begins. It decodes nothing.
//!
//! The files are untrusted. A file with anything unusual gets no index: other data between
//! its frames, another sample rate on the way, or no stated bit rate. There is no guess.

use std::{fs::File, os::unix::fs::FileExt};

mod cache;

/// About ten seconds at 44.1 kHz.
const STEP: u64 = 384;
/// Seven days of the shortest frames, which last 24 ms, come to fewer entries.
const MAX_ENTRIES: usize = 1 << 17;
const BUFFER: usize = 64 * 1024;
/// Decoded before the wanted place and thrown away. A frame can need data of frames before
/// it, and the filters of the decoder have to settle. See `process::MP3_RUN_IN_MS`.
const RUN_IN_MS: u64 = 1_000;
/// What a decoder of layer III adds to the delay that the encoder states.
const DECODER_DELAY: u64 = 529;
/// The most that an encoder can state, and that.
const MAX_DELAY: u64 = 0xfff + DECODER_DELAY;
/// Tags before the sound. More than one is rare.
const MAX_TAGS: usize = 16;
/// `ffmpeg` begins only at a frame that agrees with the next one in these bits. All but the
/// bit rate, padding, the check sum, a private bit and what joint stereo does in one frame.
const SAME: u32 = 0xfffe_0ccf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    bytes: u64,
    samples: u64,
    rate: u64,
    /// From the start of the frame to a Xing or Info header, if this is such a frame.
    side: usize,
    /// The bits that all frames of a file must share.
    kind: u32,
}

/// `None` unless it is a frame of layer III that states its bit rate.
fn header(bytes: [u8; 4]) -> Option<Header> {
    const FULL: [u64; 14] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const HALF: [u64; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let [sync, version, rates, mode] = bytes;
    if sync != 0xff || version & 0xe6 != 0xe2 {
        return None;
    }
    let mono = mode >> 6 == 3;
    let rate = *[44_100, 48_000, 32_000].get(usize::from((rates >> 2) & 3))?;
    let (rate, samples, table, side) = match (version >> 3) & 3 {
        3 => (rate, 1_152, FULL, if mono { 17 } else { 32 }),
        2 => (rate / 2, 576, HALF, if mono { 9 } else { 17 }),
        0 => (rate / 4, 576, HALF, if mono { 9 } else { 17 }),
        _ => return None,
    };
    let bit_rate = *table.get(usize::from(rates >> 4).checked_sub(1)?)?;
    Some(Header {
        bytes: samples * 125 * bit_rate / rate + u64::from((rates >> 1) & 1),
        samples,
        rate,
        side: 4 + side,
        kind: u32::from_be_bytes(bytes) & SAME,
    })
}

/// Where a decoder has to begin to read, how much of its sound to throw away, and how much
/// comes then. It cannot know the last, which only the header of the file states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Jump {
    pub(super) byte: u64,
    pub(super) discard_us: u64,
    pub(super) length_us: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Index {
    samples: u64,
    rate: u64,
    /// Samples that a decoder of the whole file leaves out at its start.
    delay: u64,
    /// Where the sound ends, counted like the delay from the first frame. `None` if the file
    /// does not say, and all of its last frame is sound.
    end: Option<u64>,
    /// Of all whole frames together, with delay and padding.
    total: u64,
    /// Where every `STEP`th frame begins.
    places: Vec<u64>,
}

/// Reads a file from front to back, without touching the cursor that others share.
struct Reader<'a> {
    file: &'a File,
    size: u64,
    buffer: Box<[u8]>,
    start: u64,
    filled: usize,
}

impl<'a> Reader<'a> {
    fn new(file: &'a File) -> Option<Self> {
        Some(Self {
            file,
            size: file.metadata().ok()?.len(),
            buffer: vec![0; BUFFER].into(),
            start: 0,
            filled: 0,
        })
    }

    fn get<const N: usize>(&mut self, at: u64) -> Option<[u8; N]> {
        let end = at.checked_add(N as u64)?;
        if end > self.size {
            return None;
        }
        if at < self.start || end > self.start + self.filled as u64 {
            let wanted = usize::try_from(self.size - at).map_or(BUFFER, |left| left.min(BUFFER));
            self.filled = 0;
            self.file
                .read_exact_at(&mut self.buffer[..wanted], at)
                .ok()?;
            (self.start, self.filled) = (at, wanted);
        }
        let from = usize::try_from(at - self.start).ok()?;
        self.buffer.get(from..from + N)?.try_into().ok()
    }
}

impl Index {
    /// Blocks on storage, and reads the whole file. `go_on` is asked for each step, so a
    /// caller can end it. `None` if it did, or if there is any doubt about the file.
    pub(super) fn read(file: &File, go_on: impl Fn() -> bool) -> Option<Self> {
        let mut input = Reader::new(file)?;
        let (mut at, mut tags) = (0, 0);
        while let Some([b'I', b'D', b'3', _, _, flags, a, b, c, d]) = input.get(at) {
            tags += 1;
            if tags > MAX_TAGS || [a, b, c, d].iter().any(|byte| *byte > 0x7f) {
                return None;
            }
            let size = [a, b, c, d]
                .iter()
                .fold(0_u64, |size, byte| (size << 7) | u64::from(byte & 0x7f));
            at += 10 + size + if flags & 0x10 == 0 { 0 } else { 10 };
        }
        let first = header(input.get(at)?)?;
        // `ffmpeg` leaves this frame out as well. The index does not know its delay.
        if input.get(at + 36) == Some(*b"VBRI") {
            return None;
        }
        let mut stated = Stated::default();
        if let Some(found) = info(&mut input, at + first.side as u64)? {
            stated = found;
            at += first.bytes;
        }
        let mut places = Vec::new();
        let mut count = 0_u64;
        let mut kind = None;
        while let Some(frame) = input.get(at).and_then(header) {
            // That of the header before the sound does not matter.
            if (frame.samples, frame.rate) != (first.samples, first.rate)
                || *kind.get_or_insert(frame.kind) != frame.kind
            {
                return None;
            }
            // The last frame can be cut off. Nothing can come after it.
            if frame.bytes > input.size - at {
                at = input.size;
                break;
            }
            if count.is_multiple_of(STEP) {
                if places.len() == MAX_ENTRIES || !go_on() {
                    return None;
                }
                places.push(at);
            }
            count += 1;
            at += frame.bytes;
        }
        if places.is_empty() || !ends_here(&mut input, at) {
            return None;
        }
        let end = match stated.padding {
            // Cut off or joined. `ffmpeg` then ends elsewhere.
            Some(_) if stated.frames != count => return None,
            Some(padding) => Some((count * first.samples).checked_sub(padding)?),
            None => None,
        };
        Some(Self {
            samples: first.samples,
            rate: first.rate,
            delay: stated.delay,
            end,
            total: count * first.samples,
            places,
        })
    }

    /// `None` if the place is too near the start for this, at or behind the end, or if the file does not look there as it did.
    pub(super) fn jump(&self, file: &File, position_ms: u64) -> Option<Jump> {
        let wanted = position_ms.checked_mul(self.rate)? / 1_000;
        let wanted = wanted.checked_add(self.delay)?;
        // `ffmpeg` needs two whole frames, which are less than the run-in.
        if wanted >= self.total {
            return None;
        }
        let run_in = RUN_IN_MS * self.rate / 1_000;
        let step = STEP * self.samples;
        let entry = wanted.checked_sub(run_in)? / step;
        let byte = *self.places.get(usize::try_from(entry).ok()?)?;
        let mut bytes = [0; 4];
        file.read_exact_at(&mut bytes, byte).ok()?;
        let found = header(bytes)?;
        if (found.samples, found.rate) != (self.samples, self.rate) {
            return None;
        }
        let us = |samples: u64| {
            let us = u128::from(samples) * 1_000_000 / u128::from(self.rate);
            u64::try_from(us).ok()
        };
        let length_us = match self.end {
            // At or behind the end, the ordinary way knows what to do.
            Some(end) => Some(us(end.checked_sub(wanted)?).filter(|length| *length > 0)?),
            None => None,
        };
        Some(Jump {
            byte,
            discard_us: us(wanted - entry * step)?,
            length_us,
        })
    }
}

/// What a Xing or Info header says, in samples. All but the count is 0 or unknown if the
/// encoder did not say it.
#[derive(Default)]
struct Stated {
    frames: u64,
    delay: u64,
    /// Left out at the end.
    padding: Option<u64>,
}

/// Reads a Xing or Info header. Its frame has no sound. The inner `None` is an ordinary frame, and the outer one a doubt:
/// without a count of frames, `ffmpeg` may play this frame.
fn info(input: &mut Reader<'_>, mut at: u64) -> Option<Option<Stated>> {
    let head: [u8; 8] = input.get(at)?;
    if !head.starts_with(b"Xing") && !head.starts_with(b"Info") {
        return Some(None);
    }
    let frames: [u8; 4] = input.get(at + 8)?;
    if head[7] & 1 == 0 || frames == [0; 4] {
        return None;
    }
    let frames = u64::from(u32::from_be_bytes(frames));
    at += 8;
    for (flag, bytes) in [(1, 4), (2, 4), (4, 100), (8, 4)] {
        at += if head[7] & flag == 0 { 0 } else { bytes };
    }
    let encoder: [u8; 24] = input.get(at)?;
    if !matches!(&encoder[..4], b"LAME" | b"Lavf" | b"Lavc") {
        return Some(Some(Stated {
            frames,
            ..Stated::default()
        }));
    }
    let packed = u32::from_be_bytes([0, encoder[21], encoder[22], encoder[23]]);
    Some(Some(Stated {
        frames,
        delay: u64::from(packed >> 12) + DECODER_DELAY,
        padding: Some(u64::from(packed & 0xfff).saturating_sub(DECODER_DELAY)),
    }))
}

/// Whether nothing or only a tag follows the last frame. Otherwise there can be more sound.
fn ends_here(input: &mut Reader<'_>, mut at: u64) -> bool {
    if let Some(head) = input.get::<16>(at) {
        if head.starts_with(b"APETAGEX") {
            let [.., a, b, c, d] = head;
            at += 32 + u64::from(u32::from_le_bytes([a, b, c, d]));
        }
    }
    at == input.size || at + 128 == input.size && input.get(at) == Some(*b"TAG")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::Scratch;

    /// MPEG 1, 44.1 kHz, stereo, 128 kbit/s: 417 bytes, or 418 with padding.
    const FRAME: [u8; 4] = [0xff, 0xfb, 0x90, 0];

    fn frame(head: [u8; 4]) -> Vec<u8> {
        let mut frame = head.to_vec();
        frame.resize(usize::try_from(header(head).unwrap().bytes).unwrap(), 0);
        frame
    }

    pub(super) fn frames(count: usize) -> Vec<u8> {
        frame(FRAME).repeat(count)
    }

    /// An Info frame of LAME with a delay of 576 samples.
    fn info_frame(flags: u8, count: u32) -> Vec<u8> {
        let mut info = frame(FRAME);
        info[36..44].copy_from_slice(&[b'I', b'n', b'f', b'o', 0, 0, 0, flags]);
        info[44..48].copy_from_slice(&count.to_be_bytes());
        info[48..52].copy_from_slice(b"LAME");
        info[69..72].copy_from_slice(&[0x24, 0, 0]);
        info
    }

    fn with<T>(bytes: &[u8], look: impl FnOnce(&File) -> T) -> T {
        let scratch = Scratch::new();
        let path = scratch.0.join("file");
        std::fs::write(&path, bytes).unwrap();
        look(&File::open(path).unwrap())
    }

    fn read(bytes: &[u8]) -> Option<Index> {
        with(bytes, |file| Index::read(file, || true))
    }

    #[test]
    fn a_header_states_the_size_of_its_frame() {
        let bytes = |head| header(head).map(|header| (header.bytes, header.samples, header.rate));
        assert_eq!(bytes(FRAME), Some((417, 1_152, 44_100)));
        assert_eq!(bytes([0xff, 0xfb, 0x92, 0]), Some((418, 1_152, 44_100)));
        assert_eq!(bytes([0xff, 0xfb, 0xe4, 0]), Some((960, 1_152, 48_000)));
        assert_eq!(bytes([0xff, 0xf3, 0x40, 0xc0]), Some((104, 576, 22_050)));
        assert_eq!(bytes([0xff, 0xe3, 0x18, 0xc0]), Some((72, 576, 8_000)));
        // No bit rate, a bad one, a bad rate, another layer, a reserved version, no sync.
        for head in [
            [0xff, 0xfb, 0x00, 0],
            [0xff, 0xfb, 0xf0, 0],
            [0xff, 0xfb, 0x9c, 0],
            [0xff, 0xfd, 0x90, 0],
            [0xff, 0xeb, 0x90, 0],
            [0xfe, 0xfb, 0x90, 0],
        ] {
            assert_eq!(bytes(head), None, "{head:x?}");
        }
    }

    #[test]
    fn a_jump_begins_a_second_early_and_at_a_frame() {
        // About 26 seconds.
        let sound = frames(1_000);
        let file = [info_frame(1, 1_000), sound].concat();
        with(&file, |file| {
            let index = Index::read(file, || true).unwrap();
            assert_eq!(index.delay, 576 + 529);
            assert_eq!(index.places, [417, 417 * 385, 417 * 769]);
            // Too near the start.
            assert_eq!(index.jump(file, 900), None);
            for position_ms in [1_000, 5_000, 11_005, 11_006, 25_999] {
                let jump = index.jump(file, position_ms).unwrap();
                let begins = (jump.byte - 417) / 417 * 1_152;
                let sound = begins * 1_000_000 / 44_100 + jump.discard_us;
                let wanted = position_ms * 1_000 + 1_105 * 1_000_000 / 44_100;
                assert!(sound.abs_diff(wanted) <= 23, "{position_ms}: {jump:?}");
                assert!((1_000_000..11_100_000).contains(&jump.discard_us));
                // No padding is stated, so the sound lasts to the end of the last frame.
                let ends = position_ms * 1_000 + jump.length_us.unwrap();
                assert!(ends.abs_diff((1_152_000 - 1_105) * 1_000_000 / 44_100) <= 23);
            }
            for far in [26_098, 60_000, u64::MAX] {
                assert_eq!(index.jump(file, far), None);
            }
        });
    }

    /// Without a stated end. `ffmpeg` would find less than two frames there.
    #[test]
    fn a_place_behind_the_last_frame_gives_none() {
        with(&frames(385), |file| {
            let index = Index::read(file, || true).unwrap();
            assert_eq!((index.places.len(), index.end), (2, None));
            assert!(index.jump(file, 10_050).is_some());
            for far in [10_058, 11_200, 20_000] {
                assert_eq!(index.jump(file, far), None, "{far}");
            }
        });
    }

    /// What joint stereo does may change from frame to frame, and so may the bit rate.
    #[test]
    fn joint_stereo_and_many_bit_rates_give_an_index() {
        let some = [
            [0xff, 0xfb, 0x90, 0x44],
            [0xff, 0xfb, 0xa0, 0x64],
            [0xff, 0xfb, 0x52, 0x54],
        ];
        let file = some.map(frame).concat().repeat(300);
        assert_eq!(read(&file).unwrap().total, 900 * 1_152);
    }

    #[test]
    fn a_file_that_changed_gives_no_place() {
        let file = frames(1_000);
        let index = read(&file).unwrap();
        for other in [vec![0; file.len()], file[..1_000].to_vec(), Vec::new()] {
            assert_eq!(with(&other, |file| index.jump(file, 15_000)), None);
        }
    }

    #[test]
    fn tags_around_the_sound_are_left_out() {
        let tag = [
            b"ID3\x04\0\0\0\0\x01\x02".to_vec(),
            FRAME.repeat(32),
            vec![0; 2],
        ]
        .concat();
        let old = [b"TAG".to_vec(), vec![0; 125]].concat();
        let ape = [b"APETAGEX\xd0\x07\0\0\x28\0\0\0".to_vec(), vec![0; 56]].concat();
        let file = [tag.clone(), tag, frames(400), ape, old].concat();
        assert_eq!(read(&file).unwrap().places, [280, 280 + 417 * 384]);
        // Cut off in its last frame.
        assert_eq!(read(&frames(400)[..417 * 399 + 9]).unwrap().places.len(), 2);
    }

    /// Each would need a guess, or is played otherwise by `ffmpeg`.
    #[test]
    fn a_doubt_gives_no_index() {
        let sound = frames(400);
        let mut vbri = sound.clone();
        vbri[36..40].copy_from_slice(b"VBRI");
        let other_rate = frame([0xff, 0xfb, 0x94, 0]);
        for (name, file) in [
            ("nothing", Vec::new()),
            ("no sound", vec![0; 5_000]),
            ("a table of another kind", vbri),
            (
                "no count of frames",
                [info_frame(0, 9), sound.clone()].concat(),
            ),
            (
                "another mode",
                [
                    &sound[..384 * 417],
                    &frame([0xff, 0xfb, 0x90, 0x40]),
                    &sound,
                ]
                .concat(),
            ),
            ("no frames", [info_frame(1, 0), sound.clone()].concat()),
            (
                "another count",
                [info_frame(1, 399), sound.clone()].concat(),
            ),
            ("other data between", [&sound[..], b"junk", &sound].concat()),
            ("data at the end", [&sound[..], &[0; 200]].concat()),
            ("another rate", [&sound[..], &other_rate, &sound].concat()),
            ("no end of the tag", b"ID3\x04\0\0\x7f\x7f\x7f\x7f".to_vec()),
            (
                "a bad size of the tag",
                [&b"ID3\x04\0\0\0\0\0\x80"[..], &sound].concat(),
            ),
            ("only tags", b"ID3\x04\0\0\0\0\0\0".repeat(50)),
        ] {
            assert_eq!(read(&file), None, "{name}");
        }
    }

    #[test]
    fn any_bytes_end_without_a_panic() {
        let mut state = 9_u64;
        let mut next = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) as usize
        };
        let whole = [info_frame(1, 900), frames(900)].concat();
        for _ in 0..200 {
            let mut file = whole.clone();
            for _ in 0..next() % 4 {
                let at = next() % if next() % 2 == 0 { 200 } else { file.len() };
                file[at] = (next() % 256) as u8;
            }
            file.truncate(next() % (file.len() + 1));
            with(&file, |file| {
                if let Some(index) = Index::read(file, || true) {
                    for ms in [0, 1_500, 12_000, 23_000, u64::MAX] {
                        let _ = index.jump(file, ms);
                    }
                }
            });
        }
    }

    #[test]
    fn it_ends_when_it_is_told_to() {
        with(&frames(2_000), |file| {
            let asked = std::cell::Cell::new(0);
            let index = Index::read(file, || {
                asked.set(asked.get() + 1);
                asked.get() < 3
            });
            assert_eq!((index, asked.get()), (None, 3));
        });
    }
}
