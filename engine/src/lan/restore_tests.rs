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
    /// 0 before the first save.
    next_number: u32,
    ever_paired: bool,
    saves: usize,
    plan: VecDeque<Outcome>,
    /// What a death right after each save would leave: the records, the next number and
    /// whether anybody was ever paired, which belong together.
    history: Vec<(Vec<Record>, u32, bool)>,
    /// Runs during the next save, before it takes effect.
    during: Option<Box<dyn FnOnce() + Send>>,
}

/// A disk in memory, which survives the authority that writes to it.
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Content>>);

impl Disk for Fake {
    fn save(
        &mut self,
        records: &[Record],
        wall: u64,
        next_number: u32,
        ever_paired: bool,
    ) -> Result<(), Error> {
        assert!(ever_paired || records.is_empty());
        assert!(records.iter().all(|record| record.number < next_number));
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
            content.next_number = content.next_number.max(next_number);
            content.ever_paired = ever_paired;
        }
        let now = (
            content.records.clone(),
            content.next_number,
            content.ever_paired,
        );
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

    fn wall(&self) -> u64 {
        self.0.lock().unwrap().wall
    }

    fn count(&self) -> usize {
        self.0.lock().unwrap().records.len()
    }

    /// Starts a new process from what the disk holds now.
    fn start(&self, unix_seconds: u64) -> Result<Player, StoreError> {
        self.start_after(unix_seconds, Arc::default())
    }

    /// The same process goes on, and only the service in it starts again.
    fn start_after(
        &self,
        unix_seconds: u64,
        removals: Arc<Removals>,
    ) -> Result<Player, StoreError> {
        let loaded = {
            let content = self.0.lock().unwrap();
            Loaded {
                records: content.records.clone(),
                wall_high_water: content.wall,
                next_number: content.next_number.max(1),
                ever_paired: content.ever_paired,
                moved: false,
            }
        };
        let now = ClockSample {
            monotonic: Instant::now(),
            unix_seconds,
        };
        let (authority, store) =
            LanAuthority::start_with(now, Box::new(self.clone()), &loaded, &removals)?;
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

    fn run(&self, time: Duration) {
        self.now.lock().unwrap().monotonic += time;
    }

    fn set_wall(&self, unix_seconds: u64) {
        self.now.lock().unwrap().unix_seconds = unix_seconds;
    }

    /// The time that expiry uses.
    fn time(&self) -> u64 {
        let mut authority = self.authority.lock().unwrap();
        authority.maintain(self.now()).unwrap();
        authority.last.unix_seconds
    }

    fn stop(&self) -> Result<(), StoreError> {
        self.store.stop(&self.authority, || Ok(self.now()))
    }

    fn clock_behind(&self) -> bool {
        let clock = || Ok(self.now());
        self.store.clock_behind(&self.authority, clock).unwrap()
    }

    /// An output of this controller. It is revoked when outputs are closed.
    fn output(&self, token: &Secret) -> Arc<HandoffFence> {
        let fence = Arc::new(HandoffFence::default());
        let now = self.now();
        let later = now.monotonic + Duration::from_secs(DAY);
        let mut authority = self.authority.lock().unwrap();
        let user = authority.authenticate(now, token).unwrap();
        user.register_output(&fence, later, later).unwrap();
        fence
    }

    /// Another thread panics while it holds the authority lock.
    fn poison(&self) {
        let authority = self.authority.clone();
        let panicked = std::thread::spawn(move || {
            let _guard = authority.lock().unwrap();
            panic!("synthetic panic with the authority locked");
        });
        assert!(panicked.join().is_err());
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
        self.store.redeem(
            &self.authority,
            clock,
            &grant.secret,
            &nonce,
            &Introduction::default(),
            None,
        )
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

    /// Whether it is still valid, without using it.
    fn lives(&self, token: &Secret) -> bool {
        let mut authority = self.authority.lock().unwrap();
        authority.maintain(self.now()).unwrap();
        let digests = authority.controllers.iter().map(|c| &c.digest);
        find_digest(digests, &token.digest()).is_some()
    }

    /// The numbers in the owner's list.
    fn numbers(&self) -> Vec<u32> {
        let list = self.authority.lock().unwrap().paired_controllers();
        list.iter().map(|controller| controller.number).collect()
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
    assert_eq!((loaded.wall_high_water, loaded.next_number), (START, 1));
    assert!(!loaded.ever_paired);
}

#[test]
fn a_restored_controller_has_exactly_the_player_right() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (_, read) = player.pair(Permission::Read);
    let (_, control) = player.pair(Permission::Control);
    let (_, setup) = player.pair(Permission::Setup);
    let restarted = disk.start(START + 1).unwrap();
    for player in [&player, &restarted] {
        for (receipt, permission) in [
            (&read, Permission::Read),
            (&control, Permission::Control),
            (&setup, Permission::Setup),
        ] {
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
                    Permission::Control | Permission::Setup => Ok(permission),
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
fn what_a_pairing_says_and_whether_it_was_used_survive_a_restart() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let maker = ControllerId([9; 16]);
    let made_for = MadeFor {
        kind: at(PLACE),
        code_from: CodeFrom::Client(maker),
    };
    let code = player.code_from(Permission::Setup, made_for.code_from);
    let receipt = player.enter(&code, 1, None).unwrap();
    // The answer was lost, and is asked for again. That is no use.
    player.enter(&code, 1, None).unwrap();
    let shown = |player: &Player| {
        let list = player.authority.lock().unwrap().paired_controllers();
        let [entry] = &list[..] else {
            panic!("one pairing");
        };
        assert_eq!(entry.name, "Synthetic browser");
        assert!(entry.claims == Some(Claim::Browser) && entry.made_for == made_for);
        assert_eq!(entry.permission, Permission::Setup);
        entry.used
    };
    assert!(!shown(&player));
    let player = disk.start(START + 1).unwrap();
    assert!(!shown(&player));
    assert!(!player.maintain().unwrap(), "nothing to save");
    assert!(player.knows(&receipt.access_token, &at(PLACE)));
    assert!(shown(&player));
    // One save more in its life.
    assert!(player.maintain().unwrap());
    assert!(player.knows(&receipt.access_token, &at(PLACE)));
    assert!(!player.maintain().unwrap());
    assert!(shown(&disk.start(START + 2).unwrap()));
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
    let saves = disk.saves(); // That start saved once.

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
            {
                let authority = player.authority.lock().unwrap();
                assert_eq!(authority.unsaved, unknown);
                assert_eq!(authority.removal_unsaved(), unknown);
            }

            // Death at any point leaves at most one controller, no grant, and
            // the grant identifier still revokes it.
            let history = disk.0.lock().unwrap().history.clone();
            for (records, next_number, ever_paired) in history {
                let left = Fake::default();
                {
                    let mut content = left.0.lock().unwrap();
                    content.records = records;
                    content.next_number = next_number;
                    content.ever_paired = ever_paired;
                }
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
    assert_eq!(history[history.len() - 2].0.len(), 2, "the older snapshot");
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
    assert_eq!(player.redeem(&grant, 1).err(), Some(RedeemError::NoPlace));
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
    assert!(player.lives(&receipt.access_token));
    player.now.lock().unwrap().monotonic += Duration::from_secs(1);
    assert!(!player.lives(&receipt.access_token));

    let disk = Fake::default();
    let (_, receipt) = disk.start(START).unwrap().pair(Permission::Read);
    let player = disk.start(expiry).unwrap();
    assert!(!player.lives(&receipt.access_token));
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
            Some(RedeemError::ClockBehind)
        );
    }
    assert_eq!(disk.wall(), START + CREDENTIAL_SECS);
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

/// A machine without a clock battery, which starts in 1970 every time.
const UNSET: u64 = 1_000;

#[test]
fn a_pairing_expires_even_if_every_start_is_in_1970() {
    let disk = Fake::default();
    let (_, receipt) = disk.start(START).unwrap().pair(Permission::Control);
    for boot in 1..=6 {
        let player = disk.start(UNSET).unwrap();
        assert!(player.lives(&receipt.access_token));
        player.advance(15 * DAY);
        assert_eq!(player.lives(&receipt.access_token), boot < 6);
        player.stop().unwrap();
        assert_eq!(disk.wall(), START + boot * 15 * DAY);
    }
    assert_eq!(disk.count(), 0);
}

#[test]
fn a_power_cut_loses_less_than_an_hour_while_the_clock_is_behind() {
    let disk = Fake::default();
    disk.start(START).unwrap().pair(Permission::Control);
    for boot in 1..=3 {
        let player = disk.start(UNSET).unwrap();
        player.advance(3_599);
        assert_eq!(player.maintain(), Ok(false));
        player.advance(1);
        assert_eq!(player.maintain(), Ok(true));
        player.advance(3_599);
        assert_eq!(player.maintain(), Ok(false));
        assert_eq!(disk.wall(), START + boot * 3_600);
    }
}

#[test]
fn without_a_stored_controller_the_time_is_saved_daily() {
    let disk = Fake::default();
    disk.start(START).unwrap();
    let player = disk.start(UNSET).unwrap();
    player.advance(DAY - 1);
    assert_eq!(player.maintain(), Ok(false));
    player.advance(1);
    assert_eq!(player.maintain(), Ok(true));
}

#[test]
fn only_a_clock_over_an_hour_behind_saves_hourly() {
    for (back, hourly) in [(3_600, false), (3_601, true)] {
        let disk = Fake::default();
        let player = disk.start(START).unwrap();
        player.set_wall(START - back);
        player.pair(Permission::Read);
        player.advance(3_600);
        assert_eq!(player.maintain(), Ok(hourly));
    }
}

#[test]
fn pairing_stops_only_if_less_than_seven_days_would_remain() {
    for (back, behind) in [(83 * DAY, false), (83 * DAY + 1, true)] {
        let disk = Fake::default();
        let player = disk.start(START).unwrap();
        player.set_wall(START - back);
        assert_eq!(player.clock_behind(), behind);
        for acl in [
            AccessList::for_local_player(),
            AccessList::for_local_wave([1; 16]),
        ] {
            let grant = player.issue_with(Permission::Read, acl);
            let result = player.redeem(&grant, 1);
            if behind {
                let error = result.unwrap_err();
                assert_eq!(error, RedeemError::ClockBehind);
                assert_eq!(error.category(), "pairing_clock_behind");
            } else {
                assert_eq!(result.unwrap().expires_at_unix_seconds, START + 7 * DAY);
            }
        }
        assert_eq!(disk.count(), usize::from(!behind));
        if !behind {
            let (_, last) = player.pair(Permission::Read);
            player.run(Duration::from_secs(7 * DAY - 1));
            assert!(player.lives(&last.access_token));
            player.run(Duration::from_secs(1));
            assert!(!player.lives(&last.access_token));
        }
    }
}

/// How far a hardware clock in local time is ahead, until it is corrected.
const AHEAD: u64 = 10 * 60 * 60;

/// Starts with the clock ahead, corrects it, and pairs.
fn pair_after_correction(disk: &Fake, real: u64) -> (Player, IssuedGrant, PairingReceipt) {
    let player = disk.start(real + AHEAD).unwrap();
    player.set_wall(real);
    let (grant, receipt) = player.pair(Permission::Control);
    (player, grant, receipt)
}

#[test]
fn a_clock_ten_hours_ahead_at_every_start_never_stops_pairing() {
    let disk = Fake::default();
    let mut first = None;
    // Every third day, because the store has only 32 places.
    for day in (0..100).step_by(3) {
        let real = START + day * DAY;
        let (player, _, receipt) = pair_after_correction(&disk, real);
        assert!(!player.clock_behind());
        assert_eq!(player.time(), real + AHEAD, "the gap does not add up");
        assert_eq!(receipt.expires_at_unix_seconds, real + CREDENTIAL_SECS);
        // Nor does it stop a grant that is never stored.
        let narrow = player.issue_with(Permission::Read, AccessList::for_local_wave([1; 16]));
        let narrow = player.redeem(&narrow, 1).unwrap();
        assert_eq!(narrow.expires_at_unix_seconds, real + CREDENTIAL_SECS);
        let first = first.get_or_insert(receipt);
        assert_eq!(player.lives(&first.access_token), day < 90);
        player.advance(3 * DAY - AHEAD);
        player.stop().unwrap();
    }
}

#[test]
fn an_unused_pairing_after_a_correction_runs_for_less_than_ninety_days() {
    let disk = Fake::default();
    let (player, _, receipt) = pair_after_correction(&disk, START);
    player.advance(CREDENTIAL_SECS - AHEAD - 1);
    assert!(player.lives(&receipt.access_token));
    player.advance(1);
    assert!(!player.lives(&receipt.access_token));
}

#[test]
fn a_pairing_after_a_correction_survives_a_restart_with_any_clock() {
    let later = START + 89 * DAY;
    for (wall, left, pairs) in [
        (START, CREDENTIAL_SECS - AHEAD, true),
        (START + AHEAD, CREDENTIAL_SECS - AHEAD, true),
        (UNSET, CREDENTIAL_SECS - AHEAD, false),
        // The same after 89 days switched off, which 1970 does not show.
        (later, DAY, true),
        (later + AHEAD, DAY - AHEAD, true),
    ] {
        let disk = Fake::default();
        let (player, _, receipt) = pair_after_correction(&disk, START);
        player.stop().unwrap();
        let player = disk.start(wall).unwrap();
        assert_eq!(player.clock_behind(), !pairs);
        let grant = player.issue(Permission::Read);
        assert_eq!(player.redeem(&grant, 1).is_ok(), pairs);
        player.run(Duration::from_secs(left - 1));
        assert!(player.lives(&receipt.access_token));
        player.run(Duration::from_secs(1));
        assert!(!player.lives(&receipt.access_token));
    }
}

#[test]
fn the_receipt_shows_the_stored_expiry_and_a_client_accepts_it() {
    let disk = Fake::default();
    let (player, grant, receipt) = pair_after_correction(&disk, START);
    let expiry = receipt.expires_at_unix_seconds;
    assert_eq!(disk.0.lock().unwrap().records[0].expires_at, expiry);
    let replay = player.redeem(&grant, 1).unwrap();
    assert_eq!(replay.expires_at_unix_seconds, expiry);
    // The check of the Home Assistant client, by the corrected clock and by
    // one that agrees with the engine's own time.
    for client in [START, START + AHEAD] {
        assert!(client < expiry && expiry <= MAX_WIRE_INTEGER);
    }
}

#[test]
fn time_is_the_highest_reading_plus_the_time_run_since() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    for _ in 0..1_000 {
        player.run(Duration::from_millis(900));
        player.time();
    }
    assert_eq!(player.time(), START + 900, "no part of a second is lost");
    player.set_wall(START + 5_000);
    assert_eq!(player.time(), START + 5_000);
    player.set_wall(START + 100);
    assert_eq!(player.time(), START + 5_000);
    player.run(Duration::from_secs(10));
    assert_eq!(player.time(), START + 5_010);
    player.stop().unwrap();

    let player = disk.start(UNSET).unwrap();
    assert_eq!(player.time(), START + 5_010);
    player.run(Duration::from_secs(7));
    assert_eq!(player.time(), START + 5_017);

    // Without a store, only the wall clock counts, as before.
    let now = player.now();
    let mut memory = LanAuthority::start(now).unwrap();
    memory
        .maintain(ClockSample {
            monotonic: now.monotonic + Duration::from_secs(10),
            ..now
        })
        .unwrap();
    assert_eq!(memory.last.unix_seconds, now.unix_seconds);
}

#[test]
fn a_failed_clock_does_not_stop_a_due_save() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let broken = || Err(PairingError::Unavailable);
    for stop in [false, true] {
        let (grant, _) = player.pair(Permission::Read);
        let mut authority = player.authority.lock().unwrap();
        assert!(authority.revoke_grant_immediately(grant.id));
        drop(authority);
        let save = || {
            if stop {
                player.store.stop(&player.authority, broken)
            } else {
                player.store.maintain(&player.authority, broken).map(|_| ())
            }
        };
        disk.plan(&[FAILURES[0]]);
        assert!(save().unwrap_err().no_space(), "the save error wins");
        assert_eq!(disk.count(), 1);
        let error = save().unwrap_err();
        assert_eq!(error.category(), "pairing_authority_unavailable");
        assert_eq!(disk.count(), 0);
    }
}

#[test]
fn a_controller_saved_but_not_created_is_removed_later() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let grant = player.issue(Permission::Control);
    let (busy, id) = (player.clone(), grant.id);
    disk.during(move || {
        let mut authority = busy.authority.lock().unwrap();
        assert!(authority.revoke_grant_immediately(id));
    });
    disk.plan(&[Outcome::Saved, FAILURES[0]]);
    assert_eq!(
        player.redeem(&grant, 1).err(),
        Some(RedeemError::Pairing(PairingError::InvalidGrant))
    );
    assert_eq!((player.controllers(), disk.count()), (0, 1));
    assert_eq!(player.maintain(), Ok(true));
    assert_eq!(disk.count(), 0);
}

#[test]
fn an_idle_player_notices_that_a_restored_controller_expired() {
    let disk = Fake::default();
    disk.start(START).unwrap().pair(Permission::Read);
    let expiry = START + CREDENTIAL_SECS;
    let player = disk.start(expiry - 10).unwrap();
    let mut authority = player.authority.lock().unwrap();
    // Either hint alone would do here, so check both.
    let end = player.now().monotonic + Duration::from_secs(10);
    assert_eq!(authority.next_record_expiry, Some(end));
    assert_eq!(authority.next_controller_wall_expiry, Some(expiry));
    player.advance(9);
    assert_eq!(authority.maintain_idle(player.now()), Ok(false));
    player.advance(1);
    assert_eq!(authority.maintain_idle(player.now()), Ok(true));
    assert!(authority.expired_binding(), "its sockets are closed");
}

#[test]
fn a_revocation_takes_effect_while_another_save_is_slow() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (old, receipt) = player.pair(Permission::Control);
    let grant = player.issue(Permission::Control);
    let revoking = Arc::new(Mutex::new(None));
    let (busy, thread) = (player.clone(), revoking.clone());
    disk.during(move || {
        let (told, revoked) = std::sync::mpsc::channel();
        let other = busy.clone();
        *thread.lock().unwrap() = Some(std::thread::spawn(move || {
            let clock = || Ok(other.now());
            let callback = |_: &LanAuthority| told.send(()).unwrap();
            other
                .store
                .revoke_grant(&other.authority, clock, old.id, callback)
        }));
        // This save cannot end before the revocation is in effect.
        revoked.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(!busy.accepts(&receipt.access_token));
    });
    player.redeem(&grant, 1).unwrap();
    let thread = revoking.lock().unwrap().take().unwrap();
    let revocation = thread.join().unwrap().unwrap();
    assert_eq!((revocation.found, revocation.saved), (true, Ok(())));
    assert_eq!((player.controllers(), disk.count()), (1, 1));
}

#[test]
fn a_table_that_fills_during_a_save_keeps_the_grant() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let grant = player.issue(Permission::Control);
    let busy = player.clone();
    disk.during(move || {
        let mut authority = busy.authority.lock().unwrap();
        while authority.receipts.len() < MAX_RECEIPTS {
            let acl = AccessList::for_local_wave([1; 16]);
            let other = authority.issue(busy.now(), Permission::Read, acl).unwrap();
            authority
                .redeem(busy.now(), &other.secret, &Secret::from_raw(&[1; 32]))
                .unwrap();
        }
    });
    assert_eq!(
        player.redeem(&grant, 1).err(),
        Some(RedeemError::Pairing(PairingError::Capacity))
    );
    assert_eq!((player.controllers(), disk.count()), (MAX_RECEIPTS, 0));
    player.advance(RECOVERY_SECS);
    player.redeem(&grant, 1).unwrap();
    assert_eq!(disk.count(), 1);
}

#[test]
fn an_unknown_result_makes_another_save_due() {
    for outcome in FAILURES {
        let disk = Fake::default();
        let player = disk.start(START).unwrap();
        let (grant, _) = player.pair(Permission::Read);
        assert_eq!(player.revoke(grant.id).saved, Ok(()));
        disk.plan(&[outcome]);
        assert!(player.revoke(grant.id).saved.is_err());
        let unknown = matches!(outcome, Outcome::Unknown(_));
        assert_eq!(player.maintain(), Ok(unknown));
    }
}

#[test]
fn a_restored_life_is_never_longer_than_a_new_one() {
    let disk = Fake::default();
    let (_, receipt) = disk.start(START).unwrap().pair(Permission::Read);
    disk.0.lock().unwrap().records[0].expires_at = START + 2 * CREDENTIAL_SECS;
    let player = disk.start(START).unwrap();
    player.run(Duration::from_secs(CREDENTIAL_SECS - 1));
    assert!(player.accepts(&receipt.access_token));
    player.run(Duration::from_secs(1));
    assert!(!player.accepts(&receipt.access_token));
}

#[test]
fn the_limits_between_clock_and_stored_time_are_exact() {
    let year = 366 * DAY;
    for (stored, now, expected) in [
        (START, START + 10 * year, None),
        (START, START + 10 * year + 1, Some("pairing_clock_ahead")),
        (START + year, START, None),
        (START + year + 1, START, Some("pairing_stored_clock_ahead")),
    ] {
        let disk = Fake::default();
        disk.0.lock().unwrap().wall = stored;
        let error = disk.start(now).err().map(|error| error.category());
        assert_eq!(error, expected);
    }
}

#[test]
fn a_poisoned_authority_closes_outputs_before_and_during_a_save() {
    for during in [false, true] {
        let disk = Fake::default();
        let player = disk.start(START).unwrap();
        let (_, receipt) = player.pair(Permission::Control);
        let output = player.output(&receipt.access_token);
        let grant = player.issue(Permission::Control);
        if during {
            let busy = player.clone();
            disk.during(move || busy.poison());
        } else {
            player.poison();
        }
        assert!(!output.revoked());
        assert_eq!(
            player.redeem(&grant, 1).err(),
            Some(RedeemError::Pairing(PairingError::Unavailable))
        );
        assert!(output.revoked());
    }
}

#[test]
fn a_poisoned_store_is_reported_but_revocation_still_takes_effect() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (kept, receipt) = player.pair(Permission::Control);
    let (_, other) = player.pair(Permission::Control);
    let output = player.output(&other.access_token);
    let grant = player.issue(Permission::Control);
    disk.during(|| panic!("synthetic panic during a save"));
    let busy = player.clone();
    let panicked = std::thread::spawn(move || busy.redeem(&grant, 1).is_ok());
    assert!(panicked.join().is_err());

    let unavailable = "pairing_authority_unavailable";
    assert_eq!(player.maintain().unwrap_err().category(), unavailable);
    assert_eq!(player.stop().unwrap_err().category(), unavailable);
    let revocation = player.revoke(kept.id);
    assert!(revocation.found);
    assert_eq!(revocation.saved.unwrap_err().category(), unavailable);
    assert!(!player.accepts(&receipt.access_token));
    // The disk is no reason to stop anything for other controllers.
    assert!(player.accepts(&other.access_token));
    assert!(!output.revoked());
}

#[test]
fn a_revocation_stays_unsaved_until_its_save_has_ended() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (grant, _) = player.pair(Permission::Read);
    let unsaved = |player: &Player| {
        let authority = player.authority.lock().unwrap();
        (
            authority.removal_unsaved(),
            authority.saving_since().is_some(),
        )
    };
    assert_eq!(unsaved(&player), (false, false));
    let busy = player.clone();
    disk.during(move || assert_eq!(unsaved(&busy), (true, true)));
    disk.plan(&[FAILURES[0]]);
    assert!(player.revoke(grant.id).saved.is_err());
    assert_eq!(unsaved(&player), (true, false));
    let busy = player.clone();
    disk.during(move || assert_eq!(unsaved(&busy), (true, true)));
    assert_eq!(player.maintain(), Ok(true));
    assert_eq!(unsaved(&player), (false, false));
}

#[test]
fn an_expiry_is_saved_but_is_no_unsaved_revocation() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    player.pair(Permission::Read);
    player.advance(CREDENTIAL_SECS);
    player.time();
    assert_eq!(player.controllers(), 0);
    let unsaved = |player: &Player| {
        let authority = player.authority.lock().unwrap();
        (authority.unsaved, authority.removal_unsaved())
    };
    assert_eq!(unsaved(&player), (true, false));
    let busy = player.clone();
    disk.during(move || assert_eq!(unsaved(&busy), (false, false)));
    disk.plan(&[FAILURES[0]]);
    assert!(player.maintain().is_err());
    assert_eq!(unsaved(&player), (true, false));
    assert_eq!(player.maintain(), Ok(true));
    assert_eq!((unsaved(&player), disk.count()), ((false, false), 0));
}

#[test]
fn a_number_is_never_given_to_another_controller() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    player.pair(Permission::Read);
    player.pair(Permission::Control);
    let (highest, _) = player.pair(Permission::Read);
    assert_eq!(player.numbers(), [3, 2, 1], "newest first");
    assert!(player.revoke(highest.id).found);

    // The list alone no longer shows that 3 was ever used.
    let player = disk.start(START + 1).unwrap();
    assert_eq!(player.numbers(), [2, 1], "the same after a restart");
    let (highest, _) = player.pair(Permission::Read);
    assert_eq!(player.numbers(), [4, 2, 1]);
    assert!(player.revoke(highest.id).found);
    player.pair(Permission::Read);
    assert_eq!(player.numbers(), [5, 2, 1], "nor without a restart");

    player.advance(CREDENTIAL_SECS);
    player.pair(Permission::Read);
    assert_eq!(player.numbers(), [6], "the others have expired");
}

#[test]
fn a_failed_save_uses_up_its_number() {
    for outcome in FAILURES {
        let disk = Fake::default();
        let player = disk.start(START).unwrap();
        let grant = player.issue(Permission::Read);
        // The removal that follows an unknown result fails too.
        disk.plan(&[outcome, FAILURES[0]]);
        assert!(player.redeem(&grant, 1).is_err());
        assert!(player.numbers().is_empty());
        disk.plan(&[]);

        // Death now. Whatever is listed then keeps its number to itself.
        let restarted = disk.start(START).unwrap();
        let left = restarted.numbers();
        assert_eq!(left.len(), usize::from(outcome == Outcome::Unknown(true)));
        restarted.pair(Permission::Read);
        let numbers = restarted.numbers();
        assert_eq!(numbers.len(), left.len() + 1);
        assert!(left.iter().all(|number| *number < numbers[0]));

        player.redeem(&grant, 1).unwrap();
        assert_eq!(player.numbers(), [2]);
    }
}

#[test]
fn the_numbers_end_instead_of_starting_again() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    player.authority.lock().unwrap().next_number = u32::MAX - 1;
    player.pair(Permission::Read);
    let saves = disk.saves();
    let grant = player.issue(Permission::Read);
    assert_eq!(
        player.redeem(&grant, 1).err(),
        Some(RedeemError::Pairing(PairingError::Unavailable))
    );
    assert_eq!(player.numbers(), [u32::MAX - 1]);
    assert_eq!(disk.saves(), saves);
}

#[test]
fn saving_again_reports_only_the_save() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (grant, _) = player.pair(Permission::Read);
    let broken = || Err(PairingError::Unavailable);
    disk.plan(&[FAILURES[0], FAILURES[0]]);
    assert!(player.revoke(grant.id).saved.is_err());
    let error = player.store.save_now(&player.authority, broken);
    assert!(error.unwrap_err().no_space());
    assert_eq!(disk.count(), 1);
    assert_eq!(player.store.save_now(&player.authority, broken), Ok(()));
    assert_eq!(disk.count(), 0);

    // A shutdown has no later chance to notice the clock, so it reports it.
    let error = player.store.stop(&player.authority, broken).unwrap_err();
    assert_eq!(error.category(), "pairing_authority_unavailable");
}

#[test]
fn a_paired_controller_does_not_print_its_name() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    player.pair(Permission::Read);
    let mut list = player.authority.lock().unwrap().paired_controllers();
    list[0].name = "Synthetic Kitchen".to_owned();
    let printed = format!("{list:?}");
    assert!(!printed.contains("Kitchen"), "{printed}");
    assert!(printed.contains("REDACTED"), "{printed}");
}

#[test]
fn a_pairing_in_use_never_ends_and_an_unused_one_does() {
    let disk = Fake::default();
    let mut player = disk.start(START).unwrap();
    let (_, used) = player.pair(Permission::Control);
    let (_, unused) = player.pair(Permission::Control);
    for day in 1..=400 {
        player.advance(DAY);
        assert!(player.accepts(&used.access_token), "day {day}");
        assert_eq!(player.lives(&unused.access_token), day < 90, "day {day}");
        if day % 7 == 0 {
            player.stop().unwrap();
            player = disk.start(START + day * DAY).unwrap();
        }
    }
    player.stop().unwrap();
    let end = START + 400 * DAY + CREDENTIAL_SECS;
    let player = disk.start(end - 1).unwrap();
    assert!(player.lives(&used.access_token));
    player.advance(1);
    assert!(!player.accepts(&used.access_token), "a use comes too late");
    assert!(!disk.start(end).unwrap().accepts(&used.access_token));
}

/// Before uses counted, a pairing ended 30 days after it was made.
#[test]
fn a_use_also_extends_a_pairing_from_before_uses_counted() {
    let disk = Fake::default();
    let (_, receipt) = disk.start(START).unwrap().pair(Permission::Control);
    disk.0.lock().unwrap().records[0].expires_at = START + 30 * DAY;

    let player = disk.start(START + 29 * DAY).unwrap();
    let list = player.authority.lock().unwrap().paired_controllers();
    let shown = last_used(
        list[0].paired_at_unix_seconds,
        list[0].expires_at_unix_seconds,
    );
    assert_eq!(shown, START, "no use is known yet");
    assert!(player.accepts(&receipt.access_token));
    assert_eq!(player.maintain(), Ok(true));
    assert_eq!(
        disk.0.lock().unwrap().records[0].expires_at,
        START + 29 * DAY + CREDENTIAL_SECS
    );
    let player = disk.start(START + 100 * DAY).unwrap();
    assert!(player.lives(&receipt.access_token));

    // Without a use, the old end holds.
    disk.0.lock().unwrap().records[0].expires_at = START + 130 * DAY;
    let player = disk.start(START + 130 * DAY).unwrap();
    assert!(!player.accepts(&receipt.access_token));
}

#[test]
fn many_requests_need_one_save_a_day() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (_, receipt) = player.pair(Permission::Control);
    // The first day began with the pairing itself, and has the save of its first use.
    for expected in [1, 1, 1] {
        let saves = disk.saves();
        for _ in 0..1_440 {
            assert!(player.accepts(&receipt.access_token));
            assert!(player.accepts(&receipt.access_token));
            player.maintain().unwrap();
            player.advance(60);
        }
        assert_eq!(disk.saves() - saves, expected);
    }
}

#[test]
fn only_an_accepted_use_counts() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (grant, receipt) = player.pair(Permission::Read);
    player.advance(2 * DAY);
    player.time();
    player.numbers();
    assert!(!player.accepts(&Secret::from_raw(&[9; 32])));
    let other = player.issue(Permission::Read);
    player.redeem(&other, 2).unwrap();
    let mut authority = player.authority.lock().unwrap();
    let (id, revision) = (receipt.controller_id, 0);
    authority.use_binding(id, revision + 1);
    let expiry = |authority: &LanAuthority| {
        let mut all = authority.controllers.iter();
        all.find(|c| c.id == id).unwrap().expires_at_unix_seconds
    };
    assert_eq!(expiry(&authority), START + CREDENTIAL_SECS);
    // An open connection does, without a request.
    authority.use_binding(id, revision);
    assert_eq!(expiry(&authority), START + 2 * DAY + CREDENTIAL_SECS);

    assert!(authority.revoke_grant_immediately(grant.id));
    authority.use_binding(id, revision);
    assert_eq!(authority.controllers.len(), 1, "nothing removed comes back");
}

#[test]
fn a_use_during_a_removal_does_not_bring_it_back() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (grant, receipt) = player.pair(Permission::Control);
    player.advance(2 * DAY);
    assert!(player.accepts(&receipt.access_token));
    let busy = player.clone();
    let token = Secret::parse(receipt.access_token.expose()).unwrap();
    disk.during(move || assert!(!busy.accepts(&token)));
    assert_eq!(player.revoke(grant.id).saved, Ok(()));
    assert_eq!(player.maintain(), Ok(false));
    assert_eq!(disk.count(), 0);
    let player = disk.start(START + 2 * DAY).unwrap();
    assert!(!player.accepts(&receipt.access_token));
}

#[test]
fn a_use_that_was_not_saved_ends_a_pairing_earlier_never_later() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (_, receipt) = player.pair(Permission::Control);
    player.advance(3 * DAY);
    assert!(player.accepts(&receipt.access_token));
    // The power fails here, before the next save.
    let player = disk.start(START + CREDENTIAL_SECS - 1).unwrap();
    assert!(player.lives(&receipt.access_token));
    player.advance(1);
    assert!(!player.accepts(&receipt.access_token));

    // A save that fails is tried again.
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (_, receipt) = player.pair(Permission::Control);
    player.advance(DAY / 2);
    player.maintain().unwrap();
    player.advance(DAY / 2);
    assert!(player.accepts(&receipt.access_token));
    disk.plan(&[FAILURES[0]]);
    assert!(player.maintain().is_err());
    assert_eq!(player.maintain(), Ok(true));
    let saved = disk.0.lock().unwrap().records[0].expires_at;
    assert_eq!(saved, START + DAY + CREDENTIAL_SECS);
}

#[test]
fn a_use_counts_by_the_time_that_never_goes_back() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (_, receipt) = player.pair(Permission::Control);
    player.advance(10 * DAY);
    player.stop().unwrap();
    // Every start is in 1970, but the pairing is used.
    for _ in 0..20 {
        let player = disk.start(UNSET).unwrap();
        player.advance(30 * DAY);
        assert!(player.accepts(&receipt.access_token));
        player.stop().unwrap();
    }
    // The largest time that the interface can express is no way around the end.
    let mut authority = player.authority.lock().unwrap();
    authority.last.unix_seconds = MAX_WIRE_INTEGER - 1;
    let before = authority.controllers[0].expires_at_unix_seconds;
    authority.use_binding(receipt.controller_id, 0);
    assert_eq!(authority.controllers[0].expires_at_unix_seconds, before);
}

/// A restart makes a new deadline from the stored end. So only a player that runs on
/// shows whether a use also moves the deadline itself.
#[test]
fn a_pairing_in_use_does_not_end_while_the_player_runs_on() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (_, receipt) = player.pair(Permission::Control);
    for day in 1..=200 {
        player.advance(DAY);
        assert!(player.accepts(&receipt.access_token), "day {day}");
    }
    player.advance(CREDENTIAL_SECS - 1);
    assert!(player.lives(&receipt.access_token));
    player.advance(1);
    assert!(!player.accepts(&receipt.access_token));
}

#[test]
fn devices_used_every_few_days_need_no_more_saves_than_none() {
    const DAYS: u64 = 84;
    // Each device at another time of the day, and every so many days.
    let saves_of = |devices: u64, every: u64| {
        let disk = Fake::default();
        let player = disk.start(START).unwrap();
        let mut tokens = Vec::new();
        for _ in 0..devices {
            let (_, receipt) = player.pair(Permission::Control);
            // The first use has a save of its own, once in the life of a pairing.
            assert!(player.accepts(&receipt.access_token));
            assert!(player.maintain().unwrap());
            tokens.push(receipt.access_token);
        }
        let before = disk.saves();
        for hour in 0..DAYS * 24 {
            for (device, token) in tokens.iter().enumerate() {
                if (hour + device as u64).is_multiple_of(every * 24) {
                    assert!(player.accepts(token));
                }
            }
            player.maintain().unwrap();
            player.advance(3_600);
        }
        disk.saves() - before
    };
    let idle = saves_of(0, 1);
    assert!(idle.abs_diff(DAYS as usize) <= 1, "{idle}");
    for (devices, every) in [(1, 1), (10, 1), (10, 2), (10, 3), (30, 3)] {
        let used = saves_of(devices, every);
        assert!(
            used.abs_diff(idle) <= 1,
            "{devices} devices, every {every} days: {used}, none: {idle}"
        );
    }
    // At most one for each use, where the daily save comes too late.
    assert!(saves_of(10, 7) <= idle + 10 * 12);
}

/// Such a player never gets to its daily save, and never stops in order.
#[test]
fn a_player_that_loses_its_power_every_evening_keeps_its_pairings() {
    let disk = Fake::default();
    let (_, receipt) = disk.start(START).unwrap().pair(Permission::Control);
    for day in 1..=200 {
        let player = disk.start(START + day * DAY).unwrap();
        assert!(player.accepts(&receipt.access_token), "day {day}");
        for _ in 0..10 {
            player.advance(3_600);
            player.maintain().unwrap();
        }
    }
}

const PLACE: &str = "https://192.0.2.1:8443";

impl Player {
    fn code(&self, right: Permission) -> Zeroizing<String> {
        self.code_from(right, CodeFrom::Engine)
    }

    fn code_from(&self, right: Permission, from: CodeFrom) -> Zeroizing<String> {
        let mut authority = self.authority.lock().unwrap();
        let code = authority.issue_browser_code(self.now(), right, from, false);
        code.unwrap_or_else(|error| panic!("{error:?}")).code
    }

    fn enter(
        &self,
        code: &str,
        nonce: u8,
        replaces: Option<ControllerId>,
    ) -> Result<PairingReceipt, RedeemError> {
        self.enter_as(Typist::Network(None), code, nonce, replaces)
    }

    fn enter_as(
        &self,
        typist: Typist,
        code: &str,
        nonce: u8,
        replaces: Option<ControllerId>,
    ) -> Result<PairingReceipt, RedeemError> {
        let grant = {
            let mut authority = self.authority.lock().unwrap();
            authority.try_browser_code(self.now(), typist, code)?
        };
        let nonce = Secret::from_raw(&[nonce; 32]);
        let browser = BrowserAt {
            at: PLACE.into(),
            replaces,
        };
        let clock = || Ok(self.now());
        let introduction = Introduction::new("Synthetic browser", Some(Claim::Browser));
        let store = &self.store;
        store.redeem(
            &self.authority,
            clock,
            &grant,
            &nonce,
            &introduction,
            Some(&browser),
        )
    }

    fn knows(&self, token: &Secret, kind: &Kind) -> bool {
        let mut authority = self.authority.lock().unwrap();
        authority.authenticate_as(self.now(), token, kind).is_ok()
    }
}

fn at(place: &str) -> Kind {
    Kind::Browser { at: place.into() }
}

const NOT_VALID: RedeemError = RedeemError::Pairing(PairingError::InvalidGrant);

#[test]
fn a_browser_code_works_once_however_it_is_typed_and_wrong_ones_do_not_end_it() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let code = player.code(Permission::Control);
    let (first, second) = code.split_once('-').unwrap();
    let letters = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
    for half in [first, second] {
        assert_eq!(half.len(), 4);
        assert!(half.bytes().all(|byte| letters.contains(&byte)));
    }
    let other = if &code[..1] == "2" { "3" } else { "2" };
    let wrong = [
        String::new(),
        first.to_owned(),
        format!("{}2", *code),
        format!("0{}", &code[1..]),
        format!("\u{e9}{}", &code[1..]),
        format!("{other}{}", &code[1..]),
        "2".repeat(4_000),
    ];
    for wrong in &wrong {
        assert_eq!(player.enter(wrong, 1, None).unwrap_err(), NOT_VALID);
    }
    let typed = format!(" {} {} ", first.to_lowercase(), second);
    let receipt = player.enter(&typed, 1, None).unwrap();
    // The answer was lost: the same nonce gets it again, and no other.
    let again = player.enter(&code, 1, None).unwrap();
    assert_eq!(again.access_token.expose(), receipt.access_token.expose());
    assert_eq!(player.enter(&code, 2, None).unwrap_err(), NOT_VALID);
    player.advance(RECOVERY_SECS);
    assert_eq!(player.enter(&code, 1, None).unwrap_err(), NOT_VALID);
    assert_eq!(player.numbers(), [1]);
}

#[test]
fn a_browser_code_ends_with_its_time_a_newer_one_and_a_restart() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let old = player.code(Permission::Setup);
    let new = player.code(Permission::Read);
    assert_ne!(*old, *new);
    // The codes of apps are apart from this one.
    let grant = player.issue(Permission::Read);
    assert_eq!(player.enter(&old, 1, None).unwrap_err(), NOT_VALID);
    player.advance(GRANT_SECS - 1);
    assert_eq!(
        player.enter(&new, 1, None).unwrap().permission,
        Permission::Read
    );
    player.redeem(&grant, 1).unwrap();
    let late = player.code(Permission::Read);
    player.advance(GRANT_SECS);
    assert_eq!(player.enter(&late, 1, None).unwrap_err(), NOT_VALID);
    let lost = player.code(Permission::Read);
    let restarted = disk.start(START + 1_000).unwrap();
    assert_eq!(restarted.enter(&lost, 1, None).unwrap_err(), NOT_VALID);
}

#[test]
fn tries_at_browser_codes_are_limited_each_second() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let code = player.code(Permission::Control);
    for _ in 0..3 {
        for _ in 0..CODE_TRIES_PER_SECOND {
            assert_eq!(player.enter("2222-2222", 1, None).unwrap_err(), NOT_VALID);
        }
        // Not even the right one, and it is not used up by that.
        assert_eq!(
            player.enter(&code, 1, None).unwrap_err(),
            PairingError::Capacity.into()
        );
        player.advance(1);
    }
    // Nobody in the network can shut out whoever sits at this computer, or the other way.
    let flood = |typist, other: &str| {
        for _ in 0..CODE_TRIES_PER_SECOND {
            assert_eq!(
                player.enter_as(typist, other, 1, None).unwrap_err(),
                NOT_VALID
            );
        }
        let full = player.enter_as(typist, &code, 1, None).unwrap_err();
        assert_eq!(full, PairingError::Capacity.into());
    };
    flood(Typist::Network(None), "2222-2222");
    let other = player.code(Permission::Read);
    player.enter_as(Typist::Here, &other, 1, None).unwrap();
    player.advance(1);
    let code = player.code(Permission::Control);
    for _ in 0..CODE_TRIES_PER_SECOND {
        let wrong = player.enter_as(Typist::Here, "2222-2222", 1, None);
        assert_eq!(wrong.unwrap_err(), NOT_VALID);
    }
    player.enter(&code, 1, None).unwrap();
}

#[test]
fn a_token_counts_only_the_way_it_was_made_for_also_after_a_restart() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let code = player.code(Permission::Setup);
    let cookie = player.enter(&code, 1, None).unwrap().access_token;
    let (_, client) = player.pair(Permission::Setup);
    let bearer = client.access_token;
    let restarted = disk.start(START + 1).unwrap();
    for player in [&player, &restarted] {
        for wrong in [
            Kind::Client,
            at("https://192.0.2.2:8443"),
            at("https://192.0.2.1.example:8443"),
            at("https://cassist.example:8443"),
        ] {
            assert!(!player.knows(&cookie, &wrong));
        }
        assert!(player.allows(&cookie, Operation::ReadLocalPlayer).is_err());
        let used = || {
            let list = player.authority.lock().unwrap().paired_controllers();
            list.iter().filter(|entry| entry.used).count()
        };
        // A refused use is none.
        assert_eq!(used(), 0);
        assert!(!player.knows(&bearer, &at(PLACE)));
        assert!(player.knows(&cookie, &at(PLACE)));
        assert!(player.knows(&bearer, &Kind::Client));
        assert_eq!(used(), 2);
    }
}

#[test]
fn a_browser_that_pairs_again_has_one_pairing_and_never_loses_a_right() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let first = player
        .enter(&player.code(Permission::Control), 1, None)
        .unwrap();
    let id = Some(first.controller_id);
    let less = player.code(Permission::Read);
    assert_eq!(
        player.enter(&less, 1, id).unwrap_err(),
        RedeemError::WouldShrink
    );
    assert!(player.knows(&first.access_token, &at(PLACE)));
    // The code is still good, for another browser.
    player.enter(&less, 1, None).unwrap();
    assert_eq!(player.numbers(), [2, 1]);

    // With every place taken, it takes its own one.
    for _ in 2..MAX_PAIRINGS {
        player.pair(Permission::Read);
    }
    let more = player.code(Permission::Setup);
    assert_eq!(
        player.enter(&more, 1, None).unwrap_err(),
        RedeemError::NoPlace
    );
    disk.0
        .lock()
        .unwrap()
        .plan
        .push_back(Outcome::Old(Cause::NoSpace));
    assert!(matches!(
        player.enter(&more, 1, id),
        Err(RedeemError::NotSaved(_))
    ));
    assert!(player.knows(&first.access_token, &at(PLACE)));
    let saves = disk.saves();
    let second = player.enter(&more, 1, id).unwrap();
    assert_eq!(disk.saves() - saves, 1, "one save for both");
    let restarted = disk.start(START + 1).unwrap();
    for player in [&player, &restarted] {
        assert!(!player.knows(&first.access_token, &at(PLACE)));
        assert!(player.knows(&second.access_token, &at(PLACE)));
        assert_eq!(player.numbers().len(), MAX_PAIRINGS);
    }
    let health = player.authority.lock().unwrap();
    assert!(!health.removal_unsaved());
}

#[test]
fn the_first_setup_is_only_before_any_pairing() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let first = |player: &Player| {
        let mut authority = player.authority.lock().unwrap();
        authority
            .issue_browser_code(player.now(), Permission::Setup, CodeFrom::Engine, true)
            .map(|made| made.code)
    };
    let repeated = first(&player).unwrap();
    let code = first(&player).unwrap();
    assert_eq!(player.enter(&repeated, 1, None).unwrap_err(), NOT_VALID);
    let receipt = player.enter(&code, 1, None).unwrap();
    assert_eq!(receipt.permission, Permission::Setup);
    assert_eq!(first(&player).unwrap_err(), CodeRefused::NotFirst);
    // Not again once the list is empty, now or after a restart.
    let id = player.authority.lock().unwrap().paired_controllers()[0].grant_id;
    player.revoke(id).saved.unwrap();
    assert!(player.numbers().is_empty());
    assert_eq!(first(&player).unwrap_err(), CodeRefused::NotFirst);
    let restarted = disk.start(START + 1).unwrap();
    assert_eq!(first(&restarted).unwrap_err(), CodeRefused::NotFirst);
    // Nor for the page in Home Assistant.
    let mut authority = restarted.authority.lock().unwrap();
    let access = authority.access(restarted.now()).unwrap();
    assert_eq!((access.reason, access.living), (AccessReason::Lost, None));
    drop(authority);
    // An app that was paired first counts too.
    let other = Fake::default().start(START).unwrap();
    other.pair(Permission::Read);
    assert_eq!(first(&other).unwrap_err(), CodeRefused::NotFirst);
}

/// The first browser cannot be saved, and its code runs out. Then it is still the first.
#[test]
fn a_first_pairing_that_was_never_saved_leaves_the_first_setup_open() {
    for outcome in FAILURES {
        let disk = Fake::default();
        let player = disk.start(START).unwrap();
        let first = |player: &Player| {
            let mut authority = player.authority.lock().unwrap();
            authority
                .issue_browser_code(player.now(), Permission::Setup, CodeFrom::Engine, true)
                .map(|made| made.code)
        };
        let code = first(&player).unwrap();
        // The save that takes an unknown pairing back fails too.
        disk.plan(&[outcome, outcome]);
        assert!(matches!(
            player.enter(&code, 1, None),
            Err(RedeemError::NotSaved(_))
        ));
        disk.plan(&[]);
        player.advance(GRANT_SECS);
        assert_eq!(player.enter(&code, 1, None).unwrap_err(), NOT_VALID);
        // The disk works again: without a restart, and after one.
        let code = first(&player).unwrap();
        player.maintain().unwrap();
        player
            .store
            .stop(&player.authority, || Ok(player.now()))
            .unwrap();
        assert_eq!(disk.count(), 0);
        let restarted = disk.start(START + 1_000).unwrap();
        assert!(first(&restarted).is_ok());
        player.enter(&code, 1, None).unwrap();
        assert_eq!(first(&player).unwrap_err(), CodeRefused::NotFirst);
        assert_eq!(player.numbers(), [2], "the first number was used up");
    }
}

#[test]
fn the_page_in_home_assistant_never_ends_a_code_of_the_owner() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let access = || {
        let mut authority = player.authority.lock().unwrap();
        authority.access(player.now()).unwrap()
    };
    let make = |reason| {
        let mut authority = player.authority.lock().unwrap();
        authority.issue_access_code(player.now(), reason)
    };
    let refused = |reason| make(reason).err().unwrap();
    assert_eq!(
        access(),
        AccessState {
            reason: AccessReason::First,
            living: None
        }
    );
    assert_eq!(refused(AccessReason::Lost), AccessRefused::Changed);
    let first = make(AccessReason::First).ok().unwrap();
    player.advance(100);
    let left = Duration::from_secs(GRANT_SECS - 100);
    assert_eq!(access().living, Some((first.id, left)));
    assert_eq!(refused(AccessReason::First), AccessRefused::Living);

    // Used: it is gone at once, and the same press makes the next one.
    let receipt = player.enter(&first.code, 1, None).unwrap();
    assert_eq!(receipt.permission, Permission::Setup);
    assert_eq!(
        access(),
        AccessState {
            reason: AccessReason::Lost,
            living: None
        }
    );
    assert_eq!(refused(AccessReason::First), AccessRefused::Changed);
    let second = make(AccessReason::Lost).ok().unwrap();
    assert_ne!(first.id, second.id);

    // The computer itself always goes first. Then another code lives.
    let owner = player.code(Permission::Control);
    let (id, _) = access().living.unwrap();
    assert_ne!(id, second.id);
    assert_eq!(player.enter(&second.code, 1, None).unwrap_err(), NOT_VALID);
    assert_eq!(refused(AccessReason::Lost), AccessRefused::Living);
    player.enter(&owner, 1, None).unwrap();

    // A code of a device does not stand in the way: it could be a stolen one.
    let of_device = player.code_from(Permission::Control, CodeFrom::Client(receipt.controller_id));
    assert_eq!(access().living, None);
    let third = make(AccessReason::Lost).ok().unwrap();
    assert_eq!(player.enter(&of_device, 1, None).unwrap_err(), NOT_VALID);
    player.advance(GRANT_SECS);
    assert_eq!(access().living, None);
    assert_eq!(player.enter(&third.code, 1, None).unwrap_err(), NOT_VALID);
}

/// Nobody may be the first one beside another device that is just being paired.
#[test]
fn only_one_device_is_ever_the_first() {
    let first = |player: &Player| {
        let mut authority = player.authority.lock().unwrap();
        let now = player.now();
        authority.issue_browser_code(now, Permission::Setup, CodeFrom::Engine, true)
    };
    // Made before the app is paired: it ends with that.
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let app = player.issue(Permission::Control);
    let waiting = first(&player).ok().unwrap().code;
    // While the app is being saved, there is no code at all.
    let (sender, refused) = std::sync::mpsc::channel();
    let other = player.clone();
    disk.during(move || {
        let _ = sender.send(first(&other).err());
    });
    player.redeem(&app, 1).unwrap();
    assert_eq!(refused.recv().unwrap(), Some(CodeRefused::Saving));
    assert_eq!(player.enter(&waiting, 1, None).unwrap_err(), NOT_VALID);
    assert_eq!(first(&player).err(), Some(CodeRefused::NotFirst));
    assert_eq!(player.numbers(), [1]);
    // An ordinary code goes on after somebody else was paired.
    let code = player.code(Permission::Setup);
    player.pair(Permission::Read);
    player.enter(&code, 1, None).unwrap();

    // An app that could not be saved leaves it open, and so does its number.
    for outcome in FAILURES {
        let disk = Fake::default();
        let player = disk.start(START).unwrap();
        let app = player.issue(Permission::Control);
        disk.plan(&[outcome, outcome]);
        player.redeem(&app, 1).unwrap_err();
        assert!(first(&player).is_ok(), "{outcome:?}");
        disk.plan(&[]);
        player.maintain().unwrap();
        assert!(first(&disk.start(START + 1).unwrap()).is_ok());
    }

    // The power fails between the save and the answer: somebody was the first.
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let code = first(&player).ok().unwrap().code;
    player.enter(&code, 1, None).unwrap();
    let restarted = disk.start(START + 1).unwrap();
    assert_eq!(first(&restarted).err(), Some(CodeRefused::NotFirst));
}

/// The save is good, but the code was ended meanwhile: nobody was paired.
#[test]
fn a_pairing_that_is_taken_back_leaves_the_first_setup_open() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let first = |player: &Player| {
        let mut authority = player.authority.lock().unwrap();
        authority.issue_browser_code(player.now(), Permission::Setup, CodeFrom::Engine, true)
    };
    let made = first(&player).ok().unwrap();
    let (other, id) = (player.clone(), made.id);
    disk.during(move || {
        assert!(other.authority.lock().unwrap().revoke_grant_immediately(id));
    });
    assert_eq!(player.enter(&made.code, 1, None).unwrap_err(), NOT_VALID);
    assert_eq!(disk.count(), 0);
    assert!(first(&player).is_ok());
    assert!(first(&disk.start(START + 1).unwrap()).is_ok());
}

/// Nothing tells whether the browser was saved, and taking it back fails too. If the power
/// fails then, somebody was the first, whom nobody uses. That is the safe side.
#[test]
fn an_unknown_first_pairing_counts_after_a_restart_only_if_it_is_on_the_disk() {
    let first = |player: &Player| {
        let mut authority = player.authority.lock().unwrap();
        let now = player.now();
        authority.issue_browser_code(now, Permission::Setup, CodeFrom::Engine, true)
    };
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let code = first(&player).ok().unwrap().code;
    disk.plan(&[Outcome::Unknown(true), Outcome::Old(Cause::NoSpace)]);
    player.enter(&code, 1, None).unwrap_err();
    let restarted = disk.start(START + 1).unwrap();
    assert_eq!(first(&restarted).err(), Some(CodeRefused::NotFirst));
    let list = restarted.authority.lock().unwrap().paired_controllers();
    assert!(matches!(&list[..], [entry] if !entry.used));

    // Taking it back works: open again, now and after a restart.
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let code = first(&player).ok().unwrap().code;
    disk.plan(&[Outcome::Unknown(true)]);
    player.enter(&code, 1, None).unwrap_err();
    assert_eq!(disk.count(), 0);
    assert!(first(&player).is_ok());
    assert!(first(&disk.start(START + 1).unwrap()).is_ok());
}

#[test]
fn somebody_was_paired_here_also_when_every_pairing_has_ended() {
    let disk = Fake::default();
    disk.start(START).unwrap().pair(Permission::Read);
    for _ in 0..2 {
        let later = disk.start(START + CREDENTIAL_SECS + DAY).unwrap();
        assert!(later.numbers().is_empty());
        let mut authority = later.authority.lock().unwrap();
        let now = later.now();
        let made = authority.issue_browser_code(now, Permission::Setup, CodeFrom::Engine, true);
        assert_eq!(made.err(), Some(CodeRefused::NotFirst));
    }
}

/// The owner changes the port, for example from 8443 to 443. No browser is locked out.
#[test]
fn a_browser_stays_paired_when_only_the_port_changes() {
    assert_eq!(host_of("https://[fd00::1]:8443"), "https://[fd00::1]");
    assert_eq!(host_of("https://[fd00::1]"), "https://[fd00::1]");
    assert_eq!(
        host_of("https://cassist.example"),
        "https://cassist.example"
    );
    // The whole host counts, not how it begins, and a number is not a name.
    for (one, other) in [
        ("https://192.168.1.2:8443", "https://192.168.1.20:8443"),
        ("https://cassist.example", "https://cassist.example.org"),
        ("https://[fd00::1]:8443", "https://[fd00::1:8443]"),
        ("https://192.168.1.2:8443", "https://cassist.example:8443"),
    ] {
        assert!(!at(one).takes(&at(other)) && !at(other).takes(&at(one)));
    }
    assert!(!at(PLACE).takes(&Kind::Client) && !Kind::Client.takes(&at(PLACE)));
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let code = player.code(Permission::Setup);
    let first = player.enter(&code, 1, None).unwrap();
    let restarted = disk.start(START + 1).unwrap();
    for player in [&player, &restarted] {
        for place in [PLACE, "https://192.0.2.1", "https://192.0.2.1:9443"] {
            assert!(player.knows(&first.access_token, &at(place)), "{place}");
        }
    }
}

/// The kind of a code decides how its token has to come later.
#[test]
fn a_code_makes_only_the_kind_of_pairing_that_it_is_for() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let clock = || Ok(player.now());
    let nonce = Secret::from_raw(&[1; 32]);
    let redeem = |grant: &Secret, browser: Option<&BrowserAt>| {
        let (store, says) = (&player.store, Introduction::default());
        store.redeem(&player.authority, clock, grant, &nonce, &says, browser)
    };
    let browser = BrowserAt {
        at: PLACE.into(),
        replaces: None,
    };
    let app = player.issue(Permission::Control);
    assert_eq!(redeem(&app.secret, Some(&browser)).unwrap_err(), NOT_VALID);
    let code = player.code(Permission::Control);
    let grant = {
        let mut authority = player.authority.lock().unwrap();
        let now = player.now();
        authority
            .try_browser_code(now, Typist::Here, &code)
            .unwrap()
    };
    assert_eq!(redeem(&grant, None).unwrap_err(), NOT_VALID);
    assert!(player.numbers().is_empty());
    redeem(&app.secret, None).unwrap();
    redeem(&grant, Some(&browser)).unwrap();

    // A lost answer is given again only where the browser was paired.
    let authority = player.authority.lock().unwrap();
    let again = |place| {
        authority
            .repeated(&grant, &nonce, &at(place))
            .map(|r| r.is_some())
    };
    for place in [PLACE, "https://192.0.2.1"] {
        assert_eq!(again(place), Ok(true));
    }
    assert_eq!(
        again("https://cassist.example:8443"),
        Err(PairingError::InvalidGrant)
    );
}

fn device_code(
    player: &Player,
    maker: ControllerId,
    right: Permission,
    for_browser: bool,
) -> Result<DeviceCode, DeviceCodeRefused> {
    let mut authority = player.authority.lock().unwrap();
    authority.issue_device_code(player.now(), maker, right, for_browser)
}

fn browser_code(made: Result<DeviceCode, DeviceCodeRefused>) -> Zeroizing<String> {
    match made {
        Ok(DeviceCode::Browser(made)) => made.code,
        Ok(DeviceCode::Client(_)) => panic!("for a client"),
        Err(refused) => panic!("{refused:?}"),
    }
}

#[test]
fn a_device_with_setup_makes_codes_that_give_less_and_end_with_it() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (_, setup) = player.pair(Permission::Setup);
    let (_, other) = player.pair(Permission::Setup);
    let (_, control) = player.pair(Permission::Control);
    let maker = setup.controller_id;
    let refused = |maker, right| device_code(&player, maker, right, true).err();
    let forbidden = Some(DeviceCodeRefused::Forbidden);
    assert_eq!(refused(control.controller_id, Permission::Read), forbidden);
    assert_eq!(refused(ControllerId([9; 16]), Permission::Read), forbidden);
    assert_eq!(refused(maker, Permission::Setup), forbidden);

    // One code waits at a time. A new one ends the own one, of either kind.
    let first = browser_code(device_code(&player, maker, Permission::Control, true));
    let Ok(DeviceCode::Client(long)) = device_code(&player, maker, Permission::Read, false) else {
        panic!("no code");
    };
    assert_eq!(player.enter(&first, 1, None).unwrap_err(), NOT_VALID);
    let waiting = Some(DeviceCodeRefused::Waiting);
    assert_eq!(refused(other.controller_id, Permission::Read), waiting);
    let paired = player.redeem(&long, 1).unwrap();
    assert_eq!(paired.permission, Permission::Read);
    let list = player.authority.lock().unwrap().paired_controllers();
    let from = CodeFrom::Client(maker);
    assert!(list[0].made_for.code_from == from && list[0].controller_id == paired.controller_id);

    // It can be taken back, and only by its maker.
    let code = browser_code(device_code(&player, maker, Permission::Control, true));
    let cancel = |id| player.authority.lock().unwrap().cancel_device_code(id);
    assert!(!cancel(other.controller_id));
    assert!(cancel(maker) && !cancel(maker));
    assert_eq!(player.enter(&code, 1, None).unwrap_err(), NOT_VALID);

    // Whoever sits at this computer goes first, with either kind of code.
    for app in [true, false] {
        let code = browser_code(device_code(&player, maker, Permission::Control, true));
        if app {
            player.issue(Permission::Read);
        } else {
            player.code(Permission::Read);
        }
        assert_eq!(player.enter(&code, 1, None).unwrap_err(), NOT_VALID);
        assert_eq!(refused(maker, Permission::Read), waiting);
        player.advance(GRANT_SECS);
    }

    // It ends with its maker: removed, or ended by itself.
    let code = browser_code(device_code(&player, maker, Permission::Control, true));
    let mut authority = player.authority.lock().unwrap();
    assert!(authority.revoke_controller_immediately(maker));
    drop(authority);
    assert_eq!(player.enter(&code, 1, None).unwrap_err(), NOT_VALID);
    assert_eq!(refused(maker, Permission::Read), forbidden);
}

/// Without access at once, but listed until no restart can bring it back.
#[test]
fn a_removed_device_is_listed_until_its_removal_is_saved() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (grant, first) = player.pair(Permission::Setup);
    let (_, second) = player.pair(Permission::Read);
    let removed = |player: &Player| {
        let list = player.authority.lock().unwrap().removed_controllers();
        list.iter().map(|entry| entry.number).collect::<Vec<_>>()
    };
    disk.plan(&[Outcome::Old(Cause::NoSpace), Outcome::Unknown(false)]);
    assert!(player.revoke(grant.id).saved.is_err());
    assert!(!player.accepts(&first.access_token));
    assert_eq!((removed(&player), player.numbers()), (vec![1], vec![2]));
    {
        let authority = player.authority.lock().unwrap();
        let who = |token| authority.removed_with(token, &Kind::Client);
        assert_eq!(who(&first.access_token), Some(first.controller_id));
        assert_eq!(who(&second.access_token), None);
        let as_browser = authority.removed_with(&first.access_token, &at(PLACE));
        assert_eq!(as_browser, None);
    }
    // An unknown result is none. A restart now brings it back.
    player.maintain().unwrap_err();
    assert_eq!(removed(&player), [1]);
    assert_eq!(disk.start(START + 1).unwrap().numbers(), [2, 1]);

    // One that is removed during a save is not in it.
    let (other, id) = (player.clone(), second.controller_id);
    disk.during(move || {
        assert!(other
            .authority
            .lock()
            .unwrap()
            .revoke_controller_immediately(id));
    });
    player.maintain().unwrap();
    // Both stay until somebody has looked whether that save is where a restart looks.
    let anywhere = Directory::new();
    let confirm = || {
        let confirmed = player
            .store
            .confirm_removals(&player.authority, &anywhere.descriptor());
        assert_eq!(confirmed, Ok(true));
    };
    assert_eq!(removed(&player), [2, 1]);
    confirm();
    assert_eq!(removed(&player), [2]);
    confirm();
    assert_eq!(removed(&player), [2], "it is not on the disk yet");
    player.maintain().unwrap();
    confirm();
    assert!(removed(&player).is_empty());
    assert!(disk.start(START + 1).unwrap().numbers().is_empty());
}

/// Both are in one save, so the replaced one is never listed as a removal that waits.
#[test]
fn a_replaced_browser_is_no_open_removal() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let first = player.enter(&player.code(Permission::Read), 1, None);
    let id = Some(first.unwrap().controller_id);
    player.enter(&player.code(Permission::Read), 1, id).unwrap();
    let authority = player.authority.lock().unwrap();
    assert!(authority.removed_controllers().is_empty());
}

/// One guest that only guesses leaves the tries of everybody else alone.
#[test]
fn one_address_has_few_tries_of_its_own() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let code = player.code(Permission::Control);
    let from = |last: u8| Typist::Network(Some([192, 168, 1, last].into()));
    let full = RedeemError::from(PairingError::Capacity);
    let wrong = |typist| player.enter_as(typist, "2222-2222", 1, None).unwrap_err();
    for _ in 0..CODE_TRIES_PER_ADDRESS {
        assert_eq!(wrong(from(66)), NOT_VALID);
    }
    // The same guest by another way of writing his address.
    let mapped = std::net::Ipv4Addr::new(192, 168, 1, 66).to_ipv6_mapped();
    for _ in 0..200 {
        assert_eq!(wrong(from(66)), full);
        assert_eq!(wrong(Typist::Network(Some(mapped.into()))), full);
    }
    // Not even the right code, and it is not used up by that.
    let refused = player.enter_as(from(66), &code, 1, None).unwrap_err();
    assert_eq!(refused, full);
    player.enter_as(from(7), &code, 1, None).unwrap();
    // Many addresses together still have the limit of all.
    let code = player.code(Permission::Control);
    let tried = CODE_TRIES_PER_ADDRESS + 1;
    for last in 0..CODE_TRIES_PER_SECOND - tried {
        assert_eq!(wrong(from(100 + last as u8)), NOT_VALID);
    }
    assert_eq!(player.enter_as(from(8), &code, 1, None).unwrap_err(), full);
    player.advance(1);
    player.enter_as(from(66), &code, 1, None).unwrap();
}

/// A save has counted the removals, and still runs. Meanwhile somebody else wants to confirm
/// an earlier save. That has to wait, or the count would be wrong.
#[test]
fn removals_are_never_confirmed_while_a_save_runs() {
    for second_is_a_removal in [true, false] {
        let disk = Fake::default();
        let player = disk.start(START).unwrap();
        let (first, _) = player.pair(Permission::Read);
        let (second, _) = player.pair(Permission::Read);
        let anywhere = Arc::new(Directory::new());
        let removed = || {
            let authority = player.authority.lock().unwrap();
            let list = authority.removed_controllers();
            list.iter().map(|entry| entry.number).collect::<Vec<_>>()
        };
        player.revoke(first.id).saved.unwrap();
        assert_eq!(removed(), [1]);

        let (sender, begun) = std::sync::mpsc::channel();
        let (other, place) = (player.clone(), Arc::clone(&anywhere));
        disk.during(move || {
            let confirm = std::thread::spawn(move || {
                let directory = place.descriptor();
                other.store.confirm_removals(&other.authority, &directory)
            });
            // Long enough for it to get through, if anything let it.
            std::thread::sleep(Duration::from_millis(50));
            sender.send(confirm).unwrap();
        });
        if second_is_a_removal {
            player.revoke(second.id).saved.unwrap();
        } else {
            player.pair(Permission::Read);
        }
        assert_eq!(begun.recv().unwrap().join().unwrap(), Ok(true));
        assert!(removed().is_empty(), "both were in the last save");
        // Another one is not, and is never taken for one that is.
        let (third, _) = player.pair(Permission::Read);
        disk.plan(&[Outcome::Old(Cause::NoSpace)]);
        assert!(player.revoke(third.id).saved.is_err());
        let store = &player.store;
        let confirmed = store.confirm_removals(&player.authority, &anywhere.descriptor());
        assert_eq!(confirmed, Ok(true));
        assert_eq!(removed().len(), 1);
    }
}

/// However the service ended: whoever was removed stays out of the next one in this process,
/// although the disk still has him.
#[test]
fn a_new_start_in_the_same_process_leaves_out_whom_it_removed() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let removals = Arc::clone(&player.authority.lock().unwrap().removals);
    let (grant, gone) = player.pair(Permission::Setup);
    let (_, stays) = player.pair(Permission::Read);
    // Nobody knows whether this one is on the disk. It never got its token.
    disk.plan(&[Outcome::Unknown(true), Outcome::Old(Cause::NoSpace)]);
    let lost = player.issue(Permission::Setup);
    player.redeem(&lost, 1).unwrap_err();
    disk.plan(&[Outcome::Old(Cause::NoSpace)]);
    assert!(player.revoke(grant.id).saved.is_err());
    assert_eq!(disk.count(), 3);

    let again = disk.start_after(START + 1, Arc::clone(&removals)).unwrap();
    assert!(!again.accepts(&gone.access_token) && again.accepts(&stays.access_token));
    assert_eq!(again.numbers(), [2]);
    assert_eq!(disk.count(), 1, "its first save takes them out");
    let much_later = disk.start(START + 2).unwrap();
    assert_eq!(much_later.numbers(), [2]);
    // Only the end of the whole process forgets them.
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let (grant, gone) = player.pair(Permission::Setup);
    disk.plan(&[Outcome::Old(Cause::NoSpace)]);
    assert!(player.revoke(grant.id).saved.is_err());
    assert!(disk.start(START + 1).unwrap().accepts(&gone.access_token));
}

/// Nobody is kept in memory for longer than a start could still find him on the disk.
#[test]
fn a_removal_is_forgotten_once_its_save_is_where_a_start_looks() {
    let disk = Fake::default();
    let player = disk.start(START).unwrap();
    let anywhere = Directory::new();
    let kept = || player.authority.lock().unwrap().removals.all().len();
    let confirm = || {
        let store = &player.store;
        let confirmed = store.confirm_removals(&player.authority, &anywhere.descriptor());
        assert_eq!(confirmed, Ok(true));
    };
    // Browsers that pair again, which nobody ever lists as removed.
    let mut last = None;
    for _ in 0..100 {
        let receipt = player.enter(&player.code(Permission::Read), 1, last);
        last = Some(receipt.unwrap().controller_id);
        player.advance(1);
    }
    assert_eq!(kept(), 99);
    confirm();
    assert_eq!(kept(), 0);

    // One that is not saved stays, also beside others that are.
    let (first, gone) = player.pair(Permission::Setup);
    let (second, _) = player.pair(Permission::Read);
    disk.plan(&[Outcome::Old(Cause::NoSpace)]);
    assert!(player.revoke(first.id).saved.is_err());
    confirm();
    assert_eq!(kept(), 1);
    let removals = Arc::clone(&player.authority.lock().unwrap().removals);
    let again = disk
        .start_after(START + 200, Arc::clone(&removals))
        .unwrap();
    assert!(!again.accepts(&gone.access_token));
    // Its first save is without him. Only the look at the place was missing.
    assert_eq!(removals.all().len(), 1);
    let confirmed = again
        .store
        .confirm_removals(&again.authority, &anywhere.descriptor());
    assert_eq!(confirmed, Ok(true));
    assert!(removals.all().is_empty());
    again.revoke(second.id).saved.unwrap();
    assert_eq!(
        removals.all().len(),
        1,
        "saved, but nobody has looked where"
    );

    // Nobody knows whether this one is on the disk. The next complete save tells.
    disk.plan(&[Outcome::Unknown(true), Outcome::Old(Cause::NoSpace)]);
    let lost = again.issue(Permission::Setup);
    again.redeem(&lost, 1).unwrap_err();
    let confirmed = again
        .store
        .confirm_removals(&again.authority, &anywhere.descriptor());
    assert_eq!(confirmed, Ok(true));
    assert_eq!(removals.all().len(), 1, "the lost one");
}
