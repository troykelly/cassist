// SPDX-License-Identifier: Apache-2.0
//! PTP messages, version 2 (IEEE 1588-2008), as far as a clock on UDP needs them.

/// `clockIdentity` and port number.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Port {
    pub(super) clock: [u8; 8],
    pub(super) number: u16,
}

/// What a master says about its grandmaster.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Announce {
    pub(super) utc_offset: Option<i16>,
    /// The time is TAI since 1970, not a count from anywhere.
    pub(super) is_tai: bool,
    pub(super) time_traceable: bool,
    pub(super) frequency_traceable: bool,
    pub(super) priority1: u8,
    /// Class, accuracy and variance, compared in this order.
    pub(super) quality: (u8, u8, u16),
    pub(super) priority2: u8,
    pub(super) grandmaster: [u8; 8],
    pub(super) steps: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Body {
    /// The time is here, or in the follow-up if it has two steps.
    Sync {
        time: i128,
        two_steps: bool,
    },
    FollowUp {
        time: i128,
    },
    DelayRequest,
    DelayResponse {
        time: i128,
        to: Port,
    },
    Announce(Announce),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Message {
    pub(super) domain: u8,
    pub(super) from: Port,
    pub(super) sequence: u16,
    /// Time on the way that the network measured itself, in ns, rounded down.
    pub(super) correction: i64,
    /// Seconds between two of its kind, as a power of two.
    pub(super) interval: i8,
    pub(super) body: Body,
}

const HEADER: usize = 34;
pub(super) const REQUEST_BYTES: usize = 44;

fn array<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..)?.first_chunk().copied()
}

fn port(bytes: &[u8], at: usize) -> Option<Port> {
    Some(Port {
        clock: array(bytes, at)?,
        number: array(bytes, at + 8).map(u16::from_be_bytes)?,
    })
}

/// 48 bits of seconds and 32 bits of nanoseconds.
fn time(bytes: &[u8], at: usize) -> Option<i128> {
    let [a, b, c, d, e, f] = array(bytes, at)?;
    let seconds = u64::from_be_bytes([0, 0, a, b, c, d, e, f]);
    let ns = array(bytes, at + 6).map(u32::from_be_bytes)?;
    (ns < 1_000_000_000).then(|| i128::from(seconds) * 1_000_000_000 + i128::from(ns))
}

impl Message {
    /// `None` for another protocol, version or kind, and for a damaged message.
    pub(super) fn read(bytes: &[u8]) -> Option<Self> {
        let [kind, version, high, low, domain, _, flags, more, ..] = *bytes else {
            return None;
        };
        // The upper half of the first byte is 1 for gPTP.
        if kind >> 4 != 0 || version & 0x0f != 2 {
            return None;
        }
        let bytes = bytes.get(..usize::from(u16::from_be_bytes([high, low])))?;
        let interval = i8::from_be_bytes(array(bytes, HEADER - 1)?);
        const ALTERNATE: u8 = 1;
        const TWO_STEPS: u8 = 2;
        if flags & ALTERNATE != 0 {
            return None;
        }
        let body = match kind {
            0 => Body::Sync {
                time: time(bytes, HEADER)?,
                two_steps: flags & TWO_STEPS != 0,
            },
            1 => Body::DelayRequest,
            8 => Body::FollowUp {
                time: time(bytes, HEADER)?,
            },
            9 => Body::DelayResponse {
                time: time(bytes, HEADER)?,
                to: port(bytes, 44)?,
            },
            11 => {
                let [priority1, class, accuracy, v0, v1, priority2] = array(bytes, 47)?;
                let offset = array(bytes, 44).map(i16::from_be_bytes)?;
                let steps = array(bytes, 61).map(u16::from_be_bytes)?;
                // Its last byte, the kind of time source.
                bytes.get(63)?;
                Body::Announce(Announce {
                    utc_offset: (more & 4 != 0).then_some(offset),
                    is_tai: more & 8 != 0,
                    time_traceable: more & 0x10 != 0,
                    frequency_traceable: more & 0x20 != 0,
                    priority1,
                    quality: (class, accuracy, u16::from_be_bytes([v0, v1])),
                    priority2,
                    grandmaster: array(bytes, 53)?,
                    steps,
                })
            }
            _ => return None,
        };
        Some(Self {
            domain,
            from: port(bytes, 20)?,
            sequence: array(bytes, 30).map(u16::from_be_bytes)?,
            correction: array(bytes, 8).map(i64::from_be_bytes)? >> 16,
            interval,
            body,
        })
    }
}

/// A question about the delay. Its own time is not in it: zero is allowed.
pub(super) fn delay_request(domain: u8, from: Port, sequence: u16) -> [u8; REQUEST_BYTES] {
    let mut bytes = [0; REQUEST_BYTES];
    bytes[..5].copy_from_slice(&[1, 2, 0, REQUEST_BYTES as u8, domain]);
    bytes[20..28].copy_from_slice(&from.clock);
    bytes[28..30].copy_from_slice(&from.number.to_be_bytes());
    bytes[30..32].copy_from_slice(&sequence.to_be_bytes());
    bytes[32] = 1;
    bytes[33] = 0x7f;
    bytes
}

/// Messages of a made-up master.
#[cfg(test)]
pub(super) mod made_up {
    use super::*;

    pub(in super::super) fn message(
        kind: u8,
        flags: [u8; 2],
        from: Port,
        sequence: u16,
        interval: i8,
        body: &[u8],
    ) -> Vec<u8> {
        let mut bytes = vec![0; HEADER];
        bytes[..2].copy_from_slice(&[kind, 2]);
        bytes[2..4].copy_from_slice(&((HEADER + body.len()) as u16).to_be_bytes());
        bytes[6..8].copy_from_slice(&flags);
        bytes[20..28].copy_from_slice(&from.clock);
        bytes[28..30].copy_from_slice(&from.number.to_be_bytes());
        bytes[30..32].copy_from_slice(&sequence.to_be_bytes());
        bytes[33] = interval as u8;
        bytes.extend_from_slice(body);
        bytes
    }

    pub(in super::super) fn time(ns: u64) -> Vec<u8> {
        let mut bytes = (ns / 1_000_000_000).to_be_bytes()[2..].to_vec();
        bytes.extend_from_slice(&((ns % 1_000_000_000) as u32).to_be_bytes());
        bytes
    }

    pub(in super::super) fn announce(from: Port, sequence: u16, priority1: u8) -> Vec<u8> {
        let mut body = vec![0; 30];
        body[10..12].copy_from_slice(&37_i16.to_be_bytes());
        body[13..19].copy_from_slice(&[priority1, 6, 0x21, 0x4e, 0x5d, 128]);
        body[19..27].copy_from_slice(&from.clock);
        body[29] = 0x20;
        message(11, [0, 0x3c], from, sequence, 0, &body)
    }

    pub(in super::super) fn response(from: Port, request: &[u8], ns: u64) -> Vec<u8> {
        let sequence = u16::from_be_bytes([request[30], request[31]]);
        let body = [time(ns), request[20..30].to_vec()].concat();
        message(9, [0, 0], from, sequence, 0, &body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM: Port = Port {
        clock: [1, 2, 3, 0xff, 0xfe, 4, 5, 6],
        number: 7,
    };

    #[test]
    fn a_question_has_the_layout_of_the_standard_and_is_read_back() {
        let bytes = delay_request(127, FROM, 0x0102);
        assert_eq!(bytes[..8], [1, 2, 0, 44, 127, 0, 0, 0]);
        assert_eq!(
            bytes[20..34],
            [1, 2, 3, 0xff, 0xfe, 4, 5, 6, 0, 7, 1, 2, 1, 0x7f]
        );
        let message = Message::read(&bytes).unwrap();
        assert_eq!(message.body, Body::DelayRequest);
        assert_eq!(
            (message.domain, message.from, message.sequence),
            (127, FROM, 0x0102)
        );
    }

    #[test]
    fn an_announcement_gives_every_field() {
        let message = Message::read(&made_up::announce(FROM, 9, 100)).unwrap();
        let Body::Announce(announce) = message.body else {
            panic!("announce")
        };
        assert_eq!(
            announce,
            Announce {
                utc_offset: Some(37),
                is_tai: true,
                time_traceable: true,
                frequency_traceable: true,
                priority1: 100,
                quality: (6, 0x21, 0x4e5d),
                priority2: 128,
                grandmaster: FROM.clock,
                steps: 0,
            }
        );
    }

    #[test]
    fn times_and_corrections_are_exact() {
        let ns = 1_800_000_000_123_456_789;
        let mut bytes = made_up::message(0, [2, 0], FROM, 1, -3, &made_up::time(ns));
        // 1.5 ns and -1.5 ns, each in units of 2^-16 ns, rounded down.
        for (units, whole) in [(0x1_8000_i64, 1), (-0x1_8000, -2)] {
            bytes[8..16].copy_from_slice(&units.to_be_bytes());
            let message = Message::read(&bytes).unwrap();
            assert_eq!((message.correction, message.interval), (whole, -3));
            let time = i128::from(ns);
            let two_steps = true;
            assert_eq!(message.body, Body::Sync { time, two_steps });
        }
        bytes[40..44].copy_from_slice(&1_000_000_000_u32.to_be_bytes());
        assert_eq!(Message::read(&bytes), None);
    }

    #[test]
    fn anything_else_is_refused_and_no_length_breaks_the_reader() {
        let whole = made_up::announce(FROM, 9, 100);
        for (at, value) in [(0, 0x1b), (0, 0x0c), (1, 1), (6, 1), (2, 0xff)] {
            let mut bytes = whole.clone();
            bytes[at] = value;
            assert_eq!(Message::read(&bytes), None, "{at}");
        }
        let request = delay_request(0, FROM, 1);
        let response = made_up::response(FROM, &request, 5);
        for message in [whole, response, request.to_vec()] {
            for length in 0..message.len() {
                assert_eq!(Message::read(&message[..length]), None);
                let mut short = message.clone();
                short[2..4].copy_from_slice(&(length as u16).to_be_bytes());
                // Only a question needs nothing after its header.
                assert!(Message::read(&short).is_none() || (message[0] == 1 && length >= HEADER));
            }
            // Bytes after the end are padding.
            assert!(Message::read(&[message, vec![0; 4]].concat()).is_some());
        }
    }
}
