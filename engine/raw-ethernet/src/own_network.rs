// SPDX-License-Identifier: Apache-2.0

use crate::{get, set};
use std::{ffi::c_int, io, os::fd::AsFd};

/// From now on this IPv4 UDP socket normally uses no router: it reaches the networks that its
/// computer is directly connected to, and multicast groups. The kernel ignores the option for
/// IPv6, so that is refused.
///
/// **Set the interface for multicast** (`IP_MULTICAST_IF`), or bind it to an address of ours.
/// Otherwise the group is no longer reached where only the default route leads to it.
///
/// "Directly" is what the routing table says. A route without a router counts too: the default
/// one of a link between two computers, and that of a VPN, which can lead to the whole Internet.
/// So does one that an administrator has marked as direct although it has a router. If the socket
/// or a packet has an interface set for all it sends (`SO_BINDTODEVICE`, `IP_UNICAST_IF`,
/// `IP_PKTINFO`; not `IP_MULTICAST_IF`), any address is asked for in its network, and a router
/// there may answer for it.
///
/// By itself this only prevents mistakes. It is a limit for a process that can call neither
/// `setsockopt`, which takes it back, nor `sendmsg`, `sendmmsg` or `io_uring`, which can name a
/// router for each packet. A source route that was set before stays, so use a new socket.
pub fn stay_in_own_network(socket: impl AsFd) -> io::Result<()> {
    // A second descriptor of the same socket.
    let fd = socket.as_fd().try_clone_to_owned()?;
    for (name, wanted) in [
        (libc::SO_DOMAIN, libc::AF_INET),
        (libc::SO_TYPE, libc::SOCK_DGRAM),
    ] {
        let mut value = [0 as c_int];
        get(&fd, libc::SOL_SOCKET, name, &mut value)?;
        if value != [wanted] {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    set(&fd, libc::SOL_SOCKET, libc::SO_DONTROUTE, &(1 as c_int))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        netlink::tests::{alone, ip},
        Socket,
    };
    use std::{
        mem::size_of,
        net::{TcpListener, UdpSocket},
        os::fd::AsRawFd,
        time::Duration,
    };

    #[test]
    fn only_an_ipv4_udp_socket_is_accepted() {
        stay_in_own_network(UdpSocket::bind("127.0.0.1:0").unwrap()).unwrap();
        assert!(stay_in_own_network(TcpListener::bind("127.0.0.1:0").unwrap()).is_err());
        assert!(stay_in_own_network(UdpSocket::bind("[::1]:0").unwrap()).is_err());
        assert!(stay_in_own_network(std::fs::File::open("/dev/null").unwrap()).is_err());
    }

    /// Which of the packets that `send` sends leave raw-a. Each has its own first byte.
    fn leave(send: impl Fn()) -> Vec<u8> {
        let wire = Socket::open("raw-b", libc::ETH_P_IP as u16).unwrap();
        wire.set_timeout(Duration::from_millis(200)).unwrap();
        send();
        let (mut into, mut found) = ([0; 200], vec![]);
        while let Some(got) = wire.receive(&mut into).unwrap() {
            // IPv4 without options, and UDP: 28 bytes before the content, marked with "own".
            if let [mark, b'o', b'w', b'n', ..] = into[..got.length].get(28..).unwrap_or_default() {
                found.push(*mark);
            }
        }
        found.sort_unstable();
        found
    }

    #[test]
    #[ignore = "needs a network namespace with raw-a and raw-b, and the right to change it"]
    fn no_packet_goes_to_a_router_and_the_group_is_still_reached() {
        let _alone = alone();
        // The neighbours are fixed, so that a packet leaves at once and not after a question.
        ip("addr add 198.51.100.1/24 dev raw-a\n\
            neigh replace 198.51.100.2 lladdr 02:00:00:00:00:99 dev raw-a nud permanent\n\
            neigh replace 203.0.113.9 lladdr 02:00:00:00:00:99 dev raw-a nud permanent\n\
            route add default via 198.51.100.2\n");
        // As the one for mDNS: bound to an address of ours, and to all of them with the interface
        // for multicast set.
        let bound = UdpSocket::bind("198.51.100.1:0").unwrap();
        let open = UdpSocket::bind("0.0.0.0:0").unwrap();
        let ours = libc::in_addr {
            s_addr: u32::from_ne_bytes([198, 51, 100, 1]),
        };
        // SAFETY: the pointer and the size describe `ours`, which outlives the call. The kernel
        // only reads it.
        let set = unsafe {
            libc::setsockopt(
                open.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_MULTICAST_IF,
                (&raw const ours).cast(),
                size_of::<libc::in_addr>() as libc::socklen_t,
            )
        };
        assert_eq!(set, 0);
        let found = [bound, open].map(|socket| {
            let send = || {
                for (mark, to) in [(1, "198.51.100.2"), (2, "224.0.0.251"), (3, "203.0.113.9")] {
                    // An error is as good as silence. What counts is what leaves.
                    let _ = socket.send_to(&[mark, b'o', b'w', b'n'], (to, 5353));
                }
            };
            let before = leave(send);
            stay_in_own_network(&socket).unwrap();
            let after = leave(send);
            (before, after)
        });
        // The routes and neighbours go with it.
        ip("addr del 198.51.100.1/24 dev raw-a\n");
        for (before, after) in found {
            assert_eq!(before, [1, 2, 3]);
            assert_eq!(after, [1, 2]);
        }
    }
}
