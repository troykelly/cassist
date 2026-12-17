// SPDX-License-Identifier: Apache-2.0
use cassist_engine::{file_source::LocalWave, Config, Input, Programme};
use std::{
    env,
    fs::{self, File, OpenOptions},
    hint::black_box,
    io::{BufWriter, Write},
    path::Path,
    time::Instant,
};

const FRAMES: usize = 480;
const CHANNELS: usize = 2;
const SAMPLES: usize = FRAMES * CHANNELS;
const BLOCKS: usize = 4096;
const PASSES: usize = 8;
const RATE: u32 = 48_000;

fn sample(index: usize) -> i16 {
    index.wrapping_mul(173) as i16
}

fn fixture(path: &Path) {
    let data = (BLOCKS * SAMPLES * 2) as u32;
    let mut out = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .unwrap(),
    );
    out.write_all(b"RIFF").unwrap();
    out.write_all(&(36 + data).to_le_bytes()).unwrap();
    out.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x02\0").unwrap();
    out.write_all(&RATE.to_le_bytes()).unwrap();
    out.write_all(&(RATE * 4).to_le_bytes()).unwrap();
    out.write_all(b"\x04\0\x10\0data").unwrap();
    out.write_all(&data.to_le_bytes()).unwrap();
    for index in 0..BLOCKS * SAMPLES {
        out.write_all(&sample(index).to_le_bytes()).unwrap();
    }
    out.flush().unwrap();
}

fn measure(wave: Option<&LocalWave>, decoded: &[f32]) -> f64 {
    let mut p = Programme::new(
        Config {
            sample_rate: RATE.try_into().unwrap(),
            channels: CHANNELS.try_into().unwrap(),
            max_block_frames: FRAMES.try_into().unwrap(),
            history_blocks: 32.try_into().unwrap(),
            max_receivers: 1.try_into().unwrap(),
        },
        0,
    )
    .unwrap();
    let mut scratch = [0.; SAMPLES];
    let mut output = [0.; SAMPLES];
    let mut elapsed = 0.;
    for _ in 0..PASSES {
        let selected = wave.map(|w| w.select(&mut p, 0).unwrap());
        let epoch = selected.is_none().then(|| p.select(0).unwrap());
        let start = Instant::now();
        for block in 0..BLOCKS {
            let frame = (block * FRAMES) as u64;
            let memory = &decoded[block * SAMPLES..(block + 1) * SAMPLES];
            let input = match &selected {
                Some(w) => w.read(frame, &mut scratch).unwrap().unwrap(),
                None => Input {
                    epoch: epoch.unwrap(),
                    start_frame: frame,
                    samples: memory,
                },
            };
            p.render(Some(black_box(input)), black_box(&mut output))
                .unwrap();
        }
        elapsed += start.elapsed().as_secs_f64();
        assert_eq!(output, decoded[decoded.len() - SAMPLES..]);
    }
    assert_eq!(p.head(), (PASSES * BLOCKS * FRAMES) as u64);
    elapsed * 1e9 / (PASSES * BLOCKS) as f64
}

fn main() {
    let tmp = env::current_dir().unwrap();
    let path = tmp.join("synthetic-ingest.wav");
    fixture(&path);
    // Linux keeps the descriptor live across unlink; nothing reopens this path.
    let file = File::open(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let wave = LocalWave::from_authorized_file(file).unwrap();
    let decoded: Vec<_> = (0..BLOCKS * SAMPLES)
        .map(|i| f32::from(sample(i)) * (1.0 / 32768.))
        .collect();
    // Untimed verification and warmup, using the exact samples used by timing runs.
    let mut p = Programme::new(
        Config {
            sample_rate: RATE.try_into().unwrap(),
            channels: CHANNELS.try_into().unwrap(),
            max_block_frames: FRAMES.try_into().unwrap(),
            history_blocks: 32.try_into().unwrap(),
            max_receivers: 1.try_into().unwrap(),
        },
        0,
    )
    .unwrap();
    let chosen = wave.select(&mut p, 0).unwrap();
    let mut scratch = [0.; SAMPLES];
    for (block, expected) in decoded.chunks_exact(SAMPLES).enumerate() {
        assert_eq!(
            chosen
                .read((block * FRAMES) as u64, &mut scratch)
                .unwrap()
                .unwrap()
                .samples,
            expected
        );
    }
    assert!(chosen.read(wave.frames(), &mut scratch).unwrap().is_none());
    let fd_count = || fs::read_dir("/proc/self/fd").unwrap().count();
    let with_wave = fd_count();
    println!("{BLOCKS} blocks × {PASSES} passes, {FRAMES} frames, {CHANNELS} channels, {RATE} Hz");
    for i in 0..5 {
        let (baseline, feature) = if i % 2 == 0 {
            (measure(None, &decoded), measure(Some(&wave), &decoded))
        } else {
            let feature = measure(Some(&wave), &decoded);
            (measure(None, &decoded), feature)
        };
        println!(
            "file pair {}: {baseline:.1} decoded-memory, {feature:.1} WAVE ns/block",
            i + 1
        );
    }
    drop(wave);
    assert_eq!(fd_count() + 1, with_wave);
    println!("synthetic sample equality, exact EOF and descriptor teardown: passed");
}
