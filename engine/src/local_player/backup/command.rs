// SPDX-License-Identifier: Apache-2.0
//! `player backup FILE`, and what it tells the owner.

use super::{spool::Spool, stopped::Stopped, target::Target, Archive};
use crate::local_player::{
    client::ask,
    identity::{self, export_stopped, restore::pairings_of},
    owner::{date, is_plain, lan_failed, state_problem, unix_now, NO_PLAYER, NO_RUNTIME},
    protocol::{current_user, socket_directory, LanAnswer, Request},
};
use std::{
    borrow::Cow,
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(in crate::local_player) fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    show(back_up(args))
}

pub(super) fn show(answer: Result<String, String>) -> io::Result<()> {
    let (text, result) = match answer {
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
    let args: Vec<_> = args.take(4).collect();
    let (state, file) = match args.as_slice() {
        [file] => (None, file),
        [option, state, file] if option == "--state" => (Some(state), file),
        _ => return Err(USAGE.into()),
    };
    if !is_name(file) || state.is_some_and(|state| !Path::new(state).is_absolute()) {
        return Err(USAGE.into());
    }
    let path = PathBuf::from(file);
    // This process sees the key when it checks the file.
    nix::sys::prctl::set_dumpable(false).map_err(|_| refused("internal"))?;
    let archive = match state {
        Some(state) => from_folder(&path, Path::new(state)).map_err(|error| refused(&error))?,
        None => from_player(&path).map_err(|(error, reason)| match reason {
            Some(reason) if error == "lan_failed" => failed_player(&reason),
            _ => refused(&error),
        })?,
    };
    Ok(made(&path, &archive))
}

/// A clock before this was never set.
pub(super) const EARLIEST_CLOCK: u64 = crate::BUILT;

pub(super) fn is_name(file: &OsString) -> bool {
    !file.is_empty() && !file.as_encoded_bytes().starts_with(b"-")
}

fn from_folder(path: &Path, state: &Path) -> Result<Archive, String> {
    let owner = current_user()?;
    let resolved = |path: &Path| std::fs::canonicalize(path).ok();
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty());
    let folder = resolved(folder.unwrap_or(Path::new(".")));
    let state_folder = resolved(state);
    if folder
        .zip(state_folder)
        .is_some_and(|(folder, state)| folder.starts_with(state))
    {
        return Err("backup_inside_state".into());
    }
    let stopped = Stopped::new()?;
    // First, so that the key is not read in vain.
    let target = Target::new(path)?;
    let time = unix_now();
    // A restore compares the clock with it.
    if time < EARLIEST_CLOCK {
        return Err("clock_not_set".into());
    }
    let (opened, content) =
        export_stopped(&stopped, state, owner).map_err(identity::Error::category)?;
    let archive = Archive { time, content };
    if let Some(stored) = &archive.content.pairings {
        pairings_of(stored, &archive.content.key).map_err(identity::Error::category)?;
    }
    let made = target.write(&archive.encode()?)?;
    // A backup without this note is as good.
    let pairings = made.content.pairings.as_ref();
    let _ = opened.note_backup(time, pairings.map(|bytes| bytes.as_slice()));
    Ok(made)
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
    let made = target.fill(&mut spool.file).map_err(plain)?;
    // A backup without this note is as good.
    let _ = ask(&Request::BackedUp { time: made.time });
    Ok(made)
}

/// A name that cannot control a terminal.
pub(super) fn shown(path: &Path) -> &str {
    let name = path.to_str().filter(|name| is_plain(name));
    name.unwrap_or("the file that you named")
}

fn made(path: &Path, archive: &Archive) -> String {
    format!(
        "\
The backup is made ({} UTC):
{}
It holds the player's secret key. Whoever can read it can pretend to be your
player. So keep it like a password, never in a shared or synced folder, and best
not only on this computer.
It holds the pairings of today. Make a new one after you pair or
remove a device.
Now you cannot open it, and neither can a program that the player limits. To
copy it, do this. FILE is the name above.
1. Stop the player itself. A pause is not enough: its programs still run then.
   With the installer's service: systemctl --user stop cassist-player
   Otherwise: press Ctrl+C in the terminal where it runs.
2. chmod 400 \"FILE\"
3. Copy it, with: cp \"FILE\" PLACE
4. chmod 000 \"FILE\"
   Do that with the copy too. A USB stick often cannot do it: then keep the
   whole stick like a password.
5. Start the player.
   With the installer's service: systemctl --user start cassist-player
To put it back one day, stop the player itself, and start with:
cassist-engine player restore FILE
",
        date(archive.time),
        shown(path)
    )
}

const NOT_MADE: &str = "No backup was made.\n";

const USAGE: &str = "\
This command needs the name of a new file. For example:
cassist-engine player backup \"$HOME/cassist-player.backup\"
If the player is stopped, it also needs its state folder, with the whole path:
cassist-engine player backup --state FOLDER \"$HOME/cassist-player.backup\"
No backup was made.
";

pub(super) const STOPPED: &str = "\
1. Stop the player itself.
   With the installer's service: systemctl --user stop cassist-player
   Otherwise: press Ctrl+C in the terminal where it runs.
   The command \"player stop\" only ends the music and is not enough.
2. Run: cassist-engine player backup --state FOLDER FILE
   FOLDER is the state folder of the player, with its whole path.
   FILE is the name of a new file.
3. Start the player.
   With the installer's service: systemctl --user start cassist-player";

fn failed_player(reason: &str) -> String {
    format!(
        "{}\nTo make a backup now:\n{STOPPED}\n{NOT_MADE}",
        lan_failed(reason)
    )
}

fn refused(error: &str) -> String {
    let text = match error {
        "backup_file_exists" => {
            "\
There is a file with this name already. Choose another name. If the file is left
over from a backup that was interrupted, delete it."
        }
        "backup_disk_in_memory" => {
            "\
This folder is kept only in memory, and is empty after a restart. Choose a
folder on a disk, such as your home folder."
        }
        "backup_folder_missing" => {
            "The folder for this file does not exist. Make it, or choose another one."
        }
        "backup_folder_refused" => "You may not make a file in this folder. Choose another one.",
        "backup_inside_state" => {
            "\
This file would be inside the player's state folder, and lost together with it.
Choose another folder."
        }
        "backup_disk_without_modes" => {
            "\
This disk cannot protect the file from other programs of yours. USB sticks and
memory cards often have such a file system (FAT or exFAT). Choose a folder on a
disk with an ordinary Linux file system, such as your home folder. It also
happens as root: run this as the user who runs the player."
        }
        "clock_not_set" | "identity_clock_wrong" => {
            "\
This computer's clock is not set. Correct the date and time.
Then run this again."
        }
        "backup_disk_full" => "The disk is full. Free some space there. Then run this again.",
        "backup_disk_failed" => "The file could not be written. Check that disk.",
        "backup_spool_not_in_memory" => {
            return format!(
                "\
The folder that XDG_RUNTIME_DIR names is not kept in memory on this system, so
the secret key could stay behind on a disk. Make the backup without the player:
{STOPPED}
{NOT_MADE}"
            )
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
that you removed. To see what is wrong, run: cassist-engine player paired
Then run this again."
        }
        "backup_not_made" | "timed_out" => {
            "The player did not make it in time. Wait a minute. Then run this again."
        }
        "lan_off" => {
            return format!(
                "\
Network control of this player is off, so it has no key open to back up.
If you used it before, make the backup without the player:
{STOPPED}
{NOT_MADE}"
            )
        }
        "not_running" | "wrong_user" => {
            return format!(
                "\
{NO_PLAYER}
If the player is stopped on purpose, run:
cassist-engine player backup --state FOLDER FILE
FOLDER is its state folder, with the whole path.
{NOT_MADE}"
            )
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
not make a file in the folder that XDG_RUNTIME_DIR names. It may be full.
Delete what you do not need there, but not its folder \"cassist\". Then run this
again."
        }
        "malformed_request" => {
            "\
The player did not understand this command. It may be an older version.
Restart the player. Then run this again."
        }
        "player_starting" => "The player is starting. Wait a few seconds. Then run this again.",
        "busy" | "request_timed_out" | "shutting_down" => {
            "The player is busy or stopping. Wait a few seconds. Then run this again."
        }
        "already_running" => {
            "\
The player runs. Then this command works without --state:
cassist-engine player backup FILE"
        }
        "identity_key_missing" => {
            "\
There is no key of a player in this folder. Check that it is the folder that the
option --state of the player names."
        }
        other => return format!("{}\n{NOT_MADE}", folder_problem(other)),
    };
    format!("{text}\n{NOT_MADE}")
}

/// What both commands say about the state folder and the runtime folder.
pub(super) fn folder_problem(error: &str) -> Cow<'static, str> {
    match error {
        "runtime_directory_missing" | "runtime_directory_refused" => NO_RUNTIME.into(),
        "restore_unfinished" => "\
A backup was not restored completely into this folder. Finish that first: run
\"cassist-engine player restore\" again, with the same file and the same options."
            .into(),
        "lan_lock_unavailable" => "\
Free some space in the folder that XDG_RUNTIME_DIR names, such as
/run/user/1000. Do not delete its folder \"cassist\". Then run this again."
            .into(),
        "state_directory_missing" => {
            "The state folder does not exist. Check its name. Is its disk connected?".into()
        }
        "state_directory_entered" => "\
Another program of yours is inside the state folder. Close that program, or
leave the folder in it (in a terminal, run: cd). Then run this again."
            .into(),
        "state_directory_unclear" => "\
It cannot be seen whether another program of yours is inside the state folder.
Log out and in again, or restart the computer. If the player starts by itself
then, stop it again. Then run this again."
            .into(),
        "state_directory_check_slow" => "\
The other programs of this computer could not be checked in time. Wait until the
computer is less busy. Then run this again."
            .into(),
        "state_directory_not_ready" | "identity_in_use" => "\
A program of an earlier player still runs. Restart this computer, which ends it.
If the player starts by itself then, stop it again. Then run this again."
            .into(),
        "state_directory_not_closed" => "\
The state folder cannot be closed to other programs of yours. Do not run this as
root. The folder has to be on a disk of this computer with an ordinary Linux
file system, such as ext4 or btrfs."
            .into(),
        other => state_problem(other).unwrap_or_else(|| {
            "Something went wrong. Wait a few seconds. Then run this again.".into()
        }),
    }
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
            "backup_disk_in_memory",
            "backup_disk_failed",
            "backup_inside_state",
            "already_running",
            "identity_key_missing",
            "identity_key_damaged",
            "restore_unfinished",
            "state_directory_missing",
            "state_directory_entered",
            "state_directory_unclear",
            "state_directory_check_slow",
            "state_directory_not_ready",
            "state_directory_not_closed",
            "runtime_directory_missing",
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
            "player_starting",
            "something_new",
        ] {
            let text = refused(error);
            assert!(text.ends_with(NOT_MADE), "{text}");
            assert!(!error.contains('_') || !text.contains(error), "{text}");
            assert!(text.lines().all(|line| line.len() <= 80), "{text}");
        }
    }

    #[test]
    fn takes_exactly_one_name() {
        let run = |args: &[&str]| back_up(args.iter().map(OsString::from));
        for args in [
            &[][..],
            &[""],
            &["--help"],
            &["a", "b"],
            &["--state", "relative", "a"],
        ] {
            assert_eq!(run(args), Err(USAGE.to_owned()));
        }
    }
}
