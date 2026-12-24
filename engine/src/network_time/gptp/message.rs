// SPDX-License-Identifier: Apache-2.0
//! The messages, as far as a clock that only follows needs them.

use super::super::message::Port;

/// Every message goes to this group, and no switch passes it on by itself.
pub(super) const GROUP: [u8; 6] = [0x01, 0x80, 0xc2, 0, 0, 0x0e];
pub(super) const PROTOCOL: u16 = 0x88f7;

const HEADER: usize = 34;
/// A question about the distance, its answer, and the message with the time of that answer.
pub(super) const PEER_BYTES: usize = 54;
type PeerMessage = [u8; PEER_BYTES];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Body {
    /// Its time comes in the follow-up.
    Sync,
    FollowUp {
        /// Of the grandmaster, in ns.
        time: i128,
        /// By how much the grandmaster runs faster than whoever sent this, in 2^-41.
        rate: i32,
        /// Counts the jumps of the grandmaster's time.
        jumps: u16,
    },
    Announce(Announce),
    /// How far is it to you?
    Question,
    /// When the question arrived, by the clock of the neighbour.
    Answer {
        arrived: i128,
        to: Port,
    },
    /// When the answer left, by the same clock.
    AnswerFollowUp {
        left: i128,
        to: Port,
    },
}

/// What the neighbour says about the grandmaster.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Announce {
    pub(super) grandmaster: [u8; 8],
    pub(super) utc_offset: Option<i16>,
    pub(super) is_tai: bool,
    pub(super) time_traceable: bool,
    pub(super) frequency_traceable: bool,
    pub(super) accuracy: u8,
    pub(super) steps: u16,
    /// The clocks that the message passed. Those beyond the first ones are only counted.
    pub(super) path: [[u8; 8]; MOST_PATH],
    pub(super) path_length: usize,
}

/// More switches in a row than any network for sound has.
pub(super) const MOST_PATH: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Message {
    pub(super) domain: u8,
    pub(super) from: Port,
    pub(super) sequence: u16,
    /// In ns, rounded down.
    pub(super) correction: i64,
    /// Seconds between two of its kind, as a power of two.
    pub(super) interval: i8,
    pub(super) body: Body,
}

fn array<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..)?.first_chunk().copied()
}

fn port(bytes: &[u8], at: usize) -> Option<Port> {
    Some(Port {
        clock: array(bytes, at)?,
        number: array(bytes, at + 8).map(u16::from_be_bytes)?,
    })
}

fn time(bytes: &[u8], at: usize) -> Option<i128> {
    let [a, b, c, d, e, f] = array(bytes, at)?;
    let seconds = u64::from_be_bytes([0, 0, a, b, c, d, e, f]);
    let ns = array(bytes, at + 6).map(u32::from_be_bytes)?;
    (ns < 1_000_000_000).then(|| i128::from(seconds) * 1_000_000_000 + i128::from(ns))
}

/// What the standard adds to each follow-up: rate and jumps of the grandmaster.
fn grandmaster(mut rest: &[u8]) -> Option<(i32, u16)> {
    loop {
        let kind: [u8; 2] = array(rest, 0)?;
        let length = array(rest, 2).map(u16::from_be_bytes)?;
        let value = rest.get(4..4 + usize::from(length))?;
        if kind == [0, 3] && value.get(..6)? == [0, 0x80, 0xc2, 0, 0, 1] && value.len() >= 28 {
            let rate = array(value, 6).map(i32::from_be_bytes)?;
            return Some((rate, array(value, 10).map(u16::from_be_bytes)?));
        }
        rest = rest.get(4 + usize::from(length)..)?;
    }
}

fn announce(bytes: &[u8]) -> Option<Announce> {
    let more = *bytes.get(7)?;
    let mut path = [[0; 8]; MOST_PATH];
    let mut path_length = 0;
    let mut rest = bytes.get(64..)?;
    while let (Some(kind), Some(length)) = (array(rest, 0), array(rest, 2)) {
        let length = usize::from(u16::from_be_bytes(length));
        let value = rest.get(4..4 + length)?;
        if kind == [0, 8] {
            let clocks = value.as_chunks::<8>().0;
            path_length = clocks.len();
            for (to, clock) in path.iter_mut().zip(clocks) {
                *to = *clock;
            }
        }
        rest = &rest[4 + length..];
    }
    let offset = array(bytes, 44).map(i16::from_be_bytes)?;
    Some(Announce {
        grandmaster: array(bytes, 53)?,
        utc_offset: (more & 4 != 0).then_some(offset),
        is_tai: more & 8 != 0,
        time_traceable: more & 0x10 != 0,
        frequency_traceable: more & 0x20 != 0,
        accuracy: *bytes.get(49)?,
        steps: array(bytes, 61).map(u16::from_be_bytes)?,
        path,
        path_length,
    })
}

impl Message {
    /// `bytes` begin after the Ethernet header, and can have padding behind them. `None` for
    /// another protocol or kind, and for a damaged message.
    pub(super) fn read(bytes: &[u8]) -> Option<Self> {
        let [kind, version, high, low, domain, _, flags, ..] = *bytes else {
            return None;
        };
        // The upper half of the first byte tells it from PTP.
        if kind >> 4 != 1 || version & 0x0f != 2 {
            return None;
        }
        let bytes = bytes.get(..usize::from(u16::from_be_bytes([high, low])))?;
        const TWO_STEPS: u8 = 2;
        let body = match kind & 0x0f {
            // With one step, the time would be in the message itself. The first edition of the
            // standard does not know that, and no one may send it unasked.
            0 if flags & TWO_STEPS != 0 => Body::Sync,
            2 => {
                bytes.get(PEER_BYTES - 1)?;
                Body::Question
            }
            3 if flags & TWO_STEPS != 0 => Body::Answer {
                arrived: time(bytes, HEADER)?,
                to: port(bytes, 44)?,
            },
            8 => {
                let (rate, jumps) = grandmaster(bytes.get(44..)?)?;
                let time = time(bytes, HEADER)?;
                Body::FollowUp { time, rate, jumps }
            }
            10 => Body::AnswerFollowUp {
                left: time(bytes, HEADER)?,
                to: port(bytes, 44)?,
            },
            11 => Body::Announce(announce(bytes)?),
            _ => return None,
        };
        Some(Self {
            domain,
            from: port(bytes, 20)?,
            sequence: array(bytes, 30).map(u16::from_be_bytes)?,
            correction: array(bytes, 8).map(i64::from_be_bytes)? >> 16,
            interval: i8::from_be_bytes(array(bytes, HEADER - 1)?),
            body,
        })
    }
}

fn peer(kind: u8, flags: u8, interval: i8, from: Port, sequence: u16) -> PeerMessage {
    let mut bytes = [0; PEER_BYTES];
    bytes[..4].copy_from_slice(&[0x10 | kind, 2, 0, PEER_BYTES as u8]);
    bytes[6] = flags;
    bytes[20..28].copy_from_slice(&from.clock);
    bytes[28..30].copy_from_slice(&from.number.to_be_bytes());
    bytes[30..32].copy_from_slice(&sequence.to_be_bytes());
    bytes[32] = 5;
    bytes[33] = interval as u8;
    bytes
}

/// One is asked each second. Its own time is not in it.
pub(super) fn question(from: Port, sequence: u16) -> PeerMessage {
    peer(2, 0, 0, from, sequence)
}

fn put(mut bytes: PeerMessage, ns: u64, to: Port) -> PeerMessage {
    bytes[34..40].copy_from_slice(&(ns / 1_000_000_000).to_be_bytes()[2..]);
    bytes[40..44].copy_from_slice(&((ns % 1_000_000_000) as u32).to_be_bytes());
    bytes[44..52].copy_from_slice(&to.clock);
    bytes[52..].copy_from_slice(&to.number.to_be_bytes());
    bytes
}

/// `arrived` is when the question came, by the clock of this side.
pub(super) fn answer(from: Port, asked: &Message, arrived: u64) -> PeerMessage {
    put(peer(3, 2, 0x7f, from, asked.sequence), arrived, asked.from)
}

/// `left` is when the answer went out, by the same clock.
pub(super) fn answer_follow_up(from: Port, asked: &Message, left: u64) -> PeerMessage {
    put(peer(10, 0, 0x7f, from, asked.sequence), left, asked.from)
}

/// Messages as a switch sends them.
#[cfg(test)]
pub(super) mod made_up {
    use super::*;

    pub(in super::super) fn sync(from: Port, sequence: u16) -> Vec<u8> {
        let mut bytes = peer(0, 2, -3, from, sequence)[..44].to_vec();
        bytes[3] = 44;
        bytes
    }

    pub(in super::super) fn follow_up(
        from: Port,
        sequence: u16,
        time: u64,
        correction: i64,
        (rate, jumps): (i32, u16),
    ) -> Vec<u8> {
        let mut bytes = put(peer(8, 0, -3, from, sequence), time, from)[..44].to_vec();
        bytes[3] = 76;
        bytes[8..16].copy_from_slice(&(correction << 16).to_be_bytes());
        bytes.extend_from_slice(&[0, 3, 0, 28, 0, 0x80, 0xc2, 0, 0, 1]);
        bytes.extend_from_slice(&rate.to_be_bytes());
        bytes.extend_from_slice(&jumps.to_be_bytes());
        bytes.extend_from_slice(&[0; 16]);
        bytes
    }

    pub(in super::super) fn announce(from: Port, grandmaster: u8, path: &[[u8; 8]]) -> Vec<u8> {
        let mut bytes = peer(11, 0, 0, from, 1)[..34].to_vec();
        bytes[7] = 0x3c;
        bytes.extend_from_slice(&[0; 10]);
        bytes.extend_from_slice(&37_i16.to_be_bytes());
        bytes.extend_from_slice(&[0, 248, 6, 0x21, 0x4e, 0x5d, 248]);
        bytes.extend_from_slice(&[grandmaster; 8]);
        bytes.extend_from_slice(&[0, path.len() as u8, 0x20, 0, 8, 0, 8 * path.len() as u8]);
        bytes.extend_from_slice(&path.concat());
        bytes[3] = bytes.len() as u8;
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Port = Port {
        clock: [1, 2, 3, 0xff, 0xfe, 4, 5, 6],
        number: 1,
    };
    const TWO: Port = Port {
        clock: [9; 8],
        number: 0x0203,
    };

    /// As a switch sends it, with what the standard adds.
    fn follow_up(extra: &[u8]) -> Vec<u8> {
        let mut bytes = put(peer(8, 0, -3, TWO, 77), 5_000_000_123, ONE)[..44].to_vec();
        bytes[8..16].copy_from_slice(&(250_i64 << 16).to_be_bytes());
        bytes.extend_from_slice(extra);
        bytes.extend_from_slice(&[0, 3, 0, 28, 0, 0x80, 0xc2, 0, 0, 1]);
        bytes.extend_from_slice(&(-7_i32).to_be_bytes());
        bytes.extend_from_slice(&3_u16.to_be_bytes());
        bytes.extend_from_slice(&[0; 16]);
        let length = bytes.len() as u16;
        bytes[2..4].copy_from_slice(&length.to_be_bytes());
        bytes
    }

    #[test]
    fn what_is_written_has_the_layout_of_the_standard_and_is_read_back() {
        let question = question(ONE, 0x0102);
        assert_eq!(question[..8], [0x12, 2, 0, 54, 0, 0, 0, 0]);
        let end = [1, 2, 3, 0xff, 0xfe, 4, 5, 6, 0, 1, 1, 2, 5, 0];
        assert_eq!(question[20..34], end);
        assert_eq!(question[34..], [0; 20]);
        let asked = Message::read(&question).unwrap();
        assert_eq!(
            (asked.from, asked.sequence, asked.body),
            (ONE, 0x0102, Body::Question)
        );

        let ns = 1_800_000_000_123_456_789;
        let bytes = answer(TWO, &asked, ns);
        assert_eq!((bytes[0], bytes[6], bytes[33]), (0x13, 2, 0x7f));
        let read = Message::read(&bytes).unwrap();
        let (arrived, to) = (i128::from(ns), ONE);
        assert_eq!((read.from, read.sequence), (TWO, 0x0102));
        assert_eq!(read.body, Body::Answer { arrived, to });
        let bytes = answer_follow_up(TWO, &asked, ns);
        assert_eq!((bytes[0], bytes[6]), (0x1a, 0));
        let left = arrived;
        assert_eq!(
            Message::read(&bytes).unwrap().body,
            Body::AnswerFollowUp { left, to }
        );
    }

    #[test]
    fn a_follow_up_gives_the_time_the_rate_and_the_jumps() {
        // Also behind something that is not known here.
        for extra in [&[][..], &[0, 3, 0, 6, 1, 2, 3, 4, 5, 6], &[0x20, 4, 0, 0]] {
            let read = Message::read(&follow_up(extra)).unwrap();
            let body = Body::FollowUp {
                time: 5_000_000_123,
                rate: -7,
                jumps: 3,
            };
            assert_eq!((read.body, read.correction, read.interval), (body, 250, -3));
        }
        // Without it, nobody can follow the grandmaster.
        let mut bytes = follow_up(&[]);
        bytes[2..4].copy_from_slice(&44_u16.to_be_bytes());
        assert_eq!(Message::read(&bytes), None);
    }

    #[test]
    fn an_announcement_gives_the_grandmaster_and_its_way() {
        let bytes = made_up::announce(TWO, 0xa0, &[[0xa0; 8], TWO.clock]);
        let Body::Announce(found) = Message::read(&bytes).unwrap().body else {
            panic!("announce")
        };
        assert_eq!((found.grandmaster, found.steps), ([0xa0; 8], 2));
        assert_eq!((found.utc_offset, found.accuracy), (Some(37), 0x21));
        assert!(found.is_tai && found.time_traceable && found.frequency_traceable);
        assert_eq!(
            (found.path_length, &found.path[..2]),
            (2, &[[0xa0; 8], TWO.clock][..])
        );
        // Longer than there is room for.
        let bytes = made_up::announce(TWO, 0xa0, &[[4; 8]; MOST_PATH + 3]);
        let Body::Announce(found) = Message::read(&bytes).unwrap().body else {
            panic!("announce")
        };
        assert_eq!(found.path_length, MOST_PATH + 3);
    }

    #[test]
    fn anything_else_is_refused_and_no_length_breaks_the_reader() {
        let asked = Message::read(&question(ONE, 1)).unwrap();
        let all = [
            question(ONE, 1).to_vec(),
            answer(TWO, &asked, 5).to_vec(),
            answer_follow_up(TWO, &asked, 5).to_vec(),
            follow_up(&[0x20, 4, 0, 2, 7, 7]),
        ];
        for whole in all {
            assert!(
                Message::read(&[&whole[..], &[0; 6]].concat()).is_some(),
                "padding"
            );
            for length in 0..whole.len() {
                assert_eq!(Message::read(&whole[..length]), None);
                let mut short = whole.clone();
                short[2..4].copy_from_slice(&(length as u16).to_be_bytes());
                assert_eq!(Message::read(&short), None, "{length}");
            }
            // PTP on UDP, and version 1.
            for (at, value) in [(0, whole[0] & 0x0f), (1, 1)] {
                let mut other = whole.clone();
                other[at] = value;
                assert_eq!(Message::read(&other), None);
            }
        }
    }
}
