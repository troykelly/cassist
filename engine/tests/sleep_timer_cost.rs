//! Isolated render cost probe; this is not an output deadline test.
use cassist_engine::sleep_timer::{LocalAmbience, SessionId, SleepTimer};
use std::{hint::black_box, time::Instant};

#[test]
#[ignore = "run explicitly with cargo test --release --test sleep_timer_cost -- --ignored --nocapture"]
fn stereo_timer_cost() {
    const FRAMES: usize = 480;
    const BLOCKS: u32 = 20_000;
    const TOTAL: u32 = FRAMES as u32 * BLOCKS;
    let primary = [0.25; 2 * FRAMES];
    let ambience = [-0.125; 2 * FRAMES];
    for mode in ["copy", "idle", "fade", "crossfade"] {
        let mut timings = [0.0; 7];
        for timing in &mut timings {
            let owner = SessionId::new().unwrap();
            let local = LocalAmbience::from_approved_input(owner).unwrap();
            let mut timer = SleepTimer::new(
                owner,
                0,
                TOTAL.try_into().unwrap(),
                2.try_into().unwrap(),
                FRAMES.try_into().unwrap(),
                4.try_into().unwrap(),
            )
            .unwrap();
            let source = (mode == "crossfade").then_some(local);
            if mode == "fade" || source.is_some() {
                timer
                    .schedule(owner, u64::from(TOTAL), TOTAL.try_into().unwrap(), source)
                    .unwrap();
            }
            let mut out = [0.; 2 * FRAMES];
            let now = Instant::now();
            for block in 0..u64::from(BLOCKS) {
                let start = block * FRAMES as u64;
                out.copy_from_slice(black_box(&primary));
                if mode != "copy" {
                    timer
                        .render(
                            start..start + FRAMES as u64,
                            black_box(&mut out),
                            source.map(|id| id.block(start, black_box(&ambience))),
                        )
                        .unwrap();
                }
                black_box(&out);
            }
            *timing = now.elapsed().as_secs_f64() * 1e9 / f64::from(TOTAL);
        }
        timings.sort_by(f64::total_cmp);
        println!(
            "{mode}: {:.3} ns/stereo frame median ({:.3}–{:.3}); timer={} bytes",
            timings[3],
            timings[0],
            timings[6],
            size_of::<SleepTimer>()
        );
    }
}
