use super::{
    durable::Disk,
    persist::{Cause, Durable, Error, Identity, Loaded, Record, Store, MAX_RECORDS},
    *,
};
use std::{
    collections::VecDeque,
    fs::{self, File, Permissions},
    os::{fd::OwnedFd, unix::fs::PermissionsExt},
    path::PathBuf,
    sync::Mutex,
};

const START: u64 = 1_800_000_000;
const DAY: u64 = 24 * 60 * 60;
const ORIGIN: &str = "https://engine.example:8443";
const PIN: [u8; 32] = [7; 32];

/// What one save does. `Unknown` says whether the new content landed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Saved,
    Old(Cause),
    Unknown(bool),
}

const FAILURES: [Outcome; 3] = [
    Outcome::Old(Cause::NoSpace),
    Outcome::Unknown(false),
    Outcome::Unknown(true),
];

#[derive(Default)]
struct Content {
    records: Vec<Record>,
    wall: u64,
    saves: usize,
    plan: VecDeque<Outcome>,
    /// What a death right after each save would leave.
    history: Vec<Vec<Record>>,
    /// Runs during the next save, before it takes effect.
    during: Option<Box<dyn FnOnce() + Send>>,
}

/// A disk in memory, which survives the authority that writes to it.
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Content>>);

impl Disk for Fake {
    fn save(&mut self, records: &[Record], wall: u64) -> Result<(), Error> {
        let during = self.0.lock().unwrap().during.take();
        if let Some(during) = during {
            during();
        }
        let mut content = self.0.lock().unwrap();
        content.saves += 1;
        let outcome = content.plan.pop_front().unwrap_or(Outcome::Saved);
        if matches!(outcome, Outcome::Saved | Outcome::Unknown(true)) {
            content.records = records.to_vec();
            content.wall = content.wall.max(wall);
        }
        let now = content.records.clone();
        content.history.push(now);
        let (cause, durable) = match outcome {
            Outcome::Saved => return Ok(()),
            Outcome::Old(cause) => (cause, Durable::Old),
            Outcome::Unknown(_) => (Cause::NoSpace, Durable::Unknown),
        };
        Err(Error::Save { cause, durable })
    }

    fn is_directory(&self, _: &OwnedFd) -> Result<bool, Error> {
        Ok(true)
    }
}

impl Fake {
    fn plan(&self, outcomes: &[Outcome]) {
        self.0.lock().unwrap().plan = outcomes.iter().copied().collect();
    }

    fn during(&self, action: impl FnOnce() + Send + 'static) {
        self.0.lock().unwrap().during = Some(Box::new(action));
    }

    fn saves(&self) -> usize {
        self.0.lock().unwrap().saves
    }

    fn count(&self) -> usize {
        self.0.lock().unwrap().records.len()
    }

    /// Starts a new process from what the disk holds now.
    fn start(&self, unix_seconds: u64) -> Result<Player, StoreError> {
        let loaded = {
            let content = self.0.lock().unwrap();
            Loaded {
                records: content.records.clone(),
                wall_high_water: content.wall,
            }
        };
        let now = ClockSample {
            monotonic: Instant::now(),
            unix_seconds,
        };
        let (authority, store) = LanAuthority::start_with(now, Box::new(self.clone()), &loaded)?;
        Ok(Player::new(authority, store, now))
    }
}

#[derive(Clone)]
struct Player {
    authority: Arc<Mutex<LanAuthority>>,
    store: Arc<PairingStore>,
    now: Arc<Mutex<ClockSample>>,
}

impl Player {
    fn new(authority: LanAuthority, store: PairingStore, now: ClockSample) -> Self {
        Self {
            authority: Arc::new(Mutex::new(authority)),
            store: Arc::new(store),
            now: Arc::new(Mutex::new(now)),
        }
    }

    fn now(&self) -> ClockSample {
        *self.now.lock().unwrap()
    }

    fn advance(&self, seconds: u64) {
        let mut now = self.now.lock().unwrap();
        now.monotonic += Duration::from_secs(seconds);
        now.unix_seconds += seconds;
    }

    fn issue(&self, permission: Permission) -> IssuedGrant {
        self.issue_with(permission, AccessList::for_local_player())
    }

    fn issue_with(&self, permission: Permission, acl: AccessList) -> IssuedGrant {
        let mut authority = self.authority.lock().unwrap();
        authority.issue(self.now(), permission, acl).unwrap()
    }

    fn redeem(&self, grant: &IssuedGrant, nonce: u8) -> Result<PairingReceipt, RedeemError> {
        let nonce = Secret::from_raw(&[nonce; 32]);
        let clock = || Ok(self.now());
        self.store
            .redeem(&self.authority, clock, &grant.secret, &nonce)
    }

    fn pair(&self, permission: Permission) -> (IssuedGrant, PairingReceipt) {
        let grant = self.issue(permission);
        let receipt = self.redeem(&grant, 1).unwrap();
        (grant, receipt)
    }

    fn revoke(&self, id: GrantId) -> Revocation {
        let clock = || Ok(self.now());
        self.store
            .revoke_grant(&self.authority, clock, id, |_| ())
            .unwrap()
    }

    fn maintain(&self) -> Result<bool, StoreError> {
        self.store.maintain(&self.authority, || Ok(self.now()))
    }

    fn allows(&self, token: &Secret, operation: Operation<'_>) -> Result<Authorized, AccessError> {
        let mut authority = self.authority.lock().unwrap();
        authority.authorize(self.now(), token, operation)
    }

    fn accepts(&self, token: &Secret) -> bool {
        self.allows(token, Operation::ReadLocalPlayer).is_ok()
    }

    fn controllers(&self) -> usize {
        self.authority.lock().unwrap().controllers.len()
    }
}

fn category(result: Result<Player, StoreError>) -> &'static str {
    result.err().expect("must not start").category()
}

const NOTHING: Scope<'_> = Scope {
    targets: &[],
    sources: &[],
    graphs: &[],
};

/// A synthetic private directory, removed at the end of the test.
struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let nonce: [u8; 16] = *random().unwrap();
        let path = std::env::temp_dir().join(format!(
            "cassist-synthetic-authority-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }

    fn descriptor(&self) -> OwnedFd {
        File::open(&self.0).unwrap().into()
    }

    fn start(&self) -> Player {
        let now = ClockSample {
            monotonic: Instant::now(),
            unix_seconds: START,
        };
        let (authority, store) = PairingStore::open(self.descriptor(), ORIGIN, PIN, now).unwrap();
        Player::new(authority, store, now)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_real_store_keeps_tokens_and_revocations_across_restarts() {
    let directory = Directory::new();
    let player = directory.start();
    let (grant, kept) = player.pair(Permission::Control);
    let (other, revoked) = player.pair(Permission::Read);
    let instance = player.store.instance();
    let replacement = Directory::new();
    assert!(player.store.is_directory(&directory.descriptor()).unwrap());
    assert!(!player
        .store
        .is_directory(&replacement.descriptor())
        .unwrap());

    // A directory under the temporary name makes every save fail early.
    let blocker = directory.0.join("controllers.json.tmp");
    fs::create_dir(&blocker).unwrap();
    let failed = player.revoke(other.id);
    assert!(failed.found);
    assert_eq!(failed.saved.unwrap_err().category(), "pairing_save_failed");
    assert!(!player.accepts(&revoked.access_token));
    fs::remove_dir(&blocker).unwrap();
    let repeated = player.revoke(other.id);
    assert_eq!((repeated.found, repeated.saved), (false, Ok(())));

    drop(player);
    let player = directory.start();
    assert_ne!(player.store.instance(), instance);
    assert!(player.accepts(&kept.access_token));
    assert!(!player.accepts(&revoked.access_token));
    assert!(player.redeem(&grant, 1).is_err(), "receipts are not stored");
    assert!(player.revoke(grant.id).found);
    drop(player);
    assert_eq!(directory.start().controllers(), 0);
}

#[test]
fn a_reset_needs_the_running_store_dropped_and_forgets_everything() {
    let directory = Directory::new();
    let player = directory.start();
    let (_, receipt) = player.pair(Permission::Read);
    let now = player.now();
    let reset = || PairingStore::reset(directory.descriptor(), ORIGIN, PIN, now);
    assert_eq!(reset().err().unwrap().category(), "pairing_store_in_use");
    drop(player);
    let (authority, store) = reset().unwrap();
    let player = Player::new(authority, store, now);
    assert!(!player.accepts(&receipt.access_token));
    drop(player);
    let identity = Identity {
        origin: ORIGIN.to_owned(),
        pin: PIN,
    };
    let (_, loaded) = Store::open(directory.descriptor(), &identity).unwrap();
    assert!(loaded.records.is_empty());
    assert_eq!(loaded.wall_high_water, START);
}

#[test]
fn a_restored_controller_has_exactly_the_player_right() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (_, read) = player.pair(Permission::Read);
    let (_, control) = player.pair(Permission::Control);
    let restarted = disk.start(START + 1).unwrap();
    for player in [&player, &restarted] {
        for (receipt, permission) in [(&read, Permission::Read), (&control, Permission::Control)] {
            let token = &receipt.access_token;
            let read = player.allows(token, Operation::ReadLocalPlayer).unwrap();
            assert_eq!(read.permission, permission);
            assert_eq!(read.controller_id, receipt.controller_id);
            assert_eq!(
                player
                    .allows(token, Operation::ControlLocalPlayer)
                    .map(|a| a.permission),
                match permission {
                    Permission::Read => Err(AccessError::Forbidden),
                    Permission::Control => Ok(permission),
                }
            );
            for operation in [
                Operation::ReadEngine,
                Operation::ReadResources(NOTHING),
                Operation::CreateSession(NOTHING),
                Operation::ReadGraph {
                    graph: "graph-a",
                    scope: NOTHING,
                },
                Operation::WriteGraph {
                    graph: "graph-a",
                    full_effect: NOTHING,
                },
            ] {
                assert_eq!(player.allows(token, operation), Err(AccessError::NotFound));
            }
            let own = SessionAuthority::new(receipt.controller_id);
            assert_eq!(
                player.allows(
                    token,
                    Operation::WriteSession {
                        authority: &own,
                        scope: NOTHING,
                    }
                ),
                Err(AccessError::NotFound)
            );
            let mut authority = player.authority.lock().unwrap();
            let user = authority.authenticate(player.now(), token).unwrap();
            assert!(!user.local_wave([0; 16]));
            assert!(!user.library_account("local-player"));
        }
    }
}

#[test]
fn other_rights_never_reach_the_player_or_the_disk() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let saves = disk.saves();
    let graph = AccessList::new(&["target-a"], &["source-a"], &["graph-a"], &["graph-a"]).unwrap();
    for acl in [
        AccessList::new(&[], &[], &[], &[]).unwrap(),
        graph.clone(),
        graph.with_library_accounts(&["local-player"]).unwrap(),
        AccessList::for_local_wave([1; 16]),
    ] {
        let grant = player.issue_with(Permission::Control, acl);
        let receipt = player.redeem(&grant, 1).unwrap();
        for operation in [Operation::ReadLocalPlayer, Operation::ControlLocalPlayer] {
            assert_eq!(
                player.allows(&receipt.access_token, operation),
                Err(AccessError::NotFound)
            );
        }
    }
    assert_eq!(disk.saves(), saves);
    assert_eq!(disk.start(START).unwrap().controllers(), 0);

    // No constructor combines rights. If one did, the grant would be refused.
    assert!(AccessList::for_local_player()
        .with_library_accounts(&["account-a"])
        .is_err());
    let mut mixed = AccessList::for_local_player();
    mixed.targets.push("target-a".into());
    let grant = player.issue_with(Permission::Control, mixed);
    let Err(RedeemError::NotSaved(error)) = player.redeem(&grant, 1) else {
        panic!("a mixed grant must be refused");
    };
    assert_eq!(error.category(), "pairing_right_not_storable");
    assert_eq!(disk.saves(), saves);
}

#[test]
fn a_stored_grant_cannot_bypass_the_store_or_change_its_rights() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (_, receipt) = player.pair(Permission::Read);
    let grant = player.issue(Permission::Read);
    let now = player.now();
    let mut authority = player.authority.lock().unwrap();
    assert_eq!(
        authority
            .redeem(now, &grant.secret, &Secret::from_raw(&[1; 32]))
            .err(),
        Some(PairingError::Unavailable)
    );
    assert_eq!(
        authority.replace_binding(
            now,
            receipt.controller_id,
            Permission::Control,
            AccessList::for_local_player()
        ),
        Err(AccessError::Forbidden)
    );
    drop(authority);
    player.redeem(&grant, 1).unwrap();

    let narrow = AccessList::for_local_wave([1; 16]);
    let grant = player.issue_with(Permission::Read, narrow);
    let receipt = player.redeem(&grant, 1).unwrap();
    assert_eq!(
        player.authority.lock().unwrap().replace_binding(
            now,
            receipt.controller_id,
            Permission::Read,
            AccessList::for_local_player()
        ),
        Err(AccessError::Forbidden),
        "this controller is not stored"
    );

    let other = disk.start(START).unwrap();
    let foreign = Player {
        store: other.store,
        ..player
    };
    assert!(foreign.maintain().is_err(), "a store of another authority");
}

#[test]
fn a_failed_first_save_does_not_start() {
    for outcome in FAILURES {
        let disk = Fake::default();
        disk.plan(&[outcome]);
        let error = disk.start(START).err().unwrap();
        assert!(error.no_space());
        assert_eq!(
            error.category(),
            match outcome {
                Outcome::Unknown(_) => "pairing_save_unknown",
                _ => "pairing_save_no_space",
            }
        );
    }
}

#[test]
fn a_failed_redemption_returns_nothing_and_keeps_the_grant() {
    for first in FAILURES {
        for second in FAILURES {
            let disk = Fake::default();
            let player = disk.start(START).unwrap();
            let grant = player.issue(Permission::Control);
            let before = disk.saves();
            disk.plan(&[first, second]);
            let error = player.redeem(&grant, 1).unwrap_err();
            assert!(matches!(error, RedeemError::NotSaved(_)));
            assert_eq!(player.controllers(), 0);
            assert!(player.authority.lock().unwrap().receipts.is_empty());

            // Only after an unknown result is there anything to take out.
            let unknown = matches!(first, Outcome::Unknown(_));
            assert_eq!(disk.saves() - before, 1 + usize::from(unknown));
            assert_eq!(player.authority.lock().unwrap().unsaved, unknown);

            // Death at any point leaves at most one controller, no grant, and
            // the grant identifier still revokes it.
            let history = disk.0.lock().unwrap().history.clone();
            for records in history {
                let left = Fake::default();
                left.0.lock().unwrap().records = records;
                let restarted = left.start(START).unwrap();
                let count = restarted.controllers();
                assert!(count <= 1);
                assert!(restarted.redeem(&grant, 1).is_err());
                assert_eq!(restarted.revoke(grant.id).found, count == 1);
                assert_eq!(left.count(), 0);
            }

            disk.plan(&[]);
            assert_eq!(player.maintain(), Ok(unknown));
            assert_eq!(disk.count(), 0);
            let receipt = player.redeem(&grant, 1).unwrap();
            assert_eq!(disk.count(), 1);
            let restarted = disk.start(START).unwrap();
            assert!(restarted.accepts(&receipt.access_token));
        }
    }
}

#[test]
fn a_replay_returns_the_saved_credential_without_the_disk() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (grant, receipt) = player.pair(Permission::Read);
    let saves = disk.saves();
    player.advance(RECOVERY_SECS - 1);
    let again = player.redeem(&grant, 1).unwrap();
    assert_eq!(again.access_token.expose(), receipt.access_token.expose());
    assert_eq!(disk.saves(), saves);
    player.advance(1);
    assert_eq!(
        player.redeem(&grant, 1).err(),
        Some(RedeemError::Pairing(PairingError::InvalidGrant))
    );
}

#[test]
fn a_revocation_holds_at_once_and_is_saved_only_by_a_full_save() {
    for outcome in FAILURES {
        let disk = Fake::default();
        let player = disk.start(START).unwrap();
        let (grant, receipt) = player.pair(Permission::Control);
        disk.plan(&[outcome, outcome]);
        for found in [true, false] {
            let revocation = player.revoke(grant.id);
            assert_eq!(revocation.found, found);
            assert!(revocation.saved.unwrap_err().no_space());
            assert!(!player.accepts(&receipt.access_token));
        }

        // Death now: it is back exactly if the removal did not land.
        let restarted = disk.start(START).unwrap();
        let back = outcome != Outcome::Unknown(true);
        assert_eq!(restarted.accepts(&receipt.access_token), back);
        let saves = disk.saves();
        let repeated = restarted.revoke(grant.id);
        assert_eq!((repeated.found, repeated.saved), (back, Ok(())));
        assert_eq!(disk.saves(), saves + 1);
        assert_eq!(disk.start(START).unwrap().controllers(), 0);
    }
}

#[test]
fn maintenance_retries_an_unsaved_revocation() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (grant, _) = player.pair(Permission::Read);
    disk.plan(&[FAILURES[0], FAILURES[0]]);
    assert!(player.revoke(grant.id).saved.is_err());
    assert!(player.maintain().is_err());
    assert_eq!(disk.count(), 1);
    assert_eq!(player.maintain(), Ok(true));
    assert_eq!(disk.count(), 0);
    assert_eq!(player.maintain(), Ok(false));
}

#[test]
fn a_bad_clock_does_not_prevent_a_saved_revocation() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (_, receipt) = player.pair(Permission::Read);
    let mut told = false;
    let revocation = player
        .store
        .revoke_controller(
            &player.authority,
            || Err(PairingError::Unavailable),
            receipt.controller_id,
            |authority| told = !authority.has_binding(receipt.controller_id, 0),
        )
        .unwrap();
    assert_eq!((revocation.found, revocation.saved), (true, Ok(())));
    assert!(told, "sockets close after the removal");
    assert_eq!(disk.count(), 0);
}

#[test]
fn a_slow_save_blocks_neither_other_controllers_nor_a_revocation() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (old, kept) = player.pair(Permission::Control);
    let grant = player.issue(Permission::Control);
    let id = grant.id;
    let busy = player.clone();
    // This runs while the save holds the store lock. It would deadlock here if
    // the authority lock were held too.
    disk.during(move || {
        assert!(busy.accepts(&kept.access_token));
        let mut authority = busy.authority.lock().unwrap();
        assert!(authority.revoke_grant_immediately(old.id));
        assert!(authority.revoke_grant_immediately(id));
        assert!(authority
            .authenticate(busy.now(), &kept.access_token)
            .is_err());
    });
    assert_eq!(
        player.redeem(&grant, 1).err(),
        Some(RedeemError::Pairing(PairingError::InvalidGrant))
    );
    assert_eq!(player.controllers(), 0);
    let history = disk.0.lock().unwrap().history.clone();
    assert_eq!(history[history.len() - 2].len(), 2, "the older snapshot");
    assert_eq!(disk.count(), 0, "the newer one is saved last");
}

#[test]
fn a_revocation_during_a_save_stays_due() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (old, _) = player.pair(Permission::Control);
    let grant = player.issue(Permission::Control);
    let busy = player.clone();
    disk.during(move || {
        let mut authority = busy.authority.lock().unwrap();
        assert!(authority.revoke_grant_immediately(old.id));
    });
    player.redeem(&grant, 1).unwrap();
    assert_eq!(disk.count(), 2);
    assert_eq!(player.maintain(), Ok(true));
    assert_eq!(disk.count(), 1);
}

#[test]
fn a_grant_that_expires_during_a_save_leaves_no_controller() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let grant = player.issue(Permission::Control);
    let busy = player.clone();
    disk.during(move || busy.advance(GRANT_SECS));
    assert_eq!(
        player.redeem(&grant, 1).err(),
        Some(RedeemError::Pairing(PairingError::InvalidGrant))
    );
    assert_eq!((player.controllers(), disk.count()), (0, 0));
}

#[test]
fn concurrent_redemptions_of_one_grant_make_one_controller() {
    for same_nonce in [true, false] {
        let disk = Fake::default();
        let player = disk.start(START).unwrap();
        let grant = Arc::new(player.issue(Permission::Control));
        let second = Arc::new(Mutex::new(None));
        let (busy, shared, thread) = (player.clone(), grant.clone(), second.clone());
        disk.during(move || {
            // The first call holds the store lock now, so this one is second.
            *thread.lock().unwrap() = Some(std::thread::spawn(move || {
                busy.redeem(&shared, if same_nonce { 1 } else { 2 })
            }));
        });
        let first = player.redeem(&grant, 1).unwrap();
        let second = second.lock().unwrap().take().unwrap().join().unwrap();
        if same_nonce {
            let second = second.unwrap();
            assert_eq!(second.access_token.expose(), first.access_token.expose());
        } else {
            assert_eq!(
                second.err(),
                Some(RedeemError::Pairing(PairingError::InvalidGrant))
            );
        }
        assert_eq!((player.controllers(), disk.count()), (1, 1));
    }
}

#[test]
fn the_stored_limit_keeps_the_grant_and_expiry_makes_room() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    player.pair(Permission::Read);
    player.advance(DAY);
    for _ in 1..MAX_RECORDS {
        player.pair(Permission::Read);
    }
    // Leave only the limit under test: expire the receipts.
    player.advance(CREDENTIAL_SECS - DAY - 1);
    let grant = player.issue(Permission::Control);
    let saves = disk.saves();
    assert_eq!(
        player.redeem(&grant, 1).err(),
        Some(RedeemError::Pairing(PairingError::Capacity))
    );
    assert_eq!(disk.saves(), saves);
    player.advance(1);
    player.redeem(&grant, 1).unwrap();
    assert_eq!(disk.count(), MAX_RECORDS);
}

#[test]
fn a_restart_keeps_the_original_expiry() {
    let disk = Fake::default();
    let (_, receipt) = disk.start(START).unwrap().pair(Permission::Read);
    let expiry = START + CREDENTIAL_SECS;
    assert_eq!(receipt.expires_at_unix_seconds, expiry);
    let player = disk.start(expiry - 10).unwrap();
    // Time passes on the monotonic clock only: the wall clock is stuck.
    player.now.lock().unwrap().monotonic += Duration::from_secs(9);
    assert!(player.accepts(&receipt.access_token));
    player.now.lock().unwrap().monotonic += Duration::from_secs(1);
    assert!(!player.accepts(&receipt.access_token));

    let disk = Fake::default();
    let (_, receipt) = disk.start(START).unwrap().pair(Permission::Read);
    let player = disk.start(expiry).unwrap();
    assert!(!player.accepts(&receipt.access_token));
    assert_eq!(disk.count(), 0, "expired records are dropped on disk too");
}

#[test]
fn a_clock_set_back_revives_nothing_and_blocks_new_pairings() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (_, receipt) = player.pair(Permission::Read);
    player.advance(CREDENTIAL_SECS);
    assert_eq!(player.maintain(), Ok(true));
    // Also a machine without a clock, which starts in 1970.
    for wall in [START, 1_000] {
        let restarted = disk.start(wall).unwrap();
        assert!(!restarted.accepts(&receipt.access_token));
        let grant = restarted.issue(Permission::Read);
        assert_eq!(
            restarted.redeem(&grant, 1).err(),
            Some(RedeemError::Pairing(PairingError::Unavailable))
        );
    }
    assert_eq!(disk.0.lock().unwrap().wall, START + CREDENTIAL_SECS);
}

#[test]
fn a_first_start_before_the_clock_was_set_does_not_block_the_next() {
    let disk = Fake::default();
    disk.start(1_000).unwrap();
    let player = disk.start(START).unwrap();
    player.pair(Permission::Read);
    assert_eq!(disk.count(), 1);
}

#[test]
fn the_stored_time_advances_daily() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    player.advance(DAY - 1);
    assert_eq!(player.maintain(), Ok(false));
    player.advance(1);
    assert_eq!(player.maintain(), Ok(true));
    assert_eq!(disk.0.lock().unwrap().wall, START + DAY);
}

#[test]
fn a_clock_far_ahead_has_its_own_categories() {
    let disk = Fake::default();
    disk.start(START).unwrap().pair(Permission::Read);
    let far = START + 100 * 366 * DAY;
    assert_eq!(category(disk.start(far)), "pairing_clock_ahead");
    assert_eq!(
        category(disk.start(MAX_WIRE_INTEGER)),
        "pairing_clock_ahead"
    );
    assert_eq!(disk.count(), 1, "nothing was discarded");
    disk.0.lock().unwrap().wall = far;
    let saves = disk.saves();
    assert_eq!(category(disk.start(START)), "pairing_stored_clock_ahead");
    assert_eq!(disk.saves(), saves);
}
