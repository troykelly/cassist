//! Cards, clocks and networks are made up here. Only the time questions use real
//! sockets, on loopback. No sound card and no real timing is tested.
use super::{
    card::{has_stream_rate, is_owner, read_status, Status},
    *,
};
use crate::{
    rtp::{Packet, Packetizer, RtpStart},
    shared_time::{Answered, Responder, Timeline},
    speaker_stream::{format, LEAD_NS, PACKET_FRAMES},
};
use std::{net::Ipv4Addr, thread, time::Duration};

/// As a Debian 13 machine with `snd-aloop` shows it.
const RUNNING: &str = "state: RUNNING\nowner_pid   : 4711\n\
    trigger_time: 519543.495415543\ntstamp      : 0.000000000\n\
    delay       : 7296\navail       : 2304\navail_max   : 4800\n-----\n\
    hw_ptr      : 48192\nappl_ptr    : 55488\n";

#[test]
fn reads_what_the_kernel_writes() {
    let status = read_status(RUNNING).unwrap();
    assert_eq!(status.played, 48_192);
    assert!(status.began.starts_with(b"519543.495415543\0"));
    assert!(is_owner(RUNNING, 4_711));
    assert!(!is_owner(RUNNING, 471));
    for text in [
        "closed\n".to_owned(),
        RUNNING.replace("RUNNING", "XRUN"),
        RUNNING.replace("7296", "55489"),
        RUNNING.replace("7296", "-9223372036854775808"),
        RUNNING.replace("appl_ptr", "other"),
        RUNNING.replace("519543.495415543", &"5".repeat(33)),
    ] {
        assert_eq!(read_status(&text), None, "{text}");
    }
    let parameters = "access: RW_INTERLEAVED\nformat: S16_LE\nrate: 48000 (48000/1)\n";
    assert!(has_stream_rate(parameters));
    assert!(!has_stream_rate(&parameters.replace("48000", "44100")));
    assert!(!has_stream_rate("closed\n"));
}

#[test]
fn steps_of_a_driver_do_not_shift_the_position() {
    let mut position = Position::default();
    let status = |began: u8, played| Status {
        began: [began; 32],
        played,
    };
    // The first frame was heard at one second. The driver moves by 192 frames.
    for look in 0..200_u64 {
        let now = 1_000 * MS + look * 20_300_000;
        let true_frame = (now - 1_000 * MS) * 48 / MS;
        assert!(position.add(status(1, true_frame / 192 * 192), now));
    }
    let heard = position.heard_at(480_000).unwrap();
    assert!((11_000 * MS as i64..=11_000 * MS as i64 + 400_000).contains(&heard));
    assert!(!position.add(status(2, 0), 9_000 * MS));
}

#[test]
fn takes_only_complete_options() {
    let parse = |args: &[&str]| options(args.iter().map(OsString::from)).err();
    let good = [
        "--from",
        "192.168.1.20:5004",
        "--aplay",
        "/usr/bin/aplay",
        "--device",
        "plughw:0,0",
    ];
    assert_eq!(parse(&good), None);
    assert_eq!(parse(&good[..4]), Some(USAGE));
    assert_eq!(parse(&[&good[..], &good[..2]].concat()), Some(USAGE));
    for (at, value, error) in [
        (1, "192.0.2.1:5004", "speakers_address_refused"),
        (1, "192.168.1.20", "speakers_address_refused"),
        (3, "aplay", USAGE),
        (5, "default", "unsupported_device"),
        (5, "hw:0,0", "unsupported_device"),
    ] {
        let mut args = good;
        args[at] = value;
        assert_eq!(parse(&args), Some(error), "{value}");
    }
}

const TIMELINE: Timeline = Timeline {
    ssrc: 9,
    // Both wrap during the tests.
    timestamp: u32::MAX - 30_000,
    starts: LEAD_NS,
};

/// The packets of frames that carry their own number, from 1 on.
fn packets(count: usize) -> Vec<Vec<u8>> {
    let start = RtpStart {
        ssrc: TIMELINE.ssrc,
        sequence: u16::MAX - 20,
        timestamp: TIMELINE.timestamp,
    };
    let mut packetizer = Packetizer::new(format().unwrap(), 0, start);
    let mut packets = Vec::new();
    for index in 0..count {
        let from = (index * PACKET_FRAMES) as u64;
        let to = from + PACKET_FRAMES as u64;
        let pcm: Vec<f32> = (from..to)
            .flat_map(|frame| [(frame % 30_000 + 1) as f32 / 32_768.0; 2])
            .collect();
        let keep = |bytes: &[u8]| packets.push(bytes.to_vec());
        packetizer.push(from..to, &pcm, keep).unwrap();
    }
    packets
}

/// A speaker with a card that began to play at its own moment, on a computer
/// whose clock began at its own moment too.
struct Imitation {
    stream: Stream,
    /// Local time minus the player's time.
    ahead: i64,
    card_began: i64,
    written: u64,
    /// The player's time at which each block is heard, and the block.
    heard: Vec<(i64, [u8; BLOCK_BYTES])>,
}

impl Imitation {
    fn new(responder: &Responder, ahead: i64, card_began: i64) -> Self {
        let follower = Follower::connect(responder.local_addr().unwrap()).unwrap();
        Self {
            stream: Stream {
                follower,
                buffer: Buffer::new(),
                cursor: None,
            },
            ahead,
            card_began,
            written: 0,
            heard: Vec::new(),
        }
    }

    fn ask(&mut self, responder: &Responder, player: i64) {
        let local = u64::try_from(player + self.ahead).unwrap();
        let player = u64::try_from(player).unwrap();
        self.stream.follower.ask(|| Ok(local)).unwrap();
        while responder.answer(Some(&TIMELINE), || Ok(player)).unwrap() != Answered::Sent {
            thread::sleep(Duration::from_micros(100));
        }
        while self.stream.follower.hear(|| Ok(local)).unwrap() == Heard::Nothing {
            thread::sleep(Duration::from_micros(100));
        }
    }

    /// Writes what the card needs until 170 ms after this time of the player.
    fn play(&mut self, player: i64) {
        let now = u64::try_from(player + self.ahead).unwrap();
        loop {
            let frames = self.written as i64 * 1_000_000_000 / i64::from(SAMPLE_RATE);
            let heard = self.card_began + frames;
            if heard > player + 170 * MS as i64 {
                return;
            }
            let mut block = [0; BLOCK_BYTES];
            self.stream.fill(Some(heard + self.ahead), now, &mut block);
            self.written += BLOCK_FRAMES as u64;
            self.heard.push((heard, block));
        }
    }

    /// Each audible frame: its number, and by how much it was heard late.
    fn result(&self) -> Vec<(usize, i64)> {
        let mut result = Vec::new();
        for (at, block) in &self.heard {
            for (index, frame) in block.as_chunks::<4>().0.iter().enumerate() {
                let number = i16::from_le_bytes([frame[0], frame[1]]);
                assert_eq!(frame[..2], frame[2..]);
                if number > 0 {
                    let number = number as usize - 1;
                    let heard = at + index as i64 * 1_000_000_000 / 48_000;
                    let due = LEAD_NS as i64 + number as i64 * 1_000_000_000 / 48_000;
                    result.push((number, heard - due));
                }
            }
        }
        result
    }
}

#[test]
fn two_speakers_play_each_sample_at_the_same_time() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    // One was there before the music. The other one comes later, with a card
    // that began at an odd moment, and its clock is far away.
    let mut early = Imitation::new(&responder, 5_000 * MS as i64, -3_333_333);
    let mut late = Imitation::new(&responder, 90_000_000 * MS as i64, 303_777_777);
    let packets = packets(120);
    let mut waiting: Option<&Vec<u8>> = None;
    for (index, bytes) in packets.iter().enumerate() {
        let player = index as i64 * 5 * MS as i64;
        for (speaker, from) in [(&mut early, 0), (&mut late, 300)] {
            if player < from * MS as i64 {
                continue;
            }
            if index % 20 == 0 {
                speaker.ask(&responder, player);
            }
            let packet = Packet::parse(bytes).unwrap();
            speaker.stream.buffer.insert(&packet);
            speaker.play(player);
        }
        // Every tenth packet comes to the early one a second time and late.
        if let Some(old) = waiting.take() {
            let packet = Packet::parse(old).unwrap();
            early.stream.buffer.insert(&packet);
        }
        waiting = (index % 10 == 0).then_some(bytes);
    }
    // The rest of what was sent is heard without further packets.
    for ms in (600..1_300).step_by(5) {
        for speaker in [&mut early, &mut late] {
            speaker.play(ms * MS as i64);
        }
    }
    let (early, late) = (early.result(), late.result());
    // All frames, once and in order, each at most half a frame off.
    assert!(early
        .iter()
        .map(|(number, _)| *number)
        .eq(0..120 * PACKET_FRAMES));
    for (number, off) in early.iter().chain(&late) {
        assert!(off.abs() <= 10_500, "frame {number} is {off} ns off");
    }
    // The late one has what was sent after it came, without a gap.
    assert_eq!(late[0].0, 60 * PACKET_FRAMES);
    assert_eq!(late.len(), 60 * PACKET_FRAMES);
    assert!(late.windows(2).all(|pair| pair[1].0 == pair[0].0 + 1));
}

#[test]
fn a_lost_packet_is_a_gap_and_moves_nothing() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut speaker = Imitation::new(&responder, 7 * MS as i64, 0);
    speaker.ask(&responder, 0);
    for (index, bytes) in packets(40).iter().enumerate() {
        if index != 13 {
            let packet = Packet::parse(bytes).unwrap();
            speaker.stream.buffer.insert(&packet);
        }
    }
    speaker.ask(&responder, 450 * MS as i64);
    for ms in (450..900).step_by(5) {
        speaker.play(ms * MS as i64);
    }
    let result = speaker.result();
    let lost = 13 * PACKET_FRAMES..14 * PACKET_FRAMES;
    let expected = (0..40 * PACKET_FRAMES).filter(|number| !lost.contains(number));
    assert!(result.iter().map(|(number, _)| *number).eq(expected));
    assert!(result.iter().all(|(_, off)| off.abs() <= 10_500));
}

#[test]
fn silence_while_anything_is_unknown() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut speaker = Imitation::new(&responder, 0, 0);
    let all = packets(100);
    for bytes in &all {
        let packet = Packet::parse(bytes).unwrap();
        speaker.stream.buffer.insert(&packet);
    }
    let mut block = [1; BLOCK_BYTES];
    let due = 600 * MS as i64;
    // No answer about the time yet.
    speaker.stream.fill(Some(due), 500 * MS, &mut block);
    assert_eq!(block, [0; BLOCK_BYTES]);
    speaker.ask(&responder, 500 * MS as i64);
    speaker.stream.fill(Some(due), 500 * MS, &mut block);
    assert_ne!(block, [0; BLOCK_BYTES]);
    // The position of the card is unknown.
    speaker.stream.fill(None, 500 * MS, &mut block);
    assert_eq!(block, [0; BLOCK_BYTES]);
    // The latest answer is too old to be right about.
    let later = 40_000 * MS;
    speaker.stream.fill(Some(later as i64), later, &mut block);
    assert_eq!(block, [0; BLOCK_BYTES]);
    assert_eq!(speaker.stream.cursor, None);
}
