// SPDX-License-Identifier: Apache-2.0
//! Calculates the sound between the samples of the music.
//!
//! A windowed sinc over 32 samples (Kaiser window, beta 8), from a table of 128 steps
//! between two samples, with a straight line between two steps. Up to 20 kHz it neither
//! makes tones quieter nor adds anything above -70 dB of them.

use super::BLOCK_FRAMES;
use std::f64::consts::PI;

const TAPS: usize = 32;
/// Samples needed before the one at or before the place itself.
const BEFORE: usize = TAPS / 2 - 1;
const STEPS: usize = 128;
const BETA: f64 = 8.0;
/// Enough for a block that is read at most 0.1 % too fast.
const SPAN: usize = BLOCK_FRAMES + 2 + TAPS;

pub(super) struct Filter {
    /// One more than the steps, for the line after the last one.
    table: Box<[[f32; TAPS]]>,
    /// The music around one block, left and right.
    near: Box<[[f32; SPAN]; 2]>,
}

impl Filter {
    pub(super) fn new() -> Self {
        let table = (0..=STEPS).map(|step| taps(step as f64 / STEPS as f64));
        Self {
            table: table.collect(),
            near: Box::new([[0.0; SPAN]; 2]),
        }
    }

    /// Takes the music for a block that begins at this timestamp. What is missing is
    /// silence.
    pub(super) fn load(&mut self, begins: u32, frame: impl Fn(u32) -> Option<[u8; 4]>) {
        let first = begins.wrapping_sub(BEFORE as u32);
        let [left, right] = &mut *self.near;
        for (index, (left, right)) in left.iter_mut().zip(right).enumerate() {
            let found = frame(first.wrapping_add(index as u32));
            let [a, b, c, d] = found.unwrap_or_default();
            *left = f32::from(i16::from_le_bytes([a, b]));
            *right = f32::from(i16::from_le_bytes([c, d]));
        }
    }

    /// Left and right, so many frames and a part of one after the beginning.
    pub(super) fn at(&self, frames: usize, part: f64) -> [f32; 2] {
        let place = part * STEPS as f64;
        let step = (place as usize).min(STEPS - 1);
        let along = (place - step as f64) as f32;
        let mut taps = self.table[step];
        for (tap, next) in taps.iter_mut().zip(&self.table[step + 1]) {
            *tap += (next - *tap) * along;
        }
        [0, 1].map(|channel| {
            let near = self.near[channel].get(frames..);
            let near = near.and_then(|near| near.first_chunk());
            near.map_or(0.0, |near| sum(near, &taps))
        })
    }
}

/// In four lanes, which the compiler can calculate at once.
fn sum(near: &[f32; TAPS], taps: &[f32; TAPS]) -> f32 {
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

#[cfg(test)]
mod tests {
    use super::*;

    const LEVEL: f64 = 30_000.0;

    /// Loss in dB and everything added in dB of the tone, over all places between two
    /// samples, as a card that runs a little fast or slow meets them.
    fn measure(filter: &mut Filter, hertz: f64) -> (f64, f64) {
        let tone = |at: f64| LEVEL * (at * hertz / 48_000.0 * std::f64::consts::TAU).sin();
        filter.load(0, |timestamp| {
            // The first ones lie before zero.
            let value = tone(f64::from(timestamp as i32)).round() as i16;
            let [a, b] = value.to_le_bytes();
            Some([a, b, a, b])
        });
        let (mut kept, mut whole, mut wrong) = (0.0, 0.0, 0.0);
        for frame in 0..BLOCK_FRAMES {
            let part = frame as f64 * 0.618_033_988_75 % 1.0;
            let expected = tone(frame as f64 + part);
            let [left, right] = filter.at(frame, part).map(f64::from);
            assert_eq!(left, right);
            kept += left * expected;
            whole += expected * expected;
            wrong += (left - expected).powi(2);
        }
        (
            20.0 * (kept / whole).log10(),
            10.0 * (wrong / whole).log10(),
        )
    }

    #[test]
    fn tones_up_to_20_khz_keep_their_level_and_nothing_is_added() {
        let mut filter = Filter::new();
        for hertz in [
            50, 440, 1_000, 5_000, 10_000, 12_000, 15_000, 18_000, 20_000,
        ] {
            let (loss, added) = measure(&mut filter, f64::from(hertz));
            println!("{hertz} Hz: {loss:.4} dB, {added:.1} dB added");
            assert!(loss.abs() < 0.01, "{hertz} Hz: {loss} dB");
            assert!(added < -70.0, "{hertz} Hz: {added} dB");
        }
    }

    #[test]
    fn samples_and_a_steady_level_stay_exactly_what_they_are() {
        let mut filter = Filter::new();
        let value = |timestamp: u32| (timestamp.wrapping_mul(40_503) >> 4) as i16;
        let begins = u32::MAX - 500;
        filter.load(begins, |timestamp| {
            let [a, b] = value(timestamp).to_le_bytes();
            let [c, d] = value(!timestamp).to_le_bytes();
            Some([a, b, c, d])
        });
        for frame in 0..BLOCK_FRAMES {
            let timestamp = begins.wrapping_add(frame as u32);
            let expected = [value(timestamp), value(!timestamp)];
            let heard = filter.at(frame, 0.0).map(|value| value.round() as i16);
            assert_eq!(heard, expected, "{frame}");
        }
        filter.load(0, |_| Some([0xff, 0x7f, 0x01, 0x80]));
        for step in 0..1_000 {
            let [left, right] = filter.at(step, f64::from(step as u32) / 1_000.0);
            assert_eq!((left.round(), right.round()), (32_767.0, -32_767.0));
        }
    }

    #[test]
    fn the_last_place_of_the_fastest_block_is_still_there() {
        let mut filter = Filter::new();
        filter.load(0, |_| Some([0, 0x40, 0, 0x40]));
        let last = (BLOCK_FRAMES - 1) as f64 * 1.001 + 1.0;
        let [left, _] = filter.at(last as usize, 1.0 - f64::EPSILON);
        assert_eq!(left.round(), 16_384.0);
    }
}
