// SPDX-License-Identifier: Apache-2.0
//! `pair`, `paired` and `unpair`: what they print for the owner.
//!
//! The owner need not be an expert. Each text says what happened and what to do
//! next, and nothing that this command cannot know.

use super::{
    client::ask,
    protocol::{LanAnswer, PairCode, PairingEntry, RemovalSave, Request, Response},
    zone::Zone,
};
use crate::lan::GrantId;
use std::{
    borrow::Cow,
    ffi::OsString,
    fmt::Write as _,
    io::{self, Write as _},
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

const NO_PLAYER: &str = "\
No player is running for this user.
Run this as the user who started it.";
const NO_RUNTIME: &str = "\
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

#[derive(Clone, Copy)]
pub(super) enum Command {
    Pair,
    Paired,
    Unpair,
}

impl Command {
    pub(super) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "pair" => Self::Pair,
            "paired" => Self::Paired,
            "unpair" => Self::Unpair,
            _ => return None,
        })
    }

    fn request(self, args: impl Iterator<Item = OsString>) -> Result<Request, String> {
        // One more than any command takes is enough to refuse it.
        let args: Option<Vec<_>> = args.take(2).map(|arg| arg.into_string().ok()).collect();
        let args = args.unwrap_or_else(|| vec![String::new()]);
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        match (self, args.as_slice()) {
            (Self::Pair, []) => Ok(Request::Pair { view_only: false }),
            (Self::Pair, ["--view-only"]) => Ok(Request::Pair { view_only: true }),
            (Self::Pair, _) => Err("\
This command takes no other options than --view-only. Run one of these:
cassist-engine player pair
cassist-engine player pair --view-only"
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

pub(super) fn run(command: Command, args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let failure = match carry_out(command, args) {
        // In one write and with its last newline, so that the buffer of standard
        // output keeps no copy of a code.
        Ok(text) => {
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
    Err(io::ErrorKind::Other.into())
}

/// What to print on standard output, or else on standard error.
fn carry_out(
    command: Command,
    args: impl Iterator<Item = OsString>,
) -> Result<Zeroizing<String>, String> {
    let request = command.request(args)?;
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
    let zone = Zone::of_system();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    let text = match (&request, response.lan) {
        (
            Request::Pair { view_only },
            Some(LanAnswer::Pair {
                address,
                code,
                expires_in_seconds,
                new_key,
                clock_warning,
            }),
        ) if is_address(&address) => {
            let clock = clock_warning.then(|| clock_wrong(&zone, now));
            pair_text(
                *view_only,
                &address,
                &code,
                expires_in_seconds,
                new_key,
                clock,
            )
        }
        (Request::Paired {}, Some(LanAnswer::Paired { pairings, health })) => {
            paired_text(&pairings, &health, &zone, now)
        }
        (
            Request::Unpair { pairing },
            Some(LanAnswer::Unpair {
                number,
                found,
                saved,
            }),
        ) => {
            let entry = before.iter().find(|entry| Some(entry.number) == number);
            let which = entry.map(|entry| describe(entry, &zone));
            unpair_text(pairing, number, which, found, &saved)?
        }
        _ => return Err(refused(command, "invalid_response")),
    };
    Ok(Zeroizing::new(text))
}

/// `https://ADDRESS:PORT`, which cannot control a terminal.
fn is_address(address: &str) -> bool {
    address
        .strip_prefix("https://")
        .is_some_and(|rest| rest.parse::<std::net::SocketAddr>().is_ok())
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

fn pair_text(
    view_only: bool,
    address: &str,
    code: &PairCode,
    expires_in_seconds: u64,
    new_key: bool,
    clock: Option<String>,
) -> String {
    let control = if view_only {
        "It cannot control the player."
    } else {
        "It can also control the player."
    };
    // Room for everything, so that growing leaves no copy of the code behind.
    let mut text = String::with_capacity(4 * 1024);
    text.push_str("A device that you pair sees the names of your music folders and files.\n");
    text.push_str(control);
    text.push_str("\n\n");
    if let Some(clock) = clock {
        text.push_str(&clock);
        text.push_str("\n\n");
    }
    if new_key {
        text.push_str(
            "\
No device has been paired with this player's current key.
If you paired devices before, the player's state folder may be missing or empty.
Check that first, or pair them all again.

",
        );
    }
    text.push_str("Enter this address on the device:\n\n");
    text.push_str(address);
    text.push_str("\n\nThen enter this code. It is one code, even if it fills several lines:\n\n");
    text.push_str(code.reveal());
    text.push_str("\n\nThe code works once, within ");
    text.push_str(&match expires_in_seconds {
        seconds @ 0..=119 => format!("{seconds} seconds"),
        seconds => format!("{} minutes", seconds / 60),
    });
    text.push_str(". Do not share it with anyone else.\n");
    text
}

fn paired_text(pairings: &[PairingEntry], health: &[String], zone: &Zone, now: u64) -> String {
    let mut text = String::new();
    if pairings.is_empty() {
        text.push_str("No device is paired.\nTo pair one, run: cassist-engine player pair\n");
    } else {
        text.push_str(if zone.is_utc() {
            "Pairings, newest first. Times are in UTC, not local time.\n\n"
        } else {
            "Pairings, newest first. Times are in local time.\n\n"
        });
        let width = |entry: &PairingEntry| entry.number.to_string().len();
        let width = pairings.iter().map(width).max().unwrap_or(0).max(2);
        let mut row = |id: &str, access: &str, paired: &str, ends: &str| {
            let _ = writeln!(text, "{id:<width$}  {access:<9}  {paired:<16}  {ends}");
        };
        row("ID", "Access", "Paired", "Ends");
        for entry in pairings {
            let mut ends = show(zone, entry.expires_at);
            if entry.expires_at <= now {
                ends.push_str(" (ended)");
            }
            let paired = show(zone, entry.paired_at);
            row(&entry.number.to_string(), access(entry), &paired, &ends);
        }
        text.push('\n');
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
    for name in health {
        // The text about the restart covers this.
        if name == "unsaved_removal" && health.iter().any(|name| name == "restart_needed") {
            continue;
        }
        text.push('\n');
        text.push_str(&health_text(name, zone, now));
        text.push('\n');
    }
    text
}

fn show(zone: &Zone, time: u64) -> String {
    zone.show(time).unwrap_or_else(|| "unknown".into())
}

fn access(entry: &PairingEntry) -> &'static str {
    if entry.control {
        "control"
    } else {
        "view only"
    }
}

fn describe(entry: &PairingEntry, zone: &Zone) -> String {
    let utc = if zone.is_utc() { " UTC" } else { "" };
    format!(
        "{}, paired {}{utc}",
        access(entry),
        show(zone, entry.paired_at)
    )
}

fn clock_wrong(zone: &Zone, now: u64) -> String {
    let utc = if zone.is_utc() { " UTC" } else { "" };
    format!(
        "\
This computer's clock seems to be wrong. It says {}{utc}.
Correct it before you pair a device.",
        show(zone, now)
    )
}

fn health_text(name: &str, zone: &Zone, now: u64) -> Cow<'static, str> {
    Cow::Borrowed(match name {
        "unsaved_removal" => {
            "\
A removal is not saved. If the player restarts, the device may be paired again.
Run this again in a minute. If this note stays, remove the device
again with its old ID: cassist-engine player unpair ID"
        }
        "storage_full" => {
            "\
The disk is full, so the pairings could not be saved.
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
        "clock_behind" => return clock_wrong(zone, now).into(),
        "pairing_no_place" => {
            "\
The last device could not be paired, because there was no free place.
Remove a pairing first. Then run: cassist-engine player pair"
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
    let id = number.map_or_else(|| given.to_owned(), |number| number.to_string());
    let which = which.map_or_else(String::new, |which| format!(" ({which})"));
    let done = match (found, number) {
        (true, _) => format!("Pairing {id}{which} is removed."),
        (false, Some(_)) => format!("Pairing {id} is no longer paired."),
        // It may be a typing error. So do not say that it was ever paired.
        (false, None) => {
            return Err("\
There is no pairing with this ID. Nothing was removed.
To see the pairings, run: cassist-engine player paired"
                .into())
        }
    };
    let again = format!("cassist-engine player unpair {id}");
    let problem = match saved {
        RemovalSave::Saved => return Ok(format!("{done}\nThis is saved.\n")),
        RemovalSave::NotSaved => format!(
            "\
But this is not saved. If the player restarts, the device may be paired again.
Run this again:
{again}
If that does not help, this shows more: cassist-engine player paired"
        ),
        RemovalSave::StillSaving => format!(
            "\
But the player is still saving this. If it restarts too early, the device may be
paired again. To check that it is saved, run this again:
{again}"
        ),
        RemovalSave::DirectoryReplaced => format!(
            "\
But a restart of the player may bring the device back: the player's state folder
was replaced, or could not be checked. Check that folder. Then run this again:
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
        "runtime_directory_missing" | "runtime_directory_refused" => return NO_RUNTIME.into(),
        "lan_off" => {
            return "\
Network control of this player is off, so it cannot be used from other devices.
To turn it on, start the player with the options --state and --lan-address."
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
        "busy" => return "The player is busy. Wait a few seconds. Then run this again.".into(),
        "malformed_request" => {
            return "\
The player did not understand this command. It may be an older version.
Restart the player. Then run this again."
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
        "clock_not_set" => {
            return "\
This computer's clock is not set, so no device can be paired.
Correct the date and time. Then run this again."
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

/// Why network control does not run, and what to do.
pub(super) fn lan_failed(reason: &str) -> String {
    let (cause, step) = lan_reason(reason).unwrap_or_else(|| {
        let name = unknown(reason);
        (
            format!("For a reason this command does not know: {name}").into(),
            Step::Check,
        )
    });
    let step = match step {
        Step::Restart(first) => format!("{first}\n{RESTART}"),
        Step::Retries(hint) => format!(
            "\
{hint}
The player tries again by itself. To check, run: cassist-engine player status"
        ),
        Step::Check => {
            "Restart the player. If this stays, look at the player's own messages.".into()
        }
    };
    format!("Network control of this player is not running.\n{cause}\n{step}")
}

enum Step {
    /// The owner must do this and then restart the player.
    Restart(&'static str),
    /// It may go away without the owner, who can do this.
    Retries(&'static str),
    /// Nothing better is known.
    Check,
}

fn lan_reason(reason: &str) -> Option<(Cow<'static, str>, Step)> {
    use Step::{Check, Restart, Retries};

    const PRIVATE: &str = "\
Only you may have access to it: mode 0700 for the folder, 0600 for its files.";
    const BACKUP: &str = "\
Restore the folder from a backup. Afterwards, check the list of pairings:
devices that you removed since that backup may be paired again.";
    const CLOCK: &str = "Correct the date and time.";
    const DISK: &str = "Check the disk with the player's state folder.";
    let (cause, step) = match reason {
        "lan_address_missing" => (
            "This computer does not have the address that the player should use.",
            Retries("Check the network, and that your router still gives out this address."),
        ),
        "lan_port_in_use" => (
            "Another program uses the player's port.",
            Retries("Stop that program."),
        ),
        "lan_listener_failed" => (
            "The player could not open its port on the network.",
            Retries("Check the network of this computer."),
        ),
        "lan_service_ended" => ("It stopped by itself.", Retries("Wait a few seconds.")),
        "lan_process_not_protected" => (
            "The system did not let the player protect its key in memory.",
            Check,
        ),
        "lan_unavailable" => ("The cause is not known.", Check),
        "lan_listener_not_passed" => (
            "The player should get its port from systemd, but got none.",
            Restart("Check that the systemd socket of the player is enabled and started."),
        ),
        "lan_listener_invalid" => (
            "The port that systemd gave the player cannot be used.",
            Restart(
                "\
The systemd socket needs exactly one ListenStream= with an address and a port.",
            ),
        ),
        "lan_address_not_private" | "lan_port_refused" => (
            "The address or port of the player is not allowed.",
            Restart("Use a private address of this computer and a port from 1024 up."),
        ),
        "state_directory_missing" => (
            "The player's state folder does not exist.",
            Restart("If it is on another disk, connect that disk. Otherwise create the folder."),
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
        "identity_key_missing" => (
            "The player's key is missing from its state folder.",
            Restart(BACKUP),
        ),
        "identity_key_damaged" => ("The player's key is damaged.", Restart(BACKUP)),
        "pairing_store_damaged" | "pairing_store_too_large" | "pairing_store_invalid_identity" => {
            ("The saved pairings are damaged.", Restart(BACKUP))
        }
        "pairing_store_unsupported_version" => (
            "The saved pairings are from another version of the player.",
            Restart("Install the version that you used before, or a newer one."),
        ),
        "pairing_store_other_identity" => (
            "The address or key of this player has changed since devices were paired.",
            Restart("Give the player its old address, port and state folder again."),
        ),
        "identity_clock_wrong" => ("This computer's clock is not set.", Restart(CLOCK)),
        "pairing_clock_ahead" => (
            "This computer's clock is far ahead of the time in the saved pairings.",
            Restart(CLOCK),
        ),
        "pairing_stored_clock_ahead" => (
            "The time in the saved pairings is far ahead of this computer's clock.",
            Restart(CLOCK),
        ),
        "identity_no_space" | "pairing_save_no_space" => (
            "The disk with the player's state folder is full.",
            Restart("Free some space there."),
        ),
        "identity_unavailable" | "pairing_store_unavailable" => (
            "The player's state folder could not be read or written.",
            Restart(DISK),
        ),
        "pairing_save_unknown"
        | "pairing_save_failed"
        | "pairing_save_invalid"
        | "pairing_save_too_large" => ("The pairings could not be saved.", Restart(DISK)),
        "identity_failed" => ("The player could not make or use its key.", Check),
        _ => return None,
    };
    Some((cause.into(), step))
}
