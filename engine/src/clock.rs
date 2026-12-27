// SPDX-License-Identifier: Apache-2.0
//! The time that every decision about a date goes by.
//!
//! The clock of a computer can be years ahead for some seconds. So a jump counts only once the
//! clock has gone on steadily after it. Until then, our time goes on by the time since the
//! computer started, which nobody can set. Durations never come from here.
//!
//! Nothing here waits, reads a file or knows of pairings.

use crate::lan::{ClockSample, PairingError};
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// A clock that differs by more than this has jumped.
const JUMP: u64 = 60 * 60;
/// Whoever says that it is later than this was never set either. 2100-01-01.
const LATEST: u64 = 4_102_444_800;
/// So long must it go on without another jump before it is believed.
pub(crate) const SETTLED: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trust {
    Believed,
    /// The first minutes of a start: the clock as it is, and nobody knows yet whether it is
    /// right. Nothing may be saved, renewed or deleted by it.
    Early,
    /// The clock has jumped, and is not believed yet. If it is ahead, this is our own time,
    /// which goes on. If it is behind, it is the clock: a time that is too early ends nothing.
    Jumped,
    /// Before this program was built, so it was never set.
    NeverSet,
}

/// How far the clock is from the running time, in seconds. It stays the same while the clock
/// only goes on, and changes by each step.
fn offset(clock: u64, running: Duration) -> i64 {
    let whole = |seconds| i64::try_from(seconds).unwrap_or(i64::MAX);
    whole(clock).saturating_sub(whole(running.as_secs()))
}

/// The lowest and the highest offset of some looks. No two of them are ever more than `JUMP`
/// apart, in whatever order they came. So no way of small steps can hide a large one.
#[derive(Clone, Copy, Debug)]
struct Window {
    low: i64,
    high: i64,
}

impl Window {
    fn of(offset: i64) -> Self {
        Self {
            low: offset,
            high: offset,
        }
    }

    /// `None` if this look is too far from one of them.
    fn with(self, offset: i64) -> Option<Self> {
        let (low, high) = (self.low.min(offset), self.high.max(offset));
        (high.abs_diff(low) <= JUMP).then_some(Self { low, high })
    }
}

#[derive(Debug)]
pub(crate) struct Clock {
    /// How long it must go on before it is believed. Nothing means: at once.
    settled: Duration,
    /// The last look that was believed. `None` in the first minutes.
    ours: Option<(u64, Duration)>,
    /// All looks that were believed, since the clock was steady for long enough.
    believed: Option<Window>,
    /// All looks since the clock has gone on without a jump, and since when that is.
    steady: Option<(Window, Duration)>,
}

fn later((time, then): (u64, Duration), running: Duration) -> u64 {
    time.saturating_add(running.saturating_sub(then).as_secs())
}

impl Clock {
    pub(crate) fn new(settled: Duration) -> Self {
        Self {
            settled,
            ours: None,
            believed: None,
            steady: None,
        }
    }

    /// `clock` in Unix seconds, as the computer says, and `running` since it started, which
    /// goes on while it sleeps.
    pub(crate) fn look(&mut self, clock: u64, running: Duration) -> (u64, Trust) {
        if clock < crate::BUILT {
            return (clock, Trust::NeverSet);
        }
        let is_settled = self.steady_for(clock, running) >= self.settled;
        // One that comes back to where it was believed needs no waiting.
        let near = self.believed.map(|all| all.with(offset(clock, running)));
        let believed = match (near, self.ours) {
            (Some(Some(all)), _) => all,
            // From here on, only what has been steady counts. Many small steps in one direction
            // end here too, once in each hour that they add up to.
            _ if is_settled => self.steady.map_or(Window::of(0), |(all, _)| all),
            (_, None) => return (clock, Trust::Early),
            (_, Some(ours)) => return (clock.min(later(ours, running)), Trust::Jumped),
        };
        self.believed = Some(believed);
        self.ours = Some((clock, running));
        (clock, Trust::Believed)
    }

    /// For how long the clock has gone on without a jump.
    fn steady_for(&mut self, clock: u64, running: Duration) -> Duration {
        let offset = offset(clock, running);
        if let Some((all, since)) = &mut self.steady {
            if let Some(with) = all.with(offset) {
                *all = with;
                return running.saturating_sub(*since);
            }
        }
        self.steady = Some((Window::of(offset), running));
        Duration::ZERO
    }
}

/// The clock of this computer, in Unix seconds. `None` before 1970.
pub(crate) fn system_clock() -> Option<u64> {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    Some(since.as_secs())
}

/// Since the computer started, with the time that it slept.
#[cfg(target_os = "linux")]
pub(crate) fn running() -> Duration {
    let clock = nix::time::ClockId::CLOCK_BOOTTIME;
    clock.now().map_or(Duration::ZERO, Duration::from)
}

/// Since the first call. Only the player on Linux keeps anything for longer.
#[cfg(not(target_os = "linux"))]
pub(crate) fn running() -> Duration {
    static FIRST: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    FIRST.get_or_init(Instant::now).elapsed()
}

/// One for the whole process, so that a service that starts again in it does not begin anew.
#[derive(Clone)]
pub(crate) struct Time(Arc<Shared>);

struct Shared {
    clock: Mutex<Clock>,
    now: fn() -> Option<u64>,
    running: fn() -> Duration,
}

impl Time {
    pub(crate) fn new(settled: Duration) -> Self {
        Self::with(settled, system_clock, running)
    }

    pub(crate) fn with(
        settled: Duration,
        now: fn() -> Option<u64>,
        running: fn() -> Duration,
    ) -> Self {
        Self(Arc::new(Shared {
            clock: Mutex::new(Clock::new(settled)),
            now,
            running,
        }))
    }

    /// Both read while nobody else does, so that they never go back from one to the next.
    ///
    /// A clock that makes no sense is as good as one that was never set: nobody may be kept
    /// out by it, nor from pairing.
    fn look<T>(&self, work: impl FnOnce(&mut Clock, u64, Duration) -> T) -> T {
        let mut clock = self.0.clock.lock().unwrap_or_else(PoisonError::into_inner);
        let now = (self.0.now)().filter(|now| *now < LATEST).unwrap_or(0);
        work(&mut clock, now, (self.0.running)())
    }

    /// For the network service. Take it with the authority locked.
    pub(crate) fn sample(&self) -> Result<ClockSample, PairingError> {
        Ok(self.look(|clock, now, running| {
            let (unix_seconds, trust) = clock.look(now, running);
            ClockSample {
                monotonic: Instant::now(),
                unix_seconds,
                running,
                trust,
            }
        }))
    }

    /// The clock as it is, and for how long it has gone on without a jump.
    pub(crate) fn steady(&self) -> (u64, Duration) {
        self.look(|clock, now, running| match now < crate::BUILT {
            true => (now, Duration::ZERO),
            false => (now, clock.steady_for(now, running)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: u64 = crate::BUILT + 1_000_000;
    const DAY: u64 = 24 * 60 * 60;

    fn look(clock: &mut Clock, time: u64, running: u64) -> (u64, Trust) {
        clock.look(time, Duration::from_secs(running))
    }

    /// One that has been believed at `START`, at 600 seconds.
    fn settled() -> Clock {
        let mut clock = Clock::new(SETTLED);
        assert_eq!(look(&mut clock, START - 600, 0).1, Trust::Early);
        assert_eq!(look(&mut clock, START - 1, 599).1, Trust::Early);
        assert_eq!(look(&mut clock, START, 600), (START, Trust::Believed));
        clock
    }

    #[test]
    fn a_far_clock_for_some_seconds_changes_nothing() {
        for days in [91, 900] {
            let mut clock = settled();
            for second in 1..=8 {
                let now = look(&mut clock, START + days * DAY + second, 600 + second);
                assert_eq!(now, (START + second, Trust::Jumped));
            }
            let now = look(&mut clock, START + 9, 609);
            assert_eq!(now, (START + 9, Trust::Believed));
        }
    }

    #[test]
    fn a_jump_counts_after_ten_steady_minutes_in_both_directions() {
        let mut clock = settled();
        let far = START + 900 * DAY;
        assert_eq!(look(&mut clock, far, 601), (START + 1, Trust::Jumped));
        let still = look(&mut clock, far + 599, 1_200);
        assert_eq!(still, (START + 600, Trust::Jumped));
        let now = look(&mut clock, far + 600, 1_201);
        assert_eq!(now, (far + 600, Trust::Believed));
        // Back again. A time that is too early ends nothing, so it is shown as it is.
        let back = look(&mut clock, START + 700, 1_300);
        assert_eq!(back, (START + 700, Trust::Jumped));
        let back = look(&mut clock, START + 1_300, 1_900);
        assert_eq!(back, (START + 1_300, Trust::Believed));
    }

    #[test]
    fn another_jump_begins_the_ten_minutes_anew() {
        let mut clock = settled();
        look(&mut clock, START + 91 * DAY, 601);
        look(&mut clock, START + 900 * DAY, 1_000);
        let now = look(&mut clock, START + 900 * DAY + 599, 1_599);
        assert_eq!(now, (START + 999, Trust::Jumped));
        let now = look(&mut clock, START + 900 * DAY + 600, 1_600);
        assert_eq!(now.1, Trust::Believed);
    }

    /// From 40 minutes behind to 40 minutes ahead: both are near the first look, and more than
    /// an hour apart.
    #[test]
    fn a_step_counts_from_the_look_before_too() {
        for (first, then) in [(-2_400, 2_400), (2_400, -2_400), (-1_800, 1_801)] {
            let mut clock = settled();
            let at =
                |by: i64, running: u64| (START + running - 600).checked_add_signed(by).unwrap();
            let now = look(&mut clock, at(first, 601), 601);
            assert_eq!(now, (at(first, 601), Trust::Believed));
            assert_eq!(look(&mut clock, at(then, 602), 602).1, Trust::Jumped);
            // The waiting begins once, and not anew at each look.
            for running in 603..1_202 {
                let now = look(&mut clock, at(then, running), running);
                assert_eq!(now.1, Trust::Jumped, "{running}");
            }
            let now = look(&mut clock, at(then, 1_202), 1_202);
            assert_eq!(now, (at(then, 1_202), Trust::Believed));
        }
    }

    /// In minutes from the steady clock, one look in each second.
    #[test]
    fn no_way_there_makes_a_large_step_look_small() {
        use Trust::{Believed, Jumped};
        let ways: [&[(i64, Trust)]; 4] = [
            &[(50, Believed), (100, Jumped), (20, Believed), (-11, Jumped)],
            &[(-50, Believed), (-100, Jumped), (20, Jumped), (5, Believed)],
            &[(50, Believed), (-20, Jumped), (-20, Jumped), (10, Believed)],
            &[(-40, Believed), (900, Jumped), (40, Jumped), (40, Jumped)],
        ];
        for way in ways {
            let mut clock = settled();
            for (at, &(minutes, trust)) in (601_u64..).zip(way) {
                let time = START + at - 600;
                let time = time.checked_add_signed(minutes * 60).unwrap();
                assert_eq!(look(&mut clock, time, at).1, trust, "{minutes} in {way:?}");
            }
        }
    }

    /// Thousands of ways, against the plain rule with a list of all looks.
    #[test]
    fn whatever_the_clock_does_only_two_things_are_believed() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let is_narrow = |looks: &[(i64, u64)]| {
            let offsets = || looks.iter().map(|look| look.0);
            offsets().max().unwrap() - offsets().min().unwrap() <= 3_600
        };
        let (mut believed_again, mut doubts, mut settlings) = (0, 0, 0);
        for _ in 0..5_000 {
            let mut clock = Clock::new(SETTLED);
            let (mut offset, mut running) = (START as i64, 0);
            // All looks since the last jump, and all that were believed since the last settling.
            let (mut steady, mut believed) = (Vec::new(), Vec::new());
            for _ in 0..60 {
                let sizes = [0, 1, 1_800, 3_599, 3_600, 3_601, 7_200, 90 * DAY];
                let by = i64::try_from(sizes[random(8) as usize]).unwrap();
                offset = match random(8) {
                    0..4 => offset,
                    4 | 5 => offset + by,
                    6 => offset - by,
                    // Back to where it was at some time.
                    _ => steady.first().map_or(offset, |first: &(i64, u64)| first.0),
                }
                .max(START as i64);
                running += [1, 60, 299, 600, 86_400][random(5) as usize];
                let now = (offset, running);
                steady.push(now);
                if !is_narrow(&steady) {
                    steady = vec![now];
                }
                let is_settled = running - steady[0].1 >= 600;
                let had_any = !believed.is_empty();
                believed.push(now);
                let is_near = had_any && is_narrow(&believed);
                let expected = match (is_near, is_settled, had_any) {
                    (true, _, _) => Trust::Believed,
                    (_, true, _) => {
                        believed = steady.clone();
                        settlings += 1;
                        Trust::Believed
                    }
                    (_, _, had_any) => {
                        believed.pop();
                        doubts += u32::from(had_any);
                        if had_any {
                            Trust::Jumped
                        } else {
                            Trust::Early
                        }
                    }
                };
                believed_again += u32::from(is_near && !is_settled);
                let time = u64::try_from(offset).unwrap() + running;
                let (shown, trust) = look(&mut clock, time, running);
                assert_eq!(trust, expected);
                // A far time is never shown before it is believed.
                assert!(shown <= time);
                if let (Trust::Jumped, Some(last)) = (trust, believed.last()) {
                    assert!(shown <= u64::try_from(last.0).unwrap() + running);
                }
            }
        }
        // All of them have really come.
        assert!(believed_again > 1_000 && doubts > 1_000 && settlings > 1_000);
    }

    /// Small corrections in one direction, for months. Each hour that they add up to costs ten
    /// minutes in which no code is given, and our time is never far from the clock.
    #[test]
    fn a_slow_drift_is_doubted_for_ten_minutes_and_then_goes_on() {
        let mut clock = settled();
        let mut doubted = 0;
        // One look in a minute, and ten seconds more in each hour: 361 of them are one jump.
        for minute in 1..=100 * 24 * 60_u64 {
            let running = 600 + minute * 60;
            let time = START + minute * 60 + minute / 60 * 10;
            let (shown, trust) = look(&mut clock, time, running);
            doubted += u64::from(trust == Trust::Jumped);
            assert!(time - shown <= 10, "{minute} {trust:?}");
        }
        assert_eq!(doubted, 100 * 24 / 361 * 10);
    }

    #[test]
    fn an_hour_is_no_jump_and_one_second_more_is() {
        for (step, trust) in [(3_600, Trust::Believed), (3_601, Trust::Jumped)] {
            let mut clock = settled();
            assert_eq!(look(&mut clock, START + 3_599 + step, 4_199).1, trust);
        }
    }

    #[test]
    fn many_small_steps_do_not_add_up() {
        let mut clock = settled();
        let steps: Vec<_> = (1..=10)
            .map(|step| look(&mut clock, START + step * 3_001, 600 + step).1)
            .collect();
        // Each is less than an hour from the one before.
        assert_eq!(steps[0], Trust::Believed);
        assert_eq!(steps[1..], [Trust::Jumped; 9]);
        let shown = look(&mut clock, START + 10 * 3_001 + 1, 611).0;
        assert!(shown < START + 2 * 3_600, "{}", shown - START);
    }

    #[test]
    fn sleep_and_small_steps_are_no_jump() {
        let mut clock = settled();
        let slept = START + 100 * DAY;
        let now = look(&mut clock, slept, 600 + 100 * DAY);
        assert_eq!(now, (slept, Trust::Believed));
        for step in [JUMP, 0] {
            let now = look(&mut clock, slept + step, 600 + 100 * DAY);
            assert_eq!(now, (slept + step, Trust::Believed));
        }
    }

    #[test]
    fn a_start_follows_the_clock_until_it_is_steady() {
        let mut clock = Clock::new(SETTLED);
        let far = START + 60 * DAY;
        assert_eq!(look(&mut clock, far, 0), (far, Trust::Early));
        // It was wrong for a moment, so this goes back.
        assert_eq!(look(&mut clock, START, 8), (START, Trust::Early));
        assert_eq!(look(&mut clock, START + 599, 607).1, Trust::Early);
        assert_eq!(look(&mut clock, START + 600, 608).1, Trust::Believed);
    }

    #[test]
    fn a_clock_that_was_never_set_is_told_apart() {
        let mut clock = Clock::new(SETTLED);
        assert_eq!(look(&mut clock, 5, 0), (5, Trust::NeverSet));
        assert_eq!(look(&mut clock, START, 20).1, Trust::Early);
        // Also for whoever does not wait at all.
        let mut clock = Clock::new(Duration::ZERO);
        assert_eq!(look(&mut clock, 5, 0).1, Trust::NeverSet);
        assert_eq!(look(&mut clock, START, 20).1, Trust::Believed);
        assert_eq!(look(&mut clock, START + 900 * DAY, 21).1, Trust::Believed);
    }

    /// Before 1970, and in the year 3000.
    #[test]
    fn a_clock_without_sense_is_one_that_was_never_set() {
        for now in [|| None, || Some(32_503_680_000)] {
            let time = Time::with(SETTLED, now, || Duration::from_secs(5_000));
            let sample = time.sample().unwrap();
            assert_eq!((sample.unix_seconds, sample.trust), (0, Trust::NeverSet));
            assert_eq!(time.steady(), (0, Duration::ZERO));
        }
    }

    /// Whoever asks the clock of the computer directly decides by a time that can be wrong for
    /// some seconds. These may: they only stamp or age something, and end nothing.
    #[test]
    fn nobody_else_asks_the_clock_for_a_decision() {
        fn search(folder: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    search(&path, found);
                } else if path.extension().is_some_and(|kind| kind == "rs") {
                    let name = path.display().to_string();
                    let text = std::fs::read_to_string(&path).unwrap();
                    // Without the tests at the end of a file.
                    let text = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
                    let is_test = name.contains("tests");
                    let asks = ["SystemTime::now", "ClockSample::now"];
                    if !is_test && asks.iter().any(|asks| text.contains(asks)) {
                        found.push(name.split("/src/").nth(1).unwrap().to_owned());
                    }
                }
            }
        }
        let mut found = Vec::new();
        let source = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        search(std::path::Path::new(source), &mut found);
        found.sort_unstable();
        assert_eq!(
            found,
            [
                "acme.rs",
                "clock.rs",
                "guard/owner.rs",
                "io/kinds/webrtc/endpoint.rs",
                "lan.rs",
                // Senders that were refused, with their dates.
                "lan_service.rs",
                "lan_service/pairing.rs",
                // These three only in tests.
                "lan_service/sessions/intent/authorized_stream/composition.rs",
                "lan_service/sessions/intent/authorized_stream/worker.rs",
                "lan_service/ws.rs",
                "local_player/audio/frames/cache.rs",
                "local_player/source/cache.rs",
                "network_time/date.rs",
                "osc/server.rs",
                "private_engine/authority.rs",
            ]
        );
    }
}
