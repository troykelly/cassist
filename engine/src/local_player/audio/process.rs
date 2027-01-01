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
    frames::Jump,
    speakers::{Playing, Speakers},
    Config, Error, Format, Limits, Sink, Trial,
};
use crate::local_player::confine;

pub(super) const OUTPUT_TOKEN: u64 = 1;
pub(super) const DECODER_TOKEN: u64 = 2;

/// Per allocation. The index of a 40 hour M4B needs more than 256 MiB.
const MAX_ALLOCATION: &str = "536870912";
/// Decoded before the wanted place in an MP3 and thrown away. A frame can need data of
/// frames before it. With 11 kHz, nine frames were needed, which last half a second. A
/// stream of tiny frames could need more. Its first moment would then be damaged, but not
/// at another place.
const MP3_RUN_IN_MS: u64 = 1_000;
const REAP_LIMIT: Duration = Duration::from_secs(1);
/// The same for a trial on a busy computer, where also ending takes its time.
const TRIAL_REAP_LIMIT: Duration = Duration::from_secs(3);
const LATER_REAP_LIMIT: Duration = Duration::from_secs(30);
/// Not in every system.
const NICE: &str = "/usr/bin/nice";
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

impl Process {
    /// Kills it with its whole group. `false` if nobody can tell whether it is gone.
    fn kill(&mut self) -> bool {
        let Some(child) = self.0.as_mut() else {
            return true;
        };
        let Ok(id) = i32::try_from(child.id()) else {
            return false;
        };
        let id = Pid::from_raw(id);
        // A child running or not yet reaped reserves its process group. If it
        // was reaped elsewhere (ignored SIGCHLD does that) signal nothing.
        let peek = WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT;
        if waitid(Id::Pid(id), peek) == Err(Errno::ECHILD) {
            self.0 = None;
            return false;
        }
        let _ = killpg(id, Signal::SIGKILL);
        let _ = child.kill();
        true
    }

    /// Whether it was reaped until `deadline`. Always looks once more after that: on a busy
    /// computer, this thread itself may have slept too long.
    fn reap(&mut self, deadline: Instant) -> bool {
        loop {
            let is_last = Instant::now() >= deadline;
            match self.0.as_mut().map(Child::try_wait) {
                None => return true,
                Some(Ok(None)) if is_last => return false,
                Some(Ok(None)) => thread::sleep(Duration::from_micros(500)),
                Some(Ok(Some(_))) => {
                    self.0 = None;
                    return true;
                }
                Some(Err(_)) => {
                    self.0 = None;
                    return false;
                }
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.0.is_none() || !self.kill() || self.reap(Instant::now() + REAP_LIMIT) {
            return;
        }
        let Some(mut child) = self.0.take() else {
            return;
        };
        // Killed, but stuck in an uninterruptible kernel call (failed disk or
        // sound driver). Reap it when the kernel lets go; do not block audio.
        let _ = thread::Builder::new()
            .name("local-player-reap".into())
            .spawn(move || child.wait());
    }
}

/// Whether all of them are gone. A decoder with its limits cannot start another process.
fn end_all(processes: &mut [Process], limit: Duration) -> bool {
    let mut gone = true;
    for process in processes.iter_mut() {
        gone &= process.kill();
    }
    let deadline = Instant::now() + limit;
    for process in processes {
        gone &= process.reap(deadline);
    }
    gone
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
/// Before the input, `-ss` seeks in the file. In an MP3, `ffmpeg` then reads the header of
/// every frame up to there, which is exact. Never add `-usetoc` or `-fflags +fastseek`:
/// with the table or an estimate it lands minutes away. After the input, `-ss` decodes and
/// discards: for MP3 the last second, so that the sound is whole from its first sample.
///
/// With a `jump`, it begins to read at that frame of an MP3 instead, and reads nothing before.
pub(super) fn decoder_command(
    ffmpeg: &Path,
    file: &File,
    format: Format,
    position_ms: u64,
    jump: Option<Jump>,
) -> io::Result<Command> {
    with_decoder_arguments(command(ffmpeg), file, format, position_ms, jump)
}

/// This very program, to start a helper.
fn launcher() -> Command {
    command(Path::new(confine::THIS_PROGRAM))
}

/// The same with the lowest priority, for what must not disturb the music. `nice` becomes
/// the launcher, so the process number and the parent stay the same.
fn gentle_launcher() -> io::Result<Command> {
    if !Path::new(NICE).exists() {
        return Ok(launcher());
    }
    let mut nice = command(Path::new(NICE));
    // There, the usual path would mean `nice` itself, and the file may have been replaced.
    // No descriptor for it is left open for other programs this way.
    nice.args(["-n", "19", "/proc/self/fd/2"])
        .stderr(File::open(confine::THIS_PROGRAM)?);
    Ok(nice)
}

/// The same with the limits of `confine`, by way of this very program.
fn confined_decoder_command(
    launcher: Command,
    ffmpeg: &Path,
    lifelines: &[RawFd],
    file: &File,
    format: Format,
    position_ms: u64,
    jump: Option<Jump>,
) -> io::Result<Command> {
    let mut command = launcher;
    command
        .args(confine::arguments(confine::DECODER, lifelines))
        .arg(ffmpeg);
    with_decoder_arguments(command, file, format, position_ms, jump)
}

/// Decodes a moment of silence in every format, with limits, before there is any music.
/// Blocks for twice `limit` and a few seconds at most.
pub(crate) fn try_limits(ffmpeg: &Path, limit: Duration) -> Trial {
    let start = || Ok(launcher());
    run_trial(ffmpeg, start, limit, TRIAL_REAP_LIMIT, &|| false)
}

/// The same beside the music. `give_up` is asked all the time.
pub(crate) fn try_limits_again(
    ffmpeg: &Path,
    limit: Duration,
    give_up: &dyn Fn() -> bool,
) -> Trial {
    run_trial(ffmpeg, gentle_launcher, limit, LATER_REAP_LIMIT, give_up)
}

fn run_trial(
    ffmpeg: &Path,
    launcher: impl Fn() -> io::Result<Command>,
    limit: Duration,
    reap_limit: Duration,
    give_up: &dyn Fn() -> bool,
) -> Trial {
    let end = Instant::now() + limit;
    let shown = decode_samples(
        ffmpeg,
        &launcher,
        &|| Instant::now() >= end || give_up(),
        reap_limit,
    );
    if shown == Trial::Work || give_up() {
        return shown;
    }
    let end = Instant::now() + limit;
    match is_not_possible(
        &launcher,
        &|| Instant::now() >= end || give_up(),
        reap_limit,
    ) {
        Some(true) => Trial::NotPossible,
        Some(false) => shown,
        None => Trial::Unclear,
    }
}

/// Asks the launcher alone, so that no exit status of `ffmpeg` can look like this. `None` if
/// it may still be there.
fn is_not_possible(
    launcher: impl Fn() -> io::Result<Command>,
    is_over: &dyn Fn() -> bool,
    reap_limit: Duration,
) -> Option<bool> {
    // No program, so this ends at the latest when it should be started.
    let child = launcher().and_then(|mut launcher| {
        launcher
            .args(confine::arguments(confine::DECODER, &[]))
            .arg("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
    });
    let Ok(child) = child else {
        return Some(false);
    };
    let mut process = Process(Some(child));
    while !is_over() {
        match process.exit_status() {
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Ok(Some(status)) => return Some(confine::is_not_possible(status)),
            Err(_) => return None,
        }
    }
    end_all(std::slice::from_mut(&mut process), reap_limit).then_some(false)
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

/// Never says `NotPossible`.
fn decode_samples(
    ffmpeg: &Path,
    launcher: impl Fn() -> io::Result<Command>,
    is_over: &dyn Fn() -> bool,
    reap_limit: Duration,
) -> Trial {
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
        let child = confined_decoder_command(launcher()?, ffmpeg, &[], &input, format, 0, None)?
            .stdout(decoded.try_clone()?)
            .spawn()?;
        Ok((Process(Some(child)), decoded))
    };
    // All at once, as each of them mostly waits. After a failure, whatever is left is killed.
    let running = SAMPLES
        .into_iter()
        .map(start)
        .collect::<Result<Vec<_>, _>>();
    let Ok(running) = running else {
        return Trial::Unclear;
    };
    let (mut running, mut decoded): (Vec<_>, Vec<_>) = running.into_iter().unzip();
    while !is_over() {
        for index in (0..running.len()).rev() {
            let has_audio = || decoded[index].metadata().is_ok_and(|file| file.len() > 0);
            match running[index].exit_status() {
                Ok(None) => {}
                Ok(Some(status)) if status.success() && has_audio() => {
                    running.swap_remove(index);
                    decoded.swap_remove(index);
                }
                _ => return Trial::Unclear,
            }
        }
        if running.is_empty() {
            return Trial::Work;
        }
        thread::sleep(Duration::from_millis(5));
    }
    match end_all(&mut running, reap_limit) {
        true => Trial::Slow,
        false => Trial::Unclear,
    }
}

fn with_decoder_arguments(
    mut command: Command,
    file: &File,
    format: Format,
    position_ms: u64,
    jump: Option<Jump>,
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
    let discarded_ms = match format {
        Format::Mp3 => position_ms.min(MP3_RUN_IN_MS),
        _ => 0,
    };
    let seek = |ms: u64| {
        let position = || format!("{}.{:03}", ms / 1000, ms % 1000);
        (ms > 0).then(|| ["-ss".to_owned(), position()])
    };
    let mut length = None;
    let (before_input, output_seek) = match jump {
        Some(Jump {
            byte,
            discard_us,
            length_us,
        }) => {
            // The decoder does not see the header that states where the sound ends.
            length = length_us.map(|us| ["-t".to_owned(), format!("{us}us")]);
            (
                Some(["-skip_initial_bytes".to_owned(), byte.to_string()]),
                Some(["-ss".to_owned(), format!("{discard_us}us")]),
            )
        }
        None => (seek(position_ms - discarded_ms), seek(discarded_ms)),
    };
    // Behind the last frame there can be bytes that are no sound. A seek past the end decodes
    // only those, which is the end of the file and no failure.
    let tolerance =
        (format == Format::Mp3 && before_input.is_some()).then_some(["-max_error_rate", "1"]);
    command
        .stdin(Stdio::from(file.try_clone()?))
        .stdout(Stdio::piped())
        .args(["-nostdin", "-hide_banner", "-loglevel", "quiet"])
        .args(["-max_alloc", MAX_ALLOCATION, "-timelimit", "3600"])
        .args(["-filter_threads", "1", "-threads", "1"])
        .args(["-protocol_whitelist", "file", "-codec_whitelist", codecs])
        .args(["-max_streams", "32", "-probesize", "5000000"])
        .args(["-analyzeduration", "5000000", "-vn", "-sn", "-dn"])
        .args(tolerance.into_iter().flatten())
        .args(["-f", demuxer])
        .args(before_input.into_iter().flatten())
        .args(["-i", "file:/proc/self/fd/0"])
        .args(output_seek.into_iter().flatten())
        .args(length.into_iter().flatten())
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
            confined_decoder_command(
                launcher(),
                &config.ffmpeg,
                &lifelines,
                file,
                format,
                position_ms,
                None,
            )
        } else {
            decoder_command(&config.ffmpeg, file, format, position_ms, None)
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
    /// The next write offers at most this many bytes, then the limit is gone.
    #[cfg(test)]
    restrict_once: Option<usize>,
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
            #[cfg(test)]
            restrict_once: None,
        })
    }

    /// Makes one later write offer fewer bytes than it has. Production writes
    /// are unchanged: the kernel still decides how many of those it accepts.
    #[cfg(test)]
    pub(super) fn restrict_next_write(&mut self, bytes: usize) {
        self.restrict_once = Some(bytes);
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
        let mut accepted = bytes.len();
        #[cfg(test)]
        if let Some(limit) = self.restrict_once.take() {
            // One real nonblocking write, not a pretended short count. At
            // PIPE_BUF the kernel otherwise accepts the whole block.
            accepted = accepted.min(limit);
        }
        self.stdin
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .write(&bytes[..accepted])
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

    /// A real decoder gives the same sound if it decodes everything, only a minute later.
    #[test]
    fn only_the_last_second_before_a_place_in_an_mp3_is_decoded() {
        let file = File::open("/dev/null").unwrap();
        let seeks = |format, position_ms| {
            let command = decoder_command(Path::new("/x"), &file, format, position_ms, None);
            let command = command.unwrap();
            let args: Vec<_> = command
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect();
            for guess in ["-usetoc", "-fflags", "-seek2any", "-noaccurate_seek"] {
                assert!(!args.contains(&guess), "{guess}");
            }
            let input = args.iter().position(|arg| *arg == "-i").unwrap();
            let seek = |args: &[&str]| {
                let at = args.iter().position(|arg| *arg == "-ss")?;
                Some(args[at + 1].to_owned())
            };
            (seek(&args[..input]), seek(&args[input..]))
        };
        let some = |text: &str| Some(text.to_owned());
        for (position_ms, before, after) in [
            (0, None, None),
            (400, None, some("0.400")),
            (1_000, None, some("1.000")),
            (1_001, some("0.001"), some("1.000")),
            (35_400_337, some("35399.337"), some("1.000")),
        ] {
            assert_eq!(seeks(Format::Mp3, position_ms), (before, after));
        }
        for format in [Format::Flac, Format::Mp4, Format::Aac, Format::Wav] {
            assert_eq!(seeks(format, 400), (some("0.400"), None));
        }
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
