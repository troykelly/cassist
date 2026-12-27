// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::lan::{ClockSample, PairingStore};
use restore::{Failed, Restore, Restored, RESTORING};

/// Another player, and what a backup of it holds.
struct Backup {
    content: Exported,
    id: [u8; 32],
}

impl Backup {
    fn new() -> Self {
        let other = Synthetic::seeded();
        let folder = other.open().unwrap();
        let key = Key::parse(folder.export().unwrap().key).unwrap();
        let pin = Sha256::digest(key.subject_public_key_info()).into();
        let now = ClockSample::now().unwrap();
        // Opening it saves once.
        let store = PairingStore::open(
            folder.pairings().unwrap(),
            "https://127.0.0.1:8443",
            pin,
            now,
        );
        drop(store.unwrap());
        Self {
            content: folder.export().unwrap(),
            id: [7; 32],
        }
    }

    fn identity_key(&self) -> Zeroizing<PrivateKeyDer<'static>> {
        let key = PrivatePkcs8KeyDer::from(self.content.key.to_vec());
        Zeroizing::new(PrivateKeyDer::Pkcs8(key))
    }

    /// The same pairings, saved again by a later player. `state` must be open.
    fn save_later(&self, state: &Synthetic) -> Vec<u8> {
        let key = Key::parse(self.content.key.clone()).unwrap();
        let pin = Sha256::digest(key.subject_public_key_info()).into();
        let folder: OwnedFd = File::open(state.path("pairings")).unwrap().into();
        let now = ClockSample::now().unwrap();
        drop(PairingStore::open(folder, "https://127.0.0.1:9443", pin, now).unwrap());
        let newer = fs::read(state.path("pairings/controllers.json")).unwrap();
        let old = self.content.pairings.as_ref().map(|old| &old[..]);
        assert!(Some(&newer[..]) != old);
        newer
    }

    fn restore(&self, with_pairings: bool) -> Restore<'_> {
        Restore {
            key: &self.content.key,
            certificate: &self.content.certificate,
            pairings: self.content.pairings.as_ref().map(|bytes| bytes.as_slice()),
            with_pairings,
            id: self.id,
        }
    }

    fn run(&self, state: &Synthetic, with_pairings: bool) -> Result<Restored, Error> {
        let user = current_user().unwrap();
        let run = self
            .restore(with_pairings)
            .run(&Stopped::pretend(), &state.path(""), user);
        run.map_err(|failed| failed.error)
    }
}

/// The real start of a player.
fn start(state: &Synthetic) -> Result<Identity, Error> {
    let user = current_user().unwrap();
    let folder = open_when_free(&state.path(""), user, Access::Closed, || true)?.settle()?;
    folder.load(ADDRESS, NOW.try_into().unwrap(), true)
}

fn mode(state: &Synthetic) -> u32 {
    fs::metadata(state.path("")).unwrap().mode() & 0o7777
}

/// What is inside, whatever the mode is.
fn inside(state: &Synthetic) -> (Option<Vec<u8>>, bool, bool) {
    let before = mode(state);
    state.mode("", 0o700);
    let found = (
        state.key(),
        state.path("pairings/controllers.json").exists(),
        state.path("pairings/restore.mark").exists(),
    );
    state.mode("", before);
    found
}

#[test]
fn puts_back_the_key_and_the_pairings_that_were_asked_for() {
    let backup = Backup::new();
    let key = Some(backup.content.key.to_vec());
    for with_pairings in [true, false] {
        // A new folder, and the empty copy that a backup program makes.
        for before in [0o700, 0o400] {
            let state = Synthetic::new();
            state.mode("", before);
            let restored = backup.run(&state, with_pairings);
            assert_eq!(restored, Ok(Restored::FromBackup));
            assert_eq!(mode(&state), 0o400);
            assert_eq!(inside(&state), (key.clone(), with_pairings, false));
            let started = start(&state).unwrap();
            assert!(started.key() == backup.identity_key());
        }
    }
}

/// Stops a restore at one step, perhaps starts a player, and restores again.
fn crash_and_go_on(backup: &Backup, case: (bool, u32), at: usize, fault: Fault, starts: bool) {
    let (with_pairings, before) = case;
    let what = format!("{case:?} {at} {fault:?} {starts}");
    let state = Synthetic::in_memory();
    state.mode("", before);
    fault::start(Some((at, fault)));
    let crashed = backup.run(&state, with_pairings);
    fault::finish();
    assert!(crashed.is_err(), "{what}");
    // Only if nothing was begun, it is still a new folder.
    if starts && mode(&state) != 0o700 {
        match start(&state) {
            Ok(started) => assert!(started.key() == backup.identity_key(), "{what}"),
            Err(Error::RestoreUnfinished | Error::KeyMissing) => {}
            Err(error) => panic!("{what}: {error:?}"),
        }
    }
    let again = backup.run(&state, with_pairings);
    let done = matches!(again, Ok(Restored::FromBackup | Restored::Finished));
    assert!(done, "{what}: {again:?}");
    assert_eq!(mode(&state), 0o400, "{what}");
    let key = Some(backup.content.key.to_vec());
    assert!(inside(&state) == (key, with_pairings, false), "{what}");
}

/// Neither a crash nor a player that starts afterwards leads to another key, and
/// the same restore goes on.
#[test]
fn a_crash_at_any_step_never_leads_to_a_new_key() {
    let backup = Backup::new();
    // A new folder, and the empty copy that a backup program makes.
    for case in [(true, 0o700), (false, 0o400)] {
        let state = Synthetic::in_memory();
        state.mode("", case.1);
        fault::start(None);
        backup.run(&state, case.0).unwrap();
        let steps = fault::finish().len();
        // Each of these waits for the disk many times. Faults are per thread.
        std::thread::scope(|scope| {
            for fault in [Fault::DieBefore, Fault::DieAfter] {
                for starts in [false, true] {
                    let backup = &backup;
                    scope.spawn(move || {
                        for at in 0..steps {
                            crash_and_go_on(backup, case, at, fault, starts);
                        }
                    });
                }
            }
        });
    }
}

/// A power cut can take back whatever was not synced, although it was seen. So a
/// second run has to sync both folders itself before it removes the mark.
#[test]
fn nothing_is_trusted_that_a_power_cut_could_take_back() {
    let backup = Backup::new();
    for with_pairings in [true, false] {
        fault::start(None);
        backup.run(&Synthetic::in_memory(), with_pairings).unwrap();
        let steps = fault::finish();
        for at in 0..steps.len() {
            let state = Synthetic::in_memory();
            fault::start(Some((at, Fault::DieAfter)));
            assert!(backup.run(&state, with_pairings).is_err());
            fault::finish();
            let had_key = inside(&state).0.is_some();
            fault::start(None);
            backup.run(&state, with_pairings).unwrap();
            let second = fault::finish();
            // The mark goes only after both folders were synced again.
            let unmarked = second
                .iter()
                .rposition(|&step| step == Step::RemoveTemporary);
            let before = &second[..unmarked.unwrap_or(0)];
            let synced = before.iter().filter(|&&step| step == Step::SyncDirectory);
            if had_key && unmarked.is_some() {
                assert!(synced.count() >= 2, "{at}: {second:?}");
            }
        }
    }
}

#[test]
fn a_failure_at_any_step_is_reported_and_can_be_repeated() {
    let backup = Backup::new();
    fault::start(None);
    backup.run(&Synthetic::in_memory(), true).unwrap();
    for at in 0..fault::finish().len() {
        for (error, expected) in [
            (Errno::EIO, Error::Unavailable(Errno::EIO)),
            (Errno::ENOSPC, Error::NoSpace),
        ] {
            let state = Synthetic::in_memory();
            fault::start(Some((at, Fault::Fail(error))));
            let failed = backup.run(&state, true);
            fault::finish();
            assert_eq!(failed, Err(expected), "{at}");
            backup.run(&state, true).unwrap();
            assert!(start(&state).is_ok());
        }
    }
}

#[test]
fn never_replaces_a_key() {
    let backup = Backup::new();
    let state = Synthetic::seeded();
    let key = state.key();
    for before in [0o700, 0o400] {
        state.mode("", before);
        assert_eq!(backup.run(&state, true), Err(Error::KeyExists));
        assert_eq!(mode(&state), 0o400);
        assert_eq!(inside(&state), (key.clone(), false, false));
    }
    // The same one is there already, so nothing is left to do.
    let state = Synthetic::new();
    backup.run(&state, true).unwrap();
    assert_eq!(backup.run(&state, true), Ok(Restored::Finished));
    // But the pairings would stay.
    assert_eq!(backup.run(&state, false), Err(Error::PairingsPresent));
}

/// Those that are there are newer: a device that was removed since must stay so.
#[test]
fn keeps_pairings_that_belong_to_the_key() {
    let backup = Backup::new();
    let state = Synthetic::new();
    backup.run(&state, true).unwrap();
    state.mode("", 0o700);
    fs::remove_file(state.path("identity/key.der")).unwrap();
    let stored = || fs::read(state.path("pairings/controllers.json")).unwrap();
    let newer = backup.save_later(&state);

    // They would stay, so this choice would not do what it says.
    assert_eq!(backup.run(&state, false), Err(Error::PairingsPresent));
    assert_eq!(state.key(), None);
    // Those of another key are no use, and are not overwritten.
    let other = Backup::new();
    let refused = Err(Error::Pairings("pairing_store_other_identity"));
    assert_eq!(other.run(&state, true), refused);

    assert_eq!(backup.run(&state, true), Ok(Restored::Kept));
    state.mode("", 0o700);
    assert_eq!(stored(), newer);
}

#[test]
fn an_unfinished_restore_goes_on_only_as_it_began() {
    let backup = Backup::new();
    let state = Synthetic::new();
    fault::start(None);
    backup.run(&Synthetic::new(), true).unwrap();
    let last = fault::finish()
        .iter()
        .rposition(|&step| step == Step::MakeFolder);
    fault::start(Some((last.unwrap(), Fault::DieBefore)));
    assert!(backup.run(&state, true).is_err());
    fault::finish();
    assert_eq!(mode(&state), RESTORING);
    assert_eq!(start(&state).unwrap_err(), Error::RestoreUnfinished);

    assert_eq!(backup.run(&state, false), Err(Error::OtherRestore));
    let mut other = Backup::new();
    other.id = [8; 32];
    assert_eq!(other.run(&state, true), Err(Error::OtherRestore));
    assert_eq!(mode(&state), RESTORING);
    // Even if the owner opens the folder, the player makes no key there.
    state.mode("", 0o700);
    assert_eq!(state.start(NOW).unwrap_err(), Error::RestoreUnfinished);
    assert_eq!(state.key(), None);
    backup.run(&state, true).unwrap();
    assert!(start(&state).is_ok());
}

/// Someone tries another backup first, or moved the pairings away.
#[test]
fn a_folder_with_the_key_is_always_closed_and_says_what_is_missing() {
    let backup = Backup::new();
    let state = Synthetic::new();
    backup.run(&state, true).unwrap();
    state.mode("", RESTORING);
    let mut other = Backup::new();
    other.id = [8; 32];
    assert_eq!(other.run(&state, true), Err(Error::KeyExists));
    assert_eq!(mode(&state), 0o400);
    state.mode("", 0o700);
    fs::rename(state.path("pairings"), state.path("pairings-old")).unwrap();
    let again = backup.run(&state, true);
    assert_eq!(again, Ok(Restored::FinishedWithoutPairings));
    assert_eq!(mode(&state), 0o400);
}

/// A crash can leave a whole key under the name of the temporary file.
#[test]
fn half_a_restore_is_shut_in_too() {
    let state = Synthetic::new();
    fs::create_dir(state.path("identity")).unwrap();
    fs::write(state.path("identity/new.tmp"), "synthetic key").unwrap();
    assert!(keep_shut(&state.path(""), drop).1);
    assert_eq!(mode(&state), 0o400);
}

/// An older player ignores the mark, and may have removed a device since.
#[test]
fn a_mark_that_is_left_beside_the_key_changes_nothing_else() {
    let backup = Backup::new();
    let state = Synthetic::new();
    fault::start(None);
    backup.run(&Synthetic::new(), true).unwrap();
    let unmarking = fault::finish()
        .iter()
        .rposition(|&step| step == Step::RemoveTemporary);
    fault::start(Some((unmarking.unwrap(), Fault::DieBefore)));
    assert!(backup.run(&state, true).is_err());
    fault::finish();
    assert!(inside(&state).2);
    state.mode("", 0o700);
    let newer = backup.save_later(&state);
    assert_eq!(backup.run(&state, true), Ok(Restored::Finished));
    state.mode("", 0o700);
    let stored = fs::read(state.path("pairings/controllers.json"));
    assert_eq!(stored.unwrap(), newer);
    assert!(!state.path("pairings/restore.mark").exists());
}

/// A restore does not say that all is done if the next start would fail.
#[test]
fn damaged_pairings_are_named_with_and_without_the_key() {
    let backup = Backup::new();
    let state = Synthetic::new();
    backup.run(&state, true).unwrap();
    state.mode("", 0o700);
    fs::write(state.path("pairings/controllers.json"), "damaged").unwrap();
    let damaged = Err(Error::Pairings("pairing_store_damaged"));
    assert_eq!(backup.run(&state, true), damaged);
    assert_eq!(mode(&state), 0o400);
    state.mode("", 0o700);
    fs::remove_file(state.path("identity/key.der")).unwrap();
    assert_eq!(backup.run(&state, true), damaged);
    // The way out that the text names.
    let new = Synthetic::new();
    assert_eq!(backup.run(&new, true), Ok(Restored::FromBackup));
}

/// The key can be put back although the pairings of the backup are no use.
#[test]
fn pairings_of_the_backup_matter_only_if_they_are_wanted() {
    let mut backup = Backup::new();
    backup.content.pairings = Some(Zeroizing::new(b"damaged".to_vec()));
    let state = Synthetic::new();
    let damaged = Err(Error::Pairings("pairing_store_damaged"));
    assert_eq!(backup.run(&state, true), damaged);
    assert_eq!(fs::read_dir(state.path("")).unwrap().count(), 0);
    assert_eq!(backup.run(&state, false), Ok(Restored::FromBackup));
    assert!(start(&state).is_ok());
}

/// Only the note of a backup is left of the old folder.
#[test]
fn a_folder_with_only_the_note_takes_a_restore() {
    let state = Synthetic::new();
    state.open().unwrap().note_backup(1, None).unwrap();
    assert_eq!(Backup::new().run(&state, true), Ok(Restored::FromBackup));
    assert!(start(&state).is_ok());
}

/// The note of a backup shows that there was a key.
#[test]
fn a_noted_backup_keeps_a_new_key_away() {
    let state = Synthetic::seeded();
    state.open().unwrap().note_backup(1, None).unwrap();
    assert_eq!(state.open().unwrap().last_backup(), Ok(Some((1, false))));
    state.start(NOW).unwrap();
    for name in ["key.der", "certificate.der"] {
        fs::remove_file(state.path("identity").join(name)).unwrap();
    }
    state.fails(Error::KeyMissing);
    assert_eq!(state.key(), None);
}

/// Its owner would be shut out of a folder that was named by mistake.
#[test]
fn an_ordinary_folder_is_neither_used_nor_shut() {
    let state = Synthetic::new();
    fs::write(state.path("letter"), "").unwrap();
    assert_eq!(Backup::new().run(&state, true), Err(Error::NotEmpty));
    assert_eq!(mode(&state), 0o700);
    assert_eq!(fs::read_dir(state.path("")).unwrap().count(), 1);
}

/// Also after an error once the key was written.
#[test]
fn a_failure_with_the_key_in_place_closes_the_folder() {
    let backup = Backup::new();
    fault::start(None);
    backup.run(&Synthetic::new(), true).unwrap();
    let steps = fault::finish();
    let renamed = steps.iter().rposition(|&step| step == Step::Rename);
    let state = Synthetic::new();
    fault::start(Some((renamed.unwrap() + 1, Fault::Fail(Errno::EIO))));
    let user = current_user().unwrap();
    let failed = backup
        .restore(true)
        .run(&Stopped::pretend(), &state.path(""), user);
    fault::finish();
    let error = Error::Unavailable(Errno::EIO);
    let is_begun = true;
    assert_eq!(failed, Err(Failed { error, is_begun }));
    assert_eq!(mode(&state), 0o400);
    assert_eq!(backup.run(&state, true), Ok(Restored::Finished));
}

#[test]
fn refuses_what_does_not_fit_and_touches_nothing() {
    let backup = Backup::new();
    let other = Backup::new();
    let state = Synthetic::new();
    let user = current_user().unwrap();
    let mixed = Restore {
        key: &other.content.key,
        ..backup.restore(true)
    };
    let refused = Err(Error::Pairings("pairing_store_other_identity"));
    let error = |run: Result<Restored, Failed>| {
        run.map_err(|failed| {
            assert!(!failed.is_begun);
            failed.error
        })
    };
    assert_eq!(
        error(mixed.run(&Stopped::pretend(), &state.path(""), user)),
        refused
    );
    let damaged = Zeroizing::new(b"no key".to_vec());
    let damaged = Restore {
        key: &damaged,
        ..backup.restore(false)
    };
    let damaged = error(damaged.run(&Stopped::pretend(), &state.path(""), user));
    assert_eq!(damaged, Err(Error::KeyDamaged));
    assert_eq!(fs::read_dir(state.path("")).unwrap().count(), 0);

    state.mode("", 0o755);
    assert_eq!(backup.run(&state, true), Err(Error::UnsafeDirectory));
    state.mode("", 0o700);
    let used = open_when_free(&state.path(""), user, Access::Closed, || true).unwrap();
    assert_eq!(backup.run(&state, true), Err(Error::InUse));
    drop(used);
    let missing = error(backup.restore(true).run(
        &Stopped::pretend(),
        &state.path("missing"),
        user,
    ));
    assert!(matches!(
        missing,
        Err(Error::StateMissing | Error::UnsafeDirectory)
    ));
}
