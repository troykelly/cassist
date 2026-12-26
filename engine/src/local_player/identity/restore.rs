// SPDX-License-Identifier: Apache-2.0
//! Puts a key and its pairings back into a state directory that has no key.
//!
//! It can stop at any step, for example with a power cut, and then goes on when it
//! is run again. Until it has ended, no player may make a new key there:
//!
//! - The directory has a mode that every player refuses, older ones too.
//! - A mark beside the pairings names the backup and the choice. If the owner sets
//!   the mode back, a player finds something there but no key, and stops.
//!
//! The key comes last but one, and the mark goes last. So where there is a key,
//! everything else is there too.

use super::*;
use crate::lan::{check_stored, PairedController};

/// The sticky bit means nothing here, but no player accepts it.
pub(super) const RESTORING: u32 = 0o1700;
const MARK: &str = "restore.mark";
const NEW_MARK: &str = "restore.new";
/// Both names belong to the pairing store, which removes the second one.
const PAIRINGS: &str = "controllers.json";
const NEW_PAIRINGS: &str = "controllers.json.tmp";
/// What the pairing store accepts.
const MAX_PAIRINGS_FILE: usize = 64 * 1024;

/// What to put back.
pub(in crate::local_player) struct Restore<'a> {
    pub(in crate::local_player) key: &'a Zeroizing<Vec<u8>>,
    /// Can be empty.
    pub(in crate::local_player) certificate: &'a [u8],
    pub(in crate::local_player) pairings: Option<&'a [u8]>,
    /// The choice of the owner.
    pub(in crate::local_player) with_pairings: bool,
    /// Tells one backup from another.
    pub(in crate::local_player) id: [u8; 32],
}

/// Why a restore failed, and whether it had begun to change the folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::local_player) struct Failed {
    pub(in crate::local_player) error: Error,
    pub(in crate::local_player) is_begun: bool,
}

/// Whose pairings are there now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::local_player) enum Restored {
    /// Those of the backup, or none.
    FromBackup,
    /// Those that were there. Usually, they are newer.
    Kept,
    /// This key is there already. At most a mark was left, and nothing else changed.
    Finished,
    /// The same, but no pairings are there, although they were asked for.
    FinishedWithoutPairings,
}

pub(super) fn is_marked(pairings: &OwnedFd) -> Result<bool, Error> {
    match fstatat(pairings, MARK, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(Errno::ENOENT) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn unmark(pairings: &OwnedFd, owner: u32) -> Result<(), Error> {
    remove_private(pairings, MARK, owner)?;
    Ok(step(Step::SyncDirectory, || fsync(pairings))?)
}

pub(super) fn read_pairings(
    pairings: &OwnedFd,
    owner: u32,
) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
    let found = read_private(pairings, PAIRINGS, owner, MAX_PAIRINGS_FILE)?;
    if found
        .as_ref()
        .is_some_and(|bytes| bytes.len() > MAX_PAIRINGS_FILE)
    {
        return Err(Error::Pairings("pairing_store_too_large"));
    }
    Ok(found)
}

/// The pairings in `stored`, newest first, and the latest time that it names.
/// Fails if they do not belong to `key`.
pub(in crate::local_player) fn pairings_of(
    stored: &[u8],
    key: &Zeroizing<Vec<u8>>,
) -> Result<(Vec<PairedController>, u64), Error> {
    let key = Key::parse(key.clone())?;
    let pin = Sha256::digest(key.subject_public_key_info()).into();
    check_stored(stored, pin).map_err(|error| Error::Pairings(error.category()))
}

impl Restore<'_> {
    fn mark(&self) -> Vec<u8> {
        let choice = if self.with_pairings {
            "with-pairings"
        } else {
            "without-pairings"
        };
        let id: String = self.id.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("cassist-restore 1 {choice} {id}\n").into_bytes()
    }

    /// `state` must exist. It is closed after a success.
    pub(in crate::local_player) fn run(
        &self,
        _stopped: &Stopped,
        state: &Path,
        owner: u32,
    ) -> Result<Restored, Failed> {
        let mut is_begun = false;
        let restored = self.try_run(state, owner, &mut is_begun);
        restored.map_err(|error| Failed { error, is_begun })
    }

    fn try_run(&self, state: &Path, owner: u32, is_begun: &mut bool) -> Result<Restored, Error> {
        // Nothing is touched if the backup itself does not fit together.
        Key::parse(self.key.clone())?;
        // Those of the backup matter only if they are wanted.
        if let Some(stored) = self.pairings.filter(|_| self.with_pairings) {
            pairings_of(stored, self.key)?;
        }

        let path: PathBuf = state.components().collect();
        let state = open(&path, FOLDER, Mode::empty()).map_err(|error| match error {
            Errno::ENOENT => Error::StateMissing,
            other => folder_error(other),
        })?;
        let state = File::from(state);
        // A program that is just ending or starting can have it for a moment.
        let is_alone = (0..20).any(|before| {
            if before > 0 {
                std::thread::sleep(Duration::from_millis(50));
            }
            state.try_lock().is_ok()
        });
        if !is_alone {
            return Err(Error::InUse);
        }
        let stat = fstat(&state)?;
        let before = stat.st_mode & 0o7777;
        let known = [OPEN, CLOSED, RESTORING].contains(&before);
        if !known || !is_private(&stat, SFlag::S_IFDIR, before, owner) {
            return Err(Error::UnsafeDirectory);
        }
        if !keeps_modes(&state)? {
            return Err(Error::NotClosed);
        }

        if is_other_folder(&state)? {
            return Err(Error::NotEmpty);
        }
        let restored = self.put_back(&state, before, owner, is_begun);
        // Also after a failure, a helper must not find a key.
        if restored.is_err() && holds_key(&state) {
            let _ = set_mode(&state, CLOSED);
        }
        restored
    }

    fn put_back(
        &self,
        state: &File,
        before: u32,
        owner: u32,
        is_begun: &mut bool,
    ) -> Result<Restored, Error> {
        // With a key in it, it must not look like an unfinished restore.
        let look = match has_identity(state)? && before != RESTORING {
            true => OPEN,
            false => RESTORING,
        };
        set_mode(state, look)?;
        let found = match self.look(state, owner) {
            Ok(found) => found,
            Err(error) => {
                let _ = set_mode(state, before);
                return Err(error);
            }
        };
        *is_begun = true;
        if found.is_finished {
            set_mode(state, CLOSED)?;
            sync_state(state)?;
            if let (true, Some(pairings), Some(identity)) =
                (found.is_marked, found.pairings, found.identity)
            {
                // A disk can report only once that it lost something, and that may
                // have been to an earlier attempt. So write the key again.
                let identity = lock(identity)?;
                replace_private(&identity, TEMPORARY, KEY, owner, self.key)?;
                unmark(&pairings, owner)?;
            }
            return Ok(match self.with_pairings && !found.has_stored {
                true => Restored::FinishedWithoutPairings,
                false => Restored::Finished,
            });
        }

        // From here on until the end, no player makes a key.
        set_mode(state, RESTORING)?;
        sync_state(state)?;
        let pairings = make_folder(state, "pairings", owner)?;
        remove_private(&pairings, NEW_MARK, owner)?;
        if !found.is_marked {
            replace_private(&pairings, NEW_MARK, MARK, owner, &self.mark())?;
        }
        sync_state(state)?;
        // Also those that an earlier attempt wrote: a disk can report only once that it
        // lost something.
        if let Some(stored) = self
            .pairings
            .filter(|_| self.with_pairings && !found.is_other)
        {
            replace_private(&pairings, NEW_PAIRINGS, PAIRINGS, owner, stored)?;
        }

        let identity = lock(make_folder(state, "identity", owner)?)?;
        sync_state(state)?;
        // Before the key is there. Whoever is inside would see it.
        let mount = mount_of(state)?;
        let mut inside = HashSet::new();
        for folder in [&*identity, &pairings] {
            if mount_of(folder)? != mount {
                return Err(Error::UnsafeDirectory);
            }
            let stat = fstat(folder)?;
            inside.insert((stat.st_dev, stat.st_ino));
        }
        if someone_stays_in(&inside, START_LOOK)? {
            return Err(Error::Entered);
        }
        // The key last, because it shows that everything else is there.
        if !self.certificate.is_empty() {
            replace_private(&identity, TEMPORARY, CERTIFICATE, owner, self.certificate)?;
        }
        replace_private(&identity, TEMPORARY, KEY, owner, self.key)?;
        set_mode(state, CLOSED)?;
        sync_state(state)?;
        unmark(&pairings, owner)?;
        Ok(match found.is_other {
            true => Restored::Kept,
            false => Restored::FromBackup,
        })
    }

    /// Finds out what is there already, and refuses what does not fit.
    fn look(&self, state: &File, owner: u32) -> Result<Found, Error> {
        let identity = open_folder(state, "identity", owner)?;
        let pairings = open_folder(state, "pairings", owner)?;
        // An earlier attempt may have stopped just before this. What is only seen
        // here could be gone after a power cut, and the mark goes because of it.
        for folder in [&identity, &pairings].into_iter().flatten() {
            step(Step::SyncDirectory, || fsync(folder))?;
        }
        let read = |folder: &Option<OwnedFd>, name| match folder {
            Some(folder) => read_private(folder, name, owner, MAX_FILE),
            None => Ok(None),
        };
        let mark = read(&pairings, MARK)?;
        if let Some(key) = read(&identity, KEY)? {
            if key != *self.key {
                return Err(Error::KeyExists);
            }
            if mark.as_ref().is_some_and(|mark| ***mark != *self.mark()) {
                return Err(Error::OtherRestore);
            }
            // They would stay, so this choice would not do what it says.
            let stored = pairings.as_ref().map(|folder| read_pairings(folder, owner));
            let stored = stored.transpose()?.flatten();
            if !self.with_pairings && stored.is_some() {
                return Err(Error::PairingsPresent);
            }
            // Or the next start would fail, although this says that all is done.
            if let Some(stored) = &stored {
                pairings_of(stored, self.key)?;
            }
            let has_stored = stored.is_some();
            return Ok(Found {
                is_finished: true,
                is_marked: mark.is_some(),
                has_stored,
                is_other: false,
                identity,
                pairings,
            });
        }
        if mark.as_ref().is_some_and(|mark| ***mark != *self.mark()) {
            return Err(Error::OtherRestore);
        }
        let stored = match &pairings {
            Some(folder) => read_pairings(folder, owner)?,
            None => None,
        };
        if let Some(stored) = &stored {
            if !self.with_pairings {
                return Err(Error::PairingsPresent);
            }
            pairings_of(stored, self.key)?;
        }
        Ok(Found {
            is_finished: false,
            is_marked: mark.is_some(),
            has_stored: stored.is_some(),
            // Those of an earlier attempt are the same.
            is_other: stored.is_some_and(|stored| Some(stored.as_slice()) != self.pairings),
            identity,
            pairings,
        })
    }
}

/// Whether there is something in it, but nothing that a player makes.
fn is_other_folder(state: &File) -> Result<bool, Error> {
    let mut is_empty = true;
    let entries = std::fs::read_dir(format!("/proc/self/fd/{}", state.as_raw_fd()));
    for entry in entries.map_err(|error| errno(&error))? {
        let name = entry.map_err(|error| errno(&error))?.file_name();
        if name == "identity" || name == "pairings" {
            return Ok(false);
        }
        is_empty = false;
    }
    Ok(!is_empty)
}

struct Found {
    /// The key is there, and at most the mark is left.
    is_finished: bool,
    is_marked: bool,
    has_stored: bool,
    /// There are pairings that are not those of the backup.
    is_other: bool,
    identity: Option<OwnedFd>,
    pairings: Option<OwnedFd>,
}

fn set_mode(state: &File, mode: u32) -> Result<(), Error> {
    let mode = Mode::from_bits_truncate(mode);
    Ok(step(Step::SetStateMode, || fchmod(state, mode))?)
}

fn sync_state(state: &File) -> Result<(), Error> {
    Ok(step(Step::SyncState, || fsync(state))?)
}
