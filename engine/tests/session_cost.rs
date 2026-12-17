use cassist_engine::{
    session::{Limits, Session},
    sleep_timer::LocalAmbience,
    Config, Input, Programme,
};
use std::{
    hint::black_box,
    num::{NonZeroU32, NonZeroUsize},
    time::Instant,
};

const FRAMES: usize = 480;
const BLOCKS: u64 = 32_768;
const ROUND: u64 = 256;

fn n(x: usize) -> NonZeroUsize {
    NonZeroUsize::new(x).unwrap()
}
fn u(x: u32) -> NonZeroU32 {
    NonZeroU32::new(x).unwrap()
}
fn config() -> Config {
    Config {
        sample_rate: u(48_000),
        channels: n(2),
        max_block_frames: n(FRAMES),
        history_blocks: n(32),
        max_receivers: n(2),
    }
}

fn run(mode: usize) -> f64 {
    let pcm = [0.5; FRAMES * 2];
    let bed = [0.25; FRAMES * 2];
    let speech = [0.125; FRAMES * 2];
    let mut out = [0.; FRAMES * 2];
    let elapsed;
    if mode == 0 {
        let mut p = Programme::new(config(), 0).unwrap();
        let cohort = p.arm(n(2)).unwrap();
        let epoch = p.select(0).unwrap();
        let start = Instant::now();
        for block in 0..BLOCKS {
            let range = p
                .render(
                    Some(Input {
                        epoch,
                        start_frame: block * FRAMES as u64,
                        samples: black_box(&pcm),
                    }),
                    black_box(&mut out),
                )
                .unwrap();
            for slot in 0..2 {
                p.presented(cohort, slot, range.clone()).unwrap();
            }
        }
        elapsed = start.elapsed();
        assert_eq!(
            p.checkpoint().unwrap().confirmed_frames,
            BLOCKS * FRAMES as u64
        );
        assert_eq!(out[0], 0.5);
    } else {
        let mut s = Session::new(
            Limits {
                programme: config(),
                max_fade_frames: u(128 * FRAMES as u32),
                recovery_frames: u(2 * FRAMES as u32),
                max_announcements: n(2),
                max_clip_frames: n(FRAMES),
                attack_frames: u(240),
                release_frames: u(480),
            },
            0,
        )
        .unwrap();
        let owner = s.id();
        let cohort = s.arm(owner, n(2)).unwrap();
        let epoch = s.select(owner, 0).unwrap();
        let ambience = LocalAmbience::from_approved_input(owner).unwrap();
        let mut primary = 0;
        let mut timer = None;
        let start = Instant::now();
        for block in 0..BLOCKS {
            let programme_frame = block * FRAMES as u64;
            if mode == 2 {
                match block % ROUND {
                    0 => {
                        timer = Some(
                            s.schedule(
                                owner,
                                programme_frame + FRAMES as u64 * 128,
                                u(FRAMES as u32 * 128),
                                Some(ambience),
                            )
                            .unwrap(),
                        )
                    }
                    160 => s.cancel_timer(owner, timer.take().unwrap()).unwrap(),
                    _ => (),
                }
                if block % 16 == 0 {
                    s.announce(owner, 0.5, black_box(&speech)).unwrap();
                }
            }
            let rendered = s
                .render(
                    owner,
                    Some(Input {
                        epoch,
                        start_frame: primary,
                        samples: black_box(&pcm),
                    }),
                    [
                        (mode == 2).then(|| ambience.block(programme_frame, black_box(&bed))),
                        None,
                    ],
                    black_box(&mut out),
                )
                .unwrap();
            primary += rendered.primary_frames;
            for slot in 0..2 {
                s.presented(owner, cohort, slot, rendered.frames.clone())
                    .unwrap();
            }
        }
        elapsed = start.elapsed();
        let expected = if mode == 2 {
            (BLOCKS - BLOCKS / ROUND * 32) * FRAMES as u64
        } else {
            BLOCKS * FRAMES as u64
        };
        assert_eq!(primary, expected);
        assert_eq!(
            s.checkpoint().unwrap().confirmed_frames,
            expected - if mode == 2 { BLOCKS / ROUND } else { 0 }
        );
        assert_eq!(out[0], 0.5);
    }
    black_box(out);
    elapsed.as_secs_f64() * 1e9 / BLOCKS as f64
}

#[test]
#[ignore = "manual synthetic elapsed-cost probe; run in release mode"]
fn measure_session_render_and_confirmation() {
    let labels = ["programme", "idle session", "active session"];
    let mut trials = [[0.; 3]; 6];
    for (trial, values) in trials.iter_mut().enumerate() {
        for step in 0..3 {
            let mode = (trial + step) % 3;
            values[mode] = run(mode);
        }
    }
    let mut runs = std::array::from_fn::<_, 3, _>(|mode| trials.map(|values| values[mode]));
    for (label, values) in labels.into_iter().zip(&mut runs) {
        values.sort_by(f64::total_cmp);
        println!(
            "{label}: {:.2} ns/block (range {:.2}..{:.2})",
            (values[2] + values[3]) / 2.,
            values[0],
            values[5]
        );
    }
    println!(
        "inline Programme/Session: {}/{} bytes; retained clip capacity: {} bytes",
        std::mem::size_of::<Programme>(),
        std::mem::size_of::<Session>(),
        2 * FRAMES * 2 * 4
    );
}
