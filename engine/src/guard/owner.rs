// SPDX-License-Identifier: Apache-2.0
//! `pair`, `paired` and `unpair`: what they print for the owner.
//!
//! The owner need not be an expert. Each text says what happened and what to do
//! next, and nothing that this command cannot know.

use super::{
    client::ask,
    lan::NOT_FIRST,
    protocol::{LanAnswer, LanReport, PairCode, PairingEntry, RemovalSave, RemovedEntry, Request},
};
use crate::lan::{GrantId, NoAccess, Permission};
use std::{
    borrow::Cow,
    collections::HashSet,
    ffi::OsString,
    fmt::Write as _,
    io::{self, Write as _},
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

pub(crate) const NO_PLAYER: &str = "\
No player is running for this user.
Start the player, or run this as the user who started it.";
pub(crate) const NO_RUNTIME: &str = "\
This command cannot look for a player: this login has no private runtime folder.
Log in directly as the user who started the player, without sudo or su.
Then run this again.";
const UNUSABLE: &str = "\
The player gave no answer that this command can use.
It may have stopped, or it may be another version than this command.
To check the player, run: cassist-engine player status";
const REMOVAL_UNKNOWN: &str = "\
It is not known whether the pairing was removed.
To check, run: cassist-engine player paired";
const RESTART: &str = "Then restart the player.";
/// For the installation, which shows the code of the first browser.
const FIRST_SETUP: &str = "--first-setup";
const NOT_FIRST_SETUP: &str = "\
Devices were paired here before, so this is not the first set-up. No code was made.
For a code that may also change the setup, run:
cassist-engine player pair --browser --setup";
/// The installation tells this from every other failure, which is 1.
const NOT_FIRST_EXIT: i32 = 3;

#[derive(Clone, Copy)]
pub(crate) enum Command {
    Pair,
    Paired,
    Unpair,
}

impl Command {
    pub(crate) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "pair" => Self::Pair,
            "paired" => Self::Paired,
            "unpair" => Self::Unpair,
            _ => return None,
        })
    }

    fn request(self, args: impl Iterator<Item = OsString>) -> Result<Request, String> {
        // One more than any command takes is enough to refuse it.
        let args: Option<Vec<_>> = args.take(3).map(|arg| arg.into_string().ok()).collect();
        let args = args.unwrap_or_else(|| vec![String::new()]);
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        let pair = |right| Request::Pair { right };
        let browser = |right, first_only| Request::PairBrowser { right, first_only };
        match (self, args.as_slice()) {
            (Self::Pair, []) => Ok(pair(Permission::Control)),
            (Self::Pair, ["--view-only"]) => Ok(pair(Permission::Read)),
            (Self::Pair, ["--setup"]) => Ok(pair(Permission::Setup)),
            (Self::Pair, ["--browser"]) => Ok(browser(Permission::Control, false)),
            (Self::Pair, ["--browser", "--view-only"]) => Ok(browser(Permission::Read, false)),
            (Self::Pair, ["--browser", "--setup"]) => Ok(browser(Permission::Setup, false)),
            (Self::Pair, ["--browser", FIRST_SETUP]) => Ok(browser(Permission::Setup, true)),
            (Self::Pair, _) => Err("\
This command does not take these options. Run one of these:
cassist-engine player pair
cassist-engine player pair --view-only
cassist-engine player pair --setup
With --setup, the device can also change the setup and remove other devices.
For a web browser, put --browser before the other option:
cassist-engine player pair --browser
cassist-engine player pair --browser --setup"
                .into()),
            (Self::Paired, []) => Ok(Request::Paired {}),
            (Self::Paired, _) => Err("\
This command takes no options. Run:
cassist-engine player paired"
                .into()),
            // A whole grant ID can begin with a dash.
            (Self::Unpair, [id]) if short_id(id) || GrantId::parse(id).is_ok() => {
                Ok(Request::Unpair {
                    pairing: (*id).into(),
                })
            }
            (Self::Unpair, _) => Err("\
This command takes one ID from the list of pairings. To see the list, run:
cassist-engine player paired
To remove the pairing with ID 3, for example, run:
cassist-engine player unpair 3"
                .into()),
        }
    }
}

fn short_id(id: &str) -> bool {
    (1..=10).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_digit())
}

pub(crate) fn run(command: Command, args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let failure = match carry_out(command, args) {
        // In one write and with its last newline, so that the buffer of standard
        // output keeps no copy of a code.
        Ok(Said { text, aside }) => {
            let _ = io::stderr().write_all(aside.as_bytes());
            let mut stdout = io::stdout().lock();
            match stdout
                .write_all(text.as_bytes())
                .and_then(|()| stdout.flush())
            {
                Ok(()) => return Ok(()),
                Err(_) => "The answer could not be shown. Run this again.".into(),
            }
        }
        Err(text) => text,
    };
    // Nobody may be listening. The exit status still tells.
    let _ = io::stderr().write_all(format!("{failure}\n").as_bytes());
    if failure == NOT_FIRST_SETUP {
        // The installation goes on after this one, as after a success.
        std::process::exit(NOT_FIRST_EXIT);
    }
    Err(io::ErrorKind::Other.into())
}

/// What a command that succeeded prints.
struct Said {
    /// On standard output. It can hold a code.
    text: Zeroizing<String>,
    /// On standard error, without the code. For a program that reads the output.
    aside: String,
}

/// What to print, or the reason for standard error.
fn carry_out(command: Command, args: impl Iterator<Item = OsString>) -> Result<Said, String> {
    let request = command.request(args)?;
    // This process will hold the code, and a helper of the player could read the
    // memory of another program of this user.
    let gives_code = matches!(request, Request::Pair { .. } | Request::PairBrowser { .. });
    if gives_code && nix::sys::prctl::set_dumpable(false).is_err() {
        return Err(refused(command, "internal"));
    }
    // The answer to `unpair` has only the ID. This tells which one it was. If it
    // fails, the removal must still be tried.
    let before = match &request {
        Request::Unpair { .. } => match ask(&Request::Paired {}).map(|response| response.lan) {
            Ok(Some(LanAnswer::Paired { pairings, .. })) => pairings,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    let response = match ask(&request) {
        Ok(response) => response,
        Err(error) => return Err(refused(command, error)),
    };
    if let Some(error) = &response.error {
        return Err(match &response.reason {
            Some(reason) if error == "lan_failed" => lan_failed(reason),
            _ => refused(command, error),
        });
    }
    let now = unix_now();
    let mut aside = String::new();
    let text = match (&request, response.lan) {
        (
            Request::Pair { right },
            Some(LanAnswer::Pair {
                address,
                code,
                expires_in_seconds,
                new_key,
            }),
        ) if is_address(&address) => {
            pair_text(*right, &address, &code, expires_in_seconds, new_key)
        }
        (
            Request::PairBrowser { right, first_only },
            Some(LanAnswer::PairBrowser {
                address,
                code,
                expires_in_seconds,
                fingerprint,
                full,
            }),
        ) if is_address(&address) && is_short_code(code.reveal()) => {
            let warning = browser_warning(&address, fingerprint.as_deref());
            if *first_only {
                aside = first_text(&address, expires_in_seconds, &warning);
                format!("{}\n", code.reveal())
            } else {
                if full {
                    aside = NO_NEW_BROWSER.into();
                }
                browser_text(*right, &address, &code, expires_in_seconds, &warning)
            }
        }
        (
            Request::Paired {},
            Some(LanAnswer::Paired {
                pairings,
                health,
                removed,
                was_off_since,
            }),
        ) => paired_text(&pairings, &removed, was_off_since, &health, now),
        (
            Request::Unpair { pairing },
            Some(LanAnswer::Unpair {
                number,
                found,
                saved,
            }),
        ) => {
            let entry = before.iter().find(|entry| Some(entry.number) == number);
            let which = entry.map(|entry| describe(entry, now));
            unpair_text(pairing, number, which, found, &saved)?
        }
        _ => return Err(refused(command, "invalid_response")),
    };
    let text = Zeroizing::new(text);
    Ok(Said { text, aside })
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

/// `https://ADDRESS:PORT`, which cannot control a terminal.
fn is_address(address: &str) -> bool {
    address
        .strip_prefix("https://")
        .is_some_and(|rest| rest.parse::<std::net::SocketAddr>().is_ok())
}

/// Whether a name cannot control a terminal, or hide a part of itself.
pub(crate) fn is_plain(name: &str) -> bool {
    let hides = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    !name.chars().any(|c| c.is_control() || hides(c))
}

/// A name that this version does not know, safe to print.
fn unknown(name: &str) -> &str {
    let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_';
    if (1..=64).contains(&name.len()) && name.bytes().all(plain) {
        name
    } else {
        "a name that cannot be shown"
    }
}

/// As `XXXX-XXXX`, so that a program can rely on it.
fn is_short_code(code: &str) -> bool {
    let plain = |byte: &u8| byte.is_ascii_uppercase() || byte.is_ascii_digit();
    let (first, second) = code.split_once('-').unwrap_or_default();
    [first, second]
        .iter()
        .all(|half| half.len() == 4 && half.bytes().all(|byte| plain(&byte)))
}

fn may(right: Permission) -> &'static str {
    match right {
        Permission::Read => "It cannot control the player.\n",
        Permission::Control => "It can also control the player.\n",
        Permission::Setup => {
            "It can also control the player, change the whole setup, pair other devices and\n\
             remove them.\n"
        }
    }
}

fn minutes(seconds: u64) -> String {
    match seconds {
        0..=119 => format!("{seconds} seconds"),
        _ => format!("{} minutes", seconds / 60),
    }
}

/// The sentence that every Cassist program shows, word for word, with the certificate
/// that this computer made. This is a place that nobody in the network can fake.
fn browser_warning(address: &str, fingerprint: Option<&str>) -> String {
    let mut text = format!(
        "\
Your browser will probably warn you, because it cannot check that this is really
your Cassist. Continue only if you are at home, trust the people in your network,
and the address is exactly {address}.
Then look for “Advanced” or “Show Details”, then “Proceed”,
“Continue” or “visit this website”.
"
    );
    if let Some(fingerprint) = fingerprint.filter(|text| is_fingerprint(text)) {
        let _ = write!(
            text,
            "To be sure, compare the SHA-256 fingerprint of the certificate:\n{fingerprint}\n"
        );
    }
    text
}

const NO_NEW_BROWSER: &str = "\
There is no free place for another device: 32 are paired. Only a browser that is
paired already can use this code. For a new one, remove a device first. To see the
list, run: cassist-engine player paired
";

const OWN_CODE_ONLY: &str = "Type a code only if you have just made one yourself.\n";

/// Beside the code of the first set-up, which stands alone on standard output.
fn first_text(address: &str, expires_in_seconds: u64, warning: &str) -> String {
    format!(
        "\
This code lets the first browser change everything, also the setup. Do not share it.
Open {address} in a browser at home, and enter the code there.
The code works once, within {}.
{OWN_CODE_ONLY}
{warning}",
        minutes(expires_in_seconds)
    )
}

fn browser_text(
    right: Permission,
    address: &str,
    code: &PairCode,
    expires_in_seconds: u64,
    warning: &str,
) -> String {
    // Room for everything, so that growing leaves no copy of the code behind.
    let mut text = String::with_capacity(4 * 1024);
    for part in [
        "\
A browser that you pair sees the names of your music folders and files, and what
plays.
",
        may(right),
        "A pairing ends after about 90 days without use.\n\nOpen this address in the browser:\n\n",
        address,
        "\n\n",
        warning,
        "\nThen enter this code:\n\n",
        code.reveal(),
        "\n\nThe code works once, within ",
        &minutes(expires_in_seconds),
        ". It ends the browser code before it.\nDo not share it with anyone else.\n",
        OWN_CODE_ONLY,
    ] {
        text.push_str(part);
    }
    text
}

fn pair_text(
    right: Permission,
    address: &str,
    code: &PairCode,
    expires_in_seconds: u64,
    new_key: bool,
) -> String {
    // Room for everything, so that growing leaves no copy of the code behind.
    let mut text = String::with_capacity(4 * 1024);
    text.push_str(
        "A device that you pair sees the names of your music folders and files, and the\n\
         title, artist and album in each file that plays. If you connected a\n\
         music server, it also sees the titles there.\n",
    );
    text.push_str(may(right));
    text.push_str("A pairing ends after about 90 days without use.\n\n");
    if new_key {
        text.push_str(
            "\
The player has no record of an earlier pairing. That is normal the first time.
If you paired devices before, check that the player was started with its old
state folder. If that folder is lost, pair those devices again.

",
        );
    }
    text.push_str("Enter this address on the device:\n\n");
    text.push_str(address);
    text.push_str("\n\nThen enter this code. It is one code, even if it fills several lines:\n\n");
    text.push_str(code.reveal());
    text.push_str("\n\nThe code works once, within ");
    text.push_str(&minutes(expires_in_seconds));
    text.push_str(". Do not share it with anyone else.\n");
    text
}

fn paired_text(
    pairings: &[PairingEntry],
    removed: &[RemovedEntry],
    was_off_since: Option<u64>,
    health: &[String],
    now: u64,
) -> String {
    let mut text = String::new();
    if pairings.is_empty() {
        text.push_str("No device is paired.\nTo pair one, run: cassist-engine player pair\n");
    } else {
        text.push_str("Pairings, newest first:\n\n");
        let width = |entry: &PairingEntry| entry.number.to_string().len();
        let width = pairings.iter().map(width).max().unwrap_or(0).max(2);
        let named = pairings.iter().any(|entry| !entry.name.is_empty());
        let mut row = |id: &str, access: &str, paired: &str, used: &str, ends: &str, name: &str| {
            let line =
                format!("{id:<width$}  {access:<9}  {paired:<31}  {used:<15}  {ends:<17}  {name}");
            text.push_str(line.trim_end());
            text.push('\n');
        };
        let name = if named { "Name" } else { "" };
        row("ID", "Access", "Paired", "Last used", "Ends", name);
        for entry in pairings {
            let paired = match entry.paired_at {
                0 => "unknown".into(),
                time => dated(&age(time, now), time),
            };
            let used = match (entry.used, entry.last_used) {
                (false, _) => "never".into(),
                (true, Some(time)) => used(time, now),
                (true, None) => "unknown".into(),
            };
            let ends = match entry.no_access {
                None => remaining(entry.ends_after_days),
                Some(_) => "no access now".into(),
            };
            row(
                &entry.number.to_string(),
                access(entry.right),
                &paired,
                &used,
                &ends,
                // It came from this user's player, but a terminal must be safe in any case.
                Some(entry.name.as_str())
                    .filter(|name| is_plain(name))
                    .unwrap_or_default(),
            );
        }
        if pairings
            .iter()
            .any(|entry| entry.no_access == Some(NoAccess::LimitUnknown))
        {
            text.push_str(
                "\nThis version of Cassist does not know what some devices may use. They have no\n\
                 access. The newest version of Cassist helps. Nothing has to be paired again.\n",
            );
        }
        text.push_str(
            "\nA pairing ends after about 90 days without use. Of a time in which the player is\n\
             off, at most 7 days count. The dates are as far as known: they are wrong if the\n\
             clock of this computer was wrong then.\n\
             A lost device keeps its access until you remove it.\n\n",
        );
        if named {
            text.push_str("Each device chose its name itself.\n");
        }
        for entry in pairings.iter().filter(|entry| entry.latest_code) {
            let number = entry.number;
            let _ = writeln!(text, "ID {number} was paired with the newest code.");
        }
        let first = pairings[0].number;
        let _ = writeln!(
            text,
            "To remove a pairing, use its ID. For ID {first}, run:\n\
             cassist-engine player unpair {first}"
        );
    }
    if !removed.is_empty() {
        text.push_str(
            "\nRemoved, but not saved yet. They have no access now. After a restart they could\n\
             come back:\n",
        );
        for entry in removed {
            let name = Some(entry.name.as_str()).filter(|name| is_plain(name));
            let line = format!("ID {}  {}", entry.number, name.unwrap_or_default());
            let _ = writeln!(text, "{}", line.trim_end());
        }
    }
    if let Some(since) = was_off_since {
        let _ = writeln!(
            text,
            "\nBy the clock, Cassist was off since {}. If you put back an old copy\n\
             of its folder, check this list: devices that you removed since then can be back.",
            date(since)
        );
    }
    for name in health {
        // The text about the restart covers this.
        if name == "unsaved_removal" && health.iter().any(|name| name == "restart_needed") {
            continue;
        }
        text.push('\n');
        text.push_str(&health_text(name));
        text.push('\n');
    }
    text
}

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// Whole units only, rounded down. `None` for less than a minute.
fn span(seconds: u64) -> Option<String> {
    let (count, unit) = match seconds {
        DAY.. => (seconds / DAY, "day"),
        HOUR.. => (seconds / HOUR, "hour"),
        MINUTE.. => (seconds / MINUTE, "minute"),
        _ => return None,
    };
    let plural = if count == 1 { "" } else { "s" };
    Some(format!("{count} {unit}{plural}"))
}

fn age(time: u64, now: u64) -> String {
    match now.checked_sub(time).map(span) {
        Some(Some(span)) => format!("{span} ago"),
        Some(None) => "just now".into(),
        // The clock was ahead then, or is behind now.
        None => "in the future".into(),
    }
}

/// Whole days only, because the time of the last use is no more exact.
pub(crate) fn used(time: u64, now: u64) -> String {
    match now.checked_sub(time) {
        Some(0..DAY) => "in the last day".into(),
        _ => age(time, now),
    }
}

/// Whole days without a use.
fn remaining(days: u64) -> String {
    match days {
        0 => "in under a day".into(),
        1 => "in 1 day".into(),
        _ => format!("in {days} days"),
    }
}

fn dated(relative: &str, time: u64) -> String {
    format!("{relative} ({} UTC)", date(time))
}

/// The date in UTC, such as `2026-12-22`.
pub(crate) fn date(unix_seconds: u64) -> String {
    // The last second of the year 9999.
    if unix_seconds > 253_402_300_799 {
        return "unknown date".into();
    }
    // The method is `civil_from_days` by Howard Hinnant, given to the public domain:
    // https://howardhinnant.github.io/date_algorithms.html
    // Years begin in March here, so that a leap day comes last. An era has 400.
    let days = unix_seconds / DAY + 719_468;
    let day = days % 146_097;
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + days / 146_097 * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

pub(crate) fn access(right: Permission) -> &'static str {
    match right {
        Permission::Read => "view only",
        Permission::Control => "control",
        Permission::Setup => "setup",
    }
}

fn describe(entry: &PairingEntry, now: u64) -> String {
    if entry.paired_at == 0 {
        return access(entry.right).to_owned();
    }
    let (age, date) = (age(entry.paired_at, now), date(entry.paired_at));
    format!("{}, paired {age}, {date} UTC", access(entry.right))
}

fn health_text(name: &str) -> Cow<'static, str> {
    Cow::Borrowed(match name {
        "unsaved_removal" => {
            "\
A removed device has no access now, but that is not saved yet. After a restart it
could come back. The player tries again about every minute. If this note stays,
check the disk, and run the unpair command again with the ID that you removed."
        }
        "storage_full" => {
            "\
The disk was full when the pairings were last saved.
Free some space on the disk with the player's state folder."
        }
        "save_failed" => {
            "\
The pairings could not be saved the last time.
Check the disk with the player's state folder."
        }
        "storage_slow" => {
            "\
The player is still saving, and the disk takes long to answer.
Run this again in a minute. If this note stays, check the disk."
        }
        "restart_needed" => {
            "\
Pairings can no longer be saved. A removed device may be paired again later.
Restart the player, check this list, and remove devices again if needed."
        }
        "address_changed" => {
            "\
The address of this player was changed. The pairings are still valid. If a device
still uses the old address, enter the new one there, or pair it again.
To see the address, run: cassist-engine player status
Home Assistant asks for a new code too: select Reconfigure there."
        }
        "pairing_no_place" => {
            "\
There is no free place for another device: 32 are paired.
To pair another one, remove a pairing first."
        }
        "pairing_failed" => {
            "\
The player could not finish the last pairing.
To try again with a new code, run: cassist-engine player pair"
        }
        other => {
            return format!(
                "The player reports something this command does not know: {}",
                unknown(other)
            )
            .into()
        }
    })
}

/// The text for standard output if the removal is saved, or else the error.
fn unpair_text(
    given: &str,
    number: Option<u32>,
    which: Option<String>,
    found: bool,
    saved: &RemovalSave,
) -> Result<String, String> {
    // Always so for a number that was never given out. It may be a typing error,
    // so do not say that it was ever paired.
    if !found && number.is_none() && matches!(saved, RemovalSave::RemovedBefore) {
        return Err("\
There is no pairing with this ID. Nothing was removed.
To see the pairings, run: cassist-engine player paired"
            .into());
    }
    let id = number.map_or_else(|| given.to_owned(), |number| number.to_string());
    let which = which.map_or_else(String::new, |which| format!(" ({which})"));
    let is_saved = matches!(saved, RemovalSave::Saved);
    let done = match (found, number) {
        // Only the word waits for the disk. The access has ended in any case.
        (true, Some(_)) if is_saved => format!("Pairing {id}{which} is removed."),
        (true, Some(_)) => format!("Pairing {id}{which} has no access now."),
        // The grant ID of a code that nobody has used.
        (true, None) => "This code can no longer be used.".into(),
        // Removed, ended, or never paired as its save failed: nobody knows.
        (false, Some(_)) => format!("No device is paired with ID {id}."),
        // A whole grant ID, which the player keeps no trace of.
        (false, None) => "No device is paired with this ID.".into(),
    };
    let again = format!("cassist-engine player unpair {id}");
    let problem = match saved {
        RemovalSave::Saved => return Ok(format!("{done}\nThis is saved.\n")),
        RemovalSave::NotSaved => format!(
            "\
But that is not saved yet. After a restart it could come back. The player tries
again about every minute. To try at once, run this again:
{again}
If that does not help, this shows more: cassist-engine player paired"
        ),
        RemovalSave::StillSaving => format!(
            "\
But that is not saved yet. The player is still saving it. After a restart it could
come back. To check that it is saved, run this again:
{again}"
        ),
        RemovalSave::DirectoryReplaced => format!(
            "\
But that is not saved for sure. After a restart it could come back: the player's
state folder was replaced, or could not be checked. Check that folder. Then run
this again:
{again}"
        ),
        RemovalSave::RemovedBefore => "\
Nothing was removed now.
To see the pairings, run: cassist-engine player paired"
            .into(),
        RemovalSave::Unknown(name) => format!(
            "\
The player's answer about saving this is new to this command: {}
So it is not known whether this is saved.
To see the pairings, run: cassist-engine player paired",
            unknown(name)
        ),
    };
    Err(format!("{done}\n{problem}"))
}

/// Why there is no answer to this command.
fn refused(command: Command, error: &str) -> String {
    let text: String = match error {
        // The last one: something else answers there, and not this user's player.
        "not_running" | "wrong_user" => return NO_PLAYER.into(),
        NOT_FIRST => return NOT_FIRST_SETUP.into(),
        "pairing_now" => {
            return "\
Another device is being paired just now. No code was made.
Wait a few seconds. Then run this again."
                .into()
        }
        "runtime_directory_missing" | "runtime_directory_refused" => return NO_RUNTIME.into(),
        "lan_off" => {
            return "\
Network control of this player is off, so it cannot be used from other devices.
With the installer, turn it on with its command \"lan on --address ADDRESS\".
Otherwise start the player with the options --state FOLDER and
--lan-address ADDRESS:PORT. If it has --lan-listener none, leave that out.
Its --device must begin with plughw:. With --speakers, it needs no --device."
                .into()
        }
        "not_configured" => {
            return "Cassist is running in local diagnostics mode. No player is configured.\n\
Pairing and network control are unavailable in this mode."
                .into()
        }
        "player_starting" => {
            return "\
The player is starting. On a very busy computer that can take about a minute.
Wait a few seconds. Then run this again."
                .into()
        }
        "lan_starting" => {
            return "\
Network control of this player is still starting.
Wait a few seconds. Then run this again."
                .into()
        }
        "lan_failed" => return lan_failed("lan_unavailable"),
        "lan_unavailable" => {
            return "\
Network control of this player is not available.
To check the player, run: cassist-engine player status"
                .into()
        }
        "shutting_down" => {
            return "\
The player is stopping.
Start it again. Then run this again."
                .into()
        }
        "busy" | "request_timed_out" => {
            return "The player is busy. Wait a few seconds. Then run this again.".into()
        }
        "malformed_request" => {
            return "\
The player did not understand this command. It may be an older version.
Restart the player. Then run this again."
                .into()
        }
        // From an older player that still runs, or after a fault in this one.
        "lan_player_not_offered" => {
            return "\
This version of the player cannot be used from other devices yet.
No code was made. There is nothing you need to do."
                .into()
        }
        "pairing_no_place" => {
            return "\
There is no free place for another device: 32 are paired.
Remove one first. To see them, run: cassist-engine player paired"
                .into()
        }
        "pairing_capacity" => {
            return "\
Too many codes were made in the last few minutes, and not used.
Wait 5 minutes. Then run this again."
                .into()
        }
        "home_network_unknown" => {
            return "\
The player cannot read the network of this computer now, so no device can be paired.
It tries again by itself. Wait a minute. Then run this again."
                .into()
        }
        "no_home_network" => {
            return "\
Cassist finds no home network on this computer, so no other device could connect.
No code was made. Cassist's guide says what to do: look for no_home_network in
local-player.md."
                .into()
        }
        "no_private_address" => {
            return "\
This computer has no private address in your home network now, so no device can be
paired. Connect it to your network. Then run this again."
                .into()
        }
        "owner_not_confirmed" => {
            return "\
The player could not make sure that this command comes from you.
Run it in a normal terminal of the user who started the player, on the same
computer and outside any container. Nothing was changed."
                .into()
        }
        "confirmation_unavailable" => {
            return "\
The player could not check that this command comes from you. It makes a small
file for that in the folder that XDG_RUNTIME_DIR names, such as /run/user/1000.
That folder may be full. Delete what you do not need there, but not its folder
\"cassist\". Then run this again. Nothing was changed."
                .into()
        }
        "timed_out" => "The player did not answer in time.".into(),
        "invalid_response" | "client_io" => UNUSABLE.into(),
        "server_io" | "internal" => "The player could not carry this out.".into(),
        "user_unavailable" => {
            return "This command could not find out which user runs it. Run it again.".into()
        }
        other => format!(
            "The player refused this for a reason this command does not know: {}",
            unknown(other)
        ),
    };
    match command {
        Command::Unpair => format!("{text}\n{REMOVAL_UNKNOWN}"),
        _ if error == "invalid_response" || error == "client_io" => text,
        _ => format!("{text}\nWait a few seconds. Then run this again."),
    }
}

fn is_fingerprint(text: &str) -> bool {
    text.len() == 95
        && text
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b':')
}

const HOME_UNKNOWN: &str = "\
Network control of this player is on, but no other device can connect now.
The player cannot read the network of this computer, so it does not know which
devices are at home. It tries again by itself, at least once a minute.
If this stays, look at the player's own messages.";

const NOT_CONNECTED: &str = "\
Network control of this player is on, but no new device can be paired now: this
computer has no private address in your home network that stays. Check its cable or
Wi-Fi, and your router. The player goes on by itself once it has one.";

/// What the player found instead of a home network, in words.
fn no_home(saw: &[String]) -> String {
    let mut text = "\
Network control of this player is on, but no other device can connect.
Cassist finds no home network on this computer, so only this computer can connect.\n"
        .to_owned();
    // A word that this version does not know is left out.
    for (word, found) in [
        ("virtual", "a virtual cable, as in a container"),
        ("tunnel", "a VPN or a virtual machine"),
        ("mobile", "a mobile connection"),
        (
            "public_address",
            "only a public address, as on a rented server",
        ),
    ] {
        if saw.iter().any(|saw| saw == word) {
            let _ = writeln!(text, "It found: {found}.");
        }
    }
    text.push_str("Cassist's guide says what to do: look for no_home_network in local-player.md.");
    text
}

/// Network control in words, for `status`.
pub(crate) fn lan_status(lan: &LanReport) -> String {
    let address = lan.address.as_deref().filter(|address| is_address(address));
    let mut text = match lan.state.as_str() {
        "running" if lan.reason.as_deref() == Some("home_network_unknown") => {
            HOME_UNKNOWN.to_owned()
        }
        "running" if lan.reason.as_deref() == Some("no_home_network") => no_home(&lan.saw),
        "running" if lan.reason.as_deref() == Some("no_private_address") => {
            NOT_CONNECTED.to_owned()
        }
        "running" => "Network control of this player is on.".into(),
        "starting" => "\
Network control of this player is still starting.
Wait a few seconds. Then run this again."
            .into(),
        "failed" => lan_failed(lan.reason.as_deref().unwrap_or("lan_unavailable")),
        "off" => explained("off", lan.reason.as_deref().unwrap_or("lan_unavailable")),
        other => format!(
            "Network control of this player is in a state this command does not know: {}",
            unknown(other)
        ),
    };
    // The system chose the names. Nothing is said twice: a port stands with its bridge.
    let mut told = HashSet::new();
    for (bridge, port) in &lan.closed {
        if is_plain(bridge) && is_plain(port) {
            told.extend([bridge, port]);
            let _ = write!(
                text,
                "\nCassist does not know whether everybody behind {port} is at home. So the whole\n\
                 bridge {bridge} stays closed: no other device gets in over it."
            );
        }
    }
    for card in lan.cards.iter().filter(|name| is_plain(name)) {
        if !told.contains(card) {
            let _ = write!(
                text,
                "\nCassist cannot tell whether everybody on this network card is at home, so no\n\
                 other device gets in over it: {card}."
            );
        }
    }
    if lan.reason.as_deref() == Some("network_card_unclear") {
        text.push_str(
            "\nDevices on another card in the same network can be shut out too, for example if\n\
             this computer uses a cable and Wi-Fi at once.",
        );
    }
    // It chose this name itself, so show nothing that could control a terminal.
    if let Some(program) = lan.program.as_deref().filter(|name| is_plain(name)) {
        let _ = write!(text, "\nThe name of that program is: {program}");
    }
    if let Some(address) = address {
        let _ = write!(text, "\nIts address is:\n{address}");
    }
    if let Some(fingerprint) = lan
        .fingerprint
        .as_deref()
        .filter(|text| is_fingerprint(text))
    {
        let _ = write!(
            text,
            "\nA browser there warns about its certificate, which this computer made itself.\n\
             It is the right one if the browser shows this SHA-256 fingerprint:\n{fingerprint}"
        );
    }
    if lan.unsaved_removal {
        text.push_str(
            "\nA removed device has no access now, but that is not saved yet. After a restart it\n\
             could come back. To see which one, run: cassist-engine player paired",
        );
    }
    text.push('\n');
    text
}

/// What is wrong with the state folder, for commands that need no player.
#[allow(dead_code, reason = "for the version that brings a backup")]
pub(crate) fn state_problem(reason: &str) -> Option<Cow<'static, str>> {
    let (cause, step) = lan_reason(reason)?;
    let step = match step {
        Step::Restart(text) | Step::Follow(text) | Step::Retries(text) => text,
        Step::Check => "Wait a few seconds. Then run this again.",
    };
    Some(format!("{cause}\n{step}").into())
}

/// Why network control does not run, and what to do.
pub(crate) fn lan_failed(reason: &str) -> String {
    explained("not running", reason)
}

fn explained(state: &str, reason: &str) -> String {
    let (cause, step) = lan_reason(reason).unwrap_or_else(|| {
        let name = unknown(reason);
        (
            format!("For a reason this command does not know: {name}").into(),
            Step::Check,
        )
    });
    let step = match step {
        Step::Restart(first) => format!("{first}\n{RESTART}"),
        Step::Follow(steps) => steps.into(),
        Step::Retries(hint) => format!(
            "\
{hint}
The player tries again by itself. To check, run: cassist-engine player status"
        ),
        Step::Check => {
            "Restart the player. If this stays, look at the player's own messages.".into()
        }
    };
    format!("Network control of this player is {state}.\n{cause}\n{step}")
}

enum Step {
    /// All that the owner has to do.
    Follow(&'static str),
    /// The owner must do this and then restart the player.
    Restart(&'static str),
    /// It may go away without the owner, who can do this.
    Retries(&'static str),
    /// Nothing better is known.
    Check,
}

fn lan_reason(reason: &str) -> Option<(Cow<'static, str>, Step)> {
    use Step::{Check, Follow, Restart, Retries};

    const PRIVATE: &str = "\
Only you may have access to it: mode 0700 for the folder, 0600 for its files.
To look inside, stop the player itself (\"player stop\" only ends the music).
Then run chmod 700 FOLDER. With the installer's service, FOLDER is
~/.local/state/cassist-player, or cassist-player in the folder that
XDG_STATE_HOME names. Otherwise it is what the option --state names.
If there is a folder in its folders \"identity\" or \"pairings\", move it out.
Mount nothing in it, and give the folder's real path, not a link to it.
When you are done, run chmod 400 FOLDER, unless the folder is empty.
Until this is solved, a damaged music file could reach the player's key.";
    const LOST: &str = "\
Cassist has no backup yet. If you have a copy of the whole folder, stop the
player itself and put it back. Then check the list of pairings: devices that you
removed since that copy may be paired again. Without a copy, make a new key and
pair your devices again: see the player's guide.";
    const DISK: &str = "Check the disk with the player's state folder.";
    let (cause, step) = match reason {
        "lan_address_missing" => (
            "This computer does not have the address that the player should use.",
            Follow(
                "\
Check the network. The player tries again by itself. If your router has given
this computer a new address:
1. To change nothing on your devices, give it the old one again, for example
   with a reservation in your router. The player then turns network control on
   by itself.
2. Or give the player the new address. All pairings stay valid, but you have to
   enter the new address on each device.
   With the installer, run its command \"lan on --address NEW\".
   Otherwise start the player with the new address.
To check, run: cassist-engine player status",
            ),
        ),
        "lan_port_in_use" => (
            "Another program uses the player's port.",
            Retries("Stop that program."),
        ),
        "lan_listener_failed" => (
            "The player could not open its port on the network.",
            Retries("Check the network of this computer."),
        ),
        "lan_storage_slow" => (
            "The disk with the player's state folder takes long to answer.",
            Retries("If this stays, check that disk."),
        ),
        "lan_no_thread" => (
            "This computer had too few resources to run it.",
            Retries("If this stays, close other programs."),
        ),
        "pairing_authority_unavailable" | "pairing_right_not_storable" => {
            ("The player could not set up its pairings.", Check)
        }
        "lan_service_ended" => ("It stopped by itself.", Retries("Wait a few seconds.")),
        "lan_process_not_protected" => (
            "The system did not let the player protect its key in memory.",
            Check,
        ),
        "lan_helpers_not_protected" => (
            "\
The music plays. This computer's system cannot limit what ffmpeg may do, and
network control needs that. A damaged music file could read the player's key.",
            Follow(
                "\
If you had paired devices, remove the player on each of them.
Network control needs 64-bit Linux on an ARM or Intel/AMD processor, and a
container or service must allow programs to limit themselves. Once that is so,
make a new key: see the player's guide. Then start the player again.",
            ),
        ),
        "lan_key_unprotected" => (
            "\
No music plays. This system cannot limit what ffmpeg may do, and the player
could not close its state folder. A damaged music file could read its key there.",
            Follow(
                "\
To hear music again:
- With the installer: run its command \"lan off\".
- Otherwise: press Ctrl+C in the terminal where the player runs.
  Then start the player without --state, --lan-address and --lan-listener.
If you had paired devices, remove the player on each of them. Network control
cannot be used on this system.",
            ),
        ),
        "lan_helpers_slow" => (
            "\
The music plays. This computer was too busy when the player checked that ffmpeg
works with its limits. Network control starts once that check has passed.",
            Retries("If this stays, close other programs."),
        ),
        "lan_helpers_unclear" => (
            "\
The music plays. Network control is off, because ffmpeg failed when the player
checked that it works with its limits. Sometimes this computer was only too busy
or short of memory, and starting the player again is enough.",
            Follow(
                "\
1. Stop the player itself.
   With the installer's service: systemctl --user stop cassist-player
   Otherwise: press Ctrl+C in the terminal where it runs.
   The command \"player stop\" only ends the music and is not enough.
2. Wait until this computer is less busy, then start the player.
   With the installer's service: systemctl --user start cassist-player
Only if tracks fail and \"status\" shows decoder_limits: install the ffmpeg
package of your distribution, then do steps 1 and 2 again.",
            ),
        ),
        "lan_sound_not_direct" => (
            "\
The music plays. Network control works only with a sound card that the player
uses directly, and not with a sound server.",
            Follow(
                "\
To stay with this device, change nothing. To use network control:
1. To see the cards, run: aplay -L
   Choose a name that begins with plughw:. Other programs cannot use that card
   at the same time. A player that sends to speakers on the network, with
   --speakers, needs no card.
2. With the installer: run its commands \"lan off\", then
   \"install --library MUSIC --device NAME\" with your music folder and that name.
3. If you had paired devices before, make a new key now: see the player's guide.
4. With the installer: run its command \"lan on --address ADDRESS\".
   Otherwise start the player with that name as --device. If it has
   --lan-listener none, use --lan-address instead.",
            ),
        ),
        "lan_unavailable" => ("The cause is not known.", Check),
        "lan_listener_not_passed" => (
            "The player should get its port from systemd, but got none.",
            Restart(
                "\
With the installer, run its command \"status\": it looks at the port. Otherwise
check that the systemd socket of the player is enabled and started.",
            ),
        ),
        "lan_listener_invalid" => (
            "The port that systemd gave the player cannot be used.",
            Restart(
                "\
The systemd socket needs exactly one ListenStream=, with a port from 1024 up,
and FileDescriptorName=cassist-lan.",
            ),
        ),
        "lan_address_not_private" | "lan_port_refused" => (
            "The address or port of the player is not allowed.",
            Restart(
                "\
Use a private address of this computer and a port from 1024 up. With the
installer, run its command \"lan on --address ADDRESS --port PORT\".",
            ),
        ),
        "state_directory_missing" => (
            "The player's state folder does not exist.",
            Restart(
                "\
If it is on another disk, connect that disk. Otherwise create an empty folder;
with the installer, its command \"lan on --address ADDRESS\" does that. An empty
folder means a new key: every device must then be paired again.",
            ),
        ),
        "state_directory_refused"
        | "identity_unsafe_directory"
        | "pairing_store_unsafe_directory" => (
            "The player's state folder is not private, or not a usable folder.",
            Restart(PRIVATE),
        ),
        "identity_unsafe_file" | "pairing_store_unsafe_file" => (
            "A file in the player's state folder is not private, or not a plain file.",
            Restart(PRIVATE),
        ),
        "identity_in_use" | "pairing_store_in_use" => (
            "Another player uses the same state folder, or has not ended yet.",
            Retries("Stop the other player, if there is one."),
        ),
        "state_directory_not_ready" => (
            "The player's state folder was not ready when the player started.",
            Restart(
                "\
The music plays. Often this computer was only busy, and starting the player
again is enough. If this message stays, restart this computer: that ends what
is left over from an earlier player. If it still stays, check the disk with that
folder, and every network drive that this computer uses.",
            ),
        ),
        "lan_lock_unavailable" => (
            "The player could not make the lock that protects its key at a start.",
            Restart(
                "\
The music plays. Free some space in the folder that XDG_RUNTIME_DIR names, such
as /run/user/1000. Delete what you do not need there, but not its folder
\"cassist\".",
            ),
        ),
        "state_directory_entered" => (
            "Another program of yours is inside the player's state folder.",
            Restart(
                "\
The music plays. Close that program, or leave the folder in it (in a
terminal, run: cd). It can be a terminal or a file manager.",
            ),
        ),
        "state_directory_unclear" => (
            "Another program of yours is in the way: the player cannot see whether it is\ninside the player's state folder.",
            Restart(
                "\
The music plays. Close that program. If you do not know which one it is, log
out and in again, or restart the computer.",
            ),
        ),
        "state_directory_check_slow" => (
            "The player could not check the other programs of this computer in time. One of\nthem could be inside its state folder.",
            Restart(
                "\
The music plays. This can happen while the computer is very busy, for example
just after it was switched on. No program is to blame. Wait until it is calm.",
            ),
        ),
        "state_directory_opened" => (
            "The player's state folder was opened or changed while the player ran.",
            Restart(
                "\
The music plays. Change nothing there while the player runs, and keep backup
programs away from it. The player closes the folder when it starts. If you do
not know who opened it, make a new key: see the player's guide.",
            ),
        ),
        "state_directory_not_closed" => (
            "The player could not close its state folder to other programs of yours.",
            Restart(
                "\
Do not run the player as root. Put the folder on a disk of this computer with
an ordinary Linux file system, such as ext4 or btrfs. The music plays on, but a
damaged music file could reach the player's key until this is solved.",
            ),
        ),
        "identity_key_missing" => (
            "The player's key is missing from its state folder.",
            Restart(LOST),
        ),
        "identity_key_damaged" => ("The player's key is damaged.", Restart(LOST)),
        "restore_unfinished" => (
            "The music plays. A backup was not restored completely into the state folder.",
            Restart(
                "\
This version cannot go on with that. Make a new key and pair your devices again:
see the player's guide.",
            ),
        ),
        "pairing_store_damaged" | "pairing_store_too_large" | "pairing_store_invalid_identity" => {
            ("The saved pairings are damaged.", Restart(LOST))
        }
        "pairing_store_unsupported_version" => (
            "\
The saved pairings were written by a newer version of Cassist. They were not
changed.",
            Restart("Install the newest version."),
        ),
        "pairing_store_old_version" => (
            "\
The saved pairings were written by an earlier version of Cassist, and this one
cannot read them. They were not changed.",
            Follow(
                "\
Every device must be paired again.
With the installer's service: run the installer's command \"begin-anew\", in the
same way as you ran \"install\". It keeps the old list aside and does the rest.
Otherwise:
1. Stop the player itself: press Ctrl+C in the terminal where it runs.
   The command \"player stop\" only ends the music and is not enough.
2. Open the player's state folder, with: chmod 700 FOLDER
   FOLDER is what the option --state names. In it, rename the folder
   \"pairings\" to an unused name, such as \"pairings-old\". Do not put it back
   later: removed devices could come back.
3. Close the folder again, with: chmod 400 FOLDER
   Then start the player with --state and --lan-address as before.",
            ),
        ),
        "pairing_store_other_identity" => (
            "\
The saved pairings belong to another key than the one in the state folder.
Usually, only a part of that folder was restored or replaced.",
            Follow(
                "\
1. Stop the player itself.
   With the installer's service: systemctl --user stop cassist-player
   Otherwise: press Ctrl+C in the terminal where it runs.
   The command \"player stop\" only ends the music and is not enough.
2. Open the player's state folder, with: chmod 700 FOLDER
   With the installer's service, FOLDER is ~/.local/state/cassist-player, or
   cassist-player in the folder that XDG_STATE_HOME names.
   Otherwise it is what the option --state names.
   To keep the pairings, put back a copy of that whole folder. Its folders
   \"identity\" and \"pairings\" belong together. Only if you cannot do that, rename
   \"pairings\" in it to an unused name, such as \"pairings-old\". Every device
   must then be paired again.
3. Close the folder again, with: chmod 400 FOLDER
   Then start the player.
   With the installer's service: systemctl --user start cassist-player
   Otherwise: start it with --state and --lan-address as before.
   If you put back a copy, check the list of pairings: devices that you removed
   since that copy may be paired again.",
            ),
        ),
        "identity_clock_wrong" => (
            "This computer's clock is not set, or was just corrected.",
            Retries("Check the date and time, or wait until this computer has set them."),
        ),
        "identity_no_space" => (
            "The disk with the player's state folder is full.",
            Restart("Free some space there."),
        ),
        "pairing_save_no_space" => (
            "The disk with the player's state folder is full.",
            Retries("Free some space there. Do not restart the player for that."),
        ),
        "identity_unavailable" | "pairing_store_unavailable" => (
            "The player's state folder could not be read or written.",
            Restart(DISK),
        ),
        "pairing_save_unknown" | "pairing_save_failed" => (
            "The pairings could not be saved. The disk may be full.",
            Retries(
                "\
Check the disk with the player's state folder. Do not restart the player for
that: it would forget which devices were removed while the disk had no room.",
            ),
        ),
        "pairing_save_invalid" | "pairing_save_too_large" => {
            ("The pairings could not be saved.", Restart(DISK))
        }
        "identity_failed" => ("The player could not make or use its key.", Check),
        _ => return None,
    };
    Some((cause.into(), step))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All that can stop the network part.
    const REASONS: [&str; 53] = [
        "lan_address_missing",
        "lan_port_in_use",
        "lan_listener_failed",
        "lan_storage_slow",
        "lan_no_thread",
        "pairing_authority_unavailable",
        "pairing_right_not_storable",
        "lan_service_ended",
        "lan_process_not_protected",
        "lan_helpers_not_protected",
        "lan_helpers_slow",
        "lan_helpers_unclear",
        "lan_key_unprotected",
        "lan_sound_not_direct",
        "lan_unavailable",
        "lan_lock_unavailable",
        "lan_listener_not_passed",
        "lan_listener_invalid",
        "lan_address_not_private",
        "lan_port_refused",
        "state_directory_missing",
        "state_directory_refused",
        "state_directory_not_closed",
        "state_directory_not_ready",
        "state_directory_entered",
        "state_directory_unclear",
        "state_directory_check_slow",
        "state_directory_opened",
        "identity_unsafe_directory",
        "identity_unsafe_file",
        "identity_in_use",
        "identity_key_missing",
        "identity_key_damaged",
        "restore_unfinished",
        "identity_clock_wrong",
        "identity_no_space",
        "identity_unavailable",
        "identity_failed",
        "pairing_store_unsafe_directory",
        "pairing_store_unsafe_file",
        "pairing_store_in_use",
        "pairing_store_damaged",
        "pairing_store_too_large",
        "pairing_store_invalid_identity",
        "pairing_store_unsupported_version",
        "pairing_store_old_version",
        "pairing_store_other_identity",
        "pairing_store_unavailable",
        "pairing_save_unknown",
        "pairing_save_failed",
        "pairing_save_invalid",
        "pairing_save_too_large",
        "pairing_save_no_space",
    ];

    #[test]
    fn every_reason_has_a_text_and_a_next_step() {
        for reason in REASONS {
            let text = lan_failed(reason);
            assert!(!text.contains(reason), "{text}");
            assert!(!text.contains("does not know"), "{text}");
            assert!(text.lines().count() >= 3, "{text}");
            assert!(text.contains("tart the player") || text.contains("tries again by itself"));
            assert!(text.lines().all(|line| line.len() <= 80), "{text}");
        }
    }

    #[test]
    fn a_new_reason_is_shown_and_not_guessed() {
        assert!(lan_failed("quantum_flux").contains("does not know: quantum_flux\n"));
        for unsafe_name in ["", "a b", "\u{1b}[2J", "NAME", &"a".repeat(65)] {
            assert!(
                lan_failed(unsafe_name).contains("does not know: a name that cannot be shown\n")
            );
        }
    }

    #[test]
    fn another_user_behind_the_socket_is_not_this_users_player() {
        for command in [Command::Pair, Command::Paired, Command::Unpair] {
            assert_eq!(refused(command, "wrong_user"), NO_PLAYER);
        }
    }

    #[test]
    fn a_lost_answer_leaves_a_removal_unknown() {
        for error in [
            "timed_out",
            "client_io",
            "invalid_response",
            "server_io",
            "new_name",
        ] {
            assert!(refused(Command::Unpair, error).ends_with(REMOVAL_UNKNOWN));
            assert!(!refused(Command::Pair, error).contains("removed"));
        }
    }

    #[test]
    fn a_code_never_moves_while_its_text_grows() {
        let code = PairCode::new(Zeroizing::new("x".repeat(1_024))).unwrap();
        let text = pair_text(
            Permission::Setup,
            "https://192.168.1.20:8443",
            &code,
            300,
            true,
        );
        assert!(text.capacity() == 4 * 1024, "{}", text.len());
    }

    #[test]
    fn accepts_only_plain_addresses_and_codes() {
        assert!(is_address("https://192.168.1.20:8443"));
        assert!(is_address("https://[fd00::1]:8443"));
        for address in [
            "http://192.168.1.20:8443",
            "https://192.168.1.20",
            "https://a:1",
            "",
        ] {
            assert!(!is_address(address), "{address}");
        }
        for code in ["", "a b", "a\n", "a=", "\u{1b}[2J", &"a".repeat(1_025)] {
            assert!(PairCode::new(Zeroizing::new(code.into())).is_none());
        }
    }

    #[test]
    fn shows_whole_units_and_never_zero() {
        const NOW: u64 = 1_797_966_840;
        for (seconds, ago) in [
            (1, "just now"),
            (59, "just now"),
            (60, "1 minute ago"),
            (HOUR - 1, "59 minutes ago"),
            (HOUR, "1 hour ago"),
            (DAY - 1, "23 hours ago"),
            (DAY, "1 day ago"),
            (30 * DAY - 1, "29 days ago"),
        ] {
            assert_eq!(age(NOW - seconds, NOW), ago);
        }
        assert_eq!(age(NOW, NOW), "just now");
        assert_eq!(age(NOW + 1, NOW), "in the future");
        for (days, left) in [(0, "in under a day"), (1, "in 1 day"), (89, "in 89 days")] {
            assert_eq!(remaining(days), left);
        }
    }

    #[test]
    fn shows_dates_in_utc() {
        for (time, shown) in [
            (0, "1970-01-01"),
            (951_782_399, "2000-02-28"),
            (951_782_400, "2000-02-29"),
            (951_868_800, "2000-03-01"),
            (1_798_761_599, "2026-12-31"),
            (1_798_761_600, "2027-01-01"),
            (1_835_395_200, "2028-02-29"),
            (4_107_542_400, "2100-03-01"),
            (253_402_300_799, "9999-12-31"),
            (253_402_300_800, "unknown date"),
            (u64::MAX, "unknown date"),
        ] {
            assert_eq!(date(time), shown);
        }
    }

    #[test]
    fn lists_pairings_in_columns() {
        const NOW: u64 = 1_797_966_840;
        let entry = |number, right, ago, used_ago: Option<u64>, ends_after_days, latest_code| {
            PairingEntry {
                number,
                right,
                name: String::new(),
                claims: None,
                used: true,
                paired_at: NOW - ago,
                last_used: used_ago.map(|ago| NOW - ago),
                ends_after_days,
                latest_code,
                no_access: None,
            }
        };
        let (setup, control, view) = (Permission::Setup, Permission::Control, Permission::Read);
        let mut list = [
            entry(12, setup, 5 * MINUTE, Some(0), 89, true),
            entry(7, control, 200 * DAY, Some(3 * DAY), 87, false),
            // Used while the clock was not set.
            entry(3, view, 21 * DAY, None, 9, false),
        ];
        assert_eq!(
            paired_text(&list, &[], None, &[], NOW),
            "\
Pairings, newest first:

ID  Access     Paired                           Last used        Ends
12  setup      5 minutes ago (2026-12-22 UTC)   in the last day  in 89 days
7   control    200 days ago (2026-06-05 UTC)    3 days ago       in 87 days
3   view only  21 days ago (2026-12-01 UTC)     unknown          in 9 days

A pairing ends after about 90 days without use. Of a time in which the player is
off, at most 7 days count. The dates are as far as known: they are wrong if the
clock of this computer was wrong then.
A lost device keeps its access until you remove it.

ID 12 was paired with the newest code.
To remove a pairing, use its ID. For ID 12, run:
cassist-engine player unpair 12
"
        );
        list[0].name = "Synthetic phone".into();
        list[0].used = false;
        // The player never sends such a name.
        list[1].name = "\u{1b}[2J".into();
        let text = paired_text(&list, &[], None, &[], NOW);
        let lines: Vec<_> = text.lines().skip(2).collect();
        assert_eq!(
            lines[..3],
            [
                "ID  Access     Paired                           Last used        Ends               Name",
                "12  setup      5 minutes ago (2026-12-22 UTC)   never            in 89 days         Synthetic phone",
                "7   control    200 days ago (2026-06-05 UTC)    3 days ago       in 87 days",
            ]
        );
        assert!(text.contains("\nEach device chose its name itself.\n"));
        assert!(!text.contains("does not know what"));
        list[2].no_access = Some(NoAccess::LimitUnknown);
        list[2].paired_at = 0;
        let text = paired_text(&list, &[], Some(NOW - 30 * DAY), &[], NOW);
        let row =
            "3   view only  unknown                          unknown          no access now\n";
        assert!(text.contains(row), "{text}");
        assert_eq!(describe(&list[2], NOW), "view only");
        assert!(text.contains("\nThis version of Cassist does not know what some devices may use."));
        let off = "\nBy the clock, Cassist was off since 2026-11-22. If you put back an old copy";
        assert!(text.contains(off), "{text}");
        assert!(text.lines().skip(6).all(|line| line.len() <= 80), "{text}");
    }

    #[test]
    fn a_removal_that_is_not_saved_shows_in_the_status_and_in_the_list() {
        let report = |unsaved_removal| LanReport {
            state: "running".into(),
            reason: None,
            program: None,
            address: None,
            fingerprint: None,
            unsaved_removal,
            cards: Vec::new(),
            closed: Vec::new(),
            saw: Vec::new(),
        };
        let line = "\
A removed device has no access now, but that is not saved yet. After a restart it
could come back. To see which one, run: cassist-engine player paired\n";
        assert!(lan_status(&report(true)).contains(line));
        assert!(!lan_status(&report(false)).contains("removed device"));
        let removed = |name: &str| RemovedEntry {
            number: 7,
            name: name.into(),
        };
        let shown = "\
Removed, but not saved yet. They have no access now. After a restart they could
come back:
ID 7";
        for (name, end) in [
            ("Synthetic phone", "  Synthetic phone\n"),
            ("\u{1b}[2J", "\n"),
        ] {
            let text = paired_text(&[], &[removed(name)], None, &[], 0);
            assert!(text.ends_with(&format!("{shown}{end}")), "{text}");
        }
    }
}
