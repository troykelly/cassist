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

struct Case {
    packets: u64,
    gap: u64,
    /// Replaces the gap after admission, to show what admission prevents.
    unchecked_gap: Option<u64>,
    rate: u64,
    seek: Option<Seek>,
}

const CASE: Case = Case {
    packets: PACKETS,
    gap: GAP,
    unchecked_gap: None,
    rate: NOMINAL,
    seek: None,
};

struct Outcome {
    /// Opening edge of the first packet window.
    open: u64,
    rate: u64,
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
fn run(case: Case, mut latency: impl FnMut(u64) -> u64) -> Outcome {
    let Case {
        packets,
        gap,
        unchecked_gap,
        rate,
        seek,
    } = case;
    // The wider error allowance needs a longer lead for a similar window.
    let budget = Budget {
        max_lead_ns: max_lead(rate),
        ..BUDGET
    };
    let wav = sealed_ramp(((packets + 4) * FRAMES as u64).try_into().unwrap());
    let (mut clock, admission) = clock(rate);
    let profile = Profile::l16(&[0, 1]).unwrap();
    let owner = target(&mut clock, &admission, profile);
    let (control, mut render) = graph();
    // Activate the submitted graph, as the render path does before a start.
    render.begin_block();
    let open = window::packet_window(&mut clock, admission.epoch(), NOW, START, budget)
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
                budget,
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
        if let Some(gap) = unchecked_gap {
            stream.state.as_mut().unwrap().min_gap_ns = gap.try_into().unwrap();
        }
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
            let capture = capture(admission.epoch(), next_capture, rate);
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
        rate,
        sent: sent.into_inner(),
        error,
    }
}

fn max_lead(rate: u64) -> u64 {
    if rate == NOMINAL {
        BUDGET.max_lead_ns
    } else {
        5_200_000
    }
}

impl Outcome {
    /// Opening edge of a packet window on a perfectly even clock.
    fn opening(&self, index: u64) -> u64 {
        self.open + index * PERIOD * NOMINAL / self.rate
    }

    /// Real openings hold the nominal period between captures, then move by the
    /// whole rate error of one capture interval.
    fn capture_step(&self) -> u64 {
        if self.rate == NOMINAL {
            0
        } else {
            62_500
        }
    }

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
            let (opening, step) = (self.opening(index), self.capture_step());
            assert!(
                (opening - step..=opening + max_late + step).contains(&packet.at),
                "packet {index}: sent {} for {opening}",
                packet.at
            );
        }
        assert!(self.spacings().all(|spacing| spacing >= gap));
    }

    fn spacings(&self) -> impl Iterator<Item = u64> + '_ {
        self.sent.windows(2).map(|pair| pair[1].at - pair[0].at)
    }

    /// Packets sent closer to their predecessor than the schedule steps.
    fn bunched(&self) -> usize {
        self.spacings()
            .filter(|&spacing| spacing < SCHEDULE_STEP_NS)
            .count()
    }
}

#[test]
fn constant_wake_latency_never_accumulates() {
    const LATENCY: u64 = 60_000;
    let run = run(CASE, |_| LATENCY);
    assert!(run.error.is_none(), "{:?}", run.error);
    // The first send fixes the schedule, so its own latency is worked off over
    // a few packets instead of by a burst.
    run.check(PACKETS, SCHEDULE_STEP_NS, None, 2 * LATENCY);
    for (index, packet) in (0_u64..).zip(&run.sent).skip(100) {
        assert_eq!(packet.at, run.opening(index) + LATENCY);
    }
}

/// The rule this owner replaced: at least 999,001 ns after the actual send. It
/// loses 59,001 ns of every 60 us wake, so the same stream drifts out of its
/// window. Admission refuses the gap; set it afterwards to reach the drift.
#[test]
fn spacing_from_the_actual_send_drifts_out_of_the_window() {
    const LATENCY: u64 = 60_000;
    let run = run(
        Case {
            unchecked_gap: Some(999_001),
            ..CASE
        },
        |_| LATENCY,
    );
    assert!(matches!(
        run.error,
        Some(StreamError::Timing(window::Error::Late))
    ));
    assert_eq!(run.sent.len(), 32);
    for (index, packet) in (0_u64..).zip(&run.sent) {
        assert_eq!(packet.at, run.opening(index) + LATENCY + index * 59_001);
    }
}

#[test]
fn slowest_and_fastest_clocks_never_accumulate_lateness() {
    const LATENCY: u64 = 60_000;
    for rate in [SLOWEST, FASTEST] {
        let run = run(Case { rate, ..CASE }, |_| LATENCY);
        assert!(run.error.is_none(), "{rate}: {:?}", run.error);
        run.check(PACKETS, GAP, None, LATENCY);
    }
}

#[test]
fn late_first_send_regains_stall_margin_at_every_accepted_rate() {
    const LATE: u64 = 1_500_000;
    const LATENCY: u64 = 60_000;
    for rate in [SLOWEST, NOMINAL, FASTEST] {
        let packets = 4_000;
        let run = run(
            Case {
                packets,
                rate,
                ..CASE
            },
            |packet| match packet {
                0 => LATE,
                // Together with the first delay this exceeds the window.
                3_000 => 1_000_000,
                _ => LATENCY,
            },
        );
        assert!(run.error.is_none(), "{rate}: {:?}", run.error);
        run.check(packets, GAP, None, LATE + LATENCY);
    }
}

#[test]
fn least_time_to_a_boundary_is_a_lower_bound() {
    const STALL: u64 = 1_900_000;
    for rate in [SLOWEST, NOMINAL, FASTEST] {
        // Leave from the end of a window, then catch up as fast as admitted.
        let run = run(
            Case {
                gap: MIN_GAP_NS,
                rate,
                ..CASE
            },
            |packet| if packet % 2_500 == 0 { STALL } else { 0 },
        );
        assert!(run.error.is_none(), "{rate}: {:?}", run.error);
        for from in (0..run.sent.len()).step_by(100) {
            for to in (from + 1..run.sent.len()).step_by(7) {
                let least = least_ns((to - from) as u64, MIN_GAP_NS, max_lead(rate)).unwrap();
                let taken = run.sent[to].at - run.sent[from].at;
                assert!(taken >= least, "{rate}: {from} to {to}: {taken} < {least}");
            }
        }
    }
    assert_eq!(least_ns(2, GAP, 58_000_000), Some(2 * GAP));
    assert_eq!(least_ns(5_000, GAP, 58_000_000), Some(4_937_000_000));
    assert_eq!(least_ns(u64::MAX, GAP, 58_000_000), None);
}

#[test]
fn jittered_wakes_stay_bounded() {
    const JITTER: u64 = 300_000;
    let mut state = 1_u64;
    let run = run(CASE, |_| {
        // The two numbers are those of Knuth's MMIX generator: The Art of Computer
        // Programming, volume 2. Only the numbers are used, no program.
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % (JITTER + 1)
    });
    assert!(run.error.is_none(), "{:?}", run.error);
    run.check(PACKETS, GAP, None, 2 * JITTER);
    for (index, packet) in (0_u64..).zip(&run.sent).skip(400) {
        assert!(packet.at <= run.opening(index) + JITTER);
    }
}

#[test]
fn stall_inside_the_window_recovers_with_bounded_bunching() {
    const STALL: u64 = 1_900_000;
    const LATENCY: u64 = 60_000;
    for gap in [MIN_GAP_NS, MAX_GAP_NS] {
        let run = run(Case { gap, ..CASE }, |packet| {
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
            assert_eq!(packet.at, run.opening(index) + LATENCY);
        }
    }
}

#[test]
fn stall_beyond_the_window_ends_without_sending() {
    let run = run(
        CASE,
        |packet| {
            if packet == 5_000 {
                1_950_000
            } else {
                60_000
            }
        },
    );
    assert!(matches!(
        run.error,
        Some(StreamError::Timing(window::Error::Late))
    ));
    run.check(5_000, SCHEDULE_STEP_NS, None, 120_000);
}

#[test]
fn a_late_first_send_does_not_start_a_burst() {
    const LATE: u64 = 1_500_000;
    let packets = 100;
    let run = run(
        Case { packets, ..CASE },
        |packet| {
            if packet == 0 {
                LATE
            } else {
                0
            }
        },
    );
    assert!(run.error.is_none(), "{:?}", run.error);
    run.check(packets, SCHEDULE_STEP_NS, None, LATE);
    // 50 us per packet works off the whole delay.
    let recovered = LATE / (PERIOD - SCHEDULE_STEP_NS);
    for (index, packet) in (0_u64..).zip(&run.sent).skip(recovered as usize) {
        assert_eq!(packet.at, run.opening(index));
    }
}

#[test]
fn late_seek_keeps_the_schedule_through_a_stalled_boundary() {
    const STALL: u64 = 1_500_000;
    const LATENCY: u64 = 60_000;
    let seek = Some(Seek {
        packet: 9_000,
        frame: 80,
    });
    let run = run(Case { seek, ..CASE }, |packet| {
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
        let run = run(
            Case {
                packets: 1,
                gap,
                ..CASE
            },
            |_| 0,
        );
        assert!(
            matches!(run.error, Some(StreamError::InvalidCadence)),
            "{gap}"
        );
        assert!(run.sent.is_empty());
    }
}
