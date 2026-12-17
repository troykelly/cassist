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
    let retry = lan.redeem(at(358), &grant.secret, &nonce(1)).unwrap();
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
            at(299 + CREDENTIAL_SECS),
            &first.access_token,
            Operation::ReadEngine
        ),
        Err(AccessError::Unauthenticated)
    ));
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
