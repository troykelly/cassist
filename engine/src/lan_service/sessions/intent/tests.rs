use super::*;
use crate::lan::{AccessList, LanAuthority, Permission, SessionAuthority};
use std::{
    num::NonZeroU64,
    sync::{Barrier, Mutex},
    time::Duration,
};

struct Fixture {
    authority: LanAuthority,
    sessions: Sessions,
    pair: crate::lan::PairingReceipt,
    now: ClockSample,
    binding: Binding,
    session: String,
    entry: String,
}

impl Fixture {
    fn new() -> Self {
        let now = ClockSample {
            monotonic: Instant::now(),
            unix_seconds: 1_800_000_000,
        };
        let mut authority = LanAuthority::start(now).unwrap();
        let grant = authority
            .issue(
                now,
                Permission::Control,
                AccessList::new(&["target"], &["source"], &[], &[]).unwrap(),
            )
            .unwrap();
        let pair = authority
            .redeem(
                now,
                &grant.secret,
                &Secret::parse(&URL_SAFE_NO_PAD.encode([8; 32])).unwrap(),
            )
            .unwrap();
        let binding = Binding {
            instance: [1; 16],
            socket: [2; 16],
        };
        let mut sessions = Sessions::new(
            SessionCatalog::new(&["target"], &["source"]).unwrap(),
            binding.instance,
        )
        .unwrap();
        let s = sessions
            .control
            .create(0, SessionAuthority::new(pair.controller_id), now.monotonic)
            .unwrap();
        let session = s.id.clone();
        let s = sessions
            .control
            .edit(
                0,
                core::Edit::Enqueue {
                    source: sessions.catalog.source("source").unwrap(),
                    before: None,
                },
                now.monotonic,
            )
            .unwrap();
        let entry = s.queue[0].id.clone();
        Self {
            authority,
            sessions,
            pair,
            now,
            binding,
            session,
            entry,
        }
    }
    fn admit<'a>(&mut self, slot: &'a Slot) -> (Work<'a>, Cancel<'a>) {
        let user = self
            .authority
            .authenticate(self.now, &self.pair.access_token)
            .unwrap();
        let revision = tag(
            &self.session,
            self.pair.controller_id,
            self.sessions.control.sessions[0].revision,
            user.binding_revision(),
            true,
        );
        slot.admit(
            &self.sessions,
            &user,
            Capture {
                binding: self.binding,
                session: &self.session,
                entry: &self.entry,
                if_match: &revision,
                generations: gens(),
                now: self.now.monotonic,
                deadline: self.now.monotonic + Duration::from_secs(5),
            },
        )
        .unwrap()
    }
}

fn gens() -> Generations {
    let n = NonZeroU64::MIN;
    Generations {
        source: n,
        target: n,
        graph: n,
        roster: n,
        route: n,
        clock: n,
    }
}

#[test]
fn claim_rejects_a_foreign_source_pin_at_the_same_scope_and_revision() {
    let mut f = Fixture::new();
    let slot = Slot::default();
    let (work, _) = f.admit(&slot);
    let ready = work.ready(f.now.monotonic).unwrap();
    let foreign = SessionCatalog::new(&["target"], &["source"]).unwrap();
    f.sessions.control.sessions[0].queue[0].source = foreign.source("source").unwrap().clone();
    let user = f
        .authority
        .authenticate(f.now, &f.pair.access_token)
        .unwrap();
    assert!(matches!(
        ready.claim(&f.sessions, &user, f.binding, gens(), f.now.monotonic),
        Err(Problem::InvalidState)
    ));
}

#[test]
fn real_queue_cas_and_generation_fences() {
    let mut f = Fixture::new();
    let slot = Slot::default();
    let (work, _) = f.admit(&slot);
    let ready = work.ready(f.now.monotonic).unwrap();
    f.sessions
        .control
        .edit(
            0,
            core::Edit::Enqueue {
                source: f.sessions.catalog.source("source").unwrap(),
                before: None,
            },
            f.now.monotonic,
        )
        .unwrap();
    let user = f
        .authority
        .authenticate(f.now, &f.pair.access_token)
        .unwrap();
    assert!(matches!(
        ready.claim(&f.sessions, &user, f.binding, gens(), f.now.monotonic),
        Err(Problem::StaleRevision)
    ));
    let (work, _) = f.admit(&slot);
    let ready = work.ready(f.now.monotonic).unwrap();
    let user = f
        .authority
        .authenticate(f.now, &f.pair.access_token)
        .unwrap();
    let changed = Generations {
        graph: NonZeroU64::new(2).unwrap(),
        ..gens()
    };
    assert!(matches!(
        ready.claim(&f.sessions, &user, f.binding, changed, f.now.monotonic),
        Err(Problem::InvalidState)
    ));
    let (work, _) = f.admit(&slot);
    let ready = work.ready(f.now.monotonic).unwrap();
    let user = f
        .authority
        .authenticate(f.now, &f.pair.access_token)
        .unwrap();
    assert!(matches!(
        ready.claim(
            &f.sessions,
            &user,
            Binding {
                socket: [9; 16],
                ..f.binding
            },
            gens(),
            f.now.monotonic
        ),
        Err(Problem::Unauthenticated)
    ));
    assert_eq!(f.sessions.control.sessions[0].revision, 2);
    assert!(f.sessions.receipts.is_empty());
}

#[test]
fn revoked_real_authority_cannot_supply_claim_and_worker_stays_reserved() {
    let mut f = Fixture::new();
    let slot = Slot::default();
    let (work, cancel) = f.admit(&slot);
    assert!(f.authority.revoke_controller(f.now, f.pair.controller_id));
    assert!(f
        .authority
        .authenticate(f.now, &f.pair.access_token)
        .is_err());
    assert!(cancel.cancel());
    assert_eq!(slot.state.load(Ordering::Acquire) & MASK, CANCELLED);
    assert!(matches!(
        work.ready(f.now.monotonic),
        Err(Problem::Unavailable)
    ));
    assert_eq!(slot.state.load(Ordering::Acquire) & MASK, 0);
    assert_eq!(f.sessions.control.sessions[0].revision, 1);
}

#[test]
fn restored_acl_cannot_revive_an_old_ready_intent() {
    let mut f = Fixture::new();
    let slot = Slot::default();
    let (work, _) = f.admit(&slot);
    let ready = work.ready(f.now.monotonic).unwrap();
    for permission in [Permission::Read, Permission::Control] {
        f.authority
            .replace_binding(
                f.now,
                f.pair.controller_id,
                permission,
                AccessList::new(&["target"], &["source"], &[], &[]).unwrap(),
            )
            .unwrap();
    }
    let user = f
        .authority
        .authenticate(f.now, &f.pair.access_token)
        .unwrap();
    assert!(matches!(
        ready.claim(&f.sessions, &user, f.binding, gens(), f.now.monotonic),
        Err(Problem::Unauthenticated)
    ));
    assert_eq!(f.sessions.control.sessions[0].revision, 1);
}

#[test]
fn concurrent_cancel_or_claim_not_both_and_stale_cancel_cannot_reopen() {
    let mut f = Fixture::new();
    let slot = Slot::default();
    for _ in 0..64 {
        let (work, cancel) = f.admit(&slot);
        let ready = work.ready(f.now.monotonic).unwrap();
        let user = f
            .authority
            .authenticate(f.now, &f.pair.access_token)
            .unwrap();
        let barrier = Barrier::new(2);
        std::thread::scope(|scope| {
            let race = scope.spawn(|| {
                barrier.wait();
                cancel.cancel()
            });
            barrier.wait();
            let claim = ready.claim(&f.sessions, &user, f.binding, gens(), f.now.monotonic);
            let won = race.join().unwrap();
            assert_ne!(claim.is_ok(), won);
            if let Ok(claim) = claim {
                assert!(!cancel.cancel());
                drop(claim);
            }
        });
        let (next, current) = f.admit(&slot);
        assert!(!cancel.cancel());
        assert!(current.cancel());
        assert!(matches!(
            next.ready(f.now.monotonic),
            Err(Problem::Unavailable)
        ));
    }
}

#[test]
fn concurrent_canonical_edit_and_claim_follow_the_same_lock_order() {
    let mut f = Fixture::new();
    let slot = Slot::default();
    let (work, _) = f.admit(&slot);
    let ready = work.ready(f.now.monotonic).unwrap();
    let authority = Mutex::new(f.authority);
    let sessions = Mutex::new(f.sessions);
    let barrier = Barrier::new(2);
    std::thread::scope(|scope| {
        let mutation = scope.spawn(|| {
            let mut authority = authority.lock().unwrap();
            let user = authority.authenticate(f.now, &f.pair.access_token).unwrap();
            let mut sessions = sessions.lock().unwrap();
            let live = &sessions.control.sessions[0];
            sessions
                .authorize(&user, Sessions::refs(live), Some(&live.authority), true)
                .unwrap();
            barrier.wait();
            let sessions = &mut *sessions;
            sessions
                .control
                .edit(
                    0,
                    core::Edit::Enqueue {
                        source: sessions.catalog.source("source").unwrap(),
                        before: None,
                    },
                    f.now.monotonic,
                )
                .unwrap();
        });
        barrier.wait();
        let mut authority = authority.lock().unwrap();
        let user = authority.authenticate(f.now, &f.pair.access_token).unwrap();
        let sessions = sessions.try_lock().unwrap();
        assert!(matches!(
            ready.claim(&sessions, &user, f.binding, gens(), f.now.monotonic),
            Err(Problem::StaleRevision)
        ));
        assert!(sessions.receipts.is_empty());
        mutation.join().unwrap();
    });
}

#[test]
fn deadline_and_time_regression_fail_without_commit() {
    let mut f = Fixture::new();
    let slot = Slot::default();
    let (work, _) = f.admit(&slot);
    let completion = f.now.monotonic + Duration::from_millis(1);
    let ready = work.ready(completion).unwrap();
    let user = f
        .authority
        .authenticate(f.now, &f.pair.access_token)
        .unwrap();
    assert!(matches!(
        ready.claim(&f.sessions, &user, f.binding, gens(), f.now.monotonic),
        Err(Problem::Unavailable)
    ));
    let (work, _) = f.admit(&slot);
    let ready = work.ready(completion).unwrap();
    let user = f
        .authority
        .authenticate(f.now, &f.pair.access_token)
        .unwrap();
    assert!(matches!(
        ready.claim(
            &f.sessions,
            &user,
            f.binding,
            gens(),
            f.now.monotonic + Duration::from_secs(5)
        ),
        Err(Problem::Unavailable)
    ));
    assert_eq!(f.sessions.control.sessions[0].revision, 1);
}

#[test]
#[ignore = "control-side latency probe, no media or output measurement"]
fn intent_cost_probe() {
    let mut f = Fixture::new();
    let slot = Slot::default();
    const N: u32 = 20_000;
    let before = Instant::now();
    for _ in 0..N {
        let user = f
            .authority
            .authenticate(f.now, &f.pair.access_token)
            .unwrap();
        let session = &f.sessions.control.sessions[f.sessions.index(&f.session).unwrap()];
        f.sessions
            .authorize(
                &user,
                Sessions::refs(session),
                Some(&session.authority),
                true,
            )
            .unwrap();
        std::hint::black_box((session.revision, user.binding_revision()));
    }
    let baseline = before.elapsed() / N;
    let start = Instant::now();
    for _ in 0..N {
        let (work, _) = f.admit(&slot);
        let ready = work.ready(f.now.monotonic).unwrap();
        let user = f
            .authority
            .authenticate(f.now, &f.pair.access_token)
            .unwrap();
        let claim = ready
            .claim(&f.sessions, &user, f.binding, gens(), f.now.monotonic)
            .unwrap();
        std::hint::black_box(&claim);
    }
    println!(
        "authorization+queue baseline mean {:?}; intent roundtrip mean {:?}; slot {} bytes, work {} bytes",
        baseline,
        start.elapsed() / N,
        std::mem::size_of::<Slot>(),
        std::mem::size_of::<Work<'_>>()
    );
}
