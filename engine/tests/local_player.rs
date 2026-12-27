// SPDX-License-Identifier: Apache-2.0
//! Runs the real player server and client with stub decoder and output programs.
#![cfg(target_os = "linux")]

use nix::{
    libc,
    sys::{
        signal::{kill, Signal},
        stat::Mode,
    },
    unistd::{mkfifo, Pid},
};
use serde_json::{json, Value};
use sha2::Digest as _;
use std::{
    cell::Cell,
    ffi::{OsStr, OsString},
    fs,
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    ops::Range,
    os::fd::OwnedFd,
    os::unix::{
        ffi::OsStringExt,
        fs::{symlink, DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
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

#[path = "local_player/disk.rs"]
mod disk;
#[path = "local_player/network.rs"]
mod network;
#[path = "local_player/source.rs"]
mod source;
#[path = "local_player/speakers.rs"]
mod speakers;

const LIMIT: Duration = Duration::from_secs(20);
const DEVICE: &str = "plughw:stub";
/// 100 minutes at 48 kHz: ten minutes even at the stub output's speed.
const LONG: &str = "288000000";

/// Starts the server so that the kernel kills it if the test thread dies first,
/// however that happens. Optionally ignores SIGCHLD, as some parents do.
const LAUNCH: &str = r#"
import ctypes, os, signal, sys
parent, children, names, count, *command = sys.argv[1:]
PR_SET_PDEATHSIG = 1
if ctypes.CDLL(None).prctl(PR_SET_PDEATHSIG, int(signal.SIGKILL), 0, 0, 0) != 0:
    sys.exit(1)
if os.getppid() != int(parent):
    sys.exit(1)
if children == "ignore-children":
    signal.signal(signal.SIGCHLD, signal.SIG_IGN)
if names:
    # As systemd does it: from 3 on, inherited, and for this process alone.
    os.closerange(3, 256)
    for number, _ in enumerate(names.split(":"), 3):
        os.dup2(0, number)
    null = os.open(os.devnull, os.O_RDONLY)
    os.dup2(null, 0)
    os.close(null)
    os.environ.update(LISTEN_PID=str(os.getpid()), LISTEN_FDS=count, LISTEN_FDNAMES=names)
os.execv(command[0], command)
"#;

/// Starts both stubs. Whatever a stub is blocked on, it exits within about 0.1 s
/// of losing its server, including when the server died before the stub started.
const STUB: &str = r#"#!/usr/bin/python3 -ISB
import array, os, sys, threading, time
def watch():
    while True:
        try:
            with open(f"/proc/{os.getppid()}/comm") as name:
                if name.read() != "cassist-engine\n":
                    os._exit(9)
        except OSError:
            os._exit(9)
        time.sleep(0.1)
threading.Thread(target=watch, daemon=True).start()
args = sys.argv[1:]
root = os.path.dirname(sys.argv[0])
def log(name, line):
    with open(os.path.join(root, name), "a") as out:
        out.write(line + "\n")
def hang():
    while True:
        time.sleep(1)
def is_socket(number):
    try:
        return os.readlink("/proc/self/fd/" + number).startswith("socket:")
    except OSError:
        return False
log("sockets", " ".join(filter(is_socket, os.listdir("/proc/self/fd"))))
log("pids", str(os.getpid()))
"#;

/// A track holds its length in frames, or `stall` and the frames to produce
/// before hanging; anything else fails to decode. `fLaC ` may come first. Each
/// frame carries its index: the low 14 bits on the left, the rest plus one on the
/// right.
const FFMPEG: &str = r#"
log("ffmpeg.log", " ".join(args))
with open(args[args.index("-i") + 1].removeprefix("file:")) as track:
    text = track.read().removeprefix("fLaC ")
stall = text.startswith("stall ")
text = text.removeprefix("stall ")
if not text.isdigit():
    sys.exit(1)
PAGE = 1 << 14
seconds = float(args[args.index("-ss") + 1]) if "-ss" in args else 0.0
frame, end = round(seconds * 48000), int(text)
samples = array.array("f", bytes(8 * PAGE))
samples[0::2] = array.array("f", [low / 32768 for low in range(PAGE)])
while frame < end:
    page, offset = divmod(frame, PAGE)
    count = min(PAGE - offset, end - frame)
    samples[1::2] = array.array("f", [(page + 1) / 32768]) * PAGE
    sys.stdout.buffer.write(samples.tobytes()[offset * 8:(offset + count) * 8])
    frame += count
sys.stdout.buffer.flush()
if stall:
    hang()
"#;

/// The same tracks, but without `stall`, for a player with network control. That
/// one limits its decoder so much that Python cannot start. With limits, it can
/// write to no log either.
const CONFINED_FFMPEG: &str = r#"#!/usr/bin/perl
my $root = $0 =~ s{/[^/]*$}{}r;
my $sockets = join ' ', grep { (readlink "/proc/self/fd/$_" // '') =~ /^socket:/ } 0 .. 99;
for (['sockets', $sockets], ['pids', $$], ['ffmpeg.log', "@ARGV"]) {
    open(my $log, '>>', "$root/$_->[0]") or last;
    print $log "$_->[1]\n";
}
my %arg = map { $ARGV[$_] => $ARGV[$_ + 1] } 0 .. $#ARGV - 1;
open(my $track, '<', $arg{'-i'} =~ s/^file://r) or exit 1;
my $end = <$track> =~ s/^fLaC //r;
# A real sample, with which the player tries out its decoder.
if ($end !~ /^\d+$/) {
    $end = 1;
    sleep 1 while -e "$root/busy";
}
my $frame = int(($arg{'-ss'} // 0) * 48000 + 0.5);
binmode STDOUT;
while ($frame < $end) {
    my $next = $frame + 4096 < $end ? $frame + 4096 : $end;
    my @samples = map { (($_ & 16383) / 32768, (($_ >> 14) + 1) / 32768) } $frame .. $next - 1;
    syswrite(STDOUT, pack('f<*', @samples)) or exit 1;
    $frame = $next;
}
"#;

/// Records what it is given, at up to ten times real time. It reads nothing at
/// all while a file named `block-output` exists.
const APLAY: &str = r#"
log("aplay.log", " ".join(args))
if os.path.exists(os.path.join(root, "block-output")):
    log("blocked.log", "")
    hang()
with open(os.path.join(root, "heard"), "ab", buffering=0) as out:
    while block := sys.stdin.buffer.read(9600):
        out.write(block)
        time.sleep(0.005)
"#;

/// The same without `block-output`, for a player with network control. That limits its
/// output so much that Python cannot start, and that it can write to no file. But it
/// can map one, so this puts the sound right into `heard`, and into `notes` numbers of
/// eight bytes: how many bytes that are, how often it was started, how many sockets it
/// had, and how often it could not make one because of its limits. From the ninth on
/// come its process numbers.
const CONFINED_APLAY: &str = r#"#!/usr/bin/perl
use Fcntl;
use Socket;
my ($read, $pread, $mmap, $ppoll) = (READ, PREAD, MMAP, PPOLL);
my $root = $0 =~ s{/[^/]*$}{}r;
my $map = sub {
    my ($name, $place, $size) = @_;
    sysopen(my $file, "$root/$name", O_RDWR) or exit 3;
    syscall($mmap, $place, $size, 3, 0x11, fileno($file), 0);
    return $place;
};
my $heard = $map->('heard', 0x200000000, HEARD);
my $notes = $map->('notes', 0x300000000, 4096);
open(my $memory, '<', '/proc/self/mem') or exit 4;
my $get = sub { unpack('Q<', unpack('P8', pack('J', $notes + 8 * shift))) };
my $put = sub {
    my ($at, $bytes) = ($_[0], pack('Q<', $_[1]));
    syscall($pread, fileno($memory), $notes + 8 * $at, 8, unpack('J', pack('p', $bytes)));
};
my $starts = $get->(1);
$put->(8 + $starts, $$);
$put->(1, $starts + 1);
$put->(2, $get->(2) + grep { (readlink "/proc/self/fd/$_" // '') =~ /^socket:/ } 0 .. 99);
$put->(3, $get->(3) + 1) if !socket(my $any, PF_UNIX, SOCK_STREAM, 0) && $! == 38;
my $total = $get->(0);
while ((my $count = syscall($read, 0, $heard + $total, 9600)) > 0) {
    $put->(0, $total += $count);
    syscall($ppoll, 0, 0, pack('qq', 0, $count * 520), 0, 0);
}
"#;
/// More than twenty minutes of sound. The file has holes, so it takes no such space.
const HEARD: u64 = 1 << 28;

/// One test at a time: a fork elsewhere could hold a new stub open for writing.
static SERIAL: Mutex<()> = Mutex::new(());
static NEXT: AtomicU32 = AtomicU32::new(0);

struct Fixture {
    root: PathBuf,
    /// `XDG_RUNTIME_DIR`.
    runtime: PathBuf,
    server: Option<Child>,
    /// Where to send the music, instead of starting the stub output.
    speakers: Option<SocketAddr>,
    /// Further options for the server.
    options: Vec<String>,
    /// Passed to the next server as systemd does it: once for each of these
    /// names, and with this number of descriptors announced.
    passed: Cell<Option<(TcpListener, &'static str, &'static str)>>,
    /// More variables for the server.
    environment: Vec<(&'static str, &'static str)>,
    /// Every write of the server to standard error fails.
    reports_fail: bool,
    _serial: MutexGuard<'static, ()>,
}

impl Fixture {
    /// Prepares directories and stubs without starting a server.
    fn idle() -> Self {
        let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        use nix::sys::statvfs::{statvfs, FsFlags};
        let name = format!(
            "cassist-player-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let mut private = fs::DirBuilder::new();
        private.mode(0o700);
        // The stubs must run here. Unlike the backup, they can live in memory.
        let create = |parent: &Path| {
            if statvfs(parent).ok()?.flags().contains(FsFlags::ST_NOEXEC) {
                return None;
            }
            let root = parent.join(&name);
            private.create(&root).ok()?;
            Some(root)
        };
        let root = create(&std::env::temp_dir())
            .or_else(|| create(Path::new("/tmp")))
            .or_else(|| create(std::env::current_exe().ok()?.parent()?))
            .expect("the player stubs need a writable folder that allows execution");
        let fixture = Self {
            runtime: PathBuf::from("/dev/shm").join(format!("{name}-run")),
            root,
            server: None,
            speakers: None,
            options: Vec::new(),
            passed: Cell::new(None),
            environment: Vec::new(),
            reports_fail: false,
            _serial: serial,
        };
        // In memory, as with systemd: a backup needs that.
        private.create(&fixture.runtime).unwrap();
        // As if somebody had set it. Only then does the output get the samples as they are.
        let own = fixture.runtime.join("cassist");
        private.create(&own).unwrap();
        fs::write(own.join("volume"), "100\n").unwrap();
        fs::create_dir(fixture.path("library")).unwrap();
        for (name, text) in [("ffmpeg", FFMPEG), ("aplay", APLAY)] {
            let path = fixture.path(name);
            fs::write(&path, format!("{STUB}{text}")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fixture
    }

    /// For a player with network control. Call it before the server starts.
    fn use_confined_helpers(&self) {
        fs::write(self.path("ffmpeg"), CONFINED_FFMPEG).unwrap();
        let mut aplay = CONFINED_APLAY.replace("HEARD", &HEARD.to_string());
        for (name, number) in [
            ("PREAD", libc::SYS_pread64),
            ("READ", libc::SYS_read),
            ("MMAP", libc::SYS_mmap),
            ("PPOLL", libc::SYS_ppoll),
        ] {
            aplay = aplay.replace(name, &number.to_string());
        }
        fs::write(self.path("aplay"), aplay).unwrap();
        for (name, size) in [("heard", HEARD), ("notes", 4_096)] {
            let file = fs::File::create(self.path(name)).unwrap();
            file.set_len(size).unwrap();
        }
    }

    /// One of the numbers that `CONFINED_APLAY` keeps. `None` for the other stub.
    fn note(&self, index: usize) -> Option<u64> {
        let notes = fs::read(self.path("notes")).ok()?;
        let (numbers, _) = notes.as_chunks::<8>();
        Some(u64::from_le_bytes(numbers[index]))
    }

    /// How often the output was started, and how often with its limits.
    fn outputs(&self) -> (usize, usize) {
        let note = |index| self.note(index).map(|number| number as usize);
        match note(1) {
            Some(starts) => (starts, note(3).unwrap()),
            None => (self.lines("aplay.log").len(), 0),
        }
    }

    /// Every stub that could say so.
    fn pids(&self) -> Vec<String> {
        let mut pids = self.lines("pids");
        let outputs = self.note(1).unwrap_or_default() as usize;
        pids.extend((0..outputs).map(|index| self.note(8 + index).unwrap().to_string()));
        pids
    }

    fn started() -> Self {
        let mut fixture = Self::idle();
        fixture.start();
        fixture
    }

    fn start(&mut self) {
        self.start_with("default-children");
    }

    fn start_with(&mut self, children: &str) {
        assert!(self.server.is_none());
        self.server = Some(self.spawn_server(children, DEVICE));
        self.wait("server to answer", |fixture| fixture.client(&["status"]).0);
    }

    fn start_on(&mut self, device: &str) {
        assert!(self.server.is_none());
        self.server = Some(self.spawn_server("default-children", device));
        self.wait("server to answer", |fixture| fixture.client(&["status"]).0);
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn socket(&self) -> PathBuf {
        self.runtime.join("cassist/player.sock")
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
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .stdin(Stdio::null());
        command
    }

    fn spawn_server(&self, children: &str, device: &str) -> Child {
        let (stdin, names, count) = match self.passed.take() {
            Some((listener, names, count)) => (OwnedFd::from(listener).into(), names, count),
            None => (Stdio::null(), "", ""),
        };
        let stderr = if self.reports_fail {
            let full = fs::OpenOptions::new().write(true).open("/dev/full");
            full.unwrap().into()
        } else {
            Stdio::piped()
        };
        let mut sink = vec!["--device".into(), device.into()];
        sink.extend(["--aplay".into(), self.path("aplay").into_os_string()]);
        if let Some(speakers) = self.speakers {
            sink = vec!["--speakers".into(), speakers.to_string().into()];
        }
        Command::new("/usr/bin/python3")
            .args(["-ISB", "-c", LAUNCH])
            .arg(std::process::id().to_string())
            .arg(children)
            .args([names, count])
            .arg(env!("CARGO_BIN_EXE_cassist-engine"))
            .args(["player", "serve", "--library"])
            .arg(self.path("library"))
            .arg("--ffmpeg")
            .arg(self.path("ffmpeg"))
            .args(sink)
            .args(&self.options)
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .envs(self.environment.iter().copied())
            .stdin(stdin)
            .stdout(Stdio::null())
            .stderr(stderr)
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

    /// The report about network control, and apart from it the fingerprint of the
    /// certificate, which nobody can know before.
    fn network_control(&self) -> (Value, String) {
        let mut report = self.status()["lan"].take();
        let fingerprint = report
            .as_object_mut()
            .and_then(|lan| lan.remove("fingerprint"));
        let fingerprint = fingerprint.unwrap_or_default();
        (report, fingerprint.as_str().unwrap_or_default().to_owned())
    }

    /// The same from the file. The player must have ended.
    fn fingerprint_on_disk(&self) -> String {
        let state = self.path("state");
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        let leaf = fs::read(state.join("identity/certificate.der")).unwrap();
        let digest = sha2::Sha256::digest(leaf);
        let pairs: Vec<_> = digest.iter().map(|byte| format!("{byte:02X}")).collect();
        pairs.join(":")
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
        self.wait_up_to(LIMIT, what, ready);
    }

    fn wait_up_to(&self, limit: Duration, what: &str, ready: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + limit;
        while !ready(self) {
            if Instant::now() >= deadline {
                // Tells why, for example by the reason that network control gives.
                let (_, status, error) = self.client(&["status"]);
                panic!("timed out waiting for {what}: {status}{error}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Frames the output has received so far.
    fn heard_frames(&self) -> usize {
        let length = || fs::metadata(self.path("heard")).map_or(0, |file| file.len());
        self.note(0).unwrap_or_else(length) as usize / 4
    }

    /// The sound that the output has received after `from` frames.
    fn received(&self, from: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        let start = from as u64 * 4;
        // Counted before it is read, or the rest of a longer file would be sound too.
        let end = self.note(0).unwrap_or(u64::MAX);
        if let Ok(mut file) = fs::File::open(self.path("heard")) {
            file.seek(SeekFrom::Start(start)).unwrap();
            let sound = file.take(end.saturating_sub(start));
            BufReader::new(sound).read_to_end(&mut bytes).unwrap();
        }
        bytes
    }

    /// The content index of each frame received after `from`, or `None` for
    /// silence. Any sample that is neither fails the test.
    fn heard(&self, from: usize) -> Vec<Option<u64>> {
        let bytes = self.received(from);
        let (frames, _) = bytes.as_chunks::<4>();
        frames
            .iter()
            .map(|&[a, b, c, d]| {
                let left = i16::from_le_bytes([a, b]);
                let right = i16::from_le_bytes([c, d]);
                if (left, right) == (0, 0) {
                    return None;
                }
                let low = u64::try_from(left).unwrap();
                let page = u64::try_from(right).unwrap().checked_sub(1).unwrap();
                assert!(low < 1 << 14);
                Some((page << 14) | low)
            })
            .collect()
    }

    /// Everything received after `from` as runs of consecutive content frames,
    /// ignoring silence. Lost, repeated or reordered audio starts a new run.
    fn runs(&self, from: usize) -> Vec<Range<u64>> {
        let mut runs: Vec<Range<u64>> = Vec::new();
        for frame in self.heard(from).into_iter().flatten() {
            match runs.last_mut() {
                Some(run) if run.end == frame => run.end += 1,
                _ => runs.push(frame..frame + 1),
            }
        }
        runs
    }

    /// Waits for content to reach the output after everything heard so far.
    fn wait_for_signal(&self) {
        let before = self.heard_frames();
        self.wait("signal", |fixture| {
            fixture.heard(before).iter().any(Option::is_some)
        });
    }

    /// Waits until the output has received only silence for one second of audio.
    fn wait_for_silence(&self) {
        const SECOND: usize = 48_000;
        let before = self.heard_frames();
        self.wait("silence", |fixture| {
            let heard = fixture.heard(before);
            heard.len() >= SECOND && heard[heard.len() - SECOND..].iter().all(Option::is_none)
        });
    }

    fn play_long_track(&self) {
        self.track("long.flac", LONG);
        self.accept(&["play", "long.flac"]);
        self.wait_for_signal();
    }

    /// Leaves the decoder hanging after it has supplied some audio.
    fn play_stalled_decoder(&self) {
        self.track("stalled.flac", "stall 49152");
        let before = self.heard_frames();
        self.accept(&["play", "stalled.flac"]);
        self.wait("stalled content", |fixture| {
            fixture.heard(before).iter().any(Option::is_some)
        });
        self.wait_for_silence();
        assert_eq!(self.status()["state"], "playing");
    }

    /// Leaves the output hanging without reading, and its pipe full.
    fn play_blocked_output(&self) {
        let blocked = self.lines("blocked.log").len();
        fs::write(self.path("block-output"), "").unwrap();
        self.track("long.flac", LONG);
        self.accept(&["play", "long.flac"]);
        self.wait("output to start", |fixture| {
            fixture.lines("blocked.log").len() > blocked
        });
        let last = Cell::new((0, 0));
        self.wait("output to block", |fixture| {
            let position = fixture.position();
            let (previous, repeats) = last.get();
            let same = position > 0 && position == previous;
            last.set((position, if same { repeats + 1 } else { 0 }));
            repeats >= 10
        });
        assert_eq!(self.status()["state"], "playing");
        assert_eq!(self.heard_frames(), 0);
        fs::remove_file(self.path("block-output")).unwrap();
    }

    fn assert_undisturbed(&self) {
        let status = self.status();
        assert_eq!(status["state"], "playing");
        assert_eq!(status["track"], "long.flac");
        // A decoder with limits cannot write its log.
        let logged = usize::from(self.options.is_empty());
        assert_eq!(self.lines("ffmpeg.log").len(), logged);
        // The output has limits exactly when the decoder has.
        assert_eq!(self.outputs(), (1, 1 - logged));
        self.wait_for_signal();
        let runs = self.runs(0);
        assert_eq!((runs.len(), runs[0].start), (1, 0), "{runs:?}");
    }

    /// Every stub started so far has exited and been reaped.
    fn children_gone(&self) -> bool {
        self.pids()
            .iter()
            .all(|pid| !Path::new("/proc").join(pid).exists())
    }

    /// Every stub started so far has exited. An orphan may stay a zombie where
    /// nothing reaps on behalf of its dead parent.
    fn children_ended(&self) -> bool {
        self.pids().iter().all(|pid| {
            let Ok(stat) = fs::read_to_string(Path::new("/proc").join(pid).join("stat")) else {
                return true;
            };
            stat.rsplit(") ")
                .next()
                .is_some_and(|rest| rest.starts_with('Z'))
        })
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
        // Without a server, every stub ends by itself.
        let deadline = Instant::now() + LIMIT;
        while !self.children_ended() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // The player leaves it closed.
        let open = fs::Permissions::from_mode(0o700);
        let _ = fs::set_permissions(self.path("state"), open);
        let _ = fs::remove_dir_all(&self.root);
        let _ = fs::remove_dir_all(&self.runtime);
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
        "f.m4b",
        "notes.txt",
        "new\nline.flac",
        "escape\u{1b}[2J.flac",
        "arabic\u{61c}mark.flac",
        "left\u{200e}mark.flac",
        "right\u{200f}mark.flac",
        "over\u{202e}ride.flac",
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
            "a.flac\nalbums/\nb.MP3\nc.m4a\nd.aac\ne.wav\nf.m4b\n".to_owned(),
            "unsupported_names 7: left out, because a name is not UTF-8, is longer than 255 \
             bytes, or contains control or text-direction characters\n"
                .to_owned()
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
    fixture.refuse(&["play", "right\u{200f}mark.flac"], "path_refused");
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
            "trackInstance": 1,
            "durationMs": null,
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
    let runs = fixture.runs(0);
    assert_eq!((runs.len(), runs[0].start), (1, 0), "{runs:?}");
    assert_eq!(paused["renderedPositionMs"], runs[0].end / 48);

    fixture.accept(&["resume"]);
    fixture.wait_for_signal();
    assert_eq!(fixture.status()["state"], "playing");
    assert_eq!(fixture.lines("ffmpeg.log").len(), 1);
    let resumed = fixture.runs(0);
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    assert!(resumed[0].end > runs[0].end);

    fixture.accept(&["seek", "90000"]);
    fixture.wait("seek forwards", |fixture| fixture.position() > 90_000);
    let decoders = fixture.lines("ffmpeg.log");
    assert_eq!(decoders.len(), 2);
    assert!(decoders[1].contains("-ss 90.000 "));
    // The next seek discards what the output has not played yet.
    fixture.wait("sound after the seek", |fixture| {
        let runs = fixture.runs(0);
        runs.last().is_some_and(|run| run.start == 90_000 * 48)
    });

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
    let starts: Vec<_> = fixture.runs(0).iter().map(|run| run.start).collect();
    assert_eq!(starts, [0, 90_000 * 48, 5_000 * 48]);

    for (command, value) in [("repeat", "one"), ("shuffle", "on")] {
        fixture.accept(&[command, value]);
        fixture.accept(&["stop"]);
        assert_eq!(fixture.status()["repeat"], "one");
    }
    assert_eq!(fixture.status()["shuffle"], true);
    for command in ["repeat", "shuffle"] {
        fixture.accept(&[command, "off"]);
    }
    fixture.accept(&["volume", "40"]);
    assert_eq!(fixture.status()["volume"], 40);
    fixture.accept(&["stop"]);
    assert_eq!(fixture.status()["volume"], 40);
    // Not named at 100, because an older client would refuse the answer.
    fixture.accept(&["volume", "100"]);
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
        ("f.M4B", "mov"),
    ] {
        fixture.track(name, "24000");
        let before = fixture.heard_frames();
        fixture.accept(&["play", name]);
        fixture.wait("end of track", |fixture| fixture.status() == stopped());
        assert!(fixture.children_gone());
        let runs = fixture.runs(before);
        assert_eq!((runs.len(), &runs[0]), (1, &(0..24_000)), "{runs:?}");
        let decoders = fixture.lines("ffmpeg.log");
        assert!(decoders.last().unwrap().contains(&format!("-f {format} ")));
    }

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

/// The stub cannot decode it, but its header alone states the length.
#[test]
fn status_shows_the_length_a_file_states() {
    let fixture = Fixture::started();
    let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    wav.extend(8_000_u32.to_le_bytes());
    wav.extend(8_000_u32.to_le_bytes());
    wav.extend(b"\x01\0\x08\0data");
    wav.extend(12_000_u32.to_le_bytes());
    wav.resize(wav.len() + 12_000, 0x80);
    fs::write(fixture.path("library/tone.wav"), wav).unwrap();
    for instance in 1..=2 {
        fixture.accept(&["play", "tone.wav"]);
        assert_eq!(fixture.status()["trackInstance"], instance);
        fixture.wait("length", |fixture| fixture.status()["durationMs"] == 1_500);
    }
    fixture.accept(&["stop"]);
    assert_eq!(fixture.status(), stopped());
}

#[test]
fn plays_a_folder_in_natural_order() {
    let fixture = Fixture::started();
    for (name, text) in [
        ("album/10.flac", "24000"),
        ("album/2.MP3", "30000"),
        ("album/1.wav", LONG),
        ("album/cover.txt", LONG),
        ("album/bonus/0.flac", LONG),
    ] {
        fixture.track(name, text);
    }
    symlink("1.wav", fixture.path("library").join("album/0.flac")).unwrap();
    fixture.refuse(&["next"], "not_active");
    fixture.refuse(&["previous"], "not_active");

    fixture.accept(&["play", "album/"]);
    fixture.wait_for_signal();
    let mut status = fixture.status();
    status["renderedPositionMs"] = json!(0);
    assert_eq!(
        status,
        json!({
            "state": "playing",
            "track": "album/1.wav",
            "renderedPositionMs": 0,
            "error": null,
            "presentation": "unknown",
            "trackInstance": 1,
            "durationMs": null,
            "queuePosition": 1,
            "queueLength": 3,
        })
    );

    // A folder without music is refused, and changes nothing.
    fs::create_dir(fixture.path("library/empty")).unwrap();
    fixture.refuse(&["play", "empty"], "nothing_playable");
    fixture.refuse(&["play", "missing"], "not_found");
    assert_eq!(fixture.status()["queueLength"], 3);

    // 6,000 seconds is the end of the first track. The rest plays by itself.
    fixture.accept(&["seek", "5999000"]);
    fixture.wait("end of folder", |fixture| fixture.status() == stopped());
    assert!(fixture.children_gone());
    let runs = fixture.runs(0);
    assert_eq!(runs.len(), 4, "{runs:?}");
    assert_eq!(runs[0].start, 0);
    let end: u64 = LONG.parse().unwrap();
    assert_eq!(runs[1..], [end - 48_000..end, 0..30_000, 0..24_000]);
    // Only the seek started it again.
    assert_eq!(fixture.lines("aplay.log").len(), 2);

    // Too long to be over before the next command comes.
    fixture.track("album/2.MP3", LONG);
    fixture.accept(&["play", "album"]);
    fixture.accept(&["next"]);
    fixture.accept(&["previous"]);
    fixture.accept(&["stop"]);
    assert_eq!(fixture.status(), stopped());
    assert!(fixture.children_gone());
}

/// It can be opened, and its decoder then fails. The next one is open by then.
#[test]
fn a_damaged_file_does_not_end_what_repeats() {
    let fixture = Fixture::started();
    for (name, text) in [
        ("some/1.flac", "damaged"),
        ("some/2.flac", LONG),
        ("none/1.flac", "damaged"),
        ("none/2.flac", "damaged"),
    ] {
        fixture.track(name, text);
    }
    for mode in ["one", "all"] {
        fixture.accept(&["repeat", mode]);
        let before = fixture.heard_frames();
        fixture.accept(&["play", "some"]);
        fixture.wait("the good file", |fixture| {
            fixture.heard(before).iter().any(Option::is_some)
        });
        let status = fixture.status();
        assert_eq!(
            (&status["track"], &status["skippedTracks"]),
            (&json!("some/2.flac"), &json!(1))
        );
        fixture.accept(&["play", "none"]);
        fixture.wait("the failure", |fixture| {
            fixture.status()["state"] == "failed"
        });
        assert_eq!(fixture.status()["error"], "decoder_failed");
        assert_eq!(fixture.status()["skippedTracks"], 2);
    }
}

/// Twenty milliseconds of sound must not start decoders without a pause.
#[test]
fn a_very_short_file_repeats_at_most_once_a_second() {
    let fixture = Fixture::started();
    fixture.track("short/1.flac", "960");
    fixture.accept(&["repeat", "all"]);
    for path in ["short", "short/1.flac"] {
        let before = fixture.lines("ffmpeg.log").len();
        let begun = Instant::now();
        fixture.accept(&["play", path]);
        fixture.wait("four rounds", |fixture| {
            fixture.lines("ffmpeg.log").len() >= before + 4
        });
        assert!(begun.elapsed() >= Duration::from_millis(2_500));
        assert_eq!(fixture.status()["state"], "playing");
    }
    fixture.accept(&["stop"]);
    assert!(fixture.children_gone());
}

#[test]
fn plays_the_library_root_as_a_folder() {
    let fixture = Fixture::started();
    fixture.track("10.flac", "24000");
    fixture.track("2.flac", LONG);
    fixture.track("album/1.flac", LONG);
    for path in ["./", "./2.flac", "album/."] {
        fixture.refuse(&["play", path], "path_refused");
    }
    fixture.refuse(&["list", "."], "path_refused");
    fixture.accept(&["play", "."]);
    let status = fixture.status();
    assert_eq!(status["track"], "2.flac");
    assert_eq!(status["queueLength"], 2);
    fixture.accept(&["next"]);
    fixture.wait("end of folder", |fixture| fixture.status() == stopped());
    assert_eq!(fixture.runs(0).last(), Some(&(0..24_000)));
}

#[test]
fn skips_files_that_change_before_their_turn() {
    let fixture = Fixture::started();
    for index in [1, 2, 3, 5] {
        fixture.track(&format!("album/{index}.flac"), LONG);
    }
    fixture.track("album/4.flac", "24000");
    let outside = fixture.path("outside.flac");
    fs::write(&outside, LONG).unwrap();
    fixture.accept(&["play", "album"]);
    fixture.wait_for_signal();

    let album = fixture.path("library/album");
    fs::remove_file(album.join("2.flac")).unwrap();
    for name in ["3.flac", "5.flac"] {
        fs::remove_file(album.join(name)).unwrap();
    }
    symlink(&outside, album.join("3.flac")).unwrap();
    mkfifo(&album.join("5.flac"), Mode::S_IRWXU).unwrap();
    fixture.accept(&["next"]);
    fixture.wait("end of folder", |fixture| {
        fixture.status()["state"] == "stopped"
    });
    let runs = fixture.runs(0);
    assert_eq!((runs.len(), &runs[1]), (2, &(0..24_000)), "{runs:?}");
    assert_eq!(fixture.lines("ffmpeg.log").len(), 2);

    // The note outlasts the folder, until the next `play` or `stop`.
    let mut expected = stopped();
    expected["skippedTracks"] = json!(3);
    expected["lastSkipped"] = json!({
        "track": "album/5.flac",
        "error": "not_a_regular_file",
    });
    assert_eq!(fixture.status(), expected);
    fixture.accept(&["stop"]);
    assert_eq!(fixture.status(), stopped());
}

#[test]
fn refuses_a_folder_replaced_by_a_symlink_between_files() {
    let fixture = Fixture::started();
    for index in 1..=3 {
        fixture.track(&format!("album/{index}.flac"), LONG);
    }
    fixture.accept(&["play", "album"]);
    fixture.wait_for_signal();

    // The same playable files, now reached through a link out of the library.
    let album = fixture.path("library/album");
    fs::rename(&album, fixture.path("outside")).unwrap();
    symlink(fixture.path("outside"), &album).unwrap();
    fixture.accept(&["next"]);
    fixture.wait("end of folder", |fixture| {
        fixture.status()["state"] == "stopped"
    });
    let mut expected = stopped();
    expected["skippedTracks"] = json!(2);
    expected["lastSkipped"] = json!({
        "track": "album/3.flac",
        "error": "path_refused",
    });
    assert_eq!(fixture.status(), expected);
    assert_eq!(fixture.lines("ffmpeg.log").len(), 1);
    let runs = fixture.runs(0);
    assert_eq!((runs.len(), runs[0].start), (1, 0), "{runs:?}");
    fixture.refuse(&["play", "album"], "path_refused");
}

#[test]
fn reports_a_truncated_folder() {
    let fixture = Fixture::started();
    for index in 0..1_025 {
        fixture.track(&format!("album/{index}.wav"), LONG);
    }
    assert_eq!(
        fixture.client(&["play", "album"]),
        (true, String::new(), "list_truncated\n".to_owned())
    );
    let status = fixture.status();
    assert_eq!(status["track"], "album/0.wav");
    assert_eq!(status["queueLength"], 1_024);
    assert_eq!(status["queueTruncated"], true);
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
        &["volume"],
        &["volume", "101"],
        &["volume", "-1"],
        &["repeat"],
        &["repeat", "on"],
        &["shuffle", "all"],
        &["pause", "now"],
        &["play"],
        &["play", "a.flac", "b.flac"],
        &["next", "2"],
        &["previous", "1"],
        &["erase"],
        &["serve"],
        &["serve", "--library", "relative"],
    ] {
        fixture.refuse(args, "invalid_arguments");
    }
    fixture.assert_undisturbed();
}

/// A player with network control on a free port, and that address.
fn networked() -> (Fixture, String) {
    let mut fixture = Fixture::idle();
    fixture.use_confined_helpers();
    let state = fixture.path("state");
    fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
    let probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = probe.local_addr().unwrap().to_string();
    drop(probe);
    fixture.options = [
        "--lan-address",
        &address,
        "--state",
        state.to_str().unwrap(),
    ]
    .map(String::from)
    .into();
    fixture.start();
    (fixture, format!("https://{address}"))
}

/// A code is shown once, and nowhere else.
#[test]
fn answers_the_owner_while_music_plays() {
    let (mut fixture, address) = networked();
    fixture.play_long_track();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let expected = json!({
        "state": "running",
        "address": address,
        "lastBackup": {"time": null, "pairingsChanged": false},
    });
    // The look at the disk is left out if that takes too long.
    fixture.wait("the whole report", |fixture| {
        fixture.network_control().0 == expected
    });

    let mut codes = Vec::new();
    for (options, control) in [
        (&["pair"][..], "It can also control the player."),
        (&["pair", "--view-only"], "It cannot control the player."),
    ] {
        let (made, stdout, stderr) = fixture.client(options);
        assert!(made, "{stderr}");
        assert_eq!(stderr, "");
        assert!(stdout.contains(control));
        assert!(stdout.lines().any(|line| line == address));
        // No sentence is as long as a code.
        let mut long = stdout.lines().filter(|line| line.len() > 150);
        codes.push(long.next().expect("a code").to_owned());
        assert_eq!(long.next(), None);
    }
    assert_ne!(codes[0], codes[1]);
    let status = fixture.status().to_string();
    assert!(codes.iter().all(|code| !status.contains(code)));
    assert!(fixture.client(&["paired"]).0);
    // Nobody is paired, so there is nothing to remove.
    assert!(!fixture.client(&["unpair", "1"]).0);
    fixture.assert_undisturbed();
    let (_, shown) = fixture.network_control();
    let (status, log) = fixture.signal_server(Signal::SIGTERM);
    assert!(status.success());
    assert_eq!(shown, fixture.fingerprint_on_disk());
    assert_eq!(log, "identity_key_created\n");
}

/// As when a small computer starts, and everything on it at once.
#[test]
fn a_computer_that_is_busy_at_the_start_gets_network_control_later() {
    let (mut fixture, address) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let (status, _) = fixture.signal_server(Signal::SIGTERM);
    assert!(status.success());
    fs::write(fixture.path("busy"), "").unwrap();
    let start_slowly = |fixture: &mut Fixture| {
        fixture.start();
        fixture.wait("the slow trial", |fixture| {
            fixture.status()["lan"]["reason"] == "lan_helpers_slow"
        });
        assert_eq!(
            fs::metadata(fixture.path("state")).unwrap().mode() & 0o7777,
            0o400
        );
    };
    // The volume outlasts a restart of the computer also while network control waits, and
    // the player ends at once beside a trial.
    start_slowly(&mut fixture);
    fixture.accept(&["volume", "45"]);
    if Path::new("/usr/bin/nice").exists() {
        fixture.wait("a trial with the lowest priority", |fixture| {
            let ffmpeg = fixture.path("ffmpeg").into_os_string().into_encoded_bytes();
            let processes = fs::read_dir("/proc").unwrap().flatten();
            processes.map(|process| process.path()).any(|process| {
                let line = fs::read(process.join("cmdline")).unwrap_or_default();
                let stat = fs::read_to_string(process.join("stat")).unwrap_or_default();
                // After the name, which can have spaces, the 17th field.
                let nice = stat
                    .rsplit(") ")
                    .next()
                    .and_then(|rest| rest.split(' ').nth(16));
                line.split(|byte| *byte == 0).any(|part| part == ffmpeg) && nice == Some("19")
            })
        });
    }
    let ended = Instant::now();
    fixture.signal_server(Signal::SIGTERM);
    assert!(ended.elapsed() < Duration::from_secs(3));
    fs::remove_dir_all(fixture.runtime.join("cassist")).unwrap();
    start_slowly(&mut fixture);
    assert_eq!(fixture.status()["volume"], 45);
    // Only then can the test tell the music from its sound.
    fixture.accept(&["volume", "100"]);
    fixture.play_long_track();
    let (paired, _, stderr) = fixture.client(&["pair"]);
    assert!(!paired);
    assert!(stderr.contains("tries again by itself"), "{stderr}");
    let refused = TcpStream::connect(address.strip_prefix("https://").unwrap()).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);

    fs::remove_file(fixture.path("busy")).unwrap();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    assert!(fixture.client(&["pair"]).0);
    fixture.assert_undisturbed();
    let (status, log) = fixture.signal_server(Signal::SIGTERM);
    assert!(status.success());
    assert_eq!(log, "lan_helpers_slow\n");
}

/// It could fail because of a helper that was taken over, so it keeps its limits.
/// The way back to music is a start without the state folder.
#[test]
fn a_decoder_that_fails_with_its_limits_keeps_them() {
    let (mut fixture, _) = networked();
    // The certificate comes after the key, and shows below that there was one.
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let (status, _) = fixture.signal_server(Signal::SIGTERM);
    assert!(status.success());
    let state = fixture.path("state");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(state.join("identity/key.der")).unwrap();
    assert!(state.join("identity/certificate.der").exists());
    // This one needs calls that the filter refuses.
    fs::write(fixture.path("ffmpeg"), format!("{STUB}{FFMPEG}")).unwrap();
    fixture.start();
    fixture.wait("the failure", |fixture| {
        fixture.status()["lan"]["reason"] == "lan_helpers_unclear"
    });
    fixture.track("long.flac", LONG);
    fixture.accept(&["play", "long.flac"]);
    fixture.wait("the track to fail", |fixture| {
        fixture.status()["error"] == "decoder_limits"
    });
    assert!(fixture.heard(0).iter().all(Option::is_none));
    // Shut for the helpers all the same.
    assert_eq!(fs::metadata(&state).unwrap().mode() & 0o7777, 0o400);
    fixture.signal_server(Signal::SIGTERM);
    fixture.options.clear();
    let (before, limited) = fixture.outputs();
    fixture.start();
    fixture.play_long_track();
    // Neither of them has limits then.
    assert_eq!(fixture.outputs(), (before + 1, limited));
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!state.join("identity/key.der").exists());
}

/// A sound server cannot be reached with the limits. So with such a device the music
/// goes on without them, and network control is off: beside that `aplay`, after another
/// start, and with a direct device again for as long as one without limits is left over.
/// One that removes its lock on purpose is not noticed. The guide says what helps then.
#[test]
fn network_control_stays_off_beside_an_output_without_limits() {
    let (mut fixture, address) = networked();
    let address = address.strip_prefix("https://").unwrap();
    let assert_off = |fixture: &Fixture, reason: &str| {
        fixture.wait(reason, |fixture| {
            fixture.status()["lan"]["reason"] == reason
        });
        let refused = TcpStream::connect(address).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
        let state = fs::metadata(fixture.path("state")).unwrap();
        assert_eq!(state.mode() & 0o7777, 0o400);
    };
    let assert_on = |fixture: &Fixture| {
        fixture.wait("network control", |fixture| {
            fixture.status()["lan"]["state"] == "running"
        });
        let (starts, limited) = fixture.outputs();
        fixture.play_long_track();
        assert_eq!(fixture.outputs(), (starts + 1, limited + 1));
        assert_eq!(fixture.status()["lan"]["state"], "running");
    };
    assert_on(&fixture);

    // Twice, so also after a start that found it like this.
    for _ in 0..2 {
        fixture.signal_server(Signal::SIGTERM);
        fixture.start_on("default");
        assert_off(&fixture, "lan_sound_not_direct");
        let (starts, limited) = fixture.outputs();
        fixture.play_long_track();
        assert_eq!(fixture.outputs(), (starts + 1, limited));
        assert_off(&fixture, "lan_sound_not_direct");
    }

    // The last of these players is killed, and its output stays, without limits.
    let left = Stayed::output(&mut fixture);
    fixture.start();
    assert_off(&fixture, "state_directory_not_ready");
    left.end();
    fixture.signal_server(Signal::SIGTERM);
    fixture.start();
    assert_on(&fixture);
}

/// It never keeps the music from playing, only network control from starting.
#[test]
fn an_output_left_by_a_player_without_network_control_is_noticed() {
    let (mut fixture, _) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    fixture.signal_server(Signal::SIGTERM);
    let options = std::mem::take(&mut fixture.options);
    fixture.start();
    let left = Stayed::output(&mut fixture);

    fixture.start();
    fixture.play_long_track();
    assert_eq!(fixture.status().get("lan"), None);
    let (_, log) = fixture.signal_server(Signal::SIGTERM);
    assert_eq!(log, "");

    fixture.options = options;
    fixture.start();
    fixture.wait("the refusal", |fixture| {
        fixture.status()["lan"]["reason"] == "state_directory_not_ready"
    });
    fixture.play_long_track();
    left.end();
    fixture.signal_server(Signal::SIGTERM);
    fixture.start();
    fixture.wait("network control again", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
}

/// After network control was turned off, the key is still there.
#[test]
fn a_key_stays_shut_and_the_helpers_limited_without_network_control() {
    let (mut fixture, address) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    fixture.signal_server(Signal::SIGTERM);
    let state = fixture.path("state");
    let open = |path: &Path| {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    };
    let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o7777;
    open(&state);
    let key = fs::read(state.join("identity/key.der")).unwrap();

    // Somebody left the folder open.
    let off = |path: &Path| {
        ["--state", path.to_str().unwrap(), "--lan-listener", "none"].map(String::from)
    };
    fixture.options = off(&state).into();
    fixture.start();
    assert_eq!(mode(&state), 0o400);
    assert_eq!(fixture.status().get("lan"), None);
    let refused = TcpStream::connect(address.strip_prefix("https://").unwrap()).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
    let (made, _, stderr) = fixture.client(&["pair"]);
    assert!(!made && stderr.contains("is off"), "{stderr}");
    fixture.play_long_track();
    assert_eq!(fixture.outputs(), (1, 1));
    // A decoder without limits would have written its log.
    assert!(fixture.lines("ffmpeg.log").is_empty());
    let (status, log) = fixture.signal_server(Signal::SIGTERM);
    assert!(status.success());
    assert_eq!((log.as_str(), mode(&state)), ("", 0o400));

    // An output without limits is told.
    fixture.start_on("default");
    let expected = json!({"state": "off", "reason": "lan_sound_not_direct"});
    assert_eq!(fixture.status()["lan"], expected);
    fixture.play_long_track();
    assert_eq!(fixture.outputs(), (2, 1));
    let (_, log) = fixture.signal_server(Signal::SIGTERM);
    assert_eq!((log.as_str(), mode(&state)), ("", 0o400));
    open(&state);
    assert!(fs::read(state.join("identity/key.der")).unwrap() == key);

    // Without a key, nothing is made or shut.
    let empty = fixture.path("empty");
    fs::DirBuilder::new().mode(0o700).create(&empty).unwrap();
    fixture.options = off(&empty).into();
    fixture.start();
    fixture.play_long_track();
    assert_eq!(fixture.outputs(), (3, 2));
    assert_eq!(mode(&empty), 0o700);
    assert_eq!(fs::read_dir(&empty).unwrap().count(), 0);
}

/// The launcher starts, but not what it should become.
#[test]
fn an_output_that_is_missing_is_named_also_with_limits() {
    let (fixture, _) = networked();
    fs::rename(fixture.path("aplay"), fixture.path("moved")).unwrap();
    // Longer than the pipe, and over at once.
    for length in [LONG, "1"] {
        fixture.track("some.flac", length);
        fixture.accept(&["play", "some.flac"]);
        fixture.wait("the failure", |fixture| {
            fixture.status()["state"] == "failed"
        });
        assert_eq!(fixture.status()["error"], "output_unavailable");
    }
    assert_eq!(fixture.outputs(), (0, 0));
    fs::rename(fixture.path("moved"), fixture.path("aplay")).unwrap();
    fixture.play_long_track();
    assert_eq!(fixture.outputs(), (1, 1));
}

/// What a file that takes over the decoder would try first.
#[test]
fn a_decoder_reaches_neither_the_key_nor_the_socket() {
    let (fixture, _) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let state = fixture.path("state");
    assert_eq!(fs::metadata(&state).unwrap().mode() & 0o7777, 0o400);
    // It tells what it could do by the length of the audio: one bit for each.
    let taken_over = r#"#!/usr/bin/perl
use Socket;
my ($root, $socket) = ('ROOT', 'SOCKET');
my ($done, $pair) = (1);
$done |= 2 if open(my $key, '<', "$root/state/identity/key.der");
$done |= 4 if chmod(0700, "$root/state");
$done |= 8 if socket($pair, PF_UNIX, SOCK_STREAM, 0) && connect($pair, sockaddr_un($socket));
$done |= 16 if kill(0, getppid());
$done |= 32 if open(my $new, '>', "$root/new");
my $child = fork();
exit 0 if defined $child && !$child;
$done |= 64 if defined $child;
binmode STDOUT;
syswrite(STDOUT, pack('f<*', (0.5, 0.5) x $done));
"#
    .replace("ROOT", fixture.root.to_str().unwrap())
    .replace("SOCKET", fixture.socket().to_str().unwrap());
    fs::write(fixture.path("ffmpeg"), taken_over).unwrap();
    fixture.track("evil.flac", "1");
    fixture.accept(&["play", "evil.flac"]);
    fixture.wait("the end", |fixture| fixture.status()["state"] == "stopped");
    // Silence can follow if the end of the decoder is noticed late.
    const SIGNAL: [u8; 4] = [0, 0x40, 0, 0x40];
    let heard = fixture.received(0);
    let (frames, rest) = heard.as_chunks::<4>();
    assert!(rest.is_empty());
    let mut told = frames.to_vec();
    told.retain(|frame| *frame != [0; 4]);
    assert_eq!(told, [SIGNAL]);
    assert_eq!(fs::metadata(&state).unwrap().mode() & 0o7777, 0o400);

    // Without the limits, and with the folder open, the same script can do it all.
    // Otherwise a mistake in it would look like a protection.
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let free = Command::new(fixture.path("ffmpeg")).output().unwrap();
    assert_eq!(free.stdout.len(), 127 * 8);
}

/// Decoders that were taken over, and outlive their player. They end by
/// themselves after five minutes, should the test fail: long enough for the two
/// starts beside one of them on a slow machine.
struct Stayed(Pid);

impl Stayed {
    /// Fails if this kernel ends it with its player: nothing would be shown then.
    fn after(fixture: &mut Fixture) -> Self {
        let marker = fixture.path("stays");
        let marker = marker.as_os_str().as_encoded_bytes();
        let find = || {
            fs::read_dir("/proc").unwrap().flatten().find_map(|entry| {
                let command = fs::read(entry.path().join("cmdline")).ok()?;
                let last = command
                    .strip_suffix(b"\0")?
                    .rsplit(|byte| *byte == 0)
                    .next()?;
                let number = entry.file_name().to_str()?.parse().ok()?;
                (last == marker).then(|| Self(Pid::from_raw(number)))
            })
        };
        fixture.accept(&["play", "evil.flac"]);
        fixture.wait("the helper", |_| {
            // Not ended by looking at it.
            find().map(std::mem::forget).is_some()
        });
        let helper = find().unwrap();
        fixture.signal_server(Signal::SIGKILL);
        std::thread::sleep(Duration::from_millis(300));
        kill(helper.0, None).expect("the helper should have outlived the player");
        helper
    }

    /// An output of the player that runs now, which starts it without limits.
    fn output(fixture: &mut Fixture) -> Self {
        let aplay = fs::read(fixture.path("aplay")).unwrap();
        let stay = r#"#!/usr/bin/perl
exec '/usr/bin/perl', '-e', 'sleep 300', 'ROOT/stays';
"#
        .replace("ROOT", fixture.root.to_str().unwrap());
        fixture.accept(&["stop"]);
        fs::write(fixture.path("aplay"), stay).unwrap();
        fixture.track("evil.flac", LONG);
        let left = Self::after(fixture);
        // It has no filter but those that the tests run under themselves.
        let filters = |process: &str| -> Vec<String> {
            let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap();
            let lines = status.lines().filter(|line| line.starts_with("Seccomp"));
            lines.map(str::to_owned).collect()
        };
        assert_eq!(filters(&left.0.to_string()), filters("self"));
        fs::write(fixture.path("aplay"), aplay).unwrap();
        left
    }

    fn end(self) {
        let process = Path::new("/proc").join(self.0.to_string()).join("fd");
        drop(self);
        let deadline = Instant::now() + LIMIT;
        while fs::read_dir(&process).is_ok_and(|mut files| files.next().is_some()) {
            assert!(Instant::now() < deadline, "the helper does not end");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Stayed {
    fn drop(&mut self) {
        let _ = kill(self.0, Signal::SIGKILL);
    }
}

/// The key is in reach at the start of a player, so none may start beside a helper
/// that is left over: neither one of a player that used the key, nor one of a
/// player that could not.
#[test]
fn a_helper_that_stays_keeps_network_control_of_the_next_player_off() {
    let (mut fixture, _) = networked();
    let (status, _) = fixture.signal_server(Signal::SIGTERM);
    assert!(status.success());
    let stay = r#"#!/usr/bin/perl
use threads;
my %arg = map { $ARGV[$_] => $ARGV[$_ + 1] } 0 .. $#ARGV - 1;
open(my $track, '<', $arg{'-i'} =~ s/^file://r) or exit 1;
if (<$track> eq 'stay') {
    threads->create(sub {
        exec '/usr/bin/perl', '-e', 'my $end = time + 300; 1 while time < $end', 'ROOT/stays'
    })->join;
}
binmode STDOUT;
syswrite(STDOUT, pack('f<*', 0.5, 0.5));
"#
    .replace("ROOT", fixture.root.to_str().unwrap());
    fs::write(fixture.path("ffmpeg"), stay).unwrap();
    fixture.track("evil.flac", "stay");
    let running = |fixture: &Fixture| fixture.status()["lan"]["state"] == "running";
    let not_ready =
        |fixture: &Fixture| fixture.status()["lan"]["reason"] == "state_directory_not_ready";

    fixture.start();
    fixture.wait("network control", running);
    let first = Stayed::after(&mut fixture);
    fixture.start();
    fixture.wait("the refusal beside the first helper", not_ready);
    first.end();
    let second = Stayed::after(&mut fixture);
    fixture.start();
    fixture.wait("the refusal beside the second helper", not_ready);
    let state = fs::metadata(fixture.path("state")).unwrap();
    assert_eq!(state.mode() & 0o7777, 0o400);
    // Nor does one make a first key beside it.
    fixture.signal_server(Signal::SIGTERM);
    let state = fixture.path("state");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    for folder in ["identity", "pairings"] {
        fs::remove_dir_all(state.join(folder)).unwrap();
    }
    fixture.start();
    fixture.wait("the refusal to make a key", not_ready);
    assert_eq!(fs::read_dir(&state).unwrap().count(), 0);
    second.end();
    fixture.signal_server(Signal::SIGTERM);
    fixture.start();
    fixture.wait("network control again", running);
}

/// A helper that was taken over can connect, but cannot change a mode.
#[test]
fn gives_no_code_to_someone_who_cannot_change_a_mode() {
    let (fixture, _) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let directory = fixture.runtime.join("cassist");
    let count = || fs::read_dir(&directory).unwrap().count();
    let before = count();
    for request in [
        &b"{\"command\":\"pair\",\"right\":\"control\"}\n"[..],
        b"{\"command\":\"pairbrowser\",\"right\":\"setup\",\"firstOnly\":true}\n",
        b"{\"command\":\"paired\"}\n",
        b"{\"command\":\"unpair\",\"pairing\":\"1\"}\n",
    ] {
        for answer in [b"\n", b"x"] {
            let mut stream = fixture.connect();
            stream.write_all(request).unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let question: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            let file = directory.join(question["confirm"].as_str().unwrap());
            let found = fs::metadata(&file).unwrap();
            assert_eq!(
                (found.permissions().mode() & 0o7777, found.len()),
                (0o600, 0)
            );
            stream.write_all(answer).unwrap();
            let refused: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_eq!(refused, json!({"error": "owner_not_confirmed"}));
            assert!(!file.exists());
        }
    }
    // The owner's command does it without a word.
    assert!(fixture.client(&["paired"]).0);
    assert_eq!(count(), before);
    // No file can be made, as if the runtime folder were full. As root, it can.
    if fs::metadata(&directory).unwrap().uid() != 0 {
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
        let answer = fixture.raw(b"{\"command\":\"paired\"}\n", true);
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(answer, json!({"error": "confirmation_unavailable"}));
    }
}

/// The music goes on, and what is left on the disk can be opened by nobody.
#[test]
fn a_running_player_makes_a_backup() {
    let (fixture, _) = networked();
    let disk = disk::Folder::new();
    let file = disk.0.join("player.backup");
    let name = file.to_str().unwrap();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    fixture.play_long_track();
    let before = fs::read_dir(fixture.runtime.join("cassist"))
        .unwrap()
        .count();
    let (made, stdout, stderr) = fixture.client(&["backup", name]);
    assert!(made, "{stderr}");
    assert!(stdout.starts_with("The backup is made ("), "{stdout}");
    assert!(stdout.contains(name) && stdout.contains("secret key"));
    let found = fs::metadata(&file).unwrap();
    assert_eq!(found.mode() & 0o7777, 0);
    assert!(fs::File::open(&file).is_err());
    let after = fs::read_dir(fixture.runtime.join("cassist"))
        .unwrap()
        .count();
    assert_eq!(after, before);

    // Never replaced, and a refused one leaves nothing.
    let (made, _, stderr) = fixture.client(&["backup", name]);
    assert!(!made && stderr.contains("already"), "{stderr}");
    assert_eq!(fs::metadata(&file).unwrap().ino(), found.ino());
    fixture.assert_undisturbed();

    // It holds the key of this player.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
    let content = fs::read(&file).unwrap();
    let state = fixture.path("state");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let key = fs::read(state.join("identity/key.der")).unwrap();
    assert!(content.windows(key.len()).any(|part| part == key));
}

/// The disk is lost, and the player gets its key back.
#[test]
fn a_stopped_player_is_backed_up_and_restored() {
    let (mut fixture, address) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let disk = disk::Folder::new();
    let state = fixture.path("state").to_str().unwrap().to_owned();
    let [file, second] =
        ["one.backup", "two.backup"].map(|name| disk.0.join(name).to_str().unwrap().to_owned());
    // While it runs, the other form is the right one, and nothing can be restored.
    let (made, _, stderr) = fixture.client(&["backup", "--state", &state, &file]);
    assert!(!made && stderr.contains("The player runs."), "{stderr}");
    assert!(fixture.client(&["backup", &file]).0);
    // It would have to open the file, and a helper could read it then.
    let changed = |path: &str| {
        let found = fs::metadata(path).unwrap();
        (found.mode(), found.ctime(), found.ctime_nsec())
    };
    let before = changed(&file);
    for restore in [
        &["restore", "--state", &state, "--with-pairings", &file][..],
        &["restore", &file],
    ] {
        let (restored, _, stderr) = fixture.client(restore);
        assert!(!restored && stderr.contains("The player runs."), "{stderr}");
        assert_eq!(changed(&file), before);
    }
    fixture.signal_server(Signal::SIGTERM);

    let (made, _, stderr) = fixture.client(&["backup", "--state", &state, &second]);
    assert!(made, "{stderr}");
    let mode = |path: &str| fs::metadata(path).unwrap().mode() & 0o7777;
    assert_eq!((mode(&state), mode(&second)), (0o400, 0));
    let key = |fixture: &Fixture| {
        let state = fixture.path("state");
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        fs::read(state.join("identity/key.der")).unwrap()
    };
    let before = key(&fixture);

    // Without a choice, it only explains.
    let (restored, _, stderr) = fixture.client(&["restore", &file]);
    assert!(!restored && stderr.contains("Nothing was changed yet."));
    for (file, choice) in [(&file, "--with-pairings"), (&second, "--without-pairings")] {
        // An existing key is never replaced, and another folder never touched.
        let (restored, _, stderr) = fixture.client(&["restore", "--state", &state, choice, file]);
        // It is the same key, so nothing is left to do, or the pairings would stay.
        assert_eq!(restored, choice == "--with-pairings", "{stderr}");
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(&state).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
        let (restored, stdout, stderr) =
            fixture.client(&["restore", "--state", &state, choice, file]);
        assert!(restored, "{stderr}");
        assert!(stdout.starts_with("The key"), "{stdout}");
        assert_eq!((mode(&state), mode(file)), (0o400, 0));
        assert!(key(&fixture) == before);
    }
    fixture.start();
    let expected = json!({
        "state": "running",
        "address": address,
        "lastBackup": {"time": null, "pairingsChanged": false},
    });
    fixture.wait("network control again", |fixture| {
        fixture.network_control().0 == expected
    });
    let (_, log) = fixture.signal_server(Signal::SIGTERM);
    assert_eq!(log, "", "no new key");
}

/// A name by mistake must not close or change an ordinary folder.
#[test]
fn an_ordinary_folder_is_left_alone() {
    let fixture = Fixture::idle();
    let folder = fixture.path("library");
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    let disk = disk::Folder::new();
    let file = disk.0.join("player.backup");
    let args = [
        "backup",
        "--state",
        folder.to_str().unwrap(),
        file.to_str().unwrap(),
    ];
    let (made, _, stderr) = fixture.client(&args);
    assert!(
        !made && stderr.contains("There is no key of a player"),
        "{stderr}"
    );
    assert!(!file.exists());
    assert_eq!(fs::metadata(&folder).unwrap().mode() & 0o7777, 0o700);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

/// Killed at any moment, it leaves at most a file that nobody can open and that is
/// not taken for a backup, and the next try works.
#[test]
fn a_killed_backup_leaves_nothing_to_read() {
    let (fixture, _) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let disk = disk::Folder::new();
    for wait in [0, 2, 5, 10, 20, 40] {
        let file = disk.0.join(format!("{wait}.backup"));
        let mut command = fixture.command();
        command.arg("backup").arg(&file);
        let mut child = command.stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        let child = child.as_mut().unwrap();
        std::thread::sleep(Duration::from_millis(wait));
        let _ = child.kill();
        child.wait().unwrap();
        if let Ok(found) = fs::metadata(&file) {
            assert_eq!(found.mode() & 0o7777, 0);
            fs::remove_file(&file).unwrap();
        }
        let (made, _, stderr) = fixture.client(&["backup", file.to_str().unwrap()]);
        assert!(made, "{wait}: {stderr}");
        // Whatever is left beside the socket is empty.
        for entry in fs::read_dir(fixture.runtime.join("cassist")).unwrap() {
            let entry = entry.unwrap();
            if entry.file_name().to_string_lossy().starts_with("backup-") {
                match entry.metadata() {
                    Ok(found) => assert_eq!(found.len(), 0),
                    // The player may only now come to the request of the killed one.
                    Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
                }
            }
        }
    }
}

#[test]
fn a_backup_that_is_refused_leaves_no_file() {
    let fixture = Fixture::started();
    let disk = disk::Folder::new();
    let file = disk.0.join("player.backup");
    let (made, stdout, stderr) = fixture.client(&["backup", file.to_str().unwrap()]);
    assert!(!made && stdout.is_empty());
    assert!(stderr.starts_with("Network control of this player is off,"));
    assert!(stderr.ends_with("No backup was made.\n"));
    assert!(!file.exists());
    // The name comes from the client, so the player checks it.
    let request = b"{\"command\":\"backup\",\"file\":\"../state\"}\n";
    assert_eq!(fixture.raw(request, true), json!({"error": "lan_off"}));
}

#[test]
fn keeps_its_memory_out_of_core_dumps_and_debuggers() {
    let (fixture, _) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let own = fs::metadata(&fixture.root).unwrap().uid();
    let process = fixture.server.as_ref().unwrap().id();
    // The kernel gives the files of such a process to root.
    let environment = fs::metadata(format!("/proc/{process}/environ")).unwrap();
    assert!(own == 0 || environment.uid() != own);
    drop(fixture);

    let fixture = Fixture::started();
    let process = fixture.server.as_ref().unwrap().id();
    let environment = fs::metadata(format!("/proc/{process}/environ")).unwrap();
    assert_eq!(environment.uid(), own);
}

/// The state directory does not exist, so network control fails in each case.
#[test]
fn takes_the_listener_of_systemd_from_every_child_and_plays() {
    const LAN: &[&str] = &["--lan-listener", "systemd", "--state", "/nonexistent"];
    const OFF: &[&str] = &["--lan-listener", "none", "--state", "/nonexistent"];
    const NAME: &str = "cassist-lan";
    const TWO: &str = "cassist-lan:cassist-lan";
    for (options, passed, category) in [
        (&[][..], Some((NAME, "1")), ""),
        (OFF, Some((NAME, "1")), ""),
        (LAN, Some((NAME, "1")), "state_directory_missing"),
        (LAN, None, "lan_listener_not_passed"),
        (LAN, Some(("other", "1")), "lan_listener_invalid"),
        // Two, a second one that is not there, and no number at all.
        (LAN, Some((TWO, "2")), "lan_listener_invalid"),
        (LAN, Some((NAME, "2")), "lan_listener_invalid"),
        (LAN, Some((NAME, "one")), "lan_listener_invalid"),
        (&[][..], Some((NAME, "one")), ""),
    ] {
        let mut fixture = Fixture::idle();
        fixture.options = options.iter().map(ToString::to_string).collect();
        fixture.use_confined_helpers();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        fixture.passed = Cell::new(passed.map(|(names, count)| (listener, names, count)));
        fixture.start();
        fixture.play_long_track();
        // With network control, both have limits. Then the decoder cannot tell.
        let free = usize::from(options.is_empty());
        assert_eq!(fixture.lines("sockets"), vec![""; free]);
        assert_eq!(fixture.note(2), Some(0));
        assert_eq!(fixture.outputs(), (1, 1 - free));
        if category.is_empty() {
            assert_eq!(fixture.status().get("lan"), None);
        } else {
            fixture.wait("the failure", |fixture| {
                fixture.status()["lan"]["reason"] == category
            });
        }
        if category == "state_directory_missing" {
            // The player keeps it, and closes what nobody would serve.
            let mut client = TcpStream::connect(address).unwrap();
            client.set_read_timeout(Some(LIMIT)).unwrap();
            assert_eq!(client.read(&mut [0]).unwrap(), 0);
        } else {
            // The server held the last copy.
            let refused = TcpStream::connect(address).unwrap_err();
            assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
        }
        let (status, stderr) = fixture.signal_server(Signal::SIGTERM);
        assert!(status.success());
        assert_eq!(stderr.trim_end(), category);
    }
}

#[test]
fn bad_options_are_named_although_a_listener_was_passed() {
    let mut fixture = Fixture::idle();
    fixture.options = vec!["--state".into(), "/nonexistent".into()];
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    fixture.passed = Cell::new(Some((listener, "cassist-lan", "1")));
    let (status, stderr) = finish(fixture.spawn_server("default-children", DEVICE));
    assert!(!status.success());
    assert_eq!(stderr, "lan_listener_missing\n");
}

/// Network control cannot work here in three ways, and nobody can be told. The
/// limits of the helpers apply all the same: the folder could appear later.
#[test]
fn plays_if_nothing_can_be_reported() {
    // Shorter than every time limit of a start, so that none was waited for.
    const SOON: Duration = Duration::from_secs(4);
    let mut fixture = Fixture::idle();
    fixture.use_confined_helpers();
    fixture.options = ["--state", "/nonexistent", "--lan-listener", "systemd"]
        .map(String::from)
        .into();
    fixture.reports_fail = true;
    let begun = Instant::now();
    fixture.start();
    let answered = begun.elapsed();
    fixture.play_long_track();
    let heard = begun.elapsed();
    // Not captured, so that a slow start is seen before it is too slow.
    let mut output = std::io::stdout().lock();
    writeln!(
        output,
        "answers after {answered:?}, first sound after {heard:?}"
    )
    .unwrap();
    assert!(heard < SOON, "first sound after {heard:?}");
    assert_eq!(fixture.outputs(), (1, 1));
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
    assert_eq!(mode(fixture.runtime.join("cassist")), 0o700);
    assert_eq!(mode(fixture.socket()), 0o600);
    fixture.play_long_track();

    let (status, stderr) = finish(fixture.spawn_server("default-children", DEVICE));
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
    let (status, stderr) = finish(fixture.spawn_server("default-children", DEVICE));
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

#[test]
fn slow_clients_do_not_disturb_playback() {
    let fixture = Fixture::started();
    // A full listing is larger than the socket buffers.
    for index in 0..1_024 {
        fixture.track(&format!("many/{index:04}{}.wav", "x".repeat(240)), "");
    }
    fixture.play_long_track();

    let mut slow = Vec::new();
    for _ in 0..4 {
        let mut stream = fixture.connect();
        stream
            .write_all(b"{\"command\":\"list\",\"path\":\"many\"}\n")
            .unwrap();
        slow.push(stream); // Never read.
    }
    for _ in 0..5 {
        let mut stream = fixture.connect();
        stream.write_all(b"{").unwrap();
        slow.push(stream); // Never finished.
    }
    fixture.assert_undisturbed();
    fixture.accept(&["pause"]);
    assert_eq!(fixture.status()["state"], "paused");
    fixture.accept(&["resume"]);
    fixture.assert_undisturbed();
    drop(slow);
}

#[test]
fn stops_cleanly_when_a_child_hangs() {
    for hang in [Fixture::play_stalled_decoder, Fixture::play_blocked_output] {
        let mut fixture = Fixture::started();
        hang(&fixture);
        assert!(!fixture.children_gone());
        fixture.accept(&["stop"]);
        assert_eq!(fixture.status(), stopped());
        assert!(fixture.children_gone());

        hang(&fixture);
        let (status, stderr) = fixture.signal_server(Signal::SIGTERM);
        assert!(status.success());
        assert_eq!(stderr, "");
        assert!(fixture.children_gone());
        assert!(!fixture.socket().exists());
    }
}

/// The stubs end by themselves here, so this says nothing about real tools.
#[test]
fn restarts_after_sigkill_while_a_child_hangs() {
    for hang in [Fixture::play_stalled_decoder, Fixture::play_blocked_output] {
        let mut fixture = Fixture::started();
        hang(&fixture);
        let (status, _) = fixture.signal_server(Signal::SIGKILL);
        assert!(!status.success());
        fixture.wait("stubs to end", Fixture::children_ended);

        fixture.start();
        assert_eq!(fixture.status(), stopped());
        let before = fixture.heard_frames();
        fixture.play_long_track();
        assert_eq!(fixture.runs(before)[0].start, 0);
    }
}

/// Somebody who listens quietly must not get full volume after an update.
#[test]
fn the_volume_outlasts_a_restart() {
    let mut fixture = Fixture::started();
    let file = fixture.runtime.join("cassist/volume");
    for (percent, signal) in [(40, Signal::SIGKILL), (20, Signal::SIGTERM)] {
        fixture.accept(&["volume", &percent.to_string()]);
        // A killed player had to save it before.
        fixture.wait("the volume to be saved", |_| {
            fs::read_to_string(&file).is_ok_and(|text| text == format!("{percent}\n"))
        });
        fixture.signal_server(signal);
        fixture.start();
        assert_eq!(fixture.status()["volume"], percent);
    }
}

/// A restart of the computer empties the runtime directory.
#[test]
fn the_volume_outlasts_a_restart_of_the_computer_with_network_control() {
    let (mut fixture, _) = networked();
    let runtime = fixture.runtime.join("cassist");
    let running = |fixture: &Fixture| {
        fixture.wait("network control", |fixture| {
            fixture.status()["lan"]["state"] == "running"
        });
    };
    running(&fixture);
    let state = fixture.path("state");
    let key = || {
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        let key = fs::read(state.join("identity/key.der")).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o400)).unwrap();
        key
    };
    let mut first = None;
    for percent in [30, 60] {
        // As from a slider: only the last one counts.
        for step in [90, 80, percent] {
            fixture.accept(&["volume", &step.to_string()]);
        }
        fixture.signal_server(Signal::SIGTERM);
        let now = key();
        assert_eq!(first.get_or_insert_with(|| now.clone()), &now);
        fs::remove_dir_all(&runtime).unwrap();
        fixture.start();
        assert_eq!(fixture.status()["volume"], percent);
        running(&fixture);
    }
    // The player crashes before the state folder has the newest value: 60 is still there.
    let noted = runtime.join("volume");
    fixture.accept(&["volume", "10"]);
    fixture.wait("the volume to be noted", |_| {
        fs::read_to_string(&noted).is_ok_and(|text| text == "10\n")
    });
    fixture.signal_server(Signal::SIGKILL);
    fixture.start();
    assert_eq!(fixture.status()["volume"], 10);

    // After the next restart of the computer, the player cannot look into its folder. So it
    // is quiet, which must not replace the value there.
    running(&fixture);
    fixture.signal_server(Signal::SIGTERM);
    fs::remove_dir_all(&runtime).unwrap();
    let options = fixture.options.clone();
    fixture.options.drain(..2); // --lan-address
    fixture
        .options
        .extend(["--lan-listener", "none"].map(String::from));
    fixture.start();
    let (_, shown, said) = fixture.client(&["status"]);
    let shown: Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(
        (&shown["volume"], &shown["volumeUnread"]),
        (&json!(35), &json!(true))
    );
    assert!(said.contains("does not know the volume you had set, so it starts quietly"));
    fixture.signal_server(Signal::SIGTERM);
    assert!(!noted.exists());
    // What somebody sets counts from then on, even the same number.
    fixture.start();
    fixture.accept(&["volume", "35"]);
    let shown = fixture.status();
    assert_eq!(
        (&shown["volume"], shown.get("volumeUnread")),
        (&json!(35), None)
    );
    fixture.signal_server(Signal::SIGTERM);
    assert_eq!(fs::read_to_string(&noted).unwrap(), "35\n");
    fs::remove_dir_all(&runtime).unwrap();
    fixture.options = options;
    fixture.start();
    assert_eq!(fixture.status()["volume"], 10);
}

#[test]
fn a_new_player_starts_in_the_middle_until_somebody_sets_a_volume() {
    let mut fixture = Fixture::idle();
    let file = fixture.runtime.join("cassist/volume");
    fs::remove_file(&file).unwrap();
    for _ in 0..2 {
        fixture.start();
        let shown = fixture.status();
        assert_eq!(
            (&shown["volume"], shown.get("volumeUnread")),
            (&json!(50), None)
        );
        fixture.signal_server(Signal::SIGTERM);
        assert!(!file.exists());
    }
    // Damaged, so somebody had set one.
    fs::write(&file, "loud").unwrap();
    fixture.start();
    let shown = fixture.status();
    assert_eq!(
        (&shown["volume"], &shown["volumeUnread"]),
        (&json!(35), &json!(true))
    );
}

/// The volume in the runtime folder does not come in time, or is damaged behind a good
/// beginning. In both cases a quieter one in the state folder counts, and nothing is saved, not
/// at the end of the player either.
#[test]
fn a_volume_that_cannot_be_read_hides_no_quieter_one_and_is_not_saved() {
    const DAMAGED: &str = "100             damaged";
    let (mut fixture, _) = networked();
    let file = fixture.runtime.join("cassist/volume");
    for (saved, wanted) in [(0, 0), (10, 10), (90, 35)] {
        for is_late in [true, false] {
            fixture.accept(&["volume", &saved.to_string()]);
            fixture.signal_server(Signal::SIGTERM);
            fs::remove_file(&file).unwrap();
            if is_late {
                // Whoever opens it waits for somebody who writes.
                let private = nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR;
                nix::unistd::mkfifo(&file, private).unwrap();
            } else {
                fs::write(&file, DAMAGED).unwrap();
            }
            fixture.start();
            let shown = fixture.status();
            let is = (&shown["volume"], &shown["volumeUnread"]);
            assert_eq!(is, (&json!(wanted), &json!(true)), "{saved} {is_late}");
            fixture.signal_server(Signal::SIGTERM);
            // Neither file has a new value: this one here, the other one at the next start.
            if is_late {
                assert!(fs::metadata(&file).unwrap().file_type().is_fifo());
            } else {
                assert_eq!(fs::read_to_string(&file).unwrap(), DAMAGED);
            }
            fs::remove_file(&file).unwrap();
            fixture.start();
            let shown = fixture.status();
            let is = (&shown["volume"], shown.get("volumeUnread"));
            assert_eq!(is, (&json!(saved), None), "{saved} {is_late}");
        }
    }
    // The one in the state folder is damaged, and there is no other.
    fixture.signal_server(Signal::SIGTERM);
    fs::remove_file(&file).unwrap();
    let state = fixture.path("state");
    let set = |mode| fs::set_permissions(&state, fs::Permissions::from_mode(mode)).unwrap();
    let kept = state.join("identity/volume");
    set(0o700);
    fs::write(&kept, DAMAGED).unwrap();
    set(0o400);
    fixture.start();
    let shown = fixture.status();
    let is = (&shown["volume"], &shown["volumeUnread"]);
    assert_eq!(is, (&json!(35), &json!(true)));
    fixture.signal_server(Signal::SIGTERM);
    assert!(!file.exists());
    set(0o700);
    assert_eq!(fs::read_to_string(&kept).unwrap(), DAMAGED);
    set(0o400);
}

#[test]
fn a_missing_state_folder_does_not_mean_that_nobody_set_a_volume() {
    let (mut fixture, _) = networked();
    fixture.signal_server(Signal::SIGTERM);
    fs::remove_dir_all(fixture.runtime.join("cassist")).unwrap();
    // As if its disk were not mounted.
    let state = fixture.path("state");
    fs::rename(&state, fixture.path("elsewhere")).unwrap();
    fixture.start();
    fixture.wait("the failure", |fixture| {
        fixture.status()["lan"]["reason"] == "state_directory_missing"
    });
    let shown = fixture.status();
    assert_eq!(
        (&shown["volume"], &shown["volumeUnread"]),
        (&json!(35), &json!(true))
    );
}

/// The look at other programs fails, here since one is inside. The volume is known all the same,
/// after a restart of the computer too.
#[test]
fn a_failed_look_does_not_hide_the_volume() {
    let (mut fixture, _) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    fixture.accept(&["volume", "20"]);
    fixture.signal_server(Signal::SIGTERM);
    fs::remove_dir_all(fixture.runtime.join("cassist")).unwrap();
    let state = fixture.path("state");
    let set = |mode| fs::set_permissions(&state, fs::Permissions::from_mode(mode)).unwrap();
    set(0o700);
    let mut inside = Command::new("/bin/sleep")
        .arg("300")
        .current_dir(state.join("identity"))
        .spawn()
        .unwrap();
    set(0o400);
    fixture.start();
    // On a busy computer, the time runs out before that one is found. Another program can
    // have the port for a moment, which is told first and tried again.
    fixture.wait("the look to fail", |fixture| {
        let reason = fixture.status()["lan"]["reason"].take();
        let reason = reason.as_str().unwrap_or_default();
        reason.starts_with("state_directory_")
    });
    let shown = fixture.status();
    inside.kill().unwrap();
    inside.wait().unwrap();
    assert_eq!(
        (&shown["volume"], shown.get("volumeUnread")),
        (&json!(20), None)
    );
}

#[test]
fn reaps_children_when_started_with_sigchld_ignored() {
    let mut fixture = Fixture::idle();
    fixture.start_with("ignore-children");
    fixture.track("short.flac", "24000");
    fixture.accept(&["play", "short.flac"]);
    fixture.wait("end of track", |fixture| {
        fixture.status()["state"] != "playing"
    });
    assert_eq!(fixture.status(), stopped());
    fixture.play_long_track();
    fixture.accept(&["stop"]);
    assert!(fixture.children_gone());
}

#[test]
fn a_stalled_decoder_fails_the_track() {
    let fixture = Fixture::started();
    fixture.play_stalled_decoder();
    // The player allows the decoder 15 seconds.
    fixture.wait_up_to(Duration::from_secs(40), "stall failure", |fixture| {
        fixture.status()["state"] != "playing"
    });
    assert_eq!(
        fixture.status(),
        json!({
            "state": "failed",
            "track": "stalled.flac",
            "renderedPositionMs": 1_024,
            "error": "decoder_failed",
            "presentation": "unknown",
            "trackInstance": 1,
            "durationMs": null,
        })
    );
    assert!(fixture.children_gone());
    fixture.play_long_track();
}

#[test]
fn refuses_a_device_that_does_not_convert() {
    let fixture = Fixture::idle();
    for device in ["hw", "hw:0,0"] {
        let (status, stderr) = finish(fixture.spawn_server("default-children", device));
        assert_eq!(status.code(), Some(1));
        assert_eq!(stderr, "unsupported_device\n");
        assert!(!fixture.socket().exists());
    }
}
