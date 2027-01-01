//! Unpaced CPU-side synthetic packing and subscription cost. No transport.
use cassist_engine::{
    fanout::{Config, Fanout, Profile, Read, Scope},
    processing::{Domain, Format, Permission},
};
use std::{hint::black_box, time::Instant};

const BLOCK: usize = 480;
const BLOCKS: usize = 20_000;
const CHANNELS: usize = 4;
const SCOPE: Scope = Scope {
    domain: Domain(0),
    permission: Permission(0),
};
const MODES: [(usize, bool); 5] = [(1, false), (2, false), (16, false), (2, true), (16, true)];

#[test]
fn preflight_matches_fixed_and_right_sized_rings_for_the_same_readers() {
    let profiles: [Profile; 16] =
        std::array::from_fn(|i| Profile::l16(&[(i / 4) as u8, (i % 4) as u8]).unwrap());
    let pcm = [0.25; BLOCK * CHANNELS];
    for (sinks, distinct) in MODES {
        let active = if distinct { sinks } else { 1 };
        // Compare the timed probe's fixed roster with only the slots and maps in use.
        for (slots, maps) in [(16, 16), (sinks, active)] {
            let config = Config {
                scope: SCOPE,
                format: Format {
                    channels: CHANNELS as u8,
                    rate: 48_000.try_into().unwrap(),
                },
                max_frames: BLOCK,
                history_blocks: 8,
                max_subscribers: slots,
            };
            let configured = &profiles[..maps];
            let cost = Fanout::preflight(&config, configured).unwrap();
            let mut f = Fanout::new(config, 0, configured).unwrap();
            let subscriptions: Vec<_> = (0..sinks)
                .map(|i| {
                    f.join(SCOPE, configured[if distinct { i } else { 0 }])
                        .unwrap()
                })
                .collect();
            assert_eq!(f.subscribers(), sinks);
            assert_eq!(cost.reader_slots_per_publish, slots);
            assert_eq!(cost.retained_pcm_bytes, 8 * BLOCK * 4 * maps);
            assert_eq!(f.payload_capacity_bytes(), cost.retained_pcm_bytes);

            let stats = f.publish(f.producer(), 0, &pcm).unwrap();
            assert_eq!(stats.dropped_subscribers, 0);
            assert_eq!(stats.encodes, active);
            assert_eq!(stats.encoded_bytes, BLOCK * 4 * active);
            for sub in subscriptions {
                let Read::Block(payload) = f.next(sub).unwrap() else {
                    panic!("missing reader block")
                };
                assert_eq!(payload.bytes.len(), BLOCK * 4);
            }
        }
    }
}

fn run(sinks: usize, distinct: bool) -> f64 {
    // Same 16 profiles configured for every mode; distinct encodes use
    // different two-channel maps of the same four-channel synthetic signal.
    let profiles: [Profile; 16] =
        std::array::from_fn(|i| Profile::l16(&[(i / 4) as u8, (i % 4) as u8]).unwrap());
    let mut f = Fanout::new(
        Config {
            scope: SCOPE,
            format: Format {
                channels: CHANNELS as u8,
                rate: 48_000.try_into().unwrap(),
            },
            max_frames: BLOCK,
            history_blocks: 8,
            max_subscribers: 16,
        },
        0,
        &profiles,
    )
    .unwrap();
    let subscriptions: Vec<_> = (0..sinks)
        .map(|i| {
            f.join(SCOPE, profiles[if distinct { i } else { 0 }])
                .unwrap()
        })
        .collect();
    let pcm: [f32; BLOCK * CHANNELS] = std::array::from_fn(|i| (i as f32 % 17.0 - 8.0) / 8.0);
    let producer = f.producer();
    let start = Instant::now();
    let mut encodes = 0;
    let mut encoded = 0;
    let mut read = 0;
    let mut depth = 0;
    for i in 0..BLOCKS {
        let stats = f
            .publish(producer, (i * BLOCK) as u64, black_box(&pcm))
            .unwrap();
        assert_eq!(stats.dropped_subscribers, 0);
        encodes += stats.encodes;
        encoded += stats.encoded_bytes;
        depth = depth.max(stats.max_queue_blocks);
        for &sub in &subscriptions {
            match f.next(sub).unwrap() {
                Read::Block(payload) => read += black_box(payload.bytes).len(),
                other => panic!("unexpected read {other:?}"),
            }
        }
    }
    let ns = start.elapsed().as_secs_f64() * 1e9 / BLOCKS as f64;
    let unique = if distinct { sinks } else { 1 };
    assert_eq!(encodes, BLOCKS * unique);
    assert_eq!(encoded, BLOCKS * BLOCK * unique * 4);
    assert_eq!(read, BLOCKS * BLOCK * sinks * 4);
    assert_eq!(depth, 1);
    eprintln!("sinks={sinks} profiles={unique} encodes={encodes} packed_bytes={encoded} read_bytes={read} depth={depth} payload_capacity={} ns/block={ns:.1}", f.payload_capacity_bytes());
    ns
}

#[test]
#[ignore = "manual release-profile cost comparison"]
fn measure_fanout_cost() {
    let mut timings = [[0.0; MODES.len()]; 5];
    for (rep, row) in timings.iter_mut().enumerate() {
        for offset in 0..MODES.len() {
            let index = (rep + offset) % MODES.len();
            let (sinks, distinct) = MODES[index];
            row[index] = run(sinks, distinct);
        }
    }
    for (index, (sinks, distinct)) in MODES.iter().enumerate() {
        let mut samples = timings.map(|row| row[index]);
        samples.sort_by(f64::total_cmp);
        let unique = if *distinct { *sinks } else { 1 };
        eprintln!(
            "median sinks={sinks} profiles={unique} ns/block={:.1} ns/frame={:.2}",
            samples[2],
            samples[2] / BLOCK as f64
        );
    }
}
