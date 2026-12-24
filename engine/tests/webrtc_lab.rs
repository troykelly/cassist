// SPDX-License-Identifier: Apache-2.0
//! The engine's side of `tools/webrtc-lab`: both endpoints on given ports, with made up
//! sound. It does nothing unless that asks for it.
#![cfg(target_os = "linux")]

use cassist_engine::io::{
    Block, Clock, Coding, Format, Input, Line, RawTime, Read, Registry, Samples, SamplesMut, State,
};
use serde_json::json;
use std::{
    env, fs,
    io::Write,
    num::{NonZeroU16, NonZeroU32},
    thread::sleep,
    time::Duration,
};

const BLOCK: usize = 240;

fn now_ns() -> u64 {
    RawTime::now().ns()
}

/// 440 Hz on the left and 1000 Hz on the right, so that swapped or mixed channels show.
fn tone(first: u64) -> [f32; BLOCK * 2] {
    std::array::from_fn(|index| {
        let time = (first + index as u64 / 2) as f64 / 48_000.0;
        let pitch = if index % 2 == 0 { 440.0 } else { 1_000.0 };
        ((time * pitch * std::f64::consts::TAU).sin() * 0.25) as f32
    })
}

/// Every second a rising tone of 20 ms, 500 to 8000 Hz, which is found again by its shape.
fn chirp(first: u64) -> [f32; BLOCK * 2] {
    std::array::from_fn(|index| {
        let frame = (first + index as u64 / 2) % 48_000;
        if frame >= 960 {
            return 0.0;
        }
        let time = frame as f64 / 48_000.0;
        let turns = 500.0 * time + 7_500.0 / 0.02 * time * time / 2.0;
        let edge = (std::f64::consts::PI * frame as f64 / 960.0).sin();
        ((turns * std::f64::consts::TAU).sin() * edge * 0.5) as f32
    })
}

fn drain(input: &mut dyn Input, sound: &mut Vec<u8>, notes: &mut Vec<serde_json::Value>) {
    let mut buffer = [0.0; 1_920];
    loop {
        match input.read(SamplesMut::Pcm(&mut buffer)) {
            Read::Frames {
                epoch,
                first,
                frames,
                at,
            } => {
                for sample in &buffer[..frames * 2] {
                    sound.extend(sample.to_le_bytes());
                }
                notes.push(json!({
                    "epoch": epoch.0, "first": first, "frames": frames, "read_ns": now_ns(),
                    "at_ns": at.map(|at| at.at.ns()), "error_ns": at.map(|at| at.error_ns),
                }));
            }
            Read::Lost {
                epoch,
                first,
                frames,
            } => notes.push(json!({"epoch": epoch.0, "first": first, "lost": frames})),
            _ => return,
        }
    }
}

#[test]
#[ignore = "waits for tools/webrtc-lab"]
fn serves_the_lab() {
    let need = |name: &str| env::var(name).unwrap_or_else(|_| panic!("{name} is missing"));
    let folder = need("WEBRTC_LAB_FOLDER");
    let seconds: u64 = need("WEBRTC_LAB_SECONDS").parse().unwrap();
    let settings = |port: &str| {
        json!({
            "listen": need("WEBRTC_LAB_LISTEN"),
            "port": need(port).parse::<u16>().unwrap(),
            "token": need("WEBRTC_LAB_TOKEN"),
        })
    };
    let registry = Registry::new();
    let mut input = registry
        .open_input("webrtc", &settings("WEBRTC_LAB_WHIP"))
        .unwrap();
    let format = Format {
        coding: Coding::Pcm,
        rate: NonZeroU32::new(48_000).unwrap(),
        channels: NonZeroU16::new(2).unwrap(),
    };
    let mut output = registry
        .open_output("webrtc", &settings("WEBRTC_LAB_WHEP"), format)
        .unwrap();
    let has_chirps = env::var("WEBRTC_LAB_CHIRPS").is_ok();
    fs::write(format!("{folder}/ready"), "").unwrap();

    let start = now_ns() + output.stream.lead_ns();
    let (mut sound, mut notes, mut most) = (Vec::new(), Vec::new(), 0);
    let (mut refused, mut states, mut ran) = (0, Vec::new(), false);
    for index in 0..seconds * 200 {
        let due_ns = start + index * 5_000_000;
        let first = index * BLOCK as u64;
        let wait = due_ns.saturating_sub(output.stream.lead_ns() + now_ns());
        sleep(Duration::from_nanos(wait));
        // As the core does it: nothing while nobody listens, and then a new line.
        let runs = output.control.state() == State::Running;
        if runs && !ran {
            let line = Line {
                format,
                clock: Clock::Engine,
                first,
                due: RawTime::from_ns(due_ns),
                reference_ns: None,
                bus: None,
            };
            if has_chirps {
                let line = json!({"first": first, "due_ns": due_ns});
                fs::write(format!("{folder}/line.new"), line.to_string()).unwrap();
                fs::rename(format!("{folder}/line.new"), format!("{folder}/line.json")).unwrap();
            }
            assert!(output.stream.begin(line));
        }
        ran = runs;
        if runs {
            let given = output.stream.write(Block {
                first,
                due: RawTime::from_ns(due_ns),
                samples: Samples::Pcm(&if has_chirps {
                    chirp(first)
                } else {
                    tone(first)
                }),
            });
            refused += usize::from(!given);
        }
        drain(&mut *input.stream, &mut sound, &mut notes);
        for state in [input.control.state(), output.control.state()] {
            let state = format!("{state:?}");
            if !states.contains(&state) {
                states.push(state);
            }
        }
        let mut now = 0;
        output.control.listeners(&mut |_| now += 1);
        most = most.max(now);
        if fs::exists(format!("{folder}/stop")).unwrap() {
            break;
        }
    }
    assert!(!matches!(input.control.state(), State::Ended(_)));
    fs::write(format!("{folder}/received.f32"), sound).unwrap();
    let mut file = fs::File::create(format!("{folder}/engine.json")).unwrap();
    let report = json!({"reads": notes, "most_listeners": most, "refused_blocks": refused, "states": states});
    file.write_all(report.to_string().as_bytes()).unwrap();
}
