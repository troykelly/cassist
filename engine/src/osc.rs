// SPDX-License-Identifier: Apache-2.0
//! Open Sound Control: messages, bundles, address patterns, and their way over TCP.
//!
//! Written from the public "OpenSoundControl Specification 1.0" of 2002 by Matt Wright,
//! <https://opensoundcontrol.stanford.edu/spec-1_0.html>. The second way over TCP is that of
//! "Features and Future of Open Sound Control version 1.1", NIME 2009, with SLIP, RFC 1055.
//!
//! What Cassist does with it is in [`control`], and the network in [`server`].

pub mod control;
pub mod server;

use std::borrow::Cow;

/// The largest packet that is taken or made. Fits into one datagram.
pub const MAX_PACKET: usize = 65_504;
/// Bundles within bundles.
const MAX_DEPTH: usize = 8;
/// In one packet, over all its bundles. Each can cost a look at everything that there is.
const MAX_MESSAGES: usize = 128;
/// In one message. Some kinds take no room in the packet, but do in memory.
const MAX_ARGS: usize = 64;
/// "Immediately", as a time tag.
const NOW: u64 = 1;

#[derive(Clone, Debug, PartialEq)]
pub enum Arg<'a> {
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Text(Cow<'a, str>),
    Blob(&'a [u8]),
    Bool(bool),
    Nil,
    /// "Infinitum", which is also used as "bang".
    Bang,
}

impl Arg<'_> {
    pub fn number(&self) -> Option<f64> {
        match *self {
            Self::Int(number) => Some(number.into()),
            Self::Long(number) => Some(number as f64),
            Self::Float(number) => Some(number.into()),
            Self::Double(number) => Some(number),
            Self::Bool(is_true) => Some(u8::from(is_true).into()),
            _ => None,
        }
        .filter(|number| number.is_finite())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message<'a> {
    pub address: &'a str,
    pub args: Vec<Arg<'a>>,
}

/// Takes the next `count` bytes, and those that fill them up to a multiple of four.
fn take<'a>(bytes: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
    let (taken, rest) = bytes.split_at_checked(count.checked_next_multiple_of(4)?)?;
    *bytes = rest;
    Some(&taken[..count])
}

fn take_array<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
    take(bytes, N)?.try_into().ok()
}

fn take_text<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let length = bytes.iter().position(|byte| *byte == 0)?;
    Some(&take(bytes, length + 1)?[..length])
}

impl<'a> Message<'a> {
    /// `None` if it is broken, has too many arguments, or some of a kind that is not known
    /// here. Then the whole message has to be ignored.
    fn parse(mut bytes: &'a [u8]) -> Option<Self> {
        let address = std::str::from_utf8(take_text(&mut bytes)?).ok()?;
        if !address.starts_with('/') {
            return None;
        }
        let mut args = Vec::new();
        // Old programs leave out the types. Without arguments nothing is missing then.
        if !bytes.is_empty() {
            let (b',', tags) = take_text(&mut bytes)?.split_first()? else {
                return None;
            };
            if tags.len() > MAX_ARGS {
                return None;
            }
            for tag in tags {
                args.push(match tag {
                    b'i' => Arg::Int(i32::from_be_bytes(take_array(&mut bytes)?)),
                    b'h' => Arg::Long(i64::from_be_bytes(take_array(&mut bytes)?)),
                    b'f' => Arg::Float(f32::from_be_bytes(take_array(&mut bytes)?)),
                    b'd' => Arg::Double(f64::from_be_bytes(take_array(&mut bytes)?)),
                    b's' | b'S' => Arg::Text(String::from_utf8_lossy(take_text(&mut bytes)?)),
                    b'b' => {
                        let length = u32::from_be_bytes(take_array(&mut bytes)?);
                        Arg::Blob(take(&mut bytes, usize::try_from(length).ok()?)?)
                    }
                    b'T' => Arg::Bool(true),
                    b'F' => Arg::Bool(false),
                    b'N' => Arg::Nil,
                    b'I' => Arg::Bang,
                    _ => return None,
                });
            }
        }
        bytes.is_empty().then_some(Self { address, args })
    }

    pub fn write(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(64);
        write_text(&mut bytes, self.address);
        let tags = self.args.iter().map(|arg| match arg {
            Arg::Int(_) => 'i',
            Arg::Long(_) => 'h',
            Arg::Float(_) => 'f',
            Arg::Double(_) => 'd',
            Arg::Text(_) => 's',
            Arg::Blob(_) => 'b',
            Arg::Bool(true) => 'T',
            Arg::Bool(false) => 'F',
            Arg::Nil => 'N',
            Arg::Bang => 'I',
        });
        write_text(
            &mut bytes,
            &std::iter::once(',').chain(tags).collect::<String>(),
        );
        for arg in &self.args {
            match arg {
                Arg::Int(number) => bytes.extend(number.to_be_bytes()),
                Arg::Long(number) => bytes.extend(number.to_be_bytes()),
                Arg::Float(number) => bytes.extend(number.to_be_bytes()),
                Arg::Double(number) => bytes.extend(number.to_be_bytes()),
                Arg::Text(text) => write_text(&mut bytes, text),
                Arg::Blob(blob) => {
                    bytes.extend((blob.len() as u32).to_be_bytes());
                    bytes.extend(*blob);
                    bytes.resize(bytes.len().next_multiple_of(4), 0);
                }
                Arg::Bool(_) | Arg::Nil | Arg::Bang => {}
            }
        }
        bytes
    }
}

/// A zero within the text would end it early, so it ends there.
fn write_text(bytes: &mut Vec<u8>, text: &str) {
    bytes.extend(text.bytes().take_while(|byte| *byte != 0));
    // At least one zero.
    bytes.resize((bytes.len() + 1).next_multiple_of(4), 0);
}

/// Messages that belong together, and when they are due.
#[derive(Clone, Debug, PartialEq)]
pub struct Bundle<'a> {
    /// `None` for at once, else as in NTP: seconds since 1900, times 2^32.
    pub time: Option<u64>,
    pub messages: Vec<Message<'a>>,
}

/// All messages of a packet in their order, together as long as they are due together. A
/// single message is a bundle of one. Broken messages are left out; `None` if the packet
/// itself is broken, or has too many messages.
pub fn parse(packet: &[u8]) -> Option<Vec<Bundle<'_>>> {
    let mut bundles = Vec::new();
    if packet.first() == Some(&b'/') {
        let messages = vec![Message::parse(packet)?];
        bundles.push(Bundle {
            time: None,
            messages,
        });
    } else {
        parse_bundle(packet, 0, None, &mut bundles)?;
    }
    Some(bundles)
}

/// Nothing is due before the bundle around it.
fn parse_bundle<'a>(
    mut bytes: &'a [u8],
    depth: usize,
    around: Option<u64>,
    bundles: &mut Vec<Bundle<'a>>,
) -> Option<()> {
    if take(&mut bytes, 8)? != b"#bundle\0" || depth == MAX_DEPTH {
        return None;
    }
    let time = u64::from_be_bytes(take_array(&mut bytes)?);
    let time = (time != NOW).then_some(time).max(around);
    while !bytes.is_empty() {
        let size = u32::from_be_bytes(take_array(&mut bytes)?);
        let element = take(&mut bytes, usize::try_from(size).ok()?)?;
        if element.first() != Some(&b'/') {
            parse_bundle(element, depth + 1, time, bundles)?;
            continue;
        }
        let count: usize = bundles.iter().map(|bundle| bundle.messages.len()).sum();
        if count == MAX_MESSAGES {
            return None;
        }
        let Some(message) = Message::parse(element) else {
            continue;
        };
        match bundles.last_mut().filter(|last| last.time == time) {
            Some(last) => last.messages.push(message),
            None => bundles.push(Bundle {
                time,
                messages: vec![message],
            }),
        }
    }
    Some(())
}

/// Longest part of an address that can match, and longest pattern for one.
pub const MAX_NAME: usize = 64;
const MAX_PATTERN: usize = 256;

/// Whether one part of an address pattern, without slashes, matches one part of an address.
/// Its time grows only with the product of both lengths.
pub fn matches(pattern: &str, name: &str) -> bool {
    let (pattern, name) = (pattern.as_bytes(), name.as_bytes());
    if name.len() > MAX_NAME || pattern.len() > MAX_PATTERN {
        return false;
    }
    // As nearly always.
    if !pattern.iter().any(|byte| b"?*[{".contains(byte)) {
        return pattern == name;
    }
    // Bit n: the pattern so far can match the first n bytes.
    let mut reached: u128 = 1;
    let step = |reached: u128, takes: &dyn Fn(u8) -> bool| {
        let fits = |(at, byte): (usize, &u8)| u128::from(takes(*byte)) << at;
        (reached & name.iter().enumerate().map(fits).sum::<u128>()) << 1
    };
    let mut rest = pattern;
    while let [first, after @ ..] = rest {
        rest = after;
        reached = match first {
            b'?' => step(reached, &|_| true),
            // Everything from the lowest bit on.
            b'*' => reached | reached.wrapping_neg(),
            b'[' | b'{' => {
                let end = if *first == b'[' { b']' } else { b'}' };
                let Some(length) = after.iter().position(|byte| *byte == end) else {
                    return false;
                };
                let inside = &after[..length];
                rest = &after[length + 1..];
                if *first == b'[' {
                    step(reached, &|byte| is_in_list(inside, byte))
                } else {
                    let one = |word: &[u8]| {
                        word.iter().fold(reached, |reached, wanted| {
                            step(reached, &|byte| byte == *wanted)
                        })
                    };
                    inside
                        .split(|byte| *byte == b',')
                        .fold(0, |all, word| all | one(word))
                }
            }
            wanted => step(reached, &|byte| byte == *wanted),
        };
        if reached == 0 {
            return false;
        }
    }
    reached >> name.len() & 1 == 1
}

fn is_in_list(list: &[u8], byte: u8) -> bool {
    let (list, is_wanted) = match list {
        [b'!', list @ ..] => (list, false),
        _ => (list, true),
    };
    let mut rest = list;
    let mut is_there = false;
    while let [first, after @ ..] = rest {
        rest = after;
        if let [b'-', last, after @ ..] = after {
            is_there |= (first.min(last)..=first.max(last)).contains(&&byte);
            rest = after;
        } else {
            is_there |= *first == byte;
        }
    }
    is_there == is_wanted
}

const END: u8 = 0xc0;
const ESCAPE: u8 = 0xdb;
const ESCAPED_END: u8 = 0xdc;
const ESCAPED_ESCAPE: u8 = 0xdd;

/// How packets follow each other over TCP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framing {
    /// Its size as `int32` before each, as in version 1.0.
    Size,
    /// SLIP, as in version 1.1.
    Slip,
}

impl Framing {
    pub fn wrap(self, packet: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(packet.len() + 8);
        match self {
            Self::Size => {
                bytes.extend((packet.len() as u32).to_be_bytes());
                bytes.extend(packet);
            }
            Self::Slip => {
                bytes.push(END);
                for byte in packet {
                    match *byte {
                        END => bytes.extend([ESCAPE, ESCAPED_END]),
                        ESCAPE => bytes.extend([ESCAPE, ESCAPED_ESCAPE]),
                        byte => bytes.push(byte),
                    }
                }
                bytes.push(END);
            }
        }
        bytes
    }
}

/// Finds the packets in what comes over one TCP connection.
#[derive(Default)]
pub struct Unwrapper {
    framing: Option<Framing>,
    bytes: Vec<u8>,
    is_escaped: bool,
}

/// What came is neither of both, or too long. Nothing after it can be found any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lost;

impl Unwrapper {
    /// As the other side does it. `None` before anything came. The first byte tells: a size
    /// that is allowed begins with zero.
    pub fn framing(&self) -> Option<Framing> {
        self.framing
    }

    pub fn take(&mut self, bytes: &[u8], packet: impl FnMut(&[u8])) -> Result<(), Lost> {
        let Some(first) = bytes.first() else {
            return Ok(());
        };
        let framing = *self.framing.get_or_insert(match first {
            0 => Framing::Size,
            _ => Framing::Slip,
        });
        match framing {
            Framing::Size => self.take_sized(bytes, packet),
            Framing::Slip => self.take_slip(bytes, packet),
        }
    }

    fn take_sized(&mut self, mut bytes: &[u8], mut packet: impl FnMut(&[u8])) -> Result<(), Lost> {
        while !bytes.is_empty() {
            let have = self.bytes.len();
            let wanted = match self.bytes.first_chunk() {
                Some(size) => 4 + u32::from_be_bytes(*size) as usize,
                None => 4,
            };
            if wanted > 4 + MAX_PACKET {
                return Err(Lost);
            }
            let (part, rest) = bytes.split_at(bytes.len().min(wanted - have));
            bytes = rest;
            self.bytes.extend_from_slice(part);
            // With only its size, an empty packet is complete too.
            let is_empty = self.bytes == [0; 4];
            if self.bytes.len() == wanted && (wanted > 4 || is_empty) {
                packet(&self.bytes[4..]);
                self.bytes.clear();
            }
        }
        // Too long is known as soon as the size is there.
        match self.bytes.first_chunk() {
            Some(size) if u32::from_be_bytes(*size) as usize > MAX_PACKET => Err(Lost),
            _ => Ok(()),
        }
    }

    fn take_slip(&mut self, mut bytes: &[u8], mut packet: impl FnMut(&[u8])) -> Result<(), Lost> {
        while let Some(&first) = bytes.first() {
            if std::mem::take(&mut self.is_escaped) {
                self.bytes.push(match first {
                    ESCAPED_END => END,
                    ESCAPED_ESCAPE => ESCAPE,
                    _ => return Err(Lost),
                });
                bytes = &bytes[1..];
                continue;
            }
            // Up to the next byte with a meaning.
            let plain = bytes.iter().position(|byte| matches!(*byte, END | ESCAPE));
            let (plain, rest) = bytes.split_at(plain.unwrap_or(bytes.len()));
            if self.bytes.len() + plain.len() > MAX_PACKET {
                return Err(Lost);
            }
            self.bytes.extend_from_slice(plain);
            bytes = rest.get(1..).unwrap_or_default();
            match rest.first() {
                Some(&ESCAPE) => self.is_escaped = true,
                // Between two packets there can be one or two of them.
                Some(_) if !self.bytes.is_empty() => {
                    packet(&self.bytes);
                    self.bytes.clear();
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
