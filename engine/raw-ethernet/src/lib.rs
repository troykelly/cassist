// SPDX-License-Identifier: Apache-2.0
//! Raw Ethernet frames of one protocol on one network interface, for Linux.
//!
//! AVB does not use IP, so the engine needs a packet socket. The safe crates that it has do
//! not offer one with the VLAN tag of a received frame. The engine forbids unsafe code, so
//! the few calls that need it are here, and nothing else is. It needs `CAP_NET_RAW`.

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

pub type Mac = [u8; 6];

/// Destination, source and protocol.
const HEADER: usize = 14;
/// Not in `libc` 0.2.191 by this name. Linux 4.20 and later.
const IGNORE_OUTGOING: c_int = 23;

pub struct Socket {
    fd: OwnedFd,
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

/// The kernel drops frames of other protocols before it copies them. The tag is out of the
/// frame by then, so the protocol is always at byte 12.
fn only(fd: &OwnedFd, protocol: u16) -> io::Result<()> {
    let step = |code: u32, jt, jf, k| libc::sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    };
    let mut steps = [
        step(libc::BPF_LD | libc::BPF_H | libc::BPF_ABS, 0, 0, 12),
        step(
            libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
            0,
            1,
            protocol.into(),
        ),
        step(libc::BPF_RET | libc::BPF_K, 0, 0, u32::MAX),
        step(libc::BPF_RET | libc::BPF_K, 0, 0, 0),
    ];
    let program = libc::sock_fprog {
        len: steps.len() as u16,
        filter: steps.as_mut_ptr(),
    };
    // The kernel copies the steps during the call, and they live until its end.
    set(fd, libc::SOL_SOCKET, libc::SO_ATTACH_FILTER, &program)
}

impl Socket {
    /// Gets only frames of this protocol, and only from this interface.
    pub fn open(interface: &str, protocol: u16) -> io::Result<Self> {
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
        only(&fd, protocol)?;
        set(&fd, libc::SOL_PACKET, IGNORE_OUTGOING, &1)?;
        // Linux takes the tag out of the frame. This gives it back beside the frame.
        set(&fd, libc::SOL_PACKET, libc::PACKET_AUXDATA, &1)?;
        // SAFETY: a plain C struct of integers, for which all zeroes is a value.
        let mut address: libc::sockaddr_ll = unsafe { zeroed() };
        address.sll_family = libc::AF_PACKET as u16;
        // All protocols, and `only` picks ours. For a socket of one protocol, Linux drops the
        // tag of a VLAN that the interface does not have.
        address.sll_protocol = (libc::ETH_P_ALL as u16).to_be();
        address.sll_ifindex = index;
        let mut size = size_of::<libc::sockaddr_ll>() as libc::socklen_t;
        // SAFETY: the pointer and the size describe `address`, which outlives the call.
        check(unsafe { libc::bind(fd.as_raw_fd(), (&raw const address).cast(), size) })?;
        // SAFETY: the kernel writes at most `size` bytes to `address`; both outlive the call.
        check(unsafe {
            libc::getsockname(fd.as_raw_fd(), (&raw mut address).cast(), &raw mut size)
        })?;
        if address.sll_halen != 6 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let [a, b, c, d, e, f, ..] = address.sll_addr;
        Ok(Self {
            fd,
            index,
            mac: [a, b, c, d, e, f],
        })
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
        let value = libc::timeval {
            tv_sec: wait.as_secs().try_into().unwrap_or(libc::time_t::MAX),
            tv_usec: wait.subsec_micros().into(),
        };
        set(&self.fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, &value)
    }

    /// Sends a whole frame that begins with its Ethernet header.
    pub fn send(&self, frame: &[u8]) -> io::Result<()> {
        // SAFETY: the pointer and the length describe `frame`, which outlives the call.
        let sent =
            unsafe { libc::send(self.fd.as_raw_fd(), frame.as_ptr().cast(), frame.len(), 0) };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Asks the kernel for the time of each frame, received and sent. `card` also asks for
    /// the times of the network card, which come only if somebody has turned them on there.
    ///
    /// Linux begins with it in the background: the first frames after this can have none.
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

    /// Puts the payload of the next frame into `into`. `None` if the time ran out, or if the
    /// frame was longer than `into`.
    ///
    /// If the interface goes down or away, Linux gives **one** error, and after that only
    /// silence. `send` fails each time.
    pub fn receive(&self, into: &mut [u8]) -> io::Result<Option<Received>> {
        let mut header = [0u8; HEADER];
        let Some(message) = self.take(&mut header, into, 0)? else {
            return Ok(None);
        };
        let [a, b, c, d, e, f, g, h, i, j, k, l, ..] = header;
        Ok(message.length.checked_sub(HEADER).map(|length| Received {
            destination: [a, b, c, d, e, f],
            source: [g, h, i, j, k, l],
            length,
            vlan: message.vlan,
            stamp: message.stamp,
        }))
    }

    /// When an earlier frame was sent, if that is known by now. It can come late or never.
    /// Puts the whole frame into `into`, as it was given to `send`, so that the caller can
    /// tell which one it was. Never waits.
    pub fn sent(&self, into: &mut [u8]) -> io::Result<Option<(usize, Stamp)>> {
        let flags = libc::MSG_ERRQUEUE | libc::MSG_DONTWAIT;
        let message = self.take(&mut [], into, flags)?;
        Ok(message.and_then(|message| Some((message.length, message.stamp?))))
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
        if message.msg_flags & libc::MSG_TRUNC != 0 {
            return Ok(None);
        }
        let (vlan, stamp) = extras(&message);
        Ok(Some(Message {
            length,
            vlan,
            stamp,
        }))
    }
}

struct Message {
    length: usize,
    vlan: Option<u16>,
    stamp: Option<Stamp>,
}

/// What came beside the frame. `message` must be as `recvmsg` left it, with its control
/// buffer still there.
fn extras(message: &libc::msghdr) -> (Option<u16>, Option<Stamp>) {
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
                // SAFETY: the kernel puts three `timespec` into this kind of item.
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

impl AsFd for Socket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// Plain C values that a socket option can have.
trait Plain {}
impl Plain for c_int {}
impl Plain for libc::c_uint {}
impl Plain for libc::timeval {}
impl Plain for libc::packet_mreq {}
impl Plain for libc::sock_fprog {}

#[cfg(test)]
mod tests;
