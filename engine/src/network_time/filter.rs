// SPDX-License-Identifier: Apache-2.0
//! Lets the kernel drop messages that are of no use here, before they wake the program.
//!
//! Questions about the delay and their answers go to all. With many devices, those of the
//! others would be most of the traffic.

use super::message::Port;
use socket2::SockFilter;

/// The program sees the UDP header first.
const UDP: u32 = 8;
const KEEP: u32 = 0xffff;

const LOAD_BYTE: u16 = 0x30;
const LOAD_HALF: u16 = 0x28;
const LOAD_WORD: u16 = 0x20;
const AND: u16 = 0x54;
const IF_EQUAL: u16 = 0x15;
const RETURN: u16 = 0x06;

/// A step that loads something. If the message is too short for it, it is dropped.
fn load(code: u16, at: u32) -> SockFilter {
    SockFilter::new(code, 0, 0, UDP + at)
}

/// Goes on if equal, and otherwise leaves out so many steps.
fn only(value: u32, otherwise: u8) -> SockFilter {
    SockFilter::new(IF_EQUAL, 0, otherwise, value)
}

fn end(keep: u32) -> SockFilter {
    SockFilter::new(RETURN, 0, 0, keep)
}

/// For port 319: messages with the time of this domain, and no questions of others.
pub(super) fn times(domain: u8) -> Vec<SockFilter> {
    vec![
        load(LOAD_BYTE, 4),
        only(domain.into(), 4),
        load(LOAD_BYTE, 0),
        SockFilter::new(AND, 0, 0, 0x0f),
        only(0, 1),
        end(KEEP),
        end(0),
    ]
}

/// For port 320: everything of this domain, but only the answers to `own`.
pub(super) fn others(domain: u8, own: Port) -> Vec<SockFilter> {
    let [a, b, c, d, e, f, g, h] = own.clock;
    vec![
        load(LOAD_BYTE, 4),
        only(domain.into(), 11),
        load(LOAD_BYTE, 0),
        SockFilter::new(AND, 0, 0, 0x0f),
        // Any kind but an answer is kept.
        SockFilter::new(IF_EQUAL, 1, 0, 9),
        end(KEEP),
        load(LOAD_WORD, 44),
        only(u32::from_be_bytes([a, b, c, d]), 5),
        load(LOAD_WORD, 48),
        only(u32::from_be_bytes([e, f, g, h]), 3),
        load(LOAD_HALF, 52),
        only(own.number.into(), 1),
        end(KEEP),
        end(0),
    ]
}

#[cfg(test)]
mod tests {
    use super::{super::message::made_up, *};
    use std::net::{Ipv4Addr, UdpSocket};

    fn arrives(filter: &[SockFilter], messages: &[Vec<u8>]) -> Vec<bool> {
        let socket = || UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (to, from) = (socket(), socket());
        socket2::SockRef::from(&to).attach_filter(filter).unwrap();
        to.set_nonblocking(true).unwrap();
        let address = to.local_addr().unwrap();
        let try_one = |message: &Vec<u8>| {
            from.send_to(message, address).unwrap();
            to.recv(&mut [0; 200]).is_ok()
        };
        messages.iter().map(try_one).collect()
    }

    #[test]
    fn the_kernel_keeps_only_what_is_of_use() {
        let port = |clock: u8, number| Port {
            clock: [clock; 8],
            number,
        };
        let own = Port {
            clock: [1, 2, 3, 4, 250, 6, 7, 8],
            number: 1,
        };
        let question = super::super::message::delay_request(0, own, 5);
        let mut others_question = question;
        others_question[20..28].fill(9);
        let mut others_port = question;
        others_port[29] = 2;
        let mut other_end = question;
        other_end[27] = 9;
        let time = made_up::time(5);
        let sync = made_up::message(0, [0, 0], port(3, 1), 1, 0, &time);
        let mut other_domain = sync.clone();
        other_domain[4] = 7;
        let kept = arrives(
            &times(0),
            &[
                sync.clone(),
                question.to_vec(),
                other_domain,
                sync[..3].to_vec(),
            ],
        );
        assert_eq!(kept, [true, false, false, false]);
        let answer = |to: &[u8]| made_up::response(port(3, 1), to, 5);
        let announce = made_up::announce(port(3, 1), 1, 1);
        let mut other_domain = announce.clone();
        other_domain[4] = 7;
        let kept = arrives(
            &others(0, own),
            &[
                announce,
                made_up::message(8, [0, 0], port(3, 1), 1, 0, &time),
                answer(&question),
                answer(&others_question),
                answer(&others_port),
                answer(&other_end),
                other_domain,
                answer(&question)[..50].to_vec(),
            ],
        );
        assert_eq!(kept, [true, true, true, false, false, false, false, false]);
    }
}
