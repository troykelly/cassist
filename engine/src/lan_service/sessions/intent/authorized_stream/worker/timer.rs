//! One reusable absolute CLOCK_MONOTONIC alarm for a paced stream.
//!
//! Tokio rounds every deadline, even one already due, up to a whole
//! millisecond. That is as long as an audio packet, so it cannot pace one.
//! The kernel timer takes the same nanosecond domain that the stream checks,
//! in the same time namespace, so no clock conversion is needed.
use nix::sys::{
    time::TimeSpec,
    timerfd::{ClockId, Expiration, TimerFd, TimerFlags, TimerSetTimeFlags},
};
use std::{
    cell::Cell,
    io,
    os::fd::{AsFd, AsRawFd, RawFd},
    time::Duration,
};
use tokio::io::{unix::AsyncFd, Interest};

/// Owns the descriptor until after `AsyncFd` has deregistered it.
struct Descriptor(TimerFd);

impl AsRawFd for Descriptor {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_fd().as_raw_fd()
    }
}

pub(super) struct Timer {
    fd: AsyncFd<Descriptor>,
    /// The deadline the kernel holds and whose expiry has not been read.
    armed: Cell<Option<u64>>,
}

impl Timer {
    /// Call inside an I/O enabled Tokio runtime. Tokio panics without one;
    /// it offers no way to ask first.
    pub(super) fn new() -> io::Result<Self> {
        let timer = TimerFd::new(
            ClockId::CLOCK_MONOTONIC,
            TimerFlags::TFD_NONBLOCK | TimerFlags::TFD_CLOEXEC,
        )?;
        // Deprecated only because a safe signature cannot require descriptor
        // ownership. `Descriptor` owns its private one and never replaces it;
        // the successor is an unsafe function, which this crate forbids.
        #[allow(deprecated)]
        let fd = AsyncFd::with_interest(Descriptor(timer), Interest::READABLE)?;
        Ok(Self {
            fd,
            armed: Cell::new(None),
        })
    }

    /// Complete at or after `deadline`; `now` is a fresh reading of the same
    /// clock. Dropping this future is safe: the next call re-arms or reuses the
    /// timer, and arming discards any unread expiry in the kernel.
    pub(super) async fn expired(&self, now: u64, deadline: u64) -> io::Result<()> {
        if deadline <= now {
            // Also covers zero, which would disarm the timer. Spend budget so
            // that a run of due alarms still yields, as a Tokio timer does.
            tokio::task::coop::consume_budget().await;
            return Ok(());
        }
        if self.armed.get() != Some(deadline) {
            self.armed.set(None);
            self.fd.get_ref().0.set(
                Expiration::OneShot(TimeSpec::from_duration(Duration::from_nanos(deadline))),
                TimerSetTimeFlags::TFD_TIMER_ABSTIME,
            )?;
            self.armed.set(Some(deadline));
        }
        loop {
            let mut ready = self.fd.readable().await?;
            let read = ready.get_inner().0.wait().map_err(io::Error::from);
            // One read drains a timer, and an empty read means the readiness
            // was left by an earlier deadline. Either way it is spent. Tokio
            // keeps any event that arrives after this guard was made.
            match read {
                Ok(()) => {
                    ready.clear_ready();
                    self.armed.set(None);
                    return Ok(());
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => ready.clear_ready(),
                Err(error) => return Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broadcast_clock::ptp::linux::sample::monotonic_ns;
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Waker},
    };

    const MS: u64 = 1_000_000;

    fn now() -> u64 {
        monotonic_ns().unwrap()
    }

    fn block_on(test: impl Future<Output = ()>) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test);
    }

    /// Arm, observe that it is pending, then drop the wait.
    fn arm_and_cancel(timer: &Timer, deadline: u64) {
        let mut wait = pin!(timer.expired(0, deadline));
        assert!(wait
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending());
    }

    /// The bound only stops a hang. It is not a lateness claim.
    async fn fires_at_or_after(timer: &Timer, deadline: u64) {
        tokio::time::timeout(Duration::from_secs(10), timer.expired(now(), deadline))
            .await
            .expect("timer never fired")
            .unwrap();
        assert!(now() >= deadline);
    }

    #[test]
    fn rearms_earlier_and_later_after_a_cancelled_wait() {
        block_on(async {
            let timer = Timer::new().unwrap();
            let start = now();
            arm_and_cancel(&timer, start + 3_600_000 * MS);
            fires_at_or_after(&timer, start + 5 * MS).await;
            let start = now();
            arm_and_cancel(&timer, start + 5 * MS);
            fires_at_or_after(&timer, start + 40 * MS).await;
            // The descriptor is reusable after a consumed expiry.
            for _ in 0..5 {
                fires_at_or_after(&timer, now() + MS / 2).await;
            }
        });
    }

    #[test]
    fn past_deadlines_fire_on_the_first_poll() {
        block_on(async {
            let timer = Timer::new().unwrap();
            let now = now();
            for deadline in [0, 1, now] {
                let mut wait = pin!(timer.expired(now, deadline));
                assert!(wait
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_ready());
            }
            // One that passes between the clock read and arming also fires.
            tokio::time::timeout(Duration::from_secs(10), timer.expired(0, 1))
                .await
                .expect("overdue timer never fired")
                .unwrap();
        });
    }

    #[test]
    fn stale_expiry_does_not_complete_a_later_deadline() {
        block_on(async {
            let timer = Timer::new().unwrap();
            for observed in [false, true] {
                let stale = now() + MS;
                arm_and_cancel(&timer, stale);
                if observed {
                    // Let the I/O driver cache readiness for the old expiry.
                    tokio::time::sleep(Duration::from_millis(5)).await;
                } else {
                    while now() < stale + MS {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                arm_and_cancel(&timer, now() + 3_600_000 * MS);
                fires_at_or_after(&timer, now() + 20 * MS).await;
            }
        });
    }

    #[test]
    fn cancelled_wait_resumes_the_same_deadline() {
        block_on(async {
            let timer = Timer::new().unwrap();
            let deadline = now() + 5 * MS;
            arm_and_cancel(&timer, deadline);
            assert_eq!(timer.armed.get(), Some(deadline));
            // Even an expiry seen while no wait existed must not be lost.
            tokio::time::sleep(Duration::from_millis(10)).await;
            tokio::time::timeout(Duration::from_secs(10), timer.expired(0, deadline))
                .await
                .expect("expiry was lost")
                .unwrap();
            assert_eq!(timer.armed.get(), None);
        });
    }
}
