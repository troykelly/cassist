// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::{io, rtp::Packet};
use serde_json::json;

const BASE: u64 = 100_000_000;
fn config(port: u16) -> serde_json::Value {
    json!({"destination":format!("239.255.255.98:{port}"),"interface":"127.0.0.1", "source_port":40004,"ttl":0,"loopback":true,"delay_ms":20})
}
fn line(first: u64, due: u64) -> Line {
    Line {
        first,
        due: RawTime::from_ns(due),
        format: FORMAT,
        clock: Clock::Engine,
        reference_ns: None,
        bus: None,
    }
}
fn block(first: u64, due: u64, samples: &[f32]) -> Block<'_> {
    Block {
        first,
        due: RawTime::from_ns(due),
        samples: Samples::Pcm(samples),
    }
}
fn rig() -> (Stream, Arc<Status>, Emptier<Entry>, Worker) {
    let (settings, _) = Settings::parse(&config(5004)).unwrap();
    let (out, state, read) = halves(settings);
    let worker = Worker::new(
        RtpStart {
            ssrc: 7,
            sequence: u16::MAX,
            timestamp: u32::MAX - 15,
        },
        settings.delay(),
    );
    (out, state, read, worker)
}
fn poll(worker: &mut Worker, state: &Status, now: u64) -> Vec<u8> {
    let mut wire = Vec::new();
    worker
        .tick(now, state, |bytes| {
            assert!(wire.is_empty());
            wire.extend_from_slice(bytes);
            Ok(())
        })
        .unwrap();
    wire
}
fn samples(bytes: &[u8]) -> Vec<i16> {
    Packet::parse(bytes)
        .unwrap()
        .payload
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_be_bytes([b[0], b[1]]))
        .collect()
}

#[test]
fn rejects_settings_and_aes3_before_opening_a_socket() {
    let registry = io::Registry::new();
    assert!(registry.outputs().any(|kind| kind == "rtp"));
    let value = config(5004);
    let bad = Format {
        coding: Coding::Aes3,
        ..FORMAT
    };
    assert!(registry.open_output("rtp", &value, bad).is_err());
    for (key, bad) in [
        ("destination", json!("224.0.0.1:99")),
        ("interface", json!("0.0.0.0")),
        ("source_port", json!(0)),
        ("ttl", json!(2)),
        ("delay_ms", json!(0)),
        ("extra", json!(true)),
    ] {
        let mut invalid = value.clone();
        invalid[key] = bad;
        assert!(Settings::parse(&invalid).is_err(), "{key}");
    }
}

#[test]
fn refuses_unrepresentable_lines_and_blocks() {
    let (mut out, _, _, _) = rig();
    assert_eq!(out.clock(), Some(Clock::Engine));
    assert_eq!(out.lead_ns(), 30_000_000);
    assert!(!out.write(block(0, BASE, &[0.; 2])));
    assert!(!out.begin(line(u64::MAX, BASE)));
    assert!(!out.begin(line(0, u64::MAX)));
    assert!(!out.begin(line(0, 0)));
    assert!(out.begin(line(0, BASE)));
    assert!(!out.write(block(u64::MAX, BASE, &[0.; 2])));
    assert!(!out.write(block(0, u64::MAX, &[0.; 2])));
    assert!(!out.write(block(0, BASE, &[0.; 3])));
    assert!(out.write(block(0, BASE, &[0.; 2])));
}

#[test]
fn earlier_replacement_preserves_prefix_and_advances_the_suffix() {
    let (mut out, state, mut read, mut worker) = rig();
    assert!(out.begin(line(0, BASE)));
    assert!(out.write(block(0, BASE, &[0.25; 480])));
    assert!(out.begin(line(120, BASE + 2_000_000)));
    assert!(out.write(block(120, BASE + 2_000_000, &[-0.5; 288])));
    worker.drain(&mut read).unwrap();
    assert!(poll(&mut worker, &state, 80_000_000).is_empty());
    worker.drain(&mut read).unwrap();
    let wire = poll(&mut worker, &state, 80_000_000);
    let decoded = samples(&wire);
    assert_eq!(&decoded[..192], &[8192; 192]);
    assert_eq!(&decoded[192..], &[-16384; 288]);
    assert!(poll(&mut worker, &state, 84_999_999).is_empty());
    let second = poll(&mut worker, &state, 85_000_000);
    let second = Packet::parse(&second).unwrap();
    assert_eq!(
        (second.ssrc, second.sequence, second.timestamp),
        (7, 0, 224)
    );
    assert!(second.payload.iter().all(|&byte| byte == 0));
}

#[test]
fn earlier_start_before_commit_preserves_all_replacement_pcm() {
    let (mut out, state, mut read, mut worker) = rig();
    let planned = BASE + 1_000_000_000;
    assert!(out.begin(line(0, planned)));
    assert!(out.write(block(0, planned, &[0.25; 480])));
    worker.drain(&mut read).unwrap();
    assert!(poll(&mut worker, &state, BASE / 2).is_empty());
    assert!(out.begin(line(240, BASE)));
    assert!(out.write(block(240, BASE, &[-0.5; 480])));
    assert!(poll(&mut worker, &state, planned + PERIOD).is_empty());
    worker.drain(&mut read).unwrap();
    let wire = poll(&mut worker, &state, BASE - state.settings.delay());
    assert_eq!(Packet::parse(&wire).unwrap().sequence, u16::MAX);
    assert_eq!(samples(&wire), [-16384; 480]);
    assert_eq!(state.stale_frames.load(Ordering::Relaxed), 0);
    assert_eq!(state.skipped_packets.load(Ordering::Relaxed), 0);
}

#[test]
fn earlier_line_during_admitted_send_cannot_reanchor() {
    let (mut out, state, mut read, mut worker) = rig();
    let planned = BASE + 1_000_000_000;
    assert!(out.begin(line(0, planned)));
    worker.drain(&mut read).unwrap();
    let at = planned - state.settings.delay();
    worker
        .tick(at, &state, |_| {
            assert!(out.begin(line(240, BASE)));
            Ok(())
        })
        .unwrap();
    worker.drain(&mut read).unwrap();
    let wire = poll(&mut worker, &state, at + PERIOD);
    assert_eq!(Packet::parse(&wire).unwrap().sequence, 0);
}

#[test]
fn contiguous_reline_preserves_coordinate_during_small_due_correction() {
    let (mut out, state, mut read, mut worker) = rig();
    assert!(out.begin(line(0, BASE)));
    assert!(out.write(block(0, BASE, &[0.25; 480])));
    let due = BASE + PERIOD + 100_000;
    assert!(out.begin(line(240, due)));
    assert!(out.write(block(240, due, &[-0.5; 480])));
    worker.drain(&mut read).unwrap();
    worker.drain(&mut read).unwrap();
    let at = BASE - state.settings.delay();
    assert_eq!(samples(&poll(&mut worker, &state, at)), [8192; 480]);
    assert_eq!(
        samples(&poll(&mut worker, &state, at + PERIOD + 10_000)),
        [-16384; 480]
    );
}

#[test]
fn pause_keeps_sending_silence_then_resumes_at_the_new_due() {
    let (mut out, state, mut read, mut worker) = rig();
    assert!(out.begin(line(0, BASE)));
    assert!(out.write(block(0, BASE, &[0.25; 480])));
    worker.drain(&mut read).unwrap();
    for k in 0..=200u64 {
        let bytes = poll(
            &mut worker,
            &state,
            BASE - state.settings.delay() + k * PERIOD,
        );
        let packet = Packet::parse(&bytes).unwrap();
        assert_eq!(packet.sequence, u16::MAX.wrapping_add(k as u16));
        assert_eq!(
            packet.timestamp,
            (u32::MAX - 15).wrapping_add(k as u32 * 240)
        );
        assert_eq!(samples(&bytes), [if k == 0 { 8192 } else { 0 }; 480]);
    }
    let due = BASE + 201 * PERIOD;
    assert!(out.begin(line(240, due)));
    assert!(out.write(block(240, due, &[-0.5; 480])));
    worker.drain(&mut read).unwrap();
    assert_eq!(
        samples(&poll(&mut worker, &state, due - state.settings.delay())),
        [-16384; 480]
    );
    assert_eq!(state.stale_frames.load(Ordering::Relaxed), 0);
}

#[test]
fn seek_by_frame_count_does_not_change_continuous_audio() {
    let (mut out, state, mut read, mut worker) = rig();
    assert!(out.begin(line(0, BASE)));
    assert!(out.write(block(0, BASE, &[0.25; 960])));
    assert!(out.begin(line(4800, BASE + PERIOD)));
    assert!(out.write(block(4800, BASE + PERIOD, &[-0.5; 480])));
    worker.drain(&mut read).unwrap();
    worker.drain(&mut read).unwrap();
    assert_eq!(samples(&poll(&mut worker, &state, 80_000_000)), [8192; 480]);
    assert_eq!(
        samples(&poll(&mut worker, &state, 85_000_000)),
        [-16384; 480]
    );
}

#[test]
fn gradual_clock_and_owner_glides_do_not_accumulate_phase_error() {
    // Two minutes in each direction, far beyond the ring and transport lead.
    // Split packets across blocks to expose cumulative integer rounding.
    for ppm in [-950i64, -900, -50, 50, 900, 950] {
        let (mut out, state, mut read, mut worker) = rig();
        assert!(out.begin(line(0, BASE)));
        let due = |frame: u64| {
            BASE + (i128::from(frame) * i128::from(1_000_000 + ppm) * 1000 / i128::from(RATE))
                as u64
        };
        for k in 0..24_000u64 {
            let first = k * 240;
            assert!(out.write(block(first, due(first), &[0.25; 226])));
            assert!(out.write(block(first + 113, due(first + 113), &[-0.5; 254])));
            worker.drain(&mut read).unwrap();
            let at = due(first) - state.settings.delay();
            let mut seen = false;
            worker
                .tick(at - 1, &state, |_| panic!("early at {k}"))
                .unwrap();
            worker
                .tick(at, &state, |bytes| {
                    let packet = Packet::parse(bytes).unwrap();
                    assert_eq!(packet.sequence, u16::MAX.wrapping_add(k as u16));
                    assert!(packet.payload[..452]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .all(|x| *x == [32, 0]));
                    assert!(packet.payload[452..]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .all(|x| *x == [192, 0]));
                    seen = true;
                    Ok(())
                })
                .unwrap();
            assert!(seen, "{ppm} ppm at {k}");
        }
        assert_eq!(state.silence_frames.load(Ordering::Relaxed), 0);
        assert_eq!(state.skipped_packets.load(Ordering::Relaxed), 0);
        assert_eq!(state.stale_frames.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn full_queue_refuses_whole_blocks_and_retries_begin() {
    let (mut out, state, mut read, mut worker) = rig();
    assert!(out.begin(line(0, BASE)));
    for i in 0..SLOTS - 1 {
        assert!(out.write(block(
            i as u64,
            BASE + frame_ns(i as u64).unwrap(),
            &[0.25, -0.5]
        )));
    }
    assert!(!out.write(block(7, BASE, &[0.5; 4])));
    assert_eq!(state.refused_frames.load(Ordering::Relaxed), 2);
    assert!(!out.begin(line(9, BASE + 187_500)));
    assert!(!out.write(block(9, BASE, &[0.25, -0.5])));
    worker.drain(&mut read).unwrap();
    assert!(out.begin(line(9, BASE + 187_500)));
    assert!(!out.write(block(9, BASE, &[0.25; 3])));
    assert!(out.write(block(9, BASE + 187_500, &[0.25, -0.5])));
    worker.drain(&mut read).unwrap();
    let pcm = samples(&poll(&mut worker, &state, 80_000_000));
    assert_eq!(&pcm[14..18], &[0; 4]);
    assert_eq!(&pcm[18..20], &[8192, -16384]);
}

#[test]
fn jitter_recovers_useful_packets_and_counts_stale_input() {
    let (mut out, state, mut read, mut worker) = rig();
    assert!(out.begin(line(0, BASE)));
    assert!(out.write(block(0, BASE, &[0.25; 480])));
    worker.drain(&mut read).unwrap();
    let late = BASE - state.settings.delay() + PERIOD + 1;
    assert_eq!(samples(&poll(&mut worker, &state, late)), [8192; 480]);
    assert!(poll(&mut worker, &state, late + PERIOD / 2 - 1).is_empty());
    assert!(!poll(&mut worker, &state, late + PERIOD / 2).is_empty());
    assert!(out.write(block(240, BASE + PERIOD, &[0.5; 480])));
    worker.drain(&mut read).unwrap();
    assert!(!poll(&mut worker, &state, late + PERIOD).is_empty());
    assert_eq!(state.stale_frames.load(Ordering::Relaxed), 240);
    assert_eq!(state.skipped_packets.load(Ordering::Relaxed), 0);
}

#[test]
fn playout_expiry_includes_the_latest_phase_observation() {
    let (mut out, state, mut read, mut worker) = rig();
    assert!(out.begin(line(0, BASE)));
    assert!(out.write(block(240, BASE + PERIOD + 4_500, &[0.25; 480])));
    worker.drain(&mut read).unwrap();
    let wire = poll(&mut worker, &state, BASE + PERIOD + 4_500);
    assert_eq!(samples(&wire), [8192; 480]);
    assert_eq!(state.skipped_packets.load(Ordering::Relaxed), 1);
}

#[test]
fn skip_and_failed_send_consume_wire_positions_without_retries() {
    let (mut out, state, mut read, mut worker) = rig();
    assert!(out.begin(line(0, BASE)));
    worker.drain(&mut read).unwrap();
    worker
        .tick(119_000_000, &state, |wire| {
            let p = Packet::parse(wire).unwrap();
            assert_eq!((p.sequence, p.timestamp), (3, 944));
            Err(std::io::ErrorKind::WouldBlock.into())
        })
        .unwrap();
    assert_eq!(state.skipped_packets.load(Ordering::Relaxed), 4);
    assert_eq!(state.send_errors.load(Ordering::Relaxed), 1);
    assert_eq!(state.skipped_frames.load(Ordering::Relaxed), 960);
    assert!(poll(&mut worker, &state, 119_000_000).is_empty());
    let next = poll(&mut worker, &state, 121_500_000);
    assert_eq!(Packet::parse(&next).unwrap().sequence, 4);
}

#[test]
#[ignore = "requires a verified isolated loopback-only Linux network namespace"]
fn registry_output_on_isolated_loopback() {
    use std::{fs, net::UdpSocket};
    let parent = std::env::var("CASSIST_SYNTHETIC_PARENT_NETNS").unwrap();
    let inode = parent
        .strip_prefix("net:[")
        .and_then(|s| s.strip_suffix(']'))
        .unwrap();
    assert!(inode.parse::<u64>().is_ok_and(|n| n != 0));
    let own = fs::read_link("/proc/self/ns/net").unwrap();
    assert_ne!(own.to_str().unwrap(), parent);
    assert_ne!(own, fs::read_link("/proc/1/ns/net").unwrap());
    let devices = fs::read_to_string("/proc/net/dev").unwrap();
    assert_eq!(
        devices
            .lines()
            .skip(2)
            .map(|line| line.split_once(':').unwrap().0.trim())
            .collect::<Vec<_>>(),
        ["lo"]
    );

    let group = Ipv4Addr::new(239, 255, 255, 98);
    let listener = UdpSocket::bind((group, 0)).unwrap();
    listener
        .join_multicast_v4(&group, &Ipv4Addr::LOCALHOST)
        .unwrap();
    listener
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let value = config(listener.local_addr().unwrap().port());
    let registry = io::Registry::new();
    let Opened {
        mut stream,
        control,
    } = registry
        .open_output(
            "rtp",
            &value,
            Format {
                rate: NonZeroU32::new(44_100).unwrap(),
                channels: NonZeroU16::new(1).unwrap(),
                ..FORMAT
            },
        )
        .unwrap();
    assert_eq!(stream.format(), Some(FORMAT));
    let due = RawTime::now().after(100_000_000).ns();
    assert!(stream.begin(line(10, due)));
    let pcm: Vec<_> = (0..240).flat_map(|_| [0.25, -0.5]).collect();
    assert!(stream.write(block(10, due, &pcm[..200])));
    assert!(stream.write(block(110, due + frame_ns(100).unwrap(), &pcm[200..])));
    let mut wire = [0; 972];
    let (len, peer) = listener.recv_from(&mut wire).unwrap();
    assert_eq!(peer, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 40004).into());
    assert_eq!(
        samples(&wire[..len]),
        (0..240).flat_map(|_| [8192, -16384]).collect::<Vec<_>>()
    );
    let before = Packet::parse(&wire[..len]).unwrap();
    let first = (before.sequence, before.timestamp, before.ssrc);
    let len = listener.recv(&mut wire).unwrap();
    let after = Packet::parse(&wire[..len]).unwrap();
    assert_eq!(
        (after.sequence, after.timestamp, after.ssrc),
        (first.0.wrapping_add(1), first.1.wrapping_add(240), first.2)
    );
    assert!(after.payload.iter().all(|&byte| byte == 0));
    assert_eq!(control.state(), State::Running);
    drop(stream);
    assert_eq!(control.state(), State::Ended(STOPPED));
    UdpSocket::bind((Ipv4Addr::LOCALHOST, 40004)).unwrap();
}
