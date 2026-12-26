// SPDX-License-Identifier: Apache-2.0
//! The one local time of the engine.
//!
//! Everything that says when a frame is heard uses this. It is `CLOCK_MONOTONIC_RAW`, because
//! time services bend `CLOCK_MONOTONIC`, by up to 10 % while they correct the time of day. The
//! sound would speed up and slow down with it. `Instant` is that bent clock, so it is not used
//! where the sound is.
//!
//! All processes on one computer see the same numbers. They are of no use after a restart of
//! the computer, and stand still while it sleeps.

#[cfg(target_os = "linux")]
use super::Moment;
#[cfg(target_os = "linux")]
use nix::time::{clock_gettime, ClockId};
#[cfg(target_os = "linux")]
use std::time::Duration;

/// Nanoseconds since some moment before the engine began. A type of its own, so that no other
/// clock gets into its place by mistake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawTime(u64);

/// No shorter sleep than that is worth it.
#[cfg(target_os = "linux")]
const SHORTEST_NS: u64 = 100_000;

#[cfg(target_os = "linux")]
fn read(clock: ClockId) -> u64 {
    // Fails only for a clock that the kernel does not have, or if a limit on system calls
    // forbids it. Then nothing here can work, and it shows at the first call.
    let time = clock_gettime(clock).expect("the clocks of Linux can be read");
    Duration::from(time).as_nanos() as u64
}

impl RawTime {
    pub const fn from_ns(ns: u64) -> Self {
        Self(ns)
    }

    pub const fn ns(self) -> u64 {
        self.0
    }

    pub const fn after(self, ns: u64) -> Self {
        Self(self.0.saturating_add(ns))
    }

    /// 0 if the other one is later.
    pub const fn since(self, earlier: Self) -> u64 {
        self.0.saturating_sub(earlier.0)
    }
}

/// How long to sleep at once if so much is left. The clock on which Linux sleeps can be bent to
/// run a tenth slower, so eight ninths of the time never last too long, and nine times what may
/// be late is late by no more than that.
#[cfg(target_os = "linux")]
fn nap(left: u64, late_ns: u64) -> u64 {
    let safe = (left / 9 * 8).max(late_ns.saturating_mul(9));
    left.min(safe.max(SHORTEST_NS))
}

#[cfg(target_os = "linux")]
impl RawTime {
    pub fn now() -> Self {
        Self(read(ClockId::CLOCK_MONOTONIC_RAW))
    }

    /// Nanoseconds until then, or 0.
    pub fn left(self) -> u64 {
        self.since(Self::now())
    }

    /// Waits until then, and never less. Linux cannot sleep on this clock, so it sleeps for most
    /// of the time that is left, and looks again. A bent clock makes it late by at most
    /// `late_ns` or a tenth of 0.1 ms. The system can wake it later still, as always.
    pub fn wait(self, late_ns: u64) {
        loop {
            let left = self.left();
            if left == 0 {
                return;
            }
            std::thread::sleep(Duration::from_nanos(nap(left, late_ns)));
        }
    }

    /// The same moment for a time of `CLOCK_MONOTONIC`, for whoever cannot get the raw one. Only
    /// for a time that was just read: a second away, it can be wrong by a tenth of a second.
    pub fn of_monotonic(ns: u64) -> Moment {
        let before = Self::now();
        let monotonic = read(ClockId::CLOCK_MONOTONIC);
        let gap = Self::now().since(before);
        let here = before.0 + gap / 2;
        // How far away it lies, more than a tenth of that for a bent clock, and how exactly the
        // two were read.
        let away = monotonic.abs_diff(ns);
        Moment {
            at: Self(here.saturating_add(ns).saturating_sub(monotonic)),
            error_ns: away / 8 + gap / 2 + 1,
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn it_runs_forward_and_waits_long_enough() {
        let mut last = RawTime::now();
        for _ in 0..10_000 {
            let now = RawTime::now();
            assert!(now >= last);
            last = now;
        }
        for (wait, late) in [
            (0, 0),
            (3_000_000, 0),
            (3_000_000, 100_000),
            (20_000_000, u64::MAX),
        ] {
            let begin = RawTime::now();
            begin.after(wait).wait(late);
            assert!(RawTime::now().since(begin) >= wait);
        }
        assert_eq!(last.since(last.after(5)), 0);
        assert_eq!(RawTime::from_ns(7).after(u64::MAX).ns(), u64::MAX);
        assert_eq!(last.left(), 0);
    }

    /// Few sleeps, also if they last longer or shorter than they should.
    #[test]
    fn it_sleeps_seldom_and_is_never_late_by_itself() {
        for (wait, late, most) in [
            (100_000, 0, 1),
            (5_000_000, 100_000, 3),
            (20_000_000, 0, 4),
            (100_000_000, 100_000, 4),
            (1_000_000_000, 100_000, 6),
            (1_000_000_000, 0, 6),
        ] {
            // In thousandths: exact, and the most that a time service may bend.
            for bent in [1_000, 899, 1_101] {
                let (mut now, mut sleeps) = (0, 0);
                while now < wait {
                    now += (nap(wait - now, late) * 1_000).div_ceil(bent);
                    sleeps += 1;
                }
                // Bent faster, it wakes too early each time, and the rest shrinks more slowly.
                let slack = if bent > 1_000 { 6 } else { 0 };
                assert!(sleeps <= most + slack, "{wait} {late} {bent}: {sleeps}");
                assert!(
                    now - wait <= late.max(SHORTEST_NS / 8) * 9 / 8,
                    "{wait} {late} {bent}"
                );
            }
        }
    }

    #[test]
    fn a_time_of_the_other_clock_becomes_the_same_moment() {
        for away in [0, 1_000_000] {
            let before = RawTime::now().ns();
            let monotonic = read(ClockId::CLOCK_MONOTONIC);
            let after = RawTime::now().ns();
            for (time, sign) in [(monotonic + away, 1), (monotonic - away, -1)] {
                let here = RawTime::of_monotonic(time);
                let shift = |ns: u64| ns as i64 + sign * away as i64;
                let error = here.error_ns as i64;
                assert!(here.at.ns() as i64 + error >= shift(before));
                assert!(here.at.ns() as i64 - error <= shift(after));
            }
        }
    }

    /// Where the sound is. Whoever moves more to this clock adds it here.
    const SOUND: &[&str] = &[
        "io.rs",
        "io",
        "network_time.rs",
        "network_time",
        "rate.rs",
        "rate",
        "sendspin.rs",
        "sendspin",
    ];
    /// Clocks that a time service bends or sets.
    const BENT: &[&str] = &[
        "Instant",
        "SystemTime",
        "CLOCK_MONOTONIC",
        "CLOCK_REALTIME",
        "CLOCK_BOOTTIME",
        "tokio::time",
    ];
    /// Who may still use one, and what for. Never for a time of the sound.
    const ALLOWED: &[(&str, &str)] = &[
        ("io/time.rs", "converts it"),
        (
            "network_time/date.rs",
            "a date if there is no network clock",
        ),
        (
            "io/kinds/webrtc/clock.rs",
            "converts it for two libraries, short spans only",
        ),
        ("io/kinds/webrtc/crypto.rs", "time limits of a library"),
        ("io/kinds/webrtc/endpoint.rs", "time limits of a library"),
    ];

    /// The code of a file, without comments and without its tests.
    fn code(text: &str) -> String {
        let mut lines = Vec::new();
        let mut is_test = false;
        for line in text.lines() {
            if line.starts_with("#[cfg(") && line.contains("test") {
                is_test = true;
            }
            if !is_test {
                // The raw one contains the name of the other.
                let line = line.split("//").next().unwrap_or_default();
                lines.push(line.replace("CLOCK_MONOTONIC_RAW", ""));
            }
            // What stands at the left edge ends there.
            if is_test && (line == "}" || line.starts_with("mod ") && line.ends_with(';')) {
                is_test = false;
            }
        }
        lines.join("\n")
    }

    #[test]
    fn the_sound_path_uses_no_bent_clock() {
        fn look(path: &Path, found: &mut Vec<PathBuf>) {
            if path.is_dir() {
                for entry in std::fs::read_dir(path).unwrap() {
                    look(&entry.unwrap().path(), found);
                }
            } else if path.extension().is_some_and(|end| end == "rs") && !path.ends_with("tests.rs")
            {
                let code = code(&std::fs::read_to_string(path).unwrap());
                if BENT.iter().any(|word| code.contains(word)) {
                    found.push(path.to_owned());
                }
            }
        }
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        for path in SOUND {
            assert!(source.join(path).exists(), "{path}");
            look(&source.join(path), &mut found);
        }
        // So that this does not pass because it finds nothing at all.
        assert!(found.contains(&source.join("io/time.rs")));
        found.retain(|path| {
            !ALLOWED
                .iter()
                .any(|(allowed, _)| path == &source.join(allowed))
        });
        assert_eq!(found, Vec::<PathBuf>::new());
    }

    #[test]
    fn code_after_the_tests_is_code_too() {
        let text = "use a;\n// Instant\n#[cfg(test)]\nmod tests {\n    Instant\n}\nfn b() {}\n";
        assert_eq!(code(text), "use a;\n\nfn b() {}");
        assert!(code("#[cfg(test)]\nmod tests;\nuse std::time::Instant;").contains("Instant"));
    }
}
