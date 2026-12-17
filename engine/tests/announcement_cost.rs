//! Unpaced CPU-side cost probe, not a render deadline or hardware test.

use cassist_engine::announcement::{Limits, Mixer};
use std::{
    hint::black_box,
    num::{NonZeroU32, NonZeroUsize},
    time::Instant,
};

const BLOCK: usize = 480;
const CHANNELS: usize = 2;
const BLOCKS_PER_CLIP: usize = 64;
const CLIP_FRAMES: usize = BLOCK * BLOCKS_PER_CLIP;
const CLIPS_PER_RUN: usize = 2048;

fn elapsed_ns(mode: usize) -> f64 {
    let base = [0.5; BLOCK * CHANNELS];
    let clip = vec![0.125; CLIP_FRAMES * CHANNELS];
    let mut mixer = Mixer::new(Limits {
        channels: NonZeroUsize::new(CHANNELS).unwrap(),
        max_block_frames: NonZeroUsize::new(BLOCK).unwrap(),
        max_announcements: NonZeroUsize::new(2).unwrap(),
        max_clip_frames: NonZeroUsize::new(CLIP_FRAMES).unwrap(),
        attack_frames: NonZeroU32::new(480).unwrap(),
        release_frames: NonZeroU32::new(1920).unwrap(),
    })
    .unwrap();
    let live = mixer.begin_live(0).unwrap();
    let mut frame = 0;
    let mut output = base;
    let start = Instant::now();
    for _ in 0..CLIPS_PER_RUN {
        if mode == 2 {
            mixer.announce(live, 0.5, black_box(&clip)).unwrap();
            mixer.announce(live, 0.25, black_box(&clip)).unwrap();
        }
        // Leave four blocks for a full release before the next pair.
        for _ in 0..BLOCKS_PER_CLIP + 4 {
            output.copy_from_slice(black_box(&base));
            let end = frame + BLOCK as u64;
            if mode != 0 {
                mixer.mix(live, frame..end, &mut output).unwrap();
            }
            black_box(&output);
            frame = end;
        }
    }
    start.elapsed().as_secs_f64() * 1e9 / (CLIPS_PER_RUN * (BLOCKS_PER_CLIP + 4)) as f64
}

#[test]
#[ignore = "manual release-profile timing"]
fn measure_announcement_cost() {
    let mut runs = [[0.0; 3]; 5];
    for (run, row) in runs.iter_mut().enumerate() {
        for mode in [run % 3, (run + 1) % 3, (run + 2) % 3] {
            row[mode] = elapsed_ns(mode);
        }
    }
    let medians: [f64; 3] = std::array::from_fn(|mode| {
        let mut samples = runs.map(|row| row[mode]);
        samples.sort_by(f64::total_cmp);
        samples[2]
    });
    eprintln!(
        "median ns/block: copy-only {:.1}, mixer idle {:.1}, mixer 2 overlays incl. admission {:.1}",
        medians[0], medians[1], medians[2],
    );
}
