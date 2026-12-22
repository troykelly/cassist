// SPDX-License-Identifier: Apache-2.0
//! The tools are stub scripts. Each content frame carries its own index, and
//! the "sound card" is a FIFO read by the test, so the test sets the pace.

use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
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

use super::{process::decoder_command, Config, Error, Format, Player, State, Track};

/// Only reached by a broken build; no test passes by waiting this long.
const HANG: Duration = Duration::from_secs(30);
/// More frames than the pipes and `cat` between player and test can hold.
const BEYOND_BUFFERS: usize = 200_000;
/// Frames the `stall` and `crash` decoders emit first: ten whole blocks, since
/// a part block is held back until the decoder continues or ends.
const PARTIAL: u64 = 10_240;

const FFMPEG: &str = r#"#!/bin/sh
at=0.000
while [ $# -gt 0 ]; do
    [ "$1" = -ss ] && at=$2
    shift
done
dir=${0%/*}
echo $$ >> "$dir/decoders"
read -r mode < "$dir/decoder-mode"
case $mode in
corrupt) exit 1 ;;
empty) exit 0 ;;
stall) /usr/bin/head -c 81920 /proc/self/fd/0; exec /usr/bin/sleep 600 ;;
crash) /usr/bin/head -c 81920 /proc/self/fd/0; exit 3 ;;
esac
ms=$((${at%.*} * 1000 + 1${at#*.} - 1000))
exec /usr/bin/tail -c +$((ms * 384 + 1)) /proc/self/fd/0
"#;

const APLAY: &str = r#"#!/bin/sh
dir=${0%/*}
echo $$ >> "$dir/outputs"
read -r mode < "$dir/output-mode"
case $mode in
lost) /usr/bin/head -c 8192 > "$dir/speaker"; exit 1 ;;
esac
exec /usr/bin/cat > "$dir/speaker"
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
        mkfifo(&rig.0.join("speaker"), Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
        rig.mode("decoder", "normal");
        rig.mode("output", "normal");
        rig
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

    fn player(&self) -> Player {
        Player::start(Config {
            ffmpeg: self.0.join("ffmpeg"),
            aplay: self.0.join("aplay"),
            device: "default".into(),
        })
        .unwrap()
    }

    fn track(&self, frames: u64) -> Track {
        let path = self.0.join("track");
        let mut bytes = Vec::new();
        for frame in 0..frames {
            let left = (frame & 0x3fff) as f32 / 32_768.0;
            let right = ((frame >> 14) + 1) as f32 / 32_768.0;
            bytes.extend(left.to_le_bytes());
            bytes.extend(right.to_le_bytes());
        }
        fs::write(&path, bytes).unwrap();
        Track {
            file: File::open(path).unwrap(),
            format: Format::Flac,
            label: "synthetic".into(),
        }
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

    fn assert_no_children(&self) {
        assert_eq!((self.alive("decoders"), self.alive("outputs")), (0, 0));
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
}

impl Speaker {
    /// Open before `play`, with no earlier output process left.
    fn open(rig: &Rig) -> Self {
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
        }
    }

    /// Reads what is there. `false` if there was nothing.
    fn receive(&mut self) -> bool {
        self.bytes.drain(..self.start);
        self.start = 0;
        let mut chunk = [0; 16 * 1024];
        let count = self.file.read(&mut chunk).unwrap_or(0);
        self.bytes.extend(&chunk[..count]);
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
            return Some(None);
        }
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

    /// Skips what was already buffered, up to the first frame after a seek.
    fn skip_to(&mut self, target: u64) {
        while self.content() != target {}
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
            assert!(Instant::now() < deadline, "state not reached");
            self.wait(5);
        }
    }
}

#[test]
fn plays_every_frame_of_a_long_track_once_then_stops() {
    const FRAMES: u64 = 1_100_123; // 22.9 s, and 4.4 MB even as S16.
    let rig = Rig::new();
    let player = rig.player();
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(FRAMES)).unwrap();
    assert_eq!(player.status().track.as_deref(), Some("synthetic"));
    let heard = speaker.until(&player, State::Stopped);
    assert_eq!(heard.len() as u64, FRAMES);
    assert!(heard.into_iter().eq(0..FRAMES));
    let status = player.status();
    assert_eq!((status.track, status.error), (None, None));
    rig.assert_no_children();
}

#[test]
fn pause_is_silent_and_resume_is_exact() {
    let rig = Rig::new();
    let player = rig.player();
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(480_000)).unwrap();
    speaker.expect(0..5_000);
    player.pause().unwrap();
    let paused = player.status();
    assert_eq!(paused.state, State::Paused);
    let next = speaker.silence(5_000);
    assert_eq!(next / 48, paused.rendered_position_ms);
    assert_eq!(
        player.status().rendered_position_ms,
        paused.rendered_position_ms
    );
    player.resume().unwrap();
    assert_eq!(player.status().state, State::Playing);
    speaker.expect(next..next + 50_000);
    assert_eq!(rig.started("decoders").len(), 1);
}

#[test]
fn seeks_are_exact_and_leave_one_decoder() {
    let rig = Rig::new();
    let player = rig.player();
    let mut speaker = Speaker::open(&rig);
    player.play(rig.track(960_000)).unwrap();
    speaker.expect(0..1_000);
    for target_ms in [15_000, 1_050] {
        player.seek(target_ms).unwrap();
        let target = target_ms * 48;
        speaker.skip_to(target);
        speaker.expect(target + 1..target + 100_000);
        assert_eq!(rig.alive("decoders"), 1);
    }
    for step in 0..20 {
        player.seek(4_000 + step * 37).unwrap();
    }
    player.seek(12_345).unwrap();
    let target = 12_345 * 48;
    speaker.skip_to(target);
    speaker.expect(target + 1..target + 100_000);
    assert_eq!(rig.alive("decoders"), 1);
    // One output, and so one continuous programme, throughout.
    assert_eq!(rig.started("outputs").len(), 1);

    player.pause().unwrap();
    player.seek(2_000).unwrap();
    let status = player.status();
    assert_eq!(status.state, State::Paused);
    assert_eq!(status.rendered_position_ms, 2_000);
    player.resume().unwrap();
    speaker.skip_to(96_000);
    speaker.expect(96_001..100_000);

    player.seek(60_000).unwrap();
    speaker.until(&player, State::Stopped);
    rig.assert_no_children();
}

#[test]
fn stop_and_drop_leave_no_child() {
    let rig = Rig::new();
    let player = rig.player();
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
    let player = rig.player();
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
        assert!(heard.iter().copied().eq(0..heard.len() as u64), "{mode}");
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

#[test]
fn missing_tools_are_reported_and_recovered() {
    let rig = Rig::empty();
    let player = rig.player();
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
    let player = rig.player();
    assert_eq!(player.pause(), Err(Error::NotActive));
    assert_eq!(player.resume(), Err(Error::NotActive));
    assert_eq!(player.seek(0), Err(Error::NotActive));
    assert_eq!(player.seek(u64::MAX), Err(Error::InvalidPosition));
    assert_eq!(player.stop(), Ok(()));
    let directory = Track {
        file: File::open(&rig.0).unwrap(),
        format: Format::Wav,
        label: "synthetic".into(),
    };
    assert_eq!(player.play(directory), Err(Error::InvalidTrack));
    assert_eq!(player.status().state, State::Stopped);
}

#[test]
#[ignore = "needs /usr/bin/ffmpeg with FLAC, MP3 and AAC encoders"]
fn real_ffmpeg_decodes_and_seeks_each_format() {
    let ffmpeg = Path::new("/usr/bin/ffmpeg");
    let rig = Rig::empty();
    for (name, codec, rate, format, tolerance, seekable) in [
        ("a.flac", "flac", "48000", Format::Flac, 0, true),
        ("a.mp3", "libmp3lame", "48000", Format::Mp3, 4_096, true),
        ("a.m4a", "aac", "48000", Format::Mp4, 4_096, true),
        ("a.wav", "pcm_s16le", "44100", Format::Wav, 64, true),
        // Raw ADTS has no index, so ffmpeg only estimates a seek position.
        ("a.aac", "aac", "48000", Format::Aac, 4_096, false),
    ] {
        let path = rig.0.join(name);
        let source = format!("sine=frequency=440:sample_rate={rate}:duration=3");
        let status = Command::new(ffmpeg)
            .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
            .args([source.as_str(), "-ac", "2", "-c:a", codec])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "{name}");
        let mut file = File::open(&path).unwrap();
        // The decoder must not depend on the shared descriptor offset.
        file.seek(SeekFrom::End(0)).unwrap();
        for (position_ms, expected) in [(0, 144_000_u64), (1_000, 96_000)] {
            if position_ms > 0 && !seekable {
                continue;
            }
            let output = decoder_command(ffmpeg, &file, format, position_ms)
                .unwrap()
                .output()
                .unwrap();
            assert!(output.status.success(), "{name}");
            assert_eq!(output.stdout.len() % 8, 0, "{name}");
            let frames = output.stdout.len() as u64 / 8;
            assert!(
                frames.abs_diff(expected) <= tolerance,
                "{name} from {position_ms}: {frames}"
            );
            let peak = output
                .stdout
                .chunks_exact(4)
                .map(|raw| f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]).abs())
                .fold(0.0, f32::max);
            assert!(peak > 0.05 && peak <= 1.0, "{name}: {peak}");
        }
    }
}
