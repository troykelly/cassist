//! What a failed accept means for the listener, and when to try the next one.

use std::{collections::VecDeque, io, net::SocketAddr, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    time::Instant,
};

const ATTEMPTS_PER_SECOND: usize = 32;
const WINDOW: Duration = Duration::from_secs(1);
/// Exhausted descriptors or memory rarely recover at once, and the queued
/// connection can keep the listener ready. Try at most four times a second.
const RESOURCE_PAUSE: Duration = Duration::from_millis(250);

/// The one operation the service loop needs from its listener.
pub(super) trait Accept {
    /// With the address of the sender. Cancel safe: a dropped future has not consumed a connection.
    async fn next_socket(&self) -> io::Result<(TcpStream, SocketAddr)>;
}

impl Accept for TcpListener {
    async fn next_socket(&self) -> io::Result<(TcpStream, SocketAddr)> {
        self.accept().await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// Concerns one connection or one attempt. The listener is still usable.
    Connection,
    /// The process or host is short of a resource. Wait before trying again.
    Resources,
    /// The listener cannot accept again. The service must terminate.
    Listener,
}

impl Failure {
    pub(super) fn of(error: &io::Error) -> Self {
        match error.raw_os_error() {
            Some(errno) => platform::classify(errno),
            // Accept can succeed in the kernel without a usable peer address,
            // which mio reports as InvalidInput with no OS error. That socket
            // is already closed. EINVAL has the same kind but keeps its errno.
            None if error.kind() == io::ErrorKind::InvalidInput => Self::Connection,
            // Otherwise only the runtime itself fails without an OS error.
            None => Self::Listener,
        }
    }
}

/// Linux `accept4(2)`, then `epoll_ctl(2)` for the new socket.
///
/// - Listener: EBADF, EFAULT, EINVAL (not listening) and ENOTSOCK describe our
///   own descriptor or arguments, never a peer.
/// - Resources: EMFILE, ENFILE, ENOBUFS and ENOMEM, plus ENOSPC when the epoll
///   watch limit is reached.
/// - Connection: everything else. This covers ECONNABORTED, EINTR, EPERM (a
///   firewall rule) and errors already pending on the new socket: ENETDOWN,
///   EPROTO, ENOPROTOOPT, EHOSTDOWN, ENONET, EHOSTUNREACH, EOPNOTSUPP and
///   ENETUNREACH. EOPNOTSUPP also means "not a stream socket", which a
///   `TcpListener` rules out. That list is open-ended, so an unknown error must
///   not let one connection end the service; the attempt limit bounds it.
#[cfg(target_os = "linux")]
mod platform {
    use super::Failure;
    use nix::libc::{EBADF, EFAULT, EINVAL, EMFILE, ENFILE, ENOBUFS, ENOMEM, ENOSPC, ENOTSOCK};

    pub(super) fn classify(errno: i32) -> Failure {
        match errno {
            EBADF | EFAULT | EINVAL | ENOTSOCK => Failure::Listener,
            EMFILE | ENFILE | ENOBUFS | ENOMEM | ENOSPC => Failure::Resources,
            _ => Failure::Connection,
        }
    }
}

/// macOS `accept(2)`, then `fcntl(2)` and `kevent(2)` for the new socket.
///
/// - Listener: EBADF, EFAULT, EINVAL (not listening), ENOTSOCK and EOPNOTSUPP
///   (not a stream socket). Unlike Linux, EOPNOTSUPP is not documented as an
///   error of the new connection.
/// - Resources: EMFILE, ENFILE, ENOBUFS and ENOMEM.
/// - Connection: everything else, including ECONNABORTED and EINTR, for the
///   same reason as on Linux.
#[cfg(target_os = "macos")]
mod platform {
    use super::Failure;

    // <sys/errno.h>. libc is only an indirect dependency on this target.
    const EBADF: i32 = 9;
    const ENOMEM: i32 = 12;
    const EFAULT: i32 = 14;
    const EINVAL: i32 = 22;
    const ENFILE: i32 = 23;
    const EMFILE: i32 = 24;
    const ENOTSOCK: i32 = 38;
    const ENOBUFS: i32 = 55;
    const EOPNOTSUPP: i32 = 102;

    pub(super) fn classify(errno: i32) -> Failure {
        match errno {
            EBADF | EFAULT | EINVAL | ENOTSOCK | EOPNOTSUPP => Failure::Listener,
            EMFILE | ENFILE | ENOBUFS | ENOMEM => Failure::Resources,
            _ => Failure::Connection,
        }
    }
}

/// No process runs the service elsewhere. Do not guess what its errors mean.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    pub(super) fn classify(_: i32) -> super::Failure {
        super::Failure::Listener
    }
}

/// Rolling limit on accept attempts. Failures count like connections, so an
/// error that repeats immediately cannot spin the control thread.
pub(super) struct Admissions {
    attempts: VecDeque<Instant>,
    paused_until: Option<Instant>,
}

impl Admissions {
    pub(super) fn new() -> Self {
        Self {
            attempts: VecDeque::with_capacity(ATTEMPTS_PER_SECOND),
            paused_until: None,
        }
    }

    /// When the next attempt is allowed, or `None` if it is allowed now.
    pub(super) fn wait_until(&mut self, now: Instant) -> Option<Instant> {
        while self
            .attempts
            .front()
            .is_some_and(|start| now - *start >= WINDOW)
        {
            self.attempts.pop_front();
        }
        self.paused_until = self.paused_until.filter(|until| *until > now);
        let limited = if self.attempts.len() >= ATTEMPTS_PER_SECOND {
            self.attempts.front().map(|start| *start + WINDOW)
        } else {
            None
        };
        limited.max(self.paused_until)
    }

    pub(super) fn record(&mut self, attempt: Instant) {
        self.attempts.push_back(attempt);
    }

    pub(super) fn pause(&mut self, now: Instant) {
        self.paused_until = Some(now + RESOURCE_PAUSE);
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[path = "accept_tests.rs"]
mod tests;
