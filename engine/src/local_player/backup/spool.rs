// SPDX-License-Identifier: Apache-2.0
//! How the content of a backup gets from the player to the command.
//!
//! The command makes an empty file in the private directory of the socket, which has
//! to be in memory. The player takes its name and every right away, and only then
//! writes. So no helper program can ever open the content, and it is gone with the
//! last process that has the file open, however that ends.

use nix::{
    fcntl::OFlag,
    sys::statfs::{fstatfs, TMPFS_MAGIC},
};
use std::{
    fs::{File, OpenOptions, Permissions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

const PREFIX: &str = "backup-";
const RANDOM_BYTES: usize = 16;
/// Only to be opened for writing.
const EMPTY: u32 = 0o200;

/// Made by the command. The name is removed when this is dropped, if it is left.
pub(in crate::local_player) struct Spool {
    pub(in crate::local_player) file: File,
    pub(in crate::local_player) name: String,
    path: PathBuf,
}

impl Spool {
    pub(in crate::local_player) fn new(directory: &Path) -> Result<Self, &'static str> {
        const FAILED: &str = "backup_spool_failed";
        if !in_memory(&File::open(directory).map_err(|_| FAILED)?) {
            return Err("backup_spool_not_in_memory");
        }
        let mut random = [0; RANDOM_BYTES];
        getrandom::fill(&mut random).map_err(|_| FAILED)?;
        let digits: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let name = format!("{PREFIX}{digits}");
        let path = directory.join(&name);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(EMPTY)
            .open(&path)
            .map_err(|_| FAILED)?;
        let spool = Self { file, name, path };
        // The umask can have taken it away.
        let mode = Permissions::from_mode(EMPTY);
        spool.file.set_permissions(mode).map_err(|_| FAILED)?;
        Ok(spool)
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// What the player does with it, before it writes anything.
pub(in crate::local_player) fn take(directory: &Path, name: &str, owner: u32) -> io::Result<File> {
    let refused = || io::Error::from(io::ErrorKind::InvalidData);
    if !is_name(name) {
        return Err(refused());
    }
    let path = directory.join(name);
    let file = OpenOptions::new()
        .write(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(&path)?;
    let found = file.metadata()?;
    let expected = found.is_file()
        && found.uid() == owner
        && found.len() == 0
        && found.nlink() == 1
        && found.mode() & 0o7777 == EMPTY
        && in_memory(&file);
    if !expected {
        return Err(refused());
    }
    file.set_permissions(Permissions::from_mode(0o0))?;
    std::fs::remove_file(&path)?;
    // Not another file that was put there, and no second name.
    let left = file.metadata()?;
    if left.nlink() != 0 || left.mode() & 0o7777 != 0 {
        return Err(refused());
    }
    Ok(file)
}

pub(super) fn in_memory(file: &File) -> bool {
    fstatfs(file).is_ok_and(|found| found.filesystem_type() == TMPFS_MAGIC)
}

/// The player removes such files at its start: a killed command can leave one.
pub(in crate::local_player) fn is_name(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|digits| {
        let plain = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        digits.len() == 2 * RANDOM_BYTES && digits.bytes().all(plain)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::{protocol::current_user, Scratch};
    use nix::{sys::stat::Mode, unistd::mkfifo};
    use std::{
        fs,
        io::{Read, Seek, Write},
        os::unix::fs::symlink,
    };

    #[test]
    fn the_content_never_has_a_name_or_a_right() {
        let scratch = Scratch::in_memory();
        let owner = current_user().unwrap();
        let mut spool = Spool::new(&scratch.0).unwrap();
        let path = scratch.0.join(&spool.name);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o200);
        assert!(File::open(&path).is_err());

        let mut taken = take(&scratch.0, &spool.name, owner).unwrap();
        assert!(!path.exists());
        taken.write_all(b"synthetic").unwrap();
        drop(taken);
        let number = std::os::fd::AsRawFd::as_raw_fd(&spool.file);
        assert!(File::open(format!("/proc/self/fd/{number}")).is_err());
        let mut content = String::new();
        spool.file.rewind().unwrap();
        spool.file.read_to_string(&mut content).unwrap();
        assert_eq!(content, "synthetic");
        // It can be used only once.
        assert!(take(&scratch.0, &spool.name, owner).is_err());
    }

    #[test]
    fn takes_only_an_empty_private_file_of_the_right_name() {
        let scratch = Scratch::in_memory();
        let owner = current_user().unwrap();
        let name = |digit: &str| format!("{PREFIX}{}", digit.repeat(32));
        let make = |name: &str, text: &str, mode: u32| {
            let path = scratch.0.join(name);
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
            path
        };
        make(&name("a"), "text", EMPTY);
        make(&name("b"), "", 0o600);
        let linked = make(&name("c"), "", EMPTY);
        fs::hard_link(&linked, scratch.0.join("second")).unwrap();
        let victim = make("victim", "", EMPTY);
        symlink(&victim, scratch.0.join(name("d"))).unwrap();
        mkfifo(&scratch.0.join(name("e")), Mode::S_IWUSR).unwrap();
        make("other", "", EMPTY);
        for name in [
            name("a"),
            name("b"),
            name("c"),
            name("d"),
            name("e"),
            "other".into(),
            "../victim".into(),
        ] {
            assert!(take(&scratch.0, &name, owner).is_err(), "{name}");
        }
        make(&name("f"), "", EMPTY);
        assert!(take(&scratch.0, &name("f"), owner + 1).is_err());
        assert!(take(&scratch.0, &name("f"), owner).is_ok());
    }
}
