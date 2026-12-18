use cassist_engine::broadcast_clock::*;

fn config() -> Config {
    Config {
        sample_rate: 48_000.try_into().unwrap(),
        max_age_ns: 1_000_000_000.try_into().unwrap(),
        min_spacing_ns: 10_000_000.try_into().unwrap(),
        horizon_frames: 48_000.try_into().unwrap(),
        max_error_ns: 100_000.try_into().unwrap(),
        max_rate_error_ppb: 10_000,
    }
}
fn domain(profile: Profile) -> Domain {
    Domain {
        profile,
        number: 0,
        grandmaster: [1; 8],
        time_base: 9,
    }
}
const START: u64 = (1 << 32) - 480;
const T0: u64 = 1_000_000_000_000;
const M0: u64 = 7_000_000_000;
fn observation(epoch: Epoch, domain: Domain, n: u64) -> Observation {
    Observation {
        epoch,
        domain,
        monotonic_ns: M0 + n * 100_000_000,
        frame: START + n * 4800,
        network_ns: T0 + n * 100_000_000,
        error_ns: 100,
        locked: true,
        traceable: true,
    }
}
fn acquire(clock: &mut BroadcastClock, domain: Domain) -> Epoch {
    let epoch = clock.arm(domain, M0).unwrap();
    let first = observation(epoch, domain, 0);
    assert_eq!(
        clock.observe(first.monotonic_ns, first),
        Ok(Status::Acquiring)
    );
    assert_eq!(
        clock.network_time(epoch, M0, START),
        Err(Error::Unqualified)
    );
    let second = observation(epoch, domain, 1);
    assert_eq!(
        clock.observe(second.monotonic_ns, second),
        Ok(Status::Qualified)
    );
    epoch
}

#[test]
fn rx_and_tx_use_one_qualified_mapping_across_wrap_and_allow_reordering() {
    let mut clock = BroadcastClock::new(config()).unwrap();
    let epoch = acquire(&mut clock, domain(Profile::Aes67Ptp));
    let now = M0 + 100_000_000;
    assert_eq!(
        clock.network_time(epoch, now, START + 480),
        Ok(T0 + 10_000_000)
    );
    assert_eq!(
        clock.programme_frame(epoch, now, T0 + 10_000_000),
        Ok(1 << 32)
    );
    let reference = RtpReference {
        epoch,
        frame: START,
        timestamp: u32::MAX - 479,
    };
    assert_eq!(clock.rtp_timestamp(reference, now, START + 481), Ok(1));
    assert_eq!(clock.rtp_frame(reference, now, 1), Ok(START + 481));
    assert_eq!(clock.rtp_frame(reference, now, u32::MAX), Ok(START + 479));
    for delta in [0, 1, 2, 479, 480, 481, 4800, 9700] {
        let frame = START + delta;
        let ts = clock.network_time(epoch, now, frame).unwrap();
        assert_eq!(clock.programme_frame(epoch, now, ts), Ok(frame));
    }
    assert_eq!(
        clock.network_time(epoch, now, START + 100_000),
        Err(Error::OutOfWindow)
    );
    assert_eq!(
        clock.rtp_frame(reference, now, 1 << 31),
        Err(Error::OutOfWindow)
    );
}

#[test]
fn expiry_loss_and_step_suspend_both_directions_require_new_epoch() {
    let mut clock = BroadcastClock::new(config()).unwrap();
    let d = domain(Profile::SmpteSt2059);
    let epoch = acquire(&mut clock, d);
    let mut drift = observation(epoch, d, 2);
    drift.network_ns += 300; // 3 ppm between the two samples
    assert_eq!(
        clock.observe(drift.monotonic_ns, drift),
        Ok(Status::Qualified)
    );
    assert_eq!(
        clock.network_time(epoch, drift.monotonic_ns, START + 480),
        Ok(T0 + 10_000_000)
    );
    let mut step = observation(epoch, d, 3);
    step.network_ns += 300_000;
    assert_eq!(clock.observe(step.monotonic_ns, step), Err(Error::Step));
    assert_eq!(
        clock.status(step.monotonic_ns),
        Status::Suspended(Error::Step)
    );
    assert_eq!(
        clock.programme_frame(epoch, step.monotonic_ns, T0),
        Err(Error::Unqualified)
    );
    let next = observation(epoch, d, 4);
    assert_eq!(
        clock.observe(next.monotonic_ns, next),
        Err(Error::Unqualified)
    );
    let rearmed = clock.arm(d, next.monotonic_ns).unwrap();
    assert_ne!(epoch, rearmed);
    assert_eq!(
        clock.observe(next.monotonic_ns, next),
        Err(Error::StaleEpoch)
    );
    let first = observation(rearmed, d, 4);
    let second = observation(rearmed, d, 5);
    assert_eq!(
        clock.observe(first.monotonic_ns, first),
        Ok(Status::Acquiring)
    );
    assert_eq!(
        clock.observe(second.monotonic_ns, second),
        Ok(Status::Qualified)
    );
    let now = second.monotonic_ns + config().max_age_ns.get() + 1;
    assert_eq!(
        clock.network_time(rearmed, now, second.frame),
        Err(Error::Expired)
    );
    assert_eq!(clock.status(now), Status::Suspended(Error::Expired));
    assert_eq!(
        clock.programme_frame(rearmed, now, second.network_ns),
        Err(Error::Unqualified)
    );
}

#[test]
fn profiles_and_grandmaster_generations_never_share_qualification() {
    for profile in [
        Profile::RavennaPtp,
        Profile::Gptp8021As,
        Profile::SmpteSt2059,
    ] {
        let mut clock = BroadcastClock::new(config()).unwrap();
        let epoch = acquire(&mut clock, domain(Profile::Aes67Ptp));
        let wrong = observation(epoch, domain(profile), 2);
        assert_eq!(
            clock.observe(wrong.monotonic_ns, wrong),
            Err(Error::ForeignDomain)
        );
        assert_eq!(
            clock.status(wrong.monotonic_ns),
            Status::Suspended(Error::ForeignDomain)
        );
    }
    let mut clock = BroadcastClock::new(config()).unwrap();
    let d = domain(Profile::Gptp8021As);
    let epoch = acquire(&mut clock, d);
    let wrong = observation(epoch, Domain { time_base: 10, ..d }, 2);
    assert_eq!(
        clock.observe(wrong.monotonic_ns, wrong),
        Err(Error::ForeignDomain)
    );
}

#[test]
fn invalid_and_foreign_observations_do_not_fabricate_lock() {
    let d = domain(Profile::RavennaPtp);
    let mut clock = BroadcastClock::new(config()).unwrap();
    let epoch = acquire(&mut clock, d);
    let mut other = BroadcastClock::new(config()).unwrap();
    let foreign = other.arm(d, M0).unwrap();
    assert_eq!(
        clock.network_time(foreign, M0 + 100_000_000, START),
        Err(Error::StaleEpoch)
    );
    let stale = observation(epoch, d, 0);
    assert_eq!(
        clock.observe(M0 + 100_000_000, stale),
        Err(Error::StaleObservation)
    );
    let mut lost = observation(epoch, d, 2);
    lost.locked = false;
    assert_eq!(
        clock.observe(lost.monotonic_ns, lost),
        Err(Error::Unqualified)
    );
    assert_eq!(
        clock.status(lost.monotonic_ns),
        Status::Suspended(Error::Unqualified)
    );
    let epoch = clock.arm(d, lost.monotonic_ns).unwrap();
    let mut untraceable = observation(epoch, d, 3);
    untraceable.traceable = false;
    assert_eq!(
        clock.observe(untraceable.monotonic_ns, untraceable),
        Err(Error::Unqualified)
    );
}

#[test]
fn monotonic_regression_is_never_reinterpreted_as_clock_recovery() {
    let mut clock = BroadcastClock::new(config()).unwrap();
    let epoch = acquire(&mut clock, domain(Profile::Aes67Ptp));
    assert_eq!(clock.network_time(epoch, M0, START), Err(Error::Monotonic));
    assert_eq!(
        clock.status(M0 + 100_000_000),
        Status::Suspended(Error::Monotonic)
    );
    assert_eq!(
        clock.arm(domain(Profile::Aes67Ptp), M0),
        Err(Error::Monotonic)
    );
}

#[test]
fn stale_or_tightly_spaced_evidence_cannot_extend_deadline() {
    let mut clock = BroadcastClock::new(config()).unwrap();
    let d = domain(Profile::Gptp8021As);
    let epoch = acquire(&mut clock, d);
    let good = observation(epoch, d, 1);
    let early = Observation {
        monotonic_ns: good.monotonic_ns + 1,
        ..good
    };
    assert_eq!(
        clock.observe(early.monotonic_ns, early),
        Err(Error::StaleObservation)
    );
    let boundary = good.monotonic_ns + config().max_age_ns.get();
    assert_eq!(clock.observe(boundary, good), Err(Error::StaleObservation));
    assert_eq!(clock.status(boundary), Status::Qualified);
    assert_eq!(
        clock.status(boundary + 1),
        Status::Suspended(Error::Expired)
    );
}

#[test]
fn configured_error_budget_and_checked_endpoints_fail_closed() {
    let mut invalid = config();
    invalid.max_error_ns = 1.try_into().unwrap();
    assert!(matches!(BroadcastClock::new(invalid), Err(Error::Config)));
    let mut clock = BroadcastClock::new(config()).unwrap();
    let d = domain(Profile::RavennaPtp);
    let epoch = clock.arm(d, M0).unwrap();
    let first = Observation {
        frame: u64::MAX - 5000,
        network_ns: u64::MAX - 100_000_001,
        ..observation(epoch, d, 0)
    };
    let second = Observation {
        frame: u64::MAX - 200,
        network_ns: u64::MAX - 1,
        ..observation(epoch, d, 1)
    };
    clock.observe(first.monotonic_ns, first).unwrap();
    clock.observe(second.monotonic_ns, second).unwrap();
    assert_eq!(
        clock.network_time(epoch, second.monotonic_ns, second.frame + 1),
        Err(Error::Overflow)
    );
    let reference = RtpReference {
        epoch,
        frame: second.frame,
        timestamp: 5,
    };
    assert_eq!(
        clock.rtp_frame(reference, second.monotonic_ns, 5 + (1 << 31)),
        Err(Error::AmbiguousRtp)
    );
    assert_eq!(
        clock.rtp_frame(reference, second.monotonic_ns, 205 + 1),
        Err(Error::Overflow)
    );
    clock.suspend(epoch, second.monotonic_ns).unwrap();
    let fresh = clock.arm(d, second.monotonic_ns).unwrap();
    assert_eq!(
        clock.suspend(epoch, second.monotonic_ns),
        Err(Error::StaleEpoch)
    );
    let rewind = observation(fresh, d, 2);
    assert_eq!(clock.observe(rewind.monotonic_ns, rewind), Err(Error::Step));
}
