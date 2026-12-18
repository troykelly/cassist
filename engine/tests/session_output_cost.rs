use cassist_engine::{
    fanout::{self, Fanout, Profile, Read, Scope},
    processing::{Domain, Format, Permission},
    session::{
        output::{OutputLimits, SessionOutput},
        Limits, Session,
    },
    Config, Input,
};
use std::{
    hint::black_box,
    num::{NonZeroU32, NonZeroUsize},
    time::Instant,
};
const BLOCKS: u64 = 16_384;
const FRAMES: usize = 240;
fn n(v: usize) -> NonZeroUsize {
    NonZeroUsize::new(v).unwrap()
}
fn u(v: u32) -> NonZeroU32 {
    NonZeroU32::new(v).unwrap()
}
fn limits(receivers: usize) -> Limits {
    Limits {
        programme: Config {
            sample_rate: u(48_000),
            channels: n(2),
            max_block_frames: n(FRAMES),
            history_blocks: n(8),
            max_receivers: n(receivers),
        },
        max_fade_frames: u(480),
        recovery_frames: u(240),
        max_announcements: n(1),
        max_clip_frames: n(FRAMES),
        attack_frames: u(1),
        release_frames: u(1),
    }
}
fn run(receivers: usize, bound: bool) -> f64 {
    let profile = Profile::l16(&[0, 1]).unwrap();
    let scope = Scope {
        domain: Domain(1),
        permission: Permission(1),
    };
    let samples = [0.5; FRAMES * 2];
    let mut pcm = [0.; FRAMES * 2];
    let elapsed;
    if bound {
        let profiles = vec![profile; receivers];
        let mut output = SessionOutput::new(
            limits(receivers),
            OutputLimits {
                scope,
                history_blocks: n(8),
            },
            0,
            &profiles,
        )
        .unwrap();
        let owner = output.id();
        let epoch = output.select(owner, 0).unwrap();
        let endpoints: Vec<_> = (0..receivers)
            .map(|slot| output.endpoint(slot).unwrap())
            .collect();
        let start = Instant::now();
        for i in 0..BLOCKS {
            let at = i * FRAMES as u64;
            let result = output
                .render(
                    owner,
                    at,
                    Some(Input {
                        epoch,
                        start_frame: at,
                        samples: black_box(&samples),
                    }),
                    [None, None],
                    black_box(&mut pcm),
                )
                .unwrap();
            assert_eq!(result.published.encodes, 1);
            for &endpoint in &endpoints {
                let Read::Block(payload) = output.next(owner, endpoint).unwrap() else {
                    panic!("missing block")
                };
                black_box(payload.bytes);
                output
                    .presented(owner, endpoint, result.rendered.frames.clone())
                    .unwrap();
            }
        }
        elapsed = start.elapsed();
        assert_eq!(
            output.checkpoint().unwrap().confirmed_frames,
            BLOCKS * FRAMES as u64
        );
        output.stop(owner).unwrap();
        assert_eq!(output.subscribers(), 0);
    } else {
        let mut session = Session::new(limits(receivers), 0).unwrap();
        let owner = session.id();
        let cohort = session.arm(owner, n(receivers)).unwrap();
        let epoch = session.select(owner, 0).unwrap();
        let mut fanout = Fanout::new(
            fanout::Config {
                scope,
                format: Format {
                    rate: u(48_000),
                    channels: 2,
                },
                max_frames: FRAMES,
                history_blocks: 8,
                max_subscribers: receivers,
            },
            0,
            &[profile],
        )
        .unwrap();
        let producer = fanout.producer();
        let subscriptions: Vec<_> = (0..receivers)
            .map(|_| fanout.join(scope, profile).unwrap())
            .collect();
        let start = Instant::now();
        for i in 0..BLOCKS {
            let at = i * FRAMES as u64;
            let rendered = session
                .render(
                    owner,
                    Some(Input {
                        epoch,
                        start_frame: at,
                        samples: black_box(&samples),
                    }),
                    [None, None],
                    black_box(&mut pcm),
                )
                .unwrap();
            let stats = fanout.publish(producer, at, &pcm).unwrap();
            assert_eq!(stats.encodes, 1);
            for (slot, &subscription) in subscriptions.iter().enumerate() {
                let Read::Block(payload) = fanout.next(subscription).unwrap() else {
                    panic!("missing block")
                };
                black_box(payload.bytes);
                session
                    .presented(owner, cohort, slot, rendered.frames.clone())
                    .unwrap();
            }
        }
        elapsed = start.elapsed();
        assert_eq!(
            session.checkpoint().unwrap().confirmed_frames,
            BLOCKS * FRAMES as u64
        );
        session.stop(owner).unwrap();
        fanout.cancel();
        assert_eq!(fanout.subscribers(), 0);
    }
    elapsed.as_secs_f64() * 1e9 / BLOCKS as f64
}
#[test]
#[ignore = "synthetic paired elapsed timing; run optimized in isolation"]
fn measure_session_output_overhead() {
    for count in [1, 2, 16] {
        let mut trials = [[0.; 2]; 6];
        for (i, values) in trials.iter_mut().enumerate() {
            values[i % 2] = run(count, i % 2 != 0);
            values[1 - i % 2] = run(count, i % 2 == 0);
        }
        for (name, mode) in [("manual", 0), ("bound", 1)] {
            let mut times = trials.map(|trial| trial[mode]);
            times.sort_by(f64::total_cmp);
            println!(
                "{count} readers {name}: {:.2} ns/block (range {:.2}..{:.2})",
                (times[2] + times[3]) / 2.,
                times[0],
                times[5]
            );
        }
    }
    println!(
        "inline SessionOutput: {} bytes; shared payload capacity: {} bytes",
        std::mem::size_of::<SessionOutput>(),
        8 * FRAMES * 2 * 2
    );
}
