// SPDX-License-Identifier: Apache-2.0
//! The tools are stub scripts. Each content frame carries its own index, and
//! the "sound card" is a FIFO read by the test, so the test sets the pace.

use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

use nix::{
    fcntl::OFlag,
    sys::{
        epoll::{Epoll, EpollCreateFlags, EpollEvent, EpollFlags},
        stat::Mode,
    },
    unistd::mkfifo,
};

use super::{
    board::Changes,
    frames::Index,
    handover::{Command as Order, Completion, Refusal},
    length,
    linux::Timing,
    process::decoder_command,
    Config, Error, Folder, Format, Limits, Opener, Player, Repeat, Sink, State, Status, Track,
};

/// Only reached by a broken build; no test passes by waiting this long.
const HANG: Duration = Duration::from_secs(30);
/// More frames than the pipes and `cat` between player and test can hold.
const BEYOND_BUFFERS: usize = 200_000;
/// Frames of a decoder that stops early. Not a whole number of blocks, so the
/// last part must not be held back.
const PARTIAL: u64 = 10_000;
const BLOCK_FRAMES: usize = 1024;

/// Neither a slow machine nor a slow stub causes silence, a failure or pacing,
/// so any silence heard has another cause.
const STEADY: Timing = Timing {
    grace: Duration::from_secs(60),
    decoder_stall: Duration::from_secs(60),
    seek_allowance: Duration::ZERO,
    first_audio_limit: Duration::from_secs(600),
    output_stall: Duration::from_secs(60),
    speed: 1_000_000,
    clock_break: Duration::from_secs(1_000_000),
    late_look: false,
    hold_lengths: None,
    clock_ahead: None,
    terminal_prefix: None,
    short_write: None,
};
/// Silence soon follows when the decoder has nothing.
const EAGER: Timing = Timing {
    grace: Duration::from_millis(5),
    ..STEADY
};

// A stub that hangs watches for the test process to stop being its parent, so
// it cannot outlive a dead test, even one that died before the stub started.
// The kernel is asked each time: `$PPID` is fixed, and may name the adopter or
// a reused process. The other stubs end by themselves or when a pipe closes.
const FFMPEG: &str = r#"#!/bin/sh
at=0.000
while [ $# -gt 0 ]; do
    [ "$1" = -ss ] && at=$2
    shift
done
dir=${0%/*}
echo $$ >> "$dir/decoders"
read -r mode < "$dir/decoder-mode"
read -r test < "$dir/test"
attended() { read -r _ _ _ parent _ < /proc/$$/stat && [ "$parent" = "$test" ]; }
part() { /usr/bin/head -c 80000 /proc/self/fd/0; }
case $(/usr/bin/readlink /proc/self/fd/0) in
*.hang) mode=hang ;;
*.part) mode=stall ;;
*.late) mode=late-failure ;;
esac
case $mode in
corrupt) exit 1 ;;
empty) exit 0 ;;
short) part; exit 0 ;;
late-end) part; /usr/bin/sleep 0.3; exit 0 ;;
crash) part; exit 3 ;;
late-failure) exec >&-; /usr/bin/sleep 0.3; exit 1 ;;
stall | hang)
    [ "$mode" = stall ] && part
    while attended; do /usr/bin/sleep 0.2; done
    exit 0
    ;;
gated)
    part || exit 1
    while attended; do
        [ -f "$dir/decoder-go" ] && break
        /usr/bin/sleep 0.05
    done
    part || exit 1
    exit 0
    ;;
late-start)
    for turn in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
        attended || exit 1
        /usr/bin/sleep 0.2
    done
    part
    exit 0
    ;;
slow)
    for turn in 1 2 3 4 5 6 7 8 9 10 11 12; do
        part || exit 1
        /usr/bin/sleep 0.25
    done
    exit 0
    ;;
esac
ms=$((${at%.*} * 1000 + 1${at#*.} - 1000))
exec /usr/bin/tail -c +$((ms * 384 + 1)) /proc/self/fd/0
"#;

// Opened for reading as well at first, or a FIFO without a reader would block.
const APLAY: &str = r#"#!/bin/sh
dir=${0%/*}
echo $$ >> "$dir/outputs"
read -r mode < "$dir/output-mode"
read -r test < "$dir/test"
attended() { read -r _ _ _ parent _ < /proc/$$/stat && [ "$parent" = "$test" ]; }
exec 3<>"$dir/speaker" >"$dir/speaker" 3>&-
case $mode in
lost) /usr/bin/head -c 8192; exit 1 ;;
# All input is taken, but the last of it never finishes playing.
linger)
    /usr/bin/cat
    while attended; do /usr/bin/sleep 0.2; done
    exit 0
    ;;
unpaced) exec /usr/bin/cat > /dev/null ;;
blocked)
    while attended; do /usr/bin/sleep 0.2; done
    exit 0
    ;;
esac
exec /usr/bin/cat
"#;

struct Rig(PathBuf);

impl Rig {
    fn empty() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "cassist-local-player-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let rig = Self(dir);
        rig.new_fifo();
        rig.mode("decoder", "normal");
        rig.mode("output", "normal");
        fs::write(rig.0.join("test"), format!("{}\n", std::process::id())).unwrap();
        rig
    }

    fn new_fifo(&self) {
        mkfifo(&self.0.join("speaker"), Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
    }

    fn new() -> Self {
        let rig = Self::empty();
        rig.install("ffmpeg", FFMPEG);
        rig.install("aplay", APLAY);
        rig
    }

    /// Written by another process: a writable descriptor here could leak into
    /// a concurrent test's fork and make the exec fail with ETXTBSY.
    fn install(&self, name: &str, script: &str) {
        let mut child = Command::new("/bin/sh")
            .args(["-c", r#"cat > "$1" && chmod 700 "$1""#, "sh"])
            .arg(self.0.join(name))
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(script.as_bytes()).unwrap();
        drop(stdin);
        assert!(child.wait().unwrap().success());
    }

    fn mode(&self, tool: &str, mode: &str) {
        fs::write(self.0.join(format!("{tool}-mode")), format!("{mode}\n")).unwrap();
    }

    fn config(&self, device: &str) -> Config {
        Config {
            ffmpeg: self.0.join("ffmpeg"),
            sink: Sink::Card {
                aplay: self.0.join("aplay"),
                device: device.into(),
            },
            helpers: Default::default(),
        }
    }

    fn player(&self, timing: Timing) -> Player {
        Player::start_with(self.config("default"), self.opener(), timing).unwrap()
    }

    fn track(&self, frames: u64) -> Track {
        let path = self.0.join("track");
        Self::write_content(&path, 0..frames);
        Track {
            file: File::open(path).unwrap(),
            format: Format::Flac,
            label: "synthetic".into(),
            origin: None,
        }
    }

    fn write_content(path: &Path, frames: std::ops::Range<u64>) {
        let mut bytes = Vec::new();
        for frame in frames {
            let left = (frame & 0x3fff) as f32 / 32_768.0;
            let right = ((frame >> 14) + 1) as f32 / 32_768.0;
            bytes.extend(left.to_le_bytes());
            bytes.extend(right.to_le_bytes());
        }
        fs::write(path, bytes).unwrap();
    }

    /// Both channels hold one value, so a fade is only the envelope.
    fn constant(&self, frames: u64, sample: f32) -> Track {
        let path = self.0.join("constant");
        let mut bytes = Vec::new();
        let raw = sample.to_le_bytes();
        for _ in 0..frames {
            bytes.extend(raw);
            bytes.extend(raw);
        }
        fs::write(&path, bytes).unwrap();
        Track {
            file: File::open(path).unwrap(),
            format: Format::Flac,
            label: "constant".into(),
            origin: None,
        }
    }

    /// Opens below the rig. The real one is tested with the whole server.
    fn opener(&self) -> Opener {
        let root = self.0.clone();
        Arc::new(move |path: &str| -> Result<Track, &'static str> {
            Ok(Track {
                file: File::open(root.join(path)).map_err(|_| "not_found")?,
                format: match path.rsplit('.').next() {
                    Some("mp3") => Format::Mp3,
                    Some("m4a") => Format::Mp4,
                    Some("aac") => Format::Aac,
                    Some("wav") => Format::Wav,
                    _ => Format::Flac,
                },
                label: path.to_owned(),
                origin: None,
            })
        })
    }

    /// One file for each length in frames. `Some(0)` has no audio, so it does
    /// not decode; `None` is missing.
    fn album(&self, lengths: &[Option<u64>]) -> Folder {
        let path = self.0.join("album");
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        for (index, length) in lengths.iter().enumerate() {
            if let Some(frames) = length {
                Self::write_content(&path.join(index.to_string()), 0..*frames);
            }
        }
        Folder {
            path: "album".into(),
            names: (0..lengths.len()).map(|index| index.to_string()).collect(),
            truncated: false,
            start: (0, 0),
            in_use: None,
        }
    }

    /// Renames one file of an album so that its decoder misbehaves: `hang`
    /// before any audio, `part` after some, `late` for a failure well after
    /// its output closed.
    fn spoil(&self, album: &mut Folder, index: usize, how: &str) {
        let name = format!("{index}.{how}");
        let folder = self.0.join("album");
        fs::rename(folder.join(&album.names[index]), folder.join(&name)).unwrap();
        album.names[index] = name;
    }

    fn started(&self, log: &str) -> Vec<u32> {
        fs::read_to_string(self.0.join(log))
            .unwrap_or_default()
            .lines()
            .map(|line| line.parse().unwrap())
            .collect()
    }

    /// Children of this process still present, zombies included.
    fn alive(&self, log: &str) -> usize {
        let parent = std::process::id().to_string();
        self.started(log)
            .iter()
            .filter(|id| {
                fs::read_to_string(format!("/proc/{id}/stat")).is_ok_and(|stat| {
                    stat.rsplit(')').next().unwrap().split_whitespace().nth(1)
                        == Some(parent.as_str())
                })
            })
            .count()
    }

    /// The player kills its children before it says that it has ended. On a very busy computer,
    /// a killed one can take longer to go than the player waits, and is reaped later. One that
    /// was not killed would stay.
    fn assert_no_children(&self) {
        let alive = || (self.alive("decoders"), self.alive("outputs"));
        let end = Instant::now() + Duration::from_secs(10);
        while alive() != (0, 0) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(alive(), (0, 0));
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Speaker {
    file: File,
    epoll: Epoll,
    bytes: Vec<u8>,
    start: usize,
    received: usize,
    /// All silent frames read, and how often content came after silence.
    silent: usize,
    gaps: usize,
    was_silent: bool,
}

impl Speaker {
    /// Open before `play`, with no earlier output process left.
    ///
    /// Always a new FIFO. Closing ours does not discard what is left in it if
    /// a concurrent test is just starting a process: between fork and exec that
    /// holds a copy of every descriptor here, close-on-exec or not.
    fn open(rig: &Rig) -> Self {
        fs::remove_file(rig.0.join("speaker")).unwrap();
        rig.new_fifo();
        let file = File::options()
            .read(true)
            .custom_flags(OFlag::O_NONBLOCK.bits())
            .open(rig.0.join("speaker"))
            .unwrap();
        let epoll = Epoll::new(EpollCreateFlags::EPOLL_CLOEXEC).unwrap();
        epoll
            .add(&file, EpollEvent::new(EpollFlags::EPOLLIN, 0))
            .unwrap();
        Self {
            file,
            epoll,
            bytes: Vec::new(),
            start: 0,
            received: 0,
            silent: 0,
            gaps: 0,
            was_silent: false,
        }
    }

    /// Reads what is there. `false` if there was nothing.
    fn receive(&mut self) -> bool {
        self.bytes.drain(..self.start);
        self.start = 0;
        let mut chunk = [0; 16 * 1024];
        let count = self.file.read(&mut chunk).unwrap_or(0);
        self.bytes.extend(&chunk[..count]);
        self.received += count;
        count > 0
    }

    fn wait(&self, millis: u16) {
        // An interrupted wait only means looking again sooner.
        let _ = self.epoll.wait(&mut [EpollEvent::empty()], millis);
    }

    /// The content index of the next buffered frame; the inner `None` is silence.
    fn buffered(&mut self) -> Option<Option<u64>> {
        let raw = self.bytes.get(self.start..self.start + 4)?;
        let left = i16::from_le_bytes([raw[0], raw[1]]);
        let right = i16::from_le_bytes([raw[2], raw[3]]);
        self.start += 4;
        if right == 0 {
            assert_eq!(left, 0);
            self.silent += 1;
            self.was_silent = true;
            return Some(None);
        }
        self.gaps += usize::from(std::mem::take(&mut self.was_silent));
        Some(Some(((right as u64 - 1) << 14) | left as u64))
    }

    fn frame(&mut self) -> Option<u64> {
        let deadline = Instant::now() + HANG;
        loop {
            if let Some(frame) = self.buffered() {
                return frame;
            }
            assert!(Instant::now() < deadline, "no output");
            if !self.receive() {
                self.wait(100);
            }
        }
    }

    fn content(&mut self) -> u64 {
        let deadline = Instant::now() + HANG;
        loop {
            if let Some(frame) = self.frame() {
                return frame;
            }
            assert!(Instant::now() < deadline, "only silence");
        }
    }

    fn expect(&mut self, frames: std::ops::Range<u64>) {
        for frame in frames {
            assert_eq!(self.content(), frame);
        }
    }

    /// Hears the rest of the old content from `next`, without a dropout, then
    /// at most the one interrupted block of silence, then exactly `target`.
    fn seek(&mut self, mut next: u64, target: u64) {
        let (silent, gaps) = (self.silent, self.gaps);
        loop {
            let frame = self.content();
            if frame == target {
                break;
            }
            assert_eq!(frame, next);
            assert_eq!(self.gaps, gaps);
            next += 1;
        }
        assert!(self.gaps <= gaps + 1);
        assert!(self.silent - silent <= BLOCK_FRAMES);
    }

    /// Reads until the silence is longer than everything buffered before the
    /// call. Returns the content frame after the last one heard.
    fn silence(&mut self, mut next: u64) -> u64 {
        let mut silent = 0;
        while silent < BEYOND_BUFFERS {
            match self.frame() {
                Some(frame) => {
                    assert_eq!(frame, next);
                    next += 1;
                    silent = 0;
                }
                None => silent += 1,
            }
        }
        next
    }

    /// Listens until the player reaches `state`; returns all content heard.
    fn until(&mut self, player: &Player, state: State) -> Vec<u64> {
        let deadline = Instant::now() + HANG;
        let mut heard = Vec::new();
        loop {
            // Sampled first: afterwards no process can add to the FIFO.
            let reached = player.status().state == state;
            while self.receive() {
                while let Some(frame) = self.buffered() {
                    heard.extend(frame);
                }
            }
            if reached {
                return heard;
            }
            assert!(
                Instant::now() < deadline,
                "{state:?} not reached: {}, {} bytes received",
                describe(player),
                self.received
            );
            self.wait(5);
        }
    }
}

/// The state of a player, for a test that waited in vain.
fn describe(player: &Player) -> String {
    let status = player.status();
    format!(
        "{:?} {:?} at {} ms, error {:?}, queue {:?}, skipped {} {:?}",
        status.state,
        status.track,
        status.rendered_position_ms,
        status.error,
        status.queue,
        status.skipped,
        status.last_skipped
    )
}

/// Most tests give a command and wait until it is finished.
impl Player {
    fn order(&self, command: Order) -> Result<Completion, Refusal> {
        self.hand_over(command).map_err(|refused| refused.refusal)
    }

    fn wait(&self, command: Order) -> Result<Option<u64>, Error> {
        let mut completion = self.order(command)?;
        finish(&mut completion).unwrap_or(Err(Error::Unavailable))
    }

    fn play(&self, track: Track) -> Result<(), Error> {
        self.wait(Order::Play(track)).map(|_| ())
    }

    fn play_folder(&self, folder: Folder) -> Result<(), Error> {
        self.wait(Order::PlayFolder(folder)).map(|_| ())
    }

    fn next(&self) -> Result<(), Error> {
        self.wait(Order::Next).map(|_| ())
    }

    fn previous(&self) -> Result<(), Error> {
        self.wait(Order::Previous).map(|_| ())
    }

    fn pause(&self) -> Result<(), Error> {
        self.wait(Order::Pause).map(|_| ())
    }

    fn resume(&self) -> Result<(), Error> {
        self.wait(Order::Resume).map(|_| ())
    }

    fn stop(&self) -> Result<(), Error> {
        self.wait(Order::Stop).map(|_| ())
    }

    fn seek(&self, position_ms: u64) -> Result<(), Error> {
        self.wait(seek_to(position_ms)).map(|_| ())
    }

    fn seek_instance(&self, position_ms: u64, instance: u64) -> Result<(), Error> {
        self.wait(Order::Seek {
            position_ms,
            instance: Some(instance),
        })
        .map(|_| ())
    }

    fn sleep(&self, after_ms: u64, instance: u64) -> Result<u64, Error> {
        self.wait(Order::Sleep { after_ms, instance })?
            .ok_or(Error::Internal)
    }

    fn cancel_sleep(&self, timer: u64, instance: u64) -> Result<(), Error> {
        self.wait(Order::CancelSleep { timer, instance })
            .map(|_| ())
    }

    /// Keeps the owner thread from doing anything until the result is dropped.
    fn hold(&self) -> mpsc::Sender<()> {
        let (held, is_running) = self.queue_hold();
        is_running.recv_timeout(HANG).unwrap();
        held
    }

    /// The same, right after `command`: nothing is rendered in between, because
    /// the owner carries out all that waits before it renders.
    fn hold_after(&self, command: Order) -> mpsc::Sender<()> {
        let earlier = self.hold();
        drop(self.order(command).unwrap());
        let (held, is_running) = self.queue_hold();
        drop(earlier);
        is_running.recv_timeout(HANG).unwrap();
        held
    }

    fn queue_hold(&self) -> (mpsc::Sender<()>, mpsc::Receiver<()>) {
        let (running, is_running) = mpsc::channel();
        let (held, release) = mpsc::channel();
        self.order(Order::Hold { running, release }).unwrap();
        (held, is_running)
    }
}

fn seek_to(position_ms: u64) -> Order {
    Order::Seek {
        position_ms,
        instance: None,
    }
}

fn finish_within(
    completion: &mut Completion,
    limit: Duration,
) -> Option<Option<Result<Option<u64>, Error>>> {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async { tokio::time::timeout(limit, completion.finished()).await })
        .ok()
}

/// `None` if the owner thread ended first.
fn finish(completion: &mut Completion) -> Option<Result<Option<u64>, Error>> {
    finish_within(completion, HANG).expect("no answer")
}

/// Whether a wait ends at once. This uses up any earlier wake-up.
fn woken(changes: &mut Changes) -> bool {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async { tokio::time::timeout(Duration::ZERO, changes.wait()).await })
        .is_ok_and(|alive| alive)
}

/// Waits like a watcher: only for wake-ups, never by polling the status.
fn watch_until(player: &Player, changes: &mut Changes, ready: impl Fn(&Status) -> bool) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let watch = async {
                while !ready(&player.status()) {
                    assert!(changes.wait().await);
                }
            };
            let done = tokio::time::timeout(HANG, watch).await;
            assert!(done.is_ok(), "no wake-up: {}", describe(player));
        });
}

/// Waits for one wake-up without looking at the status. Whoever sees a change
/// there first leaves its wake-up behind.
fn wake_up(player: &Player, changes: &mut Changes) {
    let woken = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async { tokio::time::timeout(HANG, changes.wait()).await });
    assert_eq!(woken.ok(), Some(true), "no wake-up: {}", describe(player));
}

/// Exact comparison that says where and how the content differs.
#[track_caller]
fn assert_heard(heard: &[u64], expected: impl IntoIterator<Item = u64>, case: &str) {
    let mut expected = expected.into_iter();
    let total = heard.len();
    for (index, &frame) in heard.iter().enumerate() {
        let wanted = expected.next();
        assert_eq!(
            Some(frame),
            wanted,
            "{case}: heard (left) differs at index {index} of {total}"
        );
    }
    let missing = expected.next();
    assert_eq!(missing, None, "{case}: ended early after {total} frames");
}

/// A second reader stands in for a process that is between fork and exec.
#[test]
fn a_new_speaker_never_hears_an_earlier_one() {
    let rig = Rig::empty();
    let earlier = Speaker::open(&rig);
    let inherited = earlier.file.try_clone().unwrap();
    let mut writer = File::options()
        .write(true)
        .open(rig.0.join("speaker"))
        .unwrap();
    writer.write_all(&[1; 4_096]).unwrap();
    drop((writer, earlier));
    assert!(!Speaker::open(&rig).receive());
    drop(inherited);
}

#[test]
fn plays_every_frame_of_a_long_track_once_then_stops() {
    const FRAMES: u64 = 1_100_123; // 22.9 s, and 4.4 MB even as S16.
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(FRAMES)).unwrap();
    assert_eq!(player.status().track.as_deref(), Some("synthetic"));
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, 0..FRAMES, "long");
    assert_eq!(speaker.silent, 0);
    let status = player.status();
    assert_eq!((status.track, status.error), (None, None));
    rig.assert_no_children();
}

#[test]
fn terminal_render_drains_only_its_published_prefix_then_can_play_again() {
    const PREFIX: u64 = 7;
    const FRAMES: u64 = 4_096;
    let rig = Rig::new();
    let player = rig.player(Timing {
        terminal_prefix: Some(PREFIX),
        ..STEADY
    });
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(FRAMES)).unwrap();
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, 0..PREFIX, "terminal prefix");
    assert_eq!(speaker.silent, 0);
    assert_eq!(player.status().error, None);
    drop(speaker);
    rig.assert_no_children();

    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(FRAMES)).unwrap();
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, 0..FRAMES, "restart");
    assert_eq!(speaker.silent, 0);
    assert_eq!(player.status().error, None);
    rig.assert_no_children();
}

/// One real write accepts fewer than `PIPE_BUF` bytes of a 1024-frame block,
/// and splits a frame. The rest of that block is written afterwards. The next
/// decoder does not start.
#[test]
fn a_short_nonblocking_write_still_drains_only_the_published_prefix() {
    const PREFIX: u64 = 1024;
    const FRAMES: u64 = 4_096;
    const SHORT: usize = 1001;
    let rig = Rig::new();
    let player = rig.player(Timing {
        terminal_prefix: Some(PREFIX),
        short_write: Some(SHORT),
        ..STEADY
    });
    let mut speaker = Speaker::open(&rig);
    player
        .play_folder(rig.album(&[Some(FRAMES), Some(FRAMES)]))
        .unwrap();
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, 0..PREFIX, "short write");
    assert_eq!(speaker.silent, 0);
    assert_eq!(player.status().error, None);
    assert_eq!(rig.started("decoders").len(), 1);
    rig.assert_no_children();
}

/// A decoder that reports success early is indistinguishable from a short
/// file. Its last part block waits for the late end, without a dropout.
#[test]
fn an_early_or_late_end_plays_what_was_decoded() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    for mode in ["short", "late-end"] {
        rig.mode("decoder", mode);
        let mut speaker = Speaker::open(&rig);
        player.play(rig.track(480_000)).unwrap();
        let heard = speaker.until(&player, State::Stopped);
        assert_heard(&heard, 0..PARTIAL, mode);
        assert_eq!(speaker.silent, 0, "{mode}");
        rig.assert_no_children();
    }
}

#[test]
fn sleep_returns_its_generation_and_ends_with_the_playback() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..5_000);
    let instance = player.status().instance.expect("playback");
    assert_eq!(player.sleep(0, instance), Err(Error::SleepRefused));
    assert_eq!(player.sleep(u64::MAX, instance), Err(Error::SleepRefused));
    let timer = player.sleep(1_000, instance).unwrap();
    // The command itself returns the generation. A second sleep replaces it
    // and the first generation is then stale.
    let replaced = player.sleep(2_000, instance).unwrap();
    assert_ne!(replaced, timer);
    assert_eq!(player.cancel_sleep(timer, instance), Err(Error::SleepStale));
    assert_eq!(player.cancel_sleep(replaced, instance), Ok(()));
    assert_eq!(
        player.cancel_sleep(replaced, instance),
        Err(Error::SleepStale)
    );

    let timer = player.sleep(10_000, instance).unwrap();
    // Pause keeps the displayed content position. `silence` reads 200 000
    // silent frames, about 4.2 s, which is inside this 10 s deadline, so the
    // timer is still the one just accepted.
    player.pause().unwrap();
    let at = player.status().rendered_position_ms;
    let next = speaker.silence(5_000);
    assert_eq!(next / 48, at);
    assert_eq!(player.status().rendered_position_ms, at);
    assert_eq!(player.cancel_sleep(timer, instance), Ok(()));
    player.resume().unwrap();

    // Explicit play cancels the timer before the next playback begins.
    player.play(rig.track(480_000)).unwrap();
    let next = player.status().instance.expect("next playback");
    assert_ne!(next, instance);
    assert_eq!(player.cancel_sleep(timer, next), Err(Error::SleepStale));
    assert_eq!(player.sleep(1_000, instance), Err(Error::TrackChanged));

    let timer = player.sleep(1_000, next).unwrap();
    player.stop().unwrap();
    assert_eq!(player.cancel_sleep(timer, next), Err(Error::NothingPlaying));
    assert_eq!(player.sleep(1_000, next), Err(Error::NothingPlaying));

    // A playback that fails cancels the timer before it is forgotten.
    let mut album = rig.album(&[Some(480_000)]);
    rig.spoil(&mut album, 0, "late");
    player.play_folder(album).unwrap();
    let failed = player.status().instance.expect("playback");
    let timer = player.sleep(1_000, failed).unwrap();
    let _ = speaker.until(&player, State::Failed);
    assert_eq!(player.status().state, State::Failed);
    assert_eq!(
        player.cancel_sleep(timer, failed),
        Err(Error::NothingPlaying)
    );
    // The failed status still names the instance. That is not a live playback.
    assert_eq!(player.status().instance, Some(failed));
    assert_eq!(player.sleep(1_000, failed), Err(Error::NothingPlaying));

    // A replacement that the timer refuses leaves the accepted generation.
    player.play(rig.track(480_000)).unwrap();
    let kept = player.status().instance.expect("playback");
    let timer = player.sleep(1_000, kept).unwrap();
    assert_eq!(player.sleep(0, kept), Err(Error::SleepRefused));
    assert_eq!(player.cancel_sleep(timer, kept), Ok(()));

    // The old timer is armed at 1 s while the owner is held, so its deadline is
    // one second after the frontier already published. Stop is queued before the
    // next play and cancels that timer. The new playback then renders 60 000 frames
    // (1.25 s at 48 kHz), which is past that absolute deadline.
    let held = player.hold();
    let mut armed = player
        .order(Order::Sleep {
            after_ms: 1_000,
            instance: kept,
        })
        .unwrap();
    let mut stopping = player.order(Order::Stop).unwrap();
    drop(held);
    let timer = finish(&mut armed)
        .expect("owner")
        .expect("sleep")
        .expect("generation");
    assert_eq!(finish(&mut stopping), Some(Ok(None)));
    // Stop retires the old output before we replace its FIFO.
    drop(speaker);
    let mut speaker = Speaker::open(&rig);
    let mut started = player.order(Order::Play(rig.track(3_000_000))).unwrap();
    assert_eq!(finish(&mut started), Some(Ok(None)));
    let restarted = player.status().instance.expect("restart");
    speaker.expect(0..60_000);
    assert_eq!(
        player.cancel_sleep(timer, restarted),
        Err(Error::SleepStale)
    );
    let again = player.sleep(1_000, restarted).unwrap();
    assert_ne!(again, timer);
    assert_eq!(player.cancel_sleep(again, restarted), Ok(()));
    player.stop().unwrap();
    drop(speaker);

    // A fresh speaker, so the two commands are not waiting on the old output.
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..1);
    let live = player.status().instance.expect("playback");
    let mut sleep = player
        .order(Order::Sleep {
            after_ms: 1_000,
            instance: live,
        })
        .unwrap();
    let mut pause = player.order(Order::Pause).unwrap();
    assert!(matches!(finish(&mut sleep), Some(Ok(Some(_)))));
    assert_eq!(finish(&mut pause), Some(Ok(None)));
}

/// One raw S16LE frame. A fade scales both samples, so this is not the shared
/// index decoder: that one reads the right sample as the high part of the index.
fn take_raw(speaker: &mut Speaker) -> Option<(i16, i16)> {
    let raw = speaker.bytes.get(speaker.start..speaker.start + 4)?;
    let left = i16::from_le_bytes([raw[0], raw[1]]);
    let right = i16::from_le_bytes([raw[2], raw[3]]);
    speaker.start += 4;
    Some((left, right))
}

/// Raw frames until `state`, including whatever is still in the buffer or the
/// FIFO after the state is noticed. The wait is bounded, and so is the count.
fn drain_raw_until(
    speaker: &mut Speaker,
    player: &Player,
    state: State,
    limit: usize,
) -> Vec<(i16, i16)> {
    let deadline = Instant::now() + HANG;
    let mut heard = Vec::new();
    loop {
        let reached = player.status().state == state;
        // Empty what is already buffered before reading the FIFO again.
        loop {
            while let Some(sample) = take_raw(speaker) {
                heard.push(sample);
                assert!(heard.len() <= limit, "more output than the deadline");
            }
            if !speaker.receive() {
                break;
            }
        }
        if reached {
            return heard;
        }
        assert!(Instant::now() < deadline, "{state:?} not reached");
        speaker.wait(20);
    }
}

/// One synthetic sample after the sleep envelope. `index` is the content index
/// written into the file, `fade_at` is the first faded content frame, and the
/// deadline is 960 frames later. The scale is `write_content` then `Block::encode`.
fn faded_sample(index: u64, fade_at: u64, unfaded: f32) -> i16 {
    const FADE: f32 = 960.0;
    let gain = 1.0 - (index - fade_at) as f32 / FADE;
    (unfaded * gain * 32_768.0).round() as i16
}

fn faded_left(index: u64, fade_at: u64) -> i16 {
    faded_sample(index, fade_at, (index & 0x3fff) as f32 / 32_768.0)
}

/// Right sample: `((index >> 14) + 1) / 32_768`, then the same envelope. A small
/// value rounds to zero before the fade ends; that zero is the sample.
fn faded_right(index: u64, fade_at: u64) -> i16 {
    faded_sample(index, fade_at, ((index >> 14) + 1) as f32 / 32_768.0)
}

#[test]
fn sleep_fades_the_commanded_playback_and_the_session_ends() {
    const FRAMES: u64 = 96_000;
    const FADE: u64 = 960;
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    // Hold before the first render. The session frontier is 0, and `sleep` adds
    // its second to that frontier. The second includes the 960-frame fade.
    // `order` only queues: waiting here would deadlock on the hold.
    let held = player.hold_after(Order::Play(rig.track(FRAMES)));
    let instance = player.status().instance.expect("playback");
    let mut sleep = player
        .order(Order::Sleep {
            after_ms: 1_000,
            instance,
        })
        .unwrap();
    drop(held);
    assert!(matches!(finish(&mut sleep), Some(Ok(Some(_)))));
    let silence_at = 48_000u64;
    let heard = drain_raw_until(&mut speaker, &player, State::Stopped, silence_at as usize);
    assert_eq!(
        heard.len() as u64,
        silence_at,
        "the deadline did not truncate"
    );
    let fade_at = silence_at - FADE;
    for index in fade_at..silence_at {
        let expected = faded_left(index, fade_at);
        assert_eq!(heard[index as usize].0, expected, "frame {index}");
        assert!(expected > 0, "frame {index} was quantized to silence");
    }
    assert_eq!(player.status().state, State::Stopped);
    assert_eq!(player.status().error, None);
    rig.assert_no_children();
}

#[test]
fn sleep_survives_the_automatic_advance_to_the_next_file() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    let held = player.hold_after(Order::PlayFolder(rig.album(&[Some(24_000), Some(48_000)])));
    let first = player.status().instance.expect("first");
    let mut sleep = player
        .order(Order::Sleep {
            after_ms: 60_000,
            instance: first,
        })
        .unwrap();
    drop(held);
    let timer = finish(&mut sleep)
        .expect("owner")
        .expect("sleep")
        .expect("generation");
    speaker.expect(0..24_000);
    speaker.expect(0..1_000);
    // The second file is another shown instance of the same playback.
    let second = player.status().instance.expect("second");
    assert_eq!(player.status().track.as_deref(), Some("album/1"));
    assert_ne!(second, first);
    assert_eq!(player.cancel_sleep(timer, second), Ok(()));
    player.stop().unwrap();
    rig.assert_no_children();
}

/// One gated constant, held until a 202 ms sleep is accepted, then released.
/// The caller drains to 192 ms before the decoder's second part.
struct GatedFade {
    rig: Rig,
    player: Player,
    speaker: Speaker,
    instance: u64,
    timer: u64,
}

fn gated_fade() -> GatedFade {
    let rig = Rig::new();
    rig.mode("decoder", "gated");
    let player = rig.player(STEADY);
    let speaker = Speaker::open(&rig);
    let held = player.hold_after(Order::Play(rig.constant(20_000, 0.5)));
    let instance = player.status().instance.expect("playback");
    let mut sleep = player
        .order(Order::Sleep {
            after_ms: 202,
            instance,
        })
        .unwrap();
    drop(held);
    let timer = finish(&mut sleep)
        .expect("owner")
        .expect("sleep")
        .expect("generation");
    GatedFade {
        rig,
        player,
        speaker,
        instance,
        timer,
    }
}

/// Reads whatever is already published while waiting for 192 ms. A small FIFO
/// would otherwise fill at 9 216 frames and stop the owner short of that mark.
fn drain_until_192(speaker: &mut Speaker, player: &Player) -> Vec<(i16, i16)> {
    let wait = Instant::now() + HANG;
    let mut heard = Vec::new();
    while player.status().rendered_position_ms != 192 {
        loop {
            while let Some(sample) = take_raw(speaker) {
                heard.push(sample);
                assert!(heard.len() <= 9_216, "more than the first rendered part");
            }
            if !speaker.receive() {
                break;
            }
        }
        assert!(
            Instant::now() < wait,
            "192 ms was not published: {}",
            describe(player)
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    heard
}

/// The constant file is not an index, so the shared decoder never reads it.
/// A gated decoder reads one part, 80 000 bytes. That is 10 000 input frames
/// at two channels of f32. Nine full 1 024-frame blocks are rendered, 9 216,
/// and the remaining 784 stay held until the next part. It then waits until
/// `decoder-go` and reads the other part. The file is 20 000 frames, so the
/// second part ends it. Sleep is 202 ms (9 696 frames): unity through
/// frame 8 735, the fade through 9 215. Cancel is ordered at the published
/// 192 ms (9 216 frames), where the gain is 0.5.
#[test]
fn cancel_during_the_fade_ramps_back_to_unity() {
    let GatedFade {
        rig,
        player,
        mut speaker,
        instance,
        timer,
    } = gated_fade();
    let mut raw = drain_until_192(&mut speaker, &player);
    assert_eq!(player.cancel_sleep(timer, instance), Ok(()));
    fs::write(rig.0.join("decoder-go"), b"\n").unwrap();
    raw.extend(drain_raw_until(
        &mut speaker,
        &player,
        State::Stopped,
        20_000 - raw.len(),
    ));
    assert_eq!(raw.len(), 20_000, "the file was not heard whole");
    let full = (0.5f32 * 32_768.0).round() as i16;
    let sample = |gain: f32| (0.5 * gain * 32_768.0).round() as i16;
    for (index, pair) in raw.iter().enumerate() {
        let expected = if index < 8_736 {
            full
        } else if index < 9_216 {
            sample(1.0 - (index - 8_736) as f32 / 960.0)
        } else if index < 10_176 {
            sample(0.5 + (index - 9_216) as f32 * 0.5 / 960.0)
        } else {
            full
        };
        assert_eq!(pair.0, expected, "left {index}");
        assert_eq!(pair.1, expected, "right {index}");
    }
    assert_eq!(player.status().state, State::Stopped);
    assert_eq!(player.status().error, None);
    rig.assert_no_children();
}

/// The first fade has already reached half gain. A replacement must recover
/// for 960 frames before its own 960-frame fade can start.
#[test]
fn replacing_an_active_fade_at_forty_ms_recovers_then_fades() {
    let mut fade = gated_fade();
    let raw = drain_until_192(&mut fade.speaker, &fade.player);
    let replacement = fade.player.sleep(40, fade.instance).expect("replacement");
    assert_ne!(replacement, fade.timer);
    assert_eq!(
        fade.player.cancel_sleep(fade.timer, fade.instance),
        Err(Error::SleepStale)
    );
    check_gated_deadline(fade, raw, 11_136);
}

#[test]
fn refusing_a_thirty_nine_ms_replacement_preserves_the_active_fade() {
    let mut fade = gated_fade();
    let raw = drain_until_192(&mut fade.speaker, &fade.player);
    assert_eq!(
        fade.player.sleep(39, fade.instance),
        Err(Error::SleepRefused)
    );
    check_gated_deadline(fade, raw, 9_696);
}

fn check_gated_deadline(mut fade: GatedFade, mut raw: Vec<(i16, i16)>, deadline: usize) {
    // Only release the remaining PCM after the owner has answered every order.
    fs::write(fade.rig.0.join("decoder-go"), b"\n").unwrap();
    raw.extend(drain_raw_until(
        &mut fade.speaker,
        &fade.player,
        State::Stopped,
        deadline - raw.len(),
    ));
    assert_eq!(raw.len(), deadline);
    let fade_at = deadline - 960;
    for (index, &pair) in raw.iter().enumerate() {
        let expected = if index < 8_736 {
            16_384
        } else if index < 9_216 {
            faded_sample(index as u64, 8_736, 0.5)
        } else if index < fade_at {
            let gain = 0.5 + (index - 9_216) as f32 * 0.5 / 960.0;
            (0.5 * gain * 32_768.0).round() as i16
        } else {
            faded_sample(index as u64, fade_at as u64, 0.5)
        };
        assert_eq!(pair, (expected, expected), "stereo frame {index}");
    }
    assert_eq!(fade.player.status().state, State::Stopped);
    assert_eq!(fade.player.status().error, None);
    fade.rig.assert_no_children();
}

/// Stop while the first decoder is still gated, so its recovery has not been
/// played out. The old speaker is dropped. The new file's gate is opened at
/// once. The first part is 10 000 input frames, but only 9 216 are rendered
/// before the gate, with 784 held. Waiting for 10 000 rendered frames before
/// the release would stall. Every frame of the stopped file is the
/// constant, not the old ramp.
#[test]
fn a_new_playback_after_cancel_starts_at_full_scale() {
    let GatedFade {
        rig,
        player,
        mut speaker,
        instance,
        timer,
    } = gated_fade();
    // The prefix is only drained so the FIFO cannot fill. It is not the new file.
    let _ = drain_until_192(&mut speaker, &player);
    assert_eq!(player.cancel_sleep(timer, instance), Ok(()));
    player.stop().unwrap();
    drop(speaker);
    let mut speaker = Speaker::open(&rig);
    player.play(rig.constant(20_000, 0.5)).unwrap();
    let fresh = player.status().instance.expect("fresh");
    assert_ne!(fresh, instance);
    fs::write(rig.0.join("decoder-go"), b"\n").unwrap();
    let raw = drain_raw_until(&mut speaker, &player, State::Stopped, 20_000);
    assert_eq!(raw.len(), 20_000, "the new file was not heard whole");
    let full = (0.5f32 * 32_768.0).round() as i16;
    assert_eq!(full, 16_384);
    assert!(
        raw.iter().all(|pair| *pair == (full, full)),
        "the new playback inherited the recovery"
    );
    assert_eq!(player.status().state, State::Stopped);
    assert_eq!(player.status().error, None);
    rig.assert_no_children();
}

/// Recovery from the midpoint cancel is 960 frames, and a new fade is another
/// 960. 39 ms is 1 872 frames, so its fade would start during recovery.
/// 40 ms is 1 920 frames, so its fade starts as recovery ends.
#[test]
fn a_rearm_during_recovery_needs_forty_milliseconds() {
    let GatedFade {
        rig,
        player,
        mut speaker,
        instance,
        timer,
    } = gated_fade();
    let mut raw = drain_until_192(&mut speaker, &player);
    // The position can be published before this read catches the FIFO, so the
    // prefix may be shorter than 9 216. What remains is in the terminal drain.
    assert!(raw.len() <= 9_216, "more than the first rendered part");
    assert_eq!(player.cancel_sleep(timer, instance), Ok(()));
    assert_eq!(player.sleep(39, instance), Err(Error::SleepRefused));
    let again = player.sleep(40, instance).expect("40 ms");
    assert_ne!(again, timer);
    fs::write(rig.0.join("decoder-go"), b"\n").unwrap();
    // Recovery is 960 frames and the accepted fade is another 960, so silence
    // starts at frame 11 136. The rest of the file is not part of that proof.
    raw.extend(drain_raw_until(
        &mut speaker,
        &player,
        State::Stopped,
        11_136 - raw.len(),
    ));
    assert_eq!(
        raw.len(),
        11_136,
        "recovery and the new fade were not both heard"
    );
    assert_eq!(player.status().state, State::Stopped);
    assert_eq!(player.status().error, None);
    rig.assert_no_children();
}

/// An explicit play while the fade is still running retires that session.
/// The next file is the constant, not the fade that was never cancelled.
#[test]
fn play_during_the_fade_starts_the_next_file_at_full_scale() {
    let GatedFade {
        rig,
        player,
        mut speaker,
        instance,
        ..
    } = gated_fade();
    let _ = drain_until_192(&mut speaker, &player);
    // Opening a speaker removes the FIFO. Keep this reader until play has
    // returned, or the owner can block on the old pipe and never finish.
    let fresh = Speaker::open(&rig);
    player.play(rig.constant(20_000, 0.5)).unwrap();
    drop(speaker);
    let mut speaker = fresh;
    let fresh = player.status().instance.expect("fresh");
    assert_ne!(fresh, instance);
    fs::write(rig.0.join("decoder-go"), b"\n").unwrap();
    let raw = drain_raw_until(&mut speaker, &player, State::Stopped, 20_000);
    let full = (0.5f32 * 32_768.0).round() as i16;
    assert_eq!(raw.len(), 20_000);
    assert!(raw.iter().all(|pair| *pair == (full, full)));
    assert_eq!(player.status().error, None);
    rig.assert_no_children();
}

#[test]
fn sleep_expires_while_paused_and_stops_without_a_command() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    // Hold before the first render, so the frontier is 0. Pause and a 1 s sleep
    // are queued before anything is published. The second includes the fade.
    let held = player.hold_after(Order::Play(rig.track(96_000)));
    let instance = player.status().instance.expect("playback");
    let mut pause = player.order(Order::Pause).unwrap();
    let mut sleep = player
        .order(Order::Sleep {
            after_ms: 1_000,
            instance,
        })
        .unwrap();
    drop(held);
    assert_eq!(finish(&mut pause), Some(Ok(None)));
    assert!(matches!(finish(&mut sleep), Some(Ok(Some(_)))));
    assert_eq!(player.status().state, State::Paused);
    // `until` samples the state first, then empties the buffer and the FIFO,
    // so a frame published as the state changes is still counted. Pause has no
    // content index: every frame is silence, and there are exactly 48 000.
    let heard = speaker.until(&player, State::Stopped);
    assert!(heard.is_empty(), "pause published programme audio");
    assert_eq!(speaker.silent, 48_000, "the deadline did not end the pause");
    assert_eq!(player.status().state, State::Stopped);
    assert_eq!(player.status().error, None);
    rig.assert_no_children();
}

#[test]
fn sleep_expires_after_the_automatic_advance_and_stops_without_a_command() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    // The first file is 24 000 frames. The sleep is 1 s from a frontier of 0,
    // so the deadline is frame 48 000 and the fade starts at 47 040. The second
    // file's content index restarts at 0, so its unfaded prefix is 0..23 040.
    let held = player.hold_after(Order::PlayFolder(rig.album(&[Some(24_000), Some(96_000)])));
    let first = player.status().instance.expect("first");
    let mut sleep = player
        .order(Order::Sleep {
            after_ms: 1_000,
            instance: first,
        })
        .unwrap();
    drop(held);
    assert!(matches!(finish(&mut sleep), Some(Ok(Some(_)))));
    speaker.expect(0..24_000);
    speaker.expect(0..1);
    let second = player.status().instance.expect("second");
    assert_ne!(second, first);
    assert_eq!(player.status().track.as_deref(), Some("album/1"));
    // The one frame already heard is the start of the unfaded prefix.
    speaker.expect(1..23_040);
    let raw = drain_raw_until(&mut speaker, &player, State::Stopped, 960);
    assert_eq!(raw.len(), 960, "the fade was not exactly 960 frames");
    // Programme time is 47 040, but this file's samples restart at content 0.
    // The fade is therefore content 23 040..24 000. The right sample is only 2
    // before the envelope, so its tail rounds to zero.
    for (along, sample) in raw.iter().enumerate() {
        let index = 23_040 + along as u64;
        let left = faded_left(index, 23_040);
        let right = faded_right(index, 23_040);
        assert_eq!(sample.0, left, "left {index}");
        assert_eq!(sample.1, right, "right {index}");
        assert!(left > 0, "left {index} was quantized to silence");
    }
    assert_eq!(player.status().state, State::Stopped);
    assert_eq!(player.status().error, None);
    assert_eq!(speaker.silent, 0);
    rig.assert_no_children();
}

#[test]
fn pause_is_silent_and_resume_is_exact() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..5_000);
    player.pause().unwrap();
    let paused = player.status();
    assert_eq!(paused.state, State::Paused);
    let next = speaker.silence(5_000);
    assert_eq!(speaker.gaps, 0);
    assert_eq!(next / 48, paused.rendered_position_ms);
    assert_eq!(
        player.status().rendered_position_ms,
        paused.rendered_position_ms
    );
    player.resume().unwrap();
    assert_eq!(player.status().state, State::Playing);
    speaker.expect(next..next + 50_000);
    // The pause was the only silence.
    assert_eq!(speaker.gaps, 1);
    assert_eq!(rig.started("decoders").len(), 1);
}

#[test]
fn seeks_are_exact_and_leave_one_decoder() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(960_000)).unwrap();
    speaker.expect(0..1_000);
    let mut next = 1_000;
    for (seeks, target_ms) in [(1, 15_000), (2, 1_050)] {
        player.seek(target_ms).unwrap();
        let target = target_ms * 48;
        speaker.seek(next, target);
        next = target + 100_000;
        speaker.expect(target + 1..next);
        // What the old output still held went with it, and nothing took its place.
        assert_eq!(rig.started("outputs").len(), 1 + seeks);
        assert_eq!(speaker.silent, 0);
        assert_eq!(rig.alive("outputs"), 1);
        assert_eq!(rig.alive("decoders"), 1);
    }
    for step in 0..20 {
        player.seek(4_000 + step * 37).unwrap();
    }
    player.seek(12_345).unwrap();
    let target = 12_345 * 48;
    while speaker.content() != target {}
    let gaps = speaker.gaps;
    speaker.expect(target + 1..target + 100_000);
    assert_eq!(speaker.gaps, gaps);
    assert_eq!(rig.alive("decoders"), 1);
    assert_eq!(rig.alive("outputs"), 1);

    player.pause().unwrap();
    player.seek(2_000).unwrap();
    let status = player.status();
    assert_eq!(status.state, State::Paused);
    assert_eq!(status.rendered_position_ms, 2_000);
    // The new output gets silence, which keeps the device.
    speaker.silence(target + 100_000);
    let gaps = speaker.gaps;
    player.resume().unwrap();
    speaker.expect(96_000..100_000);
    assert_eq!(speaker.gaps, gaps + 1);

    player.seek(60_000).unwrap();
    speaker.until(&player, State::Stopped);
    rig.assert_no_children();
}

#[test]
fn a_volume_lasts_from_one_track_to_the_next() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    let volume = |percent: u8| {
        let percent = percent.try_into().unwrap();
        player.wait(Order::Volume(percent)).unwrap();
        assert_eq!(player.status().volume, percent);
    };
    volume(0);
    for _ in 0..2 {
        let before = speaker.received;
        player.play(rig.track(PARTIAL)).unwrap();
        assert_heard(&speaker.until(&player, State::Stopped), 0..0, "silent");
        // The track was played all the same.
        assert_eq!(speaker.received - before, PARTIAL as usize * 4);
        assert_eq!(player.status().volume.get(), 0);
    }
    volume(100);
    player.play(rig.track(PARTIAL)).unwrap();
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, 0..PARTIAL, "full");
}

#[test]
fn a_file_and_a_folder_repeat_without_a_gap() {
    const LENGTH: u64 = 60_000;
    let rig = Rig::new();
    let player = rig.player(STEADY);
    player.wait(Order::Repeat(Repeat::All)).unwrap();
    for folder in [false, true] {
        let mut speaker = Speaker::open(&rig);
        if folder {
            player.play_folder(rig.album(&[Some(LENGTH); 2])).unwrap();
        } else {
            player.play(rig.track(LENGTH)).unwrap();
        }
        let first = player.status().instance;
        for _ in 0..5 {
            speaker.expect(0..LENGTH);
        }
        assert_eq!(speaker.silent, 0);
        assert!(player.status().instance > first);
        // The one that plays, or is about to begin, is the last.
        player.wait(Order::Repeat(Repeat::Off)).unwrap();
        speaker.until(&player, State::Stopped);
        rig.assert_no_children();
        player.wait(Order::Repeat(Repeat::All)).unwrap();
    }
}

#[test]
fn one_track_repeats_and_next_still_moves_on() {
    const LENGTH: u64 = 480_000;
    let rig = Rig::new();
    let player = rig.player(STEADY);
    player.wait(Order::Repeat(Repeat::One)).unwrap();
    let mut speaker = Speaker::open(&rig);
    let album = rig.album(&[Some(1); 2]);
    for index in 0..2 {
        let path = rig.0.join("album").join(index.to_string());
        Rig::write_content(&path, index * LENGTH..(index + 1) * LENGTH);
    }
    player.play_folder(album).unwrap();
    speaker.expect(0..LENGTH);
    speaker.expect(0..1_000);
    assert_at(&player, 1, 2);
    player.next().unwrap();
    assert_at(&player, 2, 2);
    while speaker.content() != LENGTH {}
    speaker.expect(LENGTH + 1..2 * LENGTH);
    speaker.expect(LENGTH..LENGTH + 1_000);
    // From the last one to the first.
    player.next().unwrap();
    assert_at(&player, 1, 2);
    player.stop().unwrap();
    rig.assert_no_children();
}

/// They can be opened, but not decoded. By the time that this shows, the next one is open.
#[test]
fn a_repeated_folder_passes_damaged_tracks() {
    const LENGTH: u64 = 480_000;
    let rig = Rig::new();
    let player = rig.player(STEADY);
    for repeat in [Repeat::One, Repeat::All] {
        player.wait(Order::Repeat(repeat)).unwrap();
        for good in [1, 4] {
            let mut speaker = Speaker::open(&rig);
            let mut album = rig.album(&vec![Some(LENGTH); good + 1]);
            for index in 0..good {
                rig.spoil(&mut album, index, "late");
            }
            player.play_folder(album).unwrap();
            speaker.expect(0..1_000);
            assert_at(&player, good + 1, good + 1);
            assert_eq!(player.status().skipped, good);
            player.stop().unwrap();
            rig.assert_no_children();
        }
        let mut speaker = Speaker::open(&rig);
        let mut album = rig.album(&[Some(LENGTH); 3]);
        for index in 0..3 {
            rig.spoil(&mut album, index, "late");
        }
        player.play_folder(album).unwrap();
        assert_heard(&speaker.until(&player, State::Failed), 0..0, "damaged");
        assert_eq!(player.status().skipped, 3);
        rig.assert_no_children();
    }
}

/// Nothing in it can be played any more, so repeating it must end.
#[test]
fn a_repeated_folder_of_bad_tracks_fails() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    for repeat in [Repeat::All, Repeat::One] {
        player.wait(Order::Repeat(repeat)).unwrap();
        let mut speaker = Speaker::open(&rig);
        player.play_folder(rig.album(&[None, None, None])).unwrap();
        assert_heard(&speaker.until(&player, State::Failed), 0..0, "bad");
        assert_eq!(player.status().skipped, 3);
        rig.assert_no_children();
    }
}

#[test]
fn turning_shuffle_on_does_not_disturb_what_plays() {
    /// More than all buffers hold, so it still plays when the order changes.
    const FIRST: u64 = 480_000;
    const LENGTH: u64 = 5_000;
    const TRACKS: usize = 12;
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    let album = rig.album(&[Some(FIRST); TRACKS]);
    let begin = |index: usize| FIRST * index as u64;
    for index in 1..TRACKS {
        let path = rig.0.join("album").join(index.to_string());
        Rig::write_content(&path, begin(index)..begin(index) + LENGTH);
    }
    player.play_folder(album).unwrap();
    speaker.expect(0..1_000);
    player.wait(Order::Shuffle(true)).unwrap();
    assert!(player.status().modes.shuffle);
    speaker.expect(1_000..FIRST);
    let heard = speaker.until(&player, State::Stopped);
    let (tracks, rest) = heard.as_chunks::<{ LENGTH as usize }>();
    assert!(rest.is_empty());
    let mut begins = Vec::new();
    for track in tracks {
        assert_heard(track, track[0]..track[0] + LENGTH, "whole");
        begins.push(track[0]);
    }
    begins.sort_unstable();
    assert_eq!(begins, (1..TRACKS).map(begin).collect::<Vec<_>>());
    rig.assert_no_children();
}

#[test]
fn another_play_stops_the_old_sound_at_once() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..1_000);
    player.play(rig.track(480_000)).unwrap();
    speaker.seek(1_000, 0);
    speaker.expect(1..1_000);
    assert_eq!(rig.started("outputs").len(), 2);
    player.play_folder(rig.album(&[Some(480_000)])).unwrap();
    speaker.seek(1_000, 0);
    speaker.expect(1..100_000);
    // What the old outputs still held went with them, and nothing took its place.
    assert_eq!(speaker.silent, 0);
    assert_eq!(rig.started("outputs").len(), 3);
    assert_eq!((rig.alive("decoders"), rig.alive("outputs")), (1, 1));
}

/// Seeks that follow each other before anything is heard need one new output, not one
/// each, and only the last of them is heard.
#[test]
fn quick_seeks_start_one_output_and_only_the_last_is_heard() {
    let rig = Rig::new();
    // The decoder never has anything for this one position.
    let hangs = "[ \"$at\" = 1.000 ] && mode=hang\ncase $mode in\ncorrupt)";
    rig.install("ffmpeg", &FFMPEG.replace("case $mode in\ncorrupt)", hangs));
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..1_000);
    for _ in 0..5 {
        player.seek(1_000).unwrap();
    }
    player.seek(5_000).unwrap();
    speaker.seek(1_000, 240_000);
    speaker.expect(240_001..300_000);
    assert_eq!(speaker.silent, 0);
    assert_eq!(rig.started("outputs").len(), 2);
    assert_eq!((rig.alive("decoders"), rig.alive("outputs")), (1, 1));
}

#[test]
fn stop_and_drop_leave_no_child() {
    let rig = Rig::new();
    let player = rig.player(EAGER);
    for case in ["playing", "paused", "stalled"] {
        rig.mode(
            "decoder",
            if case == "stalled" { "stall" } else { "normal" },
        );
        let mut speaker = Speaker::open(&rig);
        player.play(rig.track(480_000)).unwrap();
        speaker.expect(0..PARTIAL);
        match case {
            "paused" => {
                player.pause().unwrap();
                speaker.silence(PARTIAL);
            }
            // Silence keeps flowing: the stall does not block the owner.
            "stalled" => assert_eq!(speaker.silence(PARTIAL), PARTIAL),
            _ => {}
        }
        assert_eq!((rig.alive("decoders"), rig.alive("outputs")), (1, 1));
        // From here nobody reads the output, so it is blocked as well.
        player.stop().unwrap();
        rig.assert_no_children();
        let status = player.status();
        assert_eq!(status.state, State::Stopped);
        assert_eq!(status.rendered_position_ms, 0);
    }
    rig.mode("decoder", "normal");
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..1);
    drop(player);
    rig.assert_no_children();
}

#[test]
fn repeated_resumes_do_not_postpone_a_stall_failure() {
    let rig = Rig::new();
    let player = rig.player(Timing {
        decoder_stall: Duration::from_secs(3),
        ..EAGER
    });
    rig.mode("decoder", "stall");
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..PARTIAL);
    let deadline = Instant::now() + HANG;
    let mut resumes = 0;
    while player.resume().is_ok() {
        resumes += 1;
        let state = describe(&player);
        assert!(Instant::now() < deadline, "postponed: {state}");
        // The stall is only noticed while the output takes silence. That comes
        // without end, so read a limited part of it each time.
        for _ in 0..16 {
            speaker.receive();
            speaker.start = speaker.bytes.len();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(resumes > 1);
    let status = player.status();
    assert_eq!(status.state, State::Failed);
    assert_eq!(status.error, Some(Error::DecoderFailed.category()));
    assert_eq!(status.clock_breaks, 0);
    rig.assert_no_children();
}

#[test]
fn a_stalled_decoder_fails_but_pausing_does_not_count() {
    let rig = Rig::new();
    // Also the time that the pause may take to come.
    let limit = Duration::from_secs(3);
    let player = rig.player(Timing {
        decoder_stall: limit,
        ..EAGER
    });
    rig.mode("decoder", "stall");
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    player.pause().unwrap();
    let paused = Instant::now();
    let mut last = None;
    while paused.elapsed() < limit + Duration::from_secs(1) {
        last = speaker.frame().or(last);
    }
    assert_eq!(player.status().state, State::Paused);
    // Before the command, or its answer could come late and shorten this.
    let resumed = Instant::now();
    player.resume().unwrap();
    let heard = speaker.until(&player, State::Failed);
    let first = last.map_or(0, |frame| frame + 1);
    assert_heard(&heard, first..PARTIAL, "stalled");
    assert!(resumed.elapsed() >= limit);
    let status = player.status();
    assert_eq!(status.error, Some(Error::DecoderFailed.category()));
    assert_eq!(status.rendered_position_ms, PARTIAL / 48);
    rig.assert_no_children();
    drop(speaker);
    assert_recovers(&rig, &player);
}

/// Silence would only make the first sound wait longer.
#[test]
fn the_first_thing_heard_is_the_music_unless_it_is_paused() {
    let rig = Rig::new();
    let stuck = Stuck::new(&rig);
    let opener = Arc::clone(&stuck.opener);
    let player = Player::start_with(rig.config("default"), opener, EAGER).unwrap();
    // Four seconds until the decoder has something.
    rig.mode("decoder", "late-start");
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    assert_eq!(speaker.frame(), Some(0));
    player.stop().unwrap();
    // Nor after a seek and another play that came before the first sound. This decoder
    // never has any.
    rig.mode("decoder", "normal");
    let mut speaker = Speaker::open(&rig);
    let hangs = rig.0.join("track.hang");
    fs::write(&hangs, "").unwrap();
    let hanging = Track {
        file: File::open(hangs).unwrap(),
        ..rig.track(1)
    };
    player.play(hanging).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    player.seek(1_000).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    player.play(rig.track(480_000)).unwrap();
    assert_eq!(speaker.frame(), Some(0));
    assert_eq!(rig.started("outputs").len(), 2);
    player.stop().unwrap();
    // Nor while the first file of a folder is being opened.
    for paused in [false, true] {
        let mut speaker = Speaker::open(&rig);
        let mut album = rig.album(&[Some(480_000)]);
        rig.spoil(&mut album, 0, "stuck");
        stuck.released.store(false, Ordering::Relaxed);
        player.play_folder(album).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        if paused {
            player.pause().unwrap();
            assert_eq!(speaker.frame(), None);
            player.resume().unwrap();
        }
        stuck.release();
        if !paused {
            assert_eq!(speaker.frame(), Some(0));
        }
        assert_eq!(speaker.content(), u64::from(!paused));
        player.stop().unwrap();
        rig.assert_no_children();
    }
}

/// It is noticed although nothing is sent to it.
#[test]
fn an_output_that_ends_before_the_first_sound_fails() {
    let rig = Rig::new();
    rig.install("aplay", "#!/bin/sh\nexit 1\n");
    rig.mode("decoder", "hang");
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    let heard = speaker.until(&player, State::Failed);
    assert_heard(&heard, 0..0, "gone");
    let expected = Some(Error::OutputFailed.category());
    assert_eq!(player.status().error, expected);
    rig.assert_no_children();
}

/// Starved for three seconds in all, but never for as long as the limit.
#[test]
fn a_slow_decoder_does_not_fail() {
    let rig = Rig::new();
    let player = rig.player(Timing {
        decoder_stall: Duration::from_secs(2),
        ..EAGER
    });
    rig.mode("decoder", "slow");
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    let heard = speaker.until(&player, State::Stopped);
    // The stub sends the same part twelve times.
    let sent = (0..12).flat_map(|_| 0..PARTIAL);
    assert_heard(&heard, sent, "slow");
    rig.assert_no_children();
}

#[test]
fn only_mp3_seeks_are_allowed_time_by_position() {
    const HOUR: u64 = 3_600_000;
    let limit = |format, position_ms| Timing::NORMAL.first_audio(format, position_ms).as_secs();
    for format in [Format::Flac, Format::Mp4, Format::Aac, Format::Wav] {
        assert_eq!(limit(format, 0), 15);
        assert_eq!(limit(format, 1), 30);
        assert_eq!(limit(format, 20 * HOUR), 30);
    }
    assert_eq!(limit(Format::Mp3, 0), 15);
    assert_eq!(limit(Format::Mp3, HOUR), 210);
    assert_eq!(limit(Format::Mp3, 20 * HOUR), 300);
}

/// The first audio comes after four seconds, twice the ordinary limit, so it
/// is heard only if the player really applied a longer one.
#[test]
fn the_first_audio_after_a_seek_gets_its_allowance() {
    const FAR: u64 = 1_200_000; // One more minute for MP3.
    let minute = Duration::from_secs(60);
    let rig = Rig::new();
    rig.mode("decoder", "late-start");
    for (format, position_ms, seek_allowance, state) in [
        (Format::Mp3, 0, minute, State::Failed),
        (Format::Mp3, FAR, Duration::ZERO, State::Stopped),
        (Format::Mp4, FAR, Duration::ZERO, State::Failed),
        (Format::Mp4, FAR, minute, State::Stopped),
    ] {
        let player = rig.player(Timing {
            decoder_stall: Duration::from_secs(2),
            seek_allowance,
            ..EAGER
        });
        let mut speaker = Speaker::open(&rig);
        let track = Track {
            format,
            ..rig.track(PARTIAL)
        };
        player.play(track).unwrap();
        player.seek(position_ms).unwrap();
        let heard = speaker.until(&player, state);
        if state == State::Failed {
            assert_heard(&heard, 0..0, "refused");
            assert_eq!(player.status().error, Some("decoder_failed"));
        } else {
            assert_heard(&heard, 0..PARTIAL, "allowed");
        }
        rig.assert_no_children();
    }
}

#[test]
fn a_blocked_output_fails_and_recovers() {
    let rig = Rig::new();
    let player = rig.player(Timing {
        // Also the time that the seek may take to come.
        output_stall: Duration::from_secs(3),
        ..STEADY
    });
    rig.mode("output", "blocked");
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    // Commands are still served meanwhile.
    player.seek(1_000).unwrap();
    let heard = speaker.until(&player, State::Failed);
    assert_heard(&heard, 0..0, "blocked");
    let status = player.status();
    assert_eq!(status.error, Some(Error::OutputFailed.category()));
    rig.assert_no_children();
    drop(speaker);
    assert_recovers(&rig, &player);
}

/// Like the ALSA `null` device. Only a lower bound on time is asserted.
#[test]
fn an_output_that_does_not_pace_is_not_fed_without_limit() {
    let rig = Rig::new();
    let player = rig.player(Timing { speed: 1, ..STEADY });
    rig.mode("output", "unpaced");
    let mut speaker = Speaker::open(&rig);
    let started = Instant::now();
    player.play(rig.track(96_000)).unwrap();
    speaker.until(&player, State::Stopped);
    // Two seconds of audio, of which one may be rendered in advance.
    assert!(started.elapsed() >= Duration::from_millis(950));
    rig.assert_no_children();
}

#[test]
fn raw_devices_are_refused() {
    let rig = Rig::empty();
    for device in ["hw", "hw:0,0", "hw:CARD=Synthetic"] {
        let refused = Player::start(rig.config(device), rig.opener()).err();
        assert_eq!(refused, Some(Error::UnsupportedDevice));
    }
    assert!(Player::start(rig.config("plughw:0,0"), rig.opener()).is_ok());
}

fn assert_recovers(rig: &Rig, player: &Player) {
    rig.mode("decoder", "normal");
    rig.mode("output", "normal");
    let mut speaker = Speaker::open(rig);
    player.play(rig.track(480_000)).unwrap();
    assert_eq!(player.status().error, None);
    speaker.expect(0..5_000);
    player.stop().unwrap();
    rig.assert_no_children();
}

#[test]
fn child_failures_are_reported_and_recovered() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    for (tool, mode, error) in [
        ("decoder", "corrupt", Error::DecoderFailed),
        ("decoder", "empty", Error::DecoderFailed),
        ("decoder", "crash", Error::DecoderFailed),
        ("output", "lost", Error::OutputFailed),
    ] {
        rig.mode(tool, mode);
        let mut speaker = Speaker::open(&rig);
        player.play(rig.track(960_000)).unwrap();
        let heard = speaker.until(&player, State::Failed);
        let expected = match mode {
            // The output is killed, perhaps before it passed everything on.
            "crash" => (heard.len() as u64).min(PARTIAL),
            "lost" => 8_192 / 4,
            _ => 0,
        };
        assert_heard(&heard, 0..expected, mode);
        let status = player.status();
        assert_eq!(status.error, Some(error.category()), "{mode}");
        if mode == "crash" {
            assert_eq!(status.rendered_position_ms, PARTIAL / 48);
        }
        rig.assert_no_children();
        assert_eq!(player.resume(), Err(Error::NotActive));
        drop(speaker);
        assert_recovers(&rig, &player);
    }
}

/// A file is only called damaged if its format is known to work with the limits.
#[test]
fn a_failure_names_the_limits_only_while_they_can_be_the_reason() {
    let limits = Limits::default();
    assert!(!limits.apply());
    limits.wanted.store(true, Ordering::SeqCst);
    assert!(limits.apply() && limits.may_be_why(Format::Flac));
    limits.hear(Format::Flac);
    assert!(!limits.may_be_why(Format::Flac) && limits.may_be_why(Format::Wav));
    limits.work.store(true, Ordering::SeqCst);
    assert!(!limits.may_be_why(Format::Wav));
}

#[test]
fn missing_tools_are_reported_and_recovered() {
    let rig = Rig::empty();
    let player = rig.player(STEADY);
    player.play(rig.track(1_000)).unwrap();
    let status = player.status();
    assert_eq!(status.state, State::Failed);
    assert_eq!(status.error, Some(Error::OutputUnavailable.category()));
    rig.install("aplay", APLAY);
    player.play(rig.track(1_000)).unwrap();
    let status = player.status();
    assert_eq!(status.state, State::Failed);
    assert_eq!(status.error, Some(Error::DecoderUnavailable.category()));
    rig.assert_no_children();
    rig.install("ffmpeg", FFMPEG);
    assert_recovers(&rig, &player);
}

#[test]
fn commands_without_a_track_are_refused() {
    let rig = Rig::empty();
    let player = rig.player(STEADY);
    assert_eq!(player.pause(), Err(Error::NotActive));
    assert_eq!(player.resume(), Err(Error::NotActive));
    assert_eq!(player.seek(0), Err(Error::NotActive));
    assert_eq!(player.seek(u64::MAX), Err(Error::InvalidPosition));
    assert_eq!(player.stop(), Ok(()));
    assert_eq!(player.status().state, State::Stopped);
}

/// Position in the queue, its length, and the track shown.
#[track_caller]
fn assert_at(player: &Player, position: usize, length: usize) {
    let status = player.status();
    let queue = status.queue.unwrap();
    assert_eq!((queue.position, queue.length), (position, length));
    assert_eq!(status.track, Some(format!("album/{}", position - 1)));
}

#[test]
fn a_folder_plays_every_frame_in_order_through_one_output() {
    // Part blocks, a track shorter than a block, and one beyond every buffer.
    const LENGTHS: [u64; 5] = [30_001, 1, 700, 200_003, 1_024];
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play_folder(rig.album(&LENGTHS.map(Some))).unwrap();
    assert_eq!(player.status().state, State::Playing);
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, LENGTHS.into_iter().flat_map(|end| 0..end), "folder");
    assert_eq!(speaker.silent, 0);
    assert_eq!(rig.started("outputs").len(), 1);
    assert_eq!(rig.started("decoders").len(), LENGTHS.len());
    let status = player.status();
    assert_eq!((status.track, status.queue), (None, None));
    assert_eq!((status.skipped, status.last_skipped), (0, None));
    rig.assert_no_children();
}

#[test]
fn next_and_previous_move_and_stop_at_the_ends() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play_folder(rig.album(&[Some(480_000); 3])).unwrap();
    speaker.expect(0..5_000);
    assert_at(&player, 1, 3);
    player.next().unwrap();
    assert_at(&player, 2, 3);
    speaker.seek(5_000, 0);
    speaker.expect(1..5_000);
    // Not yet three seconds in, whatever is buffered.
    player.previous().unwrap();
    assert_at(&player, 1, 3);
    speaker.seek(5_000, 0);
    speaker.expect(1..5_000);
    // There is nothing before the first track.
    player.previous().unwrap();
    assert_at(&player, 1, 3);
    speaker.seek(5_000, 0);
    speaker.expect(1..5_000);

    player.next().unwrap();
    speaker.seek(5_000, 0);
    speaker.expect(1..150_000);
    player.previous().unwrap();
    assert_at(&player, 2, 3);
    speaker.seek(150_000, 0);
    assert_eq!((rig.alive("decoders"), rig.alive("outputs")), (1, 1));

    player.next().unwrap();
    assert_at(&player, 3, 3);
    player.next().unwrap();
    let status = player.status();
    assert_eq!((status.state, status.track), (State::Stopped, None));
    assert_eq!(status.queue, None);
    rig.assert_no_children();
    assert_eq!(player.next(), Err(Error::NotActive));
    assert_eq!(player.previous(), Err(Error::NotActive));
}

#[test]
fn a_single_track_restarts_or_ends() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..5_000);
    player.previous().unwrap();
    speaker.seek(5_000, 0);
    assert_eq!(player.status().queue, None);
    player.next().unwrap();
    assert_eq!(player.status().state, State::Stopped);
    rig.assert_no_children();
}

#[test]
fn previous_uses_the_position_after_a_seek_while_paused() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play_folder(rig.album(&[Some(480_000); 2])).unwrap();
    speaker.expect(0..5_000);
    player.pause().unwrap();
    player.next().unwrap();
    // No audio from the second track can move the position between commands.
    player.seek(3_001).unwrap();
    player.previous().unwrap();
    assert_at(&player, 2, 2);
    assert_eq!(player.status().rendered_position_ms, 0);
    player.seek(4_000).unwrap();
    player.seek(3_000).unwrap();
    player.previous().unwrap();
    assert_at(&player, 1, 2);
    assert_eq!(player.status().state, State::Paused);
    assert_eq!(player.status().rendered_position_ms, 0);
}

#[test]
fn previous_counts_the_restored_position_before_the_first_frame() {
    let rig = Rig::new();
    rig.mode("decoder", "hang");
    let player = rig.player(STEADY);
    let _speaker = Speaker::open(&rig);
    let mut album = rig.album(&[Some(480_000); 2]);
    album.begin_at(Some((1, 4_000)));
    player.play_folder(album).unwrap();
    assert_at(&player, 2, 2);
    assert_eq!(player.status().rendered_position_ms, 4_000);
    player.previous().unwrap();
    assert_at(&player, 2, 2);
    assert_eq!(player.status().rendered_position_ms, 0);
}

#[test]
fn moving_while_paused_stays_paused_at_the_start() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play_folder(rig.album(&[Some(480_000); 3])).unwrap();
    speaker.expect(0..5_000);
    player.pause().unwrap();
    speaker.silence(5_000);
    for (forwards, position) in [(true, 2), (true, 3), (false, 2)] {
        if forwards {
            player.next().unwrap();
        } else {
            player.previous().unwrap();
        }
        assert_at(&player, position, 3);
        let status = player.status();
        assert_eq!(status.state, State::Paused);
        assert_eq!(status.rendered_position_ms, 0);
        // Nothing of any track is heard.
        assert_eq!(speaker.silence(0), 0);
        assert_at(&player, position, 3);
    }
    // The track is open but not begun. It still accepts a position.
    player.seek(2_000).unwrap();
    assert_eq!(player.status().rendered_position_ms, 2_000);
    player.resume().unwrap();
    speaker.expect(96_000..150_000);
    assert_at(&player, 2, 3);
}

#[test]
fn a_seek_near_the_end_still_moves_on() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    for (position_ms, rest) in [(9_900, 475_200..480_000), (60_000, 0..0)] {
        let mut speaker = Speaker::open(&rig);
        let album = rig.album(&[Some(480_000), Some(30_000)]);
        player.play_folder(album).unwrap();
        speaker.expect(0..1_000);
        player.seek(position_ms).unwrap();
        let heard = speaker.until(&player, State::Stopped);
        // What was already on its way when the seek came, then the rest.
        let expected: Vec<_> = rest.chain(0..30_000).collect();
        let before = heard.len() - expected.len();
        assert_heard(&heard[..before], 1_000..1_000 + before as u64, "before");
        assert_heard(&heard[before..], expected, "after");
        rig.assert_no_children();
    }
}

#[test]
fn stop_publishes_the_cleared_folder_once() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    let album = rig.album(&[None, Some(480_000)]);
    player.play_folder(album).unwrap();
    speaker.expect(0..5_000);
    player.pause().unwrap();
    let before = player.status();
    assert_eq!((before.state, before.skipped), (State::Paused, 1));
    assert!(before.queue.is_some() && before.last_skipped.is_some());

    let _changes = player.changes();
    let count = player.stopped_publications();
    player.stop().unwrap();
    assert_eq!(player.stopped_publications(), count + 1);
    let after = player.status();
    assert_eq!(after.state, State::Stopped);
    assert!(after.track.is_none() && after.queue.is_none());
    assert_eq!((after.skipped, after.last_skipped), (0, None));
    player.stop().unwrap();
    assert_eq!(player.stopped_publications(), count + 1);
    rig.assert_no_children();
}

#[test]
fn bad_tracks_are_skipped_and_reported() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    let album = rig.album(&[Some(0), Some(20_000), Some(0), None, Some(30_000), None]);
    player.play_folder(album).unwrap();
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, (0..20_000).chain(0..30_000), "skipping");
    assert_eq!(speaker.silent, 0);
    let status = player.status();
    assert_eq!((status.error, status.skipped), (None, 4));
    let last = Some(("album/5".to_owned(), "not_found"));
    assert_eq!(status.last_skipped, last);
    rig.assert_no_children();
    player.stop().unwrap();
    assert_eq!(player.status().skipped, 0);

    // Going back passes a bad track as well.
    let mut speaker = Speaker::open(&rig);
    let album = rig.album(&[Some(480_000), Some(0), Some(480_000)]);
    player.play_folder(album).unwrap();
    speaker.expect(0..5_000);
    player.next().unwrap();
    speaker.seek(5_000, 0);
    speaker.expect(1..5_000);
    assert_at(&player, 3, 3);
    player.previous().unwrap();
    speaker.seek(5_000, 0);
    assert_at(&player, 1, 3);
}

#[test]
fn a_search_backwards_turns_round_at_the_start() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    let album = rig.album(&[Some(0), None, Some(0), Some(480_000)]);
    player.play_folder(album).unwrap();
    speaker.expect(0..5_000);
    assert_at(&player, 4, 4);
    assert_eq!(rig.started("decoders").len(), 3);
    player.previous().unwrap();
    speaker.seek(5_000, 0);
    speaker.expect(1..5_000);
    assert_at(&player, 4, 4);
    // The third file, the first, then onwards: the third again and the last.
    // The missing one is tried both ways, but never has a decoder.
    assert_eq!(rig.started("decoders").len(), 3 + 4);
    let status = player.status();
    assert_eq!((status.state, status.skipped), (State::Playing, 3));
    let last = Some(("album/2".to_owned(), "decoder_failed"));
    assert_eq!(status.last_skipped, last);
}

/// The output has everything, but does not finish by itself.
#[test]
fn moves_still_work_while_the_last_audio_drains() {
    let folder = || (0..1_000).chain(0..17_000);
    let rig = Rig::new();
    let player = rig.player(STEADY);
    for forwards in [true, false] {
        let _ = fs::remove_file(rig.0.join("decoders"));
        rig.mode("output", "linger");
        let mut speaker = Speaker::open(&rig);
        let album = rig.album(&[Some(1_000), Some(17_000)]);
        player.play_folder(album).unwrap();
        let deadline = Instant::now() + HANG;
        let mut heard = Vec::new();
        // The last decoder is reaped in the same step that starts the drain.
        while heard.len() < folder().count()
            || rig.started("decoders").len() < 2
            || rig.alive("decoders") > 0
        {
            assert!(
                Instant::now() < deadline,
                "not draining: {}, decoders {} of {} alive, outputs {} of {}, {} bytes received",
                describe(&player),
                rig.alive("decoders"),
                rig.started("decoders").len(),
                rig.alive("outputs"),
                rig.started("outputs").len(),
                speaker.received
            );
            while speaker.receive() {
                while let Some(frame) = speaker.buffered() {
                    heard.extend(frame);
                }
            }
            speaker.wait(5);
        }
        assert_heard(&heard, folder(), "drained");
        assert_eq!(player.status().state, State::Playing);
        assert_at(&player, 2, 2);
        assert_eq!(rig.alive("outputs"), 1);
        if forwards {
            player.next().unwrap();
            let status = player.status();
            assert_eq!((status.state, status.track), (State::Stopped, None));
            assert_eq!(status.queue, None);
        } else {
            rig.mode("output", "normal");
            player.previous().unwrap();
            assert_eq!(player.status().state, State::Playing);
            let heard = speaker.until(&player, State::Stopped);
            assert_heard(&heard, folder(), "again");
        }
        rig.assert_no_children();
    }
}

/// The first decoder ends after the owner last looked for something to open.
/// If it then went to sleep, only a limit far beyond `HANG` would wake it.
#[test]
fn an_end_noticed_late_still_opens_the_next_file() {
    const FAR: Duration = Duration::from_secs(600);
    let rig = Rig::new();
    let player = rig.player(Timing {
        grace: FAR,
        output_stall: FAR,
        late_look: true,
        ..STEADY
    });
    // With nothing left to play, it waits for the next file.
    let mut speaker = Speaker::open(&rig);
    let lengths = [1_000, 1, 1_024, 700];
    player.play_folder(rig.album(&lengths.map(Some))).unwrap();
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, lengths.into_iter().flat_map(|end| 0..end), "late");
    assert_eq!(speaker.silent, 0);
    rig.assert_no_children();
    drop(speaker);

    // With more left than the output takes, it waits for the output.
    let _ = fs::remove_file(rig.0.join("decoders"));
    rig.mode("output", "blocked");
    let _speaker = Speaker::open(&rig);
    player
        .play_folder(rig.album(&[Some(6_000), Some(1_000)]))
        .unwrap();
    let deadline = Instant::now() + HANG;
    while rig.started("decoders").len() < 2 {
        let state = describe(&player);
        assert!(Instant::now() < deadline, "not opened: {state}");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_at(&player, 1, 2);
    player.stop().unwrap();
    rig.assert_no_children();
}

#[test]
fn a_folder_of_bad_tracks_fails_after_trying_each_once() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    for (lengths, decoders, error) in [
        (&[Some(0), None, Some(0)][..], 2, "decoder_failed"),
        (&[None, Some(0), None][..], 1, "not_found"),
        // The last file is refused before the one ahead of it has failed.
        (&[None, Some(1), None][..], 1, "not_found"),
    ] {
        let _ = fs::remove_file(rig.0.join("decoders"));
        let mut speaker = Speaker::open(&rig);
        let mut album = rig.album(lengths);
        if lengths[1] == Some(1) {
            rig.spoil(&mut album, 1, "late");
        }
        player.play_folder(album).unwrap();
        let heard = speaker.until(&player, State::Failed);
        assert_heard(&heard, 0..0, "all bad");
        let status = player.status();
        assert_eq!((status.error, status.skipped), (Some(error), 3));
        assert_eq!(status.last_skipped, Some(("album/2".to_owned(), error)));
        assert_at(&player, 3, 3);
        assert_eq!(rig.started("decoders").len(), decoders);
        rig.assert_no_children();
        assert_eq!(player.next(), Err(Error::NotActive));
        drop(speaker);
        assert_recovers(&rig, &player);
    }
}

#[test]
fn a_lost_output_or_missing_tool_ends_the_queue() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    // Lost after 2,048 frames, with room for 4,096 more in its pipe.
    rig.mode("output", "lost");
    let mut speaker = Speaker::open(&rig);
    player.play_folder(rig.album(&[Some(1_000); 20])).unwrap();
    speaker.until(&player, State::Failed);
    let status = player.status();
    assert_eq!(status.error, Some(Error::OutputFailed.category()));
    assert_eq!(status.skipped, 0);
    assert!((2..20).contains(&status.queue.unwrap().position));
    rig.assert_no_children();
    drop(speaker);

    rig.mode("output", "normal");
    fs::remove_file(rig.0.join("ffmpeg")).unwrap();
    let mut speaker = Speaker::open(&rig);
    player.play_folder(rig.album(&[Some(1_000); 20])).unwrap();
    speaker.until(&player, State::Failed);
    let status = player.status();
    assert_eq!(status.error, Some(Error::DecoderUnavailable.category()));
    assert_eq!(status.skipped, 0);
    assert_at(&player, 1, 20);
    rig.assert_no_children();
    drop(speaker);
    rig.install("ffmpeg", FFMPEG);
    assert_recovers(&rig, &player);
}

/// Long enough that a slow machine does not look like a stall.
const STALLING: Timing = Timing {
    decoder_stall: Duration::from_secs(3),
    ..EAGER
};

#[test]
fn a_stalled_track_is_skipped_if_audio_follows() {
    let rig = Rig::new();
    let player = rig.player(STALLING);
    let mut speaker = Speaker::open(&rig);
    let mut album = rig.album(&[Some(1), Some(5_000), Some(1), Some(6_000), Some(7_000)]);
    rig.spoil(&mut album, 0, "hang");
    rig.spoil(&mut album, 2, "hang");
    player.play_folder(album).unwrap();
    let heard = speaker.until(&player, State::Stopped);
    let expected = (0..5_000).chain(0..6_000).chain(0..7_000);
    assert_heard(&heard, expected, "single stalls");
    let status = player.status();
    assert_eq!((status.error, status.skipped), (None, 2));
    let last = Some(("album/2.hang".to_owned(), "decoder_failed"));
    assert_eq!(status.last_skipped, last);
    rig.assert_no_children();
}

#[test]
fn a_second_stall_without_audio_between_ends_the_queue() {
    let rig = Rig::new();
    let player = rig.player(STALLING);
    // A file that fails in another way between them is no audio either.
    for (second, position) in [(1, 2), (2, 3)] {
        let _ = fs::remove_file(rig.0.join("decoders"));
        let mut speaker = Speaker::open(&rig);
        let mut album = rig.album(&[Some(0); 5]);
        rig.spoil(&mut album, 0, "hang");
        rig.spoil(&mut album, second, "hang");
        player.play_folder(album).unwrap();
        let heard = speaker.until(&player, State::Failed);
        assert_heard(&heard, 0..0, "stalls");
        let status = player.status();
        assert_eq!(status.error, Some("decoder_failed"));
        assert_eq!(status.queue.unwrap().position, position);
        // The queue ended at the second one rather than skipping it.
        assert_eq!(status.skipped, position - 1);
        assert_eq!(rig.started("decoders").len(), position);
        rig.assert_no_children();
    }
    assert_recovers(&rig, &player);
}

#[test]
fn a_stall_after_audio_ends_the_queue_where_it_was() {
    let rig = Rig::new();
    let player = rig.player(STALLING);
    let mut speaker = Speaker::open(&rig);
    let mut album = rig.album(&[Some(5_000), Some(480_000), Some(5_000)]);
    rig.spoil(&mut album, 1, "part");
    player.play_folder(album).unwrap();
    let heard = speaker.until(&player, State::Failed);
    assert_heard(&heard, (0..5_000).chain(0..PARTIAL), "part");
    let status = player.status();
    assert_eq!(status.error, Some("decoder_failed"));
    assert_eq!(status.track.as_deref(), Some("album/1.part"));
    assert_eq!(status.queue.unwrap().position, 2);
    assert_eq!(status.rendered_position_ms, PARTIAL / 48);
    assert_eq!((status.skipped, status.last_skipped), (0, None));
    rig.assert_no_children();
    drop(speaker);

    // A seek does not make a track that was heard look like a bad file.
    let mut speaker = Speaker::open(&rig);
    player.play_folder(rig.album(&[Some(480_000); 2])).unwrap();
    speaker.expect(0..5_000);
    rig.mode("decoder", "hang");
    player.seek(8_000).unwrap();
    speaker.until(&player, State::Failed);
    let status = player.status();
    assert_eq!((status.error, status.skipped), (Some("decoder_failed"), 0));
    assert_eq!(status.rendered_position_ms, 8_000);
    assert_at(&player, 1, 2);
    drop(speaker);
    assert_recovers(&rig, &player);
}

/// Storage that does not answer for files named `*.stuck` until this is
/// dropped, so that no thread outlives a failed test.
struct Stuck {
    released: Arc<AtomicBool>,
    entered: Arc<AtomicU32>,
    opener: Opener,
}

impl Stuck {
    fn new(rig: &Rig) -> Self {
        let released = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicU32::new(0));
        let (open, gate, count) = (rig.opener(), Arc::clone(&released), Arc::clone(&entered));
        let opener: Opener = Arc::new(move |path: &str| {
            if path.ends_with(".stuck") {
                count.fetch_add(1, Ordering::Relaxed);
                while !gate.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            open(path)
        });
        Self {
            released,
            entered,
            opener,
        }
    }

    fn wait(what: &str, ready: impl Fn() -> bool) {
        let deadline = Instant::now() + HANG;
        while !ready() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lets every thread finish. Each holds the opener until it has answered;
    /// what remains is held here and by the player.
    fn release(&self) {
        self.released.store(true, Ordering::Relaxed);
        Self::wait("openers still busy", || {
            Arc::strong_count(&self.opener) == 2
        });
    }
}

impl Drop for Stuck {
    fn drop(&mut self) {
        self.released.store(true, Ordering::Relaxed);
    }
}

/// Two rounds: the first is answered before the player looks for tracks, the
/// second only after it has done so.
fn assert_idle(rig: &Rig, player: &Player) {
    for _ in 0..2 {
        assert_eq!(player.next(), Err(Error::NotActive));
    }
    rig.assert_no_children();
}

#[test]
fn storage_that_hangs_between_tracks_ends_the_queue() {
    let rig = Rig::new();
    let stuck = Stuck::new(&rig);
    let opener = Arc::clone(&stuck.opener);
    let player = Player::start_with(rig.config("default"), opener, STALLING).unwrap();
    let mut speaker = Speaker::open(&rig);
    let mut album = rig.album(&[Some(5_000); 3]);
    rig.spoil(&mut album, 1, "stuck");
    player.play_folder(album).unwrap();
    let heard = speaker.until(&player, State::Failed);
    assert_heard(&heard, 0..5_000, "before the hang");
    assert_eq!(player.status().error, Some("library_io"));
    rig.assert_no_children();
    drop(speaker);
    assert_recovers(&rig, &player);
    // The late answer is a file that would play, but nobody wants it now.
    stuck.release();
    assert_idle(&rig, &player);
    assert_eq!(player.status().state, State::Stopped);
    assert_recovers(&rig, &player);
}

#[test]
fn a_few_stuck_opens_do_not_block_other_folders() {
    let rig = Rig::new();
    let stuck = Stuck::new(&rig);
    let opener = Arc::clone(&stuck.opener);
    let player = Player::start_with(rig.config("default"), opener, STALLING).unwrap();
    let hang = || {
        let folder = Folder {
            path: "album".into(),
            names: vec!["0.stuck".into()],
            truncated: false,
            start: (0, 0),
            in_use: None,
        };
        player.play_folder(folder).unwrap();
    };
    for count in 1..=4 {
        hang();
        Stuck::wait("not opened", || {
            stuck.entered.load(Ordering::Relaxed) == count
        });
        player.stop().unwrap();
        if count < 4 {
            let mut speaker = Speaker::open(&rig);
            player.play_folder(rig.album(&[Some(5_000)])).unwrap();
            let heard = speaker.until(&player, State::Stopped);
            assert_heard(&heard, 0..5_000, "healthy");
        }
    }
    // No fifth thread: the folder waits, then fails. Files still play.
    let mut speaker = Speaker::open(&rig);
    hang();
    speaker.until(&player, State::Failed);
    assert_eq!(player.status().error, Some("library_io"));
    assert_eq!(stuck.entered.load(Ordering::Relaxed), 4);
    drop(speaker);
    assert_recovers(&rig, &player);
    stuck.release();
    assert_idle(&rig, &player);
    let mut speaker = Speaker::open(&rig);
    player.play_folder(rig.album(&[Some(5_000)])).unwrap();
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, 0..5_000, "released");
}

#[test]
fn a_position_for_a_file_that_does_not_open_is_not_kept() {
    let rig = Rig::new();
    let stuck = Stuck::new(&rig);
    let opener = Arc::clone(&stuck.opener);
    let player = Player::start_with(rig.config("default"), opener, STEADY).unwrap();
    let mut speaker = Speaker::open(&rig);
    let mut album = rig.album(&[None, Some(5_000)]);
    album.names[0] = "0.stuck".into();
    player.play_folder(album).unwrap();
    Stuck::wait("not opened", || stuck.entered.load(Ordering::Relaxed) == 1);
    player.seek(50).unwrap();
    assert_eq!(player.status().rendered_position_ms, 50);
    stuck.release();
    // The next file starts at its beginning.
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, 0..5_000, "next file");
    let status = player.status();
    let last = Some(("album/0.stuck".to_owned(), "not_found"));
    assert_eq!((status.skipped, status.last_skipped), (1, last));
}

#[test]
fn a_folder_begins_at_another_file_and_position() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let begin = |lengths: &[Option<u64>], start, fails| {
        let mut speaker = Speaker::open(&rig);
        let mut album = rig.album(lengths);
        if fails {
            rig.spoil(&mut album, 1, "late");
        }
        album.begin_at(Some(start));
        player.play_folder(album).unwrap();
        speaker.until(&player, State::Stopped)
    };
    // At 50 ms, and the files after it from their start.
    let heard = begin(&[Some(9_000), Some(5_000), Some(700)], (1, 50), false);
    assert_heard(&heard, (2_400..5_000).chain(0..700), "a later file");
    assert_eq!(player.status().skipped, 0);
    // A file that is missing or does not decode hands on no position.
    for (file, fails) in [(None, false), (Some(5_000), true)] {
        let heard = begin(&[Some(9_000), file, Some(700)], (1, 50), fails);
        assert_heard(&heard, 0..700, "after a bad file");
        assert_eq!(player.status().skipped, 1);
    }
    // Behind the end of the file.
    let heard = begin(&[Some(5_000), Some(700)], (0, 1_000), false);
    assert_heard(&heard, 0..700, "behind the end");
    // There is no such file.
    let heard = begin(&[Some(5_000)], (1, 50), false);
    assert_heard(&heard, 0..5_000, "no such file");
}

#[test]
fn previous_goes_to_the_files_before_the_start() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let _speaker = Speaker::open(&rig);
    let mut album = rig.album(&[Some(480_000); 3]);
    album.begin_at(Some((1, 0)));
    player.play_folder(album).unwrap();
    assert_at(&player, 2, 3);
    player.previous().unwrap();
    assert_at(&player, 1, 3);
}

#[test]
fn many_slow_refusals_do_not_end_the_queue() {
    let rig = Rig::new();
    let open = rig.opener();
    let opener: Opener = Arc::new(move |path: &str| {
        let answer = open(path);
        if answer.is_err() {
            std::thread::sleep(Duration::from_secs(1));
        }
        answer
    });
    let player = Player::start_with(rig.config("default"), opener, STALLING).unwrap();
    let mut speaker = Speaker::open(&rig);
    let album = rig.album(&[None, None, None, None, None, Some(5_000)]);
    player.play_folder(album).unwrap();
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, 0..5_000, "slow refusals");
    let status = player.status();
    assert_eq!((status.error, status.skipped), (None, 5));
}

#[test]
fn rapid_moves_leave_one_track_playing() {
    const LENGTH: u64 = 480_000;
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    let album = rig.album(&[Some(1); 4]);
    // Every file has frames of its own.
    for index in 0..4 {
        let path = rig.0.join("album").join(index.to_string());
        Rig::write_content(&path, index * LENGTH..(index + 1) * LENGTH);
    }
    player.play_folder(album).unwrap();
    for _ in 0..6 {
        player.next().unwrap();
        player.next().unwrap();
        for _ in 0..3 {
            player.previous().unwrap();
        }
    }
    player.next().unwrap();
    player.next().unwrap();
    assert_at(&player, 3, 4);
    // Earlier starts may be heard; only the third file goes on beyond what the
    // buffers hold.
    let mut next = 0;
    while next != 2 * LENGTH + BEYOND_BUFFERS as u64 {
        let frame = speaker.content();
        let start = frame.is_multiple_of(LENGTH);
        assert!(frame == next || start, "{frame} after {next}");
        next = frame + 1;
    }
    assert_at(&player, 3, 4);
    assert_eq!((rig.alive("decoders"), rig.alive("outputs")), (1, 1));
    player.stop().unwrap();
    assert_eq!(player.status().queue, None);
    rig.assert_no_children();
    assert_eq!(player.next(), Err(Error::NotActive));
}

#[test]
fn every_playback_has_its_own_instance() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    assert_eq!(player.status().instance, None);
    let mut last = 0;
    // Later playbacks have higher numbers, so none is ever used again.
    let mut assert_new = |expected: bool| {
        let now = player.status().instance.unwrap();
        assert_eq!(now > last, expected, "{last} then {now}");
        last = now;
    };
    player.play_folder(rig.album(&[Some(480_000); 3])).unwrap();
    assert_new(true);
    speaker.expect(0..5_000);
    player.pause().unwrap();
    player.seek(1_000).unwrap();
    player.resume().unwrap();
    assert_new(false);
    player.next().unwrap();
    assert_new(true);
    player.previous().unwrap();
    assert_new(true);
    // Back to the start of the same first file.
    player.previous().unwrap();
    assert_new(true);
    // It does not count again once it is open. This is more than any earlier
    // output could have held.
    while speaker.content() < 300_000 {}
    assert_new(false);

    let track = rig.track(480_000);
    let again = Track {
        file: track.file.try_clone().unwrap(),
        format: track.format,
        label: track.label.clone(),
        origin: None,
    };
    player.play(track).unwrap();
    assert_new(true);
    player.play(again).unwrap();
    assert_new(true);
    player.previous().unwrap();
    assert_new(true);
    player.stop().unwrap();
    assert_eq!(player.status().instance, None);
    // More than fits without a reader, so that it is not over at once.
    player.play(rig.track(480_000)).unwrap();
    assert_new(true);
}

#[test]
fn moving_on_begins_another_instance() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut before = 0;
    for (second, heard, number) in [
        (Some(5_000), 2, 3),
        // Refused while the first file still plays, so it is never shown.
        (None, 1, 2),
        // Its decoder fails, so by then it was the current file.
        (Some(0), 1, 3),
    ] {
        let mut speaker = Speaker::open(&rig);
        let album = rig.album(&[Some(5_000), second, Some(480_000)]);
        player.play_folder(album).unwrap();
        for _ in 0..heard {
            speaker.expect(0..5_000);
        }
        speaker.expect(0..5_000);
        assert_at(&player, 3, 3);
        assert_eq!(player.status().instance, Some(before + number));
        speaker.expect(5_000..100_000);
        assert_eq!(player.status().instance, Some(before + number));
        player.stop().unwrap();
        before += number;
    }
    // Each is shown while it is opened, and failing begins nothing.
    let mut speaker = Speaker::open(&rig);
    player.play_folder(rig.album(&[None, None])).unwrap();
    speaker.until(&player, State::Failed);
    assert_at(&player, 2, 2);
    assert_eq!(player.status().instance, Some(before + 2));
}

/// The file before it could not be opened, and this one is still being opened.
#[test]
fn a_stale_seek_does_not_move_a_file_being_opened() {
    let rig = Rig::new();
    let stuck = Stuck::new(&rig);
    let opener = Arc::clone(&stuck.opener);
    let player = Player::start_with(rig.config("default"), opener, STEADY).unwrap();
    let mut speaker = Speaker::open(&rig);
    let mut album = rig.album(&[None, Some(480_000)]);
    rig.spoil(&mut album, 1, "stuck");
    player.play_folder(album).unwrap();
    Stuck::wait("not opened", || stuck.entered.load(Ordering::Relaxed) == 1);
    let status = player.status();
    assert_eq!(status.track.as_deref(), Some("album/1.stuck"));
    assert_eq!((status.instance, status.skipped), (Some(2), 1));
    assert_eq!(player.seek_instance(900, 1), Err(Error::TrackChanged));
    let status = player.status();
    assert_eq!((status.rendered_position_ms, status.seeks), (0, 0));
    assert_eq!(player.seek_instance(50, 2), Ok(()));
    let status = player.status();
    assert_eq!((status.rendered_position_ms, status.seeks), (50, 1));
    stuck.release();
    speaker.expect(2_400..100_000);
    let status = player.status();
    assert_eq!((status.instance, status.seeks), (Some(2), 1));
}

/// Whichever comes first, a seek meant for one file never moves the next.
#[test]
fn a_stale_seek_never_reaches_the_next_file() {
    const SECOND: u64 = 1_000_000;
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let album = || {
        let album = rig.album(&[Some(5_000), Some(1)]);
        Rig::write_content(&rig.0.join("album/1"), SECOND..SECOND + 480_000);
        album
    };
    let mut speaker = Speaker::open(&rig);
    player.play_folder(album()).unwrap();
    // Numbers are counted here, not read: the second file may have begun.
    let mut first = 1;
    let unknown = player.seek_instance(0, first + 100);
    assert_eq!(unknown, Err(Error::TrackChanged));
    let too_far = player.seek_instance(u64::MAX, first);
    assert_eq!(too_far, Err(Error::InvalidPosition));
    speaker.expect(0..5_000);
    speaker.expect(SECOND..SECOND + 5_000);
    assert_eq!(player.seek_instance(50, first), Err(Error::TrackChanged));
    speaker.expect(SECOND + 5_000..SECOND + 100_000);
    let second = first + 1;
    assert_eq!(player.seek_instance(1_000, second), Ok(()));
    // Backwards, so this is only heard because of the seek.
    while speaker.content() != SECOND + 48_000 {}
    assert_eq!(player.status().instance, Some(second));
    player.stop().unwrap();
    assert_eq!(player.seek_instance(0, second), Err(Error::NotActive));
    drop(speaker);

    for round in 0..10 {
        let mut speaker = Speaker::open(&rig);
        player.play_folder(album()).unwrap();
        first += 2;
        let mut heard = Vec::new();
        // An accepted seek starts the first file again, so each one comes a
        // little later than the last, until one is too late.
        let mut pause = Duration::from_micros(round * 100);
        let refused = loop {
            std::thread::sleep(pause);
            pause += Duration::from_micros(500);
            // Not beyond the beginning of the second file: with all of it read,
            // the folder could be over before the seek or the look at `status`.
            while heard.last().is_none_or(|frame| *frame < SECOND) && speaker.receive() {
                while let Some(frame) = speaker.buffered() {
                    heard.extend(frame);
                }
            }
            if let Err(error) = player.seek_instance(50, first) {
                break error;
            }
        };
        assert_eq!(refused, Error::TrackChanged);
        assert_eq!(player.status().instance, Some(first + 1));
        while heard.last().is_none_or(|frame| *frame < SECOND + 50_000) {
            heard.push(speaker.content());
        }
        let begins = heard.iter().position(|frame| *frame >= SECOND).unwrap();
        let end = SECOND + (heard.len() - begins) as u64;
        assert_heard(&heard[begins..], SECOND..end, "second file");
        player.stop().unwrap();
        rig.assert_no_children();
    }
}

#[test]
fn a_watcher_is_woken_for_changes_but_not_for_the_position() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    let mut changes = player.changes();
    assert!(!woken(&mut changes));
    player.play_folder(rig.album(&[Some(480_000); 3])).unwrap();
    assert!(woken(&mut changes));
    speaker.expect(0..5_000);
    woken(&mut changes);
    let before = player.status().rendered_position_ms;
    speaker.expect(5_000..100_000);
    assert!(player.status().rendered_position_ms > before);
    assert!(!woken(&mut changes));
    // A seek is no movement by itself. Two of them may be noticed as one, but
    // both are counted.
    assert_eq!(player.status().seeks, 0);
    player.seek(3_000).unwrap();
    assert!(woken(&mut changes));
    assert!(!woken(&mut changes));
    let instance = player.status().instance.unwrap();
    player.seek_instance(1_000, instance).unwrap();
    player.seek(1_000).unwrap();
    assert!(woken(&mut changes));
    assert!(!woken(&mut changes));
    assert_eq!(player.status().seeks, 3);
    let stale = player.seek_instance(0, instance + 100);
    assert_eq!(stale, Err(Error::TrackChanged));
    assert_eq!(player.seek(u64::MAX), Err(Error::InvalidPosition));
    assert!(!woken(&mut changes));
    // Pausing twice changes nothing the second time.
    player.pause().unwrap();
    assert!(woken(&mut changes));
    player.pause().unwrap();
    assert!(!woken(&mut changes));
    player.resume().unwrap();
    assert!(woken(&mut changes));
    // Changes after the status was read but before the wait, in a burst.
    assert_at(&player, 1, 3);
    player.next().unwrap();
    player.next().unwrap();
    assert!(woken(&mut changes));
    assert_at(&player, 3, 3);
    player.stop().unwrap();
    assert!(woken(&mut changes));
    player.stop().unwrap();
    assert_eq!(player.seek(0), Err(Error::NotActive));
    assert!(!woken(&mut changes));
    rig.assert_no_children();
    // The count goes on, so that no seek is mistaken for an earlier one.
    assert_eq!(player.status().seeks, 3);
    player.play(rig.track(1_000)).unwrap();
    assert_eq!(player.status().seeks, 3);
}

#[test]
fn a_late_answer_still_arrives_and_nothing_else_waits_for_it() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..5_000);
    let held = player.hold();
    let mut pause = player.order(Order::Pause).unwrap();
    // Nobody waits for this one, but it runs all the same.
    drop(player.order(seek_to(2_000)).unwrap());
    // Given up on once, as after a time limit, and then waited for again.
    assert_eq!(finish_within(&mut pause, Duration::from_millis(50)), None);
    // The status can be read and commands handed over meanwhile.
    assert_eq!(player.status().state, State::Playing);
    let mut seek = player.order(seek_to(3_000)).unwrap();
    drop(held);
    assert_eq!(finish(&mut seek), Some(Ok(None)));
    let status = player.status();
    assert_eq!((status.state, status.seeks), (State::Paused, 2));
    assert_eq!(status.rendered_position_ms, 3_000);
    // The answer to the earlier one was not lost.
    assert_eq!(finish(&mut pause), Some(Ok(None)));
    player.stop().unwrap();
    rig.assert_no_children();
}

#[test]
fn a_refused_command_never_runs() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..5_000);
    let held = player.hold();
    let mut last = None;
    for _ in 0..4 {
        last = Some(player.order(seek_to(2_000)).unwrap());
    }
    assert_eq!(player.order(seek_to(9_000)).err(), Some(Refusal::Full));
    assert_eq!(player.order(Order::Pause).err(), Some(Refusal::Full));
    drop(held);
    assert_eq!(finish(&mut last.unwrap()), Some(Ok(None)));
    let status = player.status();
    assert_eq!((status.state, status.seeks), (State::Playing, 4));
    // With the queue full again, two stops are still taken, and run once.
    let held = player.hold();
    for _ in 0..4 {
        player.order(Order::Pause).unwrap();
    }
    let mut stops = [Order::Stop, Order::Stop].map(|stop| player.order(stop).unwrap());
    drop(held);
    for stop in &mut stops {
        assert_eq!(finish(stop), Some(Ok(None)));
    }
    assert_eq!(player.status().state, State::Stopped);
    rig.assert_no_children();
}

/// The owner thread ends in three ways, and no wait outlives it.
#[test]
fn the_end_of_the_owner_ends_every_wait() {
    for way in ["panic", "broken lock", "drop"] {
        let rig = Rig::new();
        let player = rig.player(STEADY);
        let mut speaker = Speaker::open(&rig);
        player.play(rig.track(480_000)).unwrap();
        speaker.expect(0..5_000);
        let held = player.hold();
        if way == "panic" {
            player.order(Order::Panic).unwrap();
        }
        let mut waiting = [Order::Pause, Order::Stop].map(|order| player.order(order).unwrap());
        if way == "drop" {
            let ending = std::thread::spawn(move || drop(player));
            // Even before the owner is free again.
            for completion in &mut waiting {
                assert_eq!(finish(completion), None);
            }
            drop(held);
            ending.join().unwrap();
        } else {
            if way == "broken lock" {
                player.poison_handover();
                let refused = player.order(Order::Pause).err();
                assert_eq!(refused, Some(Refusal::Unavailable));
            }
            drop(held);
            for completion in &mut waiting {
                assert_eq!(finish(completion), None, "{way}");
            }
            let status = player.status();
            assert_eq!(status.state, State::Failed, "{way}");
            assert_eq!(status.error, Some("internal"), "{way}");
            let refused = player.order(Order::Stop).err();
            assert_eq!(refused, Some(Refusal::Unavailable), "{way}");
        }
        rig.assert_no_children();
    }
}

/// Noticed as one, they leave everything as it was except for the count.
#[test]
fn each_real_pause_and_resume_is_counted() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let mut speaker = Speaker::open(&rig);
    let mut changes = player.changes();
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..5_000);
    assert!(woken(&mut changes));
    player.resume().unwrap();
    assert!(!woken(&mut changes));
    assert_eq!(player.status().clock_breaks, 0);
    player.pause().unwrap();
    player.pause().unwrap();
    player.resume().unwrap();
    player.resume().unwrap();
    assert!(woken(&mut changes));
    assert!(!woken(&mut changes));
    let status = player.status();
    assert_eq!((status.state, status.clock_breaks), (State::Playing, 2));
    player.stop().unwrap();
    assert_eq!(player.pause(), Err(Error::NotActive));
    assert_eq!(player.status().clock_breaks, 2);
}

/// Moves the owner's clock forward, but only as far as the position is compared
/// with it. Leaked, because the owner may look at it after the test.
struct Clock(&'static AtomicU64);

impl Clock {
    fn new() -> Self {
        Self(Box::leak(Box::new(AtomicU64::new(0))))
    }

    /// A limit far beyond what a slow machine adds to the seconds made up here.
    fn timing(&self) -> Timing {
        Timing {
            clock_break: Duration::from_secs(100),
            clock_ahead: Some(self.0),
            ..STEADY
        }
    }

    fn forward(&self, seconds: u64) {
        self.0.fetch_add(seconds, Ordering::SeqCst);
    }
}

#[test]
fn a_late_beginning_counts_from_the_last_seek_or_resume() {
    let rig = Rig::new();
    for (case, start, expected) in [
        ("play", 0, 1),
        ("seek", 480, 0),
        // Only the pause and the resume themselves.
        ("resume", 0, 2),
    ] {
        let clock = Clock::new();
        let player = rig.player(clock.timing());
        let mut speaker = Speaker::open(&rig);
        let mut changes = player.changes();
        // The track is accepted, but nothing of it can be rendered yet.
        let mut held = player.hold_after(Order::Play(rig.track(PARTIAL)));
        assert!(woken(&mut changes));
        clock.forward(200);
        // Nothing is said until there is content.
        assert!(!woken(&mut changes));
        assert_eq!(player.status().clock_breaks, 0);
        match case {
            "seek" => drop(player.order(seek_to(10)).unwrap()),
            "resume" => {
                drop(player.order(Order::Pause).unwrap());
                let (paused, is_paused) = player.queue_hold();
                drop(std::mem::replace(&mut held, paused));
                is_paused.recv_timeout(HANG).unwrap();
                // Time that passes while paused does not count either.
                clock.forward(200);
                drop(player.order(Order::Resume).unwrap());
            }
            _ => {}
        }
        drop(held);
        if expected > 0 {
            watch_until(&player, &mut changes, |status| {
                status.clock_breaks == expected
            });
        }
        let heard = speaker.until(&player, State::Stopped);
        assert_heard(&heard, start..PARTIAL, case);
        assert_eq!(player.status().clock_breaks, expected, "{case}");
        rig.assert_no_children();
    }
}

/// Neither wait is long enough by itself.
#[test]
fn output_waits_add_up() {
    const MORE: u64 = BEYOND_BUFFERS as u64;
    let rig = Rig::new();
    let clock = Clock::new();
    let player = rig.player(clock.timing());
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..5_000);
    clock.forward(60);
    // So much is heard that some of it was rendered after the wait.
    speaker.expect(5_000..5_000 + MORE);
    assert_eq!(player.status().clock_breaks, 0);
    clock.forward(60);
    speaker.expect(5_000 + MORE..5_000 + 2 * MORE);
    assert_eq!(player.status().clock_breaks, 1);
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, 5_000 + 2 * MORE..480_000, "rest");
    assert_eq!(player.status().clock_breaks, 1);
    rig.assert_no_children();
}

/// The wait belongs to the file before, whose position no longer matters. Once
/// on made-up time, and once for real: two seconds more than the limit, with
/// three seconds to spare for a slow machine.
#[test]
fn a_wait_between_files_is_not_counted() {
    let rig = Rig::new();
    for real in [false, true] {
        let clock = Clock::new();
        let mut timing = clock.timing();
        if real {
            timing.clock_break = Duration::from_secs(3);
        }
        let stuck = Stuck::new(&rig);
        let opener = Arc::clone(&stuck.opener);
        let player = Player::start_with(rig.config("default"), opener, timing).unwrap();
        let mut speaker = Speaker::open(&rig);
        let mut album = rig.album(&[Some(5_000), Some(6_000)]);
        rig.spoil(&mut album, 1, "stuck");
        player.play_folder(album).unwrap();
        speaker.expect(0..5_000);
        Stuck::wait("not opened", || stuck.entered.load(Ordering::Relaxed) == 1);
        if real {
            std::thread::sleep(Duration::from_secs(5));
        } else {
            clock.forward(200);
        }
        stuck.release();
        let heard = speaker.until(&player, State::Stopped);
        assert_heard(&heard, 0..6_000, "second");
        assert_eq!(player.status().clock_breaks, 0, "real: {real}");
        rig.assert_no_children();
    }
}

/// On the real clock. A slow machine only makes these waits longer, and could
/// at worst add another count.
#[test]
fn real_waits_for_the_decoder_and_the_output_count() {
    // Less than the limit, so running ahead never counts, but more than the
    // pipes and `cat` hold.
    const LENGTH: u64 = 90_000;
    let rig = Rig::new();
    let player = rig.player(Timing {
        clock_break: Duration::from_secs(2),
        ..STEADY
    });
    // The first audio takes at least four seconds.
    rig.mode("decoder", "late-start");
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(PARTIAL)).unwrap();
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, 0..PARTIAL, "decoder");
    let decoder = player.status().clock_breaks;
    assert!(decoder >= 1);
    rig.assert_no_children();
    drop(speaker);

    rig.mode("decoder", "normal");
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(LENGTH)).unwrap();
    std::thread::sleep(Duration::from_secs(6));
    let heard = speaker.until(&player, State::Stopped);
    assert_heard(&heard, 0..LENGTH, "output");
    assert!(player.status().clock_breaks > decoder);
    rig.assert_no_children();
}

/// Only wake-ups are followed, so a lost one would end this at `HANG`.
#[test]
fn a_watcher_sees_skips_moves_and_failures() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    let _speaker = Speaker::open(&rig);
    let mut changes = player.changes();
    let album = rig.album(&[Some(0), Some(2_000), None, Some(2_000)]);
    player.play_folder(album).unwrap();
    watch_until(&player, &mut changes, |status| status.skipped > 0);
    watch_until(&player, &mut changes, |status| {
        // The folder may be over before this looks again.
        status.queue.is_none_or(|queue| queue.position == 4)
    });
    watch_until(&player, &mut changes, |status| {
        status.state == State::Stopped
    });
    assert_eq!(player.status().skipped, 2);
    player.play_folder(rig.album(&[None, Some(0)])).unwrap();
    watch_until(&player, &mut changes, |status| {
        status.state == State::Failed
    });
}

/// Two and a half seconds of silence.
fn write_wav(path: &Path) {
    let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0".to_vec();
    wav.extend(48_000_u32.to_le_bytes());
    wav.extend(192_000_u32.to_le_bytes());
    wav.extend(b"\x04\0\x10\0data");
    wav.extend(480_000_u32.to_le_bytes());
    wav.resize(wav.len() + 480_000, 0);
    fs::write(path, wav).unwrap();
}

/// Keeps every length from being read until this is released or dropped. The
/// flag is leaked, because a thread may look at it after the test.
struct HeldLengths(&'static AtomicBool);

impl HeldLengths {
    fn new() -> Self {
        Self(Box::leak(Box::new(AtomicBool::new(true))))
    }

    fn release(&self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl Drop for HeldLengths {
    fn drop(&mut self) {
        self.release();
    }
}

#[test]
fn a_length_alone_wakes_a_watcher_even_if_threads_were_short() {
    let rig = Rig::new();
    // Nothing is played, so nothing else changes.
    rig.mode("output", "blocked");
    let _speaker = Speaker::open(&rig);
    let path = rig.0.join("tone");
    write_wav(&path);
    let play = |player: &Player| {
        let track = Track {
            file: File::open(&path).unwrap(),
            format: Format::Wav,
            label: "tone".into(),
            origin: None,
        };
        player.play(track).unwrap();
    };
    // The fifth playback finds all four threads busy with earlier ones.
    for playbacks in [1, 5] {
        let held = HeldLengths::new();
        let player = rig.player(Timing {
            hold_lengths: Some(held.0),
            ..STEADY
        });
        let mut changes = player.changes();
        for _ in 0..playbacks {
            play(&player);
        }
        assert!(woken(&mut changes));
        assert!(!woken(&mut changes));
        let before = player.status();
        assert_eq!(before.instance, Some(playbacks));
        assert_eq!(before.duration_ms, None);
        held.release();
        wake_up(&player, &mut changes);
        let after = player.status();
        assert_eq!(after.duration_ms, Some(2_500));
        assert_eq!(after.instance, before.instance);
        assert_eq!((after.state, after.seeks), (before.state, before.seeks));
        // Late answers for the earlier playbacks change nothing.
        assert!(!woken(&mut changes));
    }
    rig.assert_no_children();
}

#[test]
fn the_length_is_shown_once_it_is_read() {
    let rig = Rig::new();
    let player = rig.player(STEADY);
    // Nothing is heard: the stub decoder would play the header as well.
    rig.mode("output", "blocked");
    let _speaker = Speaker::open(&rig);
    let mut album = rig.album(&[Some(1), Some(480_000)]);
    album.names[0] = "0.wav".into();
    write_wav(&rig.0.join("album/0.wav"));
    let mut changes = player.changes();
    player.play_folder(album).unwrap();
    watch_until(&player, &mut changes, |status| {
        status.duration_ms == Some(2_500)
    });
    let first = player.status().instance;
    // Kept by a seek, gone at once with the file, and back with it.
    player.seek(1_000).unwrap();
    assert_eq!(player.status().duration_ms, Some(2_500));
    player.next().unwrap();
    assert_eq!(player.status().duration_ms, None);
    player.previous().unwrap();
    watch_until(&player, &mut changes, |status| {
        status.duration_ms == Some(2_500)
    });
    assert_ne!(player.status().instance, first);
    player.stop().unwrap();
    assert_eq!(player.status().duration_ms, None);
    rig.assert_no_children();
}

/// From a frame of the index, the sound is the same as from a decoder of the whole file, from
/// the first sample on.
#[test]
#[ignore = "needs /usr/bin/ffmpeg with an MP3 encoder"]
fn real_ffmpeg_begins_at_an_indexed_frame() {
    let ffmpeg = Path::new("/usr/bin/ffmpeg");
    let rig = Rig::empty();
    for (name, rate, options) in [
        ("constant", 44_100.0, "-ar 44100 -b:a 128k"),
        ("variable", 44_100.0, "-ar 44100 -q:a 4"),
        ("low", 22_050.0, "-ar 22050 -b:a 32k"),
        ("lowest", 11_025.0, "-ar 11025 -ac 1 -b:a 8k"),
        ("low-constant", 44_100.0, "-ar 44100 -b:a 32k"),
        ("no-table", 48_000.0, "-ar 48000 -b:a 64k -write_xing 0"),
    ] {
        let path = rig.0.join(format!("{name}.mp3"));
        let status = Command::new(ffmpeg)
            .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("aevalsrc=0.4*sin(2*PI*(200*t+15*t*t)):d=60:s=48000")
            .args(["-metadata", "title=Synthetic", "-c:a", "libmp3lame"])
            .args(options.split(' '))
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "{name}");
        let file = File::open(&path).unwrap();
        let index = Index::read(&file, || true).unwrap();
        let decode = |position_ms, jump| {
            let output = decoder_command(ffmpeg, &file, Format::Mp3, position_ms, jump)
                .unwrap()
                .output()
                .unwrap();
            assert!(output.status.success(), "{name}");
            let (samples, _) = output.stdout.as_chunks::<4>();
            let left = samples.iter().step_by(2);
            left.map(|raw| f32::from_le_bytes(*raw)).collect::<Vec<_>>()
        };
        let whole = decode(0, None);
        for position_ms in [1_100, 9_999, 15_337, 33_333, 58_001] {
            let jump = index.jump(&file, position_ms).unwrap();
            let start = position_ms as usize * 48;
            let tail = decode(position_ms, Some(jump));
            let lengths = (tail.len(), whole.len() - start);
            assert!(
                lengths.0.abs_diff(lengths.1) <= 5,
                "{name} {position_ms}: {lengths:?}"
            );
            let difference = |from: usize| {
                let pairs = tail[from..from + 4_800].iter().zip(&whole[start + from..]);
                pairs.map(|(one, other)| (one - other).abs()).sum::<f32>() / 4_800.0
            };
            let (first, later) = (difference(0), difference(20_000));
            // One sample of the file apart, for a tone of this many hertz.
            let hertz = 200.0 + 0.03 * position_ms as f32;
            let one = hertz / 30_000.0 * 48_000.0 / rate;
            assert!(later <= one, "{name} {position_ms}: {later} {one}");
            // Damage from a missing run-in is only at the start.
            assert!(
                first <= later + 0.002,
                "{name} {position_ms}: {first} {later}"
            );
        }
    }
}

#[test]
#[ignore = "needs /usr/bin/ffmpeg with FLAC, MP3, AAC and ALAC encoders"]
fn real_ffmpeg_decodes_and_seeks_each_format() {
    let ffmpeg = Path::new("/usr/bin/ffmpeg");
    let rig = Rig::empty();
    // A rising tone, so that every position sounds different.
    const TONE: &str = "aevalsrc=0.4*sin(2*PI*(200*t+150*t*t)):d=10:s=";
    const PLAIN: &[&str] = &["-vn"];
    const VARIABLE: &[&str] = &["-vn", "-q:a", "4"];
    const COVER: &[&str] = &["-c:v", "copy", "-disposition:v", "attached_pic"];
    let cover = rig.0.join("cover.png");
    let status = Command::new(ffmpeg)
        .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
        .args(["testsrc=size=320x240", "-frames:v", "1"])
        .arg(&cover)
        .status()
        .unwrap();
    assert!(status.success());
    fs::create_dir(rig.0.join("album")).unwrap();
    let (mut names, mut expected) = (Vec::new(), Vec::new());
    for (name, codec, rate, format, extra) in [
        ("a.flac", "flac", "48000", Format::Flac, COVER),
        ("constant.mp3", "libmp3lame", "48000", Format::Mp3, COVER),
        ("variable.mp3", "libmp3lame", "48000", Format::Mp3, VARIABLE),
        ("a.m4a", "aac", "48000", Format::Mp4, COVER),
        ("lossless.m4a", "alac", "48000", Format::Mp4, PLAIN),
        ("a.aac", "aac", "48000", Format::Aac, PLAIN),
        ("a.wav", "pcm_s16le", "44100", Format::Wav, PLAIN),
    ] {
        let path = rig.0.join("album").join(name);
        let tone = format!("{TONE}{rate}");
        let status = Command::new(ffmpeg)
            .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
            .args([tone.as_str(), "-i"])
            .arg(&cover)
            .args(["-map", "0:a", "-map", "1:v", "-ac", "2", "-c:a", codec])
            .args(["-metadata", "title=Lied \u{fc}ber \u{266a}"])
            .args([
                "-metadata",
                "artist=K\u{fc}nstler",
                "-metadata",
                "album=Album",
            ])
            .args(extra)
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "{name}");
        let mut file = File::open(&path).unwrap();
        // The decoder must not depend on the shared descriptor offset.
        file.seek(SeekFrom::End(0)).unwrap();
        let decode = |position_ms| {
            let output = decoder_command(ffmpeg, &file, format, position_ms, None)
                .unwrap()
                .output()
                .unwrap();
            assert!(output.status.success(), "{name}");
            let (samples, rest) = output.stdout.as_chunks::<4>();
            assert!(rest.is_empty() && samples.len().is_multiple_of(2), "{name}");
            let left = samples.iter().step_by(2);
            left.map(|raw| f32::from_le_bytes(*raw)).collect::<Vec<_>>()
        };
        let whole = decode(0);
        assert!(whole.len().abs_diff(480_000) <= 4_096, "{name}");
        // ffmpeg writes none into raw AAC.
        let found = length::tags(&file, format);
        let found = [found.title, found.artist, found.album];
        let given = ["Lied \u{fc}ber \u{266a}", "K\u{fc}nstler", "Album"];
        let given = given.map(|value| (format != Format::Aac).then(|| value.to_owned()));
        assert_eq!(found, given, "{name}");
        // Stated by the file, and within about one codec frame of the audio.
        let stated = length::milliseconds(&file, format);
        assert_eq!(stated.is_none(), format == Format::Aac, "{name}");
        let decoded = whole.len() as u64 / 48;
        let close = stated.is_none_or(|stated| stated.abs_diff(decoded) <= 30);
        assert!(close, "{name}: {stated:?} {decoded}");
        for position_ms in [400, 1_000, 3_337, 7_001] {
            let start = position_ms as usize * 48;
            let tail = decode(position_ms);
            assert!(tail.len().abs_diff(whole.len() - start) <= 1, "{name}");
            // Being 1 ms off gives about 0.2. An MP3 is whole from its first sample on, and
            // the other lossy decoder settles first.
            let first = if format == Format::Mp3 { 0 } else { 6_000 };
            let difference = (first..first + 4_000)
                .map(|frame| (tail[frame] - whole[start + frame]).abs())
                .sum::<f32>()
                / 4_000.0;
            assert!(difference < 0.02, "{name} {position_ms}: {difference}");
        }
        // At and behind the end, also with bytes behind the last frame that are no sound. That
        // is a normal end.
        for rest in [&[][..], &[0; 200], &[0xff], b"LYRICSBEGIN"] {
            let longer = rig.0.join("longer");
            fs::write(&longer, [&fs::read(&path).unwrap(), rest].concat()).unwrap();
            let longer = File::open(&longer).unwrap();
            for position_ms in [10_500, 12_000, 70_000] {
                let output = decoder_command(ffmpeg, &longer, format, position_ms, None)
                    .unwrap()
                    .output()
                    .unwrap();
                let (status, bytes) = (output.status, output.stdout.len());
                let rest = rest.len();
                assert!(status.success(), "{name} +{rest} {position_ms}: {status}");
                assert_eq!(bytes, 0, "{name} +{rest} {position_ms}");
            }
        }
        names.push(name.to_owned());
        expected.extend(whole);
    }

    // All of them as one folder: exactly what each decoder produced, in order.
    rig.install("aplay", APLAY);
    let config = Config {
        ffmpeg: ffmpeg.into(),
        ..rig.config("default")
    };
    let player = Player::start_with(config, rig.opener(), STEADY).unwrap();
    let mut speaker = Speaker::open(&rig);
    let path = "album".to_owned();
    let folder = Folder {
        path,
        names,
        truncated: false,
        start: (0, 0),
        in_use: None,
    };
    player.play_folder(folder).unwrap();
    let mut heard = Vec::new();
    let deadline = Instant::now() + HANG * 4;
    loop {
        let state = player.status().state;
        while speaker.receive() {
            heard.append(&mut speaker.bytes);
        }
        if state != State::Playing {
            break;
        }
        assert!(Instant::now() < deadline, "folder did not end");
        speaker.wait(5);
    }
    let status = player.status();
    assert_eq!((status.state, status.skipped), (State::Stopped, 0));
    let (frames, rest) = heard.as_chunks::<4>();
    assert!(rest.is_empty());
    assert_eq!(frames.len(), expected.len());
    for (index, (frame, sample)) in frames.iter().zip(&expected).enumerate() {
        let left = f32::from(i16::from_le_bytes([frame[0], frame[1]]));
        assert!((left - sample * 32_768.0).abs() <= 1.0, "frame {index}");
    }
    assert_eq!(rig.started("outputs").len(), 1);
}
