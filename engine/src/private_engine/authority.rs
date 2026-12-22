// SPDX-License-Identifier: Apache-2.0
//! One local, non-renewable authorization fence for one installed socket.
use std::{
    io,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{sync::Notify, time::Instant};

const MAX_WIRE_INTEGER: u64 = (1 << 53) - 1;

pub(super) struct Fence {
    state: Mutex<State>,
    changed: Notify,
}

struct State {
    last_wall: u64,
    expires: u64,
    closed: bool,
}

/// Revocation of this local socket permission. Dropping the owner also
/// revokes it; it cannot be reset to a live state or used for another socket.
#[must_use = "the installer must retain the owner until revocation"]
pub struct Owner(pub(super) Arc<Fence>);

impl Owner {
    pub fn revoke(&self) {
        self.0.close();
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.revoke();
    }
}

pub(super) fn wall_ms() -> Option<u64> {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
    .filter(|n| *n > 0 && *n <= MAX_WIRE_INTEGER)
}

impl Fence {
    pub(super) fn new(now: u64, expires: u64) -> Option<Arc<Self>> {
        if now == 0 || expires <= now || expires > MAX_WIRE_INTEGER {
            return None;
        }
        Some(Arc::new(Self {
            state: Mutex::new(State {
                last_wall: now,
                expires,
                closed: false,
            }),
            changed: Notify::new(),
        }))
    }

    pub(super) fn close(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.closed = true;
        }
        // Exactly one transport waiter, including if revoke happened just
        // before constructing that future. No periodic checking or retries.
        self.changed.notify_one();
    }

    pub(super) async fn revoked(&self) {
        self.changed.notified().await;
    }

    fn check(&self, wall: impl FnOnce() -> Option<u64>) -> io::Result<MutexGuard<'_, State>> {
        let mut guard = self.state.lock().map_err(|_| denied())?;
        let Some(now) = wall().filter(|n| *n >= guard.last_wall && *n < guard.expires) else {
            guard.closed = true;
            self.changed.notify_one();
            return Err(denied());
        };
        if guard.closed {
            return Err(denied());
        }
        guard.last_wall = now;
        Ok(guard)
    }

    /// Sample the clock inside the same serialization as revoke and I/O.
    /// The closure may perform exactly one nonblocking transport poll. It must
    /// never await, allocate arbitrary work, or try to revoke reentrantly.
    pub(super) fn release<T>(
        &self,
        deadline: Instant,
        wall_cutoff: Option<u64>,
        poll: impl FnOnce() -> T,
    ) -> io::Result<T> {
        let guard = self.check(wall_ms)?;
        if Instant::now() >= deadline || wall_cutoff.is_some_and(|cutoff| guard.last_wall >= cutoff)
        {
            return Err(denied());
        }
        Ok(poll())
    }

    /// Decide, before any byte of a reply is queued, whether its read is still
    /// in time. An error means this permission ended. `None` means that only
    /// the read's own deadline passed, which costs nothing but that read.
    pub(super) fn commit(
        &self,
        deadline: Instant,
        expires: Instant,
    ) -> io::Result<Option<Instant>> {
        let _guard = self.check(wall_ms)?;
        let now = Instant::now();
        if now >= expires {
            return Err(denied());
        }
        Ok((now < deadline).then_some(now))
    }
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "private engine authority ended",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn clock_and_expiry_fail_closed() {
        for value in [None, Some(4), Some(100)] {
            let fence = Fence::new(5, 100).unwrap();
            assert!(fence.check(|| Some(5)).is_ok());
            assert!(fence.check(|| value).is_err());
            assert!(fence.check(|| Some(6)).is_err());
        }
    }

    #[test]
    fn a_late_read_is_not_an_ended_permission() {
        let now = wall_ms().unwrap();
        let fence = Fence::new(now, now + 60_000).unwrap();
        let past = Instant::now();
        let later = past + Duration::from_secs(10);
        assert!(matches!(fence.commit(past, later), Ok(None)));
        assert!(matches!(fence.commit(later, later), Ok(Some(_))));
        assert!(fence.commit(later, past).is_err());
        fence.close();
        assert!(fence.commit(past, later).is_err());
        // Clock reversal is reported as such even for a late read.
        let fence = Fence::new(now + 30_000, now + 60_000).unwrap();
        assert!(fence.commit(past, later).is_err());
    }

    #[test]
    fn revoke_and_exact_poll_deadline() {
        let now = wall_ms().unwrap();
        let fence = Fence::new(now, now + 60_000).unwrap();
        let owner = Owner(Arc::clone(&fence));
        let instant = Instant::now();
        let later = instant + Duration::from_secs(10);
        assert!(fence
            .release(instant, None, || panic!("expired poll"))
            .is_err());
        assert!(fence
            .release(later, Some(now), || panic!("expired proof"))
            .is_err());
        assert_eq!(fence.release(later, None, || 1).unwrap(), 1);
        drop(owner);
        assert!(fence
            .release(later, None, || panic!("revoked poll"))
            .is_err());
    }
}
