// SPDX-License-Identifier: Apache-2.0
//! Remembers the volume in two places. The private directory of the socket gets every change
//! at once, but is emptied when the computer restarts. The state folder, if the player has
//! one, outlasts that, and gets a value once it has settled.

use super::{
    audio::{Percent, VolumeFrom},
    identity::{self, Folder},
};
use std::{
    fs,
    io::{ErrorKind, Read},
    path::PathBuf,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Mutex, PoisonError, Weak,
    },
};

const NAME: &str = "volume";
const TEMPORARY: &str = "volume.tmp";

/// Nobody chose a volume, and none was found. The one that is used then must never replace a
/// value that could only not be read.
const NONE: u8 = u8::MAX;
/// Of what either of the two files can hold: 100 and the end of the line.
pub(crate) const LONGEST: usize = 4;

/// The content of either file. Read one byte more than `LONGEST`, or damage behind a good
/// beginning is not seen. Only what this player itself writes counts, so a file that was cut
/// off does not count either.
pub(crate) fn parse(content: &[u8]) -> Option<Percent> {
    let text = std::str::from_utf8(content).ok()?;
    let number: u8 = text.strip_suffix('\n')?.parse().ok()?;
    let percent = number.try_into().ok()?;
    (text == written(number)).then_some(percent)
}

pub(crate) fn written(percent: u8) -> String {
    format!("{percent}\n")
}

/// What one of the two places says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Saved {
    Volume(Percent),
    /// Nothing was ever saved there.
    Never,
    /// There can be a value, but it cannot be read.
    Unread,
}

impl Saved {
    /// The volume to start with. An unknown one never becomes loud.
    pub(super) fn start(self) -> (Percent, VolumeFrom) {
        match self {
            Self::Volume(percent) => (percent, VolumeFrom::Choice),
            Self::Never => (Percent::FIRST, VolumeFrom::Nobody),
            Self::Unread => (Percent::QUIET, VolumeFrom::Unread),
        }
    }
}

/// The volume to start with, from what the runtime directory and the state folder say. Whoever
/// does not get an answer from one of them passes `Unread`.
///
/// What is in the runtime directory is never older. So if that is there but cannot be read, a
/// louder value in the state folder may be the one from before somebody turned the sound down.
pub(super) fn resolve(runtime: Saved, state: Saved) -> (Percent, VolumeFrom) {
    match (runtime, state) {
        (Saved::Never, state) => state.start(),
        (Saved::Unread, Saved::Volume(older)) if older.get() < Percent::QUIET.get() => {
            (older, VolumeFrom::Unread)
        }
        (runtime, _) => runtime.start(),
    }
}

impl From<Result<Option<u8>, identity::Error>> for Saved {
    fn from(read: Result<Option<u8>, identity::Error>) -> Self {
        match read.map(|percent| percent.map(Percent::try_from)) {
            Ok(None) => Self::Never,
            Ok(Some(Ok(percent))) => Self::Volume(percent),
            Ok(Some(Err(_))) | Err(_) => Self::Unread,
        }
    }
}

pub(super) struct Memory {
    runtime: PathBuf,
    /// Network control has it, and can give it up.
    state: Option<Weak<Folder>>,
    /// The value that was found or chosen last, or `NONE`. Whoever writes takes this one, so
    /// that a late write brings nothing old back.
    latest: AtomicU8,
    /// One lock for each place: a disk that hangs must not hold up the other.
    noting: Mutex<()>,
    keeping: Mutex<()>,
}

impl Memory {
    pub(super) fn new(runtime: PathBuf, state: Option<&Arc<Folder>>) -> Self {
        Self {
            runtime,
            state: state.map(Arc::downgrade),
            latest: AtomicU8::new(NONE),
            noting: Mutex::new(()),
            keeping: Mutex::new(()),
        }
    }

    fn state(&self) -> Option<Arc<Folder>> {
        self.state.as_ref()?.upgrade()
    }

    /// What the runtime directory says. For `resolve`.
    pub(super) fn noted(&self) -> Saved {
        let file = match fs::File::open(self.runtime.join(NAME)) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Saved::Never,
            file => file.ok(),
        };
        let mut content = Vec::new();
        let read = file.and_then(|file| {
            let mut bounded = file.take(LONGEST as u64 + 1);
            bounded.read_to_end(&mut content).ok()
        });
        let percent = read.and_then(|_| parse(&content));
        percent.map_or(Saved::Unread, Saved::Volume)
    }

    /// What was found is really used. If it answered too late, it is not.
    pub(super) fn found(&self, percent: Percent) {
        self.latest.store(percent.get(), Ordering::SeqCst);
    }

    /// At the end of the player, with its volume then. The one of a start that found nothing is
    /// no choice of anybody, so it is not saved.
    pub(super) fn end(&self, percent: Percent, from: VolumeFrom) {
        if from == VolumeFrom::Choice {
            self.note(percent);
            self.keep();
        }
    }

    /// Never on a disk. `false` if it could not be written: then `keep` it at once, because
    /// an earlier value must not win at the next start.
    pub(super) fn note(&self, percent: Percent) -> bool {
        self.latest.store(percent.get(), Ordering::SeqCst);
        let _noting = self.noting.lock().unwrap_or_else(PoisonError::into_inner);
        let latest = self.latest.load(Ordering::SeqCst);
        let (temporary, file) = (self.runtime.join(TEMPORARY), self.runtime.join(NAME));
        let written = fs::write(&temporary, written(latest));
        let noted = written.and_then(|()| fs::rename(&temporary, &file)).is_ok();
        if !noted {
            // Also possible when the file system is full.
            let _ = fs::remove_file(&temporary);
            // Emptied, which needs no space. If it were gone, the next start would take that
            // for a volume that nobody ever set, and could be louder. Nothing helps if there was
            // no file and none can be made.
            if fs::File::create(&file).is_err() {
                let _ = fs::remove_file(&file);
            }
        }
        noted
    }

    /// Puts what was noted last on the disk, and waits for it. Writes nothing if it is there
    /// already.
    pub(super) fn keep(&self) {
        let Some(state) = self.state() else {
            return;
        };
        let _keeping = self.keeping.lock().unwrap_or_else(PoisonError::into_inner);
        let latest = self.latest.load(Ordering::SeqCst);
        if latest == NONE {
            return;
        }
        if state.volume() != Ok(Some(latest)) && state.save_volume(latest).is_err() {
            return;
        }
        self.kept(latest);
    }

    /// The state folder has this value now. So that counts again, if `note` had to empty the
    /// file, unless there was another `note` meanwhile. That has the same lock for all it does.
    fn kept(&self, percent: u8) {
        let _noting = self.noting.lock().unwrap_or_else(PoisonError::into_inner);
        let file = self.runtime.join(NAME);
        let is_empty = fs::metadata(&file).is_ok_and(|file| file.len() == 0);
        if is_empty && self.latest.load(Ordering::SeqCst) == percent {
            let _ = fs::remove_file(&file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{identity::Access, protocol::current_user, Scratch};
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn percent(percent: u8) -> Percent {
        percent.try_into().unwrap()
    }

    fn chosen(value: u8) -> (Percent, VolumeFrom) {
        (percent(value), VolumeFrom::Choice)
    }

    /// What this player never writes, in either file.
    fn damaged() -> Vec<Vec<u8>> {
        let texts = [
            "",
            "\n",
            "100",
            "100\n\n",
            "100 \n",
            " 10\n",
            "+5\n",
            "-1\n",
            "007\n",
            "101\n",
            "loud\n",
            "10\n\0",
            "100\nx",
            "100             damaged",
            "100\n            damaged",
        ];
        let mut all: Vec<_> = texts.map(|text| text.as_bytes().to_vec()).into();
        all.push(b"10\xff\n".to_vec());
        all.push([&b"100\n"[..], &[b' '; 1 << 20]].concat());
        all
    }

    #[test]
    fn remembers_the_volume_and_ignores_anything_else() {
        let scratch = Scratch::new();
        let memory = Memory::new(scratch.0.clone(), None);
        let load = || resolve(memory.noted(), Saved::Never);
        assert_eq!(load(), Saved::Never.start());
        for value in [0, 9, 10, 35, 100].map(percent) {
            assert!(memory.note(value));
            memory.keep();
            assert_eq!(load(), (value, VolumeFrom::Choice));
        }
        for content in damaged() {
            fs::write(scratch.0.join(NAME), &content).unwrap();
            assert_eq!(load(), Saved::Unread.start(), "{content:.20?}");
            // The other place can have the value from before somebody turned it down.
            for (older, start) in [(100, 35), (36, 35), (35, 35), (10, 10), (0, 0)] {
                let start = (percent(start), VolumeFrom::Unread);
                let older = Saved::Volume(percent(older));
                assert_eq!(resolve(memory.noted(), older), start, "{content:.20?}");
            }
        }
    }

    #[test]
    fn the_state_folder_counts_only_if_the_runtime_directory_says_nothing() {
        let (runtime, state) = (Scratch::new(), Scratch::new());
        fs::set_permissions(&state.0, fs::Permissions::from_mode(0o700)).unwrap();
        let owner = current_user().unwrap();
        let folder = Folder::open(&state.0, owner, Access::Open, || true);
        let folder = Arc::new(folder.unwrap().settle().unwrap());
        let memory = Memory::new(runtime.0.clone(), Some(&folder));
        let load = || resolve(memory.noted(), folder.volume().into());
        assert_eq!(load(), Saved::Never.start());
        memory.note(percent(20));
        memory.keep();
        memory.note(percent(40));
        assert_eq!(load(), chosen(40));
        fs::remove_file(runtime.0.join(NAME)).unwrap();
        assert_eq!(load(), chosen(20));
        // No new value can be written, as if the file system were full. The old one goes.
        memory.note(percent(90));
        fs::create_dir(runtime.0.join(TEMPORARY)).unwrap();
        assert!(!memory.note(percent(60)));
        // Until the state folder has it, its older value may be too loud.
        assert_eq!(load(), (percent(20), VolumeFrom::Unread));
        memory.keep();
        assert_eq!(load(), chosen(60));
        // The state folder cannot be written either.
        let blocked = state.0.join("identity/volume.tmp");
        fs::create_dir(&blocked).unwrap();
        assert!(!memory.note(percent(10)));
        memory.keep();
        assert_eq!(load(), Saved::Unread.start());
        fs::remove_dir(&blocked).unwrap();
        fs::remove_dir(runtime.0.join(TEMPORARY)).unwrap();
        // Without a state folder, the next start knows that there was one.
        let alone = Memory::new(runtime.0.clone(), None);
        fs::create_dir(runtime.0.join(TEMPORARY)).unwrap();
        for before in [true, false] {
            if !before {
                fs::remove_file(runtime.0.join(NAME)).unwrap();
            }
            assert!(!alone.note(percent(20)));
            assert_eq!(resolve(alone.noted(), Saved::Never), Saved::Unread.start());
        }
        fs::remove_dir(runtime.0.join(TEMPORARY)).unwrap();
        fs::remove_file(runtime.0.join(NAME)).unwrap();
        // Whatever is wrong with the file, the player starts.
        let file = state.0.join("identity/volume");
        for content in damaged() {
            fs::write(&file, &content).unwrap();
            assert_eq!(load(), Saved::Unread.start(), "{content:.20?}");
            // What the runtime directory says is never older, so it counts, and is saved.
            memory.note(percent(10));
            assert_eq!(load(), chosen(10));
            memory.keep();
            fs::remove_file(runtime.0.join(NAME)).unwrap();
            assert_eq!(load(), chosen(10));
        }
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert_eq!(load(), Saved::Unread.start());
        memory.keep();
        assert_eq!(load(), Saved::Unread.start());
    }

    /// The disk of the state folder is slow, and the volume changes again before it has the last
    /// one.
    #[test]
    fn a_late_write_to_the_state_folder_removes_no_newer_value() {
        let runtime = Scratch::new();
        let memory = Memory::new(runtime.0.clone(), None);
        let older = Saved::Volume(percent(90));
        let blocked = runtime.0.join(TEMPORARY);
        memory.note(percent(90));
        fs::create_dir(&blocked).unwrap();
        assert!(!memory.note(percent(80)));
        // This one cannot be noted either, so nobody knows it at the next start.
        assert!(!memory.note(percent(20)));
        memory.kept(80);
        assert_eq!(resolve(memory.noted(), older), Saved::Unread.start());
        // This one can.
        fs::remove_dir(&blocked).unwrap();
        assert!(memory.note(percent(10)));
        memory.kept(20);
        memory.kept(10);
        assert_eq!(resolve(memory.noted(), older), chosen(10));
    }

    /// The state folder could not be used at one start, for example because the computer was
    /// busy. Nobody chose the volume of that start.
    #[test]
    fn a_start_that_finds_nothing_is_quiet_and_replaces_nothing() {
        let (runtime, state) = (Scratch::new(), Scratch::new());
        fs::set_permissions(&state.0, fs::Permissions::from_mode(0o700)).unwrap();
        let owner = current_user().unwrap();
        let folder = Folder::open(&state.0, owner, Access::Open, || true);
        let folder = Arc::new(folder.unwrap().settle().unwrap());
        folder.save_volume(30).unwrap();
        let saved = || Saved::from(folder.volume());
        let without = Memory::new(runtime.0.clone(), None);
        let (volume, from) = resolve(without.noted(), Saved::Unread);
        assert_eq!((volume, from), (Percent::QUIET, VolumeFrom::Unread));
        without.end(volume, from);
        assert!(!runtime.0.join(NAME).exists());
        // Its disk answered too late, so this start was quiet too.
        let late = Memory::new(runtime.0.clone(), Some(&folder));
        late.end(volume, from);
        late.keep();
        assert!(!runtime.0.join(NAME).exists());
        let memory = Memory::new(runtime.0.clone(), Some(&folder));
        assert_eq!(resolve(memory.noted(), saved()), chosen(30));
        // But what somebody chose counts, even if it is the same as the quiet one.
        for chosen in [Percent::QUIET, Percent::FIRST, Percent::FULL] {
            memory.end(chosen, VolumeFrom::Choice);
            assert_eq!(
                resolve(memory.noted(), saved()),
                (chosen, VolumeFrom::Choice)
            );
            assert_eq!(saved(), Saved::Volume(chosen));
        }
    }

    #[test]
    fn a_new_player_starts_in_the_middle() {
        let start = Saved::from(Ok(None)).start();
        assert_eq!(start, (Percent::FIRST, VolumeFrom::Nobody));
        assert!(Percent::QUIET.get() < Percent::FIRST.get());
        assert!(Percent::FIRST.get() < Percent::FULL.get());
    }
}
