// SPDX-License-Identifier: Apache-2.0
//! Reads the file of a backup.

use super::{stopped::Stopped, Archive, MAX_FILE};
use nix::fcntl::OFlag;
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
use zeroize::Zeroizing;

/// Call it only while no player and no helper runs: the owner may read the file for
/// a moment here, and they have the same rights. It is shut again also if it was not
/// before, for example because it is a copy, or because this was killed once. A file
/// that is no backup keeps its mode.
pub(in crate::local_player) fn read(
    _stopped: &Stopped,
    path: &Path,
    owner: u32,
) -> Result<(Archive, [u8; 32]), &'static str> {
    const UNREADABLE: &str = "backup_file_unreadable";
    let failed = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => "backup_file_missing",
        _ => UNREADABLE,
    };
    let found = std::fs::symlink_metadata(path).map_err(failed)?;
    if !found.is_file() || found.uid() != owner {
        return Err(UNREADABLE);
    }
    let before = found.mode() & 0o7777;
    if before & 0o400 == 0 {
        // A disk without modes refuses or forgets it, and lets everybody read.
        let _ = std::fs::set_permissions(path, Permissions::from_mode(0o400));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)
        .map_err(|error| {
            let _ = std::fs::set_permissions(path, Permissions::from_mode(before));
            failed(error)
        })?;
    let shut = |mode| file.set_permissions(Permissions::from_mode(mode));
    let _ = shut(0o0);
    // Never grows, which would leave a copy of the key behind.
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_FILE + 2));
    let mut content = (&file).take(MAX_FILE as u64 + 1);
    let is_same = file
        .metadata()
        .is_ok_and(|now| (now.dev(), now.ino()) == (found.dev(), found.ino()));
    if !is_same || content.read_to_end(&mut bytes).is_err() {
        let _ = shut(before);
        return Err(UNREADABLE);
    }
    let archive = Archive::decode(&bytes);
    if archive
        .as_ref()
        .is_err_and(|error| *error == "backup_file_unknown")
    {
        let _ = shut(before);
    }
    archive
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::{identity::Exported, protocol::current_user, Scratch};
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn reads_a_shut_file_and_leaves_it_shut() {
        let stopped = Stopped::pretend();
        let scratch = Scratch::new();
        let owner = current_user().unwrap();
        let path = scratch.0.join("player.backup");
        let archive = Archive {
            time: 1_782_864_000,
            content: Exported {
                key: Zeroizing::new(b"synthetic".to_vec()),
                certificate: Vec::new(),
                pairings: None,
            },
        };
        fs::write(&path, &*archive.encode().unwrap()).unwrap();
        for mode in [0, 0o400, 0o600] {
            fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
            let found = read(&stopped, &path, owner).map(|(found, _)| found.time);
            assert_eq!(found, Ok(archive.time));
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0);
        }
        let error = |name: &str| read(&stopped, &scratch.0.join(name), owner).err();
        assert_eq!(error("missing"), Some("backup_file_missing"));
        assert_eq!(error(""), Some("backup_file_unreadable"));
        symlink(&path, scratch.0.join("link")).unwrap();
        assert_eq!(error("link"), Some("backup_file_unreadable"));
        assert_eq!(
            read(&stopped, &path, owner + 1).err(),
            Some("backup_file_unreadable")
        );
        let letter = scratch.0.join("letter");
        fs::write(&letter, "something else entirely").unwrap();
        fs::set_permissions(&letter, Permissions::from_mode(0o644)).unwrap();
        assert_eq!(error("letter"), Some("backup_file_unknown"));
        assert_eq!(fs::metadata(&letter).unwrap().mode() & 0o7777, 0o644);
    }
}
