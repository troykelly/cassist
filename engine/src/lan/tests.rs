use super::*;
use std::sync::{Arc, Barrier, Mutex};

const START: u64 = 1_800_000_000;

fn at(lan: &LanAuthority, seconds: u64) -> ClockSample {
    ClockSample {
        monotonic: lan.last.monotonic + Duration::from_secs(seconds),
        unix_seconds: START + seconds,
    }
}

fn authority() -> LanAuthority {
    LanAuthority::start(ClockSample {
        monotonic: Instant::now(),
        unix_seconds: START,
    })
    .unwrap()
}

fn acl() -> AccessList {
    AccessList::new(&["target-a"], &["source-a"], &["graph-a"], &[]).unwrap()
}

fn nonce(byte: u8) -> Secret {
    Secret::from_raw(&[byte; 32])
}

#[test]
fn committed_output_keeps_only_the_resource_deadline() {
    let mut lan = authority();
    let start = lan.last;
    let grant = lan.issue(start, Permission::Control, acl()).unwrap();
    let pair = lan.redeem(start, &grant.secret, &nonce(1)).unwrap();
    let at = |seconds| start.monotonic + Duration::from_secs(seconds);
    let sample = |seconds| ClockSample {
        monotonic: at(seconds),
        unix_seconds: START + seconds,
    };
    let pending = Arc::new(HandoffFence::default());
    let active = Arc::new(HandoffFence::default());
    let unrelated = Arc::new(HandoffFence::default());
    let equality = Arc::new(HandoffFence::default());
    {
        let user = lan.authenticate(start, &pair.access_token).unwrap();
        user.register_output(&pending, at(2), at(8)).unwrap();
        user.register_output(&active, at(1), at(4)).unwrap();
        user.register_output(&unrelated, at(1), at(8)).unwrap();
        user.register_output(&equality, at(8), at(3)).unwrap();
        assert!(user.commit_output(&equality, at(3)).is_err());
        user.commit_output(&active, start.monotonic).unwrap();
        user.commit_output(&unrelated, start.monotonic).unwrap();
        // The pending credential deadline cannot permit expiry of a committed
        // resource before its separate immutable deadline.
    }
    assert_eq!(lan.next_output_deadline(), Some(at(2)));
    lan.maintain(sample(1)).unwrap();
    assert!(!active.revoked());
    assert!(!pending.revoked());
    lan.maintain(sample(2)).unwrap();
    assert!(pending.is_drained());
    assert_eq!(lan.next_output_deadline(), Some(at(3)));
    lan.maintain(sample(3)).unwrap();
    assert!(equality.is_drained());
    assert_eq!(lan.next_output_deadline(), Some(at(4)));
    assert!(lan.revoke_controller(sample(3), pair.controller_id));
    assert!(!active.revoked());
    assert!(!unrelated.revoked());
    lan.maintain(sample(4)).unwrap();
    assert!(active.is_drained());
    assert!(!unrelated.revoked());
    assert_eq!(lan.next_output_deadline(), Some(at(8)));
    lan.maintain(sample(8)).unwrap();
    assert!(unrelated.is_drained());
    assert_eq!(lan.next_output_deadline(), None);
}

#[test]
fn watchdog_skips_empty_and_saturated_not_due_passes() {
    let mut lan = authority();
    let start = lan.last;
    assert!(!lan.maintain_idle(start).unwrap());
    assert_eq!(lan.expiry_passes, 0);

    for batch in 0..(MAX_CONTROLLERS / MAX_RECEIPTS) {
        let secs = batch as u64 * RECOVERY_SECS;
        let sample = ClockSample {
            monotonic: start.monotonic + Duration::from_secs(secs),
            unix_seconds: START + secs,
        };
        for _ in 0..MAX_RECEIPTS {
            let grant = lan.issue(sample, Permission::Read, acl()).unwrap();
            lan.redeem(sample, &grant.secret, &nonce(1)).unwrap();
        }
    }
    assert_eq!(lan.controllers.len(), MAX_CONTROLLERS);
    assert_eq!(lan.receipts.len(), MAX_RECEIPTS);
    assert_eq!(lan.consumed.len(), MAX_CONSUMED);
    let passes = lan.expiry_passes;
    for _ in 0..10 {
        let now = ClockSample {
            monotonic: lan.last.monotonic + Duration::from_secs(1),
            unix_seconds: lan.last.unix_seconds + 1,
        };
        assert!(!lan.maintain_idle(now).unwrap());
    }
    assert_eq!(lan.expiry_passes, passes);

    let receipt_deadline = lan.next_record_expiry.unwrap();
    assert!(lan
        .maintain_idle(ClockSample {
            monotonic: receipt_deadline,
            unix_seconds: START + 240,
        })
        .unwrap());
    assert!(lan.receipts.is_empty());
    assert_eq!(lan.expiry_passes, passes + 1);
    assert_eq!(lan.controllers.len(), MAX_CONTROLLERS);
}

#[test]
fn watchdog_hints_preserve_exact_deadlines_and_wall_high_water() {
    let mut lan = authority();
    let start = lan.last;
    let grant = lan.issue(start, Permission::Read, acl()).unwrap();
    let paired = lan.redeem(start, &grant.secret, &nonce(1)).unwrap();
    let wall_at = |seconds| ClockSample {
        monotonic: start.monotonic,
        unix_seconds: seconds,
    };
    let wall_expiry = paired.expires_at_unix_seconds;
    assert!(!lan.maintain_idle(wall_at(wall_expiry - 1)).unwrap());
    assert!(lan.receipts[0].key.is_some());
    assert!(lan.maintain_idle(wall_at(wall_expiry)).unwrap());
    assert!(lan.controllers.is_empty());
    assert!(lan.receipts[0].key.is_none());
    assert!(lan.expired_binding());
    assert!(!lan.maintain_idle(start).unwrap());
    assert_eq!(lan.last.unix_seconds, wall_expiry);
    assert!(lan.expired_binding());
    assert!(lan.authenticate(start, &paired.access_token).is_err());
    lan.acknowledge_expired_bindings();
    assert!(!lan.expired_binding());

    let later = lan.issue(start, Permission::Read, acl()).unwrap();
    assert!(matches!(
        lan.redeem(start, &later.secret, &nonce(2)),
        Err(PairingError::Unavailable)
    ));
    let mono_at = |offset| ClockSample {
        monotonic: start.monotonic + offset,
        unix_seconds: START,
    };
    assert!(lan
        .maintain_idle(mono_at(Duration::from_secs(RECOVERY_SECS)))
        .unwrap());
    assert!(lan.receipts.is_empty());
    assert!(!lan
        .maintain_idle(mono_at(Duration::from_millis(GRANT_SECS * 1000 - 1)))
        .unwrap());
    assert_eq!((lan.pending.len(), lan.consumed.len()), (1, 1));
    assert!(lan
        .maintain_idle(mono_at(Duration::from_secs(GRANT_SECS)))
        .unwrap());
    assert!(lan.pending.is_empty() && lan.consumed.is_empty());
}

#[test]
#[ignore = "control-plane cost probe; run in release mode and in isolation"]
fn control_plane_cost_probe() {
    use std::hint::black_box;

    const READS: u32 = 50_000;
    const REPLAYS: u32 = 10_000;
    let mut baseline = authority();
    let baseline_now = at(&baseline, 0);
    let nonce = nonce(1);
    let grant = baseline
        .issue(baseline_now, Permission::Read, acl())
        .unwrap();
    let first = baseline
        .redeem(baseline_now, &grant.secret, &nonce)
        .unwrap();

    let mut full = authority();
    let start = at(&full, 0);
    let mut sample = start;
    let mut last = None;
    for batch in 0..(MAX_CONTROLLERS / MAX_RECEIPTS) {
        let seconds = batch as u64 * RECOVERY_SECS;
        sample = ClockSample {
            monotonic: start.monotonic + Duration::from_secs(seconds),
            unix_seconds: START + seconds,
        };
        for _ in 0..MAX_RECEIPTS {
            let grant = full.issue(sample, Permission::Read, acl()).unwrap();
            let paired = full.redeem(sample, &grant.secret, &nonce).unwrap();
            last = Some((grant, paired));
        }
    }
    let (last_grant, last_paired) = last.unwrap();
    assert_eq!(full.controllers.len(), MAX_CONTROLLERS);
    assert_eq!(full.receipts.len(), MAX_RECEIPTS);
    assert_eq!(full.consumed.len(), MAX_CONSUMED);
    let scope = Scope {
        targets: &["target-a"],
        sources: &["source-a"],
        graphs: &["graph-a"],
    };
    let reads = |lan: &mut LanAuthority, now, paired: &PairingReceipt| {
        let start = Instant::now();
        for _ in 0..READS {
            black_box(
                lan.authorize(
                    now,
                    black_box(&paired.access_token),
                    black_box(Operation::ReadResources(scope)),
                )
                .unwrap(),
            );
        }
        start.elapsed().as_nanos() as f64 / f64::from(READS)
    };
    let replays = |lan: &mut LanAuthority, now, grant: &IssuedGrant| {
        let start = Instant::now();
        for _ in 0..REPLAYS {
            black_box(
                lan.redeem(now, black_box(&grant.secret), black_box(&nonce))
                    .unwrap(),
            );
        }
        start.elapsed().as_nanos() as f64 / f64::from(REPLAYS)
    };

    let mut sparse_auth = [0.0f64; 5];
    let mut full_auth = [0.0f64; 5];
    let mut sparse_replay = [0.0f64; 5];
    let mut full_replay = [0.0f64; 5];
    for (round, (((sa, fa), sr), fr)) in sparse_auth
        .iter_mut()
        .zip(&mut full_auth)
        .zip(&mut sparse_replay)
        .zip(&mut full_replay)
        .enumerate()
    {
        let mut sparse = || {
            (
                reads(&mut baseline, baseline_now, &first),
                replays(&mut baseline, baseline_now, &grant),
            )
        };
        let mut dense = || {
            (
                reads(&mut full, sample, &last_paired),
                replays(&mut full, sample, &last_grant),
            )
        };
        let (a, b) = if round % 2 == 0 {
            (sparse(), dense())
        } else {
            let b = dense();
            (sparse(), b)
        };
        (*sa, *fa, *sr, *fr) = (a.0, b.0, a.1, b.1);
    }
    let med = |mut values: [f64; 5]| {
        values.sort_by(f64::total_cmp);
        values[2]
    };
    let [sparse_auth, full_auth, sparse_replay, full_replay] =
        [sparse_auth, full_auth, sparse_replay, full_replay].map(med);
    eprintln!("LAN median ns/op (1 vs {MAX_CONTROLLERS} controllers): authorize {sparse_auth:.1} → {full_auth:.1}; recover {sparse_replay:.1} → {full_replay:.1}");
    let recovered = full.redeem(sample, &last_grant.secret, &nonce).unwrap();
    assert_eq!(recovered.controller_id, last_paired.controller_id);
    assert!(bool::from(
        recovered
            .access_token
            .digest()
            .ct_eq(&last_paired.access_token.digest())
    ));
    assert_eq!(full.controllers.len(), MAX_CONTROLLERS);
    let end = ClockSample {
        monotonic: start.monotonic + Duration::from_secs(CREDENTIAL_SECS + GRANT_SECS),
        unix_seconds: START + CREDENTIAL_SECS + GRANT_SECS,
    };
    full.maintain(end).unwrap();
    assert!(
        full.pending.is_empty()
            && full.receipts.is_empty()
            && full.consumed.is_empty()
            && full.controllers.is_empty()
    );
}

#[test]
fn canonical_credentials_are_redacted() {
    let secret = nonce(0);
    assert!(Secret::parse(secret.expose()).is_ok());
    let mut noncanonical = secret.expose().as_bytes().to_vec();
    noncanonical[42] = b'B';
    assert!(Secret::parse(std::str::from_utf8(&noncanonical).unwrap()).is_err());
    assert!(Secret::parse("too-short").is_err());
    assert!(!format!("{secret:?}").contains(secret.expose()));
    let mut lan = authority();
    let now = at(&lan, 0);
    let grant = lan.issue(now, Permission::Read, acl()).unwrap();
    let receipt = lan.redeem(now, &grant.secret, &secret).unwrap();
    assert!(!format!("{receipt:?}").contains(receipt.access_token.expose()));
}

#[test]
fn redemption_recovers_same_receipt_after_grant_expiry_without_a_second_controller() {
    let mut lan = authority();
    let t0 = at(&lan, 0);
    let grant = lan.issue(t0, Permission::Control, acl()).unwrap();
    let at = |s| ClockSample {
        monotonic: t0.monotonic + Duration::from_secs(s),
        unix_seconds: START + s,
    };
    let first = lan.redeem(at(299), &grant.secret, &nonce(1)).unwrap();
    assert!(matches!(
        lan.redeem(at(300), &grant.secret, &nonce(2)),
        Err(PairingError::InvalidGrant)
    ));
    let last_millisecond = ClockSample {
        monotonic: at(359).monotonic - Duration::from_millis(1),
        unix_seconds: START + 358,
    };
    let retry = lan
        .redeem(last_millisecond, &grant.secret, &nonce(1))
        .unwrap();
    assert_eq!(retry.controller_id, first.controller_id);
    assert_eq!(retry.access_token.expose(), first.access_token.expose());
    assert_eq!(retry.expires_at_unix_seconds, START + 299 + CREDENTIAL_SECS);
    assert_eq!(lan.controllers.len(), 1);
    assert!(matches!(
        lan.redeem(at(359), &grant.secret, &nonce(1)),
        Err(PairingError::InvalidGrant)
    ));
    assert!(lan
        .authorize(at(359), &first.access_token, Operation::ReadEngine)
        .is_ok());
    assert!(matches!(
        lan.authorize(
            // Its last use was the check just above.
            at(359 + CREDENTIAL_SECS),
            &first.access_token,
            Operation::ReadEngine
        ),
        Err(AccessError::Unauthenticated)
    ));
}

#[test]
fn clock_faults_are_not_authentication_failures() {
    let mut lan = authority();
    let now = at(&lan, 0);
    let grant = lan.issue(now, Permission::Read, acl()).unwrap();
    let paired = lan.redeem(now, &grant.secret, &nonce(1)).unwrap();
    let later = at(&lan, 1);
    lan.maintain(later).unwrap();
    for bad in [
        now,
        ClockSample {
            unix_seconds: 0,
            ..later
        },
    ] {
        assert_eq!(
            lan.authorize(bad, &paired.access_token, Operation::ReadEngine),
            Err(AccessError::Unavailable)
        );
        assert_eq!(
            lan.replace_binding(bad, paired.controller_id, Permission::Control, acl()),
            Err(AccessError::Unavailable)
        );
    }
    let retained = lan
        .authorize(later, &paired.access_token, Operation::ReadEngine)
        .unwrap();
    assert_eq!(retained.permission, Permission::Read);
    assert_eq!(
        lan.authorize(later, &nonce(42), Operation::ReadEngine),
        Err(AccessError::Unauthenticated)
    );
}

#[test]
fn two_concurrent_nonces_cannot_create_two_controllers() {
    let lan = Arc::new(Mutex::new(authority()));
    let now = at(&lan.lock().unwrap(), 0);
    let grant = lan
        .lock()
        .unwrap()
        .issue(now, Permission::Read, acl())
        .unwrap();
    let start = Barrier::new(2);
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            let second_nonce = nonce(11);
            start.wait();
            lan.lock()
                .unwrap()
                .redeem(now, &grant.secret, &second_nonce)
        });
        start.wait();
        let b = lan.lock().unwrap().redeem(now, &grant.secret, &nonce(12));
        (a.join().unwrap(), b)
    });
    assert_ne!(a.is_ok(), b.is_ok());
    assert!(matches!(
        a.err().or(b.err()),
        Some(PairingError::InvalidGrant)
    ));
    assert_eq!(lan.lock().unwrap().controllers.len(), 1);
}

#[test]
fn caps_are_independent_and_failed_reservation_preserves_grant() {
    let mut lan = authority();
    let now = at(&lan, 0);
    let grants: Vec<_> = (0..MAX_GRANTS)
        .map(|_| lan.issue(now, Permission::Read, acl()).unwrap())
        .collect();
    assert!(matches!(
        lan.issue(now, Permission::Read, acl()),
        Err(PairingError::Capacity)
    ));
    let mut first = None;
    for grant in grants {
        let paired = lan.redeem(now, &grant.secret, &nonce(1)).unwrap();
        if first.is_none() {
            first = Some((grant, paired));
        }
    }
    let next = lan.issue(now, Permission::Read, acl()).unwrap();
    assert!(matches!(
        lan.redeem(now, &next.secret, &nonce(2)),
        Err(PairingError::Capacity)
    ));
    let (grant, paired) = first.unwrap();
    let later = at(&lan, 59);
    assert_eq!(
        lan.redeem(later, &grant.secret, &nonce(1))
            .unwrap()
            .access_token
            .expose(),
        paired.access_token.expose()
    );
    let deadline = ClockSample {
        monotonic: now.monotonic + Duration::from_secs(GRANT_SECS),
        unix_seconds: START + GRANT_SECS,
    };
    let unredeemed = lan.issue(later, Permission::Read, acl()).unwrap();
    let receipt_end = ClockSample {
        monotonic: now.monotonic + Duration::from_secs(RECOVERY_SECS),
        unix_seconds: START + RECOVERY_SECS,
    };
    assert!(lan.redeem(receipt_end, &next.secret, &nonce(3)).is_ok());
    assert!(lan.redeem(deadline, &unredeemed.secret, &nonce(1)).is_ok());
}

#[test]
fn expired_grants_and_changed_bindings_never_recover_or_extend_authority() {
    let mut lan = authority();
    let t0 = at(&lan, 0);
    let at = |s| ClockSample {
        monotonic: t0.monotonic + Duration::from_secs(s),
        unix_seconds: START + s,
    };
    let pending = lan.issue(t0, Permission::Read, acl()).unwrap();
    assert!(matches!(
        lan.redeem(at(GRANT_SECS), &pending.secret, &nonce(1)),
        Err(PairingError::InvalidGrant)
    ));
    let grant = lan
        .issue(at(GRANT_SECS), Permission::Control, acl())
        .unwrap();
    let paired = lan
        .redeem(at(GRANT_SECS), &grant.secret, &nonce(1))
        .unwrap();
    lan.replace_binding(
        at(GRANT_SECS + 1),
        paired.controller_id,
        Permission::Read,
        acl(),
    )
    .unwrap();
    assert!(matches!(
        lan.redeem(at(GRANT_SECS + 1), &grant.secret, &nonce(1)),
        Err(PairingError::InvalidGrant)
    ));
    let empty = Scope {
        targets: &[],
        sources: &[],
        graphs: &[],
    };
    assert_eq!(
        lan.authorize(
            at(GRANT_SECS + 1),
            &paired.access_token,
            Operation::CreateSession(empty)
        ),
        Err(AccessError::Forbidden)
    );
    lan.replace_binding(
        at(GRANT_SECS + 2),
        paired.controller_id,
        Permission::Control,
        acl(),
    )
    .unwrap();
    assert!(matches!(
        lan.redeem(at(GRANT_SECS + 2), &grant.secret, &nonce(1)),
        Err(PairingError::InvalidGrant)
    ));
    assert!(lan.revoke_grant(at(GRANT_SECS * 2), grant.id));
    assert_eq!(
        lan.authorize(
            at(GRANT_SECS * 2),
            &paired.access_token,
            Operation::ReadEngine
        ),
        Err(AccessError::Unauthenticated)
    );
}

#[test]
fn wall_clock_rollback_cannot_resurrect_an_expired_bearer() {
    let mut lan = authority();
    let now = at(&lan, 0);
    let grant = lan.issue(now, Permission::Read, acl()).unwrap();
    let paired = lan.redeem(now, &grant.secret, &nonce(1)).unwrap();
    let future = ClockSample {
        monotonic: now.monotonic + Duration::from_secs(1),
        unix_seconds: START + CREDENTIAL_SECS,
    };
    assert_eq!(
        lan.authorize(future, &paired.access_token, Operation::ReadEngine),
        Err(AccessError::Unauthenticated)
    );
    let rollback = ClockSample {
        monotonic: future.monotonic + Duration::from_secs(1),
        unix_seconds: START,
    };
    assert_eq!(
        lan.authorize(rollback, &paired.access_token, Operation::ReadEngine),
        Err(AccessError::Unauthenticated)
    );
    let grant = lan.issue(rollback, Permission::Read, acl()).unwrap();
    assert!(matches!(
        lan.redeem(rollback, &grant.secret, &nonce(2)),
        Err(PairingError::Unavailable)
    ));
}

#[test]
fn restarts_and_revocation_fail_closed_and_do_not_control_playback() {
    let mut lan = authority();
    let mut restarted = authority();
    let now = at(&lan, 0);
    let restart_sample = at(&restarted, 0);
    let grant = lan.issue(now, Permission::Control, acl()).unwrap();
    let paired = lan.redeem(now, &grant.secret, &nonce(1)).unwrap();
    assert!(matches!(
        restarted.redeem(restart_sample, &grant.secret, &nonce(1)),
        Err(PairingError::InvalidGrant)
    ));
    assert!(matches!(
        restarted.authorize(restart_sample, &paired.access_token, Operation::ReadEngine),
        Err(AccessError::Unauthenticated)
    ));
    assert!(lan.revoke_grant(now, grant.id));
    assert!(matches!(
        lan.redeem(now, &grant.secret, &nonce(1)),
        Err(PairingError::InvalidGrant)
    ));
    assert!(matches!(
        lan.authorize(now, &paired.access_token, Operation::ReadEngine),
        Err(AccessError::Unauthenticated)
    ));
    let pending = lan.issue(now, Permission::Control, acl()).unwrap();
    assert!(lan.revoke_grant(now, pending.id));
    assert!(matches!(
        lan.redeem(now, &pending.secret, &nonce(1)),
        Err(PairingError::InvalidGrant)
    ));
    let next = lan.issue(now, Permission::Read, acl()).unwrap();
    let paired = lan.redeem(now, &next.secret, &nonce(1)).unwrap();
    assert!(lan.revoke_controller(now, paired.controller_id));
    assert!(matches!(
        lan.redeem(now, &next.secret, &nonce(1)),
        Err(PairingError::InvalidGrant)
    ));
}

#[test]
fn authorizes_full_visibility_and_never_lets_shares_or_read_credentials_write() {
    let mut lan = authority();
    let now = at(&lan, 0);
    let resources = Scope {
        targets: &["target-a"],
        sources: &["source-a"],
        graphs: &["graph-a"],
    };
    let hidden = Scope {
        sources: &["source-a", "source-b"],
        ..resources
    };
    let grant = lan.issue(now, Permission::Control, acl()).unwrap();
    let owner = lan.redeem(now, &grant.secret, &nonce(1)).unwrap();
    let grant = lan.issue(now, Permission::Control, acl()).unwrap();
    let other = lan.redeem(now, &grant.secret, &nonce(1)).unwrap();
    let grant = lan.issue(now, Permission::Read, acl()).unwrap();
    let reader = lan.redeem(now, &grant.secret, &nonce(1)).unwrap();
    let mut session = SessionAuthority::new(owner.controller_id);
    let edit = Operation::WriteSession {
        authority: &session,
        scope: resources,
    };
    assert!(lan.authorize(now, &owner.access_token, edit).is_ok());
    assert_eq!(
        lan.authorize(now, &other.access_token, edit),
        Err(AccessError::NotFound)
    );
    assert_eq!(
        lan.authorize(
            now,
            &reader.access_token,
            Operation::CreateSession(resources)
        ),
        Err(AccessError::Forbidden)
    );
    assert_eq!(
        lan.authorize(
            now,
            &owner.access_token,
            Operation::WriteSession {
                authority: &session,
                scope: hidden
            }
        ),
        Err(AccessError::NotFound)
    );
    session.share_read(other.controller_id).unwrap();
    assert!(lan
        .authorize(
            now,
            &other.access_token,
            Operation::ReadSession {
                authority: &session,
                scope: resources
            }
        )
        .is_ok());
    assert_eq!(
        lan.authorize(
            now,
            &other.access_token,
            Operation::WriteSession {
                authority: &session,
                scope: resources
            }
        ),
        Err(AccessError::Forbidden)
    );
    assert_eq!(
        lan.authorize(
            now,
            &owner.access_token,
            Operation::WriteGraph {
                graph: "graph-a",
                full_effect: resources
            }
        ),
        Err(AccessError::Forbidden)
    );
    let edit_acl =
        AccessList::new(&["target-a"], &["source-a"], &["graph-a"], &["graph-a"]).unwrap();
    let grant = lan.issue(now, Permission::Control, edit_acl).unwrap();
    let editor = lan.redeem(now, &grant.secret, &nonce(1)).unwrap();
    assert!(lan
        .authorize(
            now,
            &editor.access_token,
            Operation::WriteGraph {
                graph: "graph-a",
                full_effect: resources
            }
        )
        .is_ok());
    assert_eq!(
        lan.authorize(
            now,
            &editor.access_token,
            Operation::WriteGraph {
                graph: "graph-a",
                full_effect: hidden
            }
        ),
        Err(AccessError::NotFound)
    );
    assert!(matches!(
        lan.redeem(now, &grant.secret, &nonce(2)),
        Err(PairingError::InvalidGrant)
    ));
}

#[test]
fn a_name_is_cleaned_and_never_refused() {
    let cleaned = |name: &str| Introduction::new(name, None).name;
    assert_eq!(&*cleaned("  Synthetic phone \n"), "Synthetic phone");
    assert_eq!(&*cleaned("a\u{202e}b\u{1b}[2J\u{2028}c\0"), "ab[2Jc");
    // What shows nothing cannot make two names look the same.
    assert_eq!(&*cleaned("Ph\u{200b}o\u{feff}ne\u{ad}"), "Phone");
    assert_eq!(
        &*cleaned("\u{1f468}\u{200d}\u{1f4bb}"),
        "\u{1f468}\u{200d}\u{1f4bb}"
    );
    for empty in ["", " \t", "\u{200f}\n", "\u{3164}", "\u{200d} \u{200c}"] {
        assert_eq!(&*cleaned(empty), "");
    }
    // Cut at a whole character, and never with a space at the end.
    assert_eq!(&*cleaned(&"\u{30ab}".repeat(43)), "\u{30ab}".repeat(42));
    assert_eq!(&*cleaned(&("n".repeat(127) + " x")), "n".repeat(127));
    // What is taken out does not count.
    assert_eq!(&*cleaned(&("\n".repeat(500) + "end")), "end");
}
