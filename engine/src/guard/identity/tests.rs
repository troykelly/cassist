// SPDX-License-Identifier: Apache-2.0
use super::super::{protocol::current_user, Scratch};
use super::*;
use crate::lan_service::{LocalService, RevocationSave};
use fault::Fault;
use nix::{libc, unistd::mkfifo};
use std::{
    fs::{self, Permissions},
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    sync::Barrier,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use x509_parser::x509::X509Version;

mod restoring;

/// Makes one chosen system call of this thread fail, or be the last one.
pub(super) mod fault {
    use super::super::Step;
    use nix::errno::Errno;
    use std::cell::RefCell;

    #[derive(Clone, Copy, Debug)]
    pub(in super::super) enum Fault {
        /// The call has no effect and fails.
        Fail(Errno),
        /// The call takes effect, but reports a failure.
        FailAfter(Errno),
        /// A signal arrives first.
        Interrupt,
        /// The process ends just before the call: nothing later has an effect.
        DieBefore,
        /// The process ends just after the call.
        DieAfter,
    }

    #[derive(Default)]
    struct State {
        plan: Option<(usize, Fault)>,
        dead: bool,
        trace: Vec<Step>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::default();
    }

    pub(in super::super) fn start(plan: Option<(usize, Fault)>) {
        STATE.set(State {
            plan,
            ..State::default()
        });
    }

    /// Ends the fault, and returns every call tried since `start`.
    pub(in super::super) fn finish() -> Vec<Step> {
        STATE.take().trace
    }

    pub(in super::super) fn run<T>(
        step: Step,
        call: &mut impl FnMut() -> nix::Result<T>,
    ) -> nix::Result<T> {
        let fault = STATE.with_borrow_mut(|state| {
            let index = state.trace.len();
            state.trace.push(step);
            if state.dead {
                return Some(Fault::DieBefore);
            }
            let fault = state.plan.filter(|(at, _)| *at == index);
            let fault = fault.map(|(_, fault)| fault);
            state.dead = matches!(fault, Some(Fault::DieBefore | Fault::DieAfter));
            fault
        });
        match fault {
            None => call(),
            Some(Fault::Fail(error)) => Err(error),
            Some(Fault::Interrupt) => Err(Errno::EINTR),
            Some(Fault::DieBefore) => Err(Errno::EIO),
            Some(Fault::FailAfter(error)) => {
                let _ = call();
                Err(error)
            }
            Some(Fault::DieAfter) => {
                let _ = call();
                Err(Errno::EIO)
            }
        }
    }
}

const ADDRESS: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
/// 1 July 2026.
const NOW: i64 = 1_782_864_000;

/// Tests run side by side in one process. A program that another one of them is just
/// starting has a copy of every open file for a moment, and so of the lock of a
/// folder that was closed already. The player waits for that too, in `Lan::claim`,
/// but like here only before it begins to open the folder.
fn open_when_free(
    state: &Path,
    owner: u32,
    access: Access,
    begin: impl Fn() -> bool,
) -> Result<Unsettled, Error> {
    let end = std::time::Instant::now() + Duration::from_secs(1);
    let begun = std::cell::Cell::new(false);
    let begin = || {
        begun.set(true);
        begin()
    };
    loop {
        match Folder::open(state, owner, access, begin) {
            Err(Error::InUse) if !begun.get() && std::time::Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(2));
            }
            opened => return opened,
        }
    }
}

/// A synthetic state directory.
struct Synthetic {
    root: Scratch,
}

impl Synthetic {
    fn new() -> Self {
        Self::below(Scratch::new())
    }

    /// For tests that save hundreds of times. On a disk, that would hold up other
    /// tests, some of which have real time limits for a save.
    fn in_memory() -> Self {
        Self::below(Scratch::in_memory())
    }

    fn below(root: Scratch) -> Self {
        let state = Self { root };
        fs::create_dir(state.path("")).unwrap();
        state.mode("", 0o700);
        state
    }

    /// Already holds a key and certificate, and an empty pairing folder.
    fn seeded() -> Self {
        let state = Self::new();
        state.start(NOW).unwrap();
        state
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.0.join("state").join(name)
    }

    fn mode(&self, name: &str, mode: u32) {
        fs::set_permissions(self.path(name), Permissions::from_mode(mode)).unwrap();
    }

    fn open(&self) -> Result<Folder, Error> {
        open_when_free(
            &self.path(""),
            current_user().unwrap(),
            Access::Open,
            || true,
        )?
        .settle()
    }

    /// What a player does at its start, in the same order as `Lan::claim`.
    fn start_at(&self, address: IpAddr, now: i64) -> Result<Identity, Error> {
        self.start_with(address, now, now >= EARLIEST_CLOCK)
    }

    /// `is_sure` if the clock is believed.
    fn start_with(&self, address: IpAddr, now: i64, is_sure: bool) -> Result<Identity, Error> {
        let folder = self.open()?;
        let identity = folder.load(address, now.try_into().unwrap(), is_sure)?;
        folder.pairings()?;
        Ok(identity)
    }

    fn start(&self, now: i64) -> Result<Identity, Error> {
        self.start_at(ADDRESS, now)
    }

    fn key(&self) -> Option<Vec<u8>> {
        fs::read(self.path("identity/key.der")).ok()
    }

    fn certificate(&self) -> Vec<u8> {
        fs::read(self.path("identity/certificate.der")).unwrap()
    }

    /// As the pairing store leaves it, readable or not.
    fn pair(&self) {
        fs::write(self.path("pairings/controllers.json"), "synthetic").unwrap();
    }

    fn fails(&self, error: Error) {
        assert_eq!(self.start(NOW).unwrap_err(), error);
    }
}

fn validity(leaf: &[u8]) -> (i64, i64) {
    let (_, certificate) = parse_x509_certificate(leaf).unwrap();
    let validity = certificate.validity();
    (
        validity.not_before.timestamp(),
        validity.not_after.timestamp(),
    )
}

#[test]
fn makes_one_private_key_and_certificate_and_keeps_them() {
    let state = Synthetic::new();
    let first = state.start(NOW).unwrap();
    assert_eq!(first.not_renewed, None);
    assert!(first.created);
    assert_eq!(validity(&first.leaf), (NOW - BACKDATED, NOW + LIFETIME));
    for (name, mode) in [
        ("identity", 0o700),
        ("pairings", 0o700),
        ("identity/key.der", 0o600),
        ("identity/certificate.der", 0o600),
    ] {
        let found = fs::symlink_metadata(state.path(name)).unwrap();
        assert_eq!(found.mode() & 0o7777, mode, "{name}");
    }
    assert_eq!(fs::read_dir(state.path("identity")).unwrap().count(), 2);
    assert_eq!(state.key().unwrap(), first.key().secret_der());
    assert_eq!(state.certificate(), first.leaf.to_vec());

    state.pair();
    let second = state.start(NOW + DAY).unwrap();
    assert!(!second.created);
    assert_eq!(second.leaf, first.leaf);
    assert_eq!(second.key(), first.key());
}

#[test]
fn a_new_key_is_reported_again_if_its_first_start_failed() {
    let steps = steps();
    let written = steps.iter().rposition(|&s| s == Step::WriteTemporary);
    let state = Synthetic::new();
    // The key is there, but the disk is full for the certificate.
    fault::start(Some((written.unwrap(), Fault::Fail(Errno::ENOSPC))));
    let failed = state.start(NOW);
    fault::finish();
    assert_eq!(failed.unwrap_err(), Error::NoSpace);
    let key = state.key().unwrap();
    let second = state.start(NOW).unwrap();
    assert!(second.created);
    assert_eq!(second.key().secret_der(), key);
    assert!(!state.start(NOW).unwrap().created);

    // Pairings show that the key was in use.
    state.pair();
    fs::remove_file(state.path("identity/certificate.der")).unwrap();
    assert!(!state.start(NOW).unwrap().created);
}

#[test]
fn every_player_makes_its_own_key() {
    let [first, second] = [(); 2].map(|()| Synthetic::new().start(NOW).unwrap());
    assert_ne!(first.key(), second.key());
}

#[test]
fn a_missing_key_is_never_replaced_if_there_was_one() {
    // Anything the pairing store may have left counts, also a temporary file.
    for left in ["controllers.json", "controllers.json.tmp", "unknown"] {
        let state = Synthetic::seeded();
        fs::write(state.path("pairings").join(left), "").unwrap();
        fs::remove_dir_all(state.path("identity")).unwrap();
        for _ in 0..2 {
            state.fails(Error::KeyMissing);
            assert_eq!(state.key(), None);
        }
    }
    let state = Synthetic::seeded();
    fs::remove_file(state.path("identity/key.der")).unwrap();
    state.fails(Error::KeyMissing);
    assert_eq!(state.key(), None);
}

#[test]
fn a_pairing_folder_that_cannot_be_checked_leads_to_no_key() {
    let state = Synthetic::seeded();
    fs::remove_dir_all(state.path("identity")).unwrap();
    state.mode("pairings", 0o750);
    state.fails(Error::UnsafeDirectory);
    assert_eq!(state.key(), None);
}

#[test]
fn a_damaged_key_is_never_replaced() {
    let good = Synthetic::seeded().key().unwrap();
    let mut damaged = vec![Vec::new(), vec![0; good.len()], vec![0; MAX_FILE + 9]];
    damaged.push(good[..good.len() - 1].to_vec());
    damaged.push([&good[..], &[0]].concat());
    // The private and the public half no longer belong together.
    for at in [40, good.len() - 1] {
        let mut key = good.clone();
        key[at] ^= 1;
        damaged.push(key);
    }
    for key in damaged {
        let state = Synthetic::seeded();
        fs::write(state.path("identity/key.der"), &key).unwrap();
        state.fails(Error::KeyDamaged);
        assert_eq!(state.key().unwrap(), key);
    }
}

#[test]
fn renews_the_certificate_from_the_same_key() {
    let state = Synthetic::seeded();
    let first = state.start(NOW).unwrap();
    let last = NOW + LIFETIME - RENEW_BEFORE;
    assert_eq!(state.start(last).unwrap().leaf, first.leaf);
    // Shortly before the end, after it, and once the clock was corrected.
    let mut earlier = first.leaf.clone();
    for now in [last + 1, NOW + 2 * LIFETIME] {
        let renewed = state.start(now).unwrap();
        assert_ne!(renewed.leaf, earlier);
        assert_eq!(renewed.key(), first.key());
        assert_eq!(validity(&renewed.leaf), (now - BACKDATED, now + LIFETIME));
        assert_eq!(state.certificate(), renewed.leaf.to_vec());
        earlier = renewed.leaf;
    }
}

/// Home Assistant and the app check the dates by their own clocks, and Home Assistant
/// stops for good if they do not fit. Installed versions keep doing that.
#[test]
fn the_certificate_suits_devices_whose_clock_is_wrong() {
    const { assert!(BACKDATED >= DAY && RENEW_BEFORE >= 100 * DAY) };
    const { assert!(BACKDATED + LIFETIME <= LONGEST) };
    let made = (NOW - BACKDATED, NOW + LIFETIME);
    let days = |days: i64| u64::try_from(NOW + days * DAY).unwrap();
    assert!(!Folder::is_due(made, days(0)) && !Folder::is_due(made, days(600)));
    assert!(Folder::is_due(made, days(601)) && Folder::is_due(made, days(9000)));
    // Made while the clock was ahead, or before it was ever set.
    assert!(Folder::is_due(made, days(-8)));
    assert!(Folder::is_due((EARLIEST_CLOCK, PROVISIONAL), days(0)));
    // An early player made some for ten years.
    assert!(Folder::is_due((NOW - DAY, NOW + 3650 * DAY), days(0)));
    // A clock that was never set decides nothing.
    assert!(!Folder::is_due(made, 5));
}

/// Also in a running service. Browsers have accepted that one, and are not asked again.
#[test]
fn a_renewal_takes_the_certificate_before_the_wrong_clock_again() {
    let time = |now: i64| u64::try_from(now).unwrap();
    // Years after the program was built: before that, no clock renews anything.
    let start = EARLIEST_CLOCK + 3 * LIFETIME;
    // Far behind, and far ahead.
    for wrong in [start - 2 * LIFETIME, start + 3 * LIFETIME] {
        let state = Synthetic::new();
        let good = state.start(start).unwrap().leaf.to_vec();
        let folder = state.open().unwrap();
        let between = folder.renew(ADDRESS, time(wrong)).unwrap();
        assert_ne!(between, good);
        assert_eq!(folder.renew(ADDRESS, time(start + DAY)).unwrap(), good);
        assert_eq!(state.certificate(), good);
        // Once it ends soon itself, there is a new one.
        let later = start + LIFETIME - DAY;
        let new = folder.renew(ADDRESS, time(later)).unwrap();
        assert_ne!(new, good);
        assert_ne!(new, between);
        assert_eq!(state.certificate(), new);
    }
}

/// The clock is behind by years, but after the build. Then it jumps to the right time.
#[test]
fn a_good_certificate_survives_a_clock_that_was_far_behind() {
    let state = Synthetic::new();
    let right = NOW + 3 * LIFETIME;
    let time = |now: i64| u64::try_from(now).unwrap();
    let good = state.start(right).unwrap();
    // Replaced only by the running service.
    assert_eq!(state.start(NOW).unwrap().leaf, good.leaf);
    let made = state.open().unwrap().renew(ADDRESS, time(NOW)).unwrap();
    assert_eq!(state.start(NOW + DAY).unwrap().leaf.to_vec(), made);
    for _ in 0..2 {
        assert_eq!(state.start(right + DAY).unwrap().leaf, good.leaf);
    }
    // Once both have ended, there is a new one.
    let later = right + 2 * LIFETIME;
    let new = state.start(later).unwrap();
    assert_eq!(validity(&new.leaf), (later - BACKDATED, later + LIFETIME));
    // With a full disk, it is used all the same. A damaged one does no harm.
    let prepared = || {
        let state = Synthetic::new();
        let good = state.start(right).unwrap().leaf;
        state.open().unwrap().renew(ADDRESS, time(NOW)).unwrap();
        (state, good)
    };
    let (state, _) = prepared();
    let folder = state.open().unwrap();
    fault::start(None);
    folder.load(ADDRESS, time(right), true).unwrap();
    let steps = fault::finish();
    let write = steps.iter().position(|step| *step == Step::WriteTemporary);
    let (state, good) = prepared();
    let folder = state.open().unwrap();
    fault::start(Some((write.unwrap(), Fault::Fail(Errno::ENOSPC))));
    let found = folder.load(ADDRESS, time(right), true);
    fault::finish();
    let found = found.unwrap();
    assert_eq!(
        (found.leaf, found.not_renewed),
        (good, Some(Error::NoSpace))
    );
    let (state, good) = prepared();
    state.mode("identity/certificate.old", 0o644);
    let new = state.start(right).unwrap().leaf;
    assert_ne!(new, good);
    assert_eq!(validity(&new), (right - BACKDATED, right + LIFETIME));
    // One of another key or for another address is never taken.
    let state = Synthetic::seeded();
    fs::write(state.path("identity/certificate.old"), &good).unwrap();
    state.mode("identity/certificate.old", 0o600);
    assert_ne!(state.start(right).unwrap().leaf, good);
}

#[test]
fn replaces_the_long_certificate_of_an_older_player() {
    let state = Synthetic::seeded();
    let key = Key::parse(Zeroizing::new(state.key().unwrap())).unwrap();
    let time = |at| ASN1Time::from_timestamp(at).unwrap().to_datetime();
    let mut params = CertificateParams::new([ADDRESS.to_string()]).unwrap();
    params.not_before = time(NOW - DAY);
    params.not_after = time(NOW + 3650 * DAY);
    let old = params.self_signed(&key).unwrap().der().to_vec();
    fs::write(state.path("identity/certificate.der"), &old).unwrap();
    let started = state.start(NOW).unwrap();
    assert_eq!(validity(&started.leaf), (NOW - BACKDATED, NOW + LIFETIME));
    assert_eq!(started.key().secret_der(), state.key().unwrap());
    assert!(!started.created);
}

#[test]
fn replaces_a_certificate_that_does_not_fit() {
    let foreign = Synthetic::seeded().certificate();
    let state = Synthetic::seeded();
    let mut forged = state.certificate();
    *forged.last_mut().unwrap() ^= 1;
    for der in [vec![], foreign, forged, vec![0x30; MAX_FILE + 9]] {
        let key = state.key();
        fs::write(state.path("identity/certificate.der"), &der).unwrap();
        let identity = state.start(NOW).unwrap();
        assert_ne!(identity.leaf.to_vec(), der);
        assert_eq!(state.key(), key);
    }
    fs::remove_file(state.path("identity/certificate.der")).unwrap();
    state.start(NOW).unwrap();
}

#[test]
fn the_certificate_names_only_the_address() {
    let state = Synthetic::seeded();
    let key = state.key();
    let addresses =
        ["192.168.1.20", "192.168.1.21", "fd00::1"].map(|ip| ip.parse::<IpAddr>().unwrap());
    for address in addresses {
        let identity = state.start_at(address, NOW).unwrap();
        let end = webpki::EndEntityCert::try_from(&identity.leaf).unwrap();
        for other in addresses {
            let named = end.verify_is_valid_for_subject_name(&ServerName::from(other));
            assert_eq!(named.is_ok(), other == address);
        }
        assert_eq!(state.key(), key);
    }
}

#[test]
fn the_certificate_only_serves_tls_and_is_no_authority() {
    let state = Synthetic::seeded();
    let mut serials = Vec::new();
    for _ in 0..2 {
        let leaf = state.start(NOW).unwrap().leaf;
        let (_, certificate) = parse_x509_certificate(&leaf).unwrap();
        assert_eq!(certificate.version(), X509Version::V3);
        assert_eq!(validity(&leaf), (NOW - BACKDATED, NOW + LIFETIME));
        // Only the address and the two uses.
        assert_eq!(certificate.extensions().len(), 3);
        let names = certificate.subject_alternative_name().unwrap().unwrap();
        assert_eq!(
            names.value.general_names,
            [GeneralName::IPAddress(&[127, 0, 0, 1])]
        );
        // The first bit: digital signatures.
        assert_eq!(certificate.key_usage().unwrap().unwrap().value.flags, 1);
        let uses = certificate.extended_key_usage().unwrap().unwrap().value;
        assert!(uses.server_auth && !uses.any && !uses.client_auth && uses.other.is_empty());
        assert!(certificate.basic_constraints().unwrap().is_none());
        assert_eq!(certificate.subject().to_string(), "CN=Cassist player");
        let serial = certificate.raw_serial();
        assert_eq!(serial.len(), 16);
        assert!((0x40..0x80).contains(&serial[0]));
        serials.push(serial.to_vec());
        fs::remove_file(state.path("identity/certificate.der")).unwrap();
    }
    assert_ne!(serials[0], serials[1]);
}

/// Devices whose clock is right accept such a certificate: it has begun, and not ended.
#[test]
fn a_first_start_with_a_clock_that_was_never_set_makes_a_certificate_of_the_build_date() {
    for now in [0, 5, EARLIEST_CLOCK - 1] {
        let state = Synthetic::new();
        let first = state.start(now).unwrap();
        assert!(first.created);
        assert_eq!(validity(&first.leaf), (EARLIEST_CLOCK, PROVISIONAL));
        state.pair();
        // The same at the next start with such a clock.
        assert_eq!(state.start(now).unwrap().leaf, first.leaf);
        // Once the clock is right, there is a normal one, for the same key.
        let right = state.start(NOW).unwrap();
        assert_eq!(validity(&right.leaf), (NOW - BACKDATED, NOW + LIFETIME));
        assert_eq!(right.key(), first.key());
        assert!(!right.created);
    }
    let far = Synthetic::new()
        .open()
        .unwrap()
        .load(ADDRESS, u64::MAX, true);
    assert_eq!(far.unwrap_err(), Error::Clock);
}

/// At a start nobody knows yet whether the clock is right. Paired devices look at the key, so
/// any certificate will do until then, also one that seems to have ended.
#[test]
fn a_clock_that_is_not_believed_replaces_no_certificate() {
    let state = Synthetic::new();
    let first = state.start(NOW).unwrap();
    let old = NOW - 2 * LIFETIME;
    for now in [0, old, NOW, NOW + LIFETIME - DAY, NOW + 9 * LIFETIME] {
        let kept = state.start_with(ADDRESS, now, false).unwrap();
        assert_eq!(kept.leaf, first.leaf, "{now}");
    }
    // The same for those of all addresses.
    let folder = state.open().unwrap();
    let address = Wanted {
        address: "192.168.1.20".parse().unwrap(),
        is_stable: true,
    };
    let all = |now: i64, is_sure| {
        let now = (u64::try_from(now).unwrap(), is_sure);
        let wanted = std::slice::from_ref(&address);
        let made = folder.certify_all(wanted, &Vec::new(), When::Start, now);
        made.unwrap().0
    };
    let one = all(NOW, true);
    assert_eq!(all(NOW + 9 * LIFETIME, false), one);
    // Nor is one of an address that is away now thrown away.
    let (made, _) = folder
        .certify_all(
            &[],
            &Vec::new(),
            When::Start,
            (u64::try_from(NOW + 9 * LIFETIME).unwrap(), false),
        )
        .unwrap();
    assert!(made.is_empty());
    assert_eq!(all(NOW, true), one);
    drop(folder);
    // Another address needs another one all the same, and a believed clock renews.
    let other = "192.168.1.20".parse().unwrap();
    assert_ne!(
        state.start_with(other, NOW, false).unwrap().leaf,
        first.leaf
    );
    let state = Synthetic::new();
    let first = state.start(NOW).unwrap();
    assert_ne!(state.start(NOW + LIFETIME - DAY).unwrap().leaf, first.leaf);
}

#[test]
fn a_clock_that_is_behind_leaves_the_certificate_alone() {
    // Also one that would be due by its own dates.
    for made in [NOW, NOW + 3 * LIFETIME] {
        let state = Synthetic::new();
        let first = state.start(made).unwrap();
        for now in [0, EARLIEST_CLOCK - 1, EARLIEST_CLOCK, made - BACKDATED - 1] {
            assert_eq!(state.start(now).unwrap().leaf, first.leaf, "{now}");
        }
        // Another address needs another one all the same.
        let other = state.start_at("192.168.1.20".parse().unwrap(), 5).unwrap();
        assert_ne!(other.leaf, first.leaf);
        assert_eq!(other.key(), first.key());
        assert_eq!(validity(&other.leaf), (EARLIEST_CLOCK, PROVISIONAL));
    }
}

#[test]
fn refuses_folders_that_are_not_private() {
    for name in ["", "identity", "pairings"] {
        for mode in [0o755, 0o750, 0o701, 0o1700, 0o000] {
            let state = Synthetic::seeded();
            state.mode(name, mode);
            // An unfinished restore leaves the outer folder like that.
            let expected = match (name, mode) {
                ("", restore::RESTORING) => Error::RestoreUnfinished,
                _ => Error::UnsafeDirectory,
            };
            state.fails(expected);
            state.mode(name, 0o700);
        }
        let state = Synthetic::seeded();
        let moved = state.root.0.join("moved");
        let path: PathBuf = state.path(name).components().collect();
        fs::rename(&path, &moved).unwrap();
        symlink(&moved, &path).unwrap();
        state.fails(Error::UnsafeDirectory);
        fs::remove_file(&path).unwrap();
        fs::write(&path, "").unwrap();
        state.fails(Error::UnsafeDirectory);
    }
}

#[test]
fn only_the_owner_of_the_state_directory_sets_its_mode() {
    let state = Synthetic::seeded();
    state.mode("", 0o500);
    state.fails(Error::UnsafeDirectory);
}

/// A crash can leave this behind if the umask removes bits of the owner.
#[test]
fn completes_a_folder_that_lacks_bits_of_its_owner() {
    for name in ["identity", "pairings"] {
        for mode in [0o600, 0o500, 0o400] {
            let state = Synthetic::new();
            fs::create_dir(state.path(name)).unwrap();
            state.mode(name, mode);
            state.start(NOW).unwrap();
            let found = fs::symlink_metadata(state.path(name)).unwrap();
            assert_eq!(found.mode() & 0o7777, 0o700, "{name} {mode:o}");
        }
    }
    // Not once it holds something.
    for name in ["identity", "pairings"] {
        let state = Synthetic::seeded();
        state.pair();
        state.mode(name, 0o600);
        state.fails(Error::UnsafeDirectory);
        let found = fs::symlink_metadata(state.path(name)).unwrap();
        assert_eq!(found.mode() & 0o7777, 0o600, "{name}");
        state.mode(name, 0o700); // Or it could not be removed.
    }
}

/// This user is also the user of the helper programs.
#[test]
fn a_closed_state_directory_works_only_from_inside() {
    let state = Synthetic::new();
    let user = current_user().unwrap();
    let open = |begin: bool| {
        open_when_free(&state.path(""), user, Access::Closed, || begin).and_then(Unsettled::settle)
    };
    let mode = || fs::metadata(state.path("")).unwrap().mode() & 0o7777;
    // Too late, so nothing is touched.
    assert_eq!(open(false).map(drop).unwrap_err(), Error::InUse);
    assert_eq!((mode(), state.key()), (0o700, None));

    let folder = open(true).unwrap();
    assert_eq!(mode(), 0o400);
    let made = folder.load(ADDRESS, NOW.try_into().unwrap(), true).unwrap();
    assert!(made.created);
    for path in ["identity", "identity/key.der", "pairings"] {
        let refused = fs::metadata(state.path(path)).unwrap_err();
        assert_eq!(refused.raw_os_error(), Some(libc::EACCES), "{path}");
    }
    let same = |found: &OwnedFd| {
        let (held, found) = (fstat(&folder.pairings).unwrap(), fstat(found).unwrap());
        (held.st_dev, held.st_ino) == (found.st_dev, found.st_ino)
    };
    assert!(same(&folder.find_pairings().unwrap()));
    // A second player neither gets in nor opens it for others.
    assert_eq!(open(true).map(drop).unwrap_err(), Error::InUse);
    assert_eq!(mode(), 0o400);

    // The owner replaced something after all.
    state.mode("", 0o700);
    assert!(same(&folder.find_pairings().unwrap()));
    fs::rename(state.path("pairings"), state.path("old")).unwrap();
    assert!(folder.find_pairings().is_err());
    fs::create_dir(state.path("pairings")).unwrap();
    assert!(!same(&folder.find_pairings().unwrap()));
    fs::remove_dir(state.path("pairings")).unwrap();
    fs::rename(state.path("old"), state.path("pairings")).unwrap();
    state.mode("", 0o400);

    drop(folder);
    // As after a crash: it stays closed, and the next player gets in.
    assert_eq!(mode(), 0o400);
    let folder = open(true).unwrap();
    let kept = folder.load(ADDRESS, NOW.try_into().unwrap(), true).unwrap();
    assert_eq!(kept.key(), made.key());
    // An error on the way also leaves it closed.
    drop(folder);
    state.mode("", 0o700);
    state.mode("pairings", 0o755);
    assert_eq!(open(true).map(drop).unwrap_err(), Error::UnsafeDirectory);
    assert_eq!(mode(), 0o400);
}

/// A program that is inside already shows the way through `/proc`.
#[test]
fn a_program_inside_the_folder_is_noticed() {
    let state = Synthetic::seeded();
    let user = current_user().unwrap();
    let open = || {
        let folder = open_when_free(&state.path(""), user, Access::Closed, || true);
        folder.and_then(Unsettled::settle).map(drop)
    };
    let inside = |inside: &mut std::process::Command| {
        state.mode("", 0o700);
        let mut inside = inside.arg("60").spawn().unwrap();
        assert_eq!(open().unwrap_err(), Error::Entered);
        inside.kill().unwrap();
        inside.wait().unwrap();
        assert_eq!(open(), Ok(()));
    };
    let sleep = || std::process::Command::new("/bin/sleep");
    inside(sleep().current_dir(state.path("identity")));
    let key = File::open(state.path("identity/key.der"));
    state.mode("", 0o700);
    let key = key.or_else(|_| File::open(state.path("identity/key.der")));
    inside(sleep().stdin(key.unwrap()));
    // One thread of a program: where it works, and what it alone has open.
    let place = r#"
import ctypes, os, sys, threading, time
def enter():
    ctypes.CDLL(None).unshare(0x600)
    if sys.argv[2] == "work":
        os.chdir(sys.argv[1])
    else:
        os.open(sys.argv[1], os.O_RDONLY)
    print(flush=True)
    time.sleep(60)
threading.Thread(target=enter, daemon=True).start()
time.sleep(60)
"#;
    for way in ["work", "open"] {
        state.mode("", 0o700);
        let mut thread = std::process::Command::new("/usr/bin/python3")
            .args(["-ISB", "-c", place])
            .arg(state.path("pairings"))
            .arg(way)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = [0];
        std::io::Read::read_exact(thread.stdout.as_mut().unwrap(), &mut ready).unwrap();
        assert_eq!(open().unwrap_err(), Error::Entered);
        thread.kill().unwrap();
        thread.wait().unwrap();
    }
    // In folders that are gone, but still lead back.
    state.mode("", 0o700);
    let gone = state.path("identity/gone");
    fs::create_dir_all(gone.join("deeper")).unwrap();
    let mut removed = sleep()
        .current_dir(gone.join("deeper"))
        .arg("60")
        .spawn()
        .unwrap();
    fs::remove_dir_all(&gone).unwrap();
    assert_eq!(open().unwrap_err(), Error::Entered);
    removed.kill().unwrap();
    removed.wait().unwrap();
    assert_eq!(open(), Ok(()));
    // In the folder itself, it gets no further.
    state.mode("", 0o700);
    let mut outside = sleep()
        .current_dir(state.path(""))
        .arg("60")
        .spawn()
        .unwrap();
    assert_eq!(open(), Ok(()));
    outside.kill().unwrap();
    outside.wait().unwrap();
}

/// What `cp -a` makes of a closed folder: the same mode, and nothing in it.
#[test]
fn an_empty_copy_of_a_closed_folder_gets_no_new_key() {
    let state = Synthetic::new();
    let user = current_user().unwrap();
    state.mode("", 0o400);
    for access in [Access::Closed, Access::Open] {
        let opened = open_when_free(&state.path(""), user, access, || true);
        assert_eq!(opened.map(drop).unwrap_err(), Error::KeyMissing);
        state.mode("", 0o700);
        assert_eq!(fs::read_dir(state.path("")).unwrap().count(), 0);
        state.mode("", 0o400);
    }
}

/// A run that cannot use the folder has helpers all the same.
#[test]
fn a_folder_that_is_not_used_is_shut_and_locked() {
    let state = Synthetic::seeded();
    let user = current_user().unwrap();
    let path = state.path("");
    let mode = || fs::metadata(&path).unwrap().mode() & 0o7777;
    assert_eq!(mode(), 0o700);
    let (lifeline, shut) = keep_shut(&path, drop);
    assert!(lifeline.is_some() && shut);
    assert_eq!(mode(), 0o400);
    let open = || open_when_free(&path, user, Access::Closed, || true);
    assert_eq!(open().map(drop).unwrap_err(), Error::InUse);
    // The lock is shared, and each one that has it keeps the next player out.
    let (another, _) = keep_shut(&path, drop);
    drop(lifeline);
    assert_eq!(open().map(drop).unwrap_err(), Error::InUse);
    assert!(another.is_some());
    drop(another);
    let folder = open().and_then(Unsettled::settle).unwrap();
    // Also beside a player that uses the folder.
    let (beside, _) = keep_shut(&path, drop);
    assert!(beside.is_some() && folder.is_untouched());
    // Open for a moment, and closed again before anybody looked. Older kernels count
    // the time of a change in steps of up to 10 ms.
    std::thread::sleep(Duration::from_millis(20));
    state.mode("", 0o700);
    state.mode("", 0o400);
    assert!(!folder.is_untouched());

    // A new one is not shut, or it would look like an empty copy.
    let state = Synthetic::new();
    let (lifeline, shut) = keep_shut(&state.path(""), drop);
    assert!(lifeline.is_some() && shut);
    let mode = fs::metadata(state.path("")).unwrap().mode() & 0o7777;
    assert_eq!(mode, 0o700);
}

/// Another player hangs while it opens the folder.
#[test]
fn a_lock_that_is_free_later_is_still_taken() {
    let state = Synthetic::seeded();
    let opening = File::open(state.path("")).unwrap();
    opening.lock().unwrap();
    let (late, comes) = std::sync::mpsc::channel();
    let (lifeline, shut) = keep_shut(&state.path(""), move |lifeline| {
        late.send(lifeline).unwrap();
    });
    assert!(lifeline.is_none() && shut);
    assert!(comes.try_recv().is_err());
    drop(opening);
    let lifeline = comes.recv_timeout(Duration::from_secs(20)).unwrap();
    let user = current_user().unwrap();
    let open = || open_when_free(&state.path(""), user, Access::Closed, || true).map(drop);
    assert_eq!(open().unwrap_err(), Error::InUse);
    drop(lifeline);
    assert_eq!(open(), Ok(()));
}

/// The folder cannot be used with these modes, but its owner gets in.
#[test]
fn a_folder_with_a_key_is_shut_whatever_its_mode_is() {
    let user = current_user().unwrap();
    for mode in [0o755, 0o750, 0o711, 0o500, 0o300, 0o100, 0o700] {
        let state = Synthetic::seeded();
        state.mode("", mode);
        if mode != 0o700 {
            let opened = open_when_free(&state.path(""), user, Access::Closed, || true);
            assert_eq!(opened.map(drop).unwrap_err(), Error::UnsafeDirectory);
        }
        assert!(keep_shut(&state.path(""), drop).1);
        let left = fs::metadata(state.path("")).unwrap().mode() & 0o7777;
        assert_eq!(left, 0o400, "{mode:o}");
        // The next start can use it again.
        let opened = open_when_free(&state.path(""), user, Access::Closed, || true);
        opened.and_then(Unsettled::settle).unwrap();
    }
    // A link is not used, but a helper could follow it.
    let state = Synthetic::seeded();
    let link = state.root.0.join("link");
    symlink(state.path(""), &link).unwrap();
    let opened = open_when_free(&link, user, Access::Closed, || true);
    assert_eq!(opened.map(drop).unwrap_err(), Error::UnsafeDirectory);
    assert!(keep_shut(&link, drop).1);
    assert_eq!(fs::metadata(&link).unwrap().mode() & 0o7777, 0o400);
    // Some other folder, named by mistake.
    let other = Synthetic::new();
    fs::create_dir(other.path("identity")).unwrap();
    fs::write(other.path("identity/photo"), "").unwrap();
    other.mode("", 0o755);
    assert!(keep_shut(&other.path(""), drop).1);
    assert_eq!(fs::metadata(other.path("")).unwrap().mode() & 0o7777, 0o755);
}

#[test]
fn tells_mounts_apart() {
    let state = Synthetic::seeded();
    let mount = |path: &Path| mount_of(&File::open(path).unwrap()).unwrap();
    assert_eq!(mount(&state.path("")), mount(&state.path("identity")));
    assert_ne!(mount(&state.path("")), mount(Path::new("/proc")));
}

/// Somebody in such a folder would get out through its parents, unnoticed.
#[test]
fn a_folder_below_the_inner_ones_is_refused() {
    for inner in ["identity", "pairings"] {
        let state = Synthetic::seeded();
        fs::create_dir(state.path(inner).join("extra")).unwrap();
        let user = current_user().unwrap();
        let opened = open_when_free(&state.path(""), user, Access::Closed, || true);
        let settled = opened.and_then(Unsettled::settle);
        assert_eq!(settled.map(drop).unwrap_err(), Error::UnsafeDirectory);
        let mode = fs::metadata(state.path("")).unwrap().mode() & 0o7777;
        assert_eq!(mode, 0o400);
    }
}

#[test]
fn finds_where_an_inner_folder_is_mounted_alone() {
    let found = |line: &str| mounted_alone(line.as_bytes());
    let place =
        |root: &str, place: &str| found(&format!("36 35 98:0 {root} {place} rw - ext4 x rw"));
    assert_eq!(place("/state/identity", "/mnt/a"), Some("mnt/a".into()));
    assert_eq!(place("/s/pairings", "/mnt/a\\040b"), Some("mnt/a b".into()));
    assert_eq!(place("/s/identity/key.der", "/k"), Some("k".into()));
    assert_eq!(place("/", "/identity"), None);
    assert_eq!(place("/state", "/mnt"), None);
    for line in ["", "36", "36 35 98:0 /identity"] {
        assert_eq!(found(line), None);
    }
}

/// Otherwise the next start would miss a key that never was.
#[test]
fn a_new_folder_stays_open_if_nothing_could_be_made_in_it() {
    let state = Synthetic::new();
    let user = current_user().unwrap();
    fault::start(Some((0, Fault::Fail(Errno::ENOSPC))));
    let failed = open_when_free(&state.path(""), user, Access::Closed, || true);
    fault::finish();
    assert_eq!(failed.map(drop).unwrap_err(), Error::NoSpace);
    let mode = fs::metadata(state.path("")).unwrap().mode() & 0o7777;
    assert_eq!(mode, 0o700);
}

#[test]
fn never_makes_the_state_directory() {
    let state = Synthetic::new();
    fs::remove_dir(state.path("")).unwrap();
    state.fails(Error::StateMissing);
    assert!(!state.path("").exists());
}

#[test]
fn refuses_folders_and_files_of_another_user() {
    let state = Synthetic::seeded();
    let other = current_user().unwrap() + 1;
    let folder = open_when_free(&state.path(""), other, Access::Open, || true);
    assert_eq!(folder.map(drop).unwrap_err(), Error::UnsafeDirectory);
    let mut folder = state.open().unwrap();
    folder.owner = other;
    let identity = folder.load(ADDRESS, NOW.try_into().unwrap(), true);
    assert_eq!(identity.unwrap_err(), Error::UnsafeFile);
}

#[test]
fn refuses_files_that_are_not_private() {
    for name in ["identity/key.der", "identity/certificate.der"] {
        for mode in [0o644, 0o640, 0o400, 0o700, 0o000] {
            let state = Synthetic::seeded();
            state.mode(name, mode);
            state.fails(Error::UnsafeFile);
        }
        let state = Synthetic::seeded();
        let (path, moved) = (state.path(name), state.root.0.join("moved"));
        fs::hard_link(&path, &moved).unwrap();
        state.fails(Error::UnsafeFile);
        fs::remove_file(&path).unwrap();
        symlink(&moved, &path).unwrap();
        state.fails(Error::UnsafeFile);
        fs::remove_file(&path).unwrap();
        mkfifo(&path, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
        state.fails(Error::UnsafeFile);
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        state.fails(Error::UnsafeFile);
    }
}

#[test]
fn removes_only_its_own_temporary_file() {
    let state = Synthetic::seeded();
    let path = state.path("identity/new.tmp");
    for mode in [0o600, 0o200, 0o000] {
        fs::write(&path, "half a key").unwrap();
        state.mode("identity/new.tmp", mode);
        state.start(NOW).unwrap();
        assert!(!path.exists());
    }
    let target = state.root.0.join("target");
    fs::write(&target, "keep").unwrap();
    symlink(&target, &path).unwrap();
    state.fails(Error::UnsafeFile);
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    assert!(path.is_symlink());
}

/// The calls of a start that makes everything.
fn steps() -> Vec<Step> {
    let state = Synthetic::new();
    fault::start(None);
    state.start(NOW).unwrap();
    fault::finish()
}

/// One file, durable before anything after it.
const REPLACE: [Step; 7] = [
    Step::StatTemporary,
    Step::CreateTemporary,
    Step::SetTemporaryMode,
    Step::WriteTemporary,
    Step::SyncTemporary,
    Step::Rename,
    Step::SyncDirectory,
];

#[test]
fn everything_is_durable_before_it_is_used() {
    let folders = [Step::MakeFolder, Step::MakeFolder, Step::SyncState];
    let none = [Step::OpenFile];
    let expected = [
        &folders[..],
        &[Step::StatTemporary],
        // Neither a key nor a certificate.
        &none,
        &none,
        &REPLACE,
        &none,
        &REPLACE,
    ];
    assert_eq!(steps(), expected.concat());
}

#[test]
fn what_an_earlier_player_left_is_durable_before_it_is_used() {
    let state = Synthetic::seeded();
    fault::start(None);
    state.start(NOW).unwrap();
    let file = [Step::OpenFile, Step::ReadFile, Step::ReadFile];
    let expected = [
        &[Step::SyncState, Step::StatTemporary][..],
        &file,
        &[Step::SyncDirectory],
        &file,
    ];
    assert_eq!(fault::finish(), expected.concat());
}

#[test]
fn a_crash_at_any_step_leaves_one_key() {
    for at in 0..steps().len() {
        for fault in [Fault::DieBefore, Fault::DieAfter] {
            let state = Synthetic::new();
            fault::start(Some((at, fault)));
            let crashed = state.start(NOW);
            fault::finish();
            assert!(crashed.is_err(), "{at} {fault:?}");
            let left = state.key();
            let started = state.start(NOW).unwrap();
            assert_eq!(started.key().secret_der(), state.key().unwrap());
            if let Some(left) = left {
                assert_eq!(state.key().unwrap(), left, "{at} {fault:?}");
            }
            assert!(!state.path("identity/new.tmp").exists());
        }
    }
}

#[test]
fn a_crash_while_renewing_keeps_the_key_and_the_pairings() {
    let now = NOW + LIFETIME;
    let state = Synthetic::seeded();
    fault::start(None);
    state.start(now).unwrap();
    for at in 0..fault::finish().len() {
        for fault in [Fault::DieBefore, Fault::DieAfter] {
            let state = Synthetic::seeded();
            state.pair();
            let key = state.key();
            fault::start(Some((at, fault)));
            let _ = state.start(now);
            fault::finish();
            assert_eq!(state.key(), key);
            let started = state.start(now).unwrap();
            assert_eq!(started.not_renewed, None);
            assert_eq!(state.key(), key);
        }
    }
}

#[test]
fn a_failure_at_any_step_is_reported_and_can_be_repeated() {
    for at in 0..steps().len() {
        for (fault, expected) in [
            (Fault::Fail(Errno::EIO), Error::Unavailable(Errno::EIO)),
            (Fault::FailAfter(Errno::EIO), Error::Unavailable(Errno::EIO)),
            (Fault::Fail(Errno::ENOSPC), Error::NoSpace),
        ] {
            let state = Synthetic::new();
            fault::start(Some((at, fault)));
            let failed = state.start(NOW);
            fault::finish();
            assert_eq!(failed.unwrap_err(), expected, "{at} {fault:?}");
            let left = state.key();
            state.start(NOW).unwrap();
            assert!(left.is_none() || left == state.key());
        }
        let state = Synthetic::new();
        fault::start(Some((at, Fault::Interrupt)));
        let interrupted = state.start(NOW);
        fault::finish();
        interrupted.unwrap();
    }
}

#[test]
fn a_certificate_that_is_still_valid_is_used_if_the_disk_is_full() {
    let state = Synthetic::seeded();
    let old = state.certificate();
    let now = NOW + LIFETIME - DAY;
    let folder = state.open().unwrap();
    fault::start(None);
    folder.load(ADDRESS, now.try_into().unwrap(), true).unwrap();
    let steps = fault::finish();
    let mut writes = steps.iter().enumerate();
    let is_write = |step: &(usize, &Step)| *step.1 == Step::WriteTemporary;
    let help = writes.by_ref().find(is_write).unwrap().0;
    let write = writes.find(is_write).unwrap().0;
    let again = || fs::write(state.path("identity/certificate.der"), &old).unwrap();

    // The copy of the old one is only a help. Without it, there is a new one all the same.
    again();
    fault::start(Some((help, Fault::Fail(Errno::ENOSPC))));
    let identity = folder.load(ADDRESS, now.try_into().unwrap(), true);
    fault::finish();
    let identity = identity.unwrap();
    assert_ne!(identity.leaf.to_vec(), old);
    assert_eq!(identity.not_renewed, None);
    again();

    let full = Some((write, Fault::Fail(Errno::ENOSPC)));
    fault::start(full);
    let identity = folder.load(ADDRESS, now.try_into().unwrap(), true);
    fault::finish();
    let identity = identity.unwrap();
    assert_eq!(identity.leaf.to_vec(), old);
    assert_eq!(identity.not_renewed, Some(Error::NoSpace));

    // It cannot stand in for one with another address, and is not kept beside that.
    fault::start(Some((help, Fault::Fail(Errno::ENOSPC))));
    let other = folder.load(
        "192.168.1.20".parse().unwrap(),
        now.try_into().unwrap(),
        true,
    );
    fault::finish();
    assert_eq!(other.unwrap_err(), Error::NoSpace);
}

#[test]
fn a_second_player_waits_for_the_first() {
    let state = Synthetic::new();
    let folder = state.open().unwrap();
    state.fails(Error::InUse);
    assert_eq!(state.key(), None);
    drop(folder);
    state.start(NOW).unwrap();
}

#[test]
fn players_that_start_together_share_one_key() {
    let state = Synthetic::new();
    let together = Barrier::new(8);
    let start = || {
        together.wait();
        for _ in 0..5_000 {
            match state.start(NOW) {
                Err(Error::InUse) => std::thread::sleep(Duration::from_millis(2)),
                other => return other.unwrap().key(),
            }
        }
        panic!("the state stayed in use");
    };
    std::thread::scope(|scope| {
        let players = [(); 8].map(|()| scope.spawn(start));
        for player in players {
            let key = player.join().unwrap();
            assert_eq!(key.secret_der(), state.key().unwrap());
        }
    });
}

#[test]
fn nothing_printed_holds_the_key() {
    let state = Synthetic::seeded();
    let identity = state.start(NOW).unwrap();
    assert_eq!(format!("{identity:?}"), "Identity([REDACTED])");
    fs::write(state.path("identity/key.der"), "synthetic secret").unwrap();
    let error = state.start(NOW).unwrap_err();
    assert_eq!(format!("{error:?}"), "KeyDamaged");
    assert_eq!(error.category(), "identity_key_damaged");
}

/// The LAN service and its pairing store take the key, and take it again with
/// another certificate.
#[test]
fn a_new_certificate_keeps_the_pairing_store() {
    let state = Synthetic::new();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let mut leaves = Vec::new();
    let probe = std::net::TcpListener::bind((ADDRESS, 0)).unwrap();
    let address = probe.local_addr().unwrap();
    drop(probe);
    for _ in 0..2 {
        let folder = state.open().unwrap();
        let identity = folder.load(ADDRESS, now.as_secs(), true).unwrap();
        let pairings = folder.pairings().unwrap();
        let service = LocalService::bind_with_pairings(
            address,
            &format!("https://{address}"),
            identity.leaf.clone(),
            identity.key().clone_key(),
            pairings,
            None,
        )
        .unwrap();
        // Only a file that names the key can refuse another one.
        let reopened = folder.pairings().unwrap();
        let save = service.save_pairings(move || Ok(reopened)).unwrap();
        let saved = save.wait(Duration::from_secs(20)).unwrap();
        assert_eq!(saved, RevocationSave::Saved);
        service.shutdown().unwrap();
        leaves.push(identity.leaf);
        fs::remove_file(state.path("identity/certificate.der")).unwrap();
    }
    assert_ne!(leaves[0], leaves[1]);
}

/// What `/proc` would show of a program, made of links in a folder of the test. Real
/// programs of this kind would disturb every other player on the computer that looks at
/// all processes at that moment, such as those of other tests.
struct Shown(PathBuf);

impl Shown {
    fn new(state: &Synthetic, name: &str) -> Self {
        let process = state.path(name);
        fs::create_dir_all(process.join("task/1/fd")).unwrap();
        fs::write(process.join("mountinfo"), "").unwrap();
        fs::write(process.join("comm"), format!("{name}\n")).unwrap();
        for link in ["cwd", "root"] {
            symlink("/", process.join("task/1").join(link)).unwrap();
        }
        Self(process)
    }

    fn file(&self, number: u32) -> PathBuf {
        self.0.join(format!("task/1/fd/{number}"))
    }

    fn opens(self, number: u32, place: &Path) -> Self {
        symlink(place, self.file(number)).unwrap();
        self
    }
}

/// Any program that walks through folders does this. It must not look like a fault of
/// the state folder, and must not hide somebody who is really inside.
#[test]
fn a_program_that_reuses_its_descriptors_is_neither_a_fault_nor_a_cover() {
    let state = Synthetic::new();
    let folder = state.path("place");
    fs::create_dir(&folder).unwrap();
    let inside = places(&folder);
    for (holds, looks) in [(false, 10_000), (true, 1_000)] {
        let name = if holds { "holds" } else { "walks" };
        let mut program = Shown::new(&state, name);
        if holds {
            // After the one that changes, whatever the order of the list is.
            program = program.opens(1, &folder).opens(9, &folder);
        }
        let (next, changing) = (state.path("next"), program.file(5));
        let done = std::sync::atomic::AtomicBool::new(false);
        let seen = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    for place in ["/usr", "/proc/self/exe"] {
                        symlink(place, &next).unwrap();
                        fs::rename(&next, &changing).unwrap();
                    }
                }
            });
            let seen = (0..looks).find_map(|look| {
                let answer = process_is_in(&program.0, &inside, soon());
                (answer != Ok(holds)).then_some((look, answer))
            });
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            seen
        });
        assert_eq!(seen, None, "holds: {holds}");
    }
}

fn places(folder: &Path) -> HashSet<(u64, u64)> {
    let found = fs::metadata(folder).unwrap();
    HashSet::from([(found.dev(), found.ino())])
}

fn soon() -> std::time::Instant {
    std::time::Instant::now() + Duration::from_secs(20)
}

#[test]
fn a_look_that_fails_is_repeated_but_never_means_nobody() {
    let failed = || Err(Error::Unavailable(Errno::ENOTDIR));
    for (looks, expected, taken) in [
        (vec![Ok(false)], Ok(false), 1),
        (vec![failed(), Ok(true), Ok(false)], Ok(false), 3),
        (vec![failed(); 3], failed(), 3),
        (vec![Ok(true); 3], Ok(true), 3),
        // Somebody was seen before, and nobody can say that he left.
        (vec![Ok(true), Ok(true), failed()], failed(), 3),
        (vec![failed(), failed(), Ok(true)], Ok(true), 3),
    ] {
        let mut answers = looks.into_iter();
        let mut count = 0;
        let answer = stays(3, Duration::ZERO, soon(), || {
            count += 1;
            answers.next().unwrap()
        });
        assert_eq!((answer, count), (expected, taken));
    }
}

#[test]
fn what_never_holds_still_is_a_failure_and_not_nobody() {
    let failed = Err(Error::Unavailable(Errno::ENOTDIR));
    assert_eq!(until_it_holds_still(|| Ok(None)), failed);
    let mut answers = [None, None, Some(true)].into_iter();
    assert_eq!(
        until_it_holds_still(|| Ok(answers.next().unwrap())),
        Ok(true)
    );
    let broken = Err(Error::Unavailable(Errno::EIO));
    assert_eq!(
        until_it_holds_still(|| Err(Error::Unavailable(Errno::EIO))),
        broken
    );
}

/// A folder that is a file at the next look tells nothing about what is there now.
#[test]
fn a_place_that_changes_between_two_looks_is_looked_at_again() {
    let state = Synthetic::new();
    let (folder, file) = (state.path("place"), state.path("file"));
    fs::create_dir(&folder).unwrap();
    fs::write(&file, "").unwrap();
    let inside = places(&folder);
    let outside = state.path("");
    let changed = || Err(std::io::Error::from_raw_os_error(Errno::ENOTDIR as i32));
    let mut answers = vec![fs::metadata(&outside), changed()].into_iter();
    let first = look("link".into(), &inside, |_| answers.next().unwrap());
    assert_eq!(first, Ok(None));
    // The next look finds who came there meanwhile.
    let mut answers = vec![
        fs::metadata(&outside),
        changed(),
        fs::metadata(&file),
        fs::metadata(&folder),
    ]
    .into_iter();
    let found = until_it_holds_still(|| look("link".into(), &inside, |_| answers.next().unwrap()));
    assert_eq!(found, Ok(false), "a file that is not ours");
    let mut answers = vec![fs::metadata(&outside), changed(), fs::metadata(&folder)].into_iter();
    let found = until_it_holds_still(|| look("link".into(), &inside, |_| answers.next().unwrap()));
    assert_eq!(found, Ok(true));
}

/// Such as one so far below removed folders that the kernel refuses the way back.
/// Nobody can say where that is, but it must not hide what else can be seen.
#[test]
fn a_program_that_cannot_be_looked_at_is_a_failure_and_hides_nobody() {
    let state = Synthetic::new();
    let folder = state.path("place");
    fs::create_dir(&folder).unwrap();
    let inside = places(&folder);
    let refused = PathBuf::from("x".repeat(300));
    let deep = Shown::new(&state, "deep").opens(3, &refused);
    let alone = someone_is_in(std::slice::from_ref(&deep.0), &inside, soon());
    let Err(Error::Unseen(program, Errno::ENAMETOOLONG)) = alone else {
        panic!("{alone:?}");
    };
    assert_eq!(program.to_string(), "deep");
    // In the same program, whatever is listed first.
    for (bad, held) in [(3, 4), (4, 3)] {
        let both = Shown::new(&state, &format!("both{bad}"));
        let both = both.opens(bad, &refused).opens(held, &folder);
        assert_eq!(process_is_in(&both.0, &inside, soon()), Ok(true));
    }
    // In a program after it.
    let holder = Shown::new(&state, "holder").opens(3, &folder);
    let all = [deep.0, holder.0];
    assert_eq!(someone_is_in(&all, &inside, soon()), Ok(true));
    // Out of time, nobody knows either, and nobody is to blame.
    let late = someone_is_in(&all, &inside, std::time::Instant::now());
    assert_eq!(late, Err(Error::LookTooSlow));
}

#[test]
fn only_a_mount_of_another_disk_is_surely_elsewhere() {
    let device = |major, minor| nix::sys::stat::makedev(major, minor);
    let inside = HashSet::from([(device(254, 1), 7)]);
    let line = |numbers: &str, kind: &str| {
        let line = format!("36 35 {numbers} /a/identity /b rw - {kind} /dev/x rw");
        is_elsewhere(line.as_bytes(), &inside)
    };
    assert!(line("254:2", "ext4"));
    assert!(!line("254:1", "ext4"));
    assert!(!line("0:40", "btrfs"));
    assert!(!is_elsewhere(b"nothing that is known", &inside));
}

#[test]
fn the_name_of_a_program_cannot_do_harm() {
    let state = Synthetic::new();
    for (name, shown) in [
        ("file-sync 2\n", "file-sync?2"),
        ("\u{1b}[2Jx\n", "??2Jx"),
        ("\n", "unknown"),
        ("a_very_long_name_of_a_program", "a_very_long_nam"),
    ] {
        fs::write(state.path("comm"), name).unwrap();
        assert_eq!(Program::of(&state.path("")).to_string(), shown);
    }
}

/// Prints how long one look at all processes takes. Not a test: nothing is asserted
/// about the time, because that depends on the computer and what it does.
#[test]
#[ignore = "measures time"]
fn time_one_look() {
    let state = Synthetic::new();
    let inside = places(&state.path(""));
    let count = all_processes().unwrap().len();
    let mut times: Vec<_> = (0..10)
        .map(|_| {
            let began = std::time::Instant::now();
            let all = all_processes().unwrap();
            assert_eq!(someone_is_in(&all, &inside, soon()), Ok(false));
            began.elapsed()
        })
        .collect();
    times.sort_unstable();
    println!(
        "look: {count} processes, shortest {:?}, middle {:?}, longest {:?}",
        times[0], times[5], times[9]
    );
}

/// Time that ran out has a reason of its own, and hides no better one.
#[test]
fn a_look_that_ran_out_of_time_blames_nobody() {
    let look = |answers: &[Result<bool, Error>]| {
        let mut answers = answers.iter().copied();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        stays(answers.len(), std::time::Duration::ZERO, until, || {
            answers.next().unwrap()
        })
    };
    let slow = Err(Error::LookTooSlow);
    let unseen = Err(Error::Unseen(
        Program::of(std::path::Path::new("/proc/self")),
        Errno::EIO,
    ));
    assert_eq!(look(&[slow, slow]), slow);
    assert_eq!(look(&[Ok(true), slow]), Err(Error::Entered));
    assert_eq!(look(&[slow, Ok(true)]), Ok(true));
    assert_eq!(look(&[Ok(true), unseen]), unseen);
    // Waiting for a calm computer would not help against this one.
    assert_eq!(look(&[unseen, slow, slow]), unseen);
    assert_eq!(look(&[unseen, Ok(true), unseen, slow]), Err(Error::Entered));
    assert_eq!(look(&[unseen, Ok(false)]), Ok(false));
    // Nobody is there any more, whatever was before.
    assert_eq!(look(&[Ok(true), slow, Ok(false), slow]), Ok(false));
    assert_eq!(Error::LookTooSlow.category(), "state_directory_check_slow");

    // A network drive that does not answer is the fault of whoever uses it.
    let own = std::path::Path::new("/proc/self");
    let drive = blamed(own, Errno::ETIMEDOUT.into());
    assert_eq!(drive.category(), "state_directory_unclear");
    assert_eq!(blamed(own, Error::LookTooSlow), Error::LookTooSlow);
}

/// Somebody opens the folder while the others are looked at, and comes in behind that. He
/// may even close it again.
#[test]
fn a_folder_that_is_opened_during_the_look_is_not_used() {
    let user = current_user().unwrap();
    for closes_again in [false, true] {
        let state = Synthetic::seeded();
        let path = state.path("");
        let open = || {
            Folder::open(&path, user, Access::Closed, || true)
                .unwrap()
                .0
        };
        let settled = open().settle_after(|_| {
            // Older kernels count this time in steps of up to 10 ms.
            std::thread::sleep(std::time::Duration::from_millis(20));
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            if closes_again {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
            }
            Ok(false)
        });
        assert_eq!(settled.err(), Some(Error::NotClosed));
        // Whoever only waits does no harm, however long.
        assert!(open_when_free(&path, user, Access::Closed, || true)
            .unwrap()
            .0
            .settle_after(|_| Ok(false))
            .is_ok());
    }
}

/// A backup reads the pairings while the service may be saving them. The file that was
/// opened then has no name any more, which is no sign of a stranger.
#[test]
fn a_file_that_is_replaced_while_it_is_read_is_read_again() {
    let state = Synthetic::in_memory();
    let owner = current_user().unwrap();
    let folder: OwnedFd = fs::File::open(state.path("")).unwrap().into();
    let replace = |byte| replace_private(&folder, "new", "file", owner, &[byte; 64]);
    replace(0).unwrap();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for round in 0..20_000_u32 {
                replace(round.to_le_bytes()[0]).unwrap();
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let (mut reads, mut refused) = (0_u32, 0_u32);
        while !done.load(std::sync::atomic::Ordering::Relaxed) {
            reads += 1;
            match read_private(&folder, "file", owner, 64) {
                Ok(Some(bytes)) => {
                    assert!(bytes.len() == 64 && bytes.iter().all(|b| *b == bytes[0]))
                }
                Ok(None) => panic!("the file was gone"),
                Err(error) => {
                    assert_eq!(error, Error::UnsafeFile);
                    refused += 1;
                }
            }
        }
        assert_eq!(refused, 0, "of {reads} reads");
    });
}

#[test]
fn a_file_without_a_name_is_opened_again_but_not_for_ever() {
    let state = Synthetic::in_memory();
    let path = state.path("file");
    let nameless = || -> OwnedFd {
        let file = fs::File::create(&path).unwrap();
        fs::remove_file(&path).unwrap();
        file.into()
    };
    let mut opened = 0;
    let never = open_named(|| {
        opened += 1;
        Ok(Some(nameless()))
    });
    assert_eq!(never.map(drop), Err(Error::Unavailable(Errno::ESTALE)));
    assert_eq!(opened, MOST_OPENED);

    let mut opened = 0;
    let found = open_named(|| {
        opened += 1;
        if opened < 3 {
            return Ok(Some(nameless()));
        }
        Ok(Some(fs::File::create(&path).unwrap().into()))
    });
    assert_eq!(found.unwrap().unwrap().1.st_nlink, 1);
    assert_eq!(opened, 3);

    // Removed for good.
    let mut files = [Some(nameless()), None].into_iter();
    let gone = open_named(|| Ok(files.next().unwrap()));
    assert!(gone.unwrap().is_none());
}

/// What comes in its place is checked like any other file.
#[test]
fn a_file_that_replaces_another_must_be_private_too() {
    let state = Synthetic::in_memory();
    let owner = current_user().unwrap();
    let folder: OwnedFd = fs::File::open(state.path("")).unwrap().into();
    let done = std::sync::atomic::AtomicBool::new(false);
    fs::write(state.path("file"), "open to all").unwrap();
    state.mode("file", 0o644);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..5_000 {
                fs::write(state.path("new"), "open to all").unwrap();
                state.mode("new", 0o644);
                fs::rename(state.path("new"), state.path("file")).unwrap();
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        while !done.load(std::sync::atomic::Ordering::Relaxed) {
            let read = read_private(&folder, "file", owner, 64);
            // The second one if each try met a file that was just replaced.
            let refused = [Error::UnsafeFile, Error::Unavailable(Errno::ESTALE)];
            assert!(refused.contains(&read.map(drop).unwrap_err()));
        }
    });
    let read = read_private(&folder, "file", owner, 64);
    assert_eq!(read.map(drop), Err(Error::UnsafeFile));
}

mod for_addresses {
    use super::*;

    fn wanted(addresses: &[&str]) -> Vec<Wanted> {
        let wanted = addresses.iter().map(|address| Wanted {
            address: address.parse().unwrap(),
            is_stable: true,
        });
        wanted.collect()
    }

    /// Checks also that each certificate names its own address, and no other.
    fn made(folder: &Folder, addresses: &[&str], shown: &Leaves, when: When, now: i64) -> Leaves {
        let wanted = wanted(addresses);
        let now = (u64::try_from(now).unwrap(), now >= EARLIEST_CLOCK);
        let (made, failed) = folder.certify_all(&wanted, shown, when, now).unwrap();
        assert_eq!(failed, None);
        assert_eq!(made.len(), wanted.len());
        for (own, (address, der)) in wanted.iter().zip(&made) {
            assert_eq!(own.address, *address);
            for other in &wanted {
                assert_eq!(is_for(der, other.address), other.address == *address);
            }
        }
        made
    }

    #[test]
    fn they_stay_until_they_are_due_and_come_back_with_the_address() {
        let state = Synthetic::new();
        let folder = state.open().unwrap();
        let start = EARLIEST_CLOCK + 1000 * DAY;
        let main: IpAddr = "192.168.1.20".parse().unwrap();
        let first = folder
            .load(main, u64::try_from(start).unwrap(), true)
            .unwrap();
        let none = Vec::new();
        let all = ["192.168.1.20", "fd00::20", "10.0.0.7"];
        let one = made(&folder, &all, &none, When::Start, start);
        assert_eq!(one[0].1, first.leaf, "the one that devices know already");
        assert_eq!(made(&folder, &all, &none, When::Start, start + DAY), one);

        // An address that is away for a while keeps its certificate.
        let few = made(&folder, &all[..2], &one, When::Change, start + 2 * DAY);
        assert_eq!(few, one[..2]);
        // A network that comes and goes writes nothing.
        let path = state.path("identity/addresses.der");
        let number = || fs::metadata(&path).unwrap().ino();
        let before = number();
        assert_eq!(
            made(&folder, &all, &few, When::Change, start + 3 * DAY),
            one
        );
        assert_eq!(number(), before);

        // A clock that jumps changes none that is in use, and a new one comes back.
        let jumped = start + 5000 * DAY;
        assert_eq!(made(&folder, &all, &one, When::Change, jumped), one);
        // Only the surely right time renews.
        let later = start + 700 * DAY;
        folder.renew(main, u64::try_from(later).unwrap()).unwrap();
        let renewed = made(&folder, &all, &one, When::Renewal, later);
        assert!(one.iter().zip(&renewed).all(|(old, new)| old.1 != new.1));
        assert_eq!(made(&folder, &all, &none, When::Start, later), renewed);
        // Without a set clock, what is there is used.
        assert_eq!(made(&folder, &all, &none, When::Start, 1000), renewed);
    }

    #[test]
    fn a_damaged_or_foreign_file_costs_only_the_certificates() {
        let state = Synthetic::new();
        let folder = state.open().unwrap();
        let start = EARLIEST_CLOCK + 1000 * DAY;
        let main: IpAddr = "192.168.1.20".parse().unwrap();
        folder
            .load(main, u64::try_from(start).unwrap(), true)
            .unwrap();
        let none = Vec::new();
        let all = ["fd00::20", "10.0.0.7"];
        let one = made(&folder, &all, &none, When::Start, start);
        let path = state.path("identity/addresses.der");
        let bytes = fs::read(&path).unwrap();
        // The second one is cut off.
        fs::write(&path, &bytes[..bytes.len() - 9]).unwrap();
        let two = made(&folder, &all, &none, When::Start, start);
        assert_eq!(two[0], one[0]);
        assert_ne!(two[1], one[1]);
        // Made with another key.
        let foreign = Key::generate().unwrap();
        fs::write(&path, certify(&foreign, one[0].0, start).unwrap()).unwrap();
        let three = made(&folder, &all, &none, When::Start, start);
        assert_ne!(three[0], one[0]);
        for bytes in [&b""[..], b"\0", &[0x30; 70_000]] {
            fs::write(&path, bytes).unwrap();
            made(&folder, &all, &none, When::Start, start);
        }
    }

    #[test]
    fn a_home_with_new_addresses_every_day_does_not_fill_the_disk() {
        let state = Synthetic::new();
        let folder = state.open().unwrap();
        let start = EARLIEST_CLOCK + 1000 * DAY;
        let main: IpAddr = "192.168.1.20".parse().unwrap();
        folder
            .load(main, u64::try_from(start).unwrap(), true)
            .unwrap();
        let mut shown = Vec::new();
        for day in 0..130 {
            let address = format!("2001:db8:0:{day:x}::20");
            let now = start + i64::from(day) * DAY;
            shown = made(
                &folder,
                &["192.168.1.20", &address],
                &shown,
                When::Change,
                now,
            );
        }
        let bytes = fs::read(state.path("identity/addresses.der")).unwrap();
        assert_eq!(split(&bytes).len(), MAX_STORED);
        assert!(bytes.len() < MAX_ADDRESSES, "{}", bytes.len());
        assert_eq!(split(&bytes)[0], shown[1].1.as_ref());
    }

    #[test]
    fn two_files_saved_at_once_stay_two_files() {
        let state = Synthetic::new();
        let folder = state.open().unwrap();
        let start = EARLIEST_CLOCK + 1000 * DAY;
        let now = u64::try_from(start).unwrap();
        folder
            .load("192.168.1.20".parse().unwrap(), now, true)
            .unwrap();
        let mut list = Networks::default();
        list.add("10.8.0.0/24", "", 7, false).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for at in 0..300 {
                    let address = format!("10.1.{}.{}", at / 250, at % 250 + 1);
                    let _ = folder.certify_all(
                        &wanted(&[&address]),
                        &Vec::new(),
                        When::Change,
                        (now, true),
                    );
                }
            });
            for _ in 0..300 {
                folder.save_networks(&list).unwrap();
                assert_eq!(folder.networks().unwrap(), list);
            }
        });
    }
}
