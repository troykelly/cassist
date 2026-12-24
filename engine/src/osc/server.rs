// SPDX-License-Identifier: Apache-2.0
//! Open Sound Control over UDP and TCP, for the senders that the owner allowed, and nobody
//! else. An address can be forged, and nothing is encrypted: whoever shows a form for these
//! settings has to say so.

use super::{
    control::{Access, Answers, Router, Session},
    Framing, Unwrapper, MAX_PACKET,
};
use socket2::{Domain, SockRef, Socket, TcpKeepalive, Type};
use std::{
    collections::BTreeMap,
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

/// Until there are news to send, but not too often. Nothing is lost if this is dropped before
/// it is ready.
async fn until_news(news: &mut News, last: Instant) {
    sleep_until(last + NEWS_EVERY).await;
    if news.changed().await.is_err() {
        // The router is gone. Whoever holds this ends it.
        std::future::pending::<()>().await;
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
        let mut sessions: BTreeMap<IpAddr, (SocketAddr, Session)> = BTreeMap::new();
        let mut connections = JoinSet::new();
        // Each connection has one of them, whatever ends it.
        let mut open: BTreeMap<IpAddr, Arc<()>> = BTreeMap::new();
        let mut packet = vec![0; MAX_PACKET + 1];
        let mut last_news = Instant::now() - NEWS_EVERY;
        loop {
            let due = sessions.values().filter_map(|(_, one)| one.next_due());
            tokio::select! {
                received = self.udp.recv_from(&mut packet) => {
                    let Ok((length, from)) = received else {
                        // Such as an answer that a receiver is not there.
                        tokio::task::yield_now().await;
                        continue;
                    };
                    let Some(sender) = self.sender(from.ip()) else { continue };
                    let session = || {
                        // As the system gave it, which can be an IPv4 address within IPv6.
                        let mut to = from;
                        to.set_port(sender.feedback_port);
                        (to, Session::new(sender.access, sender.with_titles))
                    };
                    let key = sender.address.to_canonical();
                    let (to, session) = sessions.entry(key).or_insert_with(session);
                    let mut answers = Answers::default();
                    session.take(&packet[..length], ntp_now(), &*router, &mut answers);
                    self.send(*to, answers.packets).await;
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
                    let (router, news) = (Arc::clone(&router), news.clone());
                    connections.spawn(async move {
                        let _place = place;
                        let _ = serve(stream, session, &*router, news).await;
                    });
                }
                Some(_) = connections.join_next() => {}
                () = until_due(due) => {
                    for (to, session) in sessions.values_mut() {
                        let answers = session.run_due(ntp_now(), &*router);
                        self.send(*to, answers).await;
                    }
                }
                () = until_news(&mut news, last_news) => {
                    last_news = Instant::now();
                    for (to, session) in sessions.values_mut() {
                        let answers = session.news(&*router);
                        self.send(*to, answers).await;
                    }
                }
            }
        }
    }

    /// One message in each datagram: not every controller understands bundles.
    async fn send(&self, to: SocketAddr, answers: Vec<Vec<u8>>) {
        for answer in answers {
            // Nobody promised that somebody is there.
            let _ = self.udp.send_to(&answer, to).await;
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
    router: &dyn Router,
    mut news: News,
) -> io::Result<()> {
    stream.set_nodelay(true)?;
    // Else a controller that was switched off would keep its place for ever.
    let alive = TcpKeepalive::new().with_time(Duration::from_secs(30));
    let alive = alive.with_interval(Duration::from_secs(10));
    SockRef::from(&stream).set_tcp_keepalive(&alive)?;
    let mut unwrapper = Unwrapper::default();
    let mut bytes = [0; RECEIVE_BYTES];
    let mut last_news = Instant::now() - NEWS_EVERY;
    loop {
        let answers;
        let mut is_lost = false;
        tokio::select! {
            read = stream.read(&mut bytes) => {
                let length = read?;
                if length == 0 {
                    return Ok(());
                }
                let mut all = Answers::default();
                let take = |packet: &[u8]| session.take(packet, ntp_now(), router, &mut all);
                is_lost = unwrapper.take(&bytes[..length], take).is_err();
                answers = all.packets;
            }
            () = until_due(session.next_due().into_iter()) => {
                answers = session.run_due(ntp_now(), router);
            }
            () = until_news(&mut news, last_news), if session.wants_news() => {
                last_news = Instant::now();
                answers = session.news(router);
            }
        }
        let framing = unwrapper.framing().unwrap_or(Framing::Size);
        let all: Vec<u8> = answers.iter().flat_map(|one| framing.wrap(one)).collect();
        timeout(WRITE_LIMIT, stream.write_all(&all)).await??;
        if is_lost {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests;
