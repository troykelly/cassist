// SPDX-License-Identifier: Apache-2.0
//! `player backup FILE`, and what it tells the owner.

use super::{spool::Spool, target::Target, Archive};
use crate::local_player::{
    client::ask,
    owner::{date, is_plain, lan_failed, NO_PLAYER, NO_RUNTIME},
    protocol::{socket_directory, LanAnswer, Request},
};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(in crate::local_player) fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (text, result) = match back_up(args) {
        Ok(text) => (text, Ok(())),
        Err(text) => (text, Err(io::ErrorKind::Other.into())),
    };
    // Nobody may be listening. The exit status still tells.
    let _ = match result {
        Ok(()) => io::stdout().write_all(text.as_bytes()),
        Err(_) => io::stderr().write_all(text.as_bytes()),
    };
    result
}

fn back_up(args: impl Iterator<Item = OsString>) -> Result<String, String> {
    // One more than it takes is enough to refuse it.
    let args: Vec<_> = args.take(2).collect();
    let [file] = args.as_slice() else {
        return Err(USAGE.into());
    };
    if file.is_empty() || file.as_encoded_bytes().starts_with(b"-") {
        return Err(USAGE.into());
    }
    let path = PathBuf::from(file);
    // This process sees the key when it checks the file.
    nix::sys::prctl::set_dumpable(false).map_err(|_| refused("internal"))?;
    let archive = from_player(&path).map_err(|(error, reason)| match reason {
        Some(reason) if error == "lan_failed" => format!("{}\n{NOT_MADE}", lan_failed(&reason)),
        _ => refused(&error),
    })?;
    Ok(made(&path, &archive))
}

type Failure = (String, Option<String>);

fn from_player(path: &Path) -> Result<Archive, Failure> {
    let plain = |error: &str| (error.to_owned(), None);
    let directory = socket_directory(false).map_err(plain)?;
    let target = Target::new(path).map_err(plain)?;
    let mut spool = Spool::new(&directory).map_err(plain)?;
    let request = Request::Backup {
        file: spool.name.clone(),
    };
    let answer = ask(&request).map_err(plain)?;
    if let Some(error) = answer.error {
        return Err((error, answer.reason));
    }
    if !matches!(answer.lan, Some(LanAnswer::Backup {})) {
        return Err(plain("invalid_response"));
    }
    target.fill(&mut spool.file).map_err(plain)
}

fn made(path: &Path, archive: &Archive) -> String {
    // A name can hold characters that control a terminal.
    let name = path.to_str().filter(|name| is_plain(name));
    let name = name.unwrap_or("the file that you named");
    format!(
        "\
The backup is made ({} UTC): {name}
It holds the player's secret key. Whoever can read it can pretend to be your
player. So keep it like a password, never in a shared or synced folder, and best
not only on this computer.
Nobody can open it now, not even you. To copy it:
1. Run: chmod 400 FILE
2. Copy it.
3. Run on both files: chmod 000 FILE
",
        date(archive.time)
    )
}

const NOT_MADE: &str = "No backup was made.\n";

const USAGE: &str = "\
This command needs the name of a new file. For example:
cassist-engine player backup \"$HOME/cassist-player.backup\"
";

fn refused(error: &str) -> String {
    let text = match error {
        "backup_file_exists" => "There is a file with this name already. Choose another name.",
        "backup_folder_missing" => "The folder for this file does not exist.",
        "backup_folder_refused" => "You may not make a file in this folder. Choose another one.",
        "backup_disk_without_modes" => {
            "\
This disk cannot protect the file from other programs of yours. USB sticks and
memory cards often have such a file system (FAT or exFAT). Root cannot make a
backup either. Choose a folder on a disk with an ordinary Linux file system,
such as your home folder."
        }
        "backup_disk_full" => "The disk is full. Free some space there. Then run this again.",
        "backup_disk_failed" => "The file could not be written. Check that disk.",
        "backup_spool_not_in_memory" => {
            "\
The folder that XDG_RUNTIME_DIR names is not kept in memory on this system, so
the secret key could stay behind on a disk."
        }
        "backup_spool_failed" => {
            "\
No file could be made in the folder that XDG_RUNTIME_DIR names, such as
/run/user/1000. It may be full. Delete what you do not need there, but not its
folder \"cassist\". Then run this again."
        }
        "backup_pairings_not_saved" => {
            "\
The player could not save its pairings, so the backup could bring back a device
that you removed. To see what is wrong, run: cassist-engine player paired"
        }
        "backup_not_made" | "timed_out" => {
            "The player did not make it in time. Wait a minute. Then run this again."
        }
        "not_running" | "wrong_user" => NO_PLAYER,
        "runtime_directory_missing" | "runtime_directory_refused" => NO_RUNTIME,
        "lan_off" => {
            "\
Network control of this player is off. Then it has no key open that it could
back up."
        }
        "lan_starting" => "The player is still starting. Wait a few seconds. Then run this again.",
        "owner_not_confirmed" => {
            "\
The player could not make sure that this command comes from you.
Run it in a normal terminal of the user who started the player, on the same
computer and outside any container."
        }
        "confirmation_unavailable" => {
            "\
The player could not check that this command comes from you, because it could
not make a file in the folder that XDG_RUNTIME_DIR names. It may be full."
        }
        "malformed_request" => {
            "\
The player did not understand this command. It may be an older version.
Restart the player. Then run this again."
        }
        "busy" | "request_timed_out" | "shutting_down" => {
            "The player is busy or stopping. Wait a few seconds. Then run this again."
        }
        _ => "Something went wrong. Wait a few seconds. Then run this again.",
    };
    format!("{}\n{NOT_MADE}", text.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_fits_and_says_that_nothing_was_made() {
        for error in [
            "backup_file_exists",
            "backup_folder_missing",
            "backup_folder_refused",
            "backup_disk_without_modes",
            "backup_disk_full",
            "backup_disk_failed",
            "backup_spool_not_in_memory",
            "backup_spool_failed",
            "backup_pairings_not_saved",
            "backup_not_made",
            "not_running",
            "lan_off",
            "lan_starting",
            "owner_not_confirmed",
            "confirmation_unavailable",
            "malformed_request",
            "busy",
            "something_new",
        ] {
            let text = refused(error);
            assert!(text.ends_with(NOT_MADE), "{text}");
            assert!(!text.contains(error), "{text}");
            assert!(text.lines().all(|line| line.len() <= 80), "{text}");
        }
    }

    #[test]
    fn takes_exactly_one_name() {
        let run = |args: &[&str]| back_up(args.iter().map(OsString::from));
        for args in [&[][..], &[""], &["--help"], &["a", "b"]] {
            assert_eq!(run(args), Err(USAGE.to_owned()));
        }
    }
}
