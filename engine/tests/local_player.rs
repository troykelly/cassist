// SPDX-License-Identifier: Apache-2.0
//! Runs the real player server and client with stub decoder and output programs.
#![cfg(target_os = "linux")]

use nix::{
    sys::{
        signal::{kill, Signal},
        stat::Mode,
    },
    unistd::{mkfifo, Pid},
};
use serde_json::{json, Value};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::{
        ffi::OsStringExt,
        fs::{symlink, DirBuilderExt, PermissionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicU32, Ordering},
        Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(20);
const DEVICE: &str = "stub-device";
/// 100 minutes at 48 kHz: ten minutes even at the stub output's speed.
const LONG: &str = "288000000";

/// A track holds its length in frames; anything else fails to decode.
const FFMPEG: &str = r#"#!/usr/bin/python3 -ISB
import os, struct, sys
args = sys.argv[1:]
root = os.path.dirname(sys.argv[0])
def log(name, line):
    with open(os.path.join(root, name), "a") as out:
        out.write(line + "\n")
log("pids", str(os.getpid()))
log("ffmpeg.log", " ".join(args))
with open(args[args.index("-i") + 1].removeprefix("file:")) as track:
    text = track.read()
if not text.isdigit():
    sys.exit(1)
start = float(args[args.index("-ss") + 1]) if "-ss" in args else 0.0
left = max(0, int(text) - round(start * 48000))
block = struct.pack("<2f", 0.5, 0.5) * 2400
while left:
    frames = min(left, 2400)
    sys.stdout.buffer.write(block[:frames * 8])
    left -= frames
sys.stdout.buffer.flush()
"#;

/// Consumes audio at ten times real time, logging each 50 ms block as 1 when it
/// holds any signal and 0 when it is silence.
const APLAY: &str = r#"#!/usr/bin/python3 -ISB
import os, sys, time
root = os.path.dirname(sys.argv[0])
with open(os.path.join(root, "pids"), "a") as out:
    out.write(str(os.getpid()) + "\n")
with open(os.path.join(root, "aplay.log"), "a") as out:
    out.write(" ".join(sys.argv[1:]) + "\n")
with open(os.path.join(root, "heard"), "a", buffering=1) as out:
    while block := sys.stdin.buffer.read(9600):
        out.write("1\n" if any(block) else "0\n")
        time.sleep(0.005)
"#;

/// One test at a time: a fork elsewhere could hold a new stub open for writing.
static SERIAL: Mutex<()> = Mutex::new(());
static NEXT: AtomicU32 = AtomicU32::new(0);

struct Fixture {
    root: PathBuf,
    server: Option<Child>,
    _serial: MutexGuard<'static, ()>,
}

impl Fixture {
    /// Prepares directories and stubs without starting a server.
    fn idle() -> Self {
        let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let root = std::env::temp_dir().join(format!(
            "cassist-player-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut private = fs::DirBuilder::new();
        private.mode(0o700);
        private.create(&root).unwrap();
        let fixture = Self {
            root,
            server: None,
            _serial: serial,
        };
        private.create(fixture.path("run")).unwrap();
        fs::create_dir(fixture.path("library")).unwrap();
        for (name, text) in [("ffmpeg", FFMPEG), ("aplay", APLAY)] {
            let path = fixture.path(name);
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fixture
    }

    fn started() -> Self {
        let mut fixture = Self::idle();
        fixture.start();
        fixture
    }

    fn start(&mut self) {
        assert!(self.server.is_none());
        self.server = Some(self.spawn_server());
        self.wait("server to answer", |fixture| fixture.client(&["status"]).0);
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn socket(&self) -> PathBuf {
        self.path("run/cassist/player.sock")
    }

    fn track(&self, name: &str, text: &str) {
        let path = self.path("library").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cassist-engine"));
        command
            .arg("player")
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .stdin(Stdio::null());
        command
    }

    fn spawn_server(&self) -> Child {
        self.command()
            .arg("serve")
            .arg("--library")
            .arg(self.path("library"))
            .args(["--device", DEVICE])
            .arg("--ffmpeg")
            .arg(self.path("ffmpeg"))
            .arg("--aplay")
            .arg(self.path("aplay"))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// Returns success, stdout and stderr. The client enforces its own deadline.
    fn client<S: AsRef<OsStr>>(&self, args: &[S]) -> (bool, String, String) {
        let output = self.command().args(args).output().unwrap();
        (
            output.status.success(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }

    fn accept(&self, args: &[&str]) {
        assert_eq!(
            self.client(args),
            (true, String::new(), String::new()),
            "{args:?}"
        );
    }

    fn refuse<S: AsRef<OsStr>>(&self, args: &[S], category: &str) {
        assert_eq!(
            self.client(args),
            (false, String::new(), format!("{category}\n"))
        );
    }

    fn status(&self) -> Value {
        let (accepted, stdout, stderr) = self.client(&["status"]);
        assert!(accepted, "{stderr}");
        serde_json::from_str(&stdout).unwrap()
    }

    fn position(&self) -> u64 {
        self.status()["renderedPositionMs"].as_u64().unwrap()
    }

    fn lines(&self, name: &str) -> Vec<String> {
        fs::read_to_string(self.path(name))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn wait(&self, what: &str, ready: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + LIMIT;
        while !ready(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits for signal to reach the output after everything heard so far.
    fn wait_for_signal(&self) {
        let before = self.lines("heard").len();
        self.wait("signal", |fixture| {
            fixture
                .lines("heard")
                .iter()
                .skip(before)
                .any(|block| block == "1")
        });
    }

    /// Waits until the output has received only silence for one second of audio.
    fn wait_for_silence(&self) {
        let before = self.lines("heard").len();
        self.wait("silence", |fixture| {
            let heard = fixture.lines("heard");
            heard.len() >= before + 20 && heard.iter().rev().take(20).all(|block| block == "0")
        });
    }

    fn play_long_track(&self) {
        self.track("long.flac", LONG);
        self.accept(&["play", "long.flac"]);
        self.wait_for_signal();
    }

    fn assert_undisturbed(&self) {
        let status = self.status();
        assert_eq!(status["state"], "playing");
        assert_eq!(status["track"], "long.flac");
        assert_eq!(self.lines("ffmpeg.log").len(), 1);
        assert_eq!(self.lines("aplay.log").len(), 1);
        self.wait_for_signal();
    }

    /// Every stub started so far has exited and been reaped.
    fn children_gone(&self) -> bool {
        self.lines("pids")
            .iter()
            .all(|pid| !Path::new("/proc").join(pid).exists())
    }

    /// Sends raw bytes, optionally ends the stream, and returns the error.
    fn raw(&self, bytes: &[u8], finish: bool) -> Value {
        let mut stream = self.connect();
        stream.write_all(bytes).unwrap();
        if finish {
            stream.shutdown(Shutdown::Write).unwrap();
        }
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn connect(&self) -> UnixStream {
        let stream = UnixStream::connect(self.socket()).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.set_write_timeout(Some(LIMIT)).unwrap();
        stream
    }

    fn signal_server(&mut self, signal: Signal) -> (ExitStatus, String) {
        let server = self.server.take().unwrap();
        kill(Pid::from_raw(server.id().try_into().unwrap()), signal).unwrap();
        finish(server)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(mut server) = self.server.take() {
            // Ask first, so that a failed test does not leave stubs running.
            if let Ok(pid) = server.id().try_into() {
                let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
            }
            let deadline = Instant::now() + LIMIT;
            while matches!(server.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = server.kill();
            let _ = server.wait();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Waits for a process to exit, killing it at the deadline.
fn finish(mut process: Child) -> (ExitStatus, String) {
    let deadline = Instant::now() + LIMIT;
    let status = loop {
        if let Some(status) = process.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = process.kill();
            let _ = process.wait();
            panic!("process did not exit");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut stderr = String::new();
    process
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    (status, stderr)
}

fn stopped() -> Value {
    json!({
        "state": "stopped",
        "track": null,
        "renderedPositionMs": 0,
        "error": null,
        "presentation": "unknown",
    })
}

#[test]
fn lists_one_directory_safely() {
    let fixture = Fixture::started();
    for name in [
        "b.MP3",
        "a.flac",
        "c.m4a",
        "d.aac",
        "e.wav",
        "notes.txt",
        "new\nline.flac",
        "escape\u{1b}[2J.flac",
        "albums/one.flac",
        "albums/deep/two.flac",
    ] {
        fixture.track(name, LONG);
    }
    let library = fixture.path("library");
    let not_utf8 = OsString::from_vec(b"bad\xff.flac".to_vec());
    fs::write(library.join(&not_utf8), LONG).unwrap();
    symlink("a.flac", library.join("link.flac")).unwrap();
    mkfifo(&library.join("pipe.flac"), Mode::S_IRWXU).unwrap();

    assert_eq!(
        fixture.client(&["list"]),
        (
            true,
            "a.flac\nalbums/\nb.MP3\nc.m4a\nd.aac\ne.wav\n".to_owned(),
            "unsupported_names 3\n".to_owned()
        )
    );
    for path in ["albums", "albums/"] {
        assert_eq!(
            fixture.client(&["list", path]),
            (
                true,
                "albums/deep/\nalbums/one.flac\n".to_owned(),
                String::new()
            )
        );
    }
    fixture.refuse(&["list", ".."], "path_refused");
    fixture.refuse(&["list", "/"], "path_refused");
    fixture.refuse(&["list", "missing"], "not_found");
    fixture.refuse(&[OsString::from("play"), not_utf8], "path_refused");
    assert_eq!(fixture.status(), stopped());
}

#[test]
fn reports_a_truncated_list() {
    let fixture = Fixture::started();
    for index in 0..1_025 {
        fixture.track(&format!("{index:04}.wav"), "");
    }
    let (accepted, stdout, stderr) = fixture.client(&["list"]);
    assert!(accepted);
    assert_eq!(stdout.lines().count(), 1_024);
    assert_eq!(stdout.lines().next(), Some("0000.wav"));
    assert_eq!(stdout.lines().last(), Some("1023.wav"));
    assert_eq!(stderr, "list_truncated\n");
}

#[test]
fn plays_pauses_resumes_seeks_and_stops() {
    let fixture = Fixture::started();
    assert_eq!(fixture.status(), stopped());
    fixture.play_long_track();
    let mut status = fixture.status();
    status["renderedPositionMs"] = json!(0);
    assert_eq!(
        status,
        json!({
            "state": "playing",
            "track": "long.flac",
            "renderedPositionMs": 0,
            "error": null,
            "presentation": "unknown",
        })
    );
    assert!(fixture.lines("aplay.log")[0].ends_with(&format!("-D {DEVICE}")));

    fixture.accept(&["pause"]);
    fixture.wait_for_silence();
    let paused = fixture.status();
    assert_eq!(paused["state"], "paused");
    assert!(paused["renderedPositionMs"].as_u64().unwrap() > 0);
    fixture.wait_for_silence();
    assert_eq!(fixture.status(), paused);

    fixture.accept(&["resume"]);
    fixture.wait_for_signal();
    assert_eq!(fixture.status()["state"], "playing");
    assert_eq!(fixture.lines("ffmpeg.log").len(), 1);

    fixture.accept(&["seek", "90000"]);
    fixture.wait("seek forwards", |fixture| fixture.position() > 90_000);
    let decoders = fixture.lines("ffmpeg.log");
    assert_eq!(decoders.len(), 2);
    assert!(decoders[1].contains("-ss 90.000 "));

    // A seek while paused stays paused at the new position.
    fixture.accept(&["pause"]);
    fixture.accept(&["seek", "5000"]);
    fixture.wait_for_silence();
    let paused = fixture.status();
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["renderedPositionMs"], 5_000);
    fixture.accept(&["resume"]);
    fixture.wait_for_signal();
    assert!((5_000..90_000).contains(&fixture.position()));

    fixture.accept(&["stop"]);
    assert_eq!(fixture.status(), stopped());
    assert!(fixture.children_gone());
    fixture.accept(&["stop"]);
}

#[test]
fn ends_and_fails_tracks() {
    let fixture = Fixture::started();
    for (name, format) in [
        ("a.flac", "flac"),
        ("b.mp3", "mp3"),
        ("c.m4a", "mov"),
        ("d.AAC", "aac"),
        ("e.wav", "wav"),
    ] {
        fixture.track(name, "24000");
        fixture.accept(&["play", name]);
        fixture.wait("end of track", |fixture| fixture.status() == stopped());
        assert!(fixture.children_gone());
        let decoders = fixture.lines("ffmpeg.log");
        assert!(decoders.last().unwrap().contains(&format!("-f {format} ")));
    }
    assert!(fixture.lines("heard").iter().any(|block| block == "1"));

    fixture.track("broken.flac", "not audio");
    fixture.accept(&["play", "broken.flac"]);
    fixture.wait("failure", |fixture| fixture.status()["state"] == "failed");
    let status = fixture.status();
    assert_eq!(status["track"], "broken.flac");
    assert_eq!(status["error"], "decoder_failed");
    fixture.accept(&["stop"]);
    assert_eq!(fixture.status(), stopped());
    assert!(fixture.children_gone());
}

#[test]
fn refuses_files_outside_the_library() {
    let fixture = Fixture::started();
    fixture.play_long_track();
    let library = fixture.path("library");
    let outside = fixture.path("outside.flac");
    fs::write(&outside, LONG).unwrap();
    fixture.track("notes.txt", LONG);
    fixture.track("swapped.flac", LONG);
    fixture.track("inside/track.flac", LONG);
    symlink(&outside, library.join("link.flac")).unwrap();
    symlink("long.flac", library.join("inner.flac")).unwrap();
    symlink("inside", library.join("linked")).unwrap();
    symlink(&fixture.root, library.join("escape")).unwrap();
    fs::create_dir(library.join("folder.flac")).unwrap();
    mkfifo(&library.join("pipe.flac"), Mode::S_IRWXU).unwrap();

    // Listed as a regular file, then replaced before it is played.
    let (_, listed, _) = fixture.client(&["list"]);
    assert!(listed.lines().any(|line| line == "swapped.flac"));
    fs::remove_file(library.join("swapped.flac")).unwrap();
    symlink(&outside, library.join("swapped.flac")).unwrap();

    for (path, category) in [
        ("../outside.flac", "path_refused"),
        ("inside/../../outside.flac", "path_refused"),
        ("inside/../long.flac", "path_refused"),
        (outside.to_str().unwrap(), "path_refused"),
        ("link.flac", "path_refused"),
        ("inner.flac", "path_refused"),
        ("linked/track.flac", "path_refused"),
        ("escape/outside.flac", "path_refused"),
        ("swapped.flac", "path_refused"),
        ("pipe.flac", "not_a_regular_file"),
        ("folder.flac", "not_a_regular_file"),
        ("notes.txt", "unsupported_type"),
        ("missing.flac", "not_found"),
        ("", "path_refused"),
    ] {
        fixture.refuse(&["play", path], category);
    }
    fixture.refuse(&["list", "linked"], "path_refused");
    fixture.refuse(&["list", "escape"], "path_refused");
    fixture.assert_undisturbed();
}

#[test]
fn refuses_bad_requests_without_disturbing_playback() {
    let fixture = Fixture::started();
    fixture.play_long_track();

    let malformed = json!({ "error": "malformed_request" });
    for request in [
        "\n",
        "not json\n",
        "[]\n",
        "{}\n",
        "{\"command\":\"erase\"}\n",
        "{\"command\":\"stop\",\"extra\":1}\n",
        "{\"command\":\"play\"}\n",
        "{\"command\":\"play\",\"path\":7}\n",
        "{\"command\":\"seek\",\"milliseconds\":-1}\n",
        "{\"command\":\"stop\"}\n{\"command\":\"stop\"}\n",
    ] {
        assert_eq!(fixture.raw(request.as_bytes(), false), malformed);
    }
    assert_eq!(fixture.raw(b"{\"command\":\"stop\"}", true), malformed);
    assert_eq!(fixture.raw(b"\xff\xfe\n", false), malformed);

    // The largest request is accepted; one more byte is not.
    let mut request = b"{\"command\":\"status\"}".to_vec();
    request.resize(4_095, b' ');
    request.push(b'\n');
    assert_eq!(fixture.raw(&request, false)["status"]["state"], "playing");
    request.insert(4_095, b' ');
    assert_eq!(
        fixture.raw(&request, false),
        json!({ "error": "request_too_large" })
    );
    fixture.refuse(&["play", "a".repeat(5_000).as_str()], "request_too_large");

    for args in [
        &["seek"][..],
        &["seek", "-1"],
        &["seek", "soon"],
        &["pause", "now"],
        &["play"],
        &["play", "a.flac", "b.flac"],
        &["erase"],
        &["serve"],
        &["serve", "--library", "relative"],
    ] {
        fixture.refuse(args, "invalid_arguments");
    }
    fixture.assert_undisturbed();
}

#[test]
fn recovers_from_silent_connections() {
    let fixture = Fixture::started();
    // More than the server serves at once, none of which sends a request.
    let silent: Vec<_> = (0..9).map(|_| fixture.connect()).collect();
    assert_eq!(fixture.status(), stopped());
    let mut line = String::new();
    BufReader::new(&silent[0]).read_line(&mut line).unwrap();
    assert_eq!(line, "{\"error\":\"request_timed_out\"}\n");
}

#[test]
fn allows_one_private_server() {
    let fixture = Fixture::started();
    let mode = |path: PathBuf| fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(fixture.path("run/cassist")), 0o700);
    assert_eq!(mode(fixture.socket()), 0o600);
    fixture.play_long_track();

    let (status, stderr) = finish(fixture.spawn_server());
    assert_eq!(status.code(), Some(1));
    assert_eq!(stderr, "already_running\n");
    fixture.assert_undisturbed();
}

#[test]
fn recovers_a_stale_socket_but_keeps_other_files() {
    let mut fixture = Fixture::started();
    let (status, _) = fixture.signal_server(Signal::SIGKILL);
    assert!(!status.success());
    assert!(fixture.socket().exists());
    fixture.refuse(&["status"], "not_running");

    fixture.start();
    assert_eq!(fixture.status(), stopped());
    let (status, stderr) = fixture.signal_server(Signal::SIGINT);
    assert!(status.success());
    assert_eq!(stderr, "");
    assert!(!fixture.socket().exists());

    fs::write(fixture.socket(), "keep").unwrap();
    let (status, stderr) = finish(fixture.spawn_server());
    assert_eq!(status.code(), Some(1));
    assert_eq!(stderr, "socket_refused\n");
    assert_eq!(fs::read_to_string(fixture.socket()).unwrap(), "keep");
}

#[test]
fn termination_leaves_no_children_or_socket() {
    let mut fixture = Fixture::started();
    fixture.play_long_track();
    assert_eq!(fixture.lines("pids").len(), 2);
    assert!(!fixture.children_gone());

    let (status, stderr) = fixture.signal_server(Signal::SIGTERM);
    assert!(status.success());
    assert_eq!(stderr, "");
    assert!(fixture.children_gone());
    assert!(!fixture.socket().exists());
    fixture.refuse(&["status"], "not_running");
}
