// SPDX-License-Identifier: Apache-2.0
//! Copies that the service keeps until their place is needed.
//!
//! Each copy is a folder that is complete from the moment it has its name. The
//! player only reads here. While it plays a copy, it holds a shared lock on that
//! folder, and nothing here removes a folder without the exclusive one.

use super::{explain, fetch, Problem};
use crate::audiobookshelf::{Client, Originals, Target};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

const UNUSABLE: Problem = "\
The folder after --cache cannot be used. It must exist, and you must be allowed to
write there.";
const IN_USE: Problem = "Another source service uses this cache folder.";
const NO_ROOM: Problem = "\
There is no room for this in the cache. Nothing was kept. Start the source service
with a larger --limit, or stop the copy that plays now.";
/// Half of a SHA-256, in hexadecimal digits.
const NAME: usize = 32;

pub(super) struct Cache {
    folder: PathBuf,
    limit: u64,
    /// Locked for as long as this exists.
    _lock: File,
}

struct Copy {
    path: PathBuf,
    bytes: u64,
    used: SystemTime,
}

impl Cache {
    pub(super) fn open(folder: &Path, limit: u64) -> Result<Self, Problem> {
        let folder = folder.canonicalize().map_err(|_| UNUSABLE)?;
        if !folder.is_dir() {
            return Err(UNUSABLE);
        }
        let lock = File::open(&folder).map_err(|_| UNUSABLE)?;
        lock.try_lock().map_err(|_| IN_USE)?;
        let cache = Self {
            folder,
            limit,
            _lock: lock,
        };
        // Left by a service that was killed.
        for path in cache.folders(|name| name.starts_with(fetch::INCOMPLETE))? {
            std::fs::remove_dir_all(path).map_err(|_| UNUSABLE)?;
        }
        Ok(cache)
    }

    /// Real folders only. Everything else in here is left alone.
    fn folders(&self, wanted: impl Fn(&str) -> bool) -> Result<Vec<PathBuf>, Problem> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&self.folder).map_err(|_| UNUSABLE)? {
            let entry = entry.map_err(|_| UNUSABLE)?;
            let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if is_folder && entry.file_name().to_str().is_some_and(&wanted) {
                found.push(entry.path());
            }
        }
        Ok(found)
    }

    /// Copies it unless it is here already. Returns the name of its folder.
    pub(super) async fn get(&self, client: &Client, target: Target) -> Result<String, Problem> {
        let mut hash = Sha256::new();
        // Lengths first, so that no two lists look the same.
        let mut add = |text: &str| {
            hash.update((text.len() as u64).to_le_bytes());
            hash.update(text);
        };
        add(target.item_id().as_str());
        add(target.episode_id().map_or("", |id| id.as_str()));
        let originals = client.originals(target).await.map_err(explain)?;
        // Other files on the server make another copy.
        for track in originals.tracks() {
            add(track.id.as_str());
            add(track.title.as_deref().unwrap_or_default());
            add(track.mime_type.as_deref().unwrap_or_default());
        }
        let digest = hash.finalize();
        let name: String = digest[..NAME / 2]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.keep(&originals, &name).await?;
        Ok(name)
    }

    async fn keep(&self, originals: &Originals<'_>, name: &str) -> Result<(), Problem> {
        let path = self.folder.join(name);
        if let Ok(found) = File::open(&path) {
            // Only the order of removal depends on this.
            let _ = found.set_modified(SystemTime::now());
            return Ok(());
        }
        let mut copies = self.copies()?;
        let held: u64 = copies.iter().map(|copy| copy.bytes).sum();
        let mut free = self.limit.saturating_sub(held);
        let room = |bytes: u64| {
            while free < bytes {
                // The last one was used longest ago.
                let oldest = copies.pop().ok_or(NO_ROOM)?;
                if remove(&oldest.path, &self.folder) {
                    free += oldest.bytes;
                }
            }
            free -= bytes;
            Ok(())
        };
        fetch::copy(originals, &path, &self.folder, room).await?;
        Ok(())
    }

    /// The one used last comes first.
    fn copies(&self) -> Result<Vec<Copy>, Problem> {
        let is_name = |name: &str| {
            let digit = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
            name.len() == NAME && name.bytes().all(digit)
        };
        let copy = |path: PathBuf| -> io::Result<Copy> {
            let mut bytes = 0;
            for entry in std::fs::read_dir(&path)? {
                bytes += entry?.metadata()?.len();
            }
            let used = path.metadata()?.modified()?;
            Ok(Copy { path, bytes, used })
        };
        let folders = self.folders(is_name)?.into_iter();
        let copies: io::Result<Vec<_>> = folders.map(copy).collect();
        let mut copies = copies.map_err(|_| UNUSABLE)?;
        copies.sort_by_key(|copy| std::cmp::Reverse(copy.used));
        Ok(copies)
    }
}

/// `false` if the player uses it, or it cannot be removed.
fn remove(path: &Path, folder: &Path) -> bool {
    let Ok(copy) = File::open(path) else {
        return false;
    };
    if copy.try_lock().is_err() {
        return false;
    }
    // Nobody finds half of it, also if this is killed now.
    let name = path.file_name().and_then(|name| name.to_str());
    let gone = folder.join(format!("{}{}", fetch::INCOMPLETE, name.unwrap_or_default()));
    std::fs::rename(path, &gone).is_ok() && std::fs::remove_dir_all(&gone).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::Scratch;
    use std::{fs, time::Duration};

    #[test]
    fn a_copy_in_use_is_not_removed() {
        let scratch = Scratch::new();
        let copy = scratch.0.join("a".repeat(NAME));
        fs::create_dir(&copy).unwrap();
        fs::write(copy.join("1.flac"), "x").unwrap();
        let playing = File::open(&copy).unwrap();
        playing.try_lock_shared().unwrap();
        assert!(!remove(&copy, &scratch.0));
        assert!(copy.join("1.flac").exists());
        drop(playing);
        assert!(remove(&copy, &scratch.0));
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 0);
    }

    #[test]
    fn a_start_removes_only_what_is_incomplete() {
        let scratch = Scratch::new();
        let half = format!("{}0", fetch::INCOMPLETE);
        let (old, new) = ("a".repeat(NAME), "b".repeat(NAME));
        for name in [&half, &new, &old, "music"] {
            fs::create_dir(scratch.0.join(name)).unwrap();
            fs::write(scratch.0.join(name).join("1.flac"), "xyz").unwrap();
        }
        let before = SystemTime::now() - Duration::from_secs(60);
        let folder = File::open(scratch.0.join(&old)).unwrap();
        folder.set_modified(before).unwrap();
        let cache = Cache::open(&scratch.0, 1).unwrap();
        assert!(!scratch.0.join(&half).exists());
        assert!(scratch.0.join("music/1.flac").exists());
        let copies = cache.copies().unwrap();
        let found: Vec<_> = copies.iter().map(|copy| (&copy.path, copy.bytes)).collect();
        let path = |name: &str| cache.folder.join(name);
        assert_eq!(found, [(&path(&new), 3), (&path(&old), 3)]);
        assert_eq!(Cache::open(&scratch.0, 1).err(), Some(IN_USE));
    }
}
