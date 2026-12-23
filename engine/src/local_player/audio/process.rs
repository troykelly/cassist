// SPDX-License-Identifier: Apache-2.0
//! The decoder and output child processes and their nonblocking pipes.
//!
//! If the engine is killed, its close-on-exec pipe ends close: `aplay` reaches
//! end of input, and `ffmpeg` fails at its next write. This does not reach a
//! child that no longer uses its pipe. A decoder spinning without output ends
//! at its processor time limit; a decoder hung in a read, or `aplay` stuck in a
//! driver, can remain. PR_SET_PDEATHSIG would need unsafe code between fork and
//! exec, and is tied to the spawning thread.

use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd, RawFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::{Child, ChildStdout, Command, ExitStatus, Stdio},
    sync::{Arc, PoisonError},
    thread,
    time::{Duration, Instant},
};

#[cfg(test)]
use nix::sys::wait::WaitStatus;
use nix::{
    errno::Errno,
    fcntl::{fcntl, FcntlArg, OFlag},
    sys::{
        epoll::{Epoll, EpollEvent, EpollFlags},
        memfd::{memfd_create, MFdFlags},
        signal::{killpg, Signal},
        wait::{waitid, Id, WaitPidFlag},
    },
    unistd::Pid,
};

use super::{
    speakers::{Playing, Speakers},
    Config, Error, Format, Limits, Sink, Trial,
};
use crate::local_player::confine;

pub(super) const OUTPUT_TOKEN: u64 = 1;
pub(super) const DECODER_TOKEN: u64 = 2;

/// Per allocation. The index of a 40 hour M4B needs more than 256 MiB.
const MAX_ALLOCATION: &str = "536870912";
const REAP_LIMIT: Duration = Duration::from_secs(1);
/// From the closed pipe of a program to its exit status.
const EXIT_LIMIT: Duration = Duration::from_millis(250);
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
        let status = child.try_wait();
        // On an error it is no longer our child, and its identity may already
        // belong to another process. Never signal it again.
        if !matches!(status, Ok(None)) {
            self.0 = None;
        }
        status
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        let Ok(id) = i32::try_from(child.id()) else {
            return;
        };
        let id = Pid::from_raw(id);
        // A child running or not yet reaped reserves its process group. If it
        // was reaped elsewhere (ignored SIGCHLD does that) signal nothing.
        let peek = WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT;
        if waitid(Id::Pid(id), peek) == Err(Errno::ECHILD) {
            return;
        }
        let _ = killpg(id, Signal::SIGKILL);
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
/// newer `fd:` protocol is missing from older releases still shipped by
/// distributions, and would share the offset.
///
/// Files are untrusted, so processor time, threads, streams, probing, codecs
/// and the size of each single allocation are limited. Total memory is not.
/// Cover art is a video stream; it is not decoded.
///
/// Before the input, `-ss` seeks in the file. In a variable bit rate MP3 that
/// lands far from the requested position, so for MP3 it comes after the input:
/// `ffmpeg` then decodes from the start and discards.
pub(super) fn decoder_command(
    ffmpeg: &Path,
    file: &File,
    format: Format,
    position_ms: u64,
) -> io::Result<Command> {
    with_decoder_arguments(command(ffmpeg), file, format, position_ms)
}

/// The same with the limits of `confine`, by way of this very program.
fn confined_decoder_command(
    ffmpeg: &Path,
    lifelines: &[RawFd],
    file: &File,
    format: Format,
    position_ms: u64,
) -> io::Result<Command> {
    let mut command = command(Path::new(confine::THIS_PROGRAM));
    command
        .args(confine::arguments(confine::DECODER, lifelines))
        .arg(ffmpeg);
    with_decoder_arguments(command, file, format, position_ms)
}

/// Decodes a moment of silence in every format, with limits. Blocks for twice
/// `limit` at most.
pub(in crate::local_player) fn try_limits(ffmpeg: &Path, limit: Duration) -> Trial {
    if can_decode(ffmpeg, limit) {
        Trial::Work
    } else if is_not_possible(limit) {
        Trial::NotPossible
    } else {
        Trial::Unclear
    }
}

/// Asks the launcher alone, so that no exit status of `ffmpeg` can look like this.
fn is_not_possible(limit: Duration) -> bool {
    let mut launcher = command(Path::new(confine::THIS_PROGRAM));
    // No program, so this ends at the latest when it should be started.
    launcher
        .args(confine::arguments(confine::DECODER, &[]))
        .arg("/");
    launcher.stdin(Stdio::null()).stdout(Stdio::null());
    let Ok(child) = launcher.spawn() else {
        return false;
    };
    let mut process = Process(Some(child));
    let end = Instant::now() + limit;
    while Instant::now() < end {
        match process.exit_status() {
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Ok(Some(status)) => return confine::is_not_possible(status),
            Err(_) => return false,
        }
    }
    false
}

/// Whether helpers of these kinds really have their limits, tried out now. Starts
/// neither `ffmpeg` nor `aplay`. Blocks for `limit` at most, and `false` also means that
/// it took longer or could not be tried.
pub(in crate::local_player) fn have_limits<const N: usize>(
    kinds: [&str; N],
    limit: Duration,
) -> [bool; N] {
    // Side by side. Whatever is left is killed.
    let mut running = kinds.map(|kind| {
        let mut launcher = command(Path::new(confine::THIS_PROGRAM));
        launcher.args(confine::probe_arguments(kind));
        launcher.stdin(Stdio::null()).stdout(Stdio::null());
        launcher.spawn().ok().map(|child| Process(Some(child)))
    });
    let mut limited = [false; N];
    let end = Instant::now() + limit;
    loop {
        for (process, limited) in running.iter_mut().zip(&mut limited) {
            let status = process.as_mut().map(Process::exit_status);
            if !matches!(status, Some(Ok(None))) {
                *process = None;
            }
            if let Some(Ok(Some(status))) = status {
                *limited = confine::is_limited(status);
            }
        }
        if running.iter().all(Option::is_none) || Instant::now() >= end {
            return limited;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn can_decode(ffmpeg: &Path, limit: Duration) -> bool {
    const SAMPLES: [(Format, &[u8]); 5] = [
        (Format::Flac, include_bytes!("silence/silence.flac")),
        (Format::Mp3, include_bytes!("silence/silence.mp3")),
        (Format::Mp4, include_bytes!("silence/silence.m4a")),
        (Format::Aac, include_bytes!("silence/silence.aac")),
        (Format::Wav, include_bytes!("silence/silence.wav")),
    ];
    let start = |(format, sample): (Format, &[u8])| -> io::Result<(Process, File)> {
        let memory = |name: &str| memfd_create(name, MFdFlags::MFD_CLOEXEC).map(File::from);
        let input = memory("sample")?;
        (&input).write_all(sample)?;
        let decoded = memory("decoded")?;
        let child = confined_decoder_command(ffmpeg, &[], &input, format, 0)?
            .stdout(decoded.try_clone()?)
            .spawn()?;
        Ok((Process(Some(child)), decoded))
    };
    // All at once, as each of them mostly waits. Whatever is left is killed.
    let running = SAMPLES
        .into_iter()
        .map(start)
        .collect::<Result<Vec<_>, _>>();
    let Ok(mut running) = running else {
        return false;
    };
    let end = Instant::now() + limit;
    while Instant::now() < end {
        let mut waiting = Vec::new();
        for (mut process, decoded) in running {
            let has_audio = || decoded.metadata().is_ok_and(|file| file.len() > 0);
            match process.exit_status() {
                Ok(None) => waiting.push((process, decoded)),
                Ok(Some(status)) if status.success() && has_audio() => {}
                _ => return false,
            }
        }
        if waiting.is_empty() {
            return true;
        }
        running = waiting;
        thread::sleep(Duration::from_millis(5));
    }
    false
}

fn with_decoder_arguments(
    mut command: Command,
    file: &File,
    format: Format,
    position_ms: u64,
) -> io::Result<Command> {
    let (demuxer, codecs) = match format {
        Format::Flac => ("flac", "flac"),
        Format::Mp3 => ("mp3", "mp3,mp3float"),
        Format::Mp4 => ("mov", "aac,alac,mp3,mp3float"),
        Format::Aac => ("aac", "aac"),
        Format::Wav => (
            "wav",
            "pcm_u8,pcm_s16le,pcm_s24le,pcm_s32le,pcm_f32le,pcm_f64le,pcm_alaw,pcm_mulaw",
        ),
    };
    let seek = (position_ms > 0).then(|| {
        let position = format!("{}.{:03}", position_ms / 1000, position_ms % 1000);
        ["-ss".to_owned(), position]
    });
    let (input_seek, output_seek) = if format == Format::Mp3 {
        (None, seek)
    } else {
        (seek, None)
    };
    command
        .stdin(Stdio::from(file.try_clone()?))
        .stdout(Stdio::piped())
        .args(["-nostdin", "-hide_banner", "-loglevel", "quiet"])
        .args(["-max_alloc", MAX_ALLOCATION, "-timelimit", "3600"])
        .args(["-filter_threads", "1", "-threads", "1"])
        .args(["-protocol_whitelist", "file", "-codec_whitelist", codecs])
        .args(["-max_streams", "32", "-probesize", "5000000"])
        .args(["-analyzeduration", "5000000", "-vn", "-sn", "-dn"])
        .args(["-f", demuxer])
        .args(input_seek.into_iter().flatten())
        .args(["-i", "file:/proc/self/fd/0"])
        .args(output_seek.into_iter().flatten())
        .args(["-map", "0:a:0"])
        .args(["-ac", "2", "-ar", "48000", "-c:a", "pcm_f32le"])
        .args(["-f", "f32le", "pipe:1"]);
    Ok(command)
}

/// With the limits of `confine` if `ffmpeg` has them, and never without them then. One
/// exception: a sound server cannot be reached with them. Network control is off for
/// such a device, and says so.
fn output_command(config: &Config, aplay: &Path, device: &str) -> Command {
    let mut command = if config.helpers.limits.apply() && config.is_direct() {
        let mut command = command(Path::new(confine::THIS_PROGRAM));
        command
            .args(confine::arguments(confine::OUTPUT, &lifelines(config)))
            .arg(aplay);
        command
    } else {
        command(aplay)
    };
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .args(["-q", "-t", "raw", "-f", "S16_LE", "-r", "48000", "-c", "2"])
        .args(["--buffer-time=200000", "--period-time=50000", "-D"])
        .arg(OsStr::new(device));
    // User ALSA configuration and the PipeWire/PulseAudio plugins need these.
    for name in ["HOME", "XDG_RUNTIME_DIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

/// The numbers of the shared locks. They stay open, so the numbers stay right.
fn lifelines(config: &Config) -> Vec<RawFd> {
    let lifelines = config.helpers.lifelines.lock();
    let lifelines = lifelines.unwrap_or_else(PoisonError::into_inner);
    lifelines.iter().map(AsRawFd::as_raw_fd).collect()
}

/// Why `aplay` is gone. `None` if that is not known.
pub(in crate::local_player) fn output_error(status: Option<ExitStatus>) -> Error {
    match status {
        Some(status) if confine::has_no_program(status) => Error::OutputUnavailable,
        Some(status) if confine::did_not_start(status) => Error::OutputLimits,
        _ => Error::OutputFailed,
    }
}

pub(super) struct Decoder {
    epoll: Arc<Epoll>,
    process: Process,
    stdout: ChildStdout,
    watched: bool,
    format: Format,
    /// If it was started with them.
    limits: Option<Arc<Limits>>,
}

impl Decoder {
    pub(super) fn spawn(
        epoll: &Arc<Epoll>,
        config: &Config,
        file: &File,
        format: Format,
        position_ms: u64,
    ) -> Result<Self, Error> {
        let limits = &config.helpers.limits;
        let limits = limits.apply().then(|| Arc::clone(limits));
        let prepared = if limits.is_some() {
            let lifelines = lifelines(config);
            confined_decoder_command(&config.ffmpeg, &lifelines, file, format, position_ms)
        } else {
            decoder_command(&config.ffmpeg, file, format, position_ms)
        };
        let mut child = prepared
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
            format,
            limits,
        })
    }

    /// It has supplied audio.
    pub(super) fn heard(&self) {
        if let Some(limits) = &self.limits {
            limits.hear(self.format);
        }
    }

    /// Why it ended without all of its audio. `status` is `None` if unknown.
    pub(super) fn failure(&self, status: Option<ExitStatus>) -> Error {
        let Some(limits) = &self.limits else {
            return Error::DecoderFailed;
        };
        match status {
            Some(status) if confine::has_no_program(status) => Error::DecoderUnavailable,
            _ if limits.may_be_why(self.format) => Error::DecoderLimits,
            Some(status) if confine::did_not_start(status) => Error::DecoderUnavailable,
            _ => Error::DecoderFailed,
        }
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

    /// Leaves the exit status to be read. Gives up after ten seconds.
    #[cfg(test)]
    pub(super) fn wait_for_exit(&self) {
        let Some(child) = &self.process.0 else {
            return;
        };
        let id = Pid::from_raw(i32::try_from(child.id()).unwrap());
        let peek = WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT;
        let deadline = Instant::now() + Duration::from_secs(10);
        while waitid(Id::Pid(id), peek) == Ok(WaitStatus::StillAlive) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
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

/// Takes what is written to an [`Output`].
enum Reader {
    Aplay(Process),
    Speakers(Playing),
}

pub(super) struct Output {
    epoll: Arc<Epoll>,
    reader: Reader,
    /// `None` once the last frame was written and the reader is draining.
    stdin: Option<File>,
    writable_wanted: bool,
}

impl Output {
    /// `speakers` is present exactly if the sound goes there.
    pub(super) fn spawn(
        epoll: &Arc<Epoll>,
        config: &Config,
        speakers: Option<&Speakers>,
    ) -> Result<Self, Error> {
        let (stdin, reader) = match &config.sink {
            Sink::Card { aplay, device } => {
                let mut child = output_command(config, aplay, device)
                    .spawn()
                    .map_err(|_| Error::OutputUnavailable)?;
                let stdin = child.stdin.take();
                let process = Process(Some(child));
                let stdin = OwnedFd::from(stdin.ok_or(Error::Internal)?);
                (File::from(stdin), Reader::Aplay(process))
            }
            Sink::Speakers(_) => {
                let speakers = speakers.ok_or(Error::Internal)?;
                let begun = speakers.begin().map_err(|_| Error::OutputUnavailable)?;
                (begun.0, Reader::Speakers(begun.1))
            }
        };
        set_nonblocking(&stdin).map_err(|_| Error::Internal)?;
        // Only latency depends on this; the kernel may refuse or round it.
        let _ = fcntl(&stdin, FcntlArg::F_SETPIPE_SZ(OUTPUT_PIPE_BYTES));
        epoll
            .add(&stdin, EpollEvent::new(EpollFlags::empty(), OUTPUT_TOKEN))
            .map_err(|_| Error::Internal)?;
        Ok(Self {
            epoll: Arc::clone(epoll),
            reader,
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

    /// Whether the reader is done with everything, after [`Self::finish_input`].
    pub(super) fn has_drained(&mut self) -> Result<bool, Error> {
        match &mut self.reader {
            Reader::Speakers(playing) => playing.is_done().map_err(|_| Error::OutputFailed),
            Reader::Aplay(process) => match process.exit_status() {
                Ok(None) => Ok(false),
                Ok(Some(status)) if status.success() => Ok(true),
                status => Err(output_error(status.ok().flatten())),
            },
        }
    }

    /// Why it takes no more sound. Its pipe closes a moment before its exit status is
    /// there, so this waits for that, but not for long. The music has stopped anyway.
    pub(super) fn failure(&mut self) -> Error {
        let Reader::Aplay(process) = &mut self.reader else {
            return Error::OutputFailed;
        };
        let end = Instant::now() + EXIT_LIMIT;
        loop {
            match process.exit_status() {
                Ok(None) if Instant::now() < end => thread::sleep(Duration::from_millis(1)),
                status => return output_error(status.ok().flatten()),
            }
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // Kill before closing input, or `aplay` could start draining. The
        // reader field drops first of the two; only epoll is cleared here.
        if let Some(stdin) = &self.stdin {
            let _ = self.epoll.delete(stdin);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::wait::waitpid;
    use std::os::unix::process::ExitStatusExt;

    /// No sound without the limits, and a name of its own for that.
    #[test]
    fn an_output_without_its_limits_has_its_own_error() {
        for (code, error) in [
            (124, Error::OutputLimits),
            (125, Error::OutputLimits),
            (126, Error::OutputUnavailable),
            (1, Error::OutputFailed),
            (0, Error::OutputFailed),
        ] {
            let status = ExitStatus::from_raw(code << 8);
            assert_eq!(output_error(Some(status)), error, "{code}");
        }
        let killed = ExitStatus::from_raw(Signal::SIGKILL as i32);
        assert_eq!(output_error(Some(killed)), Error::OutputFailed);
        assert_eq!(output_error(None), Error::OutputFailed);
        assert_eq!(Error::OutputLimits.category(), "output_limits");
    }

    /// What an ignored SIGCHLD causes: the child is gone before we wait.
    fn reaped_elsewhere() -> Process {
        let child = command(Path::new("/bin/true")).spawn().unwrap();
        let id = Pid::from_raw(i32::try_from(child.id()).unwrap());
        waitpid(id, None).unwrap();
        Process(Some(child))
    }

    #[test]
    fn a_child_reaped_elsewhere_is_an_error_and_is_forgotten() {
        let mut process = reaped_elsewhere();
        assert!(process.exit_status().is_err());
        assert!(process.0.is_none());
        drop(reaped_elsewhere());
    }
}
