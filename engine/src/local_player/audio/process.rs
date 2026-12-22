// SPDX-License-Identifier: Apache-2.0
//! The decoder and output child processes and their nonblocking pipes.
//!
//! Neither child can outlive the engine for long, even after SIGKILL: every
//! parent pipe end is close-on-exec, so engine death gives `aplay` end of input
//! and gives `ffmpeg` a broken output pipe. PR_SET_PDEATHSIG would need unsafe
//! code between fork and exec, and is tied to the spawning thread.

use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    os::{fd::AsFd, unix::process::CommandExt},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use nix::{
    fcntl::{fcntl, FcntlArg, OFlag},
    sys::{
        epoll::{Epoll, EpollEvent, EpollFlags},
        signal::{killpg, Signal},
    },
    unistd::Pid,
};

use super::{Config, Error, Format};

pub(super) const OUTPUT_TOKEN: u64 = 1;
pub(super) const DECODER_TOKEN: u64 = 2;

const REAP_LIMIT: Duration = Duration::from_secs(1);
/// 85 ms of S16 stereo at 48 kHz, so pause and seek are heard promptly.
const OUTPUT_PIPE_BYTES: i32 = 16 * 1024;

/// A child in its own process group, killed and reaped on drop.
struct Process(Option<Child>);

impl Process {
    /// `None` while running. After an exit status the child is reaped.
    fn exit_status(&mut self) -> io::Result<Option<ExitStatus>> {
        let Some(child) = self.0.as_mut() else {
            return Err(io::ErrorKind::NotFound.into());
        };
        let status = child.try_wait()?;
        if status.is_some() {
            self.0 = None;
        }
        Ok(status)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        // The unreaped leader still reserves this process group identity.
        if let Ok(id) = i32::try_from(child.id()) {
            let _ = killpg(Pid::from_raw(id), Signal::SIGKILL);
        }
        let _ = child.kill();
        let deadline = Instant::now() + REAP_LIMIT;
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(None) => thread::sleep(Duration::from_micros(500)),
                Ok(Some(_)) | Err(_) => return,
            }
        }
        // Killed, but stuck in an uninterruptible kernel call (failed disk or
        // sound driver). Reap it when the kernel lets go; do not block audio.
        let _ = thread::Builder::new()
            .name("local-player-reap".into())
            .spawn(move || child.wait());
    }
}

fn set_nonblocking(pipe: impl AsFd) -> io::Result<()> {
    let flags = OFlag::from_bits_retain(fcntl(pipe.as_fd(), FcntlArg::F_GETFL)?);
    fcntl(pipe.as_fd(), FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
}

fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .current_dir("/")
        .process_group(0)
        .stderr(Stdio::null());
    command
}

/// `ffmpeg` reads the already open file through `/proc/self/fd/0`. On Linux
/// that opens the same inode again with its own offset, so input is seekable
/// (an MP4 index is often at the end) and successive decoders share no cursor.
/// It needs only the `file` protocol, present in every ffmpeg release; the
/// newer `fd:` protocol is missing from the 4.x and 5.x releases still shipped
/// by distributions, and would share the offset.
pub(super) fn decoder_command(
    ffmpeg: &Path,
    file: &File,
    format: Format,
    position_ms: u64,
) -> io::Result<Command> {
    let demuxer = match format {
        Format::Flac => "flac",
        Format::Mp3 => "mp3",
        Format::Mp4 => "mov",
        Format::Aac => "aac",
        Format::Wav => "wav",
    };
    let mut command = command(ffmpeg);
    command
        .stdin(Stdio::from(file.try_clone()?))
        .stdout(Stdio::piped())
        .args(["-nostdin", "-hide_banner", "-loglevel", "quiet"])
        .args([
            "-threads",
            "1",
            "-protocol_whitelist",
            "file",
            "-f",
            demuxer,
        ]);
    if position_ms > 0 {
        command
            .arg("-ss")
            .arg(format!("{}.{:03}", position_ms / 1000, position_ms % 1000));
    }
    command
        .args(["-i", "file:/proc/self/fd/0", "-map", "0:a:0"])
        .args(["-ac", "2", "-ar", "48000", "-c:a", "pcm_f32le"])
        .args(["-f", "f32le", "pipe:1"]);
    Ok(command)
}

fn output_command(config: &Config) -> Command {
    let mut command = command(&config.aplay);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .args(["-q", "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "2"])
        .args(["--buffer-time=200000", "--period-time=50000", "-D"])
        .arg(OsStr::new(&config.device));
    // User ALSA configuration and the PipeWire/PulseAudio plugins need these.
    for name in ["HOME", "XDG_RUNTIME_DIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

pub(super) struct Decoder {
    epoll: Arc<Epoll>,
    process: Process,
    stdout: ChildStdout,
    watched: bool,
}

impl Decoder {
    pub(super) fn spawn(
        epoll: &Arc<Epoll>,
        config: &Config,
        file: &File,
        format: Format,
        position_ms: u64,
    ) -> Result<Self, Error> {
        let mut child = decoder_command(&config.ffmpeg, file, format, position_ms)
            .and_then(|mut command| command.spawn())
            .map_err(|_| Error::DecoderUnavailable)?;
        let stdout = child.stdout.take();
        let process = Process(Some(child));
        let stdout = stdout.ok_or(Error::Internal)?;
        set_nonblocking(&stdout).map_err(|_| Error::Internal)?;
        Ok(Self {
            epoll: Arc::clone(epoll),
            process,
            stdout,
            watched: false,
        })
    }

    /// A closed pipe always reports hang-up, so an unwanted pipe is removed
    /// from epoll rather than registered without interest.
    pub(super) fn watch(&mut self, wanted: bool) -> Result<(), Error> {
        if wanted != self.watched {
            let changed = if wanted {
                self.epoll.add(
                    &self.stdout,
                    EpollEvent::new(EpollFlags::EPOLLIN, DECODER_TOKEN),
                )
            } else {
                self.epoll.delete(&self.stdout)
            };
            changed.map_err(|_| Error::Internal)?;
            self.watched = wanted;
        }
        Ok(())
    }

    pub(super) fn exit_status(&mut self) -> io::Result<Option<ExitStatus>> {
        self.process.exit_status()
    }
}

impl Read for Decoder {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stdout.read(buffer)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.watch(false);
    }
}

pub(super) struct Output {
    epoll: Arc<Epoll>,
    process: Process,
    /// `None` once the last frame was written and `aplay` is draining.
    stdin: Option<ChildStdin>,
    writable_wanted: bool,
}

impl Output {
    pub(super) fn spawn(epoll: &Arc<Epoll>, config: &Config) -> Result<Self, Error> {
        let mut child = output_command(config)
            .spawn()
            .map_err(|_| Error::OutputUnavailable)?;
        let stdin = child.stdin.take();
        let process = Process(Some(child));
        let stdin = stdin.ok_or(Error::Internal)?;
        set_nonblocking(&stdin).map_err(|_| Error::Internal)?;
        // Only latency depends on this; the kernel may refuse or round it.
        let _ = fcntl(&stdin, FcntlArg::F_SETPIPE_SZ(OUTPUT_PIPE_BYTES));
        epoll
            .add(&stdin, EpollEvent::new(EpollFlags::empty(), OUTPUT_TOKEN))
            .map_err(|_| Error::Internal)?;
        Ok(Self {
            epoll: Arc::clone(epoll),
            process,
            stdin: Some(stdin),
            writable_wanted: false,
        })
    }

    /// Loss of the reader is always reported, whatever is wanted here.
    pub(super) fn watch(&mut self, wanted: bool) -> Result<(), Error> {
        let Some(stdin) = &self.stdin else {
            return Ok(());
        };
        if wanted != self.writable_wanted {
            let flags = if wanted {
                EpollFlags::EPOLLOUT
            } else {
                EpollFlags::empty()
            };
            self.epoll
                .modify(stdin, &mut EpollEvent::new(flags, OUTPUT_TOKEN))
                .map_err(|_| Error::Internal)?;
            self.writable_wanted = wanted;
        }
        Ok(())
    }

    pub(super) fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stdin
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .write(bytes)
    }

    pub(super) fn is_draining(&self) -> bool {
        self.stdin.is_none()
    }

    pub(super) fn finish_input(&mut self) {
        if let Some(stdin) = self.stdin.take() {
            let _ = self.epoll.delete(&stdin);
        }
    }

    pub(super) fn exit_status(&mut self) -> io::Result<Option<ExitStatus>> {
        self.process.exit_status()
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // Kill before closing input, or `aplay` could start draining. The
        // process field drops first of the two; only epoll is cleared here.
        if let Some(stdin) = &self.stdin {
            let _ = self.epoll.delete(stdin);
        }
    }
}
