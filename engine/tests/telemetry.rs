use cassist_engine::telemetry::{Diagnostic, FlushOutcome, TelemetryPolicy};

#[test]
fn registration_and_telemetry_are_independent_in_all_four_states() {
    for registered in [false, true] {
        for telemetry in [false, true] {
            let mut policy = TelemetryPolicy::default();
            assert!(!policy.registration_opted_in());
            assert!(!policy.telemetry_opted_in());
            policy.set_registration_opt_in(registered);
            policy.record(Diagnostic::RenderUnderrun); // Before telemetry opt-in.
            policy.set_telemetry_opt_in(telemetry);
            assert_eq!(policy.registration_opted_in(), registered);
            assert_eq!(policy.telemetry_opted_in(), telemetry);
            assert_eq!(
                policy.flush(|_| panic!("pre-consent data")),
                FlushOutcome::Idle
            );

            policy.record(Diagnostic::SchedulerReset);
            let mut traffic = Vec::new();
            let outcome = policy.flush(|body| {
                traffic.push(*body);
                true
            });
            if telemetry {
                assert_eq!(outcome, FlushOutcome::Accepted);
                assert_eq!(traffic, [[1, 0, 1]]);
            } else {
                assert_eq!(outcome, FlushOutcome::Idle);
                assert!(traffic.is_empty());
            }
        }
    }
}

#[test]
fn revocation_drops_pending_data_and_reopt_in_starts_empty() {
    let mut policy = TelemetryPolicy::default();
    policy.set_registration_opt_in(true);
    policy.set_telemetry_opt_in(true);
    let record_both = |policy: &mut TelemetryPolicy| {
        policy.record(Diagnostic::RenderUnderrun);
        policy.record(Diagnostic::SchedulerReset);
    };
    record_both(&mut policy);
    assert_eq!(
        policy.flush(|body| *body == [1, 1, 1]),
        FlushOutcome::Accepted
    );

    record_both(&mut policy);
    policy.set_telemetry_opt_in(false);
    record_both(&mut policy);
    assert!(policy.registration_opted_in());
    assert_eq!(
        policy.flush(|_| panic!("send after revocation")),
        FlushOutcome::Idle
    );

    policy.set_telemetry_opt_in(true);
    assert_eq!(
        policy.flush(|_| panic!("stale aggregate")),
        FlushOutcome::Idle
    );
    policy.record(Diagnostic::RenderUnderrun);
    for _ in 0..4 {
        policy.record(Diagnostic::SchedulerReset);
    }
    policy.set_telemetry_opt_in(true);
    policy.set_registration_opt_in(false);
    assert!(policy.telemetry_opted_in());
    assert_eq!(
        policy.flush(|body| *body == [1, 1, 2]),
        FlushOutcome::Accepted
    );
}

#[test]
fn offline_start_and_failed_delivery_do_not_schedule_retries() {
    let mut policy = TelemetryPolicy::default();
    policy.record(Diagnostic::SchedulerReset);
    assert_eq!(
        policy.flush(|_| panic!("network probe at startup")),
        FlushOutcome::Idle
    );
    policy.set_telemetry_opt_in(true);
    policy.record(Diagnostic::RenderUnderrun);
    assert_eq!(
        policy.flush(|body| {
            assert_eq!(*body, [1, 1, 0]);
            false
        }),
        FlushOutcome::Dropped
    );
    assert_eq!(
        policy.flush(|_| panic!("retry after failure")),
        FlushOutcome::Idle
    );
    policy.record(Diagnostic::SchedulerReset);
    assert_eq!(
        policy.flush(|body| *body == [1, 0, 1]),
        FlushOutcome::Accepted
    );
    assert_eq!(
        policy.flush(|_| panic!("duplicate after success")),
        FlushOutcome::Idle
    );
}

#[test]
fn fixed_wire_payload_only_contains_version_and_two_saturating_buckets() {
    let mut policy = TelemetryPolicy::default();
    policy.set_telemetry_opt_in(true);
    for (count, bucket) in [(1, 1), (3, 1), (4, 2), (15, 2), (16, 3), (10_000, 3)] {
        for _ in 0..count {
            policy.record(Diagnostic::RenderUnderrun);
        }
        for _ in 0..4 {
            policy.record(Diagnostic::SchedulerReset);
        }
        assert_eq!(
            policy.flush(|body| *body == [1, bucket, 2]),
            FlushOutcome::Accepted
        );
    }
}
