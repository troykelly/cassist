// SPDX-License-Identifier: Apache-2.0
//! Sends what the player plays to speakers on the network, instead of `aplay`.
//!
//! One thread takes S16LE stereo from a pipe, as `aplay` would, and sends it by a
//! clock of its own. The clock and the stream never stop while the player runs,
//! whatever is played. The network can fail or be flooded without any effect on
//! the player: packets are then lost, and nothing waits for them.

use super::Error;
use crate::{
    rtp::MulticastSender,
    shared_time::{Answered, RawClock, Responder, Timeline},
    speaker_stream::{Address, LEAD_NS, PACKET_FRAMES, PAYLOAD_TYPE},
};
use nix::{
    errno::Errno,
    fcntl::{fcntl, FcntlArg, OFlag},
    sys::{
        epoll::{Epoll, EpollCreateFlags, EpollEvent, EpollFlags, EpollTimeout},
        eventfd::{EfdFlags, EventFd},
        time::TimeSpec,
        timerfd::{ClockId, Expiration, TimerFd, TimerFlags, TimerSetTimeFlags},
    },
};
use std::{
    fs::File,
    io::{self, PipeReader, Read},
    os::fd::OwnedFd,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle},
    time::Duration,
};

const MS: u64 = 1_000_000;
const PERIOD_NS: u64 = 5 * MS;
const HEADER_BYTES: usize = 12;
const AUDIO_BYTES: usize = PACKET_FRAMES * 4;
/// How long a packet waits for audio before silence is sent instead. A short
/// stall is then caught up, unheard, because packets are sent well ahead.
const PATIENCE_NS: u64 = 100 * MS;
/// Later than this, packets are left out rather than sent all at once.
const MAX_LATE: u64 = 50;
/// Silence goes on for so many packets (2 s) after the player stops. Then
/// nothing is sent until it plays again. Numbers and time go on.
const IDLE_PACKETS: u32 = 400;
/// Questions taken in each [`PERIOD_NS`]. Further ones wait in the kernel, which
/// drops what does not fit. So a flood costs little, and never a packet.
const MAX_QUESTIONS: u32 = 8;

const WAKE: u64 = 0;
const TIMER: u64 = 1;
const QUESTION: u64 = 2;

/// What one output of the player feeds.
struct Feed {
    id: u64,
    pipe: PipeReader,
    /// Audio for the next packet, as far as it has arrived.
    audio: [u8; AUDIO_BYTES],
    filled: usize,
}

enum Taken {
    /// `audio` is a whole packet, or the end filled up with silence.
    Audio,
    /// Not enough yet. Nothing was lost.
    TooEarly,
    /// All of it was taken before.
    End,
}

impl Feed {
    fn take(&mut self) -> Taken {
        while self.filled < AUDIO_BYTES {
            match self.pipe.read(&mut self.audio[self.filled..]) {
                Ok(count) if count > 0 => self.filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Taken::TooEarly,
                _ if self.filled == 0 => return Taken::End,
                _ => {
                    self.audio[self.filled..].fill(0);
                    break;
                }
            }
        }
        self.filled = 0;
        Taken::Audio
    }
}

#[derive(Default)]
struct Slot {
    feed: Option<Feed>,
    /// The latest feed begun, and the latest of which everything was sent.
    begun: u64,
    done: u64,
    /// The player wants the thread to end, or it has ended.
    closed: bool,
}

struct Shared {
    /// Held only for steps that never wait.
    slot: Mutex<Slot>,
    wake: EventFd,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn close(&self) {
        let feed = {
            let mut slot = self.lock();
            slot.closed = true;
            slot.feed.take()
        };
        // The player notices that nobody reads its pipe any more.
        drop(feed);
        let _ = self.wake.write(1);
    }
}

/// Ends its thread when dropped.
pub(super) struct Speakers {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Speakers {
    pub(super) fn start(address: Address) -> Result<Self, Error> {
        Self::try_start(address).map_err(|_| Error::SpeakersUnavailable)
    }

    fn try_start(address: Address) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            slot: Mutex::default(),
            wake: EventFd::from_flags(EfdFlags::EFD_CLOEXEC | EfdFlags::EFD_NONBLOCK)?,
        });
        let sender = Sender::new(address, Arc::clone(&shared))?;
        let thread = thread::Builder::new()
            .name("local-player-speakers".into())
            .spawn(move || sender.run())?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Replaces what was fed before. The pipe takes S16LE stereo at 48 kHz.
    pub(super) fn begin(&self) -> io::Result<(File, Playing)> {
        let (pipe, input) = io::pipe()?;
        let flags = OFlag::from_bits_retain(fcntl(&pipe, FcntlArg::F_GETFL)?);
        fcntl(&pipe, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        let (id, before) = {
            let mut slot = self.shared.lock();
            if slot.closed {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            slot.begun += 1;
            let id = slot.begun;
            let feed = Feed {
                id,
                pipe,
                audio: [0; AUDIO_BYTES],
                filled: 0,
            };
            (id, slot.feed.replace(feed))
        };
        drop(before);
        self.shared.wake.write(1)?;
        let shared = Arc::clone(&self.shared);
        Ok((OwnedFd::from(input).into(), Playing { shared, id }))
    }
}

impl Drop for Speakers {
    fn drop(&mut self) {
        self.shared.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// One feed. Dropping it discards what was not sent yet.
pub(super) struct Playing {
    shared: Arc<Shared>,
    id: u64,
}

impl Playing {
    /// Everything was sent. It is heard up to half a second later.
    pub(super) fn is_done(&self) -> io::Result<bool> {
        let slot = self.shared.lock();
        if slot.closed {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(slot.done >= self.id)
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        let mut slot = self.shared.lock();
        let feed = slot.feed.take_if(|feed| feed.id == self.id);
        drop(slot);
        drop(feed);
    }
}

struct Sender {
    shared: Arc<Shared>,
    clock: RawClock,
    music: MulticastSender,
    time: Responder,
    timeline: Timeline,
    sequence: u16,
    epoll: Epoll,
    timer: TimerFd,
    /// The packet to send next. Each has its own time, also if it is never sent.
    next: u64,
    /// Packets of silence since the player stopped.
    idle: u32,
    /// Questions taken since `counted`.
    questions: u32,
    counted: u64,
    listening: bool,
}

/// Also if the thread panics.
struct Closing(Arc<Shared>);

impl Drop for Closing {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Sender {
    fn new(address: Address, shared: Arc<Shared>) -> io::Result<Self> {
        let std::net::IpAddr::V4(local) = address.music().ip() else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        // One hop: it never leaves the local network. A speaker on this very
        // computer hears it too.
        let music = address.group(local)?.sender(address.music(), 1, true)?;
        let time = Responder::bind(address.time())?;
        let mut random = [0; 10];
        getrandom::fill(&mut random).map_err(|_| io::Error::other("local entropy unavailable"))?;
        let [a, b, c, d, e, f, g, h, i, j] = random;
        let clock = RawClock::new()?;
        let timeline = Timeline {
            ssrc: u32::from_ne_bytes([a, b, c, d]),
            timestamp: u32::from_ne_bytes([e, f, g, h]),
            starts: LEAD_NS,
        };
        let epoll = Epoll::new(EpollCreateFlags::EPOLL_CLOEXEC)?;
        let timer = TimerFd::new(
            ClockId::CLOCK_MONOTONIC,
            TimerFlags::TFD_NONBLOCK | TimerFlags::TFD_CLOEXEC,
        )?;
        let readable = |token| EpollEvent::new(EpollFlags::EPOLLIN, token);
        epoll.add(&shared.wake, readable(WAKE))?;
        epoll.add(&timer, readable(TIMER))?;
        Ok(Self {
            shared,
            clock,
            music,
            time,
            timeline,
            sequence: u16::from_ne_bytes([i, j]),
            epoll,
            timer,
            next: 0,
            idle: IDLE_PACKETS,
            questions: 0,
            counted: 0,
            listening: false,
        })
    }

    fn run(mut self) {
        let _closing = Closing(Arc::clone(&self.shared));
        // Only a clock or the kernel's own objects can fail here. The player then
        // reports a lost output.
        let _ = self.serve();
    }

    fn serve(&mut self) -> io::Result<()> {
        loop {
            if self.shared.lock().closed {
                return Ok(());
            }
            // Music first, always.
            let retry = self.send_due()?;
            self.answer()?;
            self.arm(retry)?;
            let mut events = [EpollEvent::empty(); 3];
            let count = match self.epoll.wait(&mut events, EpollTimeout::NONE) {
                Ok(count) => count,
                Err(Errno::EINTR) => 0,
                Err(error) => return Err(error.into()),
            };
            for event in &events[..count] {
                match event.data() {
                    WAKE => {
                        let _ = self.shared.wake.read();
                    }
                    TIMER => {
                        // Fails if it was set again in the meantime.
                        let _ = self.timer.wait();
                    }
                    _ => {}
                }
            }
        }
    }

    /// Sends all packets whose time has come. Returns when to look for audio
    /// again, if one of them still waits for it.
    fn send_due(&mut self) -> io::Result<Option<u64>> {
        let now = self.clock.now()?;
        // This one is the last whose time has come.
        let due = now / PERIOD_NS;
        if self.idle >= IDLE_PACKETS {
            if self.shared.lock().feed.is_none() {
                return Ok(None);
            }
            self.idle = 0;
            self.next = self.next.max(due + 1);
        } else if due.saturating_sub(self.next) > MAX_LATE {
            self.next = due;
        }
        while self.next <= due && self.idle < IDLE_PACKETS {
            let late = now - self.next * PERIOD_NS;
            let Some(audio) = self.audio(late < PATIENCE_NS) else {
                return Ok(Some(now + PERIOD_NS));
            };
            self.send(&audio);
            self.next += 1;
        }
        Ok(None)
    }

    /// Audio for the next packet: silence if there is none. `None` if it may
    /// still come, and `patient`.
    fn audio(&mut self, patient: bool) -> Option<[u8; AUDIO_BYTES]> {
        const SILENCE: [u8; AUDIO_BYTES] = [0; AUDIO_BYTES];
        let mut slot = self.shared.lock();
        let Some(feed) = &mut slot.feed else {
            drop(slot);
            self.idle += 1;
            return Some(SILENCE);
        };
        self.idle = 0;
        match feed.take() {
            Taken::Audio => Some(feed.audio),
            Taken::TooEarly => (!patient).then_some(SILENCE),
            Taken::End => {
                slot.done = feed.id;
                let feed = slot.feed.take();
                drop(slot);
                drop(feed);
                Some(SILENCE)
            }
        }
    }

    fn send(&self, audio: &[u8; AUDIO_BYTES]) {
        let mut packet = [0; HEADER_BYTES + AUDIO_BYTES];
        let (header, payload) = packet.split_at_mut(HEADER_BYTES);
        // Both count on when packets are left out, and wrap by themselves.
        let sequence = self.sequence.wrapping_add(self.next as u16);
        let frames = (self.next as u32).wrapping_mul(PACKET_FRAMES as u32);
        let timestamp = self.timeline.timestamp.wrapping_add(frames);
        header[0] = 0x80;
        header[1] = PAYLOAD_TYPE;
        header[2..4].copy_from_slice(&sequence.to_be_bytes());
        header[4..8].copy_from_slice(&timestamp.to_be_bytes());
        header[8..12].copy_from_slice(&self.timeline.ssrc.to_be_bytes());
        let samples = payload.as_chunks_mut::<2>().0;
        for (sent, [low, high]) in samples.iter_mut().zip(audio.as_chunks::<2>().0) {
            *sent = [*high, *low];
        }
        // An unplugged cable is no reason to stop. The packet is lost.
        let _ = self.music.send(&packet);
    }

    fn answer(&mut self) -> io::Result<()> {
        let now = self.clock.now()?;
        if now - self.counted >= PERIOD_NS {
            self.counted = now;
            self.questions = 0;
        }
        while self.questions < MAX_QUESTIONS {
            let answered = self.time.answer(Some(&self.timeline), || self.clock.now());
            if matches!(answered, Ok(Answered::Nothing)) {
                break;
            }
            // Anything else counts, also an error. Strangers can cause those.
            self.questions += 1;
        }
        let listen = self.questions < MAX_QUESTIONS;
        if listen != self.listening {
            let socket = self.time.socket();
            if listen {
                let readable = EpollEvent::new(EpollFlags::EPOLLIN, QUESTION);
                self.epoll.add(socket, readable)?;
            } else {
                self.epoll.delete(socket)?;
            }
            self.listening = listen;
        }
        Ok(())
    }

    fn arm(&self, retry: Option<u64>) -> io::Result<()> {
        let packet = (self.idle < IDLE_PACKETS).then_some(self.next * PERIOD_NS);
        let questions = (!self.listening).then_some(self.counted + PERIOD_NS);
        let Some(at) = retry.or(packet).into_iter().chain(questions).min() else {
            return Ok(self.timer.unset()?);
        };
        // Zero would switch the timer off.
        let wait = at.saturating_sub(self.clock.now()?).max(1);
        let wait = TimeSpec::from_duration(Duration::from_nanos(wait));
        self.timer
            .set(Expiration::OneShot(wait), TimerSetTimeFlags::empty())?;
        Ok(())
    }
}
