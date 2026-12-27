// SPDX-License-Identifier: Apache-2.0
//! The file that the owner named.

use super::{spool::in_memory, Archive, MAX_FILE};
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, Read, Seek, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

/// Removed again when this is dropped, unless it was finished.
pub(in crate::local_player) struct Target {
    file: File,
    path: PathBuf,
    is_finished: bool,
}

impl Target {
    /// Makes the file, which nobody can open, not even its owner: a helper program
    /// of the player has the rights of the owner.
    pub(in crate::local_player) fn new(path: &Path) -> Result<Self, &'static str> {
        let failed = |error: io::Error| match error.kind() {
            io::ErrorKind::AlreadyExists => "backup_file_exists",
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => "backup_folder_missing",
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
                "backup_folder_refused"
            }
            _ => category(&error),
        };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o0)
            .open(path)
            .map_err(failed)?;
        let target = Self {
            file,
            path: path.to_owned(),
            is_finished: false,
        };
        // It would be gone after a restart.
        if in_memory(&target.file) {
            return Err("backup_disk_in_memory");
        }
        let set = target.file.set_permissions(Permissions::from_mode(0o0));
        let mode = target.file.metadata().map(|file| file.permissions().mode());
        // Some disks accept a mode and forget it, and nothing stops root.
        let holds = set.is_ok()
            && mode.is_ok_and(|mode| mode & 0o7777 == 0)
            && File::open(path).is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied);
        if holds {
            Ok(target)
        } else {
            Err("backup_disk_without_modes")
        }
    }

    /// For a stopped player, whose key this process has read itself.
    pub(in crate::local_player) fn write(
        mut self,
        content: &[u8],
    ) -> Result<Archive, &'static str> {
        self.file
            .write_all(content)
            .map_err(|error| category(&error))?;
        self.check()
    }

    /// Copies the content, checks all of it, and returns once it would survive a
    /// power cut. Between two files, Linux copies inside the kernel.
    pub(in crate::local_player) fn fill(
        mut self,
        source: &mut File,
    ) -> Result<Archive, &'static str> {
        source.rewind().map_err(|_| "client_io")?;
        let mut source = source.take(MAX_FILE as u64 + 1);
        io::copy(&mut source, &mut self.file).map_err(|error| category(&error))?;
        self.check()
    }

    fn check(mut self) -> Result<Archive, &'static str> {
        self.file.sync_all().map_err(|error| category(&error))?;
        self.file.rewind().map_err(|error| category(&error))?;
        // Never grows, which would leave a copy of the key behind.
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_FILE + 2));
        let mut content = (&self.file).take(MAX_FILE as u64 + 1);
        content
            .read_to_end(&mut bytes)
            .map_err(|error| category(&error))?;
        let (archive, _) = Archive::decode(&bytes).map_err(|_| "invalid_response")?;
        let folder = match self.path.parent() {
            Some(folder) if !folder.as_os_str().is_empty() => folder,
            _ => Path::new("."),
        };
        let folder = File::open(folder).and_then(|folder| folder.sync_all());
        folder.map_err(|error| category(&error))?;
        self.is_finished = true;
        Ok(archive)
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        if !self.is_finished {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn category(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => "backup_disk_full",
        _ => "backup_disk_failed",
    }
}

#[cfg(test)]
#[path = "../../../tests/local_player/disk.rs"]
mod disk;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::{identity::Exported, Scratch};
    use std::{fs, os::unix::fs::MetadataExt};

    #[test]
    fn a_finished_file_is_whole_and_shut() {
        let scratch = disk::Folder::new();
        assert_eq!(fs::metadata(&scratch.0).unwrap().mode() & 0o7777, 0o700);
        let path = scratch.0.join("player.backup");
        let archive = Archive {
            time: 1_782_864_000,
            content: Exported {
                key: Zeroizing::new(b"synthetic".to_vec()),
                certificate: Vec::new(),
                pairings: None,
            },
        };
        let source = scratch.0.join("source");
        fs::write(&source, &*archive.encode().unwrap()).unwrap();
        let found = Target::new(&path)
            .unwrap()
            .fill(&mut File::open(&source).unwrap());
        assert_eq!(found.map(|found| found.time), Ok(archive.time));
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0);
        assert!(File::open(&path).is_err());
        // Never replaced.
        assert_eq!(Target::new(&path).err(), Some("backup_file_exists"));
        fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
        assert!(Archive::decode(&fs::read(&path).unwrap()).is_ok());
    }

    #[test]
    fn a_failed_one_is_removed() {
        let scratch = disk::Folder::new();
        let path = scratch.0.join("player.backup");
        drop(Target::new(&path).unwrap());
        assert!(!path.exists());
        let mut cut = File::create_new(scratch.0.join("cut")).unwrap();
        cut.write_all(b"half").unwrap();
        let mut cut = File::open(scratch.0.join("cut")).unwrap();
        let filled = Target::new(&path).unwrap().fill(&mut cut);
        assert_eq!(filled.err(), Some("invalid_response"));
        assert!(!path.exists());
        let memory = Scratch::in_memory();
        let gone = Target::new(&memory.0.join("player.backup"));
        assert_eq!(gone.err(), Some("backup_disk_in_memory"));
        assert_eq!(fs::read_dir(&memory.0).unwrap().count(), 0);
        // Whatever was cut off on the way, for example because the memory was full.
        let archive = Archive {
            time: 1_782_864_000,
            content: Exported {
                key: Zeroizing::new(b"synthetic".to_vec()),
                certificate: Vec::new(),
                pairings: None,
            },
        };
        let whole = archive.encode().unwrap();
        let part = scratch.0.join("part");
        for length in [0, 1, whole.len() / 2, whole.len() - 1] {
            fs::write(&part, &whole[..length]).unwrap();
            let filled = Target::new(&path)
                .unwrap()
                .fill(&mut File::open(&part).unwrap());
            assert_eq!(filled.err(), Some("invalid_response"), "{length}");
            assert!(!path.exists());
        }
        let missing = Target::new(&scratch.0.join("missing/player.backup"));
        assert_eq!(missing.err(), Some("backup_folder_missing"));
    }
}
