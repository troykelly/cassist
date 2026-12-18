//! Read-only POSIX dynamic-clock samples for a trusted Linux collector.
//! No path lookup, device provisioning, inference of TAI or servo state.

use nix::time::{clock_gettime, ClockId};
use std::{fs::File, num::NonZeroU64, os::fd::AsRawFd};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Error {
    MonotonicRead,
    DescriptorRange,
    DeviceRead,
    InvalidTimestamp,
    Overflow,
    Regression,
    TooWide,
}

/// A measured interval, not an admitted correlation. The device clock's
/// timescale, identity, offset, traceability and accuracy are still unknown.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Bracket {
    pub before_ns: u64,
    pub device_ns: u64,
    pub after_ns: u64,
}

fn nanoseconds(seconds: i64, subsecond: i64) -> Result<u64, Error> {
    if seconds < 0 || !(0..1_000_000_000).contains(&subsecond) {
        return Err(Error::InvalidTimestamp);
    }
    (seconds as u64)
        .checked_mul(1_000_000_000)
        .and_then(|ns| ns.checked_add(subsecond as u64))
        .ok_or(Error::Overflow)
}

/// Absolute CLOCK_MONOTONIC nanoseconds in this time namespace.
pub fn monotonic_ns() -> Result<u64, Error> {
    let t = clock_gettime(ClockId::CLOCK_MONOTONIC).map_err(|_| Error::MonotonicRead)?;
    nanoseconds(t.tv_sec(), t.tv_nsec())
}

fn validate_fd(fd: i32) -> Result<(), Error> {
    if (0..=i32::MAX >> 3).contains(&fd) {
        Ok(())
    } else {
        Err(Error::DescriptorRange)
    }
}

fn device_ns(device: &File) -> Result<u64, Error> {
    // Linux FD_TO_CLOCKID: three tag bits, nonnegative descriptor and a
    // negative clockid_t. Never store or export the transient numeric ID.
    let fd = device.as_raw_fd();
    validate_fd(fd)?;
    let t = clock_gettime(ClockId::from_raw((!fd << 3) | 3)).map_err(|_| Error::DeviceRead)?;
    nanoseconds(t.tv_sec(), t.tv_nsec())
}

/// Borrow a dedicated, independently verified read-only PHC file for one
/// attempt. Collector thread only: the device read can block. The span check
/// rejects poor samples after the fact; it is not a syscall timeout. Any
/// failure or missed deadline must invalidate the collector's active epoch.
pub fn sample(device: &File, max_span_ns: NonZeroU64) -> Result<Bracket, Error> {
    bracket(monotonic_ns, || device_ns(device), max_span_ns)
}

fn bracket(
    mut mono: impl FnMut() -> Result<u64, Error>,
    read: impl FnOnce() -> Result<u64, Error>,
    limit: NonZeroU64,
) -> Result<Bracket, Error> {
    let before_ns = mono()?;
    let device_ns = read()?;
    let after_ns = mono()?;
    if device_ns == 0 {
        return Err(Error::InvalidTimestamp);
    }
    if after_ns.checked_sub(before_ns).ok_or(Error::Regression)? > limit.get() {
        return Err(Error::TooWide);
    }
    Ok(Bracket {
        before_ns,
        device_ns,
        after_ns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        hint::black_box,
        os::{fd::OwnedFd, unix::net::UnixStream},
        time::Instant,
    };

    #[test]
    fn rejects_descriptor_aliases_and_noncanonical_or_overflowing_times() {
        assert_eq!(validate_fd(-1), Err(Error::DescriptorRange));
        assert_eq!(validate_fd(0), Ok(()));
        assert_eq!(validate_fd(0x0fff_ffff), Ok(()));
        assert_eq!(validate_fd(0x1000_0000), Err(Error::DescriptorRange));
        for (s, ns) in [(-1, 0), (1, -1), (0, 1_000_000_000)] {
            assert_eq!(nanoseconds(s, ns), Err(Error::InvalidTimestamp));
        }
        assert_eq!(nanoseconds(18_446_744_073, 709_551_615), Ok(u64::MAX));
        assert_eq!(
            nanoseconds(18_446_744_073, 709_551_616),
            Err(Error::Overflow)
        );
        assert_eq!(nanoseconds(i64::MAX, 0), Err(Error::Overflow));
    }

    fn inject(before: u64, value: u64, after: u64) -> Result<Bracket, Error> {
        let mut stamps = [before, after].into_iter();
        bracket(
            || Ok(stamps.next().unwrap()),
            || Ok(value),
            50.try_into().unwrap(),
        )
    }

    #[test]
    fn full_bracket_preserved_no_midpoint_guess_or_retry() {
        let b = inject(10, u64::MAX, 60).unwrap();
        assert_eq!((b.before_ns, b.device_ns, b.after_ns), (10, u64::MAX, 60));
        assert!(inject(10, 1, 10).is_ok());
        assert!(matches!(inject(10, 1, 61), Err(Error::TooWide)));
        assert!(matches!(inject(10, 1, 9), Err(Error::Regression)));
        assert!(matches!(inject(10, 0, 11), Err(Error::InvalidTimestamp)));
        let limit = 50.try_into().unwrap();
        assert!(matches!(
            bracket(|| Err(Error::MonotonicRead), || panic!(), limit),
            Err(Error::MonotonicRead)
        ));
        let mut stamps = [Ok(1), Err(Error::MonotonicRead)].into_iter();
        assert!(matches!(
            bracket(|| stamps.next().unwrap(), || Ok(1), limit),
            Err(Error::MonotonicRead)
        ));
    }

    fn non_clock() -> File {
        // Anonymous local pair only; no address, listener, file path or PHC.
        let (socket, _) = UnixStream::pair().unwrap();
        File::from(OwnedFd::from(socket))
    }

    #[test]
    fn real_monotonic_and_negative_dynamic_clock() {
        let file = non_clock();
        let before = monotonic_ns().unwrap();
        assert!(matches!(
            sample(&file, NonZeroU64::MAX),
            Err(Error::DeviceRead)
        ));
        assert!(monotonic_ns().unwrap() >= before);
        assert!(file.metadata().is_ok());
    }

    #[test]
    #[ignore = "manual constrained raw clock cost probe"]
    fn measure_linux_clock() {
        let file = non_clock();
        const N: u64 = 200_000;
        let mut rows = [[0; 5]; 3];
        for i in [0, 1, 2, 3, 4] {
            for j in 0..3 {
                let mode = (j + i) % 3;
                let start = Instant::now();
                for _ in 0..N {
                    match mode {
                        0 => {
                            black_box(monotonic_ns().unwrap());
                        }
                        1 => {
                            black_box(
                                bracket(monotonic_ns, || Ok(black_box(1)), NonZeroU64::MAX)
                                    .unwrap(),
                            );
                        }
                        _ => assert!(matches!(
                            sample(&file, NonZeroU64::MAX),
                            Err(Error::DeviceRead)
                        )),
                    }
                }
                rows[mode][i] = start.elapsed().as_nanos() / u128::from(N);
            }
        }
        for row in &mut rows {
            row.sort();
        }
        println!(
            "monotonic_ns={} injected_bracket_ns={} nonclock_failure_ns={} bracket_bytes={}",
            rows[0][2],
            rows[1][2],
            rows[2][2],
            size_of::<Bracket>()
        );
    }
}
