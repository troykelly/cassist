use cassist_engine::{Config, Input, Programme};
use std::{hint::black_box, time::Instant};

const BLOCKS: u64 = 1_000_000;
const FRAMES: usize = 480;
const CHANNELS: usize = 2;
const HISTORY: usize = 32;

// Compare the same PCM copy and presentation-loop workload, with tracking
// disabled/enabled. Excludes startup allocation and does not pace in real time.
fn run(sinks: usize, tracking: bool) -> f64 {
    let mut programme = Programme::new(
        Config {
            sample_rate: 48_000.try_into().unwrap(),
            channels: CHANNELS.try_into().unwrap(),
            max_block_frames: FRAMES.try_into().unwrap(),
            history_blocks: HISTORY.try_into().unwrap(),
            max_receivers: sinks.try_into().unwrap(),
        },
        0,
    )
    .unwrap();
    let epoch = programme.select(0).unwrap();
    let cohort = tracking.then(|| programme.arm(sinks.try_into().unwrap()).unwrap());
    let mut output = [0.; FRAMES * CHANNELS];
    let input = [0.25; FRAMES * CHANNELS];
    let start = Instant::now();
    for block in 0..BLOCKS {
        let source_frame = block * FRAMES as u64;
        let frames = programme
            .render(
                Some(Input {
                    epoch,
                    start_frame: source_frame,
                    samples: black_box(&input),
                }),
                black_box(&mut output),
            )
            .unwrap();
        for sink in 0..sinks {
            let report = black_box((sink, frames.clone()));
            if let Some(cohort) = cohort {
                programme.presented(cohort, report.0, report.1).unwrap();
            }
        }
    }
    let duration = start.elapsed();
    if tracking {
        assert_eq!(
            programme.checkpoint().unwrap().confirmed_frames,
            BLOCKS * FRAMES as u64
        );
    }
    duration.as_secs_f64() * 1e9 / BLOCKS as f64
}

fn main() {
    println!(
        "{BLOCKS} blocks, {FRAMES} frames/block, {CHANNELS} channels, {HISTORY} history blocks"
    );
    for sinks in [1, 2, 16] {
        let mut baseline = [0.0; 5];
        let mut tracking = [0.0; 5];
        for i in 0..5 {
            if i % 2 == 0 {
                baseline[i] = run(sinks, false);
                tracking[i] = run(sinks, true);
            } else {
                tracking[i] = run(sinks, true);
                baseline[i] = run(sinks, false);
            }
        }
        baseline.sort_by(f64::total_cmp);
        tracking.sort_by(f64::total_cmp);
        println!(
            "{sinks:>2} sinks: {:6.1} baseline, {:6.1} tracking, {:+6.1} delta ns/block (medians)",
            baseline[2],
            tracking[2],
            tracking[2] - baseline[2]
        );
    }
}
