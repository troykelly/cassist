use cassist_engine::broadcast_clock::{
    ptp::{Admission, Capture, Error, Servo, Source},
    BroadcastClock, Config, Domain, Epoch, Error as ClockError, Observation, Profile, Status,
};
use std::{hint::black_box, time::Instant};
#[path = "ptp_admission/window.rs"]
mod window;
const STEP: u64 = 100_000_000;
fn source() -> Source {
    Source {
        ifindex: 10.try_into().unwrap(),
        phc_index: 0,
        generation: 1.try_into().unwrap(),
        domain: Domain {
            profile: Profile::Aes67Ptp,
            number: 12,
            grandmaster: [1; 8],
            time_base: 7,
        },
    }
}
fn clock() -> BroadcastClock {
    BroadcastClock::new(Config {
        sample_rate: 48000.try_into().unwrap(),
        min_spacing_ns: STEP.try_into().unwrap(),
        max_age_ns: (STEP * 2).try_into().unwrap(),
        horizon_frames: 4800.try_into().unwrap(),
        max_rate_error_ppb: 1000,
        max_error_ns: 5000.try_into().unwrap(),
    })
    .unwrap()
}
fn capture(epoch: Epoch, i: u64) -> Capture {
    Capture {
        epoch,
        source: source(),
        servo: Servo::LockedFollower,
        ptp_timescale: true,
        time_traceable: true,
        frequency_traceable: true,
        hardware_timestamping: true,
        before_ns: i * STEP,
        after_ns: i * STEP + 100,
        frame: i * 4800,
        phc_tai_ns: i * STEP + 1_000_000_000,
        offset_ns: -50,
        clock_error_ns: 100.try_into().unwrap(),
        latch_error_ns: 50.try_into().unwrap(),
    }
}
fn submit(a: &Admission, c: &mut BroadcastClock, i: u64) -> Status {
    let s = capture(a.epoch(), i);
    a.submit(c, s.after_ns, s).unwrap()
}
fn active() -> (BroadcastClock, Admission) {
    let mut c = clock();
    let a = Admission::arm(&mut c, source(), 0).unwrap();
    assert_eq!(submit(&a, &mut c, 0), Status::Acquiring);
    assert_eq!(submit(&a, &mut c, 1), Status::Qualified);
    (c, a)
}
#[test]
fn incompatible_profile_identity_or_index_cannot_arm() {
    for i in 0..5 {
        let mut s = source();
        match i {
            0 => s.domain.profile = Profile::Gptp8021As,
            1 => s.domain.number = 128,
            2 => s.domain.grandmaster = [0; 8],
            3 => s.domain.grandmaster = [255; 8],
            _ => s.phc_index = u32::MAX,
        };
        let mut c = clock();
        assert!(matches!(
            Admission::arm(&mut c, s, 0),
            Err(Error::Unsupported)
        ));
        assert_eq!(c.status(0), Status::Idle);
    }
}
#[test]
fn invalidation_is_immediate_even_on_same_tick_and_only_for_current_epoch() {
    for i in 0..17 {
        let (mut c, a) = active();
        let mut s = capture(a.epoch(), 1);
        match i {
            0 => s.source.ifindex = 2.try_into().unwrap(),
            1 => s.source.phc_index = 1,
            2 => s.source.generation = 3.try_into().unwrap(),
            3 => s.source.domain.number += 1,
            4 => s.source.domain.time_base += 1,
            5 => s.source.domain.grandmaster[2] += 1,
            6 => s.source.domain.profile = Profile::RavennaPtp,
            7 => s.servo = Servo::Holdover,
            8 => s.servo = Servo::Acquiring,
            9 => s.servo = Servo::Fault,
            10 => s.hardware_timestamping = false,
            11 => s.frequency_traceable = false,
            12 => s.time_traceable = false,
            13 => s.ptp_timescale = false,
            14 => s.after_ns = s.before_ns - 1,
            15 => s.after_ns += 1,
            _ => s.phc_tai_ns = 0,
        };
        let expected = match i {
            0..=6 => Error::SourceChanged,
            7..=10 => Error::Unlocked,
            11..=13 => Error::Untraceable,
            _ => Error::CaptureWindow,
        };
        assert_eq!(a.submit(&mut c, STEP + 100, s), Err(expected));
        assert!(matches!(c.status(STEP + 100), Status::Suspended(_)));
        let b = Admission::arm(&mut c, source(), 2 * STEP).unwrap();
        assert_eq!(submit(&b, &mut c, 2), Status::Acquiring);
        assert_eq!(submit(&b, &mut c, 3), Status::Qualified);
        assert_eq!(a.lost(&mut c, 0), Err(Error::Clock(ClockError::StaleEpoch)));
        assert_eq!(
            b.submit(&mut c, 0, s),
            Err(Error::Clock(ClockError::StaleEpoch))
        );
        assert_eq!(
            a.submit(&mut c, 0, s),
            Err(Error::Clock(ClockError::StaleEpoch))
        );
        assert_eq!(c.status(3 * STEP + 100), Status::Qualified);
        b.lost(&mut c, 3 * STEP + 100).unwrap();
        assert!(matches!(c.status(3 * STEP + 100), Status::Suspended(_)));
    }
}
#[test]
fn budget_charges_offset_bracket_latch_and_anchor_without_wrapping() {
    for i in 0..7 {
        let (mut c, a) = active();
        let mut s = capture(a.epoch(), 2);
        match i {
            0 => s.offset_ns = i64::MIN,
            1 => s.latch_error_ns = u64::MAX.try_into().unwrap(),
            2 => s.clock_error_ns = 4100.try_into().unwrap(),
            3 => s.offset_ns = -4100,
            4 => s.after_ns += 3900,
            5 => s.frame += 1,
            _ => s.phc_tai_ns += 101,
        };
        let reason = a.submit(&mut c, s.after_ns, s).unwrap_err();
        assert!(matches!(c.status(s.after_ns), Status::Suspended(_)));
        assert_eq!(
            reason,
            match i {
                0 | 1 => Error::Uncertainty,
                _ => Error::Clock(ClockError::Step),
            }
        );
    }
}
#[test]
fn duplicate_does_not_extend_earliest_edge_freshness() {
    let (mut c, a) = active();
    let s = capture(a.epoch(), 1);
    assert_eq!(
        a.submit(&mut c, 3 * STEP, s),
        Err(Error::Clock(ClockError::StaleObservation))
    );
    assert_eq!(c.status(3 * STEP), Status::Qualified);
    assert_eq!(
        c.status(3 * STEP + 1),
        Status::Suspended(ClockError::Expired)
    );
}
fn direct(s: Capture) -> Observation {
    Observation {
        epoch: s.epoch,
        domain: s.source.domain,
        monotonic_ns: s.before_ns,
        frame: s.frame,
        network_ns: s.phc_tai_ns,
        error_ns: 300,
        locked: true,
        traceable: true,
    }
}

#[test]
fn raw_observation_cannot_refresh_a_ptp_epoch() {
    let (mut c, a) = active();
    let s = capture(a.epoch(), 2);
    assert_eq!(
        c.observe(s.after_ns, direct(s)),
        Err(ClockError::Unqualified)
    );
    assert_eq!(
        c.status(s.after_ns),
        Status::Suspended(ClockError::Unqualified)
    );
}

#[test]
#[ignore = "manual constrained evidence path measurement"]
fn measure_ptp_admission() {
    const COUNT: u64 = 500_000;
    let mut samples = [[0; 7]; 2];
    for trial in [0, 1, 2, 3, 4, 5, 6] {
        for mode in [trial % 2, 1 - trial % 2] {
            let (mut c, a) = active();
            let epoch = if mode == 0 {
                c = clock();
                let epoch = c.arm(source().domain, 0).unwrap();
                for i in 0..2 {
                    let s = capture(epoch, i);
                    c.observe(s.after_ns, direct(s)).unwrap();
                }
                epoch
            } else {
                a.epoch()
            };
            let start = Instant::now();
            for i in 2..COUNT + 2 {
                let s = capture(epoch, i);
                let status = if mode == 0 {
                    c.observe(s.after_ns, black_box(direct(s))).unwrap()
                } else {
                    a.submit(&mut c, s.after_ns, black_box(s)).unwrap()
                };
                assert_eq!(status, Status::Qualified);
            }
            samples[mode][trial] = start.elapsed().as_nanos() / u128::from(COUNT);
        }
    }
    for row in &mut samples {
        row.sort();
    }
    println!(
        "direct_ns={} admission_ns={} binding_bytes={} capture_bytes={}",
        samples[0][3],
        samples[1][3],
        size_of::<Admission>(),
        size_of::<Capture>()
    );
}
