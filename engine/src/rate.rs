// SPDX-License-Identifier: Apache-2.0
//! Brings sound from one clock onto another of nearly the same speed.
//!
//! Two clocks of 48 kHz are never equally fast. The sound is read slightly faster or
//! slower than it was made, between its samples where needed. The change is far too small
//! to be heard as another pitch. See `engine/network-time.md`.

mod delay;
mod readings;

pub use delay::{Delay, Step};
pub use readings::Readings;

use std::{f64::consts::PI, sync::LazyLock};

pub(crate) const TAPS: usize = 32;
/// Samples needed before the one at or before the place itself.
pub(crate) const BEFORE: usize = TAPS / 2 - 1;
const AFTER: usize = TAPS - BEFORE;
const STEPS: usize = 128;
const BETA: f64 = 8.0;

/// Per second: an error loses this part of itself, if nothing else happens.
const PULL: f64 = 0.5;
/// Per second and second. A quarter of the square of [`PULL`], so that the
/// correction settles without swinging.
const LEARN: f64 = PULL * PULL / 4.0;
/// Most by which the speed is changed: 0.1 %. Sound cards are far closer.
pub(crate) const MAX_CHANGE: f64 = 0.001;

/// Learns by how much two clocks differ, and corrects what has added up.
pub(crate) struct Speed {
    rate: f64,
    learned: f64,
}

impl Speed {
    pub(crate) fn new(rate: u32) -> Self {
        Self {
            rate: rate.into(),
            learned: 0.0,
        }
    }

    /// How many frames of the stream to read for each frame of the next `frames`
    /// that are written, if the stream is `behind` by so many frames.
    pub(crate) fn next(&mut self, behind: f64, frames: usize) -> f64 {
        let change = self.change(behind);
        self.learn(behind, frames);
        1.0 + change
    }

    fn change(&self, behind: f64) -> f64 {
        let change = behind * PULL / self.rate + self.learned;
        change.clamp(-MAX_CHANGE, MAX_CHANGE)
    }

    fn learn(&mut self, behind: f64, frames: usize) {
        if self.change(behind).abs() < MAX_CHANGE {
            let seconds = frames as f64 / self.rate;
            self.learned += behind * LEARN / self.rate * seconds;
        }
    }
}

/// Weights to calculate the sound between samples: a windowed sinc over 32 samples (Kaiser
/// window, beta 8), from a table of 128 steps between two samples, with a straight line
/// between two steps. Up to 20 kHz at 48 kHz it neither makes tones quieter nor adds
/// anything above -70 dB of them.
pub(crate) struct Table(
    /// One more than the steps, for the line after the last one.
    Box<[[f32; TAPS]]>,
);

impl Table {
    /// One for the whole program. The first call calculates it, so make it before sound runs.
    pub(crate) fn shared() -> &'static Self {
        static TABLE: LazyLock<Table> = LazyLock::new(Table::new);
        &TABLE
    }

    fn new() -> Self {
        Self(
            (0..=STEPS)
                .map(|step| taps(step as f64 / STEPS as f64))
                .collect(),
        )
    }

    /// For a place so far after a sample, from 0 up to 1.
    pub(crate) fn at(&self, part: f64) -> [f32; TAPS] {
        let place = part * STEPS as f64;
        let step = (place as usize).min(STEPS - 1);
        let along = (place - step as f64) as f32;
        let mut taps = self.0[step];
        for (tap, next) in taps.iter_mut().zip(&self.0[step + 1]) {
            *tap += (next - *tap) * along;
        }
        taps
    }
}

/// In four lanes, which the compiler can calculate at once.
pub(crate) fn sum(near: &[f32; TAPS], taps: &[f32; TAPS]) -> f32 {
    let mut lanes = [0.0_f32; 4];
    let near = near.as_chunks::<4>().0;
    for (near, taps) in near.iter().zip(taps.as_chunks::<4>().0) {
        for ((lane, near), tap) in lanes.iter_mut().zip(near).zip(taps) {
            *lane += near * tap;
        }
    }
    lanes.iter().sum()
}

/// The weights of the samples around a place that lies `part` after one of them.
fn taps(part: f64) -> [f32; TAPS] {
    let taps: [f64; TAPS] = std::array::from_fn(|index| {
        let away = index as f64 - BEFORE as f64 - part;
        let edge = away / (TAPS / 2) as f64;
        let window = bessel(BETA * (1.0 - edge * edge).max(0.0).sqrt()) / bessel(BETA);
        let sinc = match away.abs() < 1e-9 {
            true => 1.0,
            false => (PI * away).sin() / (PI * away),
        };
        sinc * window
    });
    // Together exactly one, so that a steady level stays what it is.
    let sum: f64 = taps.iter().sum();
    taps.map(|tap| (tap / sum) as f32)
}

/// Modified Bessel function of the first kind, order 0.
fn bessel(x: f64) -> f64 {
    let mut term = 1.0;
    (1..40).fold(1.0, |sum, index| {
        term *= (x / 2.0 / f64::from(index)).powi(2);
        sum + term
    })
}

/// Takes sound that follows one clock and gives it out at the speed of another. It
/// allocates only when it is made.
pub struct Adapter {
    channels: usize,
    capacity: usize,
    table: &'static Table,
    speed: Speed,
    /// One channel after the other, `capacity` frames each.
    sound: Box<[f32]>,
    /// Frames in use, from the start of each channel.
    filled: usize,
    /// The place of the next frame that is given out, in frames of `sound`.
    place: usize,
    part: f64,
    /// Input frame at the start of `sound`. The silence before the first one is negative.
    first: i64,
}

impl Adapter {
    /// Most frames that [`pull`](Self::pull) needs beyond those that it uses.
    pub const AHEAD: usize = AFTER + 1;
    /// Largest `glide`: 0.09 %. The rest up to 0.1 % is for the difference of the clocks.
    pub const MAX_GLIDE: f64 = 0.000_9;

    /// Both sides have this nominal rate. Holds at least `frames` that were not used yet.
    pub fn new(channels: usize, rate: u32, frames: usize) -> Self {
        let capacity = BEFORE + 2 * (frames + Self::AHEAD);
        let mut adapter = Self {
            channels,
            capacity,
            table: Table::shared(),
            speed: Speed::new(rate),
            sound: vec![0.0; channels * capacity].into(),
            filled: 0,
            place: 0,
            part: 0.0,
            first: 0,
        };
        adapter.restart();
        adapter
    }

    /// Drops all sound and counts the input from 0 again. This is a hard cut and can click. What was learned about the speed
    /// stays: use a new one for another clock.
    pub fn restart(&mut self) {
        for channel in self.sound.chunks_exact_mut(self.capacity) {
            channel[..BEFORE].fill(0.0);
        }
        self.filled = BEFORE;
        self.place = BEFORE;
        self.part = 0.0;
        self.first = -(BEFORE as i64);
    }

    /// Takes the next input frames, interleaved. Put silence in for lost ones, or the count
    /// is wrong. `false` if there is no room: then none is taken.
    pub fn push(&mut self, frames: &[f32]) -> bool {
        debug_assert!(frames.len().is_multiple_of(self.channels));
        let count = frames.len() / self.channels;
        if self.filled + count > self.capacity {
            let old = self.place - BEFORE;
            if self.filled - old + count > self.capacity {
                return false;
            }
            for channel in self.sound.chunks_exact_mut(self.capacity) {
                channel.copy_within(old..self.filled, 0);
            }
            self.place -= old;
            self.filled -= old;
            self.first += old as i64;
        }
        for (index, channel) in self.sound.chunks_exact_mut(self.capacity).enumerate() {
            let room = &mut channel[self.filled..self.filled + count];
            for (to, frame) in room.iter_mut().zip(frames.chunks_exact(self.channels)) {
                *to = frame[index];
            }
        }
        self.filled += count;
        true
    }

    /// Input frame, and part of one, that the next [`pull`](Self::pull) begins with.
    pub fn position(&self) -> (u64, f64) {
        ((self.first + self.place as i64) as u64, self.part)
    }

    /// Input frames that were not used yet.
    pub fn buffered(&self) -> usize {
        self.filled.saturating_sub(self.place)
    }

    /// Leaves out input frames, for an error too large to correct slowly. This is a hard cut
    /// and can click. `false` if there
    /// are not so many: then nothing changes.
    pub fn skip(&mut self, frames: usize) -> bool {
        let enough = frames <= self.buffered();
        if enough {
            self.place += frames;
        }
        enough
    }

    /// Fills `out` with interleaved frames. `behind` says how many input frames the output
    /// is late: positive if [`position`](Self::position) should be further on by now. It is
    /// corrected slowly.
    ///
    /// `glide` is the part by which the sound is to run slower on purpose, up to
    /// [`MAX_GLIDE`](Self::MAX_GLIDE), or 0. Returns the part that was used, which is less if
    /// the clocks need the room: the delay grew by that part of the frames in `out`, and the
    /// next `behind` must count on it. Both together change the speed by at most 0.1 %.
    ///
    /// `None` if there is not enough input: then `out` and the place stay as they were.
    pub fn pull(&mut self, behind: f64, glide: f64, out: &mut [f32]) -> Option<f64> {
        debug_assert!(out.len().is_multiple_of(self.channels));
        // What is no number would never leave again.
        let [behind, glide] = [behind, glide].map(|value| match value.is_finite() {
            true => value,
            false => 0.0,
        });
        let count = out.len() / self.channels;
        let change = self.speed.change(behind);
        let glide = glide.clamp(0.0, Self::MAX_GLIDE).min(change + MAX_CHANGE);
        let step = 1.0 + change - glide;
        let used = (self.part + count as f64 * step) as usize;
        if self.buffered() < used + Self::AHEAD {
            return None;
        }
        self.speed.learn(behind, count);
        for (index, frame) in out.chunks_exact_mut(self.channels).enumerate() {
            let away = self.part + index as f64 * step;
            let taps = self.table.at(away.fract());
            let begins = self.place + away as usize - BEFORE;
            for (to, channel) in frame.iter_mut().zip(self.sound.chunks_exact(self.capacity)) {
                let near = channel[begins..].first_chunk();
                *to = near.map_or(0.0, |near| sum(near, &taps));
            }
        }
        let away = self.part + count as f64 * step;
        self.place += away as usize;
        self.part = away.fract();
        Some(glide)
    }

    /// How much faster than the output clock the input clock runs, as learned so far, in
    /// parts per million.
    pub fn ppm(&self) -> f64 {
        self.speed.learned * 1e6
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVEL: f64 = 0.9;

    fn tone(at: f64, hertz: f64) -> f64 {
        LEVEL * (at * hertz / 48_000.0 * std::f64::consts::TAU).sin()
    }

    /// Two channels with different tones.
    fn input(first: u64, frames: usize) -> Vec<f32> {
        (first..first + frames as u64)
            .flat_map(|frame| [1_000.0, 15_000.0].map(|hertz| tone(frame as f64, hertz) as f32))
            .collect()
    }

    #[test]
    fn follows_an_input_that_is_too_fast_or_too_slow_and_keeps_the_sound() {
        for fast in [0.0, 0.000_05, -0.000_2, 0.000_5] {
            let mut adapter = Adapter::new(2, 48_000, 4_096);
            let mut out = [0.0; 2 * 480];
            let (mut pushed, mut worst, mut wrong, mut whole) = (0, 0.0_f64, 0.0, 0.0);
            for block in 0..6_000_u64 {
                // Where the input is by its own clock, 960 frames ahead.
                let due = block as f64 * 480.0 * (1.0 + fast);
                while pushed < due as u64 + 1_920 {
                    assert!(adapter.push(&input(pushed, 48)));
                    pushed += 48;
                }
                let (frame, part) = adapter.position();
                let behind = due - frame as f64 - part;
                assert_eq!(adapter.pull(behind, 0.0, &mut out), Some(0.0));
                if block < 4_500 {
                    continue;
                }
                worst = worst.max(behind.abs());
                let (end, end_part) = adapter.position();
                let step = ((end - frame) as f64 + end_part - part) / 480.0;
                for (index, heard) in out.as_chunks::<2>().0.iter().enumerate() {
                    let at = frame as f64 + part + index as f64 * step;
                    for (heard, hertz) in heard.iter().zip([1_000.0, 15_000.0]) {
                        let expected = tone(at, hertz);
                        whole += expected * expected;
                        wrong += (f64::from(*heard) - expected).powi(2);
                    }
                }
            }
            let added = 10.0_f64 * f64::log10(wrong / whole);
            println!("{fast}: at most {worst:.3} frames off, {added:.1} dB added");
            assert!(worst < 0.1, "{fast}: {worst}");
            assert!(
                (adapter.ppm() - fast * 1e6).abs() < 1.0,
                "{}",
                adapter.ppm()
            );
            assert!(added < -70.0, "{fast}: {added}");
        }
    }

    #[test]
    fn the_size_of_the_pieces_changes_nothing_and_too_little_or_too_much_is_refused() {
        let mut whole = Adapter::new(2, 48_000, 1_024);
        let mut pieces = Adapter::new(2, 48_000, 1_024);
        let (mut a, mut b) = ([0.0; 512], [0.0; 512]);
        assert_eq!(whole.pull(0.0, 0.0, &mut a), None);
        for turn in 0..200_u64 {
            assert!(whole.push(&input(turn * 256, 256)));
            for part in 0..8 {
                assert!(pieces.push(&input(turn * 256 + part * 32, 32)));
            }
            let pulled = whole.pull(3.0, 0.0, &mut a);
            assert_eq!(pulled, pieces.pull(3.0, 0.0, &mut b));
            assert_eq!(a, b);
            assert_eq!(whole.position(), pieces.position());
        }
        let before = (whole.position(), whole.buffered());
        assert!(!whole.push(&input(0, 4_096)));
        assert!(!whole.skip(whole.buffered() + 1));
        assert_eq!((whole.position(), whole.buffered()), before);
        let (frame, _) = whole.position();
        assert!(whole.skip(10));
        assert_eq!(whole.position().0, frame + 10);
        whole.restart();
        assert_eq!((whole.position(), whole.buffered()), ((0, 0.0), 0));
    }

    #[test]
    fn a_glide_gives_the_delay_whatever_the_speed_of_the_input() {
        // Only the speed is looked at, and it works by seconds. So a tenth of the usual rate says
        // the same with a tenth of the frames.
        const FRAMES: usize = 48;
        const MORE: f64 = 20.0;
        for fast in [0.000_05, -0.000_15, -0.000_3, 0.000_3] {
            let mut adapter = Adapter::new(1, 4_800, 1_024);
            let mut out = [0.0; FRAMES];
            let (mut pushed, mut delay, mut worst) = (0, 0.0, 0.0_f64);
            for block in 0..40_000_u64 {
                // More delay, from the 100th second on.
                let glide = match block {
                    ..10_000 => 0.0,
                    _ => (MORE - delay).max(0.0) / FRAMES as f64,
                };
                let due = (block * FRAMES as u64) as f64 * (1.0 + fast) - delay;
                while pushed < due as u64 + 192 {
                    assert!(adapter.push(&[0.0; 48]));
                    pushed += 48;
                }
                let (frame, part) = adapter.position();
                let behind = due - frame as f64 - part;
                delay += adapter.pull(behind, glide, &mut out).unwrap() * FRAMES as f64;
                // Both together never change the speed by more than 0.1 %.
                let (end, end_part) = adapter.position();
                let used = (end - frame) as f64 + end_part - part;
                let change = used / FRAMES as f64 - 1.0;
                assert!(change.abs() < MAX_CHANGE + 1e-9, "{fast}: {change}");
                if block > 9_000 {
                    worst = worst.max(behind.abs());
                }
            }
            assert!((delay - MORE).abs() < 1e-6, "{fast}: {delay}");
            assert!(
                (adapter.ppm() - fast * 1e6).abs() < 1.0,
                "{fast}: {}",
                adapter.ppm()
            );
            println!("{fast}: at most {worst} frames off");
            assert!(worst < 0.1, "{fast}: {worst}");
        }
    }

    #[test]
    fn what_is_no_number_does_no_lasting_harm_and_large_blocks_need_no_more() {
        let mut adapter = Adapter::new(1, 48_000, 8_192);
        assert!(adapter.push(&[0.5; 4_096 + Adapter::AHEAD]));
        let mut out = [0.0; 4_096];
        assert_eq!(adapter.pull(f64::NAN, f64::INFINITY, &mut out), Some(0.0));
        assert_eq!(adapter.position(), (4_096, 0.0));
        assert!(adapter.push(&[0.5; 4_096]));
        // Slower, so it uses less, and that is enough.
        assert!(adapter.pull(-1e9, 0.0, &mut out).is_some());
        assert!(out
            .iter()
            .skip(20)
            .all(|sample| (sample - 0.5).abs() < 1e-5));
        assert_eq!(adapter.pull(0.0, 0.0, &mut out), None);
    }
}
