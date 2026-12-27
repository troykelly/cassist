// SPDX-License-Identifier: Apache-2.0
//! Hands one open descriptor to another process, over a Unix socket.

use super::check;
use std::{
    ffi::c_int,
    io,
    mem::{size_of, size_of_val, zeroed},
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
};

/// Linux passes at most 253 at once. All of them must fit, so that all can be closed.
const ROOM: usize = 136;
/// Goes with the descriptor, because a stream carries none without a byte.
const MARK: u8 = 0xfd;
/// Not in `libc` 0.2.191: a descriptor of the sender's process, if somebody has asked for it
/// at our end.
const SCM_PIDFD: c_int = 4;

/// The other side gets a copy, together with one byte of the stream. Its next step must be
/// [`receive_descriptor`].
pub fn send_descriptor(to: impl AsFd, descriptor: BorrowedFd<'_>) -> io::Result<()> {
    send(to.as_fd(), &[descriptor], MARK)
}

/// Exactly one descriptor, which no program that is started later inherits. Everything else
/// is an error, and whatever came with it is closed. After an
/// error other than a time limit or a signal, close the connection: the byte is used up.
pub fn receive_descriptor(from: impl AsFd) -> io::Result<OwnedFd> {
    receive(from.as_fd(), &mut [0; ROOM])
}

fn send(to: BorrowedFd<'_>, descriptors: &[BorrowedFd<'_>], mark: u8) -> io::Result<()> {
    // Words, so that it is aligned for the header.
    let mut control = [0u64; ROOM];
    if descriptors.len() > ROOM * 2 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let size = size_of_val(descriptors) as u32;
    // SAFETY: no access, only computed lengths.
    let (length, space) = unsafe { (libc::CMSG_LEN(size), libc::CMSG_SPACE(size)) };
    if space as usize > size_of_val(&control) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut byte = [mark];
    let mut part = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    // SAFETY: a plain C struct of integers and pointers, for which all zeroes is a value.
    let mut message: libc::msghdr = unsafe { zeroed() };
    message.msg_iov = &raw mut part;
    message.msg_iovlen = 1;
    if !descriptors.is_empty() {
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = space as _;
        // SAFETY: the control buffer is there, and longer than one header.
        let item = unsafe { libc::CMSG_FIRSTHDR(&raw const message) };
        // SAFETY: `item` is the aligned start of `control`, and `space` bytes fit, as checked
        // above. A `BorrowedFd` is a `c_int` in memory, and the two do not overlap.
        unsafe {
            (*item).cmsg_level = libc::SOL_SOCKET;
            (*item).cmsg_type = libc::SCM_RIGHTS;
            (*item).cmsg_len = length as _;
            let data = libc::CMSG_DATA(item).cast::<BorrowedFd<'_>>();
            data.copy_from_nonoverlapping(descriptors.as_ptr(), descriptors.len());
        }
    }
    // SAFETY: every pointer in `message` goes to a buffer above, with its true length.
    let sent = unsafe { libc::sendmsg(to.as_raw_fd(), &raw const message, libc::MSG_NOSIGNAL) };
    check(sent as c_int).map(|_| ())
}

fn receive(from: BorrowedFd<'_>, control: &mut [u64]) -> io::Result<OwnedFd> {
    let mut byte = [0];
    let mut part = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    // SAFETY: a plain C struct of integers and pointers, for which all zeroes is a value.
    let mut message: libc::msghdr = unsafe { zeroed() };
    message.msg_iov = &raw mut part;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(control) as _;
    // SAFETY: every pointer in `message` goes to a buffer that outlives the call, with its
    // true length.
    let got = unsafe { libc::recvmsg(from.as_raw_fd(), &raw mut message, libc::MSG_CMSG_CLOEXEC) };
    let got = check(got as c_int)?;

    // First take all of them, so that each is closed on every way out of here.
    let (mut first, mut strange) = (None, false);
    // SAFETY: the kernel has set the control buffer and its length.
    let mut item = unsafe { libc::CMSG_FIRSTHDR(&raw const message) };
    while !item.is_null() {
        // SAFETY: `CMSG_FIRSTHDR` and `CMSG_NXTHDR` give null or a whole header inside the
        // buffer, which is aligned for it.
        let head = unsafe { &*item };
        let kind = (head.cmsg_level, head.cmsg_type);
        strange |= kind != (libc::SOL_SOCKET, libc::SCM_RIGHTS);
        if [libc::SCM_RIGHTS, SCM_PIDFD].contains(&kind.1) && kind.0 == libc::SOL_SOCKET {
            // SAFETY: no access, only a computed length.
            let empty = unsafe { libc::CMSG_LEN(0) } as usize;
            #[allow(clippy::unnecessary_cast, reason = "with musl it is a u32")]
            let count = (head.cmsg_len as usize).saturating_sub(empty) / size_of::<c_int>();
            for index in 0..count {
                // SAFETY: the kernel put `count` numbers there. They may be unaligned.
                let number = unsafe {
                    let data = libc::CMSG_DATA(item).cast::<c_int>();
                    data.add(index).read_unaligned()
                };
                // Instead of the descriptor of a process, there can be an error.
                if number < 0 {
                    continue;
                }
                // SAFETY: the kernel has just opened it for us, and nobody else knows it.
                let descriptor = unsafe { OwnedFd::from_raw_fd(number) };
                strange |= first.is_some();
                first.get_or_insert(descriptor);
            }
        }
        // SAFETY: `item` came from the same message.
        item = unsafe { libc::CMSG_NXTHDR(&raw const message, item) };
    }
    if got == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    strange |= message.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) != 0 || byte != [MARK];
    first
        .filter(|_| !strange)
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        time::Duration,
    };

    /// Passes `count` copies of the writing end of a pipe, and checks that none of them is
    /// left open afterwards: only then the reading end comes to its end.
    fn pass(count: usize, room: usize, mark: u8) -> io::Result<()> {
        let (near, far) = UnixStream::pair().unwrap();
        let (mut reader, writer) = std::io::pipe().unwrap();
        send(near.as_fd(), &vec![writer.as_fd(); count], mark).unwrap();
        drop(writer);
        let result = receive(far.as_fd(), &mut vec![0; room]);
        let answer = result.map(|descriptor| {
            // SAFETY: only asks for the flags of an open descriptor.
            let flags = unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFD) };
            assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
            std::fs::File::from(descriptor).write_all(b"x").unwrap();
        });
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).unwrap();
        assert_eq!(rest.len(), usize::from(answer.is_ok()));
        answer
    }

    #[test]
    fn exactly_one_descriptor_arrives_and_none_is_left_open() {
        assert!(pass(1, ROOM, MARK).is_ok());
        for (count, room, mark) in [
            (0, ROOM, MARK),
            (2, ROOM, MARK),
            (3, ROOM, MARK),
            (253, ROOM, MARK),
            (1, ROOM, b'x'),
            // Control data that is cut off, with none and with some that still fit.
            (1, 0, MARK),
            (1, 2, MARK),
            (2, 3, MARK),
            (9, 4, MARK),
        ] {
            let kind = pass(count, room, mark).unwrap_err().kind();
            assert_eq!(kind, io::ErrorKind::InvalidData, "{count} {room} {mark}");
        }
    }

    #[test]
    fn a_seqpacket_socket_works_and_a_longer_message_is_refused() {
        let mut ends = [0; 2];
        let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
        // SAFETY: the kernel writes two numbers into `ends`.
        let made = unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, ends.as_mut_ptr()) };
        check(made).unwrap();
        // SAFETY: both are open, new, and owned by nobody else.
        let [near, far] = ends.map(|end| unsafe { OwnedFd::from_raw_fd(end) });
        send_descriptor(&near, near.as_fd()).unwrap();
        receive_descriptor(&far).unwrap();
        // SAFETY: the pointer and the length describe a constant.
        let sent = unsafe { libc::send(near.as_raw_fd(), b"\xfdx".as_ptr().cast(), 2, 0) };
        assert_eq!(sent, 2);
        let kind = receive_descriptor(&far).unwrap_err().kind();
        assert_eq!(kind, io::ErrorKind::InvalidData);
    }

    /// Descriptors that belong to a later byte must stay with it, also if the other side has
    /// gone already.
    #[test]
    fn a_descriptor_behind_another_byte_is_neither_taken_nor_lost() {
        for closed in [false, true] {
            for before in 1..4 {
                let (near, far) = UnixStream::pair().unwrap();
                let (mut reader, writer) = std::io::pipe().unwrap();
                for _ in 0..before {
                    send(near.as_fd(), &[], MARK).unwrap();
                }
                send_descriptor(&near, writer.as_fd()).unwrap();
                drop(writer);
                let near = (!closed).then_some(near);
                for _ in 0..before {
                    let kind = receive_descriptor(&far).unwrap_err().kind();
                    assert_eq!(kind, io::ErrorKind::InvalidData);
                }
                drop(receive_descriptor(&far).unwrap());
                // Comes to its end only if no copy is left open anywhere.
                assert_eq!(reader.read(&mut [0]).unwrap(), 0);
                drop(near);
            }
        }
    }

    #[test]
    fn the_descriptor_of_a_process_is_refused_and_closed() {
        let open = || {
            let all = std::fs::read_dir("/proc/self/fd").unwrap();
            let target =
                |entry: io::Result<std::fs::DirEntry>| std::fs::read_link(entry.ok()?.path()).ok();
            all.filter_map(target)
                .filter(|to| to.to_string_lossy().contains("pidfd"))
                .count()
        };
        let before = open();
        let (near, far) = UnixStream::pair().unwrap();
        let on: c_int = 1;
        // SAFETY: the pointer and the size describe `on`.
        let set = unsafe {
            let size = size_of::<c_int>() as libc::socklen_t;
            let (level, name) = (libc::SOL_SOCKET, libc::SO_PASSPIDFD);
            libc::setsockopt(far.as_raw_fd(), level, name, (&raw const on).cast(), size)
        };
        check(set).unwrap();
        send_descriptor(&near, near.as_fd()).unwrap();
        let kind = receive_descriptor(&far).unwrap_err().kind();
        assert_eq!(kind, io::ErrorKind::InvalidData);
        assert_eq!(open(), before);
    }

    #[test]
    fn too_many_cannot_be_sent() {
        let (near, _far) = UnixStream::pair().unwrap();
        for count in [254, 2_000] {
            assert!(send(near.as_fd(), &vec![near.as_fd(); count], MARK).is_err());
        }
    }

    #[test]
    fn a_closed_peer_and_silence_are_errors() {
        let (near, far) = UnixStream::pair().unwrap();
        // Another test that starts a program can interrupt a wait that has a time limit.
        let receive = || loop {
            let kind = receive_descriptor(&far).unwrap_err().kind();
            if kind != io::ErrorKind::Interrupted {
                return kind;
            }
        };
        far.set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        assert_eq!(receive(), io::ErrorKind::WouldBlock);
        drop(near);
        // And until that program has started, it has a copy of `near`. So wait without a limit.
        far.set_read_timeout(None).unwrap();
        assert_eq!(receive(), io::ErrorKind::UnexpectedEof);
        // An error, not a signal that ends the program.
        let kind = send_descriptor(&far, far.as_fd()).unwrap_err().kind();
        assert_eq!(kind, io::ErrorKind::BrokenPipe);
    }
}
