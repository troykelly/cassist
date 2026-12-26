// SPDX-License-Identifier: Apache-2.0
//! What the owner sees of `pair`, `paired` and `unpair`: the real command, and
//! a stand-in for the player behind its private socket.
#![cfg(target_os = "linux")]

use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    os::unix::{fs::DirBuilderExt, net::UnixListener},
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    thread::JoinHandle,
    time::{Duration, Instant},
};

const ADDRESS: &str = "https://192.168.1.20:8443";
/// 13 September 2020 in UTC.
const PAST: u64 = 1_600_000_000;
/// 2 October 2096 in UTC, long after every run of this test.
const FUTURE: u64 = 4_000_000_000;
const NO_PLAYER: &str = "\
No player is running for this user.
Start the player, or run this as the user who started it.
";

const CORRECT_CLOCK: &str = "Correct the date and time, then run the pair command.\n";
const CLOCK_WAS_AHEAD: &str = "\
If they are already right, the clock was ahead before. Then:
1. Stop the player itself.
   With the installer's service: systemctl --user stop cassist-player
   Otherwise: press Ctrl+C in the terminal where it runs.
   The command \"player stop\" only ends the music and is not enough.
2. Open the player's state folder, with: chmod 700 FOLDER
   With the installer's service, FOLDER is ~/.local/state/cassist-player, or
   cassist-player in the folder that XDG_STATE_HOME names.
   Otherwise it is what the option --state names.
   In it, rename the folder \"pairings\" to an unused name, such as
   \"pairings-old\".
3. Close the folder again, with: chmod 400 FOLDER
   Then start the player.
   With the installer's service: systemctl --user start cassist-player
   Otherwise: start it with --state and --lan-address as before.
   Then pair every device again.
";

static NEXT: AtomicU32 = AtomicU32::new(0);

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "cassist-pairing-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut private = fs::DirBuilder::new();
        private.mode(0o700);
        private.create(&root).unwrap();
        private.create(root.join("cassist")).unwrap();
        Self(root)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cassist-engine"));
        command
            .arg("player")
            .args(args)
            .env("XDG_RUNTIME_DIR", &self.0)
            .stdin(Stdio::null());
        command
    }

    /// Answers one request with each of these lines, and returns the requests.
    /// An empty line stands for a player that ends without an answer.
    fn player(&self, answers: Vec<String>) -> JoinHandle<Vec<Value>> {
        let listener = UnixListener::bind(self.0.join("cassist/player.sock")).unwrap();
        // A command that never asks must fail the test, not hang it.
        listener.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            let answer = |answer: String| -> Value {
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) => assert_eq!(error.kind(), ErrorKind::WouldBlock),
                    }
                    assert!(Instant::now() < deadline, "no request came");
                    std::thread::sleep(Duration::from_millis(5));
                };
                stream.set_nonblocking(false).unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                // The command may have ended already.
                let _ = stream.write_all(answer.as_bytes());
                serde_json::from_str(&line).unwrap()
            };
            answers.into_iter().map(answer).collect()
        })
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn line(answer: &Value) -> String {
    format!("{answer}\n")
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap()
}

/// Exit status, standard output and standard error.
fn shown(output: Output) -> (Option<i32>, String, String) {
    (
        output.status.code(),
        text(output.stdout),
        text(output.stderr),
    )
}

fn run_raw(args: &[&str], answers: Vec<String>) -> (Option<i32>, String, String) {
    let home = Home::new();
    let count = answers.len();
    let player = home.player(answers);
    let output = home.command(args).output().unwrap();
    assert_eq!(player.join().unwrap().len(), count);
    shown(output)
}

fn run(args: &[&str], answer: &Value) -> (Option<i32>, String, String) {
    run_raw(args, vec![line(answer)])
}

fn accepted(args: &[&str], answer: &Value) -> String {
    let (code, stdout, stderr) = run(args, answer);
    assert_eq!((code, stderr.as_str()), (Some(0), ""), "{stdout}");
    stdout
}

fn failed(stderr: &str) -> (Option<i32>, String, String) {
    (Some(1), String::new(), stderr.into())
}

fn code() -> String {
    "Synthetic-code_".repeat(15)
}

fn pair(new_key: bool, clock_warning: bool) -> Value {
    json!({"lan": {"pair": {
        "address": ADDRESS, "code": code(), "expiresInSeconds": 300,
        "newKey": new_key, "clockWarning": clock_warning,
    }}})
}

fn entry(number: u32, right: &str, paired_at: u64, expires_at: u64, latest: bool) -> Value {
    json!({
        "number": number, "right": right, "name": "", "claims": null,
        "used": true, "pairedAt": paired_at,
        "expiresAt": expires_at, "latestCode": latest,
    })
}

fn paired(pairings: &[Value], health: &[&str]) -> Value {
    json!({"lan": {"paired": {"pairings": pairings, "health": health}}})
}

fn removal(number: Option<u32>, found: bool, saved: &str) -> Value {
    let mut answer = json!({"found": found, "saved": saved});
    if let Some(number) = number {
        answer["number"] = number.into();
    }
    json!({"lan": {"unpair": answer}})
}

/// `unpair` first asks for the list, to say which pairing it was.
fn unpair(id: &str, answer: &Value) -> (Option<i32>, String, String) {
    let list = paired(&[entry(3, "control", FUTURE, FUTURE, false)], &[]);
    run_raw(&["unpair", id], vec![line(&list), line(answer)])
}

#[test]
fn pair_says_what_is_shared_before_the_code() {
    let expected = |control: &str| {
        format!(
            "\
A device that you pair sees the names of your music folders and files, and the
title, artist and album in each file that plays. If you connected a
music server, it also sees the titles there.
{control}
A pairing ends 90 days after its last use.

Enter this address on the device:

{ADDRESS}

Then enter this code. It is one code, even if it fills several lines:

{}

The code works once, within 5 minutes. Do not share it with anyone else.
",
            code()
        )
    };
    let answer = pair(false, false);
    assert_eq!(
        accepted(&["pair"], &answer),
        expected("It can also control the player.")
    );
    assert_eq!(
        accepted(&["pair", "--view-only"], &answer),
        expected("It cannot control the player.")
    );
    assert_eq!(
        accepted(&["pair", "--setup"], &answer),
        expected(
            "It can also control the player, change the whole setup, pair other devices and
remove them."
        )
    );
}

#[test]
fn pair_mentions_a_missing_record_before_the_code() {
    let stdout = accepted(&["pair"], &pair(true, false));
    let key = stdout.find(
        "\
The player has no record of an earlier pairing. That is normal the first time.
If you paired devices before, check that the player was started with its old
state folder. If that folder is lost, pair those devices again.
",
    );
    assert!(key.is_some() && key < stdout.find(&code()), "{stdout}");
}

fn pair_browser(code: &str) -> Value {
    json!({"lan": {"pairbrowser": {
        "address": ADDRESS, "code": code, "expiresInSeconds": 300,
        "fingerprint": fingerprint(),
    }}})
}

fn fingerprint() -> String {
    ["AB"; 32].join(":")
}

fn browser_warning() -> String {
    format!(
        "\
Your browser will probably warn you, because it cannot check that this is really
your Cassist. Continue only if you are at home, trust the people in your network,
and the address is exactly {ADDRESS}.
Then look for “Advanced” or “Show Details”, then “Proceed”,
“Continue” or “visit this website”.
To be sure, compare the SHA-256 fingerprint of the certificate:
{}
",
        fingerprint()
    )
}

/// The installation reads the output, and shows the rest as it is.
#[test]
fn the_first_setup_prints_only_the_code() {
    const FIRST: [&str; 3] = ["pair", "--browser", "--first-setup"];
    let (status, stdout, stderr) = run(&FIRST, &pair_browser("AB2C-D3EF"));
    assert_eq!((status, stdout.as_str()), (Some(0), "AB2C-D3EF\n"));
    assert_eq!(
        stderr,
        format!(
            "\
This code lets the first browser change everything, also the setup. Do not share it.
Open {ADDRESS} in a browser at home, and enter the code there.
The code works once, within 5 minutes.
Type a code only if you have just made one yourself.

{}",
            browser_warning()
        )
    );
    let (status, stdout, stderr) = run(&FIRST, &json!({"error": "not_first_setup"}));
    assert_eq!((status, stdout.as_str()), (Some(3), ""));
    assert_eq!(
        stderr,
        "\
Devices were paired here before, so this is not the first set-up. No code was made.
For a code that may also change the setup, run:
cassist-engine player pair --browser --setup
"
    );
    // One moment decides who was the first, so nobody is told yet that it is too late.
    let (status, stdout, stderr) = run(&FIRST, &json!({"error": "pairing_now"}));
    assert_eq!((status, stdout.as_str()), (Some(1), ""));
    assert!(stderr.starts_with("Another device is being paired just now. No code was made.\n"));
    // Nothing odd reaches the terminal as a fingerprint.
    let mut odd = pair_browser("AB2C-D3EF");
    odd["lan"]["pairbrowser"]["fingerprint"] = "\u{1b}[2J".into();
    let (status, _, stderr) = run(&FIRST, &odd);
    assert!(status == Some(0) && !stderr.contains("fingerprint"));
    // A store that cannot be read is never a first set-up, and no odd code is printed.
    for answer in [
        json!({"error": "lan_failed", "reason": "pairing_store_damaged"}),
        json!({"error": "lan_failed", "reason": "pairing_store_unsupported_version"}),
        json!({"error": "lan_starting"}),
        json!({"error": "clock_not_set"}),
        pair_browser("AB2CD3EF"),
        pair_browser("AB2C-D3E"),
        pair_browser("ab2c-d3ef"),
        pair_browser(""),
        pair(false, false),
    ] {
        let (status, stdout, _) = run(&FIRST, &answer);
        assert_eq!((status, stdout.as_str()), (Some(1), ""), "{answer}");
    }
}

#[test]
fn a_browser_code_comes_with_its_address_and_right() {
    let shown = accepted(&["pair", "--browser"], &pair_browser("AB2C-D3EF"));
    assert_eq!(
        shown,
        format!(
            "\
A browser that you pair sees the names of your music folders and files, and what
plays.
It can also control the player.
A pairing ends 90 days after its last use.

Open this address in the browser:

{ADDRESS}

{}
Then enter this code:

AB2C-D3EF

The code works once, within 5 minutes. It ends the browser code before it.
Do not share it with anyone else.
Type a code only if you have just made one yourself.
",
            browser_warning()
        )
    );
}

#[test]
fn a_full_list_says_who_can_use_a_browser_code() {
    let mut full = pair_browser("AB2C-D3EF");
    full["lan"]["pairbrowser"]["full"] = true.into();
    let (status, stdout, stderr) = run(&["pair", "--browser"], &full);
    assert!(status == Some(0) && stdout.contains("AB2C-D3EF"));
    assert!(stderr.starts_with("There is no free place for another device: 32 are paired."));
}

#[test]
fn a_wrong_clock_gives_no_code() {
    for answer in [json!({"error": "clock_behind"}), pair(false, true)] {
        let (status, stdout, stderr) = run(&["pair"], &answer);
        assert_eq!((status, stdout.as_str()), (Some(1), ""));
        let (clock, rest) = stderr.split_once('\n').unwrap();
        assert!(clock.starts_with("This computer's clock seems to be wrong. It says 20"));
        assert!(clock.ends_with(" UTC."));
        assert_eq!(
            rest,
            format!("{CORRECT_CLOCK}{CLOCK_WAS_AHEAD}No code was made.\n")
        );
    }
}

#[test]
fn requests_say_what_was_asked() {
    let cases: [(&[&str], Value); 6] = [
        (&["pair"], json!({"command": "pair", "right": "control"})),
        (
            &["pair", "--setup"],
            json!({"command": "pair", "right": "setup"}),
        ),
        (
            &["pair", "--view-only"],
            json!({"command": "pair", "right": "view"}),
        ),
        (
            &["pair", "--browser"],
            json!({"command": "pairbrowser", "right": "control", "firstOnly": false}),
        ),
        (
            &["pair", "--browser", "--first-setup"],
            json!({"command": "pairbrowser", "right": "setup", "firstOnly": true}),
        ),
        (&["paired"], json!({"command": "paired"})),
    ];
    for (args, request) in cases {
        let home = Home::new();
        let player = home.player(vec![line(&json!({"error": "lan_off"}))]);
        home.command(args).output().unwrap();
        assert_eq!(player.join().unwrap(), [request]);
    }
    // The second one begins with a dash, as a whole grant ID can.
    for id in ["3", "-AAAAAAAAAAAAAAAAAAAAA"] {
        let home = Home::new();
        let off = line(&json!({"error": "lan_off"}));
        let player = home.player(vec![off.clone(), off]);
        home.command(&["unpair", id]).output().unwrap();
        assert_eq!(
            player.join().unwrap(),
            [
                json!({"command": "paired"}),
                json!({"command": "unpair", "pairing": id}),
            ]
        );
    }
}

#[test]
fn paired_shows_age_and_time_left() {
    let entries = [
        entry(12, "control", PAST, FUTURE, true),
        // A wrong clock can cause both of these.
        entry(3, "view", FUTURE, PAST, false),
    ];
    let stdout = accepted(&["paired"], &paired(&entries, &[]));
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(lines[0], "Pairings, newest first:");
    assert!(lines[3].starts_with("12  control    "), "{stdout}");
    assert!(lines[3].contains(" days ago (2020-09-13 UTC)"));
    assert!(lines[3].contains("  in ") && lines[3].ends_with(" days"));
    assert_eq!(
        lines[4],
        "3   view only  in the future (2096-10-02 UTC)   in the future    ended"
    );
}

#[test]
fn paired_shows_none_and_thirty_two() {
    assert_eq!(
        accepted(&["paired"], &paired(&[], &[])),
        "No device is paired.\nTo pair one, run: cassist-engine player pair\n"
    );
    let highest = u32::MAX;
    let all: Vec<_> = (0..32)
        .map(|index| entry(highest - index, "control", PAST, FUTURE, false))
        .collect();
    let stdout = accepted(&["paired"], &paired(&all, &["pairing_no_place"]));
    let rows = |line: &&str| line.contains("  control    ") && line.contains(" (2020-09-13 UTC) ");
    assert_eq!(stdout.lines().filter(rows).count(), 32);
    assert!(stdout.ends_with(
        "
There is no free place for another device: 32 are paired.
To pair another one, remove a pairing first.
"
    ));
}

#[test]
fn paired_explains_each_problem() {
    for (name, expected) in [
        (
            "unsaved_removal",
            "\
A removal is not saved. If the player restarts, the removed device may be paired
again. Run this again in a minute. If this note stays, run the unpair command
again with the ID that you removed.",
        ),
        (
            "storage_full",
            "\
The disk was full when the pairings were last saved.
Free some space on the disk with the player's state folder.",
        ),
        (
            "save_failed",
            "\
The pairings could not be saved the last time.
Check the disk with the player's state folder.",
        ),
        (
            "storage_slow",
            "\
The player is still saving, and the disk takes long to answer.
Run this again in a minute. If this note stays, check the disk.",
        ),
        (
            "restart_needed",
            "\
Pairings can no longer be saved. A removed device may be paired again later.
Restart the player, check this list, and remove devices again if needed.",
        ),
        (
            "pairing_failed",
            "\
The player could not finish the last pairing.
To try again with a new code, run: cassist-engine player pair",
        ),
        (
            "address_changed",
            "\
The address of this player was changed. The pairings are still valid. If a device
still uses the old address, enter the new one there, or pair it again.
To see the address, run: cassist-engine player status
Home Assistant asks for a new code too: select Reconfigure there.
If you restored a backup, check this list: devices that you removed since then
may be paired again.",
        ),
        (
            "new_problem",
            "The player reports something this command does not know: new_problem",
        ),
        (
            "\u{1b}[2J",
            "The player reports something this command does not know: a name that cannot be shown",
        ),
    ] {
        let stdout = accepted(&["paired"], &paired(&[], &[name]));
        let (_, problem) = stdout.split_once("\n\n").unwrap();
        assert_eq!(problem, format!("{expected}\n"), "{name}");
    }
    let stdout = accepted(&["paired"], &paired(&[], &["clock_behind"]));
    assert!(stdout.contains("\nThis computer's clock seems to be wrong. It says "));
    let refused = "Until then, the player refuses to pair a device.\n";
    assert!(stdout.ends_with(&format!("{CORRECT_CLOCK}{refused}{CLOCK_WAS_AHEAD}")));
    // Repeating the removal does not help before the restart.
    let both = ["unsaved_removal", "restart_needed"];
    let stdout = accepted(&["paired"], &paired(&[], &both));
    assert!(!stdout.contains("A removal is not saved."));
}

#[test]
fn unpair_succeeds_only_if_saved() {
    const WHICH: &str = "Pairing 3 (control, paired in the future, 2096-10-02 UTC) is removed.\n";
    let saved = |text: String| (Some(0), text, String::new());
    assert_eq!(
        unpair("3", &removal(Some(3), true, "saved")),
        saved(format!("{WHICH}This is saved.\n"))
    );
    // The grant ID of a code that nobody used.
    assert_eq!(
        unpair("AAAAAAAAAAAAAAAAAAAAAA", &removal(None, true, "saved")),
        saved("This code can no longer be used.\nThis is saved.\n".into())
    );
    // Repeated after it was not saved.
    assert_eq!(
        unpair("7", &removal(Some(7), false, "saved")),
        saved("No device is paired with ID 7.\nThis is saved.\n".into())
    );
    assert_eq!(
        unpair("AAAAAAAAAAAAAAAAAAAAAA", &removal(None, false, "saved")),
        saved("No device is paired with this ID.\nThis is saved.\n".into())
    );
    for (state, problem) in [
        (
            "not_saved",
            "\
But this is not saved. If the player restarts, the device may be paired again.
Run this again:
cassist-engine player unpair 3
If that does not help, this shows more: cassist-engine player paired
",
        ),
        (
            "still_saving",
            "\
But the player is still saving this. If it restarts too early, the device may be
paired again. To check that it is saved, run this again:
cassist-engine player unpair 3
",
        ),
        (
            "directory_replaced",
            "\
But a restart of the player may bring the device back: the player's state folder
was replaced, or could not be checked. Check that folder. Then run this again:
cassist-engine player unpair 3
",
        ),
        (
            "half_saved",
            "\
The player's answer about saving this is new to this command: half_saved
So it is not known whether this is saved.
To see the pairings, run: cassist-engine player paired
",
        ),
    ] {
        assert_eq!(
            unpair("3", &removal(Some(3), true, state)),
            failed(&format!("{WHICH}{problem}"))
        );
    }
}

#[test]
fn unpair_does_not_say_that_an_unknown_id_was_paired() {
    for id in ["0", "4294967296", "9999999999"] {
        assert_eq!(
            unpair(id, &removal(None, false, "removed_before")),
            failed(
                "\
There is no pairing with this ID. Nothing was removed.
To see the pairings, run: cassist-engine player paired
"
            )
        );
    }
}

#[test]
fn unpair_goes_on_without_the_list() {
    let answers = vec![
        line(&json!({"error": "timed_out"})),
        line(&removal(Some(3), true, "saved")),
    ];
    assert_eq!(
        run_raw(&["unpair", "3"], answers),
        (
            Some(0),
            "Pairing 3 is removed.\nThis is saved.\n".into(),
            String::new()
        )
    );
}

#[test]
fn refusals_say_what_to_do_next() {
    for (answer, expected) in [
        (
            json!({"error": "lan_off"}),
            "\
Network control of this player is off, so it cannot be used from other devices.
With the installer, turn it on with its command \"lan on --address ADDRESS\".
Otherwise start the player with the options --state FOLDER and
--lan-address ADDRESS:PORT. If it has --lan-listener none, leave that out.
Its --device must begin with plughw:. With --speakers, it needs no --device.
",
        ),
        (
            json!({"error": "lan_starting"}),
            "\
Network control of this player is still starting.
Wait a few seconds. Then run this again.
",
        ),
        (
            json!({"error": "certificate_renewing"}),
            "\
The clock of this computer was changed. The player is making a new certificate for
devices, which takes about 10 minutes.
Check that the date and time are right, and leave the player running. Then run this
again. The pairings stay as they are.
No code was made.
",
        ),
        (
            json!({"error": "lan_failed", "reason": "lan_port_in_use"}),
            "\
Network control of this player is not running.
Another program uses the player's port.
Stop that program.
The player tries again by itself. To check, run: cassist-engine player status
",
        ),
        (
            json!({"error": "lan_failed", "reason": "identity_no_space"}),
            "\
Network control of this player is not running.
The disk with the player's state folder is full.
Free some space there.
Then restart the player.
",
        ),
        (
            json!({"error": "lan_failed", "reason": "pairing_store_other_identity"}),
            "\
Network control of this player is not running.
The saved pairings belong to another key than the one in the state folder.
Usually, only a part of that folder was restored or replaced.
1. Stop the player itself.
   With the installer's service: systemctl --user stop cassist-player
   Otherwise: press Ctrl+C in the terminal where it runs.
   The command \"player stop\" only ends the music and is not enough.
2. Open the player's state folder, with: chmod 700 FOLDER
   With the installer's service, FOLDER is ~/.local/state/cassist-player, or
   cassist-player in the folder that XDG_STATE_HOME names.
   Otherwise it is what the option --state names.
   To keep the pairings, restore that whole folder from one backup. Its folders
   \"identity\" and \"pairings\" belong together. Only if you cannot do that, rename
   \"pairings\" in it to an unused name, such as \"pairings-old\". Every device
   must then be paired again.
3. Close the folder again, with: chmod 400 FOLDER
   Then start the player.
   With the installer's service: systemctl --user start cassist-player
   Otherwise: start it with --state and --lan-address as before.
   After a restore, check the list of pairings: devices that you removed since
   that backup may be paired again.
",
        ),
        (
            json!({"error": "lan_failed", "reason": "pairing_clock_ahead"}),
            "\
Network control of this player is not running.
This computer's clock is far ahead of the time in the saved pairings.
Correct the date and time.
The player tries again by itself. To check, run: cassist-engine player status
",
        ),
        (
            json!({"error": "lan_failed", "reason": "pairing_stored_clock_ahead"}),
            "\
Network control of this player is not running.
The time in the saved pairings is far ahead of this computer's clock.
This is normal until this computer has set its clock after a start. The player
tries again by itself. To check, run: cassist-engine player status
If the date or time is wrong, correct it. Only if both are right and this
message stays, the clock was far ahead before, and every device must be paired
again:
1. Stop the player itself.
   With the installer's service: systemctl --user stop cassist-player
   Otherwise: press Ctrl+C in the terminal where it runs.
   The command \"player stop\" only ends the music and is not enough.
2. Open the player's state folder, with: chmod 700 FOLDER
   With the installer's service, FOLDER is ~/.local/state/cassist-player, or
   cassist-player in the folder that XDG_STATE_HOME names.
   Otherwise it is what the option --state names.
   In it, rename the folder \"pairings\" to an unused name, such as
   \"pairings-old\". Change nothing else there.
3. Close the folder again, with: chmod 400 FOLDER
   Then start the player.
   With the installer's service: systemctl --user start cassist-player
   Otherwise: start it with --state and --lan-address as before.
",
        ),
        (
            json!({"error": "lan_failed", "reason": "new_reason"}),
            "\
Network control of this player is not running.
For a reason this command does not know: new_reason
Restart the player. If this stays, look at the player's own messages.
",
        ),
        (
            json!({"error": "lan_player_not_offered"}),
            "\
This version of the player cannot be used from other devices yet.
No code was made. There is nothing you need to do.
",
        ),
        (
            json!({"error": "pairing_no_place"}),
            "\
There is no free place for another device: 32 are paired.
Remove one first. To see them, run: cassist-engine player paired
",
        ),
        (
            json!({"error": "pairing_capacity"}),
            "\
Too many codes were made in the last few minutes, and not used.
Wait 5 minutes. Then run this again.
",
        ),
        (
            json!({"error": "clock_not_set"}),
            "\
This computer's clock is not set, so no device can be paired.
Correct the date and time. Then run this again.
",
        ),
        (
            json!({"error": "shutting_down"}),
            "\
The player is stopping.
Start it again. Then run this again.
",
        ),
        (
            json!({"error": "malformed_request"}),
            "\
The player did not understand this command. It may be an older version.
Restart the player. Then run this again.
",
        ),
        (
            json!({"error": "timed_out"}),
            "\
The player did not answer in time.
Wait a few seconds. Then run this again.
",
        ),
        (
            json!({"error": "new_error"}),
            "\
The player refused this for a reason this command does not know: new_error
Wait a few seconds. Then run this again.
",
        ),
    ] {
        assert_eq!(run(&["pair"], &answer), failed(expected), "{answer}");
    }
}

#[test]
fn a_player_that_ends_or_answers_nonsense_is_reported() {
    const UNUSABLE: &str = "\
The player gave no answer that this command can use.
It may have stopped, or it may be another version than this command.
To check the player, run: cassist-engine player status
";
    let whole = line(&pair(false, false));
    let mut other_address = pair(false, false);
    other_address["lan"]["pair"]["address"] = json!("https://192.168.1.20:8443\u{1b}[2J");
    let mut new_field = pair(false, false);
    new_field["lan"]["pair"]["more"] = json!(1);
    let mut bad_code = pair(false, false);
    bad_code["lan"]["pair"]["code"] = json!(format!("{}\n", code()));
    for answer in [
        String::new(),
        whole[..whole.len() / 2].into(),
        // Whole, but without its end.
        whole.trim_end().into(),
        line(&other_address),
        line(&new_field),
        line(&bad_code),
        line(&json!({})),
        line(&paired(&[], &[])),
    ] {
        // No part of a code either.
        assert_eq!(run_raw(&["pair"], vec![answer]), failed(UNUSABLE));
    }
    assert_eq!(
        run_raw(&["unpair", "3"], vec![String::new(), String::new()]),
        failed(&format!(
            "{UNUSABLE}\
It is not known whether the pairing was removed.
To check, run: cassist-engine player paired
"
        ))
    );
}

#[test]
fn without_a_player_it_claims_no_cause() {
    let home = Home::new();
    for args in [&["pair"][..], &["paired"], &["unpair", "3"]] {
        let output = home.command(args).output().unwrap();
        assert_eq!(shown(output), failed(NO_PLAYER), "{args:?}");
        let output = home.command(args).env_remove("XDG_RUNTIME_DIR").output();
        assert_eq!(
            shown(output.unwrap()),
            failed(
                "\
This command cannot look for a player: this login has no private runtime folder.
Log in directly as the user who started the player, without sudo or su.
Then run this again.
"
            )
        );
    }
}

#[test]
fn wrong_arguments_show_the_right_ones() {
    let home = Home::new();
    let table: [(&[&[&str]], &str); 3] = [
        (
            &[
                &["pair", "--view"],
                &["pair", "--view-only", "x"],
                &["pair", "--first-setup"],
                &["pair", "--browser", "--first-setup", "x"],
            ],
            "\
This command does not take these options. Run one of these:
cassist-engine player pair
cassist-engine player pair --view-only
cassist-engine player pair --setup
With --setup, the device can also change the setup and remove other devices.
For a web browser, put --browser before the other option:
cassist-engine player pair --browser
cassist-engine player pair --browser --setup
",
        ),
        (
            &[&["paired", "x"]],
            "\
This command takes no options. Run:
cassist-engine player paired
",
        ),
        (
            &[
                &["unpair"],
                &["unpair", ""],
                &["unpair", "+3"],
                &["unpair", "12345678901"],
                &["unpair", "AAAAAAAAAAAAAAAAAAAAA"],
                &["unpair", "3", "4"],
            ],
            "\
This command takes one ID from the list of pairings. To see the list, run:
cassist-engine player paired
To remove the pairing with ID 3, for example, run:
cassist-engine player unpair 3
",
        ),
    ];
    for (cases, expected) in table {
        for args in cases {
            let output = home.command(args).output().unwrap();
            assert_eq!(shown(output), failed(expected), "{args:?}");
        }
    }
}

#[test]
fn an_output_that_nobody_reads_is_an_error_without_a_panic() {
    let home = Home::new();
    let closed = || {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        writer
    };
    let player = home.player(vec![line(&pair(false, false)); 2]);
    let output = home.command(&["pair"]).stdout(closed()).output().unwrap();
    let expected = failed("The answer could not be shown. Run this again.\n");
    assert_eq!(shown(output), expected);
    let mut command = home.command(&["pair"]);
    let status = command.stdout(closed()).stderr(closed()).status().unwrap();
    // 101 would be a panic.
    assert_eq!(status.code(), Some(1));
    player.join().unwrap();

    // A full disk behind standard output.
    let home = Home::new();
    let player = home.player(vec![line(&pair(false, false))]);
    let full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let output = home.command(&["pair"]).stdout(full).output().unwrap();
    assert_eq!(shown(output), expected);
    player.join().unwrap();
    for args in [&["paired", "x"][..], &["unknown"]] {
        let status = home.command(args).stderr(closed()).status().unwrap();
        assert_eq!(status.code(), Some(1));
    }
}

#[test]
fn status_keeps_its_line_and_explains_network_control() {
    let plain = json!({
        "state": "stopped", "track": null, "renderedPositionMs": 0,
        "error": null, "presentation": "unknown",
    });
    // Byte for byte as before network control existed.
    let unchanged = r#"{"state":"stopped","track":null,"renderedPositionMs":0,"error":null,"presentation":"unknown"}"#;
    assert_eq!(
        run(&["status"], &json!({ "status": plain })),
        (Some(0), format!("{unchanged}\n"), String::new())
    );
    let cases = [
        (
            json!({"state": "running", "address": ADDRESS}),
            "\
Network control of this player is on.
Its address is:
https://192.168.1.20:8443
",
        ),
        (
            json!({"state": "running", "reason": "home_network_unknown"}),
            "\
Network control of this player is on, but no other device can connect now.
The player cannot read the network of this computer, so it does not know which
devices are at home. It tries again by itself, at least once a minute.
If this stays, look at the player's own messages.
",
        ),
        (
            json!({"state": "running", "reason": "no_home_network",
                   "saw": ["public_address", "tunnel", "new_word"]}),
            "\
Network control of this player is on, but no other device can connect.
Cassist finds no home network on this computer, so only this computer can connect.
It found: a VPN or a virtual machine.
It found: only a public address, as on a rented server.
Cassist's guide says what to do: look for no_home_network in local-player.md.
",
        ),
        (
            json!({"state": "running", "reason": "no_private_address"}),
            "\
Network control of this player is on, but no new device can be paired now: this
computer has no private address in your home network that stays. Check its cable or
Wi-Fi, and your router. The player goes on by itself once it has one.
",
        ),
        (
            json!({"state": "running", "reason": "network_card_unclear",
                   "cards": ["br0", "vxlan0", "eth1"], "closed": [["br0", "vxlan0"]]}),
            "\
Network control of this player is on.
Cassist does not know whether everybody behind vxlan0 is at home. So the whole
bridge br0 stays closed: no other device gets in over it.
Cassist cannot tell whether everybody on this network card is at home, so no
other device gets in over it: eth1.
Devices on another card in the same network can be shut out too, for example if
this computer uses a cable and Wi-Fi at once.
",
        ),
        (
            json!({"state": "starting"}),
            "\
Network control of this player is still starting.
Wait a few seconds. Then run this again.
",
        ),
        (
            json!({"state": "failed", "reason": "lan_address_missing", "address": ADDRESS}),
            "\
Network control of this player is not running.
This computer does not have the address that the player should use.
Check the network. The player tries again by itself. If your router has given
this computer a new address:
1. To change nothing on your devices, give it the old one again, for example
   with a reservation in your router. The player then turns network control on
   by itself.
2. Or give the player the new address. All pairings stay valid, but you have to
   enter the new address on each device.
   With the installer, run its command \"lan on --address NEW\".
   Otherwise start the player with the new address.
To check, run: cassist-engine player status
Its address is:
https://192.168.1.20:8443
",
        ),
        (
            json!({"state": "failed", "reason": "new_reason"}),
            "\
Network control of this player is not running.
For a reason this command does not know: new_reason
Restart the player. If this stays, look at the player's own messages.
",
        ),
        (
            json!({"state": "off", "reason": "new_reason"}),
            "\
Network control of this player is off.
For a reason this command does not know: new_reason
Restart the player. If this stays, look at the player's own messages.
",
        ),
        (
            json!({"state": "resting"}),
            "Network control of this player is in a state this command does not know: resting\n",
        ),
    ];
    for (lan, words) in cases {
        let mut status = plain.clone();
        status["lan"] = lan.clone();
        let (code, stdout, stderr) = run(&["status"], &json!({ "status": status }));
        assert_eq!((code, stderr.as_str()), (Some(0), words));
        let shown: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(shown["lan"], lan);
        assert_eq!(stdout.lines().count(), 1);
    }
}

#[test]
fn other_commands_keep_their_short_errors() {
    for error in ["lan_unavailable", "not_active"] {
        let answer = json!({ "error": error });
        assert_eq!(run(&["next"], &answer), failed(&format!("{error}\n")));
    }
    let home = Home::new();
    let cases: [(&[&str], &str); 3] = [
        (&["next"], "not_running\n"),
        (&["unknown"], "invalid_arguments\n"),
        (&[], "invalid_arguments\n"),
    ];
    for (args, error) in cases {
        let output = home.command(args).output().unwrap();
        assert_eq!(shown(output), failed(error));
    }
}
