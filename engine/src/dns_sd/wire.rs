// SPDX-License-Identifier: Apache-2.0
//! DNS message reading and writing (RFC 1035) for the records DNS-SD uses.

use std::{
    collections::HashMap,
    net::{Ipv4Addr, Ipv6Addr},
};

pub(super) const A: u16 = 1;
pub(super) const PTR: u16 = 12;
pub(super) const TXT: u16 = 16;
pub(super) const AAAA: u16 = 28;
pub(super) const SRV: u16 = 33;
pub(super) const NSEC: u16 = 47;
pub(super) const ANY: u16 = 255;
/// Bounds the work one datagram can cause.
const MAX_RECORDS: usize = 512;

/// The datagram is not a DNS message we can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Malformed;

/// A domain name without the root label. Compares ASCII letters without case. One block of
/// memory: each label with its length in front, as in a message.
#[derive(Clone, Debug, Default)]
pub(super) struct Name(Vec<u8>);

impl Name {
    /// Each label has 1 to 63 bytes.
    pub fn new<'a>(labels: impl IntoIterator<Item = &'a str>) -> Self {
        let mut bytes = Vec::with_capacity(64);
        for label in labels {
            bytes.push(label.len() as u8);
            bytes.extend(label.as_bytes());
        }
        Self(bytes)
    }

    /// `prefix` in front of this name.
    pub fn under(&self, prefix: &[&str]) -> Self {
        let mut name = Self::new(prefix.iter().copied());
        name.0.extend(&self.0);
        name
    }

    /// Length bytes are below 64 and so never look like letters.
    pub fn key(&self) -> Vec<u8> {
        self.0.to_ascii_lowercase()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether it can be `parent` or a name below it. Quick, and seldom wrong.
    pub fn ends_like(&self, parent: &Name) -> bool {
        let start = self.0.len().checked_sub(parent.0.len());
        start.is_some_and(|start| self.0[start..].eq_ignore_ascii_case(&parent.0))
    }

    /// The first label, if the rest of the name is `parent`.
    pub fn child_of(&self, parent: &Name) -> Option<String> {
        let (len, rest) = self.0.split_first()?;
        let (first, rest) = rest.split_at_checked(usize::from(*len))?;
        rest.eq_ignore_ascii_case(&parent.0)
            .then(|| String::from_utf8(first.to_vec()).ok())
            .flatten()
    }

    pub fn text(&self) -> String {
        let (mut text, mut rest) = (String::new(), &self.0[..]);
        while let Some((len, tail)) = rest.split_first() {
            let (label, tail) = tail.split_at(usize::from(*len));
            if !text.is_empty() {
                text.push('.');
            }
            text.push_str(&String::from_utf8_lossy(label));
            rest = tail;
        }
        text
    }
}

impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}
impl Eq for Name {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Data {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Ptr(Name),
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: Name,
    },
    Txt(Vec<Vec<u8>>),
    /// The name has only records of these types, given in rising order, all below 256
    /// (RFC 6762, section 6.1).
    Nsec(Name, Vec<u16>),
    Other(u16, Vec<u8>),
}

impl Data {
    pub fn kind(&self) -> u16 {
        match self {
            Self::A(_) => A,
            Self::Aaaa(_) => AAAA,
            Self::Ptr(_) => PTR,
            Self::Srv { .. } => SRV,
            Self::Txt(_) => TXT,
            Self::Nsec(..) => NSEC,
            Self::Other(kind, _) => *kind,
        }
    }

    /// Uncompressed, also for comparing simultaneous probes (RFC 6762, 8.2).
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::A(ip) => out.extend(ip.octets()),
            Self::Aaaa(ip) => out.extend(ip.octets()),
            Self::Ptr(name) => plain_name(name, &mut out),
            Self::Srv {
                priority,
                weight,
                port,
                target,
            } => {
                for value in [priority, weight, port] {
                    out.extend(value.to_be_bytes());
                }
                plain_name(target, &mut out);
            }
            // An empty TXT record holds one empty string (RFC 6763, 6.1).
            Self::Txt(strings) if strings.is_empty() => out.push(0),
            Self::Txt(strings) => {
                for s in strings {
                    out.push(s.len() as u8);
                    out.extend(s);
                }
            }
            Self::Nsec(name, kinds) => {
                plain_name(name, &mut out);
                type_bits(kinds, &mut out);
            }
            Self::Other(_, bytes) => out.extend(bytes),
        }
        out
    }
}

/// One block of bits (RFC 4034, section 4.1.2).
fn type_bits(kinds: &[u16], out: &mut Vec<u8>) {
    let mut bits = Vec::new();
    for kind in kinds {
        let at = usize::from(kind / 8);
        if bits.len() <= at {
            bits.resize(at + 1, 0);
        }
        bits[at] |= 0x80 >> (kind % 8);
    }
    out.extend([0, bits.len() as u8]);
    out.extend(bits);
}

fn read_type_bits(raw: &[u8]) -> Option<Vec<u16>> {
    let [0, len @ 1..=32, bits @ ..] = raw else {
        return None;
    };
    (bits.len() == usize::from(*len)).then(|| {
        let set = |kind: &u16| bits[usize::from(kind / 8)] & (0x80 >> (kind % 8)) != 0;
        (0..bits.len() as u16 * 8).filter(set).collect()
    })
}

fn plain_name(name: &Name, out: &mut Vec<u8>) {
    out.extend(&name.0);
    out.push(0);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Record {
    pub name: Name,
    /// mDNS: "forget what you knew under this name and type".
    pub flush: bool,
    pub ttl: u32,
    pub data: Data,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Question {
    pub name: Name,
    pub kind: u16,
    /// mDNS: the answer may come by unicast.
    pub unicast: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Message {
    pub id: u16,
    pub response: bool,
    pub recursion: bool,
    pub truncated: bool,
    pub code: u8,
    pub questions: Vec<Question>,
    pub answers: Vec<Record>,
    pub authority: Vec<Record>,
    pub additional: Vec<Record>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> Result<u8, Malformed> {
        let byte = *self.bytes.get(self.at).ok_or(Malformed)?;
        self.at += 1;
        Ok(byte)
    }
    fn u16(&mut self) -> Result<u16, Malformed> {
        Ok(u16::from_be_bytes([self.u8()?, self.u8()?]))
    }
    fn u32(&mut self) -> Result<u32, Malformed> {
        Ok(u32::from(self.u16()?) << 16 | u32::from(self.u16()?))
    }

    fn name(&mut self) -> Result<Name, Malformed> {
        let mut name = Vec::new();
        let (mut at, mut end, mut jumps) = (self.at, None, 0);
        loop {
            let len = usize::from(*self.bytes.get(at).ok_or(Malformed)?);
            match len {
                0 => break,
                1..=63 => {
                    let label = self.bytes.get(at..at + 1 + len).ok_or(Malformed)?;
                    name.extend(label);
                    // 255 bytes and the zero at the end (RFC 6762, appendix C).
                    if name.len() > 255 {
                        return Err(Malformed);
                    }
                    at += 1 + len;
                }
                192.. => {
                    let low = usize::from(*self.bytes.get(at + 1).ok_or(Malformed)?);
                    let target = (len & 0x3f) << 8 | low;
                    // Only backwards, so that this ends, and soon: no name has more labels.
                    jumps += 1;
                    if target >= at || jumps > 127 {
                        return Err(Malformed);
                    }
                    end.get_or_insert(at + 2);
                    at = target;
                }
                _ => return Err(Malformed),
            }
        }
        self.at = end.unwrap_or(at + 1);
        Ok(Name(name))
    }

    fn record(&mut self) -> Result<Option<Record>, Malformed> {
        let name = self.name()?;
        let (kind, class, ttl) = (self.u16()?, self.u16()?, self.u32()?);
        let len = usize::from(self.u16()?);
        let end = self.at + len;
        let raw = self.bytes.get(self.at..end).ok_or(Malformed)?;
        let data = match kind {
            A => Data::A(<[u8; 4]>::try_from(raw).map_err(|_| Malformed)?.into()),
            AAAA => Data::Aaaa(<[u8; 16]>::try_from(raw).map_err(|_| Malformed)?.into()),
            PTR => Data::Ptr(self.name()?),
            SRV => Data::Srv {
                priority: self.u16()?,
                weight: self.u16()?,
                port: self.u16()?,
                target: self.name()?,
            },
            TXT => {
                let (mut strings, mut rest) = (Vec::new(), raw);
                while let Some((&n, tail)) = rest.split_first() {
                    let (s, tail) = tail.split_at_checked(usize::from(n)).ok_or(Malformed)?;
                    if !s.is_empty() {
                        strings.push(s.to_vec());
                    }
                    rest = tail;
                }
                Data::Txt(strings)
            }
            // One that we cannot read must not spoil the rest of the message.
            NSEC => self
                .name()
                .ok()
                .and_then(|name| {
                    let kinds = read_type_bits(self.bytes.get(self.at..end)?)?;
                    Some(Data::Nsec(name, kinds))
                })
                .unwrap_or_else(|| Data::Other(kind, raw.to_vec())),
            _ => Data::Other(kind, raw.to_vec()),
        };
        if matches!(kind, PTR | SRV) && self.at != end {
            return Err(Malformed);
        }
        self.at = end;
        Ok((class & 0x7fff == 1).then_some(Record {
            name,
            flush: class & 0x8000 != 0,
            ttl,
            data,
        }))
    }
}

impl Message {
    pub fn read(bytes: &[u8]) -> Result<Self, Malformed> {
        let mut r = Reader { bytes, at: 0 };
        let id = r.u16()?;
        let flags = r.u16()?;
        if flags & 0x7800 != 0 {
            return Err(Malformed);
        }
        let counts = [r.u16()?, r.u16()?, r.u16()?, r.u16()?].map(usize::from);
        if counts.iter().sum::<usize>() > MAX_RECORDS {
            return Err(Malformed);
        }
        let mut message = Self {
            id,
            response: flags & 0x8000 != 0,
            truncated: flags & 0x0200 != 0,
            recursion: flags & 0x0100 != 0,
            code: (flags & 0xf) as u8,
            ..Self::default()
        };
        for _ in 0..counts[0] {
            let (name, kind, class) = (r.name()?, r.u16()?, r.u16()?);
            if matches!(class & 0x7fff, 1 | 255) {
                message.questions.push(Question {
                    name,
                    kind,
                    unicast: class & 0x8000 != 0,
                });
            }
        }
        for (count, section) in counts[1..].iter().zip([
            &mut message.answers,
            &mut message.authority,
            &mut message.additional,
        ]) {
            for _ in 0..*count {
                section.extend(r.record()?);
            }
        }
        Ok(message)
    }

    pub fn write(&self) -> Vec<u8> {
        let mut w = Writer {
            out: Vec::with_capacity(512),
            names: HashMap::new(),
        };
        // The authoritative bit is set in multicast answers (RFC 6762, 18.4).
        let flags = (u16::from(self.response) * 0x8400)
            | (u16::from(self.truncated) * 0x0200)
            | (u16::from(self.recursion) * 0x0100)
            | u16::from(self.code & 0xf);
        w.u16(self.id);
        w.u16(flags);
        for n in [
            self.questions.len(),
            self.answers.len(),
            self.authority.len(),
            self.additional.len(),
        ] {
            w.u16(n as u16);
        }
        for q in &self.questions {
            w.name(&q.name);
            w.u16(q.kind);
            w.u16(1 | u16::from(q.unicast) << 15);
        }
        for r in self
            .answers
            .iter()
            .chain(&self.authority)
            .chain(&self.additional)
        {
            w.name(&r.name);
            w.u16(r.data.kind());
            w.u16(1 | u16::from(r.flush) << 15);
            w.out.extend(r.ttl.to_be_bytes());
            let at = w.out.len();
            w.u16(0);
            match &r.data {
                Data::Ptr(name) => w.name(name),
                // Never for simple resolvers, the only ones who get their question back
                // (section 18.14).
                Data::Srv { target, .. } if !self.response || self.questions.is_empty() => {
                    let bytes = r.data.bytes();
                    w.out.extend(&bytes[..6]);
                    w.name(target);
                }
                Data::Nsec(name, kinds) => {
                    w.name(name);
                    type_bits(kinds, &mut w.out);
                }
                data => w.out.extend(data.bytes()),
            }
            let len = (w.out.len() - at - 2) as u16;
            w.out[at..at + 2].copy_from_slice(&len.to_be_bytes());
        }
        w.out
    }
}

struct Writer {
    out: Vec<u8>,
    names: HashMap<Vec<u8>, u16>,
}

impl Writer {
    fn u16(&mut self, value: u16) {
        self.out.extend(value.to_be_bytes());
    }

    fn name(&mut self, name: &Name) {
        let mut suffix = &name.0[..];
        while let Some(len) = suffix.first() {
            if let Some(&at) = self.names.get(suffix) {
                self.u16(0xc000 | at);
                return;
            }
            if self.out.len() < 0x4000 {
                self.names.insert(suffix.to_vec(), self.out.len() as u16);
            }
            let (label, rest) = suffix.split_at(1 + usize::from(*len));
            self.out.extend(label);
            suffix = rest;
        }
        self.out.push(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Message {
        let service = Name::new(["_nmos-node", "_tcp", "local"]);
        let instance = service.under(&["Büro (2).x"]);
        Message {
            response: true,
            answers: vec![
                Record {
                    name: service,
                    flush: false,
                    ttl: 4500,
                    data: Data::Ptr(instance.clone()),
                },
                Record {
                    name: instance.clone(),
                    flush: true,
                    ttl: 120,
                    data: Data::Srv {
                        priority: 0,
                        weight: 0,
                        port: 8080,
                        target: Name::new(["host", "local"]),
                    },
                },
                Record {
                    name: instance,
                    flush: true,
                    ttl: 4500,
                    data: Data::Txt(vec![b"api_ver=v1.3".to_vec()]),
                },
            ],
            ..Message::default()
        }
    }

    #[test]
    fn round_trip_with_compression() {
        let message = sample();
        let bytes = message.write();
        assert_eq!(Message::read(&bytes), Ok(message));
        let text = b"_nmos-node";
        assert_eq!(bytes.windows(text.len()).filter(|w| w == text).count(), 1);
    }

    #[test]
    fn the_longest_name_is_read() {
        let label = "x".repeat(63);
        let mut name = Name::new([label.as_str(); 3]);
        name = name.under(&["y".repeat(62).as_str()]);
        let message = |name| Message {
            questions: vec![Question {
                name,
                kind: PTR,
                unicast: false,
            }],
            ..Message::default()
        };
        // 255 bytes and the zero at the end.
        let long = message(name.clone());
        assert_eq!(Message::read(&long.write()), Ok(long));
        let longer = Name::new([label.as_str(); 4]);
        assert_eq!(Message::read(&message(longer).write()), Err(Malformed));
    }

    #[test]
    fn a_long_way_to_a_name_is_refused() {
        // Pointers that each lead to the one before, and at last to a name.
        let mut bytes = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for jumps in [100_u16, 1_000] {
            bytes.truncate(12);
            bytes.extend([1, b'a', 0]);
            let mut last = 12_u16;
            for _ in 0..jumps {
                let at = bytes.len() as u16;
                bytes.extend((0xc000 | last).to_be_bytes());
                last = at;
            }
            let mut reader = Reader {
                bytes: &bytes,
                at: usize::from(last),
            };
            assert_eq!(reader.name().is_ok(), jumps < 128);
        }
    }

    #[test]
    fn missing_types_are_read_and_written() {
        let name = Name::new(["host", "local"]);
        let record = |data| Record {
            name: name.clone(),
            flush: true,
            ttl: 120,
            data,
        };
        let mut message = Message {
            response: true,
            answers: vec![record(Data::Nsec(name.clone(), vec![A, AAAA]))],
            ..Message::default()
        };
        assert_eq!(Message::read(&message.write()), Ok(message.clone()));
        // Another form is not understood, but the rest of the message is.
        message.answers = vec![
            record(Data::Other(NSEC, vec![0, 1, 1, 0x40])),
            record(Data::A(Ipv4Addr::LOCALHOST)),
        ];
        assert_eq!(Message::read(&message.write()), Ok(message));
    }

    #[test]
    fn damaged_messages_end() {
        let bytes = sample().write();
        for end in 0..bytes.len() {
            assert_eq!(Message::read(&bytes[..end]), Err(Malformed));
        }
        for at in 0..bytes.len() {
            for bit in 0..8 {
                let mut damaged = bytes.clone();
                damaged[at] ^= 1 << bit;
                let _ = Message::read(&damaged);
            }
        }
        // A name that points at itself.
        let mut looped = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xc0, 12];
        looped.extend([0, 12, 0, 1]);
        assert_eq!(Message::read(&looped), Err(Malformed));
    }

    #[test]
    fn names_ignore_ascii_case_only() {
        assert_eq!(Name::new(["Host", "LOCAL"]), Name::new(["host", "local"]));
        assert_ne!(Name::new(["É"]), Name::new(["é"]));
    }
}
