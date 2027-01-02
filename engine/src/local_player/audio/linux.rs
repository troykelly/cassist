// SPDX-License-Identifier: Apache-2.0
//! Player handle and the single owner thread behind it.

use std::{
    fs::File,
    io::{self, Read},
    num::{NonZeroU32, NonZeroUsize},
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use nix::{
    errno::Errno,
    sys::{
        epoll::{Epoll, EpollCreateFlags, EpollEvent, EpollFlags, EpollTimeout},
        eventfd::{EfdFlags, EventFd},
    },
};

use super::{
    anchor::Anchor,
    board::{Board, Changes, View},
    handover::{Command, Completion, Handover, Place, Refused, Taken},
    length,
    process::{Decoder, Output, DECODER_TOKEN, OUTPUT_TOKEN},
    queue::Queue,
    speakers::Speakers,
    Config, Error, Folder, Format, Modes, Opener, Origin, Percent, QueueStatus, Repeat, Sink,
    State, Status, Tags, Track, VolumeFrom,
};
use crate::{
    session::{Limits, Session},
    sleep_timer::TimerId,
    ContentEpoch, Input,
};

const WAKE_TOKEN: u64 = 0;
pub(super) const SAMPLE_RATE: u32 = 48_000;
const FRAMES_PER_MS: u64 = SAMPLE_RATE as u64 / 1000;
const CHANNELS: usize = 2;
/// 21 ms. As S16 stereo this is exactly one 4 KiB pipe write.
const BLOCK_FRAMES: usize = 1024;
const BLOCK_SAMPLES: usize = BLOCK_FRAMES * CHANNELS;
const DECODED_FRAME_BYTES: usize = CHANNELS * size_of::<f32>();
/// 170 ms of decoded audio, besides what the decoder's own pipe holds.
const DECODED_BYTES: usize = 64 * 1024;
const REFILL_BYTES: usize = 16 * 1024;
/// Blocks written before looking at commands again.
const BLOCKS_PER_TURN: usize = 8;

/// Wait for the owner thread to end when the player is dropped.
const END_LIMIT: Duration = Duration::from_secs(4);
const DECODER_EXIT_LIMIT: Duration = Duration::from_secs(2);
const DRAIN_LIMIT: Duration = Duration::from_secs(5);
/// A round of a repeated file or folder with less sound than this lasts as long all the same.
/// Otherwise files with hardly any sound would start decoders without a pause.
const LEAST_ROUND: Duration = Duration::from_secs(1);
/// Rendering may run ahead of its speed limit by this much, to fill buffers.
const BURST: Duration = Duration::from_secs(1);
/// An MP3 seek reads everything before its target, which takes time on slow storage. It is
/// expected to manage at least this multiple of real time.
const SEEK_READ_SPEED: u32 = 20;
/// Seven days: longer than any real track.
pub(in crate::local_player) const MAX_POSITION_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// `previous` later than this into a track goes back to its start.
const RESTART_FRAMES: u64 = 3 * SAMPLE_RATE as u64;
/// Threads opening files, counting those given up on while storage hangs. A
/// stuck folder leaves room for others, but not without limit.
const MAX_OPENERS: usize = 4;
/// The same for threads reading the length of a file. With none to spare, the
/// length stays unknown until one of them ends.
const MAX_MEASURERS: usize = 4;
/// Only while a child is known to be finishing, never while playing or idle.
const EXIT_POLL: Duration = Duration::from_millis(5);
/// How often to look at time limits before an output gets its first sound. The sound
/// itself, a file that was opened and every command wake the owner at once.
const FIRST_SOUND_POLL: Duration = Duration::from_millis(50);

/// Limits that tests shorten, or lengthen to rule out scheduling effects.
#[derive(Clone, Copy)]
pub(super) struct Timing {
    /// Wait for a late decoder before inserting silence. Well below what the
    /// output pipe and ALSA hold.
    pub(super) grace: Duration,
    /// The decoder delivers nothing although its audio is needed, or the
    /// library does not open the next track.
    pub(super) decoder_stall: Duration,
    /// Added for the first audio after a seek, to find the position.
    pub(super) seek_allowance: Duration,
    /// Most that the first audio may take in any case.
    pub(super) first_audio_limit: Duration,
    /// The output accepts nothing.
    pub(super) output_stall: Duration,
    /// Multiple of real time. A sound card is slower; a device that does not
    /// pace at all, such as `null`, must not keep the processor busy.
    pub(super) speed: u32,
    /// Most that the position may differ from real time without a notice.
    pub(super) clock_break: Duration,
    /// Looks at a decoder only once it has exited. Its end is then always
    /// noticed by `next_block`, never by an event before `prepare`.
    #[cfg(test)]
    pub(super) late_look: bool,
    /// Lengths are not read while this is set.
    #[cfg(test)]
    pub(super) hold_lengths: Option<&'static std::sync::atomic::AtomicBool>,
    /// Seconds by which the position is compared with a later time.
    #[cfg(test)]
    pub(super) clock_ahead: Option<&'static std::sync::atomic::AtomicU64>,
    /// Publish only this many frames of the first decoded block in a test.
    #[cfg(test)]
    pub(super) terminal_prefix: Option<u64>,
    /// The first nonblocking output write offers only this many bytes.
    #[cfg(test)]
    pub(super) short_write: Option<usize>,
}

impl Timing {
    pub(super) const NORMAL: Self = Self {
        grace: Duration::from_millis(40),
        decoder_stall: Duration::from_secs(15),
        seek_allowance: Duration::from_secs(15),
        first_audio_limit: Duration::from_secs(5 * 60),
        output_stall: Duration::from_secs(10),
        speed: 2,
        clock_break: Duration::from_secs(1),
        #[cfg(test)]
        late_look: false,
        #[cfg(test)]
        hold_lengths: None,
        #[cfg(test)]
        clock_ahead: None,
        #[cfg(test)]
        terminal_prefix: None,
        #[cfg(test)]
        short_write: None,
    };

    #[cfg(test)]
    fn moved_forward(self, now: Instant) -> Instant {
        self.clock_ahead.map_or(now, |seconds| {
            now + Duration::from_secs(seconds.load(std::sync::atomic::Ordering::SeqCst))
        })
    }

    /// How long the first audio may take when starting at `position_ms`.
    pub(super) fn first_audio(self, format: Format, position_ms: u64) -> Duration {
        let mut limit = self.decoder_stall;
        if position_ms > 0 {
            limit += self.seek_allowance;
            if format == Format::Mp3 {
                limit += Duration::from_millis(position_ms) / SEEK_READ_SPEED;
            }
        }
        limit.min(self.first_audio_limit)
    }
}

/// Handle to the owner thread. Dropping it stops playback and reaps children.
pub(in crate::local_player) struct Player {
    handover: Arc<Handover>,
    board: Arc<Board>,
    finished: Receiver<()>,
    owner: Option<JoinHandle<()>>,
}

impl Player {
    /// Starts an idle owner. Tools are first looked for by `play`.
    pub(in crate::local_player) fn start(config: Config, opener: Opener) -> Result<Self, Error> {
        Self::start_with(config, opener, Timing::NORMAL)
    }

    pub(super) fn start_with(
        config: Config,
        opener: Opener,
        timing: Timing,
    ) -> Result<Self, Error> {
        let speakers = match &config.sink {
            Sink::Card { device, .. } if device == "hw" || device.starts_with("hw:") => {
                return Err(Error::UnsupportedDevice);
            }
            Sink::Card { .. } => None,
            Sink::Speakers(address) => Some(Speakers::start(*address)?),
        };
        let epoll = Epoll::new(EpollCreateFlags::EPOLL_CLOEXEC).map_err(|_| Error::Unavailable)?;
        let wake = EventFd::from_flags(EfdFlags::EFD_CLOEXEC | EfdFlags::EFD_NONBLOCK)
            .map_err(|_| Error::Unavailable)?;
        epoll
            .add(&wake, EpollEvent::new(EpollFlags::EPOLLIN, WAKE_TOKEN))
            .map_err(|_| Error::Unavailable)?;
        let wake = Arc::new(wake);
        let board = Arc::new(Board::new());
        let now = Instant::now();
        let handover = Arc::new(Handover::new(Arc::clone(&wake)));
        let (finish, finished) = mpsc::sync_channel::<()>(0);
        let owner = Owner {
            session: Session::new(limits(), 0).map_err(|_| Error::Internal)?,
            config,
            timing,
            paced: now.checked_sub(BURST).unwrap_or(now),
            epoll: Arc::new(epoll),
            wake,
            handover: Arc::clone(&handover),
            board: Arc::clone(&board),
            instances: 0,
            sleep: None,
            anchor: Anchor { at: now, frame: 0 },
            measured: 0,
            measurers: Arc::new(()),
            active: None,
            speakers,
            modes: Modes::default(),
            round: (now, 0),
            opener,
            queue: None,
            opening: None,
            openers: Arc::new(()),
            prepared: None,
            start_ms: 0,
            decoded: Decoded::new(),
            block: Block::new(),
        };
        let owner = thread::Builder::new()
            .name("local-player".into())
            .spawn(move || {
                // Dropped last, after the owner has reaped both children.
                let _finish = finish;
                owner.run();
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            handover,
            board,
            finished,
            owner: Some(owner),
        })
    }

    /// Never waits: the command is taken in this step, or not at all.
    pub(in crate::local_player) fn hand_over(
        &self,
        command: Command,
    ) -> Result<Completion, Refused> {
        self.handover.hand_over(command)
    }

    #[cfg(test)]
    pub(super) fn poison_handover(&self) {
        self.handover.poison();
    }

    /// Subscribe before reading the status that the first wait starts from.
    pub(in crate::local_player) fn changes(&self) -> Changes {
        self.board.subscribe()
    }

    /// The owner thread has ended, although this handle still exists.
    pub(in crate::local_player) fn has_ended(&self) -> bool {
        self.board.has_ended()
    }

    #[cfg(test)]
    pub(super) fn stopped_publications(&self) -> usize {
        self.board.lock().stopped_publications
    }

    pub(in crate::local_player) fn status(&self) -> Status {
        self.board.status(FRAMES_PER_MS)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let dropped = self.handover.close();
        // Now, because the owner may be stuck and never say so itself.
        self.board.end();
        if !dropped.is_empty() {
            let _ = thread::Builder::new()
                .name("local-player-drop".into())
                .spawn(move || drop(dropped));
        }
        if self.finished.recv_timeout(END_LIMIT) == Err(RecvTimeoutError::Disconnected) {
            if let Some(owner) = self.owner.take() {
                let _ = owner.join();
            }
        }
    }
}

struct AcceptedSleep {
    /// Programme session that accepted the timer. A replacement session is not this one.
    owner: crate::session::SessionId,
    timer: TimerId,
}

fn sleep_error(error: crate::session::Error) -> Error {
    match error {
        crate::session::Error::Timer(crate::sleep_timer::Error::StaleTimer) => Error::SleepStale,
        crate::session::Error::Timer(crate::sleep_timer::Error::InvalidDeadline) => {
            Error::SleepRefused
        }
        crate::session::Error::WrongOwner | crate::session::Error::Ended => Error::TrackChanged,
        crate::session::Error::NotLive => Error::NotActive,
        _ => Error::Internal,
    }
}

fn limits() -> Limits {
    const ONE: NonZeroU32 = NonZeroU32::MIN;
    Limits {
        programme: crate::Config {
            sample_rate: NonZeroU32::new(SAMPLE_RATE).expect("nonzero"),
            channels: NonZeroUsize::new(CHANNELS).expect("nonzero"),
            max_block_frames: NonZeroUsize::new(BLOCK_FRAMES).expect("nonzero"),
            history_blocks: NonZeroUsize::MIN,
            max_receivers: NonZeroUsize::MIN,
        },
        // Sleep fades across 20 ms, and a cancel restores across the same 20 ms.
        max_fade_frames: NonZeroU32::new(20 * SAMPLE_RATE / 1000).expect("fade"),
        recovery_frames: NonZeroU32::new(20 * SAMPLE_RATE / 1000).expect("fade"),
        max_announcements: NonZeroUsize::MIN,
        max_clip_frames: NonZeroUsize::MIN,
        attack_frames: ONE,
        release_frames: ONE,
    }
}

/// Bounded f32le bytes read from the current decoder.
struct Decoded {
    bytes: Box<[u8]>,
    start: usize,
    end: usize,
}

impl Decoded {
    fn new() -> Self {
        Self {
            bytes: vec![0; DECODED_BYTES].into_boxed_slice(),
            start: 0,
            end: 0,
        }
    }

    fn clear(&mut self) {
        self.start = 0;
        self.end = 0;
    }

    fn frames(&self) -> usize {
        (self.end - self.start) / DECODED_FRAME_BYTES
    }

    fn free(&self) -> usize {
        self.bytes.len() - (self.end - self.start)
    }

    /// Returns `true` at end of input, `false` when full or nothing is ready.
    fn fill(&mut self, source: &mut impl Read) -> io::Result<bool> {
        self.bytes.copy_within(self.start..self.end, 0);
        self.end -= self.start;
        self.start = 0;
        while self.end < self.bytes.len() {
            match source.read(&mut self.bytes[self.end..]) {
                Ok(0) => return Ok(true),
                Ok(count) => self.end += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }

    fn take(&mut self, samples: &mut [f32]) {
        let (raw, _) = self.bytes[self.start..self.end].as_chunks::<{ size_of::<f32>() }>();
        for (sample, raw) in samples.iter_mut().zip(raw) {
            *sample = f32::from_le_bytes(*raw);
        }
        self.start += size_of_val(samples);
    }
}

/// Scratch space for one block, and its S16LE bytes not yet written. A block
/// once rendered is always written whole, which keeps the stream frame-aligned.
struct Block {
    content: Box<[f32]>,
    rendered: Box<[f32]>,
    bytes: Box<[u8]>,
    written: usize,
    end: usize,
    /// Of the last sample, and the one to reach by the end of the next block. Exactly
    /// 1 at full volume, which leaves every sample as it is.
    gain: f32,
    wanted: f32,
}

impl Block {
    fn new() -> Self {
        Self {
            content: vec![0.0; BLOCK_SAMPLES].into_boxed_slice(),
            rendered: vec![0.0; BLOCK_SAMPLES].into_boxed_slice(),
            bytes: vec![0; BLOCK_SAMPLES * size_of::<i16>()].into_boxed_slice(),
            written: 0,
            end: 0,
            gain: 1.0,
            wanted: 1.0,
        }
    }

    /// Hearing is not linear, so half of the way must not be half of the amplitude.
    fn set_volume(&mut self, percent: Percent) {
        self.wanted = (f32::from(percent.get()) / 100.0).powi(3);
    }

    fn pending(&self) -> &[u8] {
        &self.bytes[self.written..self.end]
    }

    fn clear(&mut self) {
        self.written = 0;
        self.end = 0;
    }

    fn encode(&mut self, samples: usize) {
        if self.gain != 1.0 || self.wanted != 1.0 {
            // Evenly over the block, or a change would click.
            let step = (self.wanted - self.gain) / (samples / CHANNELS) as f32;
            let (frames, _) = self.rendered[..samples].as_chunks_mut::<CHANNELS>();
            for frame in frames {
                self.gain += step;
                frame.iter_mut().for_each(|sample| *sample *= self.gain);
            }
            self.gain = self.wanted;
        }
        let (raw, _) = self.bytes.as_chunks_mut::<{ size_of::<i16>() }>();
        for (sample, raw) in self.rendered[..samples].iter().zip(raw) {
            // The cast saturates, and maps NaN to silence.
            *raw = ((sample * 32_768.0).round() as i16).to_le_bytes();
        }
        self.written = 0;
        self.end = samples * size_of::<i16>();
    }
}

/// Playing, but the decoder has less than one block ready.
struct Starved {
    since: Instant,
    /// Since when nothing at all has arrived.
    silent: Instant,
    /// The part block left over was played, and silence has begun.
    flushed: bool,
}

/// The output, kept from one track to the next, and what feeds it.
struct Active {
    paused: bool,
    output: Output,
    /// The output has been given something to play.
    fed: bool,
    draining: Option<Instant>,
    blocked: Option<Instant>,
    /// `None` while a track of a folder is being opened with none before it.
    source: Option<Source>,
    /// Since when there has been no track to play from.
    gap: Option<Instant>,
}

struct Source {
    track: Track,
    epoch: ContentEpoch,
    next_frame: u64,
    decoder: Decoder,
    decoder_ended: Option<Instant>,
    decoder_limit: Duration,
    starved: Option<Starved>,
    /// All of it was rendered. It stays until the next track replaces it.
    finished: bool,
}

/// Dropping this gives the file up: a late answer has nowhere to go.
struct Opening {
    index: usize,
    since: Instant,
    answer: Receiver<Result<Track, &'static str>>,
}

/// Held by a thread that reads a length. However it ends, it frees its slot and
/// then wakes the owner, in that order, so that the owner finds the slot free.
struct Measuring {
    slot: Option<Arc<()>>,
    wake: Arc<EventFd>,
}

impl Drop for Measuring {
    fn drop(&mut self) {
        drop(self.slot.take());
        let _ = self.wake.write(1);
    }
}

/// The next track, its decoder filling only its own pipe until it is needed.
struct Prepared {
    index: usize,
    track: Track,
    decoder: Decoder,
    start_ms: u64,
}

enum Next {
    Ready,
    /// Nothing to write until the decoder acts or this time passes.
    Wait(Duration),
    /// The next track took over, or playback failed. Nothing was rendered.
    Changed,
    Finished,
}

struct Owner {
    session: Session,
    config: Config,
    timing: Timing,
    /// When everything rendered so far ends at the maximum speed.
    paced: Instant,
    epoll: Arc<Epoll>,
    wake: Arc<EventFd>,
    handover: Arc<Handover>,
    board: Arc<Board>,
    /// Playbacks begun so far; the number of the latest one.
    instances: u64,
    /// The timer accepted for one playback. Gone when that playback is replaced.
    sleep: Option<AcceptedSleep>,
    /// What the position is compared with. Set whenever a playback begins, and
    /// with every seek, pause, resume and break.
    anchor: Anchor,
    /// The latest playback whose length was looked for, or 0.
    measured: u64,
    /// Shared with every thread that is reading a length, to count them.
    measurers: Arc<()>,
    active: Option<Active>,
    /// They hear one stream for as long as the player runs.
    speakers: Option<Speakers>,
    modes: Modes,
    /// When the present round of a repeated file or folder began, and the frames of sound in it.
    round: (Instant, u64),
    opener: Opener,
    /// Only while a folder is playing, and then `active` is present too.
    queue: Option<Queue>,
    opening: Option<Opening>,
    /// Shared with every thread that is opening a file, to count them.
    openers: Arc<()>,
    prepared: Option<Prepared>,
    /// Where a track still being opened is to start.
    start_ms: u64,
    decoded: Decoded,
    block: Block,
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.active = None;
        self.speakers = None;
        if thread::panicking() {
            self.board.update(|shown| {
                shown.view.state = State::Failed;
                shown.view.error = Some(Error::Internal);
            });
        }
        // Last, so that those who wait for a command behind this one find the
        // final status.
        let dropped = self.handover.close();
        self.board.end();
        // Closing their files may never return, so nothing comes after this.
        drop(dropped);
    }
}

impl Owner {
    fn run(mut self) {
        let mut timeout = None;
        loop {
            let mut events = [EpollEvent::empty(); 3];
            let count = match self.epoll.wait(&mut events, epoll_timeout(timeout)) {
                Ok(count) => count,
                Err(Errno::EINTR) => 0,
                Err(_) => {
                    self.fail(Error::Internal);
                    return;
                }
            };
            // Child events first: a command may replace the child they concern.
            let mut woken = false;
            for event in &events[..count] {
                match event.data() {
                    WAKE_TOKEN => woken = true,
                    OUTPUT_TOKEN => self.output_event(event.events()),
                    DECODER_TOKEN if !self.render_ended() => {
                        if let Err(error) = self.fill() {
                            self.trouble(error);
                        }
                    }
                    _ => {}
                }
            }
            if woken {
                // Reset the counter before emptying the queue, not after.
                let _ = self.wake.read();
                // A thread that reads lengths may have ended.
                self.measure();
                loop {
                    match self.handover.take() {
                        Taken::Next(Place { command, answer }) => {
                            let result = self.handle(command);
                            answer.send_replace(Some(result));
                        }
                        Taken::Nothing => break,
                        Taken::Closed => return,
                        Taken::Broken => {
                            self.fail(Error::Internal);
                            return;
                        }
                    }
                }
            }
            timeout = match self.advance() {
                Ok(timeout) => timeout,
                Err(error) => {
                    if self.render_ended() {
                        self.fail(error);
                    } else {
                        self.trouble(error);
                    }
                    // Go straight on to the next track, if there is one.
                    self.active.is_some().then_some(Duration::ZERO)
                }
            };
            let limits = &self.config.helpers.limits;
            let is_opening = self.is_opening();
            limits
                .opening
                .store(is_opening, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Whether music is wanted, but its decoder has given nothing yet, or the next track of a
    /// folder is being opened. A pause can last, so then only the opening of a file counts.
    fn is_opening(&self) -> bool {
        let is_waiting = |source: &Source| source.decoder_ended.is_none();
        let waits = self.active.as_ref().is_some_and(|active| {
            let is_empty = self.decoded.frames() == 0;
            let waits = is_empty && active.source.as_ref().is_none_or(is_waiting);
            !active.paused && (waits || self.prepared.is_some())
        });
        waits || self.opening.is_some()
    }

    /// 20 ms at 48 kHz. It fits in one rendered block and in `max_fade_frames`.
    const SLEEP_FADE: NonZeroU32 = NonZeroU32::new(960).expect("fade");

    /// The deadline is programme frames after the current frontier, not a file
    /// position and not wall time. `instance` was read when the request was
    /// accepted. A playback that has since been replaced is not scheduled.
    fn sleep(&mut self, after_ms: u64, instance: u64) -> Result<u64, Error> {
        // Failure keeps the shown instance and clears `active`. Stop clears both.
        if self.active.is_none() {
            return Err(Error::NothingPlaying);
        }
        if self.board.lock().view.instance != Some(instance) {
            return Err(Error::TrackChanged);
        }
        let frames = after_ms
            .checked_mul(FRAMES_PER_MS)
            .ok_or(Error::SleepRefused)?;
        let deadline = self
            .session
            .head()
            .checked_add(frames)
            .ok_or(Error::SleepRefused)?;
        // The only fade that fits under the cap needs a start at or after head.
        if deadline.checked_sub(u64::from(Self::SLEEP_FADE.get())) < Some(self.session.head()) {
            return Err(Error::SleepRefused);
        }
        let owner = self.session.id();
        // `schedule` keeps the previous plan when the new deadline is refused,
        // including while recovery from that plan is still running. Do not
        // cancel first. On success the old plan is already gone, so only the
        // stored id is replaced.
        let timer = self
            .session
            .schedule(owner, deadline, Self::SLEEP_FADE, None)
            .map_err(sleep_error)?;
        let generation = timer.get();
        self.sleep = Some(AcceptedSleep { owner, timer });
        Ok(generation)
    }

    fn cancel_sleep(&mut self, timer: u64, instance: u64) -> Result<(), Error> {
        if self.active.is_none() {
            return Err(Error::NothingPlaying);
        }
        if self.board.lock().view.instance != Some(instance) {
            return Err(Error::TrackChanged);
        }
        let Some(accepted) = self.sleep.as_ref() else {
            return Err(Error::SleepStale);
        };
        if accepted.timer.get() != timer {
            return Err(Error::SleepStale);
        }
        if accepted.owner != self.session.id() {
            return self.drop_sleep(Error::TrackChanged);
        }
        let accepted = self.sleep.take().expect("just checked");
        self.session
            .cancel_timer(accepted.owner, accepted.timer)
            .map_err(sleep_error)?;
        Ok(())
    }

    fn set_volume(&mut self, percent: Percent, from: VolumeFrom) {
        self.block.set_volume(percent);
        if self.active.is_none() {
            // Nothing is heard that could click.
            self.block.gain = self.block.wanted;
        }
        self.board.update(|shown| {
            shown.view.volume = percent;
            shown.view.volume_from = from;
        });
    }

    fn handle(&mut self, command: Command) -> Result<Option<u64>, Error> {
        match command {
            Command::Play(track) => {
                self.play(track);
                Ok(None)
            }
            Command::PlayFolder(folder) => {
                self.play_folder(folder);
                Ok(None)
            }
            Command::Next => self.next().map(|()| None),
            Command::Previous => self.previous().map(|()| None),
            Command::Pause => self.set_paused(true).map(|()| None),
            Command::Resume => self.set_paused(false).map(|()| None),
            Command::Stop => {
                self.stop();
                Ok(None)
            }
            Command::Seek {
                position_ms,
                instance,
            } => self.seek(position_ms, instance).map(|()| None),
            Command::Volume(percent) => {
                self.set_volume(percent, VolumeFrom::Choice);
                Ok(None)
            }
            Command::StartVolume(percent, from) => {
                self.set_volume(percent, from);
                Ok(None)
            }
            Command::Sleep { after_ms, instance } => self.sleep(after_ms, instance).map(Some),
            Command::CancelSleep { timer, instance } => {
                self.cancel_sleep(timer, instance).map(|()| None)
            }
            Command::Repeat(repeat) => {
                self.set_modes(Modes {
                    repeat,
                    ..self.modes
                });
                Ok(None)
            }
            Command::Shuffle(shuffle) => {
                self.set_modes(Modes {
                    shuffle,
                    ..self.modes
                });
                Ok(None)
            }
            #[cfg(test)]
            Command::Hold { running, release } => {
                let _ = running.send(());
                let _ = release.recv();
                Ok(None)
            }
            #[cfg(test)]
            Command::Panic => panic!("ends the owner on purpose"),
        }
    }

    fn play(&mut self, track: Track) {
        self.end_sleep();
        // Recovery would fade this playback. A transparent timer needs no new
        // session. Automatic advance does not come through here.
        if !self.session.timer_transparent() && self.retire_session().is_err() {
            return;
        }
        self.forget_queue();
        self.show(&track.label, None, 0);
        let old = self.active.take();
        if let Err(error) = self
            .begin_output(false, old)
            .and_then(|()| self.begin(track, 0))
        {
            self.fail(error);
        }
    }

    fn play_folder(&mut self, folder: Folder) {
        self.end_sleep();
        if !self.session.timer_transparent() && self.retire_session().is_err() {
            return;
        }
        self.forget_queue();
        let (_, start_ms) = folder.start;
        let queue = Queue::new(folder, self.modes);
        self.start_ms = start_ms;
        let label = queue.label(queue.current);
        self.show(&label, Some(queue.status()), start_ms);
        self.queue = Some(queue);
        let old = self.active.take();
        if let Err(error) = self.begin_output(false, old) {
            self.fail(error);
        }
    }

    /// Starts `status` afresh for a new file or folder.
    fn show(&mut self, label: &str, queue: Option<QueueStatus>, start_ms: u64) {
        self.round = (Instant::now(), 0);
        let start_frame = start_ms * FRAMES_PER_MS;
        let instance = self.new_instance(start_frame);
        self.board.update(|shown| {
            shown.view = View {
                state: State::Playing,
                track: Some(label.to_owned()),
                instance,
                seeks: shown.view.seeks,
                volume: shown.view.volume,
                volume_from: shown.view.volume_from,
                modes: shown.view.modes,
                clock_breaks: shown.view.clock_breaks,
                queue,
                ..View::STOPPED
            };
            shown.frame = start_frame;
        });
    }

    /// Call whenever another playback becomes the one that `status` shows, with
    /// the position it starts from.
    fn new_instance(&mut self, frame: u64) -> Option<u64> {
        self.instances += 1;
        self.set_anchor(frame);
        Some(self.instances)
    }

    /// Cancels the timer on this session, then forgets it. The next session
    /// cannot inherit it. A session that has already ended has nothing to cancel.
    fn end_sleep(&mut self) {
        if let Some(accepted) = self.sleep.take() {
            if accepted.owner == self.session.id()
                && self.session.state() == crate::session::State::Live
            {
                let _ = self.session.cancel_timer(accepted.owner, accepted.timer);
            }
        }
    }

    /// Drops a live session after its timer was cancelled, at the frontier it
    /// had already published. The replacement starts there with unity gain.
    /// Automatic advance does not call this. Failure reports itself once.
    fn retire_session(&mut self) -> Result<(), Error> {
        if self.session.state() != crate::session::State::Live {
            return Ok(());
        }
        let head = self.session.head();
        match Session::new(limits(), head) {
            Ok(session) => {
                self.session = session;
                Ok(())
            }
            Err(_) => {
                // Do not call `fail`: it retires the session and would recurse.
                self.release();
                self.board.update(|shown| {
                    shown.view.state = State::Failed;
                    shown.view.error = Some(Error::Internal);
                });
                Err(Error::Internal)
            }
        }
    }

    fn drop_sleep(&mut self, error: Error) -> Result<(), Error> {
        self.end_sleep();
        Err(error)
    }

    fn set_anchor(&mut self, frame: u64) {
        let at = Instant::now();
        #[cfg(test)]
        let at = self.timing.moved_forward(at);
        self.anchor = Anchor { at, frame };
    }

    fn next(&mut self) -> Result<(), Error> {
        if self.active.is_none() {
            return Err(Error::NotActive);
        }
        match self
            .queue
            .as_ref()
            .and_then(|queue| queue.after(queue.current))
        {
            Some(index) => self.go_to(index, false),
            None => self.end(),
        }
        Ok(())
    }

    fn previous(&mut self) -> Result<(), Error> {
        let Some(active) = &mut self.active else {
            return Err(Error::NotActive);
        };
        if let Some(queue) = &self.queue {
            let restart = self.board.lock().frame > RESTART_FRAMES;
            let index = queue.current.saturating_sub(usize::from(!restart));
            self.go_to(index, true);
        } else if let Some(source) = active.source.take() {
            let Source { track, decoder, .. } = source;
            drop(decoder);
            let instance = self.new_instance(0);
            self.board.update(|shown| {
                shown.view.instance = instance;
                shown.view.duration_ms = None;
                shown.view.tags = Tags::NONE;
                shown.frame = 0;
            });
            if let Err(error) = self.replace_output().and_then(|()| self.begin(track, 0)) {
                self.fail(error);
            }
        }
        Ok(())
    }

    /// What plays goes on. Only what follows it can change.
    fn set_modes(&mut self, modes: Modes) {
        if modes == self.modes {
            return;
        }
        self.modes = modes;
        let plays = self
            .active
            .as_ref()
            .is_some_and(|active| active.source.is_some());
        if plays {
            self.cancel_upcoming();
        }
        let mut status = None;
        if let Some(queue) = &mut self.queue {
            queue.set_modes(modes);
            if plays {
                queue.go_on();
            }
            // Nothing plays yet, so what is being opened is the current track.
            if let Some(opening) = &mut self.opening {
                opening.index = queue.current;
            }
            if let Some(prepared) = &mut self.prepared {
                prepared.index = queue.current;
            }
            status = Some(queue.status());
        }
        self.board.update(|shown| {
            shown.view.modes = modes;
            if shown.view.queue.is_some() && status.is_some() {
                shown.view.queue = status;
            }
        });
    }

    /// A single file from its start, without a new output. One without audio fails instead of
    /// getting here. A very short one costs a decoder for each round.
    fn once_more(&mut self) -> Result<Option<Next>, Error> {
        let source = self.active.as_mut().and_then(|active| active.source.take());
        let Some(Source { track, decoder, .. }) = source else {
            return Ok(Some(Next::Finished));
        };
        drop(decoder);
        let decoder = self.decoder(&track, 0)?;
        self.round = (Instant::now(), 0);
        let instance = self.new_instance(0);
        self.board.update(|shown| {
            shown.view.instance = instance;
            shown.view.duration_ms = None;
            shown.view.tags = Tags::NONE;
            shown.frame = 0;
        });
        self.attach(track, decoder, 0)?;
        Ok(Some(Next::Changed))
    }

    /// How long the next round has to wait. Silence is played until then.
    fn round_left(&self) -> Duration {
        let (began, frames) = self.round;
        if frames >= LEAST_ROUND.as_secs() * u64::from(SAMPLE_RATE) {
            return Duration::ZERO;
        }
        LEAST_ROUND.saturating_sub(began.elapsed())
    }

    /// Drops everything about the current track and opens another instead.
    fn go_to(&mut self, index: usize, backwards: bool) {
        self.cancel_upcoming();
        self.start_ms = 0;
        if let Some(queue) = &mut self.queue {
            queue.request(index, backwards);
        }
        if let Some(active) = &mut self.active {
            active.source = None;
        }
        self.show_upcoming();
        if let Err(error) = self.replace_output() {
            self.fail(error);
        }
    }

    /// Discards audio the old output still holds, which would otherwise be
    /// heard after the command.
    fn replace_output(&mut self) -> Result<(), Error> {
        let paused = self.active.take().is_some_and(|active| active.paused);
        self.begin_output(paused, None)
    }

    fn seek(&mut self, position_ms: u64, instance: Option<u64>) -> Result<(), Error> {
        if position_ms > MAX_POSITION_MS {
            return Err(Error::InvalidPosition);
        }
        if self.active.is_none() {
            return Err(Error::NotActive);
        }
        // Only this thread begins a playback, so none can begin in between.
        if instance.is_some() && instance != self.board.lock().view.instance {
            return Err(Error::TrackChanged);
        }
        let Some(mut active) = self.active.take() else {
            return Err(Error::NotActive);
        };
        self.set_anchor(position_ms * FRAMES_PER_MS);
        self.board.update(|shown| {
            shown.frame = position_ms * FRAMES_PER_MS;
            shown.view.seeks += 1;
        });
        let Some(source) = active.source.take() else {
            // Still being opened: start there once it is.
            self.active = Some(active);
            self.start_ms = position_ms;
            if let Some(prepared) = self.prepared.take() {
                if let Some(queue) = &mut self.queue {
                    queue.candidate = Some(prepared.index);
                }
            }
            return Ok(());
        };
        let Source { track, decoder, .. } = source;
        drop(decoder);
        self.cancel_upcoming();
        if let Some(queue) = &mut self.queue {
            // It may have been heard already, which `reached` still tells.
            queue.go_on();
        }
        if let Err(error) = self
            .begin_output(active.paused, Some(active))
            .and_then(|()| self.begin(track, position_ms))
        {
            self.fail(error);
        }
        Ok(())
    }

    /// Discards what the old output still holds, which would otherwise be heard first. It
    /// is gone before the next one needs the device. One that was given nothing yet has
    /// nothing to discard. It is kept, so that a burst of seeks or plays does not start one
    /// each. While paused, each seek does, because silence is sent at once.
    fn begin_output(&mut self, paused: bool, old: Option<Active>) -> Result<(), Error> {
        self.decoded.clear();
        self.block.clear();
        if self.render_ended() {
            self.session =
                Session::new(limits(), self.session.head()).map_err(|_| Error::Internal)?;
        }
        let unused = old.filter(|active| !active.fed);
        let output = match unused {
            Some(active) => active.output,
            None => Output::spawn(&self.epoll, &self.config, self.speakers.as_ref())?,
        };
        self.active = Some(Active {
            paused,
            output,
            fed: false,
            draining: None,
            blocked: None,
            source: None,
            gap: None,
        });
        Ok(())
    }

    fn begin(&mut self, track: Track, position_ms: u64) -> Result<(), Error> {
        let decoder = self.decoder(&track, position_ms)?;
        self.attach(track, decoder, position_ms)
    }

    fn decoder(&self, track: &Track, position_ms: u64) -> Result<Decoder, Error> {
        Decoder::spawn(
            &self.epoll,
            &self.config,
            &track.file,
            track.format,
            position_ms,
        )
    }

    /// Opens a new content epoch. The programme clock carries on.
    fn attach(&mut self, track: Track, decoder: Decoder, position_ms: u64) -> Result<(), Error> {
        // At most part of a frame can be left of the track before.
        self.decoded.clear();
        let start_frame = position_ms * FRAMES_PER_MS;
        let epoch = self
            .session
            .select(self.session.id(), start_frame)
            .map_err(|_| Error::Internal)?;
        if let Some(active) = &mut self.active {
            active.gap = None;
            active.source = Some(Source {
                decoder_limit: self.timing.first_audio(track.format, position_ms),
                track,
                epoch,
                next_frame: start_frame,
                decoder,
                decoder_ended: None,
                starved: None,
                finished: false,
            });
        }
        self.measure();
        Ok(())
    }

    /// Has the length of the current playback read, once, on a thread of its
    /// own, because storage may never answer. Nothing here waits for it. With
    /// no thread to spare, the next one to end wakes the owner to try again.
    fn measure(&mut self) {
        let source = self
            .active
            .as_ref()
            .and_then(|active| active.source.as_ref());
        let Some(source) = source.filter(|_| self.measured != self.instances) else {
            return;
        };
        if Arc::strong_count(&self.measurers) > MAX_MEASURERS {
            return;
        }
        // From here on, a failure only leaves the length unknown.
        self.measured = self.instances;
        if let Ok(file) = source.track.file.try_clone() {
            let origin = source.track.origin.clone();
            self.spawn_measurer(file, source.track.format, origin, self.instances);
        }
    }

    fn spawn_measurer(&self, file: File, format: Format, origin: Option<Origin>, instance: u64) {
        let measuring = Measuring {
            slot: Some(Arc::clone(&self.measurers)),
            wake: Arc::clone(&self.wake),
        };
        // Not kept alive by a thread that hangs: subscribers wait for its end.
        let board = Arc::downgrade(&self.board);
        #[cfg(test)]
        let hold = self.timing.hold_lengths;
        let _ = thread::Builder::new()
            .name("local-player-length".into())
            .spawn(move || {
                let _measuring = measuring;
                #[cfg(test)]
                while hold.is_some_and(|hold| hold.load(std::sync::atomic::Ordering::Relaxed)) {
                    thread::sleep(Duration::from_millis(1));
                }
                let duration = length::milliseconds(&file, format);
                if let (Some(duration), Some(board)) = (duration, board.upgrade()) {
                    board.set_duration(instance, duration);
                }
                let mut tags = length::tags(&file, format);
                if let Some(origin) = origin {
                    tags = origin.complete(tags);
                }
                if let Some(board) = board.upgrade() {
                    board.set_tags(instance, tags);
                }
            });
    }

    /// Opens the next track of a folder once the current decoder has ended,
    /// while what it decoded is still being played. So at most one decoder is
    /// producing audio, and one more is starting.
    fn prepare(&mut self) -> Result<(), Error> {
        if let Some(opening) = &self.opening {
            let answer = match opening.answer.try_recv() {
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => Err("library_io"),
                Ok(answer) => answer,
            };
            let index = opening.index;
            self.opening = None;
            match answer {
                Ok(track) => {
                    let start_ms = std::mem::take(&mut self.start_ms);
                    let decoder = self.decoder(&track, start_ms)?;
                    self.prepared = Some(Prepared {
                        index,
                        track,
                        decoder,
                        start_ms,
                    });
                }
                Err(category) => {
                    self.start_ms = 0;
                    self.skip(index, Error::Library(category));
                    if let Some(queue) = &mut self.queue {
                        queue.step(index);
                    }
                    self.show_upcoming();
                }
            }
        }
        // Looked at again with every block of silence.
        let early = !self.round_left().is_zero();
        let needed = self.active.as_ref().is_some_and(|active| {
            let source = active.source.as_ref();
            source.is_none_or(|source| source.decoder_ended.is_some())
        });
        if !needed || self.prepared.is_some() {
            return Ok(());
        }
        let Some(queue) = &mut self.queue else {
            return Ok(());
        };
        if Arc::strong_count(&self.openers) > MAX_OPENERS {
            // Tried again when one of them answers.
            return Ok(());
        }
        if queue.again && early {
            return Ok(());
        }
        let again = queue.again;
        let Some(index) = queue.take() else {
            return Ok(());
        };
        if again {
            self.round = (Instant::now(), 0);
        }
        let label = queue.label(index);
        let (reply, answer) = mpsc::sync_channel(1);
        let opener = Arc::clone(&self.opener);
        let wake = Arc::clone(&self.wake);
        let slot = Arc::clone(&self.openers);
        thread::Builder::new()
            .name("local-player-open".into())
            .spawn(move || {
                let track = opener(&label);
                // Free before the answer can ask for the next file.
                drop(slot);
                let _ = reply.try_send(track);
                let _ = wake.write(1);
            })
            .map_err(|_| Error::Internal)?;
        self.opening = Some(Opening {
            index,
            since: Instant::now(),
            answer,
        });
        Ok(())
    }

    /// The current track is over, or there is none yet. `None` asks for
    /// silence while the next one is being opened.
    fn follow(&mut self) -> Result<Option<Next>, Error> {
        if let Some(prepared) = self.prepared.take() {
            let Prepared {
                index,
                track,
                decoder,
                start_ms,
            } = prepared;
            // With no track before it, this one was shown while it was opened.
            let fresh = matches!(&self.active, Some(active) if active.source.is_some());
            let start_frame = start_ms * FRAMES_PER_MS;
            let instance = if fresh {
                self.new_instance(start_frame)
            } else {
                None
            };
            if let Some(queue) = &mut self.queue {
                queue.arrive(index);
                if start_ms > 0 {
                    // Starting past the end is no reason to go further back.
                    queue.go_on();
                }
                self.board.update(|shown| {
                    if instance.is_some() {
                        shown.view.instance = instance;
                        shown.view.duration_ms = None;
                        shown.view.tags = Tags::NONE;
                    }
                    shown.view.track = Some(track.label.clone());
                    shown.view.queue = Some(queue.status());
                    shown.frame = start_frame;
                });
            }
            self.attach(track, decoder, start_ms)?;
            return Ok(Some(Next::Changed));
        }
        let waiting = self.opening.is_some()
            || self
                .queue
                .as_ref()
                .is_some_and(|queue| queue.candidate.is_some());
        if !waiting {
            if let Some((index, error)) = self.queue.as_ref().and_then(Queue::all_failed) {
                // The file tried last may not be the one that is shown.
                if self.queue.as_ref().map(|queue| queue.current) != Some(index) {
                    self.show_current(index);
                }
                self.board.lock().frame = 0;
                self.fail(error);
                return Ok(Some(Next::Changed));
            }
            if self.queue.is_none() && self.modes.repeat != Repeat::Off {
                if !self.round_left().is_zero() {
                    return Ok(None);
                }
                return self.once_more();
            }
            return Ok(Some(Next::Finished));
        }
        let Some(active) = &mut self.active else {
            return Ok(Some(Next::Changed));
        };
        let waited = active.gap.get_or_insert_with(Instant::now).elapsed();
        // Each file has the whole time to itself, however slow others were.
        let hung = self
            .opening
            .as_ref()
            .map_or(waited, |opening| waited.min(opening.since.elapsed()));
        if hung >= self.timing.decoder_stall {
            // Every other track is behind the same storage.
            return Err(Error::Library("library_io"));
        }
        let grace = self.timing.grace.saturating_sub(waited);
        if grace.is_zero() {
            return Ok(None);
        }
        Ok(Some(Next::Wait(grace.max(EXIT_POLL))))
    }

    /// A damaged file ends only itself if others follow. Anything else, such
    /// as a lost device or a missing tool, would affect them all.
    ///
    /// A stall can be either: one file that `ffmpeg` cannot get through, or
    /// storage that hangs. Only the first of them in a row, and only of a track
    /// not yet heard, is taken for a bad file.
    fn trouble(&mut self, error: Error) {
        let stalled = error == Error::DecoderStalled;
        // With limits that may not work, it can still be only this file.
        let one = matches!(error, Error::DecoderFailed | Error::DecoderLimits);
        let index = match &mut self.queue {
            Some(queue) if one || stalled && !queue.reached && !queue.stalled => {
                queue.stalled |= stalled;
                queue.current
            }
            _ => {
                self.fail(error);
                return;
            }
        };
        self.skip(index, error);
        // With repeat one, it may be this very file that is opened once more. If another one is
        // open, the search has gone on to that already.
        let open = self.opening.as_ref().map(|opening| opening.index);
        let open = open.or(self.prepared.as_ref().map(|prepared| prepared.index));
        if self.queue.as_mut().is_some_and(|queue| queue.give_up(open)) {
            self.cancel_upcoming();
        }
        self.decoded.clear();
        if let Some(active) = &mut self.active {
            active.source = None;
        }
        self.show_upcoming();
    }

    fn skip(&mut self, index: usize, error: Error) {
        if let Some(queue) = &mut self.queue {
            queue.set_failed(index, Some(error));
        }
        self.show_skipped();
    }

    fn show_skipped(&mut self) {
        if let Some(queue) = &self.queue {
            let last = queue.last_skipped();
            self.board.update(|shown| {
                shown.view.skipped = queue.skipped();
                shown.view.last_skipped = last.map(|(index, error)| (queue.label(index), error));
            });
        }
    }

    /// The current track has audio, so it is not, or no longer, a skipped one.
    fn reach(&mut self) {
        let Some(queue) = self.queue.as_mut().filter(|queue| !queue.reached) else {
            return;
        };
        queue.reached = true;
        queue.stalled = false;
        queue.go_on();
        queue.set_failed(queue.current, None);
        self.show_skipped();
    }

    /// With no track to play from, the one being opened is the current one.
    fn show_upcoming(&mut self) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.source.is_some())
        {
            return;
        }
        let opening = self.opening.as_ref().map(|opening| opening.index);
        let index = opening
            .or(self.prepared.as_ref().map(|prepared| prepared.index))
            .or(self.queue.as_ref().and_then(|queue| queue.candidate));
        if let Some(index) = index {
            self.show_current(index);
        }
    }

    /// Makes `index` the current track before it has a decoder. This begins a
    /// new playback, also of the track that was current until now.
    fn show_current(&mut self, index: usize) {
        let start_frame = self.start_ms * FRAMES_PER_MS;
        let instance = self.new_instance(start_frame);
        if let Some(queue) = &mut self.queue {
            queue.current = index;
            queue.reached = false;
            self.board.update(|shown| {
                shown.view.track = Some(queue.label(index));
                shown.view.instance = instance;
                shown.view.duration_ms = None;
                shown.view.tags = Tags::NONE;
                shown.view.queue = Some(queue.status());
                shown.frame = start_frame;
            });
        }
    }

    fn cancel_upcoming(&mut self) {
        self.prepared = None;
        self.opening = None;
    }

    fn forget_queue(&mut self) {
        self.cancel_upcoming();
        self.queue = None;
        self.start_ms = 0;
    }

    /// Once the last frame is rendered there is nothing left to hold back, so
    /// a pause during the final drain is accepted and the track still ends.
    /// Asking for what is already so changes nothing: above all, it gives a
    /// decoder that stalls no more time.
    fn set_paused(&mut self, paused: bool) -> Result<(), Error> {
        let active = self.active.as_mut().ok_or(Error::NotActive)?;
        if active.draining.is_some() || active.paused == paused {
            return Ok(());
        }
        active.paused = paused;
        active.gap = None;
        if let Some(source) = &mut active.source {
            source.starved = None;
        }
        let frame = self.board.lock().frame;
        self.set_anchor(frame);
        self.board.update(|shown| {
            shown.view.state = if paused {
                State::Paused
            } else {
                State::Playing
            };
            shown.view.clock_breaks += 1;
        });
        Ok(())
    }

    fn release(&mut self) {
        self.end_sleep();
        self.forget_queue();
        self.active = None;
        self.decoded.clear();
        self.block.clear();
    }

    fn stop(&mut self) {
        // The timer is cancelled. The session stays until the next explicit
        // play replaces it, so stop and play do not build two sessions.
        self.finish(false);
    }

    /// Stops, but still reports which tracks of a folder were skipped.
    fn end(&mut self) {
        self.finish(true);
    }

    fn finish(&mut self, keep_skips: bool) {
        self.release();
        self.board.update(|shown| {
            // Publish the stopped state and its skip history together.
            if !keep_skips {
                shown.view.skipped = 0;
                shown.view.last_skipped = None;
            }
            shown.view = View {
                skipped: shown.view.skipped,
                last_skipped: shown.view.last_skipped.take(),
                seeks: shown.view.seeks,
                volume: shown.view.volume,
                volume_from: shown.view.volume_from,
                modes: shown.view.modes,
                clock_breaks: shown.view.clock_breaks,
                ..View::STOPPED
            };
            shown.frame = 0;
        });
    }

    fn fail(&mut self, error: Error) {
        // `release` cancelled the timer. Nothing more plays on this session,
        // so its recovery does not need a replacement session.
        self.release();
        self.board.update(|shown| {
            shown.view.state = State::Failed;
            shown.view.error = Some(error);
        });
    }

    fn output_event(&mut self, flags: EpollFlags) {
        let lost = flags.intersects(EpollFlags::EPOLLERR | EpollFlags::EPOLLHUP);
        if let Some(active) = self.active.as_mut().filter(|_| lost) {
            let error = active.output.failure();
            self.fail(error);
        }
    }

    fn fill(&mut self) -> Result<(), Error> {
        let Some(source) = self
            .active
            .as_mut()
            .and_then(|active| active.source.as_mut())
        else {
            return Ok(());
        };
        if source.decoder_ended.is_some() {
            return Ok(());
        }
        let free = self.decoded.free();
        let ended = self
            .decoded
            .fill(&mut source.decoder)
            .map_err(|_| Error::DecoderFailed)?;
        if self.decoded.free() < free {
            source.decoder.heard();
            source.decoder_limit = self.timing.decoder_stall;
            if let Some(starved) = &mut source.starved {
                starved.silent = Instant::now();
            }
        }
        if ended {
            source.decoder_ended = Some(Instant::now());
        }
        if self.decoded.frames() > 0 {
            self.reach();
        }
        Ok(())
    }

    /// Does all work that needs no waiting. Returns when to look again if no
    /// event arrives: `None` when idle.
    fn advance(&mut self) -> Result<Option<Duration>, Error> {
        match &self.active {
            None => return Ok(None),
            Some(active) => {
                if let Some(since) = active.draining {
                    return self.drain(since);
                }
            }
        }
        if !self.render_ended() {
            self.prepare()?;
        }
        for _ in 0..BLOCKS_PER_TURN {
            if self.block.pending().is_empty() {
                if self.render_ended() {
                    return self.finish_output();
                }
                let ahead = self.paced.saturating_duration_since(Instant::now());
                if !ahead.is_zero() {
                    return self.wait(false, ahead);
                }
                match self.next_block()? {
                    Next::Ready => {}
                    Next::Wait(time) => return self.wait(false, time),
                    Next::Changed => {
                        if self.active.is_none() {
                            return Ok(None);
                        }
                        self.prepare()?;
                        continue;
                    }
                    Next::Finished => return self.finish_output(),
                }
                if self.block.pending().is_empty() && self.render_ended() {
                    return self.finish_output();
                }
            }
            let Some(active) = self.active.as_mut() else {
                return Ok(None);
            };
            #[cfg(test)]
            if let Some(bytes) = self.timing.short_write.take() {
                active.output.restrict_next_write(bytes);
            }
            match active.output.write(self.block.pending()) {
                Ok(count) => {
                    self.block.written += count;
                    active.blocked = None;
                    active.fed = true;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let waited = active.blocked.get_or_insert_with(Instant::now).elapsed();
                    let Some(left) = self.timing.output_stall.checked_sub(waited) else {
                        return Err(Error::OutputFailed);
                    };
                    return self.wait(true, left);
                }
                Err(_) => return Err(active.output.failure()),
            }
        }
        // More can be written; let commands and decoder events in first.
        let limit = self.timing.output_stall;
        self.wait(true, limit)
    }

    fn render_ended(&self) -> bool {
        self.session.state() != crate::session::State::Live
    }

    fn finish_output(&mut self) -> Result<Option<Duration>, Error> {
        let Some(active) = self.active.as_mut() else {
            return Ok(None);
        };
        if !active.fed {
            self.end();
            return Ok(None);
        }
        // Its hang-up would otherwise wake every wait.
        if let Some(source) = &mut active.source {
            source.decoder.watch(false)?;
        }
        active.output.finish_input();
        active.draining = Some(Instant::now());
        Ok(Some(EXIT_POLL))
    }

    /// Every wait while a track plays or is being opened goes through here.
    /// This pass may have noticed the end of a decoder only after it called
    /// `prepare`, so do that again: never wait for a file nobody is opening.
    /// An answer taken here has yet to wake the owner, so it is not slept on.
    fn wait(&mut self, output: bool, limit: Duration) -> Result<Option<Duration>, Error> {
        if !self.render_ended() {
            self.prepare()?;
        }
        self.watch(output)?;
        Ok(Some(limit))
    }

    fn watch(&mut self, output: bool) -> Result<(), Error> {
        let ended = self.render_ended();
        if let Some(active) = self.active.as_mut() {
            active.output.watch(output)?;
            if let Some(source) = &mut active.source {
                let wanted =
                    !ended && source.decoder_ended.is_none() && self.decoded.free() >= REFILL_BYTES;
                source.decoder.watch(wanted)?;
            }
        }
        Ok(())
    }

    fn drain(&mut self, since: Instant) -> Result<Option<Duration>, Error> {
        let Some(active) = self.active.as_mut() else {
            return Ok(None);
        };
        match active.output.has_drained() {
            Ok(true) => {
                self.end();
                Ok(None)
            }
            Ok(false) if since.elapsed() < DRAIN_LIMIT => Ok(Some(EXIT_POLL)),
            Ok(false) => Err(Error::OutputFailed),
            Err(error) => Err(error),
        }
    }

    /// Renders content if there is any, otherwise silence that leaves the
    /// content position alone (paused, or the decoder is behind).
    fn next_block(&mut self) -> Result<Next, Error> {
        let playing = self.active.as_ref().is_some_and(|active| !active.paused);
        #[cfg(test)]
        if let Some(active) = self.active.as_ref().filter(|_| self.timing.late_look) {
            if let Some(source) = &active.source {
                source.decoder.wait_for_exit();
            }
        }
        if playing && self.decoded.frames() < BLOCK_FRAMES {
            self.fill()?;
        }
        let mut frames = 0;
        if playing {
            frames = self.decoded.frames().min(BLOCK_FRAMES);
            let source = self
                .active
                .as_mut()
                .and_then(|active| active.source.as_mut());
            let over = match source {
                None => true,
                Some(source) => match source.decoder_ended {
                    Some(ended) => {
                        source.starved = None;
                        if frames == 0 && !source.finished {
                            match source.decoder.exit_status() {
                                // Seeking to or past the end is a normal way to
                                // finish; a whole file without audio is not.
                                Ok(Some(status)) if status.success() && source.next_frame > 0 => {
                                    source.finished = true;
                                }
                                Ok(None) if ended.elapsed() < DECODER_EXIT_LIMIT => {
                                    return Ok(Next::Wait(EXIT_POLL));
                                }
                                Ok(status) => return Err(source.decoder.failure(status)),
                                Err(_) => return Err(Error::DecoderFailed),
                            }
                        }
                        frames == 0
                    }
                    None if frames < BLOCK_FRAMES => {
                        let now = Instant::now();
                        let starved = source.starved.get_or_insert(Starved {
                            since: now,
                            silent: now,
                            flushed: false,
                        });
                        let silent = now.saturating_duration_since(starved.silent);
                        let Some(limit) = source.decoder_limit.checked_sub(silent) else {
                            return Err(Error::DecoderStalled);
                        };
                        let late = now.saturating_duration_since(starved.since);
                        let grace = self.timing.grace.saturating_sub(late);
                        if !grace.is_zero() {
                            return Ok(Next::Wait(grace.min(limit).max(EXIT_POLL)));
                        }
                        // Play what is left once. After that, silence lasts
                        // until a whole block is ready, so that it does not
                        // chop up a trickle.
                        if std::mem::replace(&mut starved.flushed, true) {
                            frames = 0;
                        }
                        false
                    }
                    None => {
                        source.starved = None;
                        false
                    }
                },
            };
            if over {
                frames = 0;
                if let Some(next) = self.follow()? {
                    return Ok(next);
                }
            }
        }
        // Nothing has been heard from this output yet, so there is no gap to fill. Silence
        // would only fill its buffers, and the first sound would have to wait behind it. A
        // pause still sends it, which keeps the device.
        if playing && frames == 0 && self.active.as_ref().is_some_and(|active| !active.fed) {
            return Ok(Next::Wait(FIRST_SOUND_POLL));
        }
        let samples = if frames == 0 {
            BLOCK_SAMPLES
        } else {
            frames * CHANNELS
        };
        if frames > 0 {
            self.decoded.take(&mut self.block.content[..samples]);
        }
        let source = self
            .active
            .as_mut()
            .and_then(|active| active.source.as_mut())
            .filter(|_| frames > 0);
        let input = source.as_ref().map(|source| Input {
            epoch: source.epoch,
            start_frame: source.next_frame,
            samples: &self.block.content[..samples],
        });
        #[cfg(test)]
        if frames > 0 {
            if let Some(prefix) = self.timing.terminal_prefix.take() {
                let owner = self.session.id();
                self.session
                    .schedule(owner, self.session.head() + prefix, NonZeroU32::MIN, None)
                    .expect("valid test timer");
            }
        }
        let rendered = self
            .session
            .render(
                self.session.id(),
                input,
                [None, None],
                &mut self.block.rendered[..samples],
            )
            .map_err(|_| Error::Internal)?;
        let now = Instant::now();
        let published = (rendered.frames.end - rendered.frames.start) as usize;
        if published != 0 {
            self.block.encode(published * CHANNELS);
            let length = Duration::from_secs(1) * published as u32 / SAMPLE_RATE;
            self.paced =
                self.paced.max(now.checked_sub(BURST).unwrap_or(now)) + length / self.timing.speed;
        }
        if let Some(source) = source.filter(|_| rendered.primary_frames > 0) {
            source.next_frame += rendered.primary_frames;
            self.round.1 += rendered.primary_frames;
            let frame = source.next_frame;
            #[cfg(test)]
            let now = self.timing.moved_forward(now);
            if self.anchor.is_off(now, frame, self.timing.clock_break) {
                self.anchor = Anchor { at: now, frame };
                self.board.update(|shown| {
                    shown.frame = frame;
                    shown.view.clock_breaks += 1;
                });
            } else {
                self.board.lock().frame = frame;
            }
        }
        Ok(Next::Ready)
    }
}

fn epoll_timeout(timeout: Option<Duration>) -> EpollTimeout {
    timeout.map_or(EpollTimeout::NONE, |timeout| {
        // Rounded up, so that a deadline is never polled in a tight loop.
        let millis = timeout.as_micros().div_ceil(1000);
        EpollTimeout::from(u16::try_from(millis).unwrap_or(u16::MAX))
    })
}

#[cfg(test)]
mod block_tests {
    use super::*;

    fn encoded(block: &mut Block) -> Vec<i16> {
        block.rendered.fill(0.5);
        block.encode(BLOCK_SAMPLES);
        let (raw, _) = block.pending().as_chunks::<2>();
        raw.iter().map(|raw| i16::from_le_bytes(*raw)).collect()
    }

    #[test]
    fn a_volume_is_reached_in_one_block_without_a_jump() {
        const HALF: i16 = 16_384;
        let mut block = Block::new();
        assert!(encoded(&mut block).iter().all(|sample| *sample == HALF));
        block.set_volume(Percent::try_from(50).unwrap());
        let falling = encoded(&mut block);
        // An eighth, in steps of at most 16 384 * 7 / 8 / 1 024, and both channels alike.
        assert_eq!(falling.last(), Some(&(HALF / 8)));
        assert!(falling[0] > HALF - 20);
        let (frames, _) = falling.as_chunks::<CHANNELS>();
        assert!(frames.iter().all(|frame| frame[0] == frame[1]));
        let mut steps = frames.windows(2).map(|pair| pair[0][0] - pair[1][0]);
        assert!(steps.all(|step| (0..=15).contains(&step)));
        assert!(encoded(&mut block).iter().all(|sample| *sample == HALF / 8));
        block.set_volume(Percent::FULL);
        encoded(&mut block);
        // Again exactly what was decoded.
        assert!(encoded(&mut block).iter().all(|sample| *sample == HALF));
        block.set_volume(Percent::try_from(0).unwrap());
        encoded(&mut block);
        assert!(encoded(&mut block).iter().all(|sample| *sample == 0));
        assert!(Percent::try_from(101).is_err());
    }
}
