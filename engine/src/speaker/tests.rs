//! Cards, clocks and networks are made up here. Only the time questions use real
//! sockets, on loopback. No sound card and no real timing is tested.
use super::{
    card::{is_owner, read_parameters, read_status, Status},
    *,
};
use crate::{
    rtp::{Packet, Packetizer, RtpStart},
    shared_time::{Answered, Responder, Timeline, Wanted},
    speaker_stream::{format, LEAD_NS},
};
use std::{net::Ipv4Addr, thread, time::Duration};

/// As a Debian 13 machine with `snd-aloop` shows it.
const RUNNING: &str = "state: RUNNING\nowner_pid   : 4711\n\
    trigger_time: 519543.495415543\ntstamp      : 0.000000000\n\
    delay       : 7296\navail       : 2304\navail_max   : 4800\n-----\n\
    hw_ptr      : 48192\nappl_ptr    : 55488\n";

#[test]
fn reads_what_the_kernel_writes() {
    let status = read_status(RUNNING, RUNNING).unwrap();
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
        assert_eq!(read_status(&text, &text), None, "{text}");
    }
    let parameters = "access: RW_INTERLEAVED\nformat: S16_LE\nrate: 48000 (48000/1)\n\
        period_size: 1440\nbuffer_size: 5760\n";
    assert_eq!(read_parameters(parameters), Some((48_000, 1_440)));
    assert_eq!(read_parameters("closed\n"), None);
    assert_eq!(read_parameters(""), None);
}

#[test]
fn a_reading_disturbed_by_a_write_is_not_used() {
    // `aplay` wrote a period between the two values of one of the readings.
    let torn = RUNNING.replace("appl_ptr    : 55488", "appl_ptr    : 56928");
    let after = torn.replace("7296", "8736");
    assert_eq!(read_status(RUNNING, &torn), None);
    assert_eq!(read_status(&torn, &after).unwrap().played, 48_192);
    let again = RUNNING.replace("519543.", "519544.");
    assert_eq!(read_status(RUNNING, &again), None);
}

#[test]
fn steps_of_a_driver_do_not_shift_the_position() {
    let mut position = Position::default();
    let status = |began: u8, played| Status {
        began: [began; 32],
        given: 0,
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
fn a_slow_or_fast_card_is_found_where_it_is() {
    for ppm in [-200.0, 0.0, 200.0] {
        let mut position = Position::default();
        let rate = 48_000.0 * (1.0 + ppm / 1e6);
        for look in 1..3_000_u64 {
            let now = look * LOOK_EVERY;
            let played = now as f64 / 1e9 * rate;
            let status = Status {
                began: [1; 32],
                given: 0,
                played: played as u64 / 192 * 192,
            };
            assert!(position.add(status, now));
            if look > 100 {
                // What is written now is heard 170 ms later.
                let written = (played + 0.17 * rate) as u64;
                let truth = written as f64 / rate * 1e9;
                let off = position.heard_at(written).unwrap() as f64 - truth;
                // One step in four parts, and what half a second makes of 200 ppm.
                assert!((-200_000.0..=1_150_000.0).contains(&off), "{ppm}: {off}");
            }
        }
    }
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

#[test]
fn takes_one_correction_within_limits() {
    let parse = |more: &[&str]| {
        let good = ["--from", "192.168.1.20:5004", "--device", "plughw:0,0"];
        let args = [&good[..], &["--aplay", "/usr/bin/aplay"], more].concat();
        options(args.iter().map(OsString::from)).map(|options| options.earlier_ns)
    };
    let ms = MS as i64;
    assert_eq!(parse(&[]), Ok(0));
    assert_eq!(parse(&["--earlier", "35"]), Ok(35 * ms));
    assert_eq!(parse(&["--later", "200"]), Ok(-200 * ms));
    assert_eq!(parse(&["--earlier", "0"]), Ok(0));
    assert_eq!(parse(&["--earlier", "5", "--later", "5"]), Err(USAGE));
    for refused in ["201", "-1", "1.5", "", "ten"] {
        assert_eq!(
            parse(&["--later", refused]),
            Err("shift_refused"),
            "{refused}"
        );
    }
}

#[test]
fn the_largest_corrections_still_find_their_music() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    for shift in [-MAX_SHIFT_MS, -30, 30, MAX_SHIFT_MS] {
        let shift = shift * MS as i64;
        let mut speaker = Imitation::new(&responder, 0, 0, 0.0);
        speaker.stream.earlier_ns = shift;
        run(&responder, &mut [&mut speaker], 5, &[]);
        // Without a correction, the music begins half a second after the player did.
        let first = speaker.heard.iter().find(|(_, value)| *value != 0);
        let begins = LEAD_NS as f64 - shift as f64;
        assert!((first.unwrap().0 - begins).abs() < 1e6, "{shift}");
        let late = speaker.late();
        assert!(late.len() > 3 * 47_000, "{}", late.len());
        for (at, late) in late {
            assert!(late.abs() <= 1.5, "{shift}: {late} frames at {at}");
        }
    }
}

const TIMELINE: Timeline = Timeline {
    ssrc: 9,
    // Both wrap during the tests.
    timestamp: u32::MAX - 30_000,
    starts: LEAD_NS,
};

/// The packets of a steady climb: each frame carries its own number, from 1 on.
/// So the value of any sample, also between two frames, tells its place.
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
            .flat_map(|frame| [(frame % CLIMB + 1) as f32 / 32_768.0; 2])
            .collect();
        let keep = |bytes: &[u8]| packets.push(bytes.to_vec());
        packetizer.push(from..to, &pcm, keep).unwrap();
    }
    packets
}

/// Frames until the climb begins again.
const CLIMB: u64 = 30_000;

/// A speaker with a card that began to play at its own moment and runs at its own
/// speed, on a computer whose clock began at its own moment too.
struct Imitation {
    stream: Stream,
    /// Local time minus the player's time.
    ahead: i64,
    card_began: i64,
    /// Real length of each frame of the card, in nanoseconds.
    frame_ns: f64,
    written: u64,
    /// The player's time at which each frame is heard, and its value.
    heard: Vec<(f64, i16)>,
}

impl Imitation {
    fn new(responder: &Responder, ahead: i64, card_began: i64, card_ppm: f64) -> Self {
        let follower = Follower::connect(responder.local_addr().unwrap()).unwrap();
        Self {
            stream: Stream {
                follower,
                buffer: Buffer::new(),
                earlier_ns: 0,
                cursor: None,
                error_ns: 0,
                speed: Speed::new(SAMPLE_RATE),
                filter: Filter::new(),
                fade: Fade::default(),
                kept_at: None,
            },
            ahead,
            card_began,
            frame_ns: 1e9 / 48_000.0 / (1.0 + card_ppm / 1e6),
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

    fn insert(&mut self, bytes: &[u8]) {
        self.stream.buffer.insert(&Packet::parse(bytes).unwrap());
    }

    /// Writes what the card needs until 170 ms after this time of the player.
    fn play(&mut self, player: i64) {
        let now = u64::try_from(player + self.ahead).unwrap();
        loop {
            let heard = self.card_began as f64 + self.written as f64 * self.frame_ns;
            if heard > (player + 170 * MS as i64) as f64 {
                return;
            }
            let mut block = [0; BLOCK_BYTES];
            let local = heard as i64 + self.ahead;
            self.stream.fill(Some(local), now, &mut block);
            for (index, frame) in block.as_chunks::<4>().0.iter().enumerate() {
                assert_eq!(frame[..2], frame[2..]);
                let value = i16::from_le_bytes([frame[0], frame[1]]);
                self.heard
                    .push((heard + index as f64 * self.frame_ns, value));
            }
            self.written += BLOCK_FRAMES as u64;
        }
    }

    /// By how many frames each audible sample is late, apart from the correction. Leaves
    /// out the few around the start of a climb, where the curve overshoots.
    fn late(&self) -> Vec<(f64, f64)> {
        // The first sound fades in, and so does a climb at its start.
        let first = self.heard.iter().position(|(_, value)| *value != 0);
        let mut late = Vec::new();
        for &(at, value) in &self.heard[first.unwrap_or(0) + 80..] {
            let due = (at + self.stream.earlier_ns as f64 - LEAD_NS as f64) * 48_000.0 / 1e9;
            let place = due.rem_euclid(CLIMB as f64);
            let edge = !(300.0..CLIMB as f64 - 300.0).contains(&place);
            if value != 0 && !edge {
                late.push((at, place - (f64::from(value) - 1.0)));
            }
        }
        late
    }
}

/// Runs speakers for `seconds` in steps of 5 ms, as packets arrive.
fn run(responder: &Responder, speakers: &mut [&mut Imitation], seconds: usize, lost: &[usize]) {
    for (index, bytes) in packets(seconds * 200).iter().enumerate() {
        let player = index as i64 * 5 * MS as i64;
        for speaker in speakers
            .iter_mut()
            .filter(|speaker| speaker.card_began <= player)
        {
            if index % 40 == 0 || speaker.stream.follower.ssrc().is_none() {
                speaker.ask(responder, player);
            }
            if !lost.contains(&index) {
                let now = u64::try_from(player + speaker.ahead).unwrap();
                speaker.stream.take(&Packet::parse(bytes).unwrap(), now);
            }
            speaker.play(player);
        }
    }
}

#[test]
fn speakers_with_cards_of_different_speed_stay_together() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    // One was there before the music. The others come later, with cards that began
    // at odd moments, and clocks that are far away.
    let ms = MS as i64;
    let mut exact = Imitation::new(&responder, 5_000 * ms, -3_333_333, 0.0);
    let mut fast = Imitation::new(&responder, 90_000_000 * ms, 303_777_777, 200.0);
    let mut slow = Imitation::new(&responder, 77 * ms, 1_234_567_891, -200.0);
    run(&responder, &mut [&mut exact, &mut fast, &mut slow], 60, &[]);
    for (name, speaker) in [("exact", &exact), ("fast", &fast), ("slow", &slow)] {
        let late = speaker.late();
        assert!(late.len() > 55 * 47_000, "{name}: {}", late.len());
        for (at, late) in late {
            // While the speed of the card is still unknown, and after that. The
            // value of a sample is a whole number, which is up to half a frame.
            let limit = if at < 30e9 { 24.0 } else { 1.5 };
            assert!(late.abs() <= limit, "{name}: {late} frames at {at}");
        }
    }
}

#[test]
fn at_the_exact_time_each_sample_is_the_one_of_the_file() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut speaker = Imitation::new(&responder, 0, 0, 0.0);
    speaker.ask(&responder, 0);
    for bytes in packets(100) {
        speaker.insert(&bytes);
    }
    let mut block = [0; BLOCK_BYTES];
    // The eleventh packet begins with frame 2,400, whose value is one more.
    let heard = (LEAD_NS + 50 * MS) as i64;
    speaker.stream.fill(Some(heard), 0, &mut block);
    // After the fade at the start.
    for (index, frame) in block.as_chunks::<4>().0.iter().enumerate().skip(70) {
        let [a, b] = (2_401 + index as i16).to_le_bytes();
        assert_eq!(*frame, [a, b, a, b], "{index}");
    }
}

#[test]
fn a_lost_packet_is_a_gap_and_moves_nothing() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut speaker = Imitation::new(&responder, 7 * MS as i64, 0, 0.0);
    // The 13th packet holds the frames from 3,120 on.
    run(&responder, &mut [&mut speaker], 2, &[13]);
    let begins = LEAD_NS as f64 + 13.0 * 5e6;
    let silent = speaker
        .heard
        .iter()
        .filter(|(at, value)| (begins..begins + 5e6).contains(at) && *value == 0);
    assert!((236..=240).contains(&silent.count()));
    // With the fades on both sides.
    let near = |at: f64| (begins - 2e6..begins + 7e6).contains(&at);
    let late = speaker.late();
    assert!(late.iter().filter(|(at, _)| *at > begins + 7e6).count() > 10_000);
    for (at, late) in late {
        assert!(near(at) || late.abs() <= 1.5, "{late} frames at {at}");
    }
}

fn unconnected() -> Speaker {
    // A port that is free just now.
    let from = loop {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        if let Some(from) = Address::new(socket.local_addr().unwrap()) {
            break from;
        }
    };
    let options = Options {
        from,
        aplay: "/nonexistent".into(),
        device: "plughw:none".into(),
        earlier_ns: 7,
    };
    Speaker::new(options).unwrap()
}

#[test]
fn says_a_worse_word_at_once_and_a_better_one_when_it_lasts() {
    let mut speaker = unconnected();
    // The correction of the owner arrives where it is used.
    assert_eq!(speaker.stream.earlier_ns, 7);
    speaker.reported = "waiting_for_player";
    let mut told = Vec::new();
    // Seconds, and by how many milliseconds the time can be wrong.
    for (at, error) in [
        (0, 12),
        (1, 4),
        (9, 4),
        (10, 7),
        (12, 7),
        (20, 7),
        (21, 11),
        (22, 3),
        (31, 3),
        (32, 3),
        (33, 6),
        (34, 5),
        (44, 5),
        (45, 30),
        // One good look at the end of ten seconds does not make it the best word.
        (46, 7),
        (55, 7),
        (56, 3),
    ] {
        speaker.stream.error_ns = error * MS;
        speaker.tell_time(at * 1_000 * MS);
        // Never better than it is.
        let limit = match speaker.reported {
            "in_sync_within_5_ms" => 5,
            "in_sync_within_10_ms" => 10,
            "playing_within_30_ms" => 30,
            other => panic!("{other}"),
        };
        assert!(error <= limit, "at {at} s: {error} ms");
        if told.last().map(|(_, known)| *known) != Some(limit) {
            told.push((at, limit));
        }
    }
    let expected = [
        (0, 30),
        (12, 10),
        (21, 30),
        (32, 5),
        (33, 10),
        (44, 5),
        (45, 30),
        (56, 10),
    ];
    assert_eq!(told, expected);
}

/// A steady tone, so that any step in it is an edge of a gap.
fn steps(block: &[u8; BLOCK_BYTES], before: &mut i32) -> i32 {
    let mut largest = 0;
    for frame in block.as_chunks::<4>().0 {
        let value = i32::from(i16::from_le_bytes([frame[0], frame[1]]));
        largest = largest.max((value - *before).abs());
        *before = value;
    }
    largest
}

#[test]
fn a_packet_that_is_lost_or_late_makes_no_hard_edge() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let lost = usize::MAX;
    // How many blocks later than all others one packet comes, and which one that is.
    for (late, which) in (0..6)
        .chain([lost])
        .flat_map(|late| (40..56).map(move |which| (late, which)))
    {
        let mut speaker = Imitation::new(&responder, 0, 0, 0.0);
        speaker.ask(&responder, 0);
        for index in (0..100).filter(|index| *index != which) {
            speaker.insert(&packet_at(index));
        }
        let mut before = 0;
        let mut silent = 0;
        // From before the first sound until after the last one.
        for index in 0..26 {
            // The block with the start of that packet is number 9 or a later one.
            if late != lost && index == 8 + late {
                speaker.insert(&packet_at(which));
            }
            let begins = 490 * MS as i64 + (index * BLOCK_FRAMES * 1_000_000 / 48) as i64;
            let mut block = [0; BLOCK_BYTES];
            speaker.stream.fill(Some(begins), 0, &mut block);
            let largest = steps(&block, &mut before);
            assert!(largest <= 400, "{late} {which}: {largest}");
            silent += block
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|it| **it == [0; 4])
                .count();
        }
        assert_eq!(before, 0);
        if late == lost {
            // Only 99 packets were there. The rest is silence, but for a few edges.
            let expected = 26 * BLOCK_FRAMES - 99 * PACKET_FRAMES;
            assert!(silent.abs_diff(expected) <= 8, "{which}: {silent}");
        }
    }
}

#[test]
fn it_begins_within_20_ms_and_goes_on_within_25() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut speaker = Imitation::new(&responder, 0, 0, 0.0);
    speaker.ask(&responder, 0);
    // No more answers. The error grows by half a millisecond in each second.
    for (seconds, begins, goes_on) in [
        (8, true, true),
        (38, true, true),
        (42, false, true),
        (48, false, true),
        (52, false, false),
    ] {
        let now = seconds * 1_000 * MS;
        for next in 0..20 {
            speaker.insert(&packet_at(now / (5 * MS) + next));
        }
        for (before, plays) in [(false, begins), (true, goes_on)] {
            // Any place counts as playing. A wrong one is replaced.
            let cursor = Place {
                frame: 0,
                part: 0.0,
            };
            speaker.stream.cursor = before.then_some(cursor);
            let mut block = [0; BLOCK_BYTES];
            let heard = (now + LEAD_NS + 10 * MS) as i64;
            speaker.stream.fill(Some(heard), now, &mut block);
            assert_eq!(speaker.stream.cursor.is_some(), plays, "{seconds} s");
            assert_eq!(block != [0; BLOCK_BYTES], plays, "{seconds} s");
        }
    }
}

#[test]
fn silence_while_anything_is_unknown() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut speaker = Imitation::new(&responder, 0, 0, 0.0);
    for bytes in packets(100) {
        speaker.insert(&bytes);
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
    // The player has stopped sending. That is not playing either.
    let after = 1_100 * MS;
    speaker
        .stream
        .fill(Some(after as i64), 500 * MS, &mut block);
    assert_eq!(block, [0; BLOCK_BYTES]);
    assert_eq!(speaker.stream.cursor, None);
    // The latest answer is too old to be right about.
    let later = 60_000 * MS;
    speaker.stream.fill(Some(later as i64), later, &mut block);
    assert_eq!(block, [0; BLOCK_BYTES]);
    assert_eq!(speaker.stream.cursor, None);
}

/// Any one packet of the stream, silent, by its place in it.
fn packet_at(index: u64) -> Vec<u8> {
    let frames = index * PACKET_FRAMES as u64;
    let start = RtpStart {
        ssrc: TIMELINE.ssrc,
        sequence: 7_u16.wrapping_add(index as u16),
        timestamp: TIMELINE.timestamp.wrapping_add(frames as u32),
    };
    let mut packetizer = Packetizer::new(format().unwrap(), 0, start);
    let mut packet = Vec::new();
    let pcm = [0.25; PACKET_FRAMES * 2];
    let keep = |bytes: &[u8]| packet = bytes.to_vec();
    packetizer
        .push(0..PACKET_FRAMES as u64, &pcm, keep)
        .unwrap();
    packet
}

/// One packet with this sequence and timestamp. The first sample carries the
/// sequence, so the two sides of a wrap are not the same PCM.
fn packet_with(sequence: u16, timestamp: u32) -> Vec<u8> {
    let mut packet = packet_at(0);
    packet[2..4].copy_from_slice(&sequence.to_be_bytes());
    packet[4..8].copy_from_slice(&timestamp.to_be_bytes());
    let sample = sequence.to_be_bytes();
    packet[12..14].copy_from_slice(&sample);
    packet[14..16].copy_from_slice(&sample);
    packet
}

/// Sequence 8 with the timestamp of sequence 7 lands in the second slot.
/// It must not replace that frame or move the stream.
#[test]
fn an_inconsistent_timestamp_does_not_replace_the_frame() {
    let mut buffer = Buffer::new();
    let first_bytes = packet_at(0);
    let second_bytes = packet_at(1);
    let first = Packet::parse(&first_bytes).unwrap();
    let second = Packet::parse(&second_bytes).unwrap();
    assert!(buffer.insert(&first));
    assert!(buffer.insert(&second));
    let mut forged = first_bytes.clone();
    forged[2..4].copy_from_slice(&second.sequence.to_be_bytes());
    forged[12] = 0xff;
    let bad = Packet::parse(&forged).unwrap();
    assert_eq!(bad.sequence, second.sequence);
    assert_eq!(bad.timestamp, first.timestamp);
    let kept = buffer.frame(first.timestamp);
    let later = buffer.frame(second.timestamp);
    assert!(!buffer.insert(&bad));
    assert_eq!(buffer.frame(first.timestamp), kept);
    assert_eq!(buffer.frame(second.timestamp), later);
    assert!(kept.is_some());
    assert_eq!(buffer.latest(first.ssrc), Some(second.timestamp));
}

/// One sequence ahead, but the timestamp has moved the other way.
#[test]
fn a_forward_sequence_with_an_older_timestamp_is_refused() {
    let mut buffer = Buffer::new();
    let first_bytes = packet_at(0);
    let first = Packet::parse(&first_bytes).unwrap();
    assert!(buffer.insert(&first));
    let kept = buffer.frame(first.timestamp);
    let mut forged = packet_at(1);
    let timestamp = first.timestamp.wrapping_sub(PACKET_FRAMES as u32);
    forged[4..8].copy_from_slice(&timestamp.to_be_bytes());
    let bad = Packet::parse(&forged).unwrap();
    assert!(!buffer.insert(&bad));
    assert_eq!(buffer.latest(first.ssrc), Some(first.timestamp));
    assert_eq!(buffer.frame(first.timestamp), kept);
    assert!(kept.is_some());
}

#[test]
fn a_timestamp_off_the_packet_grid_is_refused() {
    let mut buffer = Buffer::new();
    let first_bytes = packet_at(0);
    let first = Packet::parse(&first_bytes).unwrap();
    assert!(buffer.insert(&first));
    let mut forged = packet_at(1);
    let timestamp = first.timestamp.wrapping_add(1);
    forged[4..8].copy_from_slice(&timestamp.to_be_bytes());
    assert!(!buffer.insert(&Packet::parse(&forged).unwrap()));
    assert_eq!(buffer.latest(first.ssrc), Some(first.timestamp));
    assert!(buffer.frame(first.timestamp).is_some());
}

/// A first packet with the wrong sequence is the grid only inside one reach.
/// The next 127 honest packets are refused. At exactly one reach the old grid
/// ends, so that packet and the one after it are a new stretch.
#[test]
fn a_damaged_first_sequence_ends_at_one_reach() {
    let mut buffer = Buffer::new();
    let seeded_bytes = packet_with(0, TIMELINE.timestamp);
    let honest_bytes = packet_at(0);
    let seeded = Packet::parse(&seeded_bytes).unwrap();
    let honest = Packet::parse(&honest_bytes).unwrap();
    assert_ne!(seeded.sequence, honest.sequence);
    assert_eq!(seeded.timestamp, honest.timestamp);
    assert!(buffer.insert(&seeded));
    for index in 1..buffer::PACKETS as u64 {
        let bytes = packet_at(index);
        let packet = Packet::parse(&bytes).unwrap();
        assert!(!buffer.insert(&packet), "{index}");
        assert_eq!(buffer.latest(TIMELINE.ssrc), Some(TIMELINE.timestamp));
        assert!(buffer.frame(packet.timestamp).is_none(), "{index}");
    }
    for index in [buffer::PACKETS as u64, buffer::PACKETS as u64 + 1] {
        let bytes = packet_at(index);
        let packet = Packet::parse(&bytes).unwrap();
        assert!(buffer.insert(&packet), "{index}");
        assert_eq!(buffer.latest(TIMELINE.ssrc), Some(packet.timestamp));
        assert!(buffer.frame(packet.timestamp).is_some(), "{index}");
    }
    assert!(buffer.frame(TIMELINE.timestamp).is_none());
}

/// Sequence 65535 then 0, timestamps crossing `u32` as well: the later packet
/// arrives first, and the earlier one still has its own frame.
#[test]
fn a_reordered_packet_keeps_its_frame_across_the_wrap() {
    let mut buffer = Buffer::new();
    let early = packet_with(u16::MAX, u32::MAX - 119);
    let late = packet_with(0, 120);
    let late_packet = Packet::parse(&late).unwrap();
    let early_packet = Packet::parse(&early).unwrap();
    assert!(buffer.insert(&late_packet));
    assert!(buffer.insert(&early_packet));
    assert_eq!(buffer.latest(late_packet.ssrc), Some(120));
    // Both channels carry the sequence. Network order is swapped when stored.
    let sample = |sequence: u16| {
        let [a, b] = sequence.to_be_bytes();
        [b, a, b, a]
    };
    assert_eq!(buffer.frame(u32::MAX - 119), Some(sample(u16::MAX)));
    assert_eq!(buffer.frame(120), Some(sample(0)));
}

/// The old frame stays until twice the reach, and is gone on that nanosecond.
#[test]
fn a_quiet_stretch_ends_at_twice_the_reach() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut speaker = Imitation::new(&responder, 0, 0, 0.0);
    speaker.ask(&responder, 0);
    assert!(speaker
        .stream
        .take(&Packet::parse(&packet_at(0)).unwrap(), 0));
    let first = TIMELINE.timestamp;
    let bound = 2 * REACH_NS as u64;
    speaker.stream.forget_if_quiet(bound - 1);
    assert_eq!(speaker.stream.kept_at, Some(0));
    assert!(speaker.stream.buffer.frame(first).is_some());
    speaker.stream.forget_if_quiet(bound);
    assert_eq!(speaker.stream.kept_at, None);
    assert!(speaker.stream.buffer.frame(first).is_none());
    assert!(speaker.stream.cursor.is_none());
}

/// A long gap whose timestamp wraps back inside reach is a new stretch. Both
/// counts do that: 17 895 697 is 16 frames behind, and 17 895 570 is 30 496
/// frames behind, still inside the 30 720 frame reach.
#[test]
fn music_returns_when_the_timestamp_wraps_back_inside_reach() {
    for intervals in [17_895_570_u64, 17_895_697] {
        let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        let mut speaker = Imitation::new(&responder, 0, 0, 0.0);
        speaker.ask(&responder, 0);
        assert!(speaker
            .stream
            .take(&Packet::parse(&packet_at(0)).unwrap(), 0));
        let first = TIMELINE.timestamp;
        assert!(speaker.stream.buffer.frame(first).is_some());
        let now = intervals * 5 * MS;
        speaker.stream.forget_if_quiet(now);
        assert!(speaker.stream.buffer.frame(first).is_none(), "{intervals}");
        assert!(speaker.stream.cursor.is_none(), "{intervals}");
        speaker.ask(&responder, now as i64);
        for next in intervals..intervals + 20 {
            assert!(
                speaker
                    .stream
                    .take(&Packet::parse(&packet_at(next)).unwrap(), now),
                "{intervals}"
            );
        }
        let mut block = [0; BLOCK_BYTES];
        let heard = (now + LEAD_NS + 10 * MS) as i64;
        speaker.stream.fill(Some(heard), now, &mut block);
        assert!(speaker.stream.cursor.is_some(), "{intervals}");
        assert_eq!(block[800..802], 8_192_i16.to_le_bytes(), "{intervals}");
        assert_eq!(block[802..804], 8_192_i16.to_le_bytes(), "{intervals}");
    }
}

/// Packet 28 is due 640 ms after the player started. Taken 1 ms later, it still
/// has 639 ms to wait. A fresh answer one reach after that must not drop the
/// frame 48 samples into the packet, and a packet that is not of the form must
/// not move the time it was kept.
#[test]
fn a_packet_still_inside_one_reach_is_kept() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut speaker = Imitation::new(&responder, 0, 0, 0.0);
    assert_eq!(speaker.stream.earlier_ns, 0);
    speaker.ask(&responder, 0);
    assert!(speaker
        .stream
        .take(&Packet::parse(&packet_at(28)).unwrap(), MS));
    let frame = TIMELINE
        .timestamp
        .wrapping_add(28 * PACKET_FRAMES as u32)
        .wrapping_add(48);
    assert!(speaker.stream.buffer.frame(frame).is_some());
    speaker.ask(&responder, (MS + REACH_NS as u64) as i64);
    speaker.stream.forget_if_quiet(MS + REACH_NS as u64);
    let mut bad = packet_at(29);
    bad[1] = 0;
    assert!(!speaker
        .stream
        .take(&Packet::parse(&bad).unwrap(), MS + REACH_NS as u64));
    assert_eq!(speaker.stream.kept_at, Some(MS));
    assert!(speaker.stream.buffer.frame(frame).is_some());
}

#[test]
fn music_returns_after_a_pause_of_any_length() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut speaker = Imitation::new(&responder, 0, 0, 0.0);
    let mut packet = 0;
    // The timestamps look older than the last ones for half of each day.
    for hours in [0, 1, 12, 13, 24, 25, 100] {
        packet += hours * 3_600 * 200;
        let now = packet * 5 * MS;
        speaker.ask(&responder, now as i64);
        for next in packet..packet + 20 {
            let bytes = packet_at(next);
            speaker.stream.take(&Packet::parse(&bytes).unwrap(), now);
        }
        let mut block = [0; BLOCK_BYTES];
        let heard = (now + LEAD_NS + 10 * MS) as i64;
        speaker.stream.fill(Some(heard), now, &mut block);
        assert!(speaker.stream.cursor.is_some(), "after {hours} hours");
        // After the fade at the start.
        assert_eq!(
            block[800..802],
            8_192_i16.to_le_bytes(),
            "after {hours} hours"
        );
        speaker.stream.cursor = None;
    }
}

#[test]
fn a_forged_packet_leads_nowhere() {
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut speaker = Imitation::new(&responder, 0, 0, 0.0);
    let first = 200_000;
    let now = first * 5 * MS;
    speaker.ask(&responder, now as i64);
    // Seconds, hours and half a round of the timestamp ahead or behind.
    for away in [200, 720_000, 8_900_000] {
        for index in [first + away, first - away.min(first)] {
            let bytes = packet_at(index);
            speaker.stream.take(&Packet::parse(&bytes).unwrap(), now);
            assert_eq!(speaker.stream.buffer.latest(TIMELINE.ssrc), None);
        }
    }
    let bytes = packet_at(first);
    speaker.stream.take(&Packet::parse(&bytes).unwrap(), now);
    assert!(speaker.stream.buffer.latest(TIMELINE.ssrc).is_some());
}

#[test]
fn a_packet_that_waited_beside_an_answer_is_not_lost() {
    // The kernel chooses the second port. The first one is then taken at once.
    let (from, responder, music) = loop {
        let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        let port = responder.local_addr().unwrap().port() - 1;
        let Some(from) = Address::new((Ipv4Addr::LOCALHOST, port).into()) else {
            continue;
        };
        let group = from.group(Ipv4Addr::LOCALHOST).unwrap();
        if let Ok(music) = group.sender(from.music(), 0, true) {
            break (from, responder, music);
        }
    };
    let options = Options {
        from,
        aplay: "/nonexistent".into(),
        device: "plughw:none".into(),
        earlier_ns: 0,
    };
    let mut speaker = Speaker::new(options).unwrap();
    // No output: the launcher of `aplay` is the engine, not this test program.
    speaker.start_at = u64::MAX;
    let clock = RawClock::new().unwrap();
    let timeline = Timeline {
        starts: 0,
        ..TIMELINE
    };
    let end = std::time::Instant::now() + Duration::from_secs(60);
    let mut counted = 0;
    while counted < 20 {
        assert!(std::time::Instant::now() < end, "this machine is too busy");
        let began = std::time::Instant::now();
        // The loop reads the clock, and only then both arrive.
        speaker.ask_at = 0;
        speaker.keep_time(speaker.clock.now().unwrap());
        // Only this question, or a stall would make each answer one too old.
        speaker.ask_at = u64::MAX;
        while responder.answer(Some(&timeline), || clock.now()).unwrap() != Answered::Sent {
            thread::sleep(Duration::from_micros(100));
        }
        let ahead = clock.now().unwrap() + 400 * MS;
        music.send(&packet_at(ahead / (5 * MS))).unwrap();
        speaker.stream.buffer = Buffer::new();
        speaker.turn().unwrap();
        // After a longer stall, the time is not known well enough to take anything.
        if began.elapsed() < Duration::from_millis(50) {
            assert!(speaker.stream.buffer.latest(TIMELINE.ssrc).is_some());
            counted += 1;
        }
    }
}

/// One lost packet, asked for and answered through the real loop. `false` if the player
/// was not asked, or the packet did not come back.
fn is_repaired() -> bool {
    let (from, responder) = loop {
        let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        let port = responder.local_addr().unwrap().port() - 1;
        if let Some(from) = Address::new((Ipv4Addr::LOCALHOST, port).into()) {
            break (from, responder);
        }
    };
    let options = Options {
        from,
        aplay: "/nonexistent".into(),
        device: "plughw:none".into(),
        earlier_ns: 0,
    };
    let mut speaker = Speaker::new(options).unwrap();
    speaker.start_at = u64::MAX;
    let clock = RawClock::new().unwrap();
    let timeline = Timeline {
        starts: 0,
        ..TIMELINE
    };
    // Long enough on a busy machine, and the whole test ends all the same.
    let soon = |ready: &mut dyn FnMut() -> bool| {
        (0..400).any(|_| {
            thread::sleep(Duration::from_millis(1));
            ready()
        })
    };
    let answered = |answered: &mut Option<Answered>| {
        let answer = responder.answer(Some(&timeline), || clock.now()).unwrap();
        *answered = Some(answer).filter(|answer| *answer != Answered::Nothing);
        answered.is_some()
    };

    speaker.turn().unwrap();
    speaker.ask_at = u64::MAX;
    let mut answer = None;
    if !soon(&mut || answered(&mut answer)) || answer != Some(Answered::Sent) {
        return false;
    }
    if !soon(&mut || {
        speaker.turn().unwrap();
        speaker.stream.follower.ssrc().is_some()
    }) {
        return false;
    }

    // The music from 100 to 400 ms ahead, but for one packet.
    let first = clock.now().unwrap() / (5 * MS) + 20;
    let lost = first + 40;
    for index in (first..first + 60).filter(|index| *index != lost) {
        let bytes = packet_at(index);
        speaker
            .stream
            .buffer
            .insert(&Packet::parse(&bytes).unwrap());
    }
    let timestamp = |index: u64| {
        let frames = index * PACKET_FRAMES as u64;
        TIMELINE.timestamp.wrapping_add(frames as u32)
    };
    speaker.stream.cursor = Some(Place {
        frame: timestamp(first),
        part: 0.0,
    });
    speaker.turn().unwrap();
    if !soon(&mut || answered(&mut answer)) {
        return false;
    }
    let Some(Answered::Wanted(wanted, to)) = answer else {
        return false;
    };
    let expected = Wanted {
        ssrc: TIMELINE.ssrc,
        first: 7_u16.wrapping_add(lost as u16),
        missing: 1,
    };
    assert_eq!(wanted, expected);
    assert!(speaker.stream.buffer.frame(timestamp(lost)).is_none());
    responder.repeat(&packet_at(lost), to);
    soon(&mut || {
        speaker.turn().unwrap();
        speaker.stream.buffer.frame(timestamp(lost)).is_some()
    })
}

#[test]
fn a_lost_packet_is_asked_for_and_taken() {
    // A machine that is held up for long can miss the time for it.
    assert!((0..20).any(|_| is_repaired()));
}

/// Calculation only: no card, no network, and no other work beside it.
#[test]
#[ignore = "cost probe; run optimized"]
fn measure_what_a_block_costs() {
    const BLOCKS: u32 = 2_000;
    let responder = Responder::bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let mut speaker = Imitation::new(&responder, 0, 0, 0.0);
    speaker.ask(&responder, 0);
    for bytes in packets(100) {
        speaker.insert(&bytes);
    }
    let mut block = [0; BLOCK_BYTES];
    for _ in 0..5 {
        let began = std::time::Instant::now();
        for index in 0..BLOCKS {
            // Between two samples, and always where there is music.
            let heard = (LEAD_NS + 100 * MS) as i64 + i64::from(index % 1_000) * 7_919;
            speaker.stream.cursor = None;
            speaker.stream.fill(Some(heard), 0, &mut block);
            std::hint::black_box(&block);
        }
        let each = began.elapsed() / BLOCKS;
        let share = each.as_secs_f64() * 48_000.0 / BLOCK_FRAMES as f64 * 100.0;
        println!("{each:?} for each block, {share:.3} % of one processor");
    }
}

#[test]
fn two_speakers_on_one_computer_both_get_the_music() {
    let sender = loop {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        if let Some(address) = Address::new(socket.local_addr().unwrap()) {
            drop(socket);
            break address;
        }
    };
    let follower = Follower::connect(sender.time()).unwrap();
    let time = follower.socket();
    let mut speakers = [join(sender, time), join(sender, time)].map(Result::unwrap);
    let group = sender.group(Ipv4Addr::LOCALHOST).unwrap();
    let music = group.sender(sender.music(), 0, true).unwrap();
    music.send(&packet_at(0)).unwrap();
    for speaker in &mut speakers {
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while speaker.receive_packet().unwrap().is_none() {
            assert!(std::time::Instant::now() < end, "nothing arrived");
            thread::sleep(Duration::from_millis(1));
        }
    }
}
