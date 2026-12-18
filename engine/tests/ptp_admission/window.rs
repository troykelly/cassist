use super::{
    active, capture, clock, direct, source, Admission, BroadcastClock, ClockError, Config, STEP,
};
use cassist_engine::broadcast_clock::ptp::window::{packet_window, Budget, Error};
use std::{hint::black_box, time::Instant};

const NOW: u64 = STEP + 100;
const FRAME: u64 = 5280;
const B: Budget = Budget {
    min_lead_ns: 1_000_000,
    max_lead_ns: 2_000_000,
    wire_delay_ns: 50_000,
    monotonic_delay_ns: 51_000,
    read_error_ns: 11,
};

#[test]
fn conservative_edges_inclusive_then_late() {
    let (mut c, a) = active();
    let e = a.epoch();
    // First programme frame 110ms. Independent TAI errors: 5000 phase,
    // 300 capture, 200 drift, 11 read. The wire can take another 50us.
    let w = packet_window(&mut c, e, NOW, FRAME, B).unwrap();
    assert_eq!(w.earliest_ns(), 108_005_511);
    assert_eq!(w.latest_ns(), 108_944_489);
    for t in [w.earliest_ns(), w.latest_ns()] {
        assert_eq!(
            packet_window(&mut c, e, t, FRAME, B).unwrap().earliest_ns(),
            t
        );
    }
    assert_eq!(
        packet_window(&mut c, e, w.latest_ns() + 1, FRAME, B),
        Err(Error::Late)
    );
}

#[test]
fn one_tick_or_impossible_and_invalid_budgets() {
    let (mut c, a) = active();
    let e = a.epoch();
    let mut b = Budget {
        max_lead_ns: B.min_lead_ns + 61_022,
        ..B
    };
    let w = packet_window(&mut c, e, NOW, FRAME, b).unwrap();
    assert_eq!(w.earliest_ns(), w.latest_ns());
    b.max_lead_ns -= 1;
    assert_eq!(
        packet_window(&mut c, e, NOW, FRAME, b),
        Err(Error::Infeasible)
    );
    for b in [
        Budget {
            min_lead_ns: 0,
            ..B
        },
        Budget {
            max_lead_ns: 1,
            ..B
        },
        Budget {
            wire_delay_ns: 0,
            ..B
        },
        Budget {
            monotonic_delay_ns: 0,
            ..B
        },
        Budget {
            read_error_ns: 0,
            ..B
        },
    ] {
        assert_eq!(
            packet_window(&mut c, e, NOW, FRAME, b),
            Err(Error::InvalidBudget)
        );
    }
    for b in [
        Budget {
            wire_delay_ns: u64::MAX,
            ..B
        },
        Budget {
            monotonic_delay_ns: u64::MAX,
            ..B
        },
        Budget {
            read_error_ns: u64::MAX,
            ..B
        },
    ] {
        assert_eq!(
            packet_window(&mut c, e, NOW, FRAME, b),
            Err(Error::Infeasible)
        );
    }
    assert_eq!(
        packet_window(
            &mut c,
            e,
            NOW,
            FRAME,
            Budget {
                max_lead_ns: u64::MAX,
                ..B
            }
        )
        .unwrap()
        .earliest_ns(),
        NOW
    );
}

fn long_horizon(mono: u64, tai: u64) -> (BroadcastClock, Admission) {
    let mut c = BroadcastClock::new(Config {
        sample_rate: 48000.try_into().unwrap(),
        min_spacing_ns: STEP.try_into().unwrap(),
        max_age_ns: (2 * STEP + 1).try_into().unwrap(),
        horizon_frames: 24000.try_into().unwrap(),
        max_rate_error_ppb: 1000,
        max_error_ns: 5000.try_into().unwrap(),
    })
    .unwrap();
    let a = Admission::arm(&mut c, source(), mono).unwrap();
    for i in 0..=1 {
        let mut s = capture(a.epoch(), i);
        s.before_ns += mono;
        s.after_ns += mono;
        s.phc_tai_ns = tai + i * STEP;
        a.submit(&mut c, s.after_ns, s).unwrap();
    }
    (c, a)
}

#[test]
fn freshness_clips_delay_and_new_correlation_changes_window() {
    let (mut c, a) = long_horizon(0, 1_000_000_000);
    let e = a.epoch();
    // Fractional drift 200.000001 ns rounds up, not down.
    let w = packet_window(&mut c, e, NOW, FRAME, B).unwrap();
    assert_eq!(w.earliest_ns(), 108_005_512);
    let frame = 14_472; // 301.5 ms
    let old = packet_window(&mut c, e, NOW, frame, B).unwrap();
    assert_eq!(old.latest_ns(), 300_000_001 - 51_000 - 11);
    assert_eq!(
        packet_window(&mut c, e, NOW, frame + 48, B),
        Err(Error::NeedsRefresh)
    );
    let mut s = capture(e, 2);
    s.phc_tai_ns += 90;
    a.submit(&mut c, s.after_ns, s).unwrap();
    let fresh = packet_window(&mut c, e, s.after_ns, frame, B).unwrap();
    assert_eq!(fresh.earliest_ns() + 90, old.earliest_ns());
    assert!(fresh.latest_ns() > old.latest_ns());
    assert!(packet_window(&mut c, e, s.after_ns, frame + 48, B).is_ok());
    assert_eq!(
        packet_window(&mut c, e, 400_000_002, frame, B),
        Err(Error::Clock(ClockError::Expired))
    );
}

#[test]
fn stale_lost_untyped_and_out_of_range_are_not_opportunities() {
    let (mut c, a) = active();
    let e = a.epoch();
    assert!(packet_window(&mut c, e, NOW, 9600 - 47, B).is_ok());
    assert_eq!(
        packet_window(&mut c, e, NOW, 9600 - 46, B),
        Err(Error::Clock(ClockError::OutOfWindow))
    );
    assert_eq!(
        packet_window(&mut c, e, NOW, u64::MAX - 46, B),
        Err(Error::Overflow)
    );
    a.lost(&mut c, NOW).unwrap();
    assert_eq!(
        packet_window(&mut c, e, NOW, FRAME, B),
        Err(Error::Clock(ClockError::Unqualified))
    );
    let mut c = clock();
    let raw = c.arm(source().domain, 0).unwrap();
    for i in 0..=1 {
        let s = capture(raw, i);
        c.observe(s.after_ns, direct(s)).unwrap();
    }
    assert_eq!(
        packet_window(&mut c, e, 0, FRAME, B),
        Err(Error::Clock(ClockError::StaleEpoch))
    );
    assert_eq!(
        packet_window(&mut c, raw, NOW, FRAME, B),
        Err(Error::NotPtp)
    );
    let (mut c, a) = active();
    let mut s = capture(a.epoch(), 2);
    s.phc_tai_ns += 101;
    assert!(a.submit(&mut c, s.after_ns, s).is_err());
    assert_eq!(
        packet_window(&mut c, a.epoch(), s.after_ns, FRAME, B),
        Err(Error::Clock(ClockError::Unqualified))
    );
}

#[test]
fn absolute_clock_extremes_never_wrap() {
    let mono = u64::MAX - STEP - 1_000_000;
    let (mut c, a) = long_horizon(mono, 1_000_000_000);
    assert_eq!(
        packet_window(&mut c, a.epoch(), mono + NOW, FRAME, B),
        Err(Error::Overflow)
    );
    let (mut c, a) = long_horizon(0, u64::MAX - 110_980_000);
    assert_eq!(
        packet_window(&mut c, a.epoch(), NOW, FRAME, B),
        Err(Error::Overflow)
    );
    let (mut c, a) = long_horizon(0, u64::MAX - 110_500_000);
    assert_eq!(
        packet_window(&mut c, a.epoch(), NOW, FRAME, B),
        Err(Error::Clock(ClockError::Overflow))
    );
}

#[test]
fn every_advised_edge_survives_independent_extreme_errors() {
    // Check worst-case wire lead directly, without solving for the window.
    let (mut c, a) = active();
    let e = a.epoch();
    let mut count = 0;
    for frame in 4800..=9553 {
        for delay in [1, 25_000, 100_000] {
            let b = Budget {
                wire_delay_ns: delay,
                ..B
            };
            let p = i128::from(c.network_time(e, NOW, frame).unwrap());
            let safe = |t: u64| {
                let mut ok = true;
                for phase in [-5000, 5000] {
                    for reading in [-511, 511] {
                        for d in [0, i128::from(delay)] {
                            let lead = p + phase - (1_000_000_000 + i128::from(t) + reading + d);
                            ok &= (1_000_000..=2_000_000).contains(&lead);
                        }
                    }
                }
                ok
            };
            match packet_window(&mut c, e, NOW, frame, b) {
                Ok(w) => {
                    count += 1;
                    assert!(safe(w.earliest_ns()) && safe(w.latest_ns()));
                    assert!(!safe(w.latest_ns() + 1));
                    if w.earliest_ns() > NOW {
                        assert!(!safe(w.earliest_ns() - 1));
                    }
                }
                Err(Error::Late) => assert!(!safe(NOW)),
                other => panic!("{other:?}"),
            }
        }
    }
    assert!(count > 13_000);
}

#[test]
#[ignore = "manual constrained window cost probe"]
fn measure_packet_window() {
    let (mut c, a) = active();
    let e = a.epoch();
    let mut samples = [[0; 7]; 2];
    const COUNT: u64 = 500_000;
    for trial in [0, 1, 2, 3, 4, 5, 6] {
        for mode in [trial % 2, 1 - trial % 2] {
            let start = Instant::now();
            for i in 0..COUNT {
                let f = black_box(FRAME + i % 4000);
                if mode == 0 {
                    black_box(c.network_time(e, NOW, f).unwrap());
                    black_box(c.network_time(e, NOW, f + 47).unwrap());
                } else {
                    let w = packet_window(&mut c, e, NOW, f, black_box(B)).unwrap();
                    black_box((w.earliest_ns(), w.latest_ns()));
                }
            }
            samples[mode][trial] = start.elapsed().as_nanos() / u128::from(COUNT);
        }
    }
    for row in &mut samples {
        row.sort();
    }
    println!(
        "endpoints_ns={} packet_window_ns={}",
        samples[0][3], samples[1][3]
    );
}
