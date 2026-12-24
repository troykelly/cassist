// SPDX-License-Identifier: Apache-2.0
//! The sockets and the thread of a follower on UDP and IPv4 multicast.

use super::{follower::Follower, now, shared::Shared, Clock};
use crate::broadcast_clock::Profile;
use nix::{
    errno::Errno,
    sys::epoll::{Epoll, EpollCreateFlags, EpollEvent, EpollFlags, EpollTimeout},
};
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    sync::Weak,
    thread,
    time::Duration,
};

const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 1, 129);
/// For messages whose time counts, and for all others.
const PORTS: [u16; 2] = [319, 320];
/// Expedited forwarding (46), as AES67 asks for clock messages.
const TOS: u32 = 46 << 2;
const MAX_MESSAGE: usize = 1_500;
/// Most messages taken from one socket before the other gets its turn.
const BATCH: usize = 64;
/// The state is looked at so often, even if nothing arrives.
const TURN_MS: u16 = 250;
const RETRY: Duration = Duration::from_secs(2);
/// Without a master, the group is joined again so often. If the interface was gone in
/// between, the sockets hear nothing any more and give no error.
const REJOIN_NS: u64 = 10_000_000_000;

/// What to follow, and where.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub profile: Profile,
    /// 0 is usual for AES67, and 127 for ST 2110.
    pub domain: u8,
    /// Address of this computer on the network of the clock.
    pub interface: Ipv4Addr,
    /// Locked only while the error is not larger than this. Twice as much is allowed
    /// before it is lost again.
    pub max_error_ns: u64,
}

pub(super) fn follow(settings: Settings) -> io::Result<Clock> {
    follow_on(settings, PORTS)
}

fn follow_on(settings: Settings, ports: [u16; 2]) -> io::Result<Clock> {
    if settings.profile == Profile::Gptp8021As {
        // Another protocol, on Ethernet and not on UDP.
        return Err(io::ErrorKind::Unsupported.into());
    }
    let mut identity = [0; 8];
    getrandom::fill(&mut identity).map_err(|_| io::Error::other("local entropy unavailable"))?;
    let follower = Follower::new(settings, identity);
    let sockets = Sockets::open(settings.interface, ports)?;
    let clock = Clock::new(super::REACH_NS);
    let shared = std::sync::Arc::downgrade(&clock.shared);
    thread::Builder::new()
        .name("network-time".into())
        .spawn(move || run(follower, sockets, settings.interface, ports, &shared))?;
    Ok(clock)
}

struct Sockets {
    event: UdpSocket,
    general: UdpSocket,
    epoll: Epoll,
}

impl Sockets {
    fn open(interface: Ipv4Addr, ports: [u16; 2]) -> io::Result<Self> {
        let [event, general] = ports.map(|port| open(interface, port));
        let (event, general) = (event?, general?);
        let epoll = Epoll::new(EpollCreateFlags::EPOLL_CLOEXEC)?;
        for socket in [&event, &general] {
            epoll.add(socket, EpollEvent::new(EpollFlags::EPOLLIN, 0))?;
        }
        Ok(Self {
            event,
            general,
            epoll,
        })
    }
}

fn open(interface: Ipv4Addr, port: u16) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // So that another clock program on this computer can run too.
    socket.set_reuse_address(true)?;
    socket.set_multicast_all_v4(false)?;
    socket.set_multicast_ttl_v4(1)?;
    // The grandmaster can be on this computer.
    socket.set_multicast_loop_v4(true)?;
    socket.set_tos_v4(TOS)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddrV4::new(GROUP, port).into())?;
    let socket = socket.into();
    join(&socket, interface)?;
    Ok(socket)
}

/// Needs no rights, unlike the ports. Also for a socket that was a member before.
fn join(socket: &UdpSocket, interface: Ipv4Addr) -> io::Result<()> {
    let socket = SockRef::from(socket);
    // Fails if it is no member.
    let _ = socket.leave_multicast_v4(&GROUP, &interface);
    socket.set_multicast_if_v4(&interface)?;
    socket.join_multicast_v4(&GROUP, &interface)
}

/// Ends once nobody has the clock any more.
fn run(
    mut follower: Follower,
    sockets: Sockets,
    interface: Ipv4Addr,
    ports: [u16; 2],
    shared: &Weak<Shared>,
) {
    let mut joined = now().unwrap_or(0);
    while let Some(shared) = shared.upgrade() {
        let clock = Clock {
            shared,
            reach: super::REACH_NS,
        };
        let turn = turn(&mut follower, &sockets, &clock, ports[0]);
        drop(clock);
        if turn.is_err() {
            // The network can be gone for a while.
            thread::sleep(RETRY);
        }
        let now = now().unwrap_or(joined);
        let is_deaf = follower.wake_at().is_none() && now.saturating_sub(joined) >= REJOIN_NS;
        if turn.is_err() || is_deaf {
            joined = now;
            for socket in [&sockets.event, &sockets.general] {
                // Fails while the interface is gone. Then it is tried again.
                let _ = join(socket, interface);
            }
        }
    }
}

fn turn(follower: &mut Follower, sockets: &Sockets, clock: &Clock, port: u16) -> io::Result<()> {
    for socket in [&sockets.event, &sockets.general] {
        for _ in 0..BATCH {
            let mut bytes = [0; MAX_MESSAGE];
            match socket.recv(&mut bytes) {
                Ok(length) => follower.receive(&bytes[..length], now()?),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
    let sent = match follower.question(now()?) {
        Some(question) => sockets
            .event
            .send_to(&question, SocketAddrV4::new(GROUP, port))
            .map(drop),
        None => Ok(()),
    };
    let time = now()?;
    let (state, mapping) = follower.state(time);
    clock.publish(state, mapping);
    sent?;
    let wait = follower
        .wake_at()
        .map_or(u64::MAX, |at| at.saturating_sub(time));
    let wait = u16::try_from(wait.div_ceil(1_000_000)).unwrap_or(u16::MAX);
    let wait = EpollTimeout::from(wait.min(TURN_MS));
    match sockets.epoll.wait(&mut [EpollEvent::empty(); 2], wait) {
        Ok(_) | Err(Errno::EINTR) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            message::{made_up, Port},
            State,
        },
        *,
    };
    use std::time::Instant;

    /// A made-up master on this computer, with the time of this computer plus a constant.
    #[test]
    #[ignore = "needs multicast on the loopback interface"]
    fn follows_a_master_over_real_sockets() {
        const AHEAD: u64 = 1_800_000_000_000_000_000;
        const PORTS: [u16; 2] = [23_319, 23_320];
        let interface = Ipv4Addr::LOCALHOST;
        let settings = Settings {
            profile: Profile::Aes67Ptp,
            domain: 0,
            interface,
            max_error_ns: 1_000_000,
        };
        let clock = follow_on(settings, PORTS).unwrap();
        let master = Sockets::open(interface, PORTS).unwrap();
        let from = Port {
            clock: [9; 8],
            number: 1,
        };
        let send = |socket: &UdpSocket, bytes: &[u8], port| {
            socket
                .send_to(bytes, SocketAddrV4::new(GROUP, port))
                .unwrap();
        };
        let started = Instant::now();
        let mut turn = 0_u16;
        let mut good = 0;
        while good < 100 {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "{:?}",
                clock.state()
            );
            turn += 1;
            if turn % 20 == 1 {
                send(&master.general, &made_up::announce(from, turn, 1), PORTS[1]);
            }
            let time = made_up::time(now().unwrap() + AHEAD);
            let sync = made_up::message(0, [0, 0], from, turn, -6, &time);
            send(&master.event, &sync, PORTS[0]);
            let mut bytes = [0; MAX_MESSAGE];
            while let Ok(length) = master.event.recv(&mut bytes) {
                if length == 44 && bytes[0] == 1 {
                    let time = now().unwrap() + AHEAD;
                    let response = made_up::response(from, &bytes[..length], time);
                    send(&master.general, &response, PORTS[1]);
                }
            }
            thread::sleep(Duration::from_millis(15));
            if let State::Locked(source) = clock.state() {
                let local = now().unwrap();
                let time = clock.network_at(local).unwrap();
                assert_eq!(source.domain.grandmaster, from.clock);
                assert!(time.ns.abs_diff(local + AHEAD) <= time.error_ns);
                good += 1;
            }
        }
        // The thread ends with the last clock and gives the ports back.
        let weak = std::sync::Arc::downgrade(&clock.shared);
        drop(clock);
        thread::sleep(Duration::from_millis(600));
        assert_eq!(weak.strong_count(), 0);
    }
}
