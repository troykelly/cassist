// SPDX-License-Identifier: Apache-2.0
//! `player restore`, and what it tells the owner.

use super::{
    command::{folder_problem, is_name, show, shown, EARLIEST_CLOCK},
    source::read,
    stopped::Stopped,
    Archive,
};
use crate::{
    lan::{last_used, PairedController, Permission},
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

const DAY: u64 = 24 * 60 * 60;
/// How far the time in the pairings may be ahead of the clock at a start.
const YEAR: u64 = 365 * DAY;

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
    // First, also if this only explains: the file can be read for a moment below, and
    // no helper of a player may run then.
    let stopped = Stopped::new().map_err(refused)?;
    let (archive, id) = read(&stopped, &options.file, owner).map_err(refused)?;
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
            let (listed, latest) = found.map_err(|error| refused(pairings_in_file(error)))?;
            // The next start would refuse such pairings.
            if latest > now.saturating_add(YEAR) {
                return Err(refused("pairing_stored_clock_ahead"));
            }
            let now = now.max(latest);
            let valid = |entry: &PairedController| entry.expires_at_unix_seconds > now;
            listed.into_iter().filter(valid).collect()
        }
        _ => Vec::new(),
    };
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
    .run(&stopped, state, owner)
    .map_err(|failed| match failed.is_begun {
        true => begun(failed.error.category()),
        false => refused(failed.error.category()),
    })?;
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
1. Stop the player itself: press Ctrl+C where it runs, or use
   systemctl --user stop cassist-player
   The command \"player stop\" only ends the music. Keep it stopped until the
   restore has ended.
2. Choose a state folder with no key in it, with its whole path. To make one:
   mkdir -m 700 FOLDER
3. Run one of these. FILE is the name above.
- The pairings come back. But a device that you removed after that day gets its
  access back. With a new address, enter it on each device (Home Assistant then
  needs Reconfigure and a new code):
  cassist-engine player restore --state FOLDER --with-pairings FILE
- Only the key comes back, and you pair every device again. Choose this after
  you lost a device:
  cassist-engine player restore --state FOLDER --without-pairings FILE
",
        shown(file)
    )
}

const START: &str = "\
Now start the player. FOLDER is the one that you restored into.
- With the installer's service, it finds the key only if FOLDER is
  ~/.local/state/cassist-player, or cassist-player in the folder that
  XDG_STATE_HOME names. Then run: systemctl --user start cassist-player
  If network control is off there, run the installer's command
  \"lan on --address ADDRESS\".
- Otherwise start it with --state FOLDER and --lan-address. If it had
  --lan-listener none, leave that out.
";

fn done(restored: Restored, with_pairings: bool, listed: &[PairedController]) -> String {
    let mut text: String = match restored {
        Restored::FinishedWithoutPairings => "\
This key is in the folder already, but no pairings are there. The pairings of
the backup were not put back: some may have been removed since. Once the player
runs, pair your devices again.
"
        .into(),
        Restored::Kept => "\
The key is back. There were pairings in the folder already, and they were kept.
Once the player runs, \"cassist-engine player paired\" lists them.
"
        .into(),
        Restored::FromBackup if !with_pairings => "\
The key is back. Once the player runs, remove the player on each device, and
pair it again.
"
        .into(),
        Restored::FromBackup if listed.is_empty() => "\
The key is back. The backup holds no pairing that is still valid. Once the
player runs, pair your devices again.
"
        .into(),
        Restored::Finished if listed.is_empty() => {
            "This key is in the folder already. Everything is done.\n".into()
        }
        Restored::Finished | Restored::FromBackup => {
            let mut text = match restored {
                Restored::Finished => String::from(
                    "\
This key is in the folder already. Everything is done. The backup holds these
pairings. Those in the folder can be newer:\n
",
                ),
                _ => String::from("The key and these pairings are back:\n\n"),
            };
            for entry in listed {
                let access = if entry.permission == Permission::Control {
                    "control"
                } else {
                    "view only"
                };
                let paired = date(entry.paired_at_unix_seconds);
                let used = date(last_used(
                    entry.paired_at_unix_seconds,
                    entry.expires_at_unix_seconds,
                ));
                let _ = writeln!(
                    text,
                    "ID {}, {access}, paired {paired} UTC, last used about {used} UTC",
                    entry.number
                );
            }
            text.push_str(
                "\
\nPairings made after the backup are not in it.
If you removed one of these after the backup, or just before it, check the list
of pairings as soon as the player runs, and remove it again. For ID 3, run:
cassist-engine player unpair 3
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

/// It stopped in the middle, so "Nothing was restored" would be wrong.
fn begun(error: &str) -> String {
    format!(
        "\
{}
The restore has begun, but not ended. Do not start the player yet. When the
problem above is solved, run the same command again, with the same file and the
same options. It goes on where it stopped.
",
        folder_problem(error)
    )
}

/// The pairings of the backup itself cannot be used.
fn pairings_in_file(error: identity::Error) -> &'static str {
    match error.category() {
        "pairing_store_unsupported_version" => "backup_pairings_newer",
        _ => "backup_pairings_damaged",
    }
}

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
        "backup_pairings_newer" => {
            "\
The pairings in this backup are from a newer version of the player. Install that
version or a newer one, and run this again. Or choose --without-pairings: the
key comes back, and you pair every device again."
        }
        "backup_pairings_damaged" => {
            "\
The pairings in this backup are damaged. Use another copy of it, or another one.
Or choose --without-pairings: the key comes back, and you pair every device
again."
        }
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
FOLDER, and rename its folder \"pairings\" to an unused name. Then run this again."
        }
        "pairing_store_damaged"
        | "pairing_store_too_large"
        | "pairing_store_invalid_identity"
        | "pairing_store_unsupported_version"
        | "pairing_store_unsafe_file"
        | "pairing_store_other_identity" => {
            "\
The pairings in this folder cannot be used: they are damaged, or belong to
another key or version. They are not overwritten. Restore into a new folder
instead: mkdir -m 700 FOLDER"
        }
        "restore_other_begun" => {
            "\
Another backup was not restored completely into this folder, or with the other
choice. Use that file and that choice. Or use a new folder: mkdir -m 700 FOLDER"
        }
        "pairing_stored_clock_ahead" => {
            "\
The time in these pairings is far ahead of this computer's clock, so no player
would accept them. If the date and time here are wrong, correct them and
run this again. If they are right, choose --without-pairings."
        }
        "restore_clock_wrong" => {
            "\
This computer's clock is not set, or is behind the time of the backup. So it is
unknown which pairings are still valid. Correct the date and time, and
run this again. If they are right, choose --without-pairings."
        }
        "already_running" => {
            return format!(
                "\
The player runs. This command opens the file of the backup, and a program that
the player runs could read it then. Stop the player itself, and keep it stopped
until this has ended.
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
    fn an_unfinished_restore_does_not_say_that_nothing_was_done() {
        for error in [
            "identity_no_space",
            "identity_unavailable",
            "state_directory_entered",
        ] {
            let text = begun(error);
            assert!(
                !text.contains(NOTHING) && text.contains("not ended"),
                "{text}"
            );
            assert!(text.lines().all(|line| line.len() <= 80), "{text}");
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
            "backup_pairings_newer",
            "backup_pairings_damaged",
            "restore_key_exists",
            "restore_pairings_present",
            "restore_folder_not_empty",
            "restore_other_begun",
            "restore_clock_wrong",
            "pairing_stored_clock_ahead",
            "already_running",
            "state_directory_missing",
            "state_directory_entered",
            "identity_unsafe_directory",
            "identity_no_space",
            "pairing_store_other_identity",
            "pairing_store_damaged",
            "something_new",
        ] {
            let text = refused(error);
            assert!(text.ends_with(NOTHING), "{text}");
            assert!(!error.contains('_') || !text.contains(error), "{text}");
            assert!(text.lines().all(|line| line.len() <= 80), "{text}");
        }
    }
}
