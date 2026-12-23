// SPDX-License-Identifier: Apache-2.0
//! Remembers the volume in two places. The private directory of the socket gets every change
//! at once, but is emptied when the computer restarts. The state folder, if the player has
//! one, outlasts that, and gets a value once it has settled.

use super::{audio::Percent, identity::Folder};
use std::{
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Mutex, PoisonError,
    },
};

const NAME: &str = "volume";
const TEMPORARY: &str = "volume.tmp";

pub(super) struct Memory {
    runtime: PathBuf,
    state: Option<Arc<Folder>>,
    /// The value noted last. Whoever writes takes this one, so that a late write brings
    /// nothing old back.
    latest: AtomicU8,
    /// One lock for each place: a disk that hangs must not hold up the other.
    noting: Mutex<()>,
    keeping: Mutex<()>,
}

impl Memory {
    pub(super) fn new(runtime: PathBuf, state: Option<Arc<Folder>>) -> Self {
        Self {
            runtime,
            state,
            latest: AtomicU8::new(Percent::FULL.get()),
            noting: Mutex::new(()),
            keeping: Mutex::new(()),
        }
    }

    /// Full if nothing usable is there. What is in the runtime directory is never older.
    pub(super) fn load(&self) -> Percent {
        let usable = |percent: u8| percent.try_into().ok();
        fs::read_to_string(self.runtime.join(NAME))
            .ok()
            .and_then(|text| text.trim_end().parse().ok())
            .and_then(usable)
            .or_else(|| self.state.as_ref()?.volume().and_then(usable))
            .unwrap_or(Percent::FULL)
    }

    /// Never on a disk. `false` if it could not be written: then `keep` it at once, because
    /// an earlier value must not win at the next start.
    pub(super) fn note(&self, percent: Percent) -> bool {
        self.latest.store(percent.get(), Ordering::SeqCst);
        let _noting = self.noting.lock().unwrap_or_else(PoisonError::into_inner);
        let latest = self.latest.load(Ordering::SeqCst);
        let (temporary, file) = (self.runtime.join(TEMPORARY), self.runtime.join(NAME));
        let written = fs::write(&temporary, format!("{latest}\n"));
        let noted = written.and_then(|()| fs::rename(&temporary, &file)).is_ok();
        if !noted {
            // Also possible when the file system is full.
            let _ = fs::remove_file(&temporary);
            let _ = fs::remove_file(&file);
        }
        noted
    }

    /// Puts what was noted last on the disk, and waits for it. Writes nothing if it is there
    /// already.
    pub(super) fn keep(&self) {
        let Some(state) = &self.state else {
            return;
        };
        let _keeping = self.keeping.lock().unwrap_or_else(PoisonError::into_inner);
        let latest = self.latest.load(Ordering::SeqCst);
        if state.volume() != Some(latest) {
            let _ = state.save_volume(latest);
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

    #[test]
    fn remembers_the_volume_and_ignores_anything_else() {
        let scratch = Scratch::new();
        let memory = Memory::new(scratch.0.clone(), None);
        assert_eq!(memory.load(), Percent::FULL);
        for value in [0, 40, 100].map(percent) {
            assert!(memory.note(value));
            memory.keep();
            assert_eq!(memory.load(), value);
        }
        for text in ["", "101", "-1", "loud"] {
            fs::write(scratch.0.join(NAME), text).unwrap();
            assert_eq!(memory.load(), Percent::FULL, "{text}");
        }
    }

    #[test]
    fn the_state_folder_counts_only_if_the_runtime_directory_says_nothing() {
        let (runtime, state) = (Scratch::new(), Scratch::new());
        fs::set_permissions(&state.0, fs::Permissions::from_mode(0o700)).unwrap();
        let owner = current_user().unwrap();
        let folder = Folder::open(&state.0, owner, Access::Open, || true);
        let folder = Arc::new(folder.unwrap().settle().unwrap());
        let memory = Memory::new(runtime.0.clone(), Some(folder));
        assert_eq!(memory.load(), Percent::FULL);
        memory.note(percent(20));
        memory.keep();
        memory.note(percent(40));
        assert_eq!(memory.load(), percent(40));
        fs::remove_file(runtime.0.join(NAME)).unwrap();
        assert_eq!(memory.load(), percent(20));
        // No new value can be written, as if the file system were full. The old one goes.
        memory.note(percent(90));
        fs::create_dir(runtime.0.join(TEMPORARY)).unwrap();
        assert!(!memory.note(percent(20)));
        memory.keep();
        assert_eq!(memory.load(), percent(20));
        fs::remove_dir(runtime.0.join(TEMPORARY)).unwrap();
        // Whatever is wrong with the file, the player starts.
        let file = state.0.join("identity/volume");
        for text in ["", "101", "loud", &"1".repeat(20_000)] {
            fs::write(&file, text).unwrap();
            assert_eq!(memory.load(), Percent::FULL);
        }
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert_eq!(memory.load(), Percent::FULL);
        memory.keep();
        assert_eq!(memory.load(), Percent::FULL);
    }
}
