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

    /// The client has shown a valid token, or has just been paired.
    fn proved(&self, _controller: ControllerId) {}

    /// The whole request is there, and its answer may have to wait for the disk. So it is
    /// not cut off with the time limit for the request, but gets `ANSWER_TIME`.
    fn takes_time(&self) {}
}

impl Connection for TlsStream<TcpStream> {
    fn keep_alive(&self) -> io::Result<()> {
        configure(self.get_ref().0)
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
}

/// Memory has no probes, like a platform that cannot set them.
#[cfg(test)]
impl Connection for tokio::io::DuplexStream {
    fn keep_alive(&self) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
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
