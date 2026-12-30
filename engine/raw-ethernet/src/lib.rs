// SPDX-License-Identifier: Apache-2.0
//! Raw Ethernet frames of one protocol on one network interface, for Linux.
//!
//! AVB does not use IP, so the engine needs a packet socket. The safe crates that it has do
//! not offer one with the VLAN tag of a received frame. The engine forbids unsafe code, so
//! the few calls that need it are here. It needs `CAP_NET_RAW`.
//!
//! Beside that, `netlink` hears from the kernel which interfaces, addresses and routes there
//! are, and `stay_in_own_network` keeps an ordinary socket away from routers. They are here for
//! the same reason, and need no right.

#![cfg(target_os = "linux")]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

use std::{
    ffi::{c_int, c_void, CString},
    io,
    mem::{size_of, size_of_val, zeroed},
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    time::Duration,
};

pub mod netlink;
mod own_network;
mod pass;
pub use own_network::stay_in_own_network;
pub use pass::{receive_descriptor, send_descriptor};

pub type Mac = [u8; 6];

/// Destination, source and protocol.
const HEADER: usize = 14;

pub struct Socket {
    fd: OwnedFd,
    frames: Frames,
    index: c_int,
    mac: Mac,
}

/// The header of a received frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Received {
    pub destination: Mac,
    pub source: Mac,
    /// Bytes of payload, with any padding.
    pub length: usize,
    /// Priority and number, as in the tag. `None` if the frame had none.
    pub vlan: Option<u16>,
    /// `None` without `set_stamps`.
    pub stamp: Option<Stamp>,
}

/// When a frame passed. Not converted in any way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub ns: u64,
    /// From the network card, in the time of its own clock. Otherwise from the kernel, in
    /// `CLOCK_REALTIME`.
    pub card: bool,
}

fn check(result: c_int) -> io::Result<c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn set<T: Plain>(fd: &OwnedFd, level: c_int, name: c_int, value: &T) -> io::Result<()> {
    // SAFETY: the pointer and the size describe `value`, which outlives the call. The kernel
    // only reads it, and `Plain` allows only C values that own nothing.
    check(unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            level,
            name,
            std::ptr::from_ref(value).cast(),
            size_of::<T>() as libc::socklen_t,
        )
    })
    .map(|_| ())
}

/// What the kernel counts for one frame of a real card, however short: calculated from the source
/// of a driver, not measured. On a virtual card it is 896 for a short one (measured).
const ROOM_OF_FRAME: usize = 2_816;

/// Which frames a socket gets. The kernel drops all others before it copies them, so that many
/// streams on one interface do not disturb each other, or the control beside them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frames {
    pub protocol: u16,
    /// Only to this address, for example that of one stream.
    pub destination: Option<Mac>,
    /// Only if these bits of the first byte of the payload have this value.
    pub first: Option<(u8, u8)>,
}

/// All frames of one protocol.
impl From<u16> for Frames {
    fn from(protocol: u16) -> Self {
        Self {
            protocol,
            destination: None,
            first: None,
        }
    }
}

impl Frames {
    /// The same again, on what was received: whoever made the socket could have put other
    /// frames into its queue before the filter was there.
    fn matches(&self, header: &[u8; HEADER], payload: &[u8]) -> bool {
        header[12..] == self.protocol.to_be_bytes()
            && self.destination.is_none_or(|to| header[..6] == to)
            && self.first.is_none_or(|(bits, value)| {
                payload.first().is_some_and(|byte| byte & bits == value)
            })
    }

    /// The tag is out of the frame by the time it runs, so the protocol is always at byte 12.
    /// A frame with two tags keeps the inner one there, and is dropped.
    fn filter(&self) -> Vec<libc::sock_filter> {
        const LOAD_16: u32 = libc::BPF_LD | libc::BPF_H | libc::BPF_ABS;
        const LOAD_32: u32 = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
        const LOAD_8: u32 = libc::BPF_LD | libc::BPF_B | libc::BPF_ABS;
        const AND: u32 = libc::BPF_ALU | libc::BPF_AND | libc::BPF_K;
        const EQUAL: u32 = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
        const RETURN: u32 = libc::BPF_RET | libc::BPF_K;
        let mut steps = vec![(LOAD_16, 12), (EQUAL, self.protocol.into())];
        if let Some([a, b, c, d, e, f]) = self.destination {
            steps.extend([(LOAD_32, 2), (EQUAL, u32::from_be_bytes([c, d, e, f]))]);
            steps.extend([(LOAD_16, 0), (EQUAL, u16::from_be_bytes([a, b]).into())]);
        }
        if let Some((bits, value)) = self.first {
            steps.extend([(LOAD_8, HEADER as u32), (AND, bits.into())]);
            steps.push((EQUAL, value.into()));
        }
        // All of it, or nothing.
        steps.extend([(RETURN, u32::MAX), (RETURN, 0)]);
        let last = steps.len() - 1;
        let step = |(at, (code, k)): (usize, (u32, u32))| libc::sock_filter {
            code: code as u16,
            jt: 0,
            // If it is not equal, go to the last step.
            jf: if code == EQUAL {
                (last - at - 1) as u8
            } else {
                0
            },
            k,
        };
        steps.into_iter().enumerate().map(step).collect()
    }
}

fn only(fd: &OwnedFd, frames: &Frames) -> io::Result<()> {
    let mut steps = frames.filter();
    let program = libc::sock_fprog {
        len: steps.len() as u16,
        filter: steps.as_mut_ptr(),
    };
    // The kernel copies the steps during the call, and they live until its end.
    set(fd, libc::SOL_SOCKET, libc::SO_ATTACH_FILTER, &program)
}

/// Fills `into`, and gives the size that the kernel names. For a filter it counts steps.
fn get<T: Plain>(fd: &OwnedFd, level: c_int, name: c_int, into: &mut [T]) -> io::Result<usize> {
    let mut size = if (level, name) == (libc::SOL_SOCKET, libc::SO_GET_FILTER) {
        into.len()
    } else {
        size_of_val(into)
    } as libc::socklen_t;
    // SAFETY: the kernel writes at most `size` bytes, or steps for a filter, to `into`, which
    // has room for them. `Plain` allows only C values for which any bytes are a value.
    check(unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            level,
            name,
            into.as_mut_ptr().cast(),
            &raw mut size,
        )
    })?;
    Ok(size as usize)
}

/// Whether it is as `open` leaves it.
fn is_ours(fd: &OwnedFd, frames: &Frames) -> io::Result<bool> {
    let number = |level, name| {
        let mut value = [0 as c_int];
        get(fd, level, name, &mut value).map(|_| value[0])
    };
    for (level, name, wanted) in [
        (libc::SOL_SOCKET, libc::SO_DOMAIN, libc::AF_PACKET),
        (libc::SOL_SOCKET, libc::SO_TYPE, libc::SOCK_RAW),
        (libc::SOL_SOCKET, libc::SO_LOCK_FILTER, 1),
        (libc::SOL_PACKET, libc::PACKET_IGNORE_OUTGOING, 1),
        (libc::SOL_PACKET, libc::PACKET_AUXDATA, 1),
        // It would put something else before each frame.
        (libc::SOL_PACKET, libc::PACKET_VNET_HDR, 0),
        // Others would get some of the frames.
        (libc::SOL_PACKET, libc::PACKET_FANOUT, 0),
    ] {
        if number(level, name)? != wanted {
            return Ok(false);
        }
    }
    // SAFETY: only asks for the flags of an open descriptor.
    let flags = check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) })?;
    if flags & libc::O_NONBLOCK != 0 {
        return Ok(false);
    }
    let wanted = frames.filter();
    let nothing = libc::sock_filter {
        code: 0,
        jt: 0,
        jf: 0,
        k: 0,
    };
    // The kernel refuses this if its program is longer.
    let mut found = vec![nothing; wanted.len()];
    let steps = get(fd, libc::SOL_SOCKET, libc::SO_GET_FILTER, &mut found)?;
    let same = |(a, b): (&libc::sock_filter, &libc::sock_filter)| {
        (a.code, a.jt, a.jf, a.k) == (b.code, b.jt, b.jf, b.k)
    };
    Ok(steps == wanted.len() && wanted.iter().zip(&found).all(same))
}

impl Socket {
    /// Gets only these frames, and only from this interface.
    pub fn open(interface: &str, frames: impl Into<Frames>) -> io::Result<Self> {
        let frames = frames.into();
        let name = CString::new(interface)?;
        // SAFETY: `name` is a C string that lives through the call.
        let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
        if index == 0 {
            return Err(io::Error::last_os_error());
        }
        let index = c_int::try_from(index).map_err(|_| io::ErrorKind::InvalidInput)?;
        // Protocol 0: nothing arrives before `bind` has set the interface.
        // SAFETY: no pointers.
        let fd = check(unsafe {
            libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC, 0)
        })?;
        // SAFETY: `fd` is open, new, and owned by nobody else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        only(&fd, &frames)?;
        // Nobody can change the filter any more, also not whoever gets the socket later.
        set(&fd, libc::SOL_SOCKET, libc::SO_LOCK_FILTER, &1)?;
        set(&fd, libc::SOL_PACKET, libc::PACKET_IGNORE_OUTGOING, &1)?;
        // Linux takes the tag out of the frame. This gives it back beside the frame.
        set(&fd, libc::SOL_PACKET, libc::PACKET_AUXDATA, &1)?;
        // SAFETY: a plain C struct of integers, for which all zeroes is a value.
        let mut address: libc::sockaddr_ll = unsafe { zeroed() };
        address.sll_family = libc::AF_PACKET as u16;
        // All protocols, and `only` picks ours. For a socket of one protocol, Linux drops the
        // tag of a VLAN that the interface does not have.
        address.sll_protocol = (libc::ETH_P_ALL as u16).to_be();
        address.sll_ifindex = index;
        let size = size_of::<libc::sockaddr_ll>() as libc::socklen_t;
        // SAFETY: the pointer and the size describe `address`, which outlives the call.
        check(unsafe { libc::bind(fd.as_raw_fd(), (&raw const address).cast(), size) })?;
        Self::from_open(fd, index as u32, frames)
    }

    /// Goes on with a socket that `open` made, perhaps in another process. That needs no
    /// right. Refuses everything that is not a raw packet socket on this interface, with
    /// the locked filter for these frames and the options that `open` sets, or that does not
    /// wait. The time limit, the room, the groups and the priority belong to the socket and are as they
    /// were.
    ///
    /// **It is no protection against whoever made the socket or holds a copy.** Without any
    /// right, he can later bind it to another interface, send there, send any protocol, and
    /// change every option but the filter. A receive ring, which makes `receive` silent, is
    /// not noticed here: that would take a call that changes the socket, and the process that
    /// goes on with it may not be allowed any. Frames that came from another interface before
    /// can still be in its queue. And `interface` is a number in the network namespace of the
    /// socket, which can be another one than ours. A process that must not be able to do such
    /// things with it needs a limit on its system calls.
    pub fn from_open(fd: OwnedFd, interface: u32, frames: impl Into<Frames>) -> io::Result<Self> {
        let frames = frames.into();
        if !is_ours(&fd, &frames)? {
            return Err(io::ErrorKind::Unsupported.into());
        }
        // SAFETY: a plain C struct of integers, for which all zeroes is a value.
        let mut address: libc::sockaddr_ll = unsafe { zeroed() };
        let mut size = size_of::<libc::sockaddr_ll>() as libc::socklen_t;
        // SAFETY: the kernel writes at most `size` bytes to `address`; both outlive the call.
        check(unsafe {
            libc::getsockname(fd.as_raw_fd(), (&raw mut address).cast(), &raw mut size)
        })?;
        let there = interface != 0 && u32::try_from(address.sll_ifindex) == Ok(interface);
        let all = address.sll_protocol == (libc::ETH_P_ALL as u16).to_be();
        if !there || !all || address.sll_halen != 6 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let [a, b, c, d, e, f, ..] = address.sll_addr;
        Ok(Self {
            fd,
            frames,
            index: address.sll_ifindex,
            mac: [a, b, c, d, e, f],
        })
    }

    /// The number of the interface, for `from_open`.
    pub fn interface(&self) -> u32 {
        self.index as u32
    }

    /// The address of the interface.
    pub fn mac(&self) -> Mac {
        self.mac
    }

    /// Also gets frames to this group. The kernel ends that when the socket closes.
    pub fn join(&self, group: Mac) -> io::Result<()> {
        let mut address = [0; 8];
        address[..6].copy_from_slice(&group);
        let request = libc::packet_mreq {
            mr_ifindex: self.index,
            mr_type: libc::PACKET_MR_MULTICAST as u16,
            mr_alen: 6,
            mr_address: address,
        };
        set(
            &self.fd,
            libc::SOL_PACKET,
            libc::PACKET_ADD_MEMBERSHIP,
            &request,
        )
    }

    /// For the queues of the kernel. Not the priority in the tag, which is in the frame.
    pub fn set_priority(&self, priority: u8) -> io::Result<()> {
        set(
            &self.fd,
            libc::SOL_SOCKET,
            libc::SO_PRIORITY,
            &c_int::from(priority),
        )
    }

    /// How long `receive` waits. Zero means for ever.
    pub fn set_timeout(&self, wait: Duration) -> io::Result<()> {
        // Rounded up: a very short time must not become the endless one.
        let wait = wait.saturating_add(Duration::from_nanos(999));
        let value = libc::timeval {
            tv_sec: wait.as_secs().try_into().unwrap_or(libc::time_t::MAX),
            tv_usec: wait.subsec_micros().into(),
        };
        set(&self.fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, &value)
    }

    /// How many frames the kernel keeps while nobody reads. Says how many that are now: check
    /// it, because the kernel gives at most what `net.core.rmem_max` allows. An estimate for a
    /// real card, where even a short frame takes more than 2 KiB; a virtual one keeps more.
    ///
    /// The default is about 80 frames there and 240 on a virtual card. For 8 streams in one
    /// socket that is only 1 to 4 ms. It takes no memory until frames wait. After a long wait
    /// there are old frames in it: throw away what is too late.
    pub fn set_room(&self, frames: usize) -> io::Result<usize> {
        let bytes = c_int::try_from(frames.saturating_mul(ROOM_OF_FRAME) / 2);
        set(
            &self.fd,
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            &bytes.unwrap_or(c_int::MAX),
        )?;
        let mut given = [0 as c_int];
        get(&self.fd, libc::SOL_SOCKET, libc::SO_RCVBUF, &mut given)?;
        Ok(given[0] as usize / ROOM_OF_FRAME)
    }

    /// Frames that the kernel has dropped since the last call, because nobody read this
    /// socket in time. All who hold the socket share this count, and asking clears it.
    /// Whoever gets a socket from somebody else ignores the first answer: it counts from the
    /// beginning of the socket.
    pub fn dropped(&self) -> io::Result<u32> {
        // `struct tpacket_stats`: all frames, and those of them that were dropped.
        let mut counts = [0 as libc::c_uint; 2];
        get(
            &self.fd,
            libc::SOL_PACKET,
            libc::PACKET_STATISTICS,
            &mut counts,
        )?;
        Ok(counts[1])
    }

    /// Sends a whole frame that begins with its Ethernet header. Does not wait for room:
    /// `WouldBlock` if too much is on its way already, here or at the interface, and then
    /// this frame is not sent. Then drop it or try again later: the socket can count as
    /// writable all the time, so waiting for that does not help.
    pub fn send(&self, frame: &[u8]) -> io::Result<()> {
        // SAFETY: the pointer and the length describe `frame`, which outlives the call.
        let sent = unsafe {
            libc::send(
                self.fd.as_raw_fd(),
                frame.as_ptr().cast(),
                frame.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if sent < 0 {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(libc::ENOBUFS) => io::ErrorKind::WouldBlock.into(),
                _ => error,
            });
        }
        Ok(())
    }

    /// Asks the kernel for the time of each frame, received and sent. Not for sound: each sent
    /// frame is copied for it, and has to be fetched with a call of its own. `card` also asks for
    /// the times of the network card, which come only if somebody has turned them on there.
    ///
    /// Linux begins with it in the background: the first frames after this can have none.
    /// After this, call `sent` until it gives `None`, again and again: what waits there takes
    /// its room from the frames that are received.
    pub fn set_stamps(&self, card: bool) -> io::Result<()> {
        let mut flags = libc::SOF_TIMESTAMPING_SOFTWARE
            | libc::SOF_TIMESTAMPING_RX_SOFTWARE
            | libc::SOF_TIMESTAMPING_TX_SOFTWARE;
        if card {
            flags |= libc::SOF_TIMESTAMPING_RAW_HARDWARE
                | libc::SOF_TIMESTAMPING_RX_HARDWARE
                | libc::SOF_TIMESTAMPING_TX_HARDWARE;
        }
        set(&self.fd, libc::SOL_SOCKET, libc::SO_TIMESTAMPING, &flags)
    }

    /// Puts the payload of the next frame into `into`. `None` if the time ran out, a signal
    /// came, or the frame was longer than `into` or not one of ours, and is lost.
    ///
    /// If the interface goes down or away, Linux gives **one** error to one of all who hold
    /// the socket, from this or from `send`, and after that only silence. If it only went
    /// down, frames come again once it is up.
    pub fn receive(&self, into: &mut [u8]) -> io::Result<Option<Received>> {
        Ok(match self.next(into, 0)? {
            Next::Frame(frame) => Some(frame),
            Next::Lost | Next::Nothing => None,
        })
    }

    /// The same, but never waits, and tells a lost frame from none. To take what is there
    /// after one wake-up. Each call takes one frame at most, so whoever counts his calls has a
    /// limit, whatever others send.
    pub fn receive_now(&self, into: &mut [u8]) -> io::Result<Next> {
        self.next(into, libc::MSG_DONTWAIT)
    }

    fn next(&self, into: &mut [u8], flags: c_int) -> io::Result<Next> {
        let mut header = [0u8; HEADER];
        let Some(message) = self.take(&mut header, into, flags)? else {
            return Ok(Next::Nothing);
        };
        let payload = message.length.checked_sub(HEADER);
        let ours = |n: &usize| !message.cut && self.frames.matches(&header, &into[..*n]);
        let Some(length) = payload.filter(ours) else {
            return Ok(Next::Lost);
        };
        let [a, b, c, d, e, f, g, h, i, j, k, l, ..] = header;
        Ok(Next::Frame(Received {
            destination: [a, b, c, d, e, f],
            source: [g, h, i, j, k, l],
            length,
            vlan: message.vlan,
            stamp: message.stamp,
        }))
    }

    /// The next frame that was sent, and when. `None` if none is known by now; it can come
    /// late or never. Puts the whole frame into `into`, so that the caller can tell which one
    /// it was. Some network cards make it longer first, up to 60 bytes and 4 more, so compare
    /// only the beginning, and leave room. If `into` is too short, that time is lost, and it
    /// is an error. Never waits.
    pub fn sent(&self, into: &mut [u8]) -> io::Result<Option<(usize, Stamp)>> {
        loop {
            match self.sent_next(into)? {
                Sent::Stamped(length, stamp) => return Ok(Some((length, stamp))),
                Sent::Unstamped => (),
                Sent::Nothing => return Ok(None),
            }
        }
    }

    /// Takes at most one error-queue record, even when it does not carry a timestamp.
    pub fn sent_next(&self, into: &mut [u8]) -> io::Result<Sent> {
        let flags = libc::MSG_ERRQUEUE | libc::MSG_DONTWAIT;
        if let Some(message) = self.take(&mut [], into, flags)? {
            if message.cut {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            return Ok(message.stamp.map_or(Sent::Unstamped, |stamp| {
                Sent::Stamped(message.length, stamp)
            }));
        }
        Ok(Sent::Nothing)
    }

    /// One message, first into `head` and then into `body`.
    fn take(&self, head: &mut [u8], body: &mut [u8], flags: c_int) -> io::Result<Option<Message>> {
        // Words, so that it is aligned for the control messages.
        let mut control = [0u64; 32];
        let mut parts = [
            libc::iovec {
                iov_base: head.as_mut_ptr().cast::<c_void>(),
                iov_len: head.len(),
            },
            libc::iovec {
                iov_base: body.as_mut_ptr().cast::<c_void>(),
                iov_len: body.len(),
            },
        ];
        // SAFETY: a plain C struct of integers and pointers, for which all zeroes is a value.
        let mut message: libc::msghdr = unsafe { zeroed() };
        message.msg_iov = parts.as_mut_ptr();
        message.msg_iovlen = parts.len() as _;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = size_of_val(&control) as _;
        // SAFETY: every pointer in `message` goes to a buffer above, to `head` or to `body`,
        // with its true length, and all of them outlive the call.
        let got = unsafe { libc::recvmsg(self.fd.as_raw_fd(), &raw mut message, flags) };
        let Ok(length) = usize::try_from(got) else {
            let error = io::Error::last_os_error();
            return match error.kind() {
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(None),
                _ => Err(error),
            };
        };
        // SAFETY: nothing has changed it since `recvmsg`, and `control` is still there.
        let (vlan, stamp) = unsafe { extras(&message) };
        Ok(Some(Message {
            length,
            cut: message.msg_flags & libc::MSG_TRUNC != 0,
            vlan,
            stamp,
        }))
    }
}

/// What a single transmit error-queue read found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Stamped(usize, Stamp),
    Unstamped,
    Nothing,
}

/// What `receive_now` found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Frame(Received),
    /// One was there, but too long for the buffer, or not one of ours. More can follow.
    Lost,
    /// Nothing is there, or a signal came.
    Nothing,
}

struct Message {
    length: usize,
    /// There was more than fitted.
    cut: bool,
    vlan: Option<u16>,
    stamp: Option<Stamp>,
}

/// What came beside the frame.
///
/// # Safety
/// `message` is as `recvmsg` left it, with its control buffer still there.
unsafe fn extras(message: &libc::msghdr) -> (Option<u16>, Option<Stamp>) {
    let (mut vlan, mut stamp) = (None, None);
    // SAFETY: the kernel has set the control buffer and its length.
    let mut item = unsafe { libc::CMSG_FIRSTHDR(message) };
    while !item.is_null() {
        // SAFETY: `CMSG_FIRSTHDR` and `CMSG_NXTHDR` give null or a whole header inside the
        // buffer, which is aligned for it.
        let head = unsafe { &*item };
        match (head.cmsg_level, head.cmsg_type) {
            (libc::SOL_PACKET, libc::PACKET_AUXDATA) => {
                // SAFETY: the kernel puts a `tpacket_auxdata` into this kind of item.
                let data: Option<libc::tpacket_auxdata> = unsafe { value(item) };
                vlan = data
                    .filter(|data| data.tp_status & libc::TP_STATUS_VLAN_VALID != 0)
                    .map(|data| data.tp_vlan_tci);
            }
            (libc::SOL_SOCKET, libc::SCM_TIMESTAMPING) => {
                // The kernel's time, one that is no longer used, and the card's.
                // SAFETY: the kernel puts three `timespec` into this kind of item, on all
                // targets with 64 bits.
                let times: Option<[libc::timespec; 3]> = unsafe { value(item) };
                stamp = times.and_then(|[kernel, _, card]| {
                    let card = nanoseconds(card).map(|ns| Stamp { ns, card: true });
                    card.or(nanoseconds(kernel).map(|ns| Stamp { ns, card: false }))
                });
            }
            _ => {}
        }
        // SAFETY: `item` came from the same message.
        item = unsafe { libc::CMSG_NXTHDR(message, item) };
    }
    (vlan, stamp)
}

/// `None` if the item is too short for it.
///
/// # Safety
/// `item` is a whole item in a control buffer, and the kernel wrote a `T` into it.
unsafe fn value<T: Copy>(item: *const libc::cmsghdr) -> Option<T> {
    // SAFETY: no access, only a computed length.
    let whole = unsafe { libc::CMSG_LEN(size_of::<T>() as u32) };
    // SAFETY: the caller promises a whole header.
    let length = unsafe { (*item).cmsg_len };
    #[allow(clippy::unnecessary_cast, reason = "with musl it is a u32")]
    if (length as usize) < whole as usize {
        return None;
    }
    // SAFETY: the length says that a whole value is there. It may be unaligned.
    Some(unsafe { libc::CMSG_DATA(item).cast::<T>().read_unaligned() })
}

/// All zeroes mean that there is none.
fn nanoseconds(time: libc::timespec) -> Option<u64> {
    let seconds = u64::try_from(time.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?;
    seconds
        .checked_add(u64::try_from(time.tv_nsec).ok()?)
        .filter(|ns| *ns != 0)
}

/// To hand it to another process. Go on there with [`Socket::from_open`].
impl From<Socket> for OwnedFd {
    fn from(socket: Socket) -> Self {
        socket.fd
    }
}

impl AsFd for Socket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// C values that a socket option can have.
///
/// # Safety
/// Any bytes are a value, and it owns nothing.
unsafe trait Plain {}
// SAFETY: integers only.
unsafe impl Plain for c_int {}
// SAFETY: integers only.
unsafe impl Plain for libc::c_uint {}
// SAFETY: integers only.
unsafe impl Plain for libc::timeval {}
// SAFETY: integers only.
unsafe impl Plain for libc::packet_mreq {}
// SAFETY: integers and a raw pointer only.
unsafe impl Plain for libc::sock_fprog {}
// SAFETY: integers only.
unsafe impl Plain for libc::sock_filter {}

#[cfg(test)]
mod tests;
