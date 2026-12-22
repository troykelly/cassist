// SPDX-License-Identifier: Apache-2.0
//! Player handle and the single owner thread behind it.

use std::{
    io::{self, Read},
    num::{NonZeroU32, NonZeroUsize},
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError},
        Arc, Mutex, MutexGuard, PoisonError,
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
    process::{Decoder, Output, DECODER_TOKEN, OUTPUT_TOKEN},
    Config, Error, Format, State, Status, Track,
};
use crate::{
    session::{Limits, Session},
    ContentEpoch, Input,
};

const WAKE_TOKEN: u64 = 0;
const SAMPLE_RATE: u32 = 48_000;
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

const COMMAND_LIMIT: Duration = Duration::from_secs(4);
const DECODER_EXIT_LIMIT: Duration = Duration::from_secs(2);
const DRAIN_LIMIT: Duration = Duration::from_secs(5);
/// Rendering may run ahead of its speed limit by this much, to fill buffers.
const BURST: Duration = Duration::from_secs(1);
/// An MP3 seek decodes everything before its target. Decoding is expected to
/// manage at least this multiple of real time.
const SEEK_DECODE_SPEED: u32 = 20;
/// Seven days: longer than any real track.
const MAX_POSITION_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// Only while a child is known to be finishing, never while playing or idle.
const EXIT_POLL: Duration = Duration::from_millis(5);

/// Limits that tests shorten, or lengthen to rule out scheduling effects.
#[derive(Clone, Copy)]
pub(super) struct Timing {
    /// Wait for a late decoder before inserting silence. Well below what the
    /// output pipe and ALSA hold.
    pub(super) grace: Duration,
    /// The decoder delivers nothing although its audio is needed.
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
}

impl Timing {
    pub(super) const NORMAL: Self = Self {
        grace: Duration::from_millis(40),
        decoder_stall: Duration::from_secs(15),
        seek_allowance: Duration::from_secs(15),
        first_audio_limit: Duration::from_secs(5 * 60),
        output_stall: Duration::from_secs(10),
        speed: 2,
    };

    /// How long the first audio may take when starting at `position_ms`.
    pub(super) fn first_audio(self, format: Format, position_ms: u64) -> Duration {
        let mut limit = self.decoder_stall;
        if position_ms > 0 {
            limit += self.seek_allowance;
            if format == Format::Mp3 {
                limit += Duration::from_millis(position_ms) / SEEK_DECODE_SPEED;
            }
        }
        limit.min(self.first_audio_limit)
    }
}

enum Request {
    Play(Track),
    Pause,
    Resume,
    Stop,
    Seek(u64),
}

struct Command {
    request: Request,
    reply: SyncSender<Result<(), Error>>,
}

struct Shared {
    state: State,
    track: Option<String>,
    frame: u64,
    error: Option<Error>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Handle to the owner thread. Dropping it stops playback and reaps children.
pub(in crate::local_player) struct Player {
    commands: Option<SyncSender<Command>>,
    wake: Arc<EventFd>,
    shared: Arc<Mutex<Shared>>,
    finished: Receiver<()>,
    owner: Option<JoinHandle<()>>,
}

impl Player {
    /// Starts an idle owner. Tools are first looked for by `play`.
    pub(in crate::local_player) fn start(config: Config) -> Result<Self, Error> {
        Self::start_with(config, Timing::NORMAL)
    }

    pub(super) fn start_with(config: Config, timing: Timing) -> Result<Self, Error> {
        if config.device == "hw" || config.device.starts_with("hw:") {
            return Err(Error::UnsupportedDevice);
        }
        let epoll = Epoll::new(EpollCreateFlags::EPOLL_CLOEXEC).map_err(|_| Error::Unavailable)?;
        let wake = EventFd::from_flags(EfdFlags::EFD_CLOEXEC | EfdFlags::EFD_NONBLOCK)
            .map_err(|_| Error::Unavailable)?;
        epoll
            .add(&wake, EpollEvent::new(EpollFlags::EPOLLIN, WAKE_TOKEN))
            .map_err(|_| Error::Unavailable)?;
        let wake = Arc::new(wake);
        let shared = Arc::new(Mutex::new(Shared {
            state: State::Stopped,
            track: None,
            frame: 0,
            error: None,
        }));
        let now = Instant::now();
        let (commands, receiver) = mpsc::sync_channel(4);
        let (finish, finished) = mpsc::sync_channel::<()>(0);
        let owner = Owner {
            session: Session::new(limits(), 0).map_err(|_| Error::Internal)?,
            config,
            timing,
            paced: now.checked_sub(BURST).unwrap_or(now),
            epoll: Arc::new(epoll),
            wake: Arc::clone(&wake),
            commands: receiver,
            shared: Arc::clone(&shared),
            active: None,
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
            commands: Some(commands),
            wake,
            shared,
            finished,
            owner: Some(owner),
        })
    }

    /// Accepts a track. Later tool, file or device trouble is in `status`.
    pub(in crate::local_player) fn play(&self, track: Track) -> Result<(), Error> {
        self.request(Request::Play(track))
    }

    pub(in crate::local_player) fn pause(&self) -> Result<(), Error> {
        self.request(Request::Pause)
    }

    pub(in crate::local_player) fn resume(&self) -> Result<(), Error> {
        self.request(Request::Resume)
    }

    pub(in crate::local_player) fn stop(&self) -> Result<(), Error> {
        self.request(Request::Stop)
    }

    pub(in crate::local_player) fn seek(&self, position_ms: u64) -> Result<(), Error> {
        self.request(Request::Seek(position_ms))
    }

    pub(in crate::local_player) fn status(&self) -> Status {
        let shared = lock(&self.shared);
        Status {
            state: shared.state,
            track: shared.track.clone(),
            rendered_position_ms: shared.frame / FRAMES_PER_MS,
            error: shared.error.map(|error| error.category()),
        }
    }

    /// `Busy` after the time limit means the outcome is unknown.
    fn request(&self, request: Request) -> Result<(), Error> {
        let commands = self.commands.as_ref().ok_or(Error::Unavailable)?;
        let (reply, answer) = mpsc::sync_channel(1);
        commands
            .try_send(Command { request, reply })
            .map_err(|error| match error {
                TrySendError::Full(_) => Error::Busy,
                TrySendError::Disconnected(_) => Error::Unavailable,
            })?;
        self.wake();
        answer
            .recv_timeout(COMMAND_LIMIT)
            .map_err(|error| match error {
                RecvTimeoutError::Timeout => Error::Busy,
                RecvTimeoutError::Disconnected => Error::Unavailable,
            })?
    }

    fn wake(&self) {
        // A full counter is already readable.
        let _ = self.wake.write(1);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.commands = None;
        self.wake();
        if self.finished.recv_timeout(COMMAND_LIMIT) == Err(RecvTimeoutError::Disconnected) {
            if let Some(owner) = self.owner.take() {
                let _ = owner.join();
            }
        }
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
        // Timers and announcements are not offered here.
        max_fade_frames: ONE,
        recovery_frames: ONE,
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
}

impl Block {
    fn new() -> Self {
        Self {
            content: vec![0.0; BLOCK_SAMPLES].into_boxed_slice(),
            rendered: vec![0.0; BLOCK_SAMPLES].into_boxed_slice(),
            bytes: vec![0; BLOCK_SAMPLES * size_of::<i16>()].into_boxed_slice(),
            written: 0,
            end: 0,
        }
    }

    fn pending(&self) -> &[u8] {
        &self.bytes[self.written..self.end]
    }

    fn clear(&mut self) {
        self.written = 0;
        self.end = 0;
    }

    /// Content rendered before a seek but not yet written becomes silence. It
    /// keeps its length: those programme frames already passed.
    fn silence_pending(&mut self) {
        const OUTPUT_FRAME_BYTES: usize = CHANNELS * size_of::<i16>();
        let whole = self.written.next_multiple_of(OUTPUT_FRAME_BYTES);
        self.bytes[whole.min(self.end)..self.end].fill(0);
    }

    fn encode(&mut self, samples: usize) {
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

struct Active {
    track: Track,
    paused: bool,
    epoch: ContentEpoch,
    next_frame: u64,
    decoder: Decoder,
    decoder_ended: Option<Instant>,
    decoder_limit: Duration,
    starved: Option<Starved>,
    output: Output,
    draining: Option<Instant>,
    blocked: Option<Instant>,
}

enum Next {
    Ready,
    /// Nothing to write until the decoder acts or this time passes.
    Wait(Duration),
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
    commands: Receiver<Command>,
    shared: Arc<Mutex<Shared>>,
    active: Option<Active>,
    decoded: Decoded,
    block: Block,
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.active = None;
        if thread::panicking() {
            let mut shared = lock(&self.shared);
            shared.state = State::Failed;
            shared.error = Some(Error::Internal);
        }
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
                    DECODER_TOKEN => {
                        if let Err(error) = self.fill() {
                            self.fail(error);
                        }
                    }
                    _ => {}
                }
            }
            if woken {
                // Reset the counter before emptying the queue, not after.
                let _ = self.wake.read();
                loop {
                    match self.commands.try_recv() {
                        Ok(command) => {
                            let result = self.handle(command.request);
                            let _ = command.reply.try_send(result);
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => return,
                    }
                }
            }
            timeout = match self.advance() {
                Ok(timeout) => timeout,
                Err(error) => {
                    self.fail(error);
                    None
                }
            };
        }
    }

    fn handle(&mut self, request: Request) -> Result<(), Error> {
        match request {
            Request::Play(track) => {
                self.play(track);
                Ok(())
            }
            Request::Pause => self.set_paused(true),
            Request::Resume => self.set_paused(false),
            Request::Stop => {
                self.stop();
                Ok(())
            }
            Request::Seek(position_ms) => self.seek(position_ms),
        }
    }

    fn play(&mut self, track: Track) {
        let output = self.active.take().map(|active| active.output);
        {
            let mut shared = lock(&self.shared);
            shared.state = State::Playing;
            shared.track = Some(track.label.clone());
            shared.frame = 0;
            shared.error = None;
        }
        if let Err(error) = self.begin(track, 0, false, output) {
            self.fail(error);
        }
    }

    fn seek(&mut self, position_ms: u64) -> Result<(), Error> {
        if position_ms > MAX_POSITION_MS {
            return Err(Error::InvalidPosition);
        }
        let Some(active) = self.active.take() else {
            return Err(Error::NotActive);
        };
        let Active {
            track,
            paused,
            decoder,
            output,
            ..
        } = active;
        drop(decoder);
        lock(&self.shared).frame = position_ms * FRAMES_PER_MS;
        if let Err(error) = self.begin(track, position_ms, paused, Some(output)) {
            self.fail(error);
        }
        Ok(())
    }

    /// Opens a new content epoch. The programme clock carries on, and so does a
    /// live output; one already draining to its end must be replaced.
    fn begin(
        &mut self,
        track: Track,
        position_ms: u64,
        paused: bool,
        output: Option<Output>,
    ) -> Result<(), Error> {
        self.decoded.clear();
        let output = match output.filter(|output| !output.is_draining()) {
            Some(output) => {
                self.block.silence_pending();
                output
            }
            None => {
                self.block.clear();
                Output::spawn(&self.epoll, &self.config)?
            }
        };
        let decoder_limit = self.timing.first_audio(track.format, position_ms);
        let decoder = Decoder::spawn(
            &self.epoll,
            &self.config,
            &track.file,
            track.format,
            position_ms,
        )?;
        let start_frame = position_ms * FRAMES_PER_MS;
        let epoch = self
            .session
            .select(self.session.id(), start_frame)
            .map_err(|_| Error::Internal)?;
        self.active = Some(Active {
            track,
            paused,
            epoch,
            next_frame: start_frame,
            decoder,
            decoder_ended: None,
            decoder_limit,
            starved: None,
            output,
            draining: None,
            blocked: None,
        });
        Ok(())
    }

    /// Once the last frame is rendered there is nothing left to hold back, so
    /// a pause during the final drain is accepted and the track still ends.
    fn set_paused(&mut self, paused: bool) -> Result<(), Error> {
        let active = self.active.as_mut().ok_or(Error::NotActive)?;
        if active.draining.is_none() {
            active.paused = paused;
            active.starved = None;
            lock(&self.shared).state = if paused {
                State::Paused
            } else {
                State::Playing
            };
        }
        Ok(())
    }

    fn release(&mut self) {
        self.active = None;
        self.decoded.clear();
        self.block.clear();
    }

    fn stop(&mut self) {
        self.release();
        let mut shared = lock(&self.shared);
        shared.state = State::Stopped;
        shared.track = None;
        shared.frame = 0;
        shared.error = None;
    }

    fn fail(&mut self, error: Error) {
        self.release();
        let mut shared = lock(&self.shared);
        shared.state = State::Failed;
        shared.error = Some(error);
    }

    fn output_event(&mut self, flags: EpollFlags) {
        let lost = flags.intersects(EpollFlags::EPOLLERR | EpollFlags::EPOLLHUP);
        if lost && self.active.is_some() {
            self.fail(Error::OutputFailed);
        }
    }

    fn fill(&mut self) -> Result<(), Error> {
        let Some(active) = self.active.as_mut() else {
            return Ok(());
        };
        if active.decoder_ended.is_some() {
            return Ok(());
        }
        let free = self.decoded.free();
        let ended = self
            .decoded
            .fill(&mut active.decoder)
            .map_err(|_| Error::DecoderFailed)?;
        if self.decoded.free() < free {
            active.decoder_limit = self.timing.decoder_stall;
            if let Some(starved) = &mut active.starved {
                starved.silent = Instant::now();
            }
        }
        if ended {
            active.decoder_ended = Some(Instant::now());
        }
        Ok(())
    }

    /// Does all work that needs no waiting. Returns when to look again if no
    /// event arrives: `None` when idle.
    fn advance(&mut self) -> Result<Option<Duration>, Error> {
        if let Some(since) = self.active.as_ref().and_then(|active| active.draining) {
            return self.drain(since);
        }
        for _ in 0..BLOCKS_PER_TURN {
            if self.block.pending().is_empty() {
                let ahead = self.paced.saturating_duration_since(Instant::now());
                if !ahead.is_zero() {
                    return self.watch(false).map(|()| Some(ahead));
                }
                match self.next_block()? {
                    Next::Ready => {}
                    Next::Wait(time) => return self.watch(false).map(|()| Some(time)),
                    Next::Finished => {
                        if let Some(active) = self.active.as_mut() {
                            // Its hang-up would otherwise wake every wait.
                            active.decoder.watch(false)?;
                            active.output.finish_input();
                            active.draining = Some(Instant::now());
                        }
                        return Ok(Some(EXIT_POLL));
                    }
                }
            }
            let Some(active) = self.active.as_mut() else {
                return Ok(None);
            };
            match active.output.write(self.block.pending()) {
                Ok(count) => {
                    self.block.written += count;
                    active.blocked = None;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let waited = active.blocked.get_or_insert_with(Instant::now).elapsed();
                    let Some(left) = self.timing.output_stall.checked_sub(waited) else {
                        return Err(Error::OutputFailed);
                    };
                    return self.watch(true).map(|()| Some(left));
                }
                Err(_) => return Err(Error::OutputFailed),
            }
        }
        // More can be written; let commands and decoder events in first.
        let limit = self.timing.output_stall;
        self.watch(true).map(|()| Some(limit))
    }

    fn watch(&mut self, output: bool) -> Result<(), Error> {
        if let Some(active) = self.active.as_mut() {
            active.output.watch(output)?;
            let wanted = active.decoder_ended.is_none() && self.decoded.free() >= REFILL_BYTES;
            active.decoder.watch(wanted)?;
        }
        Ok(())
    }

    fn drain(&mut self, since: Instant) -> Result<Option<Duration>, Error> {
        let Some(active) = self.active.as_mut() else {
            return Ok(None);
        };
        match active.output.exit_status() {
            Ok(Some(status)) if status.success() => {
                self.stop();
                Ok(None)
            }
            Ok(None) if since.elapsed() < DRAIN_LIMIT => Ok(Some(EXIT_POLL)),
            _ => Err(Error::OutputFailed),
        }
    }

    /// Renders content if there is any, otherwise silence that leaves the
    /// content position alone (paused, or the decoder is behind).
    fn next_block(&mut self) -> Result<Next, Error> {
        let playing = self.active.as_ref().is_some_and(|active| !active.paused);
        if playing && self.decoded.frames() < BLOCK_FRAMES {
            self.fill()?;
        }
        let Some(active) = self.active.as_mut() else {
            return Ok(Next::Ready);
        };
        let mut frames = 0;
        if playing {
            frames = self.decoded.frames().min(BLOCK_FRAMES);
            if let Some(ended) = active.decoder_ended {
                active.starved = None;
                if frames == 0 {
                    return match active.decoder.exit_status() {
                        // Seeking to or past the end is a normal way to
                        // finish; a whole file without audio is not.
                        Ok(Some(status)) if status.success() && active.next_frame > 0 => {
                            Ok(Next::Finished)
                        }
                        Ok(None) if ended.elapsed() < DECODER_EXIT_LIMIT => {
                            Ok(Next::Wait(EXIT_POLL))
                        }
                        _ => Err(Error::DecoderFailed),
                    };
                }
            } else if frames < BLOCK_FRAMES {
                let now = Instant::now();
                let starved = active.starved.get_or_insert(Starved {
                    since: now,
                    silent: now,
                    flushed: false,
                });
                let silent = now.saturating_duration_since(starved.silent);
                let Some(limit) = active.decoder_limit.checked_sub(silent) else {
                    return Err(Error::DecoderFailed);
                };
                let late = now.saturating_duration_since(starved.since);
                let grace = self.timing.grace.saturating_sub(late);
                if !grace.is_zero() {
                    return Ok(Next::Wait(grace.min(limit).max(EXIT_POLL)));
                }
                // Play what is left once. After that, silence lasts until a
                // whole block is ready, so that it does not chop up a trickle.
                if std::mem::replace(&mut starved.flushed, true) {
                    frames = 0;
                }
            } else {
                active.starved = None;
            }
        }
        let samples = if frames == 0 {
            BLOCK_SAMPLES
        } else {
            frames * CHANNELS
        };
        let input = if frames == 0 {
            None
        } else {
            self.decoded.take(&mut self.block.content[..samples]);
            Some(Input {
                epoch: active.epoch,
                start_frame: active.next_frame,
                samples: &self.block.content[..samples],
            })
        };
        let rendered = self
            .session
            .render(
                self.session.id(),
                input,
                [None, None],
                &mut self.block.rendered[..samples],
            )
            .map_err(|_| Error::Internal)?;
        self.block.encode(samples);
        let now = Instant::now();
        let length = Duration::from_secs(1) * (samples / CHANNELS) as u32 / SAMPLE_RATE;
        self.paced =
            self.paced.max(now.checked_sub(BURST).unwrap_or(now)) + length / self.timing.speed;
        if rendered.primary_frames > 0 {
            active.next_frame += rendered.primary_frames;
            lock(&self.shared).frame = active.next_frame;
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
