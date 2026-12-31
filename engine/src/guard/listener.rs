// SPDX-License-Identifier: Apache-2.0
//! The TCP listener that systemd opens and passes to the player. The service
//! may not create network sockets, so neither the player nor `ffmpeg` can.

use super::{listens_everywhere, private_address};
use socket2::{Protocol, SockRef, Type};
use std::{
    env::VarError,
    net::TcpListener,
    ops::Range,
    os::fd::OwnedFd,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

/// `FileDescriptorName=` in the socket unit.
const NAME: &str = "cassist-lan";
/// For browsers, on the usual ports. Nothing serves them yet, so they are closed here.
const OTHERS: [&str; 2] = ["cassist-https", "cassist-http"];
/// systemd passes descriptors from this number on.
const FIRST: u32 = 3;
const INVALID: &str = "lan_listener_invalid";

/// Takes whatever systemd passed, or `None` if that is nothing. An error
/// concerns only network control: the player must start all the same.
///
/// Call this first, before any thread or child exists and before anything is
/// opened, also without network control: a passed descriptor is inherited by
/// every child until it is taken. After an error, everything passed is closed.
/// It works once, because the numbers can belong to something else later.
///
/// If `LISTEN_PID` names another process, nothing is taken or closed, unless one
/// of the variables is not text: that is an error like any other.
pub(crate) fn take() -> Result<Option<TcpListener>, &'static str> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    if TAKEN.swap(true, Ordering::Relaxed) {
        return Err(INVALID);
    }
    let taken = passed();
    if taken.is_err() {
        close_inherited();
    }
    taken
}

/// Local-only startup has no children. Reject invalid activation rather than
/// sweeping unrelated descriptors on the error path.
pub(crate) fn discard() -> Result<(), &'static str> {
    passed().map(drop)
}

fn passed() -> Result<Option<TcpListener>, &'static str> {
    let variable = |name| match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(VarError::NotPresent) => Ok(None),
        Err(VarError::NotUnicode(_)) => Err(INVALID),
    };
    let count = count(
        variable("LISTEN_PID")?.as_deref(),
        variable("LISTEN_FDS")?.as_deref(),
        std::process::id(),
    )?;
    // The crate takes the numbers on trust. Owning one that is not open would
    // later close a descriptor of someone else.
    if !are_open(FIRST..FIRST.checked_add(count).ok_or(INVALID)?) {
        return Err(INVALID);
    }
    let passed = sd_listen_fds::get().map_err(|_| INVALID)?;
    let passed = passed.into_iter();
    choose(passed.map(|(name, inherited)| (name, inherited.into_std())))
}

/// Each name at most once, and no other one.
fn choose(
    passed: impl Iterator<Item = (Option<String>, OwnedFd)>,
) -> Result<Option<TcpListener>, &'static str> {
    let mut known = Vec::with_capacity(1 + OTHERS.len());
    let mut own = None;
    for (name, inherited) in passed {
        let name = name.ok_or(INVALID)?;
        if known.contains(&name) {
            return Err(INVALID);
        }
        if !OTHERS.contains(&name.as_str()) {
            own = Some(check(Some(&name), inherited)?);
        }
        known.push(name);
    }
    if own.is_none() && !known.is_empty() {
        return Err(INVALID);
    }
    Ok(own)
}

fn are_open(mut numbers: Range<u32>) -> bool {
    numbers.all(|number| Path::new(&format!("/proc/self/fd/{number}")).is_symlink())
}

/// Without a usable count, nobody owns what was passed. Nothing else is open
/// this early, so all of it goes. This needs `/proc`, as playing itself does.
fn close_inherited() {
    let numbers: Vec<u32> = std::fs::read_dir("/proc/self/fd")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|number| *number >= FIRST)
        .collect();
    // One of them was the listing itself, which is closed by now.
    for number in numbers {
        let _ = i32::try_from(number).map(nix::unistd::close);
    }
}

/// How many descriptors were passed to this process, not to a parent of it.
fn count(pid: Option<&str>, count: Option<&str>, own: u32) -> Result<u32, &'static str> {
    let (Some(pid), Some(count)) = (pid, count) else {
        return Ok(0);
    };
    if pid.parse::<u32>().map_err(|_| INVALID)? != own {
        return Ok(0);
    }
    count.parse().map_err(|_| INVALID)
}

fn check(name: Option<&str>, inherited: OwnedFd) -> Result<TcpListener, &'static str> {
    // systemd clears close-on-exec. The copy has it, and the original goes.
    let own = inherited.try_clone().map_err(|_| INVALID)?;
    drop(inherited);
    let socket = SockRef::from(&own);
    let listens = socket.r#type().is_ok_and(|kind| kind == Type::STREAM)
        && socket.protocol().is_ok_and(|it| it == Some(Protocol::TCP))
        && socket.is_listener().unwrap_or(false);
    if name != Some(NAME) || !listens {
        return Err(INVALID);
    }
    let address = socket
        .local_addr()
        .ok()
        .and_then(|address| address.as_socket());
    let address = address.ok_or(INVALID)?;
    match address.ip().is_unspecified() {
        // Otherwise it would seem to answer at IPv4 addresses too.
        true if address.is_ipv6() && socket.only_v6().unwrap_or(true) => return Err(INVALID),
        true => listens_everywhere(address)?,
        false => private_address(address)?,
    };
    Ok(TcpListener::from(own))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::fcntl::{fcntl, FcntlArg, FdFlag};
    use socket2::{Domain, Socket};
    use std::{
        net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket},
        os::{
            fd::IntoRawFd,
            linux::net::SocketAddrExt,
            unix::net::{SocketAddr as UnixAddress, UnixListener},
        },
    };

    fn listener(address: Ipv4Addr) -> TcpListener {
        TcpListener::bind((address, 0)).unwrap()
    }

    /// The only test that may call it. Nothing is passed to a test program.
    #[test]
    fn takes_only_once() {
        assert!(matches!(take(), Ok(None)));
        assert_eq!(take().unwrap_err(), INVALID);
    }

    #[test]
    fn counts_only_what_is_meant_for_this_process() {
        for (pid, passed, expected) in [
            (None, None, Ok(0)),
            (None, Some("1"), Ok(0)),
            (Some("7"), None, Ok(0)),
            (Some("8"), Some("1"), Ok(0)),
            (Some("7"), Some("0"), Ok(0)),
            (Some("7"), Some("2"), Ok(2)),
            (Some("7"), Some(""), Err(INVALID)),
            (Some("7"), Some("-1"), Err(INVALID)),
            (Some("7"), Some("4294967296"), Err(INVALID)),
            (Some("seven"), Some("1"), Err(INVALID)),
        ] {
            assert_eq!(count(pid, passed, 7), expected, "{pid:?} {passed:?}");
        }
    }

    #[test]
    fn knows_which_descriptors_are_open() {
        let open = u32::try_from(listener(Ipv4Addr::LOCALHOST).into_raw_fd()).unwrap();
        assert!(are_open(open..open + 1));
        assert!(are_open(open..open));
        assert!(!are_open(u32::MAX - 1..u32::MAX));
    }

    #[test]
    fn keeps_the_listener_and_hides_it_from_children() {
        let passed = listener(Ipv4Addr::LOCALHOST);
        let address = passed.local_addr().unwrap();
        fcntl(&passed, FcntlArg::F_SETFD(FdFlag::empty())).unwrap();
        let taken = check(Some(NAME), passed.into()).unwrap();
        assert_eq!(taken.local_addr().unwrap(), address);
        let flags = fcntl(&taken, FcntlArg::F_GETFD).unwrap();
        assert!(FdFlag::from_bits_retain(flags).contains(FdFlag::FD_CLOEXEC));
        let client = TcpStream::connect(address).unwrap();
        let (_, peer) = taken.accept().unwrap();
        assert_eq!(client.local_addr().unwrap(), peer);
    }

    #[test]
    fn refuses_anything_but_one_private_tcp_listener_with_its_name() {
        let refused = |name, fd: OwnedFd| check(name, fd).unwrap_err();
        for name in [None, Some(""), Some("other")] {
            let passed = listener(Ipv4Addr::LOCALHOST);
            assert_eq!(refused(name, passed.into()), INVALID, "{name:?}");
        }
        let open = listener(Ipv4Addr::LOCALHOST);
        let connected = TcpStream::connect(open.local_addr().unwrap()).unwrap();
        assert_eq!(refused(Some(NAME), connected.into()), INVALID);
        let datagrams = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        assert_eq!(refused(Some(NAME), datagrams.into()), INVALID);
        let name = format!("cassist-listener-{}", std::process::id());
        let abstract_name = UnixAddress::from_abstract_name(name).unwrap();
        let local = UnixListener::bind_addr(&abstract_name).unwrap();
        assert_eq!(refused(Some(NAME), local.into()), INVALID);
    }

    #[test]
    fn takes_the_listener_for_all_addresses_and_leaves_the_other_ports() {
        let one = |name: &str| {
            let passed = listener(Ipv4Addr::UNSPECIFIED);
            assert!(matches!(passed.local_addr(), Ok(SocketAddr::V4(_))));
            (Some(name.to_owned()), OwnedFd::from(passed))
        };
        for (only_v6, expected) in [(false, true), (true, false)] {
            let socket = Socket::new(Domain::IPV6, Type::STREAM, None).unwrap();
            socket.set_only_v6(only_v6).unwrap();
            let all = SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0));
            socket.bind(&all.into()).unwrap();
            socket.listen(1).unwrap();
            assert_eq!(check(Some(NAME), socket.into()).is_ok(), expected);
        }
        let taken = |names: &[&str]| {
            let passed: Vec<_> = names.iter().map(|name| one(name)).collect();
            choose(passed.into_iter()).map(|own| own.is_some())
        };
        assert_eq!(taken(&[]), Ok(false));
        for names in [
            &[NAME][..],
            &[NAME, "cassist-http"],
            &["cassist-https", NAME, "cassist-http"],
        ] {
            assert_eq!(taken(names), Ok(true), "{names:?}");
        }
        for names in [
            &["cassist-https"][..],
            &[NAME, NAME],
            &[NAME, "cassist-http", "cassist-http"],
            &[NAME, "other"],
        ] {
            assert_eq!(taken(names), Err(INVALID), "{names:?}");
        }
    }
}
