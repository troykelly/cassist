// SPDX-License-Identifier: Apache-2.0
//! Put the output fence below TLS: writes caused by reads or protocol
//! maintenance must obey the same deadline and revocation as explicit writes.
use super::authority::Fence;
use std::{future::Future, time::Duration};
use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    time::{self, Instant, Sleep},
};

/// Shared by one socket and its driving task; never contains another socket
/// or an output queue. Updates occur only between polls in that task.
pub(super) struct WriteBudget {
    deadline: Mutex<(Instant, Option<u64>)>,
    expires: Instant,
}

impl WriteBudget {
    pub(super) fn new(expires: Instant, deadline: Instant, wall_cutoff: Option<u64>) -> Self {
        Self {
            deadline: Mutex::new((deadline.min(expires), wall_cutoff)),
            expires,
        }
    }

    pub(super) fn set(&self, deadline: Instant) -> io::Result<()> {
        *self.deadline.lock().map_err(|_| budget_error())? = (deadline.min(self.expires), None);
        Ok(())
    }

    fn deadline(&self) -> io::Result<(Instant, Option<u64>)> {
        Ok(*self.deadline.lock().map_err(|_| budget_error())?)
    }
}

pub(super) struct FencedIo<S> {
    inner: S,
    owner: Arc<Fence>,
    budget: Arc<WriteBudget>,
}

impl<S> FencedIo<S> {
    pub(super) fn new(inner: S, owner: Arc<Fence>, budget: Arc<WriteBudget>) -> Self {
        Self {
            inner,
            owner,
            budget,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for FencedIo<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for FencedIo<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let (deadline, wall_cutoff) = this.budget.deadline()?;
        this.owner.release(deadline, wall_cutoff, || {
            Pin::new(&mut this.inner).poll_write(cx, buf)
        })?
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let (deadline, wall_cutoff) = this.budget.deadline()?;
        this.owner.release(deadline, wall_cutoff, || {
            Pin::new(&mut this.inner).poll_flush(cx)
        })?
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let (deadline, wall_cutoff) = this.budget.deadline()?;
        this.owner.release(deadline, wall_cutoff, || {
            Pin::new(&mut this.inner).poll_shutdown(cx)
        })?
    }
}

fn budget_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "private engine write budget ended",
    )
}

/// Limit plaintext HTTP response reads and each logical WebSocket message's
/// total framing bytes (including fragmented and empty frames). A frame timer
/// exists only after the first byte of a message, never on an idle socket.
/// The vetted client may retain tail bytes from its handshake internally;
/// those are already charged to the bounded handshake read budget.
pub(super) struct BoundedRead<S> {
    inner: S,
    in_message_mode: bool,
    remaining: usize,
    started: Option<Instant>,
    timer: Option<Pin<Box<Sleep>>>,
}

impl<S> BoundedRead<S> {
    pub(super) fn new(inner: S) -> Self {
        Self {
            inner,
            in_message_mode: false,
            remaining: 8192,
            started: None,
            timer: None,
        }
    }

    pub(super) fn message_mode(&mut self) {
        self.in_message_mode = true;
        self.finish_message();
    }

    pub(super) fn finish_message(&mut self) -> Instant {
        self.remaining = 2048;
        self.timer = None;
        self.started.take().unwrap_or_else(Instant::now)
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for BoundedRead<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        dst: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.remaining == 0
            || this
                .timer
                .as_mut()
                .is_some_and(|t| t.as_mut().poll(cx).is_ready())
        {
            return Poll::Ready(Err(budget_error()));
        }
        if dst.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        // Limit read-ahead to a bounded handshake tail, and to individual bytes
        // after upgrade so the next logical message cannot inherit a stale
        // frame timer or evade its whole-message framing budget.
        let mut bytes = [0; 512];
        let max = dst
            .remaining()
            .min(this.remaining)
            .min(if this.in_message_mode { 1 } else { bytes.len() });
        let mut buf = ReadBuf::new(&mut bytes[..max]);
        match Pin::new(&mut this.inner).poll_read(cx, &mut buf) {
            Poll::Ready(Ok(())) => {
                let chunk = buf.filled();
                if !chunk.is_empty() && this.in_message_mode && this.started.is_none() {
                    let start = Instant::now();
                    this.started = Some(start);
                    this.timer = Some(Box::pin(time::sleep_until(start + Duration::from_secs(5))));
                }
                this.remaining -= chunk.len();
                dst.put_slice(chunk);
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for BoundedRead<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::private_engine::authority::{wall_ms, Owner};
    use std::{cell::Cell, task::Waker, time::Duration};

    struct Partial<'a>(&'a Cell<usize>);

    impl AsyncWrite for Partial<'_> {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.0.set(self.0.get() + 1);
            Poll::Ready(Ok(buf.len().min(1)))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.0.set(self.0.get() + 1);
            Poll::Pending
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.0.set(self.0.get() + 1);
            Poll::Pending
        }
    }

    #[test]
    fn no_partial_or_implicit_write_after_revoke() {
        let wall = wall_ms().unwrap();
        let fence = Fence::new(wall, wall + 60_000).unwrap();
        let owner = Owner(Arc::clone(&fence));
        let until = Instant::now() + Duration::from_secs(10);
        let budget = Arc::new(WriteBudget::new(until, until, None));
        let count = Cell::new(0);
        let mut io = FencedIo::new(Partial(&count), fence, budget);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(
            Pin::new(&mut io).poll_write(&mut cx, b"ab"),
            Poll::Ready(Ok(1))
        ));
        assert!(Pin::new(&mut io).poll_flush(&mut cx).is_pending());
        owner.revoke();
        assert!(matches!(
            Pin::new(&mut io).poll_write(&mut cx, b"b"),
            Poll::Ready(Err(_))
        ));
        assert!(matches!(
            Pin::new(&mut io).poll_flush(&mut cx),
            Poll::Ready(Err(_))
        ));
        assert!(matches!(
            Pin::new(&mut io).poll_shutdown(&mut cx),
            Poll::Ready(Err(_))
        ));
        assert_eq!(count.get(), 2);
    }

    struct Ping<'a> {
        writes: &'a Cell<usize>,
        read: bool,
    }

    impl AsyncRead for Ping<'_> {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.read {
                return Poll::Pending;
            }
            buffer.put_slice(&[0x89, 1, b'x']); // one server Ping
            self.read = true;
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncWrite for Ping<'_> {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.writes.set(self.writes.get() + 1);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.writes.set(self.writes.get() + 1);
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn revoked_automatic_pong_cannot_reach_transport() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::{
            tungstenite::{protocol::Role, Message},
            WebSocketStream,
        };

        let wall = wall_ms().unwrap();
        let fence = Fence::new(wall, wall + 1000).unwrap();
        let owner = Owner(Arc::clone(&fence));
        let until = Instant::now() + Duration::from_secs(1);
        let budget = Arc::new(WriteBudget::new(until, until, None));
        let writes = Cell::new(0);
        let io = FencedIo::new(
            Ping {
                writes: &writes,
                read: false,
            },
            fence,
            budget,
        );
        let mut socket = WebSocketStream::from_raw_socket(io, Role::Client, None).await;
        assert!(matches!(socket.next().await, Some(Ok(Message::Ping(_)))));
        assert_eq!(writes.get(), 0);
        owner.revoke();
        assert!(socket.flush().await.is_err());
        assert_eq!(writes.get(), 0);
    }
}
