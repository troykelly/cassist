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
    shared_time::{Answered, RawClock, Responder, Timeline, Wanted},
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
    net::SocketAddr,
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
/// stall is then caught up, unheard, because packets are sent well ahead. The
/// player always gets at least [`PERIOD_NS`] to fill an empty pipe again.
const PATIENCE_NS: u64 = 100 * MS;
/// Later than this, packets are left out rather than sent all at once.
const MAX_LATE: u64 = 50;
/// Silence goes on for so many packets (2 s) after the player stops. Then
/// nothing is sent until it plays again. Numbers and time go on.
const IDLE_PACKETS: u32 = 400;
/// Looks for a question in each [`PERIOD_NS`], whatever they find. Further questions
/// wait in the kernel, which drops what does not fit. So a flood costs little here,
/// and never a packet.
const MAX_QUESTIONS: u32 = 8;

/// Packets kept to be sent again: 640 ms, longer than any of them is of use.
const KEPT: usize = 128;
/// Packets sent again, for all speakers together: so many at once, and one more in each
/// [`PERIOD_NS`]. That is at most about as much as the music itself. Several speakers
/// often lose the same packets, so fewer at once would leave most of them without.
const MAX_REPEATS: u64 = 64;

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

type Datagram = [u8; HEADER_BYTES + AUDIO_BYTES];

struct Sender {
    shared: Arc<Shared>,
    /// The packets sent last, each at its number modulo [`KEPT`].
    sent: Box<[Option<(u64, Datagram)>]>,
    /// The period in which the allowance for repeats will be, or was, full again.
    repeats_full: u64,
    /// The last packet was sent when it was time for it. Otherwise this thread or the
    /// computer is too busy, and nothing is sent again.
    calm: bool,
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
    /// Since when the pipe of the player has been empty.
    dry: Option<u64>,
    /// Looks for a question since `counted`.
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
            sent: vec![None; KEPT].into(),
            repeats_full: 0,
            calm: true,
            clock,
            music,
            time,
            timeline,
            sequence: u16::from_ne_bytes([i, j]),
            epoll,
            timer,
            next: 0,
            idle: IDLE_PACKETS,
            dry: None,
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
        self.calm = due.saturating_sub(self.next) <= 1;
        while self.next <= due && self.idle < IDLE_PACKETS {
            let late = now - self.next * PERIOD_NS;
            let waited = self.dry.map_or(0, |since| now - since);
            let patient = late < PATIENCE_NS || waited < PERIOD_NS;
            let Some(audio) = self.audio(patient) else {
                self.dry.get_or_insert(now);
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
            self.dry = None;
            self.idle += 1;
            return Some(SILENCE);
        };
        self.idle = 0;
        match feed.take() {
            Taken::Audio => {
                self.dry = None;
                Some(feed.audio)
            }
            Taken::TooEarly => (!patient).then_some(SILENCE),
            Taken::End => {
                self.dry = None;
                slot.done = feed.id;
                let feed = slot.feed.take();
                drop(slot);
                drop(feed);
                Some(SILENCE)
            }
        }
    }

    fn send(&mut self, audio: &[u8; AUDIO_BYTES]) {
        let mut packet = [0; HEADER_BYTES + AUDIO_BYTES];
        let (header, payload) = packet.split_at_mut(HEADER_BYTES);
        header.copy_from_slice(&rtp_header(&self.timeline, self.sequence, self.next));
        let samples = payload.as_chunks_mut::<2>().0;
        for (sent, [low, high]) in samples.iter_mut().zip(audio.as_chunks::<2>().0) {
            *sent = [*high, *low];
        }
        // An unplugged cable is no reason to stop. The packet is lost.
        let _ = self.music.send(&packet);
        self.sent[self.next as usize % KEPT] = Some((self.next, packet));
    }

    /// Whatever is still here and allowed. The speaker asks again for the rest.
    fn repeat(&mut self, wanted: Wanted, to: SocketAddr, now: u64) {
        let Some(last) = self.next.checked_sub(1) else {
            return;
        };
        let period = now / PERIOD_NS;
        if !self.calm || wanted.ssrc != self.timeline.ssrc {
            return;
        }
        for place in (0..64_u16).filter(|place| wanted.missing & (1 << place) != 0) {
            let sequence = wanted.first.wrapping_add(place);
            let packet = kept_packet(self.sequence, last, sequence);
            let kept = packet.and_then(|packet| {
                let kept = self.sent[packet as usize % KEPT].as_ref()?;
                (kept.0 == packet).then_some(&kept.1)
            });
            let Some(kept) = kept else {
                continue;
            };
            let full = self.repeats_full.max(period) + 1;
            if full > period + MAX_REPEATS {
                return;
            }
            self.repeats_full = full;
            self.time.repeat(kept, to);
        }
    }

    fn answer(&mut self) -> io::Result<()> {
        let now = self.clock.now()?;
        if now - self.counted >= PERIOD_NS {
            self.counted = now;
            self.questions = 0;
        }
        while self.questions < MAX_QUESTIONS {
            // Counts whatever it finds. A damaged datagram wakes this thread and is
            // then not there, and strangers can send many of them.
            self.questions += 1;
            let answered = self.time.answer(Some(&self.timeline), || self.clock.now());
            match answered {
                Ok(Answered::Nothing) => break,
                Ok(Answered::Wanted(wanted, to)) => self.repeat(wanted, to, now),
                _ => {}
            }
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

/// The packet number that would have this sequence. `first` is the sequence of
/// packet 0 and `last` is the newest packet number. This is only a candidate:
/// the slot may already hold a later round. Both counters wrap; the distance
/// does not.
fn kept_packet(first: u16, last: u64, sequence: u16) -> Option<u64> {
    let newest = first.wrapping_add(last as u16);
    last.checked_sub(u64::from(newest.wrapping_sub(sequence)))
}

/// Number and time both count on when packets are left out, and wrap by themselves.
fn rtp_header(timeline: &Timeline, first: u16, packet: u64) -> [u8; HEADER_BYTES] {
    let sequence = first.wrapping_add(packet as u16);
    let frames = (packet as u32).wrapping_mul(PACKET_FRAMES as u32);
    let timestamp = timeline.timestamp.wrapping_add(frames);
    let mut header = [0; HEADER_BYTES];
    header[0] = 0x80;
    header[1] = PAYLOAD_TYPE;
    header[2..4].copy_from_slice(&sequence.to_be_bytes());
    header[4..8].copy_from_slice(&timestamp.to_be_bytes());
    header[8..].copy_from_slice(&timeline.ssrc.to_be_bytes());
    header
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtp::Packet;

    fn feed() -> (Feed, io::PipeWriter) {
        let (pipe, input) = io::pipe().unwrap();
        let flags = OFlag::from_bits_retain(fcntl(&pipe, FcntlArg::F_GETFL).unwrap());
        fcntl(&pipe, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK)).unwrap();
        let feed = Feed {
            id: 1,
            pipe,
            audio: [0; AUDIO_BYTES],
            filled: 0,
        };
        (feed, input)
    }

    #[test]
    fn a_packet_is_whole_whatever_pieces_it_came_in() {
        let (mut feed, mut input) = feed();
        let sound: Vec<u8> = (0..2 * AUDIO_BYTES + 4)
            .map(|index| (index % 251) as u8 + 1)
            .collect();
        assert!(matches!(feed.take(), Taken::TooEarly));
        io::Write::write_all(&mut input, &sound[..AUDIO_BYTES - 1]).unwrap();
        for _ in 0..3 {
            assert!(matches!(feed.take(), Taken::TooEarly));
        }
        io::Write::write_all(&mut input, &sound[AUDIO_BYTES - 1..]).unwrap();
        assert!(matches!(feed.take(), Taken::Audio));
        assert_eq!(feed.audio[..], sound[..AUDIO_BYTES]);
        assert!(matches!(feed.take(), Taken::Audio));
        assert_eq!(feed.audio[..], sound[AUDIO_BYTES..2 * AUDIO_BYTES]);
        // One last frame, and nothing old after it.
        assert!(matches!(feed.take(), Taken::TooEarly));
        drop(input);
        assert!(matches!(feed.take(), Taken::Audio));
        assert_eq!(feed.audio[..4], sound[2 * AUDIO_BYTES..]);
        assert!(feed.audio[4..].iter().all(|byte| *byte == 0));
        assert!(matches!(feed.take(), Taken::End));
    }

    #[test]
    fn number_and_time_go_on_together_for_weeks() {
        let timeline = Timeline {
            ssrc: 0x0102_0304,
            timestamp: u32::MAX - 5,
            starts: LEAD_NS,
        };
        let weeks = 50 * 86_400 * 200;
        for packet in [0, 1, 65_535, 65_536, 17_895_697, 17_895_698, weeks] {
            let header = rtp_header(&timeline, 65_000, packet);
            let parsed = Packet::parse(&header).unwrap();
            assert_eq!(parsed.payload_type, PAYLOAD_TYPE);
            assert_eq!(u64::from(parsed.sequence), (65_000 + packet) % 65_536);
            let frames = packet * PACKET_FRAMES as u64;
            let expected = (u64::from(timeline.timestamp) + frames) % (1 << 32);
            assert_eq!(u64::from(parsed.timestamp), expected);
            assert_eq!(parsed.ssrc, timeline.ssrc);
            // Each packet leaves exactly this long before it is due.
            assert_eq!(timeline.due(frames), Some(packet * PERIOD_NS + LEAD_NS));
        }
    }

    /// The lost packet still has a sequence from before the wrap. The newest
    /// packet is after it. A subtraction that stops at zero would miss it.
    /// The number is only a candidate; whether that slot still holds it is
    /// checked apart from this.
    #[test]
    fn a_lost_packet_keeps_its_place_across_the_wrap() {
        let timeline = Timeline {
            ssrc: 0x0102_0304,
            timestamp: u32::MAX - PACKET_FRAMES as u32,
            starts: LEAD_NS,
        };
        let first = u16::MAX - 4;
        let lost = 2_u64;
        let last = lost + KEPT as u64;
        let header = rtp_header(&timeline, first, lost);
        let sent = Packet::parse(&header).unwrap();
        assert_ne!(sent.sequence, 0);
        assert!(sent.sequence > first.wrapping_add(last as u16));
        let found = kept_packet(first, last, sent.sequence);
        assert_eq!(found, Some(lost));
        let frames = (lost as u32).wrapping_mul(PACKET_FRAMES as u32);
        assert_eq!(sent.timestamp, timeline.timestamp.wrapping_add(frames));
        assert_eq!(
            timeline.due(lost * PACKET_FRAMES as u64),
            Some(lost * PERIOD_NS + LEAD_NS)
        );
        let slot = found.unwrap() as usize % KEPT;
        let later = lost + KEPT as u64;
        assert!(later <= last);
        assert_eq!(later as usize % KEPT, slot);
        assert_ne!(later, lost);
    }
}
