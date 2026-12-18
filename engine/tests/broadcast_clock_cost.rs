use cassist_engine::broadcast_clock::{
    BroadcastClock, Config, Domain, Observation, Profile, RtpReference,
};
use std::{hint::black_box, time::Instant};

const PACKETS: usize = 2_000_000;
const START: u64 = (1 << 32) - 480;
const ANCHOR: u64 = 1_000_000_000;
const NOW: u64 = 100_000_000;

fn run(checked: bool) -> f64 {
    let mut clock = BroadcastClock::new(Config {
        sample_rate: 48_000.try_into().unwrap(),
        max_age_ns: 1_000_000_000.try_into().unwrap(),
        min_spacing_ns: NOW.try_into().unwrap(),
        horizon_frames: 48_000.try_into().unwrap(),
        max_error_ns: 100_000.try_into().unwrap(),
        max_rate_error_ppb: 10_000,
    })
    .unwrap();
    let domain = Domain {
        profile: Profile::Aes67Ptp,
        number: 0,
        grandmaster: [1; 8],
        time_base: 1,
    };
    let epoch = clock.arm(domain, 0).unwrap();
    for i in 0..=1 {
        let now = i * NOW;
        clock
            .observe(
                now,
                Observation {
                    epoch,
                    domain,
                    monotonic_ns: now,
                    frame: START + i * 4_800,
                    network_ns: ANCHOR + now,
                    error_ns: 0,
                    locked: true,
                    traceable: true,
                },
            )
            .unwrap();
    }
    let reference = RtpReference {
        epoch,
        frame: START,
        timestamp: START as u32,
    };
    let start = Instant::now();
    for i in 0..PACKETS {
        let frame = black_box(START + (i % 1_000) as u64 * 6);
        if checked {
            let now = black_box(NOW);
            let timestamp = black_box(clock.rtp_timestamp(reference, now, frame).unwrap());
            let network = black_box(clock.network_time(epoch, now, frame).unwrap());
            black_box(clock.rtp_frame(reference, now, timestamp).unwrap());
            black_box(clock.programme_frame(epoch, now, network).unwrap());
        } else {
            let timestamp = black_box(
                reference
                    .timestamp
                    .wrapping_add(frame.wrapping_sub(reference.frame) as u32),
            );
            let network = black_box(
                ANCHOR + (((frame - START) as u128 * 1_000_000_000 + 24_000) / 48_000) as u64,
            );
            black_box(reference.frame.wrapping_add_signed(i64::from(
                timestamp.wrapping_sub(reference.timestamp) as i32,
            )));
            black_box(
                START
                    + (((network - ANCHOR) as u128 * 48_000 + 500_000_000) / 1_000_000_000) as u64,
            );
        }
    }
    start.elapsed().as_secs_f64() * 1e9 / PACKETS as f64
}

#[test]
#[ignore = "informational release-profile microbenchmark"]
fn measure_broadcast_clock() {
    let mut baseline = [0.0; 5];
    let mut qualified = [0.0; 5];
    for i in 0..5 {
        if i % 2 == 0 {
            baseline[i] = run(false);
            qualified[i] = run(true);
        } else {
            qualified[i] = run(true);
            baseline[i] = run(false);
        }
    }
    baseline.sort_by(f64::total_cmp);
    qualified.sort_by(f64::total_cmp);
    println!("{} bytes/clock; baseline {:.1}, qualified {:.1}, delta {:+.1} ns per four mappings (median of five × {PACKETS} iterations)", size_of::<BroadcastClock>(), baseline[2], qualified[2], qualified[2] - baseline[2]);
}
