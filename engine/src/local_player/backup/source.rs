// SPDX-License-Identifier: Apache-2.0
//! Reads the file of a backup.

use super::{Archive, MAX_FILE};
use nix::fcntl::OFlag;
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
use zeroize::Zeroizing;

/// The owner may read it only for this moment. It is shut again also if it was not
/// before, for example because it is a copy, or because this was killed once.
pub(in crate::local_player) fn read(
    path: &Path,
    owner: u32,
) -> Result<(Archive, [u8; 32]), &'static str> {
    let failed = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => "backup_file_missing",
        _ => "backup_file_unreadable",
    };
    let found = std::fs::symlink_metadata(path).map_err(failed)?;
    if !found.is_file() || found.uid() != owner {
        return Err("backup_file_unreadable");
    }
    // A disk without modes refuses or forgets it, and lets everybody read.
    let _ = std::fs::set_permissions(path, Permissions::from_mode(0o400));
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path);
    let shut = |file: &File| file.set_permissions(Permissions::from_mode(0o0));
    let file = file.map_err(failed)?;
    let _ = shut(&file);
    if !file.metadata().is_ok_and(|file| file.is_file()) {
        return Err("backup_file_unreadable");
    }
    // Never grows, which would leave a copy of the key behind.
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_FILE + 2));
    let mut content = file.take(MAX_FILE as u64 + 1);
    content.read_to_end(&mut bytes).map_err(failed)?;
    Archive::decode(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::{identity::Exported, protocol::current_user, Scratch};
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn reads_a_shut_file_and_leaves_it_shut() {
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
            let found = read(&path, owner).map(|(found, _)| found.time);
            assert_eq!(found, Ok(archive.time));
            assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0);
        }
        let error = |name: &str| read(&scratch.0.join(name), owner).err();
        assert_eq!(error("missing"), Some("backup_file_missing"));
        assert_eq!(error(""), Some("backup_file_unreadable"));
        symlink(&path, scratch.0.join("link")).unwrap();
        assert_eq!(error("link"), Some("backup_file_unreadable"));
        assert_eq!(read(&path, owner + 1).err(), Some("backup_file_unreadable"));
        fs::write(scratch.0.join("other"), "something else entirely").unwrap();
        assert_eq!(error("other"), Some("backup_file_unknown"));
    }
}
