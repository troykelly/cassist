// SPDX-License-Identifier: Apache-2.0
//! What is inside of an encrypted message: a byte for its type, and the rest (§8.1). Longer ones
//! come in fragments (§8.2).

use super::{Fault, Result, Role, Set, MAX_JSON};

/// A message of Noise has at most 65,535 bytes. 16 of them are the seal, and one is the type.
pub const MAX_BODY: usize = 65_535 - 16 - 1;

pub const JSON: u8 = 0;
const FRAGMENT: u8 = 1;
pub const AUDIO: u8 = 4;
/// Of the first channel. The other three follow.
pub const ARTWORK: u8 = 8;
pub const SOURCE_AUDIO: u8 = 12;
const LOUDNESS: u8 = 16;
const BEAT: u8 = 17;
const F_PEAK: u8 = 18;
const SPECTRUM: u8 = 19;
const PEAK: u8 = 20;

const FIRST: u8 = 0b10;
const LAST: u8 = 0b01;

/// One piece to encrypt: these few bytes, and then a part of the message.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Piece<'a> {
    head: [u8; 3],
    head_len: usize,
    pub data: &'a [u8],
}

impl Piece<'_> {
    pub fn head(&self) -> &[u8] {
        &self.head[..self.head_len]
    }
}

/// Cuts a message into pieces. One that fits is not cut. They must follow each other without any
/// other message between them.
pub fn pieces(kind: u8, body: &[u8]) -> impl Iterator<Item = Piece<'_>> {
    debug_assert_ne!(kind, FRAGMENT);
    let mut rest = Some(body);
    let mut is_first = true;
    std::iter::from_fn(move || {
        let data = rest?;
        if is_first && data.len() <= MAX_BODY {
            rest = None;
            return Some(Piece {
                head: [kind, 0, 0],
                head_len: 1,
                data,
            });
        }
        // The flags take a byte, and in the first piece the type of the message one more.
        let head_len = if is_first { 3 } else { 2 };
        let (data, after) = data.split_at(data.len().min(MAX_BODY + 1 - head_len));
        let mut flags = if is_first { FIRST } else { 0 };
        if after.is_empty() {
            flags |= LAST;
            rest = None;
        } else {
            rest = Some(after);
        }
        is_first = false;
        Some(Piece {
            head: [FRAGMENT, flags, kind],
            head_len,
            data,
        })
    })
}

/// Puts fragments together. One for each direction of a connection.
pub struct Whole {
    /// The most bytes that a message may have.
    limit: usize,
    /// The type of the message that is on its way, and whether it is of use. That is decided at
    /// its beginning: a role can go or come before its end, and half a message is none.
    open: Option<(u8, bool)>,
    pub(super) buffer: Vec<u8>,
}

/// More than that is given back after a large message.
const KEPT: usize = 64 * 1024;
/// Enough for 150 ms of sound, the longest chunk, with 8 channels of 24 bits at 192 kHz.
const MAX_WHOLE: usize = 1024 * 1024;

impl Whole {
    /// `limit` must be large enough for every message that can rightly come. It never counts for
    /// more than 1 MiB, nor for JSON for more than [`MAX_JSON`].
    pub fn new(limit: usize) -> Self {
        Self {
            limit: limit.min(MAX_WHOLE),
            open: None,
            buffer: Vec::new(),
        }
    }

    fn limit(&self, kind: u8) -> usize {
        self.limit
            .min(if kind == JSON { MAX_JSON } else { MAX_WHOLE })
    }

    /// Takes what was decrypted. Gives a message once it is whole: its type, and the rest.
    /// `is_known` tells whether a type is of use here; others are only counted, not kept.
    pub fn take<'a>(
        &'a mut self,
        plain: &'a [u8],
        is_known: impl Fn(u8) -> bool,
    ) -> Result<Option<(u8, &'a [u8])>> {
        if self.open.is_none() {
            // The message before this one was used by now.
            self.buffer.clear();
            self.buffer.shrink_to(KEPT);
        }
        let (&kind, rest) = plain.split_first().ok_or(Fault::BINARY)?;
        if kind != FRAGMENT {
            if self.open.is_some() {
                return Err(Fault::SEQUENCE);
            }
            if !is_known(kind) {
                return Ok(None);
            }
            if rest.len() > self.limit(kind) {
                return Err(Fault::TOO_LARGE);
            }
            return Ok(Some((kind, rest)));
        }
        let (&flags, rest) = rest.split_first().ok_or(Fault::BINARY)?;
        if flags & !(FIRST | LAST) != 0 {
            return Err(Fault::BINARY);
        }
        let is_first = flags & FIRST != 0;
        if is_first == self.open.is_some() {
            return Err(Fault::SEQUENCE);
        }
        let (kind, is_known, data) = match self.open {
            Some((kind, is_known)) => (kind, is_known, rest),
            None => {
                let (&kind, data) = rest.split_first().ok_or(Fault::BINARY)?;
                if kind == FRAGMENT {
                    return Err(Fault::BINARY);
                }
                (kind, is_known(kind), data)
            }
        };
        if is_known {
            if data.len() > self.limit(kind).saturating_sub(self.buffer.len()) {
                return Err(Fault::TOO_LARGE);
            }
            self.buffer.extend_from_slice(data);
        }
        self.open = (flags & LAST == 0).then_some((kind, is_known));
        Ok((self.open.is_none() && is_known).then_some((kind, &self.buffer)))
    }
}

/// Takes the next `N` bytes. Too few are a broken message.
fn next<const N: usize>(bytes: &mut &[u8]) -> Result<[u8; N]> {
    let (taken, rest) = bytes.split_first_chunk().ok_or(Fault::BINARY)?;
    *bytes = rest;
    Ok(*taken)
}

/// Sound for a player (§12.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Audio<'a> {
    /// When the first sample is heard, on the clock of the server.
    pub timestamp: i64,
    pub ahead: Ahead,
    pub data: &'a [u8],
}

/// How long before its time a chunk was sent, in microseconds. Both ends of the range say that
/// nothing was measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ahead(u32);

impl Ahead {
    pub fn new(timestamp: i64, now: i64) -> Self {
        let ahead = timestamp.saturating_sub(now).clamp(0, u32::MAX.into());
        Self(ahead as u32)
    }

    pub fn measured(self) -> Option<u32> {
        (self.0 != 0 && self.0 != u32::MAX).then_some(self.0)
    }
}

/// The bytes before the sound that count for the buffer of a player, with the type.
pub const AUDIO_HEAD: usize = 13;

impl<'a> Audio<'a> {
    /// All that stands before the sound, the type included. Make it as late as possible.
    pub fn head(timestamp: i64, ahead: Ahead) -> [u8; AUDIO_HEAD] {
        let mut head = [AUDIO; AUDIO_HEAD];
        head[1..9].copy_from_slice(&timestamp.to_be_bytes());
        head[9..].copy_from_slice(&ahead.0.to_be_bytes());
        head
    }

    fn read(mut body: &'a [u8]) -> Result<Self> {
        Ok(Self {
            timestamp: i64::from_be_bytes(next(&mut body)?),
            ahead: Ahead(u32::from_be_bytes(next(&mut body)?)),
            data: body,
        })
    }
}

/// Sound from a source (§15.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceAudio<'a> {
    /// When the first sample was taken in, on the clock of the server.
    pub timestamp: i64,
    pub data: &'a [u8],
}

impl<'a> SourceAudio<'a> {
    /// All that stands before the sound, the type included.
    pub fn head(timestamp: i64) -> [u8; 9] {
        let mut head = [SOURCE_AUDIO; 9];
        head[1..].copy_from_slice(&timestamp.to_be_bytes());
        head
    }

    fn read(mut body: &'a [u8]) -> Result<Self> {
        Ok(Self {
            timestamp: i64::from_be_bytes(next(&mut body)?),
            data: body,
        })
    }
}

/// A step of a picture on its way (§18.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtworkStep<'a> {
    /// A picture of so many bytes follows. With 0 the channel is cleared.
    Announce {
        timestamp: i64,
        total: u32,
    },
    Part(&'a [u8]),
    /// Drops the picture that waits or is on its way.
    Cancel,
}

/// The most bytes of a picture in one message.
pub const MAX_PART: usize = MAX_BODY - 1;

impl<'a> ArtworkStep<'a> {
    /// The body, without the type, which is [`ARTWORK`] and the channel. Fails for a part of more
    /// than [`MAX_PART`] bytes: pictures must not come in fragments.
    pub fn write(&self) -> Result<Vec<u8>> {
        Ok(match self {
            Self::Announce { timestamp, total } => {
                let mut body = vec![0b10];
                body.extend(timestamp.to_be_bytes());
                body.extend(total.to_be_bytes());
                body
            }
            Self::Part(data) if data.len() > MAX_PART => return Err(Fault::TOO_LARGE),
            Self::Part(data) => [&[0], *data].concat(),
            Self::Cancel => vec![0b01],
        })
    }

    fn read(body: &'a [u8]) -> Result<Self> {
        if body.len() > MAX_BODY {
            return Err(Fault::BINARY);
        }
        let (&flags, mut rest) = body.split_first().ok_or(Fault::BINARY)?;
        let step = match flags {
            0b00 => return Ok(Self::Part(rest)),
            0b01 => Self::Cancel,
            0b10 => Self::Announce {
                timestamp: i64::from_be_bytes(next(&mut rest)?),
                total: u32::from_be_bytes(next(&mut rest)?),
            },
            _ => return Err(Fault::BINARY),
        };
        if rest.is_empty() {
            Ok(step)
        } else {
            Err(Fault::BINARY)
        }
    }
}

/// Something to show, at its time (§19.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sighting {
    /// On the clock of the server.
    pub timestamp: i64,
    pub what: Seen,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    Loudness(u16),
    Beat { is_downbeat: bool },
    FPeak { hz: u16, amplitude: u16 },
    Spectrum(Vec<u16>),
    Peak { strength: u8 },
}

impl Sighting {
    /// The whole message, the type included.
    pub fn write(&self) -> Vec<u8> {
        let kind = match self.what {
            Seen::Loudness(_) => LOUDNESS,
            Seen::Beat { .. } => BEAT,
            Seen::FPeak { .. } => F_PEAK,
            Seen::Spectrum(_) => SPECTRUM,
            Seen::Peak { .. } => PEAK,
        };
        let mut message = vec![kind];
        message.extend(self.timestamp.to_be_bytes());
        match &self.what {
            Seen::Loudness(value) => message.extend(value.to_be_bytes()),
            Seen::Beat { is_downbeat } => message.push(u8::from(*is_downbeat)),
            Seen::FPeak { hz, amplitude } => {
                message.extend(hz.to_be_bytes());
                message.extend(amplitude.to_be_bytes());
            }
            Seen::Spectrum(bins) => message.extend(bins.iter().flat_map(|bin| bin.to_be_bytes())),
            Seen::Peak { strength } => message.push(*strength),
        }
        message
    }

    fn read(kind: u8, mut body: &[u8]) -> Result<Self> {
        let timestamp = i64::from_be_bytes(next(&mut body)?);
        let what = match kind {
            LOUDNESS => Seen::Loudness(u16::from_be_bytes(next(&mut body)?)),
            BEAT => Seen::Beat {
                is_downbeat: next::<1>(&mut body)?[0] & 1 != 0,
            },
            F_PEAK => Seen::FPeak {
                hz: u16::from_be_bytes(next(&mut body)?),
                amplitude: u16::from_be_bytes(next(&mut body)?),
            },
            SPECTRUM => {
                let (bins, rest) = body.as_chunks();
                body = rest;
                Seen::Spectrum(bins.iter().map(|bin| u16::from_be_bytes(*bin)).collect())
            }
            _ => Seen::Peak {
                strength: next::<1>(&mut body)?[0],
            },
        };
        if body.is_empty() {
            Ok(Self { timestamp, what })
        } else {
            Err(Fault::BINARY)
        }
    }
}

/// What a server gets.
#[derive(Clone, PartialEq, Eq)]
pub enum FromClient<'a> {
    Json(&'a [u8]),
    Audio(SourceAudio<'a>),
}

/// Without what is in it, as that can be a key.
impl std::fmt::Debug for FromClient<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("FromClient(..)")
    }
}

impl<'a> FromClient<'a> {
    /// Whether a type is of use to a server now. What belongs to a role that is not active is
    /// left out, whatever it holds (§10.7). A source can still send for a moment after its role
    /// went, so that belongs to this case too.
    pub fn is_known(kind: u8, active: Set<Role>) -> bool {
        kind == JSON || kind == SOURCE_AUDIO && active.has(Role::Source)
    }

    /// Only for types that [`is_known`](Self::is_known) has let through.
    pub fn read(kind: u8, body: &'a [u8]) -> Result<Self> {
        match kind {
            JSON => Ok(Self::Json(body)),
            SOURCE_AUDIO => SourceAudio::read(body).map(Self::Audio),
            _ => Err(Fault::SEQUENCE),
        }
    }
}

/// What a client gets.
#[derive(Clone, PartialEq, Eq)]
pub enum FromServer<'a> {
    Json(&'a [u8]),
    Audio(Audio<'a>),
    Artwork { channel: u8, step: ArtworkStep<'a> },
    Sighting(Sighting),
}

/// Without what is in it, as that can be a name or a title.
impl std::fmt::Debug for FromServer<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("FromServer(..)")
    }
}

impl<'a> FromServer<'a> {
    /// Whether a type is of use to a client now.
    pub fn is_known(kind: u8, active: Set<Role>) -> bool {
        match kind {
            JSON => true,
            AUDIO => active.has(Role::Player),
            ARTWORK..SOURCE_AUDIO => active.has(Role::Artwork),
            LOUDNESS..=PEAK => active.has(Role::Visualizer),
            _ => false,
        }
    }

    /// Only for types that [`is_known`](Self::is_known) has let through.
    pub fn read(kind: u8, body: &'a [u8]) -> Result<Self> {
        match kind {
            JSON => Ok(Self::Json(body)),
            AUDIO => Audio::read(body).map(Self::Audio),
            ARTWORK..SOURCE_AUDIO => Ok(Self::Artwork {
                channel: kind - ARTWORK,
                step: ArtworkStep::read(body)?,
            }),
            LOUDNESS..=PEAK => Sighting::read(kind, body).map(Self::Sighting),
            _ => Err(Fault::SEQUENCE),
        }
    }
}
