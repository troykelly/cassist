// SPDX-License-Identifier: Apache-2.0
//! The sockets and the thread of a follower on UDP and IPv4 multicast.

use super::{filter, follower::Follower, shared::Shared, Clock, State};
use crate::{broadcast_clock::Profile, io::RawTime};
use nix::{
    errno::Errno,
    sys::{
        epoll::{Epoll, EpollCreateFlags, EpollEvent, EpollFlags, EpollTimeout},
        eventfd::{EfdFlags, EventFd},
    },
};
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    sync::Arc,
    thread,
    time::Duration,
};

const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 1, 129);
/// For messages whose time counts, and for all others.
const PORTS: [u16; 2] = [319, 320];
/// Expedited forwarding (46), as AES67 asks for clock messages.
const TOS: u32 = 46 << 2;
const MAX_MESSAGE: usize = 1_500;
/// While there is a clock, the state is looked at so often, even if nothing arrives.
const TURN_NS: u64 = 250_000_000;
/// This much later than planned, the thread stood still. The kernel waits by a clock that time
/// services bend by up to a tenth, so an eighth of the wait is added.
pub(super) const STALL_NS: u64 = 20_000_000;
/// The state is given again after so long, even if nothing was measured.
const TELL_NS: u64 = 500_000_000;
const RETRY: Duration = Duration::from_secs(2);
/// While no time arrives, the group is joined again so often. If the interface was gone in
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
    let (own, domain) = follower.identity();
    for (socket, keep) in [
        (&sockets.event, filter::times(domain)),
        (&sockets.general, filter::others(domain, own)),
    ] {
        SockRef::from(socket).attach_filter(&keep)?;
    }
    let end = Arc::new(EventFd::from_flags(EfdFlags::EFD_CLOEXEC)?);
    sockets.epoll.add(&*end, readable(END))?;
    let mut clock = Clock::new(super::REACH_NS);
    clock.end = Some(Arc::new(End(Arc::clone(&end))));
    let shared = Arc::clone(&clock.shared);
    thread::Builder::new()
        .name("network-time".into())
        .spawn(move || {
            let _end = end;
            let shared = Followed(shared, None);
            run(follower, sockets, settings.interface, ports[0], &shared.0);
        })?;
    Ok(clock)
}

const EVENT: u64 = 0;
const GENERAL: u64 = 1;
const END: u64 = 2;

fn readable(token: u64) -> EpollEvent {
    EpollEvent::new(EpollFlags::EPOLLIN, token)
}

/// Goes with the last clock, and wakes the thread to end it.
pub(super) struct End(Arc<EventFd>);

impl End {
    pub(super) fn new(end: Arc<EventFd>) -> Self {
        Self(end)
    }
}

impl Drop for End {
    fn drop(&mut self) {
        let _ = self.0.write(1);
    }
}

/// Belongs to the thread that follows. If that ends by a fault of its own, nobody would say any
/// more that the time is old.
pub(super) struct Followed(
    pub(super) Arc<Shared>,
    pub(super) Option<super::gptp::Shown>,
);

impl Drop for Followed {
    fn drop(&mut self) {
        if let Some(shown) = &self.1 {
            super::gptp::clear_shown(shown);
        }
        self.0.publish(State::Lost, None);
    }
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
        epoll.add(&event, readable(EVENT))?;
        epoll.add(&general, readable(GENERAL))?;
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
fn run(mut follower: Follower, sockets: Sockets, interface: Ipv4Addr, port: u16, shared: &Shared) {
    let mut joined = RawTime::now().ns();
    let mut last = (State::Searching, None);
    let mut told = joined;
    let mut planned = joined;
    loop {
        let begins = planned;
        let until = next_turn(&follower, begins, joined);
        planned = begins.saturating_add(until);
        let events = sockets.wait(until);
        let woken = RawTime::now().ns();
        if woken.saturating_sub(planned) > STALL_NS + until / 8 {
            follower.stalled(woken - planned, woken);
        }
        let turn = match events {
            Ok(events) if events.contains(END) => return,
            Ok(events) => turn(&mut follower, &sockets, &events, port),
            Err(error) => Err(error),
        };
        if turn.is_err() {
            // The network can be gone for a while.
            thread::sleep(RETRY);
        }
        let now = RawTime::now().ns();
        if now.saturating_sub(woken) > STALL_NS {
            follower.stalled(now - woken, now);
        }
        planned = now;
        let (state, mapping) = follower.state(now);
        let news = (state, follower.last_measured());
        if news != last || mapping.is_some() && now.saturating_sub(told) >= TELL_NS {
            last = news;
            told = now;
            shared.publish(state, mapping);
        }
        let is_deaf = !follower.is_hearing(now) && now.saturating_sub(joined) >= REJOIN_NS;
        if turn.is_err() || is_deaf {
            joined = now;
            for socket in [&sockets.event, &sockets.general] {
                // Fails while the interface is gone. Then it is tried again.
                let _ = join(socket, interface);
            }
        }
    }
}

/// How long to wait, in ns, if no message comes.
fn next_turn(follower: &Follower, now: u64, joined: u64) -> u64 {
    if follower.is_idle() {
        return (joined + REJOIN_NS).saturating_sub(now);
    }
    let question = follower.wake_at().map(|at| at.saturating_sub(now));
    question.unwrap_or(TURN_NS).min(TURN_NS)
}

/// What the kernel named.
struct Events([EpollEvent; 3], usize);

impl Events {
    fn contains(&self, token: u64) -> bool {
        let mut named = self.0[..self.1].iter();
        named.any(|event| event.data() == token)
    }
}

impl Sockets {
    fn wait(&self, ns: u64) -> io::Result<Events> {
        let wait = u16::try_from(ns.div_ceil(1_000_000)).unwrap_or(u16::MAX);
        let mut events = [EpollEvent::empty(); 3];
        match self.epoll.wait(&mut events, EpollTimeout::from(wait)) {
            Ok(count) => Ok(Events(events, count)),
            Err(Errno::EINTR) => Ok(Events(events, 0)),
            Err(error) => Err(error.into()),
        }
    }
}

/// Takes one message of each socket that has any. The kernel names it again if there are more.
fn turn(follower: &mut Follower, sockets: &Sockets, events: &Events, port: u16) -> io::Result<()> {
    for (token, socket) in [(EVENT, &sockets.event), (GENERAL, &sockets.general)] {
        if !events.contains(token) {
            continue;
        }
        let mut bytes = [0; MAX_MESSAGE];
        match socket.recv(&mut bytes) {
            Ok(length) => follower.receive(&bytes[..length], RawTime::now().ns()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
    }
    let Some(at) = follower.wake_at() else {
        return Ok(());
    };
    let now = RawTime::now().ns();
    if now >= at {
        if let Some(question) = follower.question(now) {
            let to = SocketAddrV4::new(GROUP, port);
            sockets.event.send_to(&question, to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        super::message::{made_up, Port},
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
            let time = made_up::time(RawTime::now().ns() + AHEAD);
            let sync = made_up::message(0, [0, 0], from, turn, -6, &time);
            send(&master.event, &sync, PORTS[0]);
            // Answers at once: the time in an answer is that of its arrival, so each moment
            // that a question waits makes the time less exact.
            let next = Instant::now() + Duration::from_millis(15);
            while Instant::now() < next {
                let mut bytes = [0; MAX_MESSAGE];
                match master.event.recv(&mut bytes) {
                    Ok(length) if length == 44 && bytes[0] == 1 => {
                        let time = RawTime::now().ns() + AHEAD;
                        let response = made_up::response(from, &bytes[..length], time);
                        send(&master.general, &response, PORTS[1]);
                    }
                    Ok(_) => {}
                    Err(_) => thread::sleep(Duration::from_micros(100)),
                }
            }
            if let State::Locked(source) = clock.state() {
                let local = RawTime::now();
                let time = clock.network_at(local).unwrap();
                assert_eq!(source.domain.grandmaster, from.clock);
                assert!(time.ns.abs_diff(local.ns() + AHEAD) <= time.error_ns);
                good += 1;
            }
        }
        // The thread ends with the last clock and gives the ports back.
        let weak = std::sync::Arc::downgrade(&clock.shared);
        drop(clock);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(weak.strong_count(), 0);
    }

    #[test]
    fn without_a_clock_it_wakes_only_to_join_again() {
        let settings = Settings {
            profile: Profile::Aes67Ptp,
            domain: 0,
            interface: Ipv4Addr::LOCALHOST,
            max_error_ns: 1_000_000,
        };
        const SECOND: u64 = 1_000_000_000;
        let mut follower = Follower::new(settings, [7; 8]);
        assert_eq!(next_turn(&follower, 5 * SECOND, 3 * SECOND), 8 * SECOND);
        assert_eq!(next_turn(&follower, 20 * SECOND, 3 * SECOND), 0);
        let from = Port {
            clock: [1; 8],
            number: 1,
        };
        for sequence in 0..2 {
            let announce = made_up::announce(from, sequence, 1);
            follower.receive(&announce, 20 * SECOND);
        }
        // Then a question is due at once.
        assert_eq!(next_turn(&follower, 20 * SECOND, 3 * SECOND), 0);
        follower.question(20 * SECOND).unwrap();
        assert_eq!(next_turn(&follower, 20 * SECOND, 3 * SECOND), TURN_NS);
    }
}
