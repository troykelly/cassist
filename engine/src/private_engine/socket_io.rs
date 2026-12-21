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
/// A bounded, delimiter-only gate never hands upgrade read-ahead to the
/// WebSocket library; it still owns HTTP parsing and RFC 6455 validation.
pub(super) struct BoundedRead<S> {
    inner: S,
    head: [u8; 8192],
    head_end: usize,
    cursor: usize,
    after_head: usize,
    head_complete: bool,
    in_message_mode: bool,
    remaining: usize,
    started: Option<Instant>,
    buffered_at: Option<Instant>,
    timer: Option<Pin<Box<Sleep>>>,
}

impl<S> BoundedRead<S> {
    pub(super) fn new(inner: S) -> Self {
        Self {
            inner,
            head: [0; 8192],
            head_end: 0,
            cursor: 0,
            after_head: 0,
            head_complete: false,
            in_message_mode: false,
            remaining: 8192,
            started: None,
            buffered_at: None,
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

    fn start_frame(&mut self, start: Instant) {
        if self.started.is_none() {
            self.started = Some(start);
            self.timer = Some(Box::pin(time::sleep_until(start + Duration::from_secs(5))));
        }
    }
}

impl<S: AsyncRead + Unpin> BoundedRead<S> {
    fn poll_head(&mut self, cx: &mut Context<'_>, dst: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        // Buffer a complete 8 KiB-bounded head before feeding the library.
        // Returning a byte per handshake read triggers its small-read abuse
        // guard on ordinary upgrade responses. Scan each byte at most once.
        while !self.head_complete {
            if self.head_end == self.head.len() {
                return Poll::Ready(Err(budget_error()));
            }
            let mut buf = ReadBuf::new(&mut self.head[self.head_end..]);
            match Pin::new(&mut self.inner).poll_read(cx, &mut buf) {
                Poll::Ready(Ok(())) if buf.filled().is_empty() => {
                    return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
                }
                Poll::Ready(Ok(())) => {
                    let end = self.head_end + buf.filled().len();
                    let start = self.head_end.saturating_sub(3);
                    self.head_end = end;
                    if let Some(index) = self.head[start..end]
                        .windows(4)
                        .position(|p| p == b"\r\n\r\n")
                    {
                        self.head_complete = true;
                        self.after_head = start + index + 4;
                        if self.after_head < end {
                            self.buffered_at = Some(Instant::now());
                        }
                    }
                }
                other => return other,
            }
        }
        if self.cursor == self.after_head {
            return Poll::Ready(Err(budget_error()));
        }
        let end = (self.cursor + dst.remaining()).min(self.after_head);
        dst.put_slice(&self.head[self.cursor..end]);
        self.cursor = end;
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for BoundedRead<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        dst: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if dst.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if !this.in_message_mode {
            return this.poll_head(cx, dst);
        }
        if this.remaining == 0
            || this
                .timer
                .as_mut()
                .is_some_and(|t| t.as_mut().poll(cx).is_ready())
        {
            return Poll::Ready(Err(budget_error()));
        }
        if this.cursor < this.head_end {
            let start = this.buffered_at.ok_or_else(budget_error)?;
            this.start_frame(start);
            if Instant::now() >= start + Duration::from_secs(5) {
                return Poll::Ready(Err(budget_error()));
            }
            dst.put_slice(&this.head[this.cursor..this.cursor + 1]);
            this.cursor += 1;
            this.remaining -= 1;
            return Poll::Ready(Ok(()));
        }
        // One plaintext byte at a time once upgraded, so an unfinished
        // message cannot leak bytes into its successor's budget.
        let mut bytes = [0];
        let mut buf = ReadBuf::new(&mut bytes);
        match Pin::new(&mut this.inner).poll_read(cx, &mut buf) {
            Poll::Ready(Ok(())) => {
                let chunk = buf.filled();
                if !chunk.is_empty() && this.started.is_none() {
                    this.start_frame(Instant::now());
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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

    #[tokio::test]
    async fn contiguous_upgrade_tail_is_charged_only_to_websocket_budget() {
        let (stream, mut peer) = tokio::io::duplex(128);
        let mut io = BoundedRead::new(stream);
        let head = b"HTTP/1.1 101 Switching Protocols\r\n\r\n";
        let mut data = head.to_vec();
        data.extend_from_slice(&[0x81, 1]); // peer has not sent its payload yet
        peer.write_all(&data).await.unwrap();
        let mut out = [0; 128];
        let n = io.read(&mut out).await.unwrap();
        assert_eq!(&out[..n], head);
        let received = io.buffered_at.unwrap();
        io.message_mode();
        assert!(io.timer.is_none());
        assert_eq!(io.read(&mut out).await.unwrap(), 1);
        assert_eq!(out[0], 0x81);
        assert_eq!(io.started, Some(received));
        assert_eq!(io.remaining, 2047);
        assert_eq!(io.read(&mut out).await.unwrap(), 1);
        assert_eq!(out[0], 1);
        // Simulate its already-running partial-frame timer firing, without
        // sleeping for five seconds or extending the request deadline.
        io.timer = Some(Box::pin(time::sleep_until(
            Instant::now() - Duration::from_millis(1),
        )));
        assert!(io.read(&mut out).await.is_err());
    }
}
