use cassist_engine::rtp::{Aes67Pcm, Encoding, Packetizer, Receiver, RtpStart};
use std::{hint::black_box, time::Instant};

fn run(encoding: Encoding) -> f64 {
    const BLOCKS: u64 = 200_000;
    let format = Aes67Pcm::new(encoding, 98, 48_000, 2, 48).unwrap();
    let mut sender = Packetizer::new(
        format,
        0,
        RtpStart {
            ssrc: 1,
            sequence: 1,
            timestamp: 1,
        },
    );
    let mut receiver = Receiver::new(format, 8, Some(1)).unwrap();
    let input = std::array::from_fn::<_, 96, _>(|i| (i as f32 - 48.0) / 64.0);
    let mut output = [0.; 96];
    let start = Instant::now();
    for frame in (0..BLOCKS * 48).step_by(48) {
        sender
            .push(frame..frame + 48, black_box(&input), |bytes| {
                receiver.insert(black_box(bytes)).unwrap();
            })
            .unwrap();
        receiver.pull(black_box(&mut output)).unwrap();
    }
    let elapsed = start.elapsed();
    assert_eq!(output, input);
    elapsed.as_secs_f64() * 1e9 / BLOCKS as f64
}

#[test]
#[ignore = "informational release-profile cost probe"]
fn measure_aes67_pcm() {
    let count = 5;
    let mut l16 = [0.; 5];
    let mut l24 = [0.; 5];
    for i in 0..count {
        if i % 2 == 0 {
            l16[i] = run(Encoding::L16);
            l24[i] = run(Encoding::L24);
        } else {
            l24[i] = run(Encoding::L24);
            l16[i] = run(Encoding::L16);
        }
    }
    l16.sort_by(f64::total_cmp);
    l24.sort_by(f64::total_cmp);
    println!(
        "L16 {:.1} / L24 {:.1} ns per 48-frame stereo packet round trip (medians)",
        l16[2], l24[2]
    );
}
