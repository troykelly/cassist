// SPDX-License-Identifier: Apache-2.0
//! `player restore`, and what it tells the owner.

use super::{
    command::{folder_problem, is_name, show, shown},
    source::read,
    stopped::Stopped,
    Archive,
};
use crate::{
    lan::{PairedController, Permission},
    local_player::{
        identity::{
            self,
            restore::{pairings_of, Restore, Restored},
        },
        owner::{date, unix_now},
        protocol::current_user,
    },
};
use std::{
    ffi::OsString,
    fmt::Write,
    io,
    path::{Path, PathBuf},
};

/// 1 January 2026. A clock before this was never set.
const EARLIEST_CLOCK: u64 = 1_767_225_600;
const DAY: u64 = 24 * 60 * 60;

pub(in crate::local_player) fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    show(restore(args))
}

struct Options {
    state: Option<PathBuf>,
    with_pairings: Option<bool>,
    file: PathBuf,
}

fn options(mut args: impl Iterator<Item = OsString>) -> Option<Options> {
    let (mut state, mut with_pairings, mut file) = (None, None, None);
    while let Some(arg) = args.next() {
        let is_new = match arg.to_str() {
            Some("--state") => {
                let path = PathBuf::from(args.next()?);
                path.is_absolute() && state.replace(path).is_none()
            }
            Some("--with-pairings") => with_pairings.replace(true).is_none(),
            Some("--without-pairings") => with_pairings.replace(false).is_none(),
            _ => is_name(&arg) && file.replace(PathBuf::from(arg)).is_none(),
        };
        if !is_new {
            return None;
        }
    }
    Some(Options {
        state,
        with_pairings,
        file: file?,
    })
}

fn restore(args: impl Iterator<Item = OsString>) -> Result<String, String> {
    let options = options(args).ok_or(USAGE)?;
    // This process holds the key.
    nix::sys::prctl::set_dumpable(false).map_err(|_| refused("internal"))?;
    let owner = current_user().map_err(refused)?;
    let (archive, id) = read(&options.file, owner).map_err(refused)?;
    let (Some(state), Some(with_pairings)) = (&options.state, options.with_pairings) else {
        return Err(choices(&options.file, &archive));
    };
    let now = unix_now();
    if with_pairings && (now < EARLIEST_CLOCK || now.saturating_add(DAY) < archive.time) {
        return Err(refused("restore_clock_wrong"));
    }
    let listed = match &archive.content.pairings {
        Some(stored) if with_pairings => {
            let found = pairings_of(stored, &archive.content.key);
            let (listed, latest) = found.map_err(|error| refused(error.category()))?;
            let now = now.max(latest);
            let valid = |entry: &PairedController| entry.expires_at_unix_seconds > now;
            listed.into_iter().filter(valid).collect()
        }
        _ => Vec::new(),
    };
    let _stopped = Stopped::new().map_err(refused)?;
    let restored = Restore {
        key: &archive.content.key,
        certificate: &archive.content.certificate,
        pairings: archive
            .content
            .pairings
            .as_ref()
            .map(|bytes| bytes.as_slice()),
        with_pairings,
        id,
    }
    .run(state, owner)
    .map_err(|error: identity::Error| refused(error.category()))?;
    Ok(done(restored, with_pairings, &listed))
}

fn choices(file: &Path, archive: &Archive) -> String {
    let time = date(archive.time);
    format!(
        "\
This backup was made on {time} UTC:
{}
Nothing was changed yet. Use it only if the old player is gone: two players with
the same key cannot be told apart. If this file or the old computer was stolen,
do not use it: make a new key instead, see the player's guide.
Stop the player itself, and keep it stopped until this has ended. Then choose:
- Your devices work again at once. But a device that you removed after that day
  gets its access back:
  cassist-engine player restore --state FOLDER --with-pairings FILE
- Only the key comes back, and you pair every device again. Choose this after
  you lost a device:
  cassist-engine player restore --state FOLDER --without-pairings FILE
FOLDER is the state folder of the player, with its whole path. It must have no
key. To make a new one, run: mkdir -m 700 FOLDER
",
        shown(file)
    )
}

const START: &str = "\
Now start the player.
   With the installer's service: systemctl --user start cassist-player
";

fn done(restored: Restored, with_pairings: bool, listed: &[PairedController]) -> String {
    let mut text: String = match restored {
        Restored::Finished => "This key is in the folder already. Everything is done.\n".into(),
        Restored::FinishedWithoutPairings => "\
This key is in the folder already, but no pairings are there. Pair your devices
again. The pairings of the backup were not put back, because they can be older.
"
        .into(),
        Restored::Kept => "\
The key is back. There were pairings in the folder already, and they were kept.
To see them, start the player, and run: cassist-engine player paired
"
        .into(),
        Restored::FromBackup if !with_pairings => {
            "The key is back. Remove the player on each device, and pair it again.\n".into()
        }
        Restored::FromBackup if listed.is_empty() => "\
The key is back. The backup holds no pairing that is still valid, so pair your
devices again.
"
        .to_owned(),
        Restored::FromBackup => {
            let mut text = String::from("The key and these pairings are back:\n\n");
            for entry in listed {
                let access = if entry.permission == Permission::Control {
                    "control"
                } else {
                    "view only"
                };
                let paired = date(entry.paired_at_unix_seconds);
                let _ = writeln!(text, "ID {}, {access}, paired {paired} UTC", entry.number);
            }
            text.push_str(
                "\
\nIf you removed one of them after the backup, remove it again as soon as the
player runs. For ID 3, for example, run: cassist-engine player unpair 3
",
            );
            text
        }
    };
    text.push_str(START);
    text
}

const NOTHING: &str = "Nothing was restored.\n";

const USAGE: &str = "\
This command needs the file of a backup. To see what it holds and what you can
choose, run: cassist-engine player restore FILE
Nothing was restored.
";

fn refused(error: &str) -> String {
    let text = match error {
        "backup_file_missing" => "There is no file with this name.",
        "backup_file_unreadable" => {
            "\
This file cannot be read. It has to belong to you, and be a file, not a link to
one. Use the user who runs the player."
        }
        "backup_file_unknown" => "This is not a backup of a player. Choose another file.",
        "backup_file_newer" => {
            "\
This backup is from a newer version of the player. Install that version or a
newer one. Then run this again."
        }
        "backup_file_damaged" => "This backup is damaged. Use another copy of it, or another one.",
        "restore_key_exists" => {
            "\
There is another key in this folder already, and it is never replaced. Choose
another folder, or make a new one: mkdir -m 700 FOLDER"
        }
        "restore_folder_not_empty" => {
            "\
There is something else in this folder, so it is not the state folder of a
player. Nothing in it was changed. To make a new one, run: mkdir -m 700 FOLDER"
        }
        "restore_pairings_present" => {
            "\
There are pairings in this folder, and they would stay, also that of a lost
device. To keep them, choose --with-pairings. To drop them, run chmod 700
FOLDER, and rename its folder \"pairings\". Then run this again."
        }
        "restore_other_begun" => {
            "\
Another backup was not restored completely into this folder, or with the other
choice. Use that file and that choice. Or use a new folder: mkdir -m 700 FOLDER"
        }
        "restore_clock_wrong" => {
            "\
This computer's clock is not set, or is behind the time of the backup. So it is
unknown which pairings are still valid. Correct the date and time. If they are
right, choose --without-pairings."
        }
        "already_running" => {
            return format!(
                "\
The player runs. Stop the player itself, and keep it stopped until this has
ended.
With the installer's service: systemctl --user stop cassist-player
Otherwise: press Ctrl+C in the terminal where it runs.
The command \"player stop\" only ends the music and is not enough.
Then run this again.
{NOTHING}"
            )
        }
        "state_directory_missing" => {
            "The state folder does not exist. To make it, run: mkdir -m 700 FOLDER"
        }
        other => return format!("{}\n{NOTHING}", folder_problem(other)),
    };
    format!("{text}\n{NOTHING}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Option<(Option<PathBuf>, Option<bool>, PathBuf)> {
        options(args.iter().map(OsString::from))
            .map(|options| (options.state, options.with_pairings, options.file))
    }

    #[test]
    fn takes_each_option_once() {
        let file = || PathBuf::from("a");
        assert_eq!(parsed(&["a"]), Some((None, None, file())));
        for args in [
            &["--state", "/s", "--with-pairings", "a"][..],
            &["a", "--with-pairings", "--state", "/s"],
        ] {
            assert_eq!(parsed(args), Some((Some("/s".into()), Some(true), file())));
        }
        for args in [
            &[][..],
            &["a", "b"],
            &["--help"],
            &["--state", "relative", "a"],
            &["a", "--state"],
            &["--with-pairings", "--without-pairings", "a"],
        ] {
            assert_eq!(parsed(args), None, "{args:?}");
        }
    }

    #[test]
    fn every_refusal_fits_and_says_that_nothing_was_restored() {
        for error in [
            "backup_file_missing",
            "backup_file_unreadable",
            "backup_file_unknown",
            "backup_file_newer",
            "backup_file_damaged",
            "restore_key_exists",
            "restore_pairings_present",
            "restore_folder_not_empty",
            "restore_other_begun",
            "restore_clock_wrong",
            "already_running",
            "state_directory_missing",
            "state_directory_entered",
            "identity_unsafe_directory",
            "identity_no_space",
            "pairing_store_other_identity",
            "something_new",
        ] {
            let text = refused(error);
            assert!(text.ends_with(NOTHING), "{text}");
            assert!(!error.contains('_') || !text.contains(error), "{text}");
            assert!(text.lines().all(|line| line.len() <= 80), "{text}");
        }
    }
}
