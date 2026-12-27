//! Notices a client that vanished without closing its connection. The kernel
//! does this, so neither application wakes for it.

use crate::lan::ControllerId;
use std::{io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
};
use tokio_rustls::server::TlsStream;

/// Without traffic for this long, the kernel sends the first probe.
const IDLE: Duration = Duration::from_secs(15);
const INTERVAL: Duration = Duration::from_secs(5);
const PROBES: u32 = 3;
/// For data that was sent and never acknowledged, which no probe covers.
#[cfg(target_os = "linux")]
const UNACKNOWLEDGED: Duration = Duration::from_secs(30);

/// What a request arrives on.
pub(super) trait Connection: AsyncRead + AsyncWrite + Unpin {
    /// Turns the probes on. After an error some of it may be set, which does no
    /// harm, but then the player extension must not be negotiated.
    fn keep_alive(&self) -> io::Result<()>;

    /// Whether the other side is this computer itself. No other one can have a TCP
    /// connection from one of our own addresses. In doubt, no.
    fn is_from_here(&self) -> bool;

    /// The address of the other side, if it has one.
    fn sender(&self) -> Option<std::net::IpAddr>;

    /// The client has shown a valid token, or has just been paired.
    fn proved(&self, _controller: ControllerId) {}

    /// The whole request is there, and its answer may have to wait for the disk. So it is
    /// not cut off with the time limit for the request, but gets `ANSWER_TIME`.
    fn takes_time(&self) {}
}

fn from_here(socket: &TcpStream) -> bool {
    let (Ok(other), Ok(own)) = (socket.peer_addr(), socket.local_addr()) else {
        return false;
    };
    let (other, own) = (other.ip().to_canonical(), own.ip().to_canonical());
    other.is_loopback() || other == own
}

impl Connection for TlsStream<TcpStream> {
    fn keep_alive(&self) -> io::Result<()> {
        configure(self.get_ref().0)
    }

    fn is_from_here(&self) -> bool {
        from_here(self.get_ref().0)
    }

    fn sender(&self) -> Option<std::net::IpAddr> {
        self.get_ref()
            .0
            .peer_addr()
            .ok()
            .map(|peer| peer.ip().to_canonical())
    }
}

fn configure(socket: &TcpStream) -> io::Result<()> {
    let socket = socket2::SockRef::from(socket);
    #[cfg(target_os = "linux")]
    socket.set_tcp_user_timeout(Some(UNACKNOWLEDGED))?;
    socket.set_tcp_keepalive(
        &socket2::TcpKeepalive::new()
            .with_time(IDLE)
            .with_interval(INTERVAL)
            .with_retries(PROBES),
    )
}

#[cfg(test)]
impl Connection for TcpStream {
    fn keep_alive(&self) -> io::Result<()> {
        configure(self)
    }

    fn is_from_here(&self) -> bool {
        from_here(self)
    }

    fn sender(&self) -> Option<std::net::IpAddr> {
        self.peer_addr().ok().map(|peer| peer.ip().to_canonical())
    }
}

/// Memory has no probes, like a platform that cannot set them.
#[cfg(test)]
impl Connection for tokio::io::DuplexStream {
    fn keep_alive(&self) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn is_from_here(&self) -> bool {
        false
    }

    fn sender(&self) -> Option<std::net::IpAddr> {
        None
    }
}

/// Whether the socket has exactly the figures of the contract, or `None` if
/// probes are off.
#[cfg(test)]
pub(super) fn configured(socket: &TcpStream) -> Option<bool> {
    let socket = socket2::SockRef::from(socket);
    let probes = (
        socket.tcp_keepalive_time().unwrap(),
        socket.tcp_keepalive_interval().unwrap(),
        socket.tcp_keepalive_retries().unwrap(),
    );
    #[cfg(target_os = "linux")]
    let timeout = socket.tcp_user_timeout().unwrap() == Some(Duration::from_secs(30));
    #[cfg(not(target_os = "linux"))]
    let timeout = true;
    let expected = (Duration::from_secs(15), Duration::from_secs(5), 3);
    socket
        .keepalive()
        .unwrap()
        .then_some(probes == expected && timeout)
}

/// Decides only whose tries are counted together.
#[tokio::test]
async fn only_a_connection_from_this_computer_counts_as_one() {
    let (near, far) = tokio::io::duplex(1);
    assert!(!near.is_from_here() && !far.is_from_here());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let client = TcpStream::connect(address);
    let (client, accepted) = tokio::join!(client, listener.accept());
    let (_client, accepted) = (client.unwrap(), accepted.unwrap().0);
    assert!(accepted.is_from_here());
}

/// On a listener for all addresses, IPv4 comes in the form of IPv6. That must not make two
/// senders of one.
#[tokio::test]
async fn a_sender_has_one_address_on_every_listener() {
    use socket2::{Domain, Socket, Type};
    let Ok(socket) = Socket::new(Domain::IPV6, Type::STREAM, None) else {
        return; // This computer has no IPv6.
    };
    // As the player does it: some systems are set to IPv6 alone.
    socket.set_only_v6(false).unwrap();
    socket.set_nonblocking(true).unwrap();
    let all = std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, 0));
    socket.bind(&all.into()).unwrap();
    socket.listen(1).unwrap();
    let listener = tokio::net::TcpListener::from_std(socket.into()).unwrap();
    let port = listener.local_addr().unwrap().port();
    let client = TcpStream::connect(("127.0.0.1", port));
    let both = async { tokio::join!(client, listener.accept()) };
    let both = tokio::time::timeout(Duration::from_secs(20), both).await;
    let (client, accepted) = both.expect("nobody got through");
    let (_client, accepted) = (client.unwrap(), accepted.unwrap().0);
    assert!(accepted.peer_addr().unwrap().is_ipv6());
    assert_eq!(accepted.sender(), Some([127, 0, 0, 1].into()));
    assert!(accepted.is_from_here());
}
