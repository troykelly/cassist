// SPDX-License-Identifier: Apache-2.0
//! Asks whoever sends a pairing command to do what a helper program cannot.
//!
//! A helper that a music file took over runs as the same user, so the check of
//! the user does not stop it. The server makes an empty file with a random name
//! in its private directory, and the client has to change the mode of that file.
//! The filter of every confined helper forbids that. There is no secret here
//! that a helper could read.

use super::backup::spool;
use nix::fcntl::OFlag;
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions, Permissions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

const PREFIX: &str = "confirm-";
const RANDOM_BYTES: usize = 16;
const ASKED: u32 = 0o600;
const CONFIRMED: u32 = 0o400;

/// The line that the server sends before it carries out such a command. The
/// client answers with an empty line. An older server sends its answer at once.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Question {
    pub(super) confirm: String,
}

/// The file is removed when this is dropped.
pub(super) struct Challenge {
    file: File,
    path: PathBuf,
}

impl Challenge {
    pub(super) fn new(directory: &Path) -> io::Result<(Self, Question)> {
        let mut random = [0; RANDOM_BYTES];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let digits: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let confirm = format!("{PREFIX}{digits}");
        let path = directory.join(&confirm);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(ASKED)
            .open(&path)?;
        let challenge = Self { file, path };
        // An unusual umask could already have made it look confirmed.
        challenge
            .file
            .set_permissions(Permissions::from_mode(ASKED))?;
        Ok((challenge, Question { confirm }))
    }

    /// Looks at the open file, so nobody can put another one in its place.
    pub(super) fn is_confirmed(&self) -> bool {
        let mode = self.file.metadata().map(|file| file.mode() & 0o7777);
        mode.is_ok_and(|mode| mode == CONFIRMED)
    }
}

impl Drop for Challenge {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// What the client does. The name comes from the server, so it is checked: this
/// must never change anything but such a file of this user.
pub(super) fn confirm(directory: &Path, question: &Question, user: u32) -> io::Result<()> {
    let refused = || io::Error::from(io::ErrorKind::InvalidData);
    if !is_name(&question.confirm) {
        return Err(refused());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(directory.join(&question.confirm))?;
    let found = file.metadata()?;
    let ours = found.is_file() && found.uid() == user && found.len() == 0 && found.nlink() == 1;
    if !ours {
        return Err(refused());
    }
    file.set_permissions(Permissions::from_mode(CONFIRMED))
}

/// Removes what a killed server left behind. Call it only with the lock of the
/// directory held, so that no other server has a question open.
pub(super) fn remove_old(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_str().is_some_and(is_ours) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn is_ours(name: &str) -> bool {
    is_name(name) || spool::is_name(name)
}

fn is_name(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|digits| {
        let plain = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        digits.len() == 2 * RANDOM_BYTES && digits.bytes().all(plain)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::{protocol::current_user, Scratch};
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn only_a_changed_mode_confirms() {
        let scratch = Scratch::new();
        let user = current_user().unwrap();
        let (first, question) = Challenge::new(&scratch.0).unwrap();
        let (second, other) = Challenge::new(&scratch.0).unwrap();
        assert_ne!(question.confirm, other.confirm);
        assert!(!first.is_confirmed());
        confirm(&scratch.0, &question, user).unwrap();
        assert!(first.is_confirmed());
        // One answer is good for one question.
        assert!(!second.is_confirmed());

        // Another file under that name changes nothing.
        let path = scratch.0.join(&other.confirm);
        fs::remove_file(&path).unwrap();
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(CONFIRMED)).unwrap();
        assert!(!second.is_confirmed());
        drop((first, second));
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 0);
    }

    #[test]
    fn a_client_changes_nothing_but_such_a_file() {
        let scratch = Scratch::new();
        let user = current_user().unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o7777;
        let victim = scratch.0.join("victim");
        fs::write(&victim, "").unwrap();
        fs::set_permissions(&victim, Permissions::from_mode(0o644)).unwrap();
        let good = format!("{PREFIX}{}", "0a".repeat(RANDOM_BYTES));
        for name in [
            "victim".to_owned(),
            String::new(),
            PREFIX.to_owned(),
            format!("{PREFIX}../victim"),
            good.to_uppercase(),
            format!("{good}0"),
            format!("../{good}"),
        ] {
            let question = Question { confirm: name };
            let refused = confirm(&scratch.0, &question, user);
            assert!(refused.is_err(), "{}", question.confirm);
        }
        let question = Question {
            confirm: good.clone(),
        };
        let path = scratch.0.join(&good);
        // Missing, a link, not empty, and with a second name.
        assert!(confirm(&scratch.0, &question, user).is_err());
        symlink(&victim, &path).unwrap();
        assert!(confirm(&scratch.0, &question, user).is_err());
        fs::remove_file(&path).unwrap();
        fs::write(&path, "x").unwrap();
        assert!(confirm(&scratch.0, &question, user).is_err());
        fs::remove_file(&path).unwrap();
        fs::hard_link(&victim, &path).unwrap();
        assert!(confirm(&scratch.0, &question, user).is_err());
        assert_eq!(mode(&victim), 0o644);

        remove_old(&scratch.0);
        assert!(!path.exists());
        assert!(victim.exists());
    }
}
