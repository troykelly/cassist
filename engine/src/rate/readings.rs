// SPDX-License-Identifier: Apache-2.0
//! Where a device is in the sound, from readings that jump about.

use super::MAX_CHANGE;

const KEPT: usize = 32;
/// Readings closer together than this add nothing.
const APART_NS: u64 = 100_000_000;
/// Below this time between the first and the last reading, the speed is not worked out.
const ENOUGH_NS: u64 = 1_600_000_000;
/// A reading so far off is wrong, or the device jumped.
const FAR_NS: f64 = 20_000_000.0;
/// So many of them in a row are believed.
const JUMP: u8 = 3;

/// A straight line through the last 32 readings of a device: which frame, and when. With one
/// each 100 ms, that is about three seconds. It allocates nothing.
pub struct Readings {
    frame_ns: f64,
    /// Oldest first. Frame and local time.
    kept: [(u64, u64); KEPT],
    count: usize,
    strikes: u8,
    line: Option<Line>,
}

#[derive(Clone, Copy)]
struct Line {
    frame: u64,
    ns: u64,
    /// Added to `ns`.
    part: f64,
    frame_ns: f64,
}

impl Line {
    fn at(&self, frame: u64) -> f64 {
        // Relative, because a time does not fit an `f64` exactly.
        frame.wrapping_sub(self.frame) as i64 as f64 * self.frame_ns + self.part
    }

    fn off(&self, (frame, ns): (u64, u64)) -> f64 {
        ns.wrapping_sub(self.ns) as i64 as f64 - self.at(frame)
    }
}

impl Readings {
    pub fn new(rate: u32) -> Self {
        Self {
            frame_ns: 1e9 / f64::from(rate),
            kept: [(0, 0); KEPT],
            count: 0,
            strikes: 0,
            line: None,
        }
    }

    /// The device was at this frame at this local time. Give each reading once. Returns
    /// `true` if it jumped: then all earlier readings are dropped.
    pub fn add(&mut self, frame: u64, ns: u64) -> bool {
        if let Some(line) = &self.line {
            let last = self.kept[self.count - 1];
            if line.off((frame, ns)).abs() > FAR_NS || frame < last.0 || ns < last.1 {
                self.strikes += 1;
                if self.strikes < JUMP {
                    return false;
                }
                self.count = 0;
                self.line = None;
                self.add(frame, ns);
                return true;
            }
            self.strikes = 0;
            if ns - last.1 < APART_NS {
                return false;
            }
        }
        self.strikes = 0;
        if self.count == KEPT {
            self.kept.copy_within(1.., 0);
            self.count -= 1;
        }
        self.kept[self.count] = (frame, ns);
        self.count += 1;
        self.fit();
        false
    }

    /// Least squares, with a speed that a real device can have.
    fn fit(&mut self) {
        let kept = &self.kept[..self.count];
        let (frame, ns) = kept[kept.len() - 1];
        let steady = Line {
            frame,
            ns,
            part: 0.0,
            frame_ns: self.frame_ns,
        };
        let count = kept.len() as f64;
        let x = |of: u64| of.wrapping_sub(frame) as i64 as f64;
        let mean_x = kept.iter().map(|kept| x(kept.0)).sum::<f64>() / count;
        let mean_off = kept.iter().map(|&kept| steady.off(kept)).sum::<f64>() / count;
        let mut slope = 0.0;
        if ns - kept[0].1 >= ENOUGH_NS {
            let (mut both, mut square) = (0.0, 0.0);
            for &reading in kept {
                let away = x(reading.0) - mean_x;
                both += away * (steady.off(reading) - mean_off);
                square += away * away;
            }
            if square > 0.0 {
                let most = self.frame_ns * MAX_CHANGE;
                slope = (both / square).clamp(-most, most);
            }
        }
        self.line = Some(Line {
            part: mean_off - mean_x * slope,
            frame_ns: self.frame_ns + slope,
            ..steady
        });
    }

    /// Local time at which the device is, or will be, at this frame. `None` before the
    /// first reading.
    pub fn heard_at(&self, frame: u64) -> Option<u64> {
        let line = self.line?;
        line.ns.checked_add_signed(line.at(frame).round() as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 1_000_000_000;

    #[test]
    fn noise_of_2_ms_moves_the_result_by_less_than_a_single_reading() {
        for fast in [0.0, 0.000_1, -0.000_4] {
            let mut readings = Readings::new(48_000);
            assert_eq!(readings.heard_at(0), None);
            let truth =
                |frame: u64| 10 * SECOND + (frame as f64 * 1e9 / (48_000.0 * (1.0 + fast))) as u64;
            let (mut random, mut worst) = (1_u64, 0);
            for turn in 0..400_u64 {
                let frame = turn * 9_600;
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                // Up to 2 ms late. The mean is 1 ms.
                assert!(!readings.add(frame, truth(frame) + random % 2_000_000));
                if turn > 40 {
                    // One second ahead, as far as a large buffer.
                    let next = frame + 48_000;
                    let heard = readings.heard_at(next).unwrap();
                    worst = worst.max(heard.abs_diff(truth(next) + 1_000_000));
                }
            }
            println!("{fast}: {worst} ns");
            assert!(worst < 800_000, "{fast}: {worst}");
        }
    }

    #[test]
    fn one_wrong_reading_is_ignored_and_a_jump_is_believed() {
        let mut readings = Readings::new(48_000);
        for turn in 0..50 {
            readings.add(turn * 9_600, SECOND + turn * SECOND / 5);
        }
        let before = readings.heard_at(500_000);
        assert!(!readings.add(480_000, 12 * SECOND));
        assert_eq!(readings.heard_at(500_000), before);
        assert!(!readings.add(480_000, 11 * SECOND));
        let mut jumped = 0;
        for turn in 51..60 {
            let ns = SECOND + turn * SECOND / 5 + SECOND;
            jumped += usize::from(readings.add(turn * 9_600, ns));
        }
        assert_eq!(jumped, 1);
        assert_eq!(readings.heard_at(60 * 9_600), Some(14 * SECOND));
    }
}
