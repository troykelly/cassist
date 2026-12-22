//! Deterministic long-run pacing with injected wake latency. Virtual time only;
//! nothing here measures a real timer, the wire or a receiver.
use super::{seek_successor::*, *};
use crate::fanout::Profile;
use std::{cell::Cell, time::Duration};

const PACKETS: u64 = 10_000;
const PERIOD: u64 = 1_000_000;
const GAP: u64 = 500_000;
const FIRST_SEQUENCE: u16 = 60_000;
// Virtual time spent per send, before the owner next looks at the clock.
const SEND_COST: u64 = 2_000;

struct Sent {
    at: u64,
    sequence: u16,
    timestamp: u32,
    left: i16,
}

#[derive(Clone, Copy)]
struct Seek {
    packet: u64,
    frame: u64,
}

struct Outcome {
    /// Opening edge of the first packet window; later ones follow by PERIOD.
    open: u64,
    sent: Vec<Sent>,
    error: Option<StreamError>,
}

fn install(apply: &mut SeekApply<'_>) {
    assert!(apply(
        Instant::now() + Duration::from_secs(30),
        &Instant::now
    ));
}

/// Drive the owner as its worker does: poll, sleep to the returned time plus
/// `latency(packet)`, poll again.
fn run(packets: u64, gap: u64, seek: Option<Seek>, mut latency: impl FnMut(u64) -> u64) -> Outcome {
    let wav = sealed_ramp(((packets + 4) * FRAMES as u64).try_into().unwrap());
    let (mut clock, admission) = clock();
    let profile = Profile::l16(&[0, 1]).unwrap();
    let owner = target(&mut clock, &admission, profile);
    let (control, mut render) = graph();
    let open = window::packet_window(&mut clock, admission.epoch(), NOW, START, BUDGET)
        .unwrap()
        .earliest_ns();
    let cancel = AtomicBool::new(false);
    let fence = HandoffFence::default();
    let mut output = output(profile);
    let mut prefix = [0.; SAMPLES];
    let now = Cell::new(NOW);
    let sent = RefCell::new(Vec::new());
    let error = 'run: {
        let ready = owner
            .reserve(
                wav.wave(),
                &output,
                COMPILED.content_frame,
                Graph {
                    control: &control,
                    render: &render,
                    source: SOURCE,
                    tap: TAP,
                },
                &mut clock,
                NOW,
                NOW + 1,
                &cancel,
            )
            .unwrap()
            .preroll(&mut prefix, || NOW)
            .unwrap();
        let mut stream = match ready.start_stream(
            &mut output,
            &control,
            &mut render,
            (SOURCE, TAP),
            &mut clock,
            NOW,
            StreamStart {
                fence: &fence,
                budget: BUDGET,
                min_gap_ns: gap.try_into().unwrap(),
                ssrc: 7,
                sequence: FIRST_SEQUENCE,
            },
            |packet| {
                let header = packet.header();
                sent.borrow_mut().push(Sent {
                    at: now.get(),
                    sequence: u16::from_be_bytes(header[2..4].try_into().unwrap()),
                    timestamp: u32::from_be_bytes(header[4..8].try_into().unwrap()),
                    left: i16::from_be_bytes(packet.payload()[..2].try_into().unwrap()),
                });
                Ok(())
            },
        ) {
            Ok(stream) => stream,
            Err(error) => break 'run Some(error),
        };
        let mut next_capture = 2;
        let mut staged = None;
        let mut index = 0;
        while index < packets {
            if let Some(job) = stream.request_decode().unwrap() {
                stream.receive(job.decode()).unwrap();
            }
            if let Some(seek) = seek.filter(|seek| seek.packet == index + 1 && staged.is_none()) {
                let work = stream
                    .seek_work(START + seek.packet * FRAMES as u64, seek.frame)
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(30);
                staged = Some(work.stage(&cancel, deadline).unwrap());
            }
            let capture = capture(admission.epoch(), next_capture);
            if capture.after_ns <= now.get() {
                admission.submit(&mut clock, now.get(), capture).unwrap();
                next_capture += 1;
            }
            let polled = stream.poll_owner(
                &mut clock,
                || Some(now.get()),
                |programme| {
                    let cut = START + seek?.packet * FRAMES as u64;
                    (programme == cut)
                        .then(|| staged.take())
                        .flatten()
                        .map(|ready| (ready, install as fn(&mut SeekApply<'_>)))
                },
            );
            match polled {
                Ok(StreamPoll::Sent) => {
                    index += 1;
                    now.set(now.get() + SEND_COST);
                }
                Ok(StreamPoll::WaitUntil(at)) => {
                    assert!(at > now.get(), "a wait must be in the future");
                    now.set(at + latency(index));
                }
                Ok(other) => panic!("packet {index}: {other:?}"),
                Err(error) => break 'run Some(error),
            }
        }
        assert!(staged.is_none(), "the seek was never applied");
        None
    };
    Outcome {
        open,
        sent: sent.into_inner(),
        error,
    }
}

impl Outcome {
    /// Exact sequence, timestamp and content, never early, never closer than
    /// the gap and never later than `max_late` after the window opened.
    fn check(&self, packets: u64, gap: u64, seek: Option<Seek>, max_late: u64) {
        assert_eq!(self.sent.len() as u64, packets);
        let first = self.sent[0].timestamp;
        for (index, packet) in (0_u64..).zip(&self.sent) {
            assert_eq!(packet.sequence, FIRST_SEQUENCE.wrapping_add(index as u16));
            let frames = index * FRAMES as u64;
            assert_eq!(packet.timestamp, first.wrapping_add(frames as u32));
            let content = match seek {
                Some(seek) if index >= seek.packet => {
                    seek.frame + (index - seek.packet) * FRAMES as u64
                }
                _ => COMPILED.content_frame + frames,
            };
            assert_eq!(packet.left, ramp(content), "packet {index}");
            let late = packet.at.checked_sub(self.open + index * PERIOD);
            assert!(
                late.is_some_and(|late| late <= max_late),
                "packet {index}: {late:?}"
            );
        }
        assert!(self.spacings().all(|spacing| spacing >= gap));
    }

    fn spacings(&self) -> impl Iterator<Item = u64> + '_ {
        self.sent.windows(2).map(|pair| pair[1].at - pair[0].at)
    }

    /// Packets sent closer to their predecessor than the media period.
    fn bunched(&self) -> usize {
        self.spacings()
            .filter(|&spacing| spacing < SCHEDULE_STEP_NS)
            .count()
    }
}

#[test]
fn constant_wake_latency_never_accumulates() {
    const LATENCY: u64 = 60_000;
    let run = run(PACKETS, GAP, None, |_| LATENCY);
    assert!(run.error.is_none(), "{:?}", run.error);
    // The first send fixes the schedule, so its own latency is worked off at
    // 1 us per packet instead of by a burst.
    run.check(PACKETS, SCHEDULE_STEP_NS, None, 2 * LATENCY);
    for (index, packet) in (0_u64..).zip(&run.sent).skip(100) {
        assert_eq!(packet.at, run.open + index * PERIOD + LATENCY);
    }
}

#[test]
fn jittered_wakes_stay_bounded() {
    const JITTER: u64 = 300_000;
    let mut state = 1_u64;
    let run = run(PACKETS, GAP, None, |_| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % (JITTER + 1)
    });
    assert!(run.error.is_none(), "{:?}", run.error);
    run.check(PACKETS, GAP, None, 2 * JITTER);
    for (index, packet) in (0_u64..).zip(&run.sent).skip(400) {
        assert!(packet.at <= run.open + index * PERIOD + JITTER);
    }
}

#[test]
fn stall_inside_the_window_recovers_with_bounded_bunching() {
    const STALL: u64 = 1_900_000;
    const LATENCY: u64 = 60_000;
    for gap in [MIN_GAP_NS, MAX_GAP_NS] {
        let run = run(PACKETS, gap, None, |packet| {
            if packet == 5_000 {
                STALL
            } else {
                LATENCY
            }
        });
        assert!(run.error.is_none(), "{:?}", run.error);
        run.check(PACKETS, gap, None, STALL);
        let bound = STALL / (PERIOD - gap - LATENCY) + 1;
        assert!((1..=bound).contains(&(run.bunched() as u64)));
        for (index, packet) in (0_u64..).zip(&run.sent).skip(5_010) {
            assert_eq!(packet.at, run.open + index * PERIOD + LATENCY);
        }
    }
}

#[test]
fn stall_beyond_the_window_ends_without_sending() {
    let run = run(PACKETS, GAP, None, |packet| {
        if packet == 5_000 {
            1_950_000
        } else {
            60_000
        }
    });
    assert!(matches!(
        run.error,
        Some(StreamError::Timing(window::Error::Late))
    ));
    run.check(5_000, SCHEDULE_STEP_NS, None, 120_000);
}

#[test]
fn a_late_first_send_does_not_start_a_burst() {
    const LATE: u64 = 1_500_000;
    let run = run(100, GAP, None, |packet| if packet == 0 { LATE } else { 0 });
    assert!(run.error.is_none(), "{:?}", run.error);
    run.check(100, SCHEDULE_STEP_NS, None, LATE);
}

#[test]
fn late_seek_keeps_the_schedule_through_a_stalled_boundary() {
    const STALL: u64 = 1_500_000;
    const LATENCY: u64 = 60_000;
    let seek = Some(Seek {
        packet: 9_000,
        frame: 80,
    });
    let run = run(PACKETS, GAP, seek, |packet| {
        if packet == 9_000 {
            STALL
        } else {
            LATENCY
        }
    });
    assert!(run.error.is_none(), "{:?}", run.error);
    run.check(PACKETS, GAP, seek, STALL);
    let bound = STALL / (PERIOD - GAP - LATENCY) + 1;
    assert!((1..=bound).contains(&(run.bunched() as u64)));
}

#[test]
fn gaps_that_cannot_sustain_or_bound_output_are_refused() {
    for gap in [1, MIN_GAP_NS - 1, MAX_GAP_NS + 1, 999_001, 1_100_000] {
        let run = run(1, gap, None, |_| 0);
        assert!(
            matches!(run.error, Some(StreamError::InvalidCadence)),
            "{gap}"
        );
        assert!(run.sent.is_empty());
    }
}
