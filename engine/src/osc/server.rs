// SPDX-License-Identifier: Apache-2.0
//! Open Sound Control over UDP and TCP, for the senders that the owner allowed, and nobody
//! else. An address can be forged, and nothing is encrypted: whoever shows a form for these
//! settings has to say so.

use super::{
    control::{Access, Packet, Router, Session, Teller},
    Framing, Unwrapper, MAX_PACKET,
};
use socket2::{Domain, SockRef, Socket, TcpKeepalive, Type};
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::watch,
    task::JoinSet,
    time::{sleep, sleep_until, timeout, Instant},
};

/// Where Cassist listens, and where a controller does, unless the owner says otherwise.
pub const PORT: u16 = 8_000;
pub const FEEDBACK_PORT: u16 = 9_000;
/// TCP connections at a time, for each sender.
const MAX_CONNECTIONS: usize = 4;
/// A receiver that has not taken an answer after so long is gone.
const WRITE_LIMIT: Duration = Duration::from_secs(5);
/// Changes are collected for so long, so that a fade is not a flood.
const NEWS_EVERY: Duration = Duration::from_millis(50);
const RECEIVE_BYTES: usize = 4_096;

/// Over UDP, an address can be forged, so somebody else can ask in the name of a controller.
/// Then it gets the whole state only so often, and never more bytes in a second than this,
/// with those of the network, and so many more after a silence.
const ALL_EVERY: Duration = Duration::from_secs(5);
const BYTES_PER_SECOND: i64 = 64 * 1_024;
const BURST: i64 = 16 * 1_024;
/// Of IPv6 and UDP, which is more than with IPv4, for each part of a packet.
const HEADERS: usize = 48;
const PART: usize = 1_400;
/// The allowance is counted so finely that nothing is lost, however often it is asked for.
const UNITS: i64 = 1_000_000_000;

/// One other computer that may send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sender {
    pub address: IpAddr,
    pub access: Access,
    /// Where it gets answers and news over UDP. Over TCP they go back the same way.
    pub feedback_port: u16,
    pub with_titles: bool,
}

/// Says by a change of its number that [`Router::state`] is another one.
pub type News = watch::Receiver<u64>;

pub struct Server {
    udp: UdpSocket,
    tcp: TcpListener,
    senders: Vec<Sender>,
}

/// Seconds since 1900, times 2^32.
fn ntp_now() -> u64 {
    const FROM_1900: u64 = 2_208_988_800;
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let since = since.unwrap_or_default();
    let fraction = (u64::from(since.subsec_nanos()) << 32) / 1_000_000_000;
    (since.as_secs() + FROM_1900) << 32 | fraction
}

/// Until the bundle that is due next, or for ever.
async fn until_due(sessions: impl Iterator<Item = u64>) {
    match sessions.min() {
        None => std::future::pending().await,
        Some(due) => {
            let left = (u128::from(due.saturating_sub(ntp_now())) * 1_000_000_000) >> 32;
            sleep(Duration::from_nanos(left as u64 + 1)).await;
        }
    }
}

/// Until the state is another one.
async fn until_news(news: &mut News) {
    if news.changed().await.is_err() {
        // The router is gone. Whoever holds this ends it.
        std::future::pending::<()>().await;
    }
}

/// One controller of the owner over UDP, whatever comes in its name. Answers go only where he
/// said, and never to where a packet seems to come from.
struct Remote {
    address: IpAddr,
    to: SocketAddr,
    session: Session,
    /// Not sent yet. As long as something is here, nothing is added.
    outbox: VecDeque<Packet>,
    /// What may be sent, as of this time, in bytes times `UNITS`. Below zero after a packet
    /// that was longer than the burst.
    allowance: i64,
    counted: Instant,
    answered: Option<Instant>,
    told_all: Option<Instant>,
}

impl Remote {
    fn new(sender: &Sender, is_ipv6: bool, now: Instant) -> Self {
        let address = sender.address.to_canonical();
        let reachable = match address {
            IpAddr::V4(address) if is_ipv6 => address.to_ipv6_mapped().into(),
            address => address,
        };
        Self {
            address,
            to: SocketAddr::from((reachable, sender.feedback_port)),
            session: Session::new(sender.access, sender.with_titles),
            outbox: VecDeque::new(),
            allowance: BURST * UNITS,
            counted: now,
            answered: None,
            told_all: None,
        }
    }

    /// The next packet that may be sent now.
    fn next(&mut self, teller: &Teller, now: Instant) -> Option<Packet> {
        if self.outbox.is_empty() && self.answer_at().is_some_and(|at| at <= now) {
            let tells_all = self.session.wants_all() && self.all_at().is_none_or(|at| at <= now);
            self.outbox.extend(self.session.answer(teller, tells_all));
            self.answered = Some(now);
            if tells_all {
                self.told_all = Some(now);
            }
        }
        let cost = cost_of(self.outbox.front()?);
        // After a second it is full, whatever it was.
        let since = now.saturating_duration_since(self.counted);
        let since = since.min(Duration::from_secs(10)).as_nanos() as i64;
        self.allowance = (self.allowance + since * BYTES_PER_SECOND).min(BURST * UNITS);
        self.counted = now;
        if self.allowance < cost.min(BURST * UNITS) {
            return None;
        }
        self.allowance -= cost;
        self.outbox.pop_front()
    }

    fn all_at(&self) -> Option<Instant> {
        self.told_all.map(|told| told + ALL_EVERY)
    }

    /// When the session may say something. `None` if it has nothing to say.
    fn answer_at(&self) -> Option<Instant> {
        let answer_at = self.answered.map_or(self.counted, |at| at + NEWS_EVERY);
        if self.session.wants_to_speak() {
            Some(answer_at)
        } else if self.session.wants_all() {
            Some(self.all_at().map_or(answer_at, |at| at.max(answer_at)))
        } else {
            None
        }
    }

    /// When to ask for the next packet again, once there was none.
    fn wakes_at(&self) -> Option<Instant> {
        let Some(packet) = self.outbox.front() else {
            return self.answer_at();
        };
        let missing = cost_of(packet).min(BURST * UNITS) - self.allowance;
        let wait = missing.max(0) as u64 / BYTES_PER_SECOND as u64 + 1;
        Some(self.counted + Duration::from_nanos(wait))
    }
}

/// In the units of the allowance.
fn cost_of(packet: &[u8]) -> i64 {
    let bytes = packet.len() + (packet.len() / PART + 1) * HEADERS;
    bytes as i64 * UNITS
}

async fn until(time: Option<Instant>) {
    match time {
        Some(time) => sleep_until(time).await,
        None => std::future::pending().await,
    }
}

impl Server {
    /// Listens at this port, for UDP and TCP. Without senders there is no reason to do so.
    /// Needs the runtime around it, but does not wait.
    pub fn bind(port: u16, senders: Vec<Sender>) -> io::Result<Self> {
        let both = |address: IpAddr| {
            let udp = bind(SocketAddr::from((address, port)), Type::DGRAM)?;
            let udp = UdpSocket::from_std(udp.into())?;
            // The same port, also if the system chose it.
            let address = SocketAddr::from((address, udp.local_addr()?.port()));
            let tcp = bind(address, Type::STREAM)?;
            tcp.listen(16)?;
            let tcp = TcpListener::from_std(tcp.into())?;
            io::Result::Ok((udp, tcp))
        };
        // A port that the system chose for UDP can be taken for TCP.
        let mut tries = if port == 0 { 20 } else { 1 };
        loop {
            tries -= 1;
            let bound = match both(Ipv6Addr::UNSPECIFIED.into()) {
                Err(error) if error.kind() != io::ErrorKind::AddrInUse => {
                    both(Ipv4Addr::UNSPECIFIED.into())
                }
                bound => bound,
            };
            match bound {
                Ok((udp, tcp)) => return Ok(Self { udp, tcp, senders }),
                Err(error) if tries == 0 => return Err(error),
                Err(_) => {}
            }
        }
    }

    pub fn port(&self) -> io::Result<u16> {
        Ok(self.udp.local_addr()?.port())
    }

    fn sender(&self, address: IpAddr) -> Option<&Sender> {
        let address = address.to_canonical();
        let mut senders = self.senders.iter();
        senders.find(|sender| sender.address.to_canonical() == address)
    }

    /// Never ends by itself. Dropping it ends all connections.
    pub async fn run(self, router: Arc<dyn Router>, mut news: News) {
        let teller = Arc::new(Teller::new(router));
        let is_ipv6 = self.udp.local_addr().is_ok_and(|own| own.is_ipv6());
        let now = Instant::now();
        let remotes = self.senders.iter();
        let mut remotes: Vec<_> = remotes
            .map(|sender| Remote::new(sender, is_ipv6, now))
            .collect();
        let mut connections = JoinSet::new();
        // Each connection has one of them, whatever ends it.
        let mut open: BTreeMap<IpAddr, Arc<()>> = BTreeMap::new();
        let mut packet = vec![0; MAX_PACKET + 1];
        loop {
            for remote in &mut remotes {
                // One message in each: not every controller understands bundles.
                while let Some(answer) = remote.next(&teller, Instant::now()) {
                    // Nobody promised that somebody is there.
                    let _ = self.udp.send_to(&answer, remote.to).await;
                }
            }
            let wakes_at = remotes.iter().filter_map(Remote::wakes_at).min();
            let due = remotes.iter().filter_map(|one| one.session.next_due());
            tokio::select! {
                received = self.udp.recv_from(&mut packet) => {
                    let Ok((length, from)) = received else {
                        // Such as an answer that a receiver is not there.
                        tokio::task::yield_now().await;
                        continue;
                    };
                    let from = from.ip().to_canonical();
                    if let Some(remote) = remotes.iter_mut().find(|one| one.address == from) {
                        remote.session.take(&packet[..length], ntp_now(), &teller);
                    }
                }
                accepted = self.tcp.accept() => {
                    let Ok((stream, from)) = accepted else {
                        sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let Some(sender) = self.sender(from.ip()) else { continue };
                    let place = open.entry(sender.address).or_default();
                    if Arc::strong_count(place) > MAX_CONNECTIONS {
                        continue;
                    }
                    let place = Arc::clone(place);
                    let session = Session::new(sender.access, sender.with_titles);
                    let (teller, news) = (Arc::clone(&teller), news.clone());
                    connections.spawn(async move {
                        let _place = place;
                        let _ = serve(stream, session, &teller, news).await;
                    });
                }
                Some(_) = connections.join_next() => {}
                () = until_due(due) => {
                    for remote in &mut remotes {
                        remote.session.run_due(ntp_now(), &teller);
                    }
                }
                () = until_news(&mut news) => {
                    for remote in &mut remotes {
                        remote.session.notice();
                    }
                }
                () = until(wakes_at) => {}
            }
        }
    }
}

/// IPv6 with IPv4, whatever the system does by itself.
fn bind(address: SocketAddr, kind: Type) -> io::Result<Socket> {
    let socket = Socket::new(Domain::for_address(address), kind, None)?;
    if address.is_ipv6() {
        socket.set_only_v6(false)?;
    }
    #[cfg(unix)]
    if kind == Type::STREAM {
        // Else a restart has to wait until old connections are forgotten.
        socket.set_reuse_address(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    Ok(socket)
}

/// One TCP connection, until it ends or sends rubbish.
async fn serve(
    mut stream: TcpStream,
    mut session: Session,
    teller: &Teller,
    mut news: News,
) -> io::Result<()> {
    stream.set_nodelay(true)?;
    // Else a controller that was switched off would keep its place for ever.
    let alive = TcpKeepalive::new().with_time(Duration::from_secs(30));
    let alive = alive.with_interval(Duration::from_secs(10));
    SockRef::from(&stream).set_tcp_keepalive(&alive)?;
    let mut unwrapper = Unwrapper::default();
    let mut bytes = [0; RECEIVE_BYTES];
    let mut next_news = Instant::now();
    let mut out = Vec::new();
    loop {
        let mut is_lost = false;
        tokio::select! {
            read = stream.read(&mut bytes) => {
                let length = read?;
                if length == 0 {
                    return Ok(());
                }
                let take = |packet: &[u8]| session.take(packet, ntp_now(), teller);
                is_lost = unwrapper.take(&bytes[..length], take).is_err();
            }
            () = until_due(session.next_due().into_iter()) => {
                session.run_due(ntp_now(), teller);
            }
            () = async {
                sleep_until(next_news).await;
                until_news(&mut news).await;
            } => {
                next_news = Instant::now() + NEWS_EVERY;
                session.notice();
            }
        }
        let framing = unwrapper.framing().unwrap_or(Framing::Size);
        // Nobody can forge the address of a connection.
        let answers = session.answer(teller, true);
        out.clear();
        for answer in &answers {
            framing.wrap(answer, &mut out);
        }
        if !out.is_empty() {
            timeout(WRITE_LIMIT, stream.write_all(&out)).await??;
        }
        if is_lost {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests;
