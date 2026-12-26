// SPDX-License-Identifier: Apache-2.0
//! What the kernel says about interfaces, addresses and routes, without asking it again and
//! again.

use crate::check;
use std::{
    fs::File,
    io::{self, Write},
    mem::{size_of, zeroed},
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
};

/// Length, kind, flags, number of the question, port of the sender.
const HEADER: usize = 16;

/// The changes that are told. Fixed, so that nobody can listen to more.
const GROUPS: libc::c_int = libc::RTMGRP_LINK
    | libc::RTMGRP_IPV4_IFADDR
    | libc::RTMGRP_IPV4_ROUTE
    | libc::RTMGRP_IPV6_IFADDR
    | libc::RTMGRP_IPV6_ROUTE;

/// Never waits: `WouldBlock` when nothing is there.
pub struct Netlink {
    file: File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Received {
    /// So many bytes of messages, for `messages`.
    Messages(usize),
    /// The kernel had to drop some. Whoever keeps a list must ask for all of it again, but only
    /// after receiving until `WouldBlock`: until then the kernel drops further changes without
    /// saying so again, and may still be giving an older answer.
    Lost,
    /// Longer than the buffer, and gone. Asking again gives the same, so the caller must not
    /// go on asking.
    TooLong,
}

impl Netlink {
    pub fn open() -> io::Result<Self> {
        let kind = libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
        // SAFETY: no pointers.
        let fd = check(unsafe { libc::socket(libc::AF_NETLINK, kind, libc::NETLINK_ROUTE) })?;
        // SAFETY: a new descriptor, which nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: a plain C struct of integers, for which all zeroes is a value.
        let mut own: libc::sockaddr_nl = unsafe { zeroed() };
        own.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        own.nl_groups = GROUPS as u32;
        // SAFETY: the pointer and the size describe `own`, which outlives the call. The kernel
        // only reads it.
        check(unsafe { libc::bind(fd.as_raw_fd(), (&raw const own).cast(), ADDRESS) })?;
        Ok(Self { file: fd.into() })
    }

    /// Asks the kernel. The answers come between the changes.
    pub fn ask(&self, question: &[u8]) -> io::Result<()> {
        (&self.file).write_all(question)
    }

    /// 32 KiB are enough for usual computers, unless a question about interfaces has
    /// `IFLA_EXT_MASK`: with that, the kernel also tells of each virtual function of a card, in
    /// one message of any length. An answer that does not fit can also end early, with an error
    /// number in the body of `NLMSG_DONE`.
    ///
    /// Messages from other programs are thrown away. Only one with the right to change the
    /// network can send them, and could keep this busy; it could also cut the network.
    pub fn receive(&self, into: &mut [u8]) -> io::Result<Received> {
        loop {
            // SAFETY: a plain C struct of integers, for which all zeroes is a value.
            let mut from: libc::sockaddr_nl = unsafe { zeroed() };
            let mut size = ADDRESS;
            // SAFETY: both pointers go to memory that outlives the call, with its true length,
            // and to which nothing else refers. With `MSG_TRUNC` the result can be larger than
            // the buffer, but no more than fits is written.
            let got = unsafe {
                libc::recvfrom(
                    self.file.as_raw_fd(),
                    into.as_mut_ptr().cast(),
                    into.len(),
                    libc::MSG_TRUNC,
                    (&raw mut from).cast(),
                    &raw mut size,
                )
            };
            let Ok(length) = usize::try_from(got) else {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::ENOBUFS) => return Ok(Received::Lost),
                    Some(libc::EINTR) => continue,
                    _ => return Err(error),
                }
            };
            if size != ADDRESS || from.nl_pid != 0 {
                continue;
            }
            return Ok(if length > into.len() {
                Received::TooLong
            } else {
                Received::Messages(length)
            });
        }
    }
}

const ADDRESS: libc::socklen_t = size_of::<libc::sockaddr_nl>() as libc::socklen_t;

impl AsFd for Netlink {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message<'a> {
    pub kind: u16,
    /// With `NLM_F_DUMP_INTR` in a part of an answer, something changed while the kernel gave
    /// it, so the whole may not fit together: ask again. The kernel never says so for routes. And
    /// IPv4 routes that go because an interface went down are not told at all: ask for them
    /// again after every change of an interface or address.
    pub flags: u16,
    /// Of the question that this answers.
    pub question: u32,
    pub body: &'a [u8],
}

/// The messages in what was received. `InvalidData` is the last one, if a length is wrong.
pub fn messages(mut rest: &[u8]) -> impl Iterator<Item = io::Result<Message<'_>>> {
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let Some((message, length)) = first(rest) else {
            rest = &[];
            return Some(Err(io::ErrorKind::InvalidData.into()));
        };
        // The last one may come without the padding.
        rest = rest.get(length.next_multiple_of(4)..).unwrap_or_default();
        Some(Ok(message))
    })
}

fn first(bytes: &[u8]) -> Option<(Message<'_>, usize)> {
    let (&[a, b, c, d, kind @ .., e, f, g, h, _, _, _, _], _) =
        bytes.split_first_chunk::<HEADER>()?;
    let [k, l, m, n] = kind;
    let length = usize::try_from(u32::from_ne_bytes([a, b, c, d])).ok()?;
    let message = Message {
        kind: u16::from_ne_bytes([k, l]),
        flags: u16::from_ne_bytes([m, n]),
        question: u32::from_ne_bytes([e, f, g, h]),
        body: bytes.get(HEADER..length)?,
    };
    Some((message, length))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        io::Read,
        process::{Command, Stdio},
        sync::{Mutex, MutexGuard, PoisonError},
        thread::sleep,
        time::{Duration, Instant},
    };

    fn message(kind: u16, question: u32, body: &[u8]) -> Vec<u8> {
        let mut bytes = u32::try_from(HEADER + body.len())
            .unwrap()
            .to_ne_bytes()
            .to_vec();
        bytes.extend(kind.to_ne_bytes());
        bytes.extend((libc::NLM_F_REQUEST as u16 | libc::NLM_F_DUMP as u16).to_ne_bytes());
        bytes.extend(question.to_ne_bytes());
        bytes.extend([0; 4]);
        bytes.extend(body);
        bytes
    }

    fn receive(socket: &Netlink, into: &mut [u8]) -> Received {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match socket.receive(into) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < end, "nothing came");
                    sleep(Duration::from_millis(1));
                }
                other => return other.unwrap(),
            }
        }
    }

    /// Reads until a message has these bytes in it. Fails if one has the `forbidden` ones.
    fn wait_for(socket: &Netlink, kind: u16, wanted: &[u8], forbidden: &[u8]) {
        let mut into = vec![0; 32 << 10];
        let has = |body: &[u8], part: &[u8]| body.windows(part.len()).any(|some| some == part);
        loop {
            let Received::Messages(length) = receive(socket, &mut into) else {
                panic!("what is waited for may be lost");
            };
            for message in messages(&into[..length]).map(Result::unwrap) {
                assert!(forbidden.is_empty() || !has(message.body, forbidden));
                if message.kind == kind && has(message.body, wanted) {
                    return;
                }
            }
        }
    }

    /// Many changes fill the sockets of the other tests too, which then miss their own.
    static CHANGES: Mutex<()> = Mutex::new(());

    pub(crate) fn alone() -> MutexGuard<'static, ()> {
        CHANGES.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn ip(lines: &str) {
        let mut child = Command::new("ip")
            .args(["-batch", "-"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(lines.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }

    fn all_interfaces(socket: &Netlink) {
        socket
            .ask(&message(libc::RTM_GETLINK, 7, &[0; 16]))
            .unwrap();
        wait_for(socket, libc::RTM_NEWLINK, b"raw-a\0", b"");
    }

    #[test]
    fn messages_are_split_with_and_without_padding() {
        let mut bytes = message(20, 1, b"abc");
        bytes.push(0);
        bytes.extend(message(21, 2, b"d"));
        let found: Vec<_> = messages(&bytes).map(Result::unwrap).collect();
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[0].kind, found[0].question, found[0].body),
            (20, 1, &b"abc"[..])
        );
        assert_eq!(
            (found[1].kind, found[1].question, found[1].body),
            (21, 2, &b"d"[..])
        );
        assert_eq!(found[1].flags, 0x301);
        assert_eq!(messages(&[]).count(), 0);
    }

    #[test]
    fn a_wrong_length_is_an_error_and_the_end() {
        let good = message(20, 1, b"abcd");
        for length in [0, 1, 15, good.len() as u32 + 1, u32::MAX - 2, u32::MAX] {
            let mut bytes = good.clone();
            bytes.extend(length.to_ne_bytes());
            bytes.extend(&good[4..]);
            bytes.extend(&good);
            // With a length that is one too long, what follows would still be inside.
            let end = if length == good.len() as u32 + 1 {
                good.len() * 2
            } else {
                bytes.len()
            };
            let found: Vec<_> = messages(&bytes[..end]).collect();
            assert_eq!(found.len(), 2, "{length}");
            assert!(found[0].is_ok());
            assert_eq!(
                found[1].as_ref().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        assert!(messages(&good[..15]).next().unwrap().is_err());
    }

    #[test]
    #[ignore = "needs a network namespace with raw-a"]
    fn answers_and_changes_come_from_the_kernel() {
        let _alone = alone();
        let socket = Netlink::open().unwrap();
        all_interfaces(&socket);
        ip("addr add 198.51.100.77/32 dev lo\naddr del 198.51.100.77/32 dev lo\n");
        wait_for(&socket, libc::RTM_NEWADDR, &[198, 51, 100, 77], b"");
        wait_for(&socket, libc::RTM_DELADDR, &[198, 51, 100, 77], b"");
        // Each group by itself, one after the other: the kernel tells of an IPv6 address later than
        // of a route. The addresses are ones for documentation.
        for (what, kind, bytes) in [
            (
                "addr 2001:db8:77::1/128 dev raw-a",
                libc::RTM_NEWADDR,
                &[0x20, 1, 0x0d, 0xb8, 0, 0x77][..],
            ),
            (
                "route 203.0.113.77/32 dev raw-a",
                libc::RTM_NEWROUTE,
                &[203, 0, 113, 77],
            ),
            (
                "route 2001:db8:78::/64 dev raw-a",
                libc::RTM_NEWROUTE,
                &[0x20, 1, 0x0d, 0xb8, 0, 0x78],
            ),
        ] {
            let (object, rest) = what.split_once(' ').unwrap();
            ip(&format!("{object} add {rest}\n"));
            wait_for(&socket, kind, bytes, b"");
            ip(&format!("{object} del {rest}\n"));
        }
    }

    #[test]
    #[ignore = "needs a network namespace with raw-a"]
    fn a_message_longer_than_the_buffer_is_told_and_not_short() {
        let _alone = alone();
        let socket = Netlink::open().unwrap();
        socket
            .ask(&message(libc::RTM_GETLINK, 7, &[0; 16]))
            .unwrap();
        assert_eq!(receive(&socket, &mut [0; 100]), Received::TooLong);
        all_interfaces(&socket);
    }

    #[test]
    #[ignore = "needs a network namespace with raw-a"]
    fn lost_changes_are_told_and_asking_again_works() {
        let _alone = alone();
        let socket = Netlink::open().unwrap();
        // Only where these interfaces are, never on the computer itself.
        all_interfaces(&socket);
        for way in ["add", "del"] {
            let lines = (0..3000).map(|n| {
                let (high, low) = (n / 250, n % 250);
                format!("addr {way} 10.77.{high}.{low}/32 dev lo\n")
            });
            ip(&lines.collect::<String>());
        }
        let mut into = vec![0; 32 << 10];
        while receive(&socket, &mut into) != Received::Lost {}
        // What is still there must go first, or further losses would not be told.
        while socket.receive(&mut into).is_ok() {}
        all_interfaces(&socket);
    }

    #[test]
    #[ignore = "needs a network namespace with raw-a, and the right to change it"]
    fn a_message_from_another_program_is_thrown_away() {
        let _alone = alone();
        const MARK: &[u8] = b"not from the kernel";
        let socket = Netlink::open().unwrap();
        // Only where these interfaces are, never on the computer itself.
        all_interfaces(&socket);
        // The same without the check, to see that the message really comes this far.
        let unchecked = Netlink::open().unwrap();
        let other = Netlink::open().unwrap();
        // SAFETY: a plain C struct of integers, for which all zeroes is a value.
        let mut to: libc::sockaddr_nl = unsafe { zeroed() };
        to.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        to.nl_groups = libc::RTMGRP_LINK as u32;
        let forged = message(libc::RTM_NEWLINK, 0, MARK);
        // SAFETY: both pointers go to memory that outlives the call, with its true length.
        let sent = unsafe {
            libc::sendto(
                other.file.as_raw_fd(),
                forged.as_ptr().cast(),
                forged.len(),
                0,
                (&raw const to).cast(),
                ADDRESS,
            )
        };
        assert_eq!(usize::try_from(sent).unwrap(), forged.len());
        let mut into = vec![0; 32 << 10];
        while (&unchecked.file).read(&mut into).unwrap() != forged.len()
            || into[..forged.len()] != forged
        {}
        socket
            .ask(&message(libc::RTM_GETLINK, 7, &[0; 16]))
            .unwrap();
        wait_for(&socket, libc::RTM_NEWLINK, b"raw-a\0", MARK);
    }
}
