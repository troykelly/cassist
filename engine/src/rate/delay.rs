// SPDX-License-Identifier: Apache-2.0
//! Gives a live input more delay while it plays, so that nobody hears it.
//!
//! In a real pause, silence is added at once. Until one comes, the sound runs a little
//! slower. See `engine/network-time.md`.

use super::Adapter;

/// Largest sample that still counts as silence: -70 dB of full scale.
const SILENT: f32 = 0.000_316_227_77;
/// So long every channel must be silent before it is a pause.
const PAUSE_MS: u64 = 500;

/// What to do with one block of an input. It is one decision for all outputs of the input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    GoOn,
    /// Play it slower by this part of its speed: give it to [`Adapter::pull`] as `glide`.
    /// The delay grows by this part of the frames given out.
    Slower(f64),
    /// Put so many frames of silence before this block.
    Insert(usize),
}

/// Watches the sound of one input. It allocates nothing and reads no clock.
pub struct Delay {
    channels: usize,
    pause: u64,
    silent: u64,
}

impl Delay {
    pub fn new(channels: usize, rate: u32) -> Self {
        Self {
            channels,
            pause: u64::from(rate) * PAUSE_MS / 1_000,
            silent: 0,
        }
    }

    /// Call it for every block, also if nothing is missing. `block` is the interleaved sound
    /// of the input itself, before volume and mixing. `missing` is by how many frames the
    /// delay must still grow.
    pub fn next(&mut self, block: &[f32], missing: f64) -> Step {
        debug_assert!(block.len().is_multiple_of(self.channels));
        let frames = block.len() / self.channels;
        let was_silent = self.silent;
        // Anything that is not a number counts as sound.
        let is_loud = |sample: &f32| !matches!(sample.abs(), level if level <= SILENT);
        self.silent = match block.iter().rposition(is_loud) {
            Some(last) => (frames - 1 - last / self.channels) as u64,
            None => was_silent.saturating_add(frames as u64),
        };
        if frames == 0 || !missing.is_finite() || missing <= 0.0 {
            return Step::GoOn;
        }
        if was_silent >= self.pause && missing >= 1.0 {
            return Step::Insert(missing as usize);
        }
        Step::Slower((missing / frames as f64).min(Adapter::MAX_GLIDE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = 480;

    #[test]
    fn only_a_long_and_real_pause_takes_the_whole_delay_at_once() {
        let slower = Step::Slower(Adapter::MAX_GLIDE);
        let silence = [0.000_3_f32; 2 * BLOCK];
        let mut delay = Delay::new(2, 48_000);
        for _ in 0..50 {
            assert_eq!(delay.next(&silence, 48_000.0), slower);
        }
        // 500 ms lie behind this one.
        assert_eq!(delay.next(&silence, 48_000.5), Step::Insert(48_000));
        assert_eq!(delay.next(&silence, 0.0), Step::GoOn);
        // Quiet music is no pause, on one channel alone either.
        for level in [0.000_4, -0.000_4, f32::NAN] {
            let mut quiet = silence;
            quiet[2 * BLOCK - 1] = level;
            // The pause goes on up to the start of this block.
            assert_eq!(delay.next(&quiet, 5.0), Step::Insert(5));
            for _ in 0..50 {
                assert!(matches!(delay.next(&silence, 48_000.0), Step::Slower(_)));
            }
            assert_eq!(delay.next(&silence, 48_000.0), Step::Insert(48_000));
        }
        for _ in 0..500 {
            let mut quiet = silence;
            quiet[7] = 0.000_4;
            delay.next(&quiet, 0.0);
            assert_eq!(delay.next(&quiet, 48_000.0), slower);
        }
    }

    #[test]
    fn the_glide_ends_exactly_and_takes_about_19_minutes_for_a_second() {
        let mut delay = Delay::new(1, 48_000);
        let (mut missing, mut blocks) = (48_000.0, 0);
        loop {
            match delay.next(&[0.5; BLOCK], missing) {
                Step::Slower(part) => missing -= part * BLOCK as f64,
                Step::GoOn => break,
                Step::Insert(_) => panic!("no pause"),
            }
            blocks += 1;
        }
        assert!(missing.abs() < 1e-6, "{missing}");
        assert!((110_000..112_000).contains(&blocks), "{blocks}");
    }
}
