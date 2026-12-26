// SPDX-License-Identifier: Apache-2.0
//! Opus on both sides, and the queues between the renderer and the thread of an endpoint.
//! The renderer only copies: it never waits, allocates or encodes.

use crate::{
    bounded_queue::{queue, Emptier, Filler},
    io::{
        Block, Clock, Coding, Epoch, Format, Input, Line, Moment, Output, OwnClock, RawTime, Read,
        Samples, SamplesMut,
    },
};
use ropus::{Application, Bitrate, Channels, DecodeMode, Decoder, Encoder};
use std::{
    collections::VecDeque,
    io::Write,
    num::{NonZeroU16, NonZeroU32},
    os::unix::net::UnixStream,
    sync::{
        atomic::{fence, AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread::JoinHandle,
};
use tokio::sync::Notify;

pub(super) const RATE: u64 = 48_000;
const CHANNELS: usize = 2;
/// 20 ms, which every implementation takes.
pub(super) const PACKET_FRAMES: usize = 960;
const PACKET_NS: u64 = 20_000_000;
/// The longest packet of Opus, 120 ms.
const LONGEST_FRAMES: usize = 5_760;
/// For the way from the renderer to the encoder.
const MARGIN_NS: u64 = 10_000_000;
/// The core moves a line by 1 ms in a second at most, without a new one.
const EVEN_NS: u64 = 1_000_000;
/// Sound goes through the queues in parts of 5 ms, however long the blocks and packets are.
const PART_FRAMES: usize = 240;
/// A third of a second.
const PARTS_OUT: usize = 64;
/// More than a second, as a sender can hold back sound until it is connected.
const PARTS_IN: usize = 256;
/// A longer hole is no loss, but another count.
const LONGEST_HOLE: u64 = 10 * RATE;

pub(super) const FORMAT: Format = Format {
    coding: Coding::Pcm,
    rate: NonZeroU32::new(RATE as u32).unwrap(),
    channels: NonZeroU16::new(CHANNELS as u16).unwrap(),
};

pub(super) fn frames_to_ns(frames: u64) -> u64 {
    (u128::from(frames) * 1_000_000_000 / u128::from(RATE)) as u64
}

fn ns_to_frames(ns: u64) -> u64 {
    (u128::from(ns) * u128::from(RATE)).div_ceil(1_000_000_000) as u64
}

// From the renderer to the listeners.

/// One place in the queue. It is filled in place, and only as far as there is sound.
struct Part {
    /// If it is one, there is no sound.
    line: Option<Line>,
    first: u64,
    due_ns: u64,
    frames: usize,
    samples: [f32; PART_FRAMES * CHANNELS],
}

/// Wakes the endpoint when it has nothing to wait for but sound. The renderer takes no lock
/// for it, and makes a system call only if the endpoint really sleeps.
///
/// A pair of sockets, as tokio has no safe way to wait for an eventfd.
pub(super) struct Bell {
    button: UnixStream,
    waiting: AtomicBool,
}

impl Bell {
    /// With the end that can be waited for.
    fn new() -> Option<(Self, UnixStream)> {
        let (button, ear) = UnixStream::pair().ok()?;
        button.set_nonblocking(true).ok()?;
        ear.set_nonblocking(true).ok()?;
        let waiting = AtomicBool::new(false);
        Some((Self { button, waiting }, ear))
    }

    fn ring(&self) {
        // Without room it has rung already, and is not heard yet.
        let _ = (&self.button).write(&[1]);
    }
}

pub(super) struct Sink {
    queue: Filler<Part>,
    bell: Arc<Bell>,
    lead_ns: Arc<AtomicU64>,
    /// Ends the endpoint with it.
    pub open: Option<Open>,
}

/// Ends an endpoint when the renderer's side is dropped. Everything is free after that.
pub(super) struct Open {
    pub closed: Arc<Notify>,
    pub thread: Option<JoinHandle<()>>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.closed.notify_one();
        if let Some(thread) = self.thread.take() {
            // After a panic there, everything is free too.
            let _ = thread.join();
        }
    }
}

impl Output for Sink {
    fn format(&self) -> Option<Format> {
        Some(FORMAT)
    }

    fn clock(&self) -> Option<Clock> {
        Some(Clock::Engine)
    }

    fn lead_ns(&self) -> u64 {
        self.lead_ns.load(Ordering::Relaxed)
    }

    fn begin(&mut self, line: Line) -> bool {
        // `bus` is not used: two endpoints with the same sound encode it twice so far.
        if line.format != FORMAT || line.clock != Clock::Engine {
            return false;
        }
        // The first block after it rings, if somebody sleeps.
        self.queue.fill(|part| {
            part.line = Some(line);
            true
        })
    }

    fn write(&mut self, block: Block<'_>) -> bool {
        let Samples::Pcm(from) = block.samples else {
            return false;
        };
        let mut taken = true;
        for (index, from) in from.chunks(PART_FRAMES * CHANNELS).enumerate() {
            let before = (index * PART_FRAMES) as u64;
            taken &= self.queue.fill(|part| {
                part.line = None;
                part.first = block.first + before;
                part.due_ns = block.due.after(frames_to_ns(before)).ns();
                part.frames = from.len() / CHANNELS;
                part.samples[..from.len()].copy_from_slice(from);
                true
            });
        }
        // Either this sees that the endpoint waits, or that one sees the sound.
        fence(Ordering::SeqCst);
        if self.bell.waiting.load(Ordering::Relaxed)
            && self.bell.waiting.swap(false, Ordering::Relaxed)
        {
            self.bell.ring();
        }
        taken
    }
}

/// One packet for all listeners.
#[derive(Clone, Debug)]
pub(super) struct Packet {
    /// In frames, without an end: str0m sends its low 32 bits.
    pub time: u64,
    /// The time to send it at. That of `time` in the reports to the listeners, too.
    pub at: RawTime,
    /// The first after a break.
    pub begins: bool,
    pub bytes: Arc<[u8]>,
}

/// Encodes once, however many listen.
pub(super) struct Source {
    queue: Emptier<Part>,
    bell: Arc<Bell>,
    /// Until somebody waits for it.
    pub ear: Option<UnixStream>,
    encoder: Encoder,
    lead_ns: Arc<AtomicU64>,
    delay_ns: u64,
    /// By how many frames the sound comes out of a decoder later than it went in.
    late_frames: u64,
    pending: Vec<f32>,
    /// Of the first pending frame: its number, and the time that it is due.
    first: u64,
    due_ns: u64,
    /// The time stamp of the first pending frame.
    time: u64,
    begun: bool,
    begins: bool,
    /// Whether anybody is there. If not, time goes on, but nothing is encoded.
    listened: bool,
    /// Encoded, and too early to be sent.
    pub ready: VecDeque<Packet>,
}

fn encoder(bitrate: u32) -> Option<Encoder> {
    Encoder::builder(RATE as u32, Channels::Stereo, Application::Audio)
        .bitrate(Bitrate::Bits(bitrate))
        .build()
        .ok()
}

pub(super) fn output(bitrate: u32, delay_ms: u32) -> Option<(Sink, Source)> {
    let (filler, emptier) = queue(PARTS_OUT, || Part {
        line: None,
        first: 0,
        due_ns: 0,
        frames: 0,
        samples: [0.0; PART_FRAMES * CHANNELS],
    });
    let (bell, ear) = Bell::new()?;
    let bell = Arc::new(bell);
    let encoder = encoder(bitrate)?;
    let lead_ns = Arc::new(AtomicU64::new(0));
    let mut source = Source {
        queue: emptier,
        bell: bell.clone(),
        ear: Some(ear),
        late_frames: encoder.lookahead().into(),
        encoder,
        lead_ns: lead_ns.clone(),
        delay_ns: 0,
        pending: Vec::with_capacity(PACKET_FRAMES * CHANNELS),
        first: 0,
        due_ns: 0,
        time: 0,
        begun: false,
        begins: true,
        listened: false,
        ready: VecDeque::new(),
    };
    source.set_delay(delay_ms);
    let sink = Sink {
        queue: filler,
        bell,
        lead_ns,
        open: None,
    };
    Some((sink, source))
}

impl Source {
    pub fn set_delay(&mut self, delay_ms: u32) {
        self.delay_ns = u64::from(delay_ms) * 1_000_000;
        let lead = self.delay_ns + frames_to_ns(self.late_frames) + PACKET_NS + MARGIN_NS;
        self.lead_ns.store(lead, Ordering::Relaxed);
    }

    pub fn set_bitrate(&mut self, bitrate: u32) {
        // It was in the range of the settings.
        let _ = self.encoder.set_bitrate(Bitrate::Bits(bitrate));
    }

    pub fn set_listened(&mut self, listened: bool) {
        if listened && !self.listened {
            // What came for nobody is old by now.
            self.encode();
            self.begins = true;
        }
        self.listened = listened;
    }

    /// Encodes all that the renderer has given.
    pub fn encode(&mut self) {
        // One part at a time in this buffer, as the queue is part of `self`.
        let mut samples = [0.0; PART_FRAMES * CHANNELS];
        loop {
            let given = self.queue.front(|part| {
                let used = part.frames * CHANNELS;
                if part.line.is_none() {
                    samples[..used].copy_from_slice(&part.samples[..used]);
                }
                (part.line, part.first, part.due_ns, used)
            });
            let Some((line, first, due_ns, used)) = given else {
                return;
            };
            self.queue.drop_front();
            match line {
                Some(line) => self.begin(line),
                None => self.take(first, due_ns, &samples[..used]),
            }
        }
    }

    /// When to come again for the sound, after [`encode`](Self::encode) at `now`. The
    /// renderer is early enough that a packet is whole when it has to leave. If it is not,
    /// or if there is no sound, `None`: the bell rings with the next block.
    pub fn next(&mut self, now: RawTime) -> Option<RawTime> {
        // While there is sound, it never sleeps for long, whatever the times say.
        let soon = |at: RawTime| Some(at.min(now.after(2 * PACKET_NS)));
        if let Some(packet) = self.ready.front() {
            return soon(packet.at);
        }
        if !self.listened {
            return None;
        }
        let at = self.send_at(self.due_ns);
        if self.begun && at > now {
            return soon(at);
        }
        self.bell.waiting.store(true, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        // Something came just now.
        self.queue.front(|_| ()).map(|()| now)
    }

    fn begin(&mut self, line: Line) {
        let due = line.due.ns();
        // If it only goes on evenly, nobody may hear a gap.
        let next = self.first + (self.pending.len() / CHANNELS) as u64;
        if self.begun && line.first >= next {
            let due_ns = self.due_ns + frames_to_ns(line.first - self.first);
            if due.abs_diff(due_ns) <= EVEN_NS {
                return;
            }
        }
        // What is replaced was never sent, so its time stamps are free again.
        while self
            .ready
            .back()
            .is_some_and(|packet| packet.at >= self.send_at(due))
        {
            if let Some(packet) = self.ready.pop_back() {
                self.time = packet.time;
                self.due_ns = packet.at.ns() + (self.due_ns - self.send_at(self.due_ns).ns());
            }
        }
        // Time stamps go on as the time does, and never back.
        let passed = if self.begun {
            ns_to_frames(due.saturating_sub(self.due_ns))
        } else {
            0
        };
        self.restart(line.first, due, self.time + passed);
    }

    fn restart(&mut self, first: u64, due_ns: u64, time: u64) {
        self.pending.clear();
        (self.first, self.due_ns, self.time) = (first, due_ns, time);
        (self.begun, self.begins) = (true, true);
    }

    fn take(&mut self, first: u64, due_ns: u64, mut samples: &[f32]) {
        if !self.begun {
            return;
        }
        let next = self.first + (self.pending.len() / CHANNELS) as u64;
        if first < next {
            return;
        }
        let hole = first - next;
        if hole > RATE {
            self.restart(first, due_ns, self.time + (first - self.first));
        } else {
            // Silence, so that a listener does not take it for a loss and invent sound.
            for _ in 0..hole {
                self.push(&[0.0; CHANNELS]);
            }
        }
        // The core glides `due_ns` a little. The time of a packet follows it.
        let before = frames_to_ns((self.pending.len() / CHANNELS) as u64);
        self.due_ns = due_ns.saturating_sub(before);
        while !samples.is_empty() {
            let room = PACKET_FRAMES * CHANNELS - self.pending.len();
            let (now, later) = samples.split_at(room.min(samples.len()));
            self.push(now);
            samples = later;
        }
    }

    /// At most as much as fills a packet.
    fn push(&mut self, samples: &[f32]) {
        // A mix can be louder than full scale. ropus limits that too, but makes the loudest
        // sample of all out of NaN, and its analysis sees the unlimited sound.
        let limit = |&sample: &f32| {
            if sample.is_nan() {
                0.0
            } else {
                sample.clamp(-1.0, 1.0)
            }
        };
        self.pending.extend(samples.iter().map(limit));
        if self.pending.len() < PACKET_FRAMES * CHANNELS {
            return;
        }
        let mut bytes = [0; 1_275];
        let encoded = self
            .listened
            .then(|| self.encoder.encode_float(&self.pending, &mut bytes).ok());
        if let Some(length) = encoded.flatten() {
            self.ready.push_back(Packet {
                time: self.time,
                at: self.send_at(self.due_ns),
                begins: std::mem::take(&mut self.begins),
                bytes: bytes[..length].into(),
            });
        }
        self.pending.clear();
        self.first += PACKET_FRAMES as u64;
        self.time += PACKET_FRAMES as u64;
        self.due_ns += PACKET_NS;
    }

    fn send_at(&self, due_ns: u64) -> RawTime {
        RawTime::from_ns(due_ns.saturating_sub(self.delay_ns + frames_to_ns(self.late_frames)))
    }
}

// From a sender to the renderer.

struct Piece {
    epoch: Epoch,
    clock: OwnClock,
    first: u64,
    at: Option<Moment>,
    frames: usize,
    samples: [f32; PART_FRAMES * CHANNELS],
}

pub(super) struct Reader {
    queue: Emptier<Piece>,
    /// Frames of the oldest piece that were read already.
    done: usize,
    clock: Option<OwnClock>,
    /// The epoch and the number of the frame that comes next.
    next: Option<(Epoch, u64)>,
    pub open: Option<Open>,
}

pub(super) struct Feed {
    queue: Filler<Piece>,
    decoder: Decoder,
    /// Kept, as it is large, and filled anew by each packet.
    decoded: Box<[f32]>,
    clock: OwnClock,
    epoch: u64,
    next: Option<u64>,
    arrivals: Arrivals,
    /// All that never came.
    pub lost: u64,
}

pub(super) fn input() -> Option<(Reader, Feed)> {
    let clock = OwnClock::new();
    let (filler, emptier) = queue(PARTS_IN, || Piece {
        epoch: Epoch(0),
        clock,
        first: 0,
        at: None,
        frames: 0,
        samples: [0.0; PART_FRAMES * CHANNELS],
    });
    let reader = Reader {
        queue: emptier,
        done: 0,
        clock: None,
        next: None,
        open: None,
    };
    let feed = Feed {
        queue: filler,
        decoder: decoder()?,
        decoded: vec![0.0; LONGEST_FRAMES * CHANNELS].into(),
        clock,
        epoch: 0,
        next: None,
        arrivals: Arrivals::default(),
        lost: 0,
    };
    Some((reader, feed))
}

fn decoder() -> Option<Decoder> {
    Decoder::new(RATE as u32, Channels::Stereo).ok()
}

impl Input for Reader {
    fn format(&self) -> Option<Format> {
        Some(FORMAT)
    }

    fn clock(&self) -> Option<Clock> {
        self.clock.map(Clock::Own)
    }

    fn read(&mut self, into: SamplesMut<'_>) -> Read {
        let SamplesMut::Pcm(into) = into else {
            return Read::Empty;
        };
        let (done, next, clock) = (self.done, &mut self.next, &mut self.clock);
        let read = self.queue.front(|piece| {
            let epoch = piece.epoch;
            let first = piece.first + done as u64;
            *clock = Some(piece.clock);
            // Lost on the way, or because nobody read.
            if let Some((_, from)) = next.filter(|&(last, from)| last == epoch && from < first) {
                *next = Some((epoch, first));
                let frames = first - from;
                let lost = Read::Lost {
                    epoch,
                    first: from,
                    frames,
                };
                return (lost, done, false);
            }
            let frames = (piece.frames - done).min(into.len() / CHANNELS);
            into[..frames * CHANNELS]
                .copy_from_slice(&piece.samples[done * CHANNELS..][..frames * CHANNELS]);
            let at = piece.at.map(|at| Moment {
                at: at.at.after(frames_to_ns(done as u64)),
                ..at
            });
            *next = Some((epoch, first + frames as u64));
            let read = Read::Frames {
                epoch,
                first,
                frames,
                at,
            };
            (read, done + frames, done + frames == piece.frames)
        });
        let Some((read, done, is_used_up)) = read else {
            return Read::Empty;
        };
        self.done = done;
        if is_used_up {
            self.queue.drop_front();
            self.done = 0;
        }
        read
    }
}

impl Feed {
    /// Another sender: another clock and another count.
    pub fn restart(&mut self) {
        if let Some(decoder) = decoder() {
            self.decoder = decoder;
        }
        self.clock = OwnClock::new();
        self.epoch += 1;
        self.next = None;
        self.arrivals = Arrivals::default();
    }

    /// One packet, in order. `round_trip_ns` is the time to the sender and back.
    pub fn take(&mut self, time: u64, bytes: &[u8], arrived: Moment, round_trip_ns: Option<u64>) {
        let too_far = |next: u64| {
            time + LONGEST_FRAMES as u64 <= next || time.saturating_sub(next) > LONGEST_HOLE
        };
        if self.next.is_some_and(too_far) {
            self.restart();
        }
        if let Some(lost) = self
            .next
            .and_then(|next| time.checked_sub(next))
            .filter(|&lost| lost > 0)
        {
            self.lost += lost;
            // What the decoder makes up is not passed on, but the sound after it gets
            // better if the decoder knows of the loss.
            for _ in 0..(lost / PACKET_FRAMES as u64).clamp(1, 5) {
                let _ = self
                    .decoder
                    .decode_float(&[], &mut self.decoded, DecodeMode::Normal);
            }
        }
        let Ok(frames) = self
            .decoder
            .decode_float(bytes, &mut self.decoded, DecodeMode::Normal)
        else {
            return;
        };
        // GStreamer counts its first packet without what the encoder holds back, so the second
        // one begins before the end of the first. No frame is passed on twice.
        let twice = self.next.map_or(0, |next| next.saturating_sub(time)) as usize;
        if twice >= frames {
            return;
        }
        self.next = Some(time + frames as u64);
        let at = self.arrivals.take(time, arrived, round_trip_ns);
        for (index, part) in self.decoded[twice * CHANNELS..frames * CHANNELS]
            .chunks(PART_FRAMES * CHANNELS)
            .enumerate()
        {
            let before = (twice + index * PART_FRAMES) as u64;
            // If nobody reads, the reader sees the hole in the count.
            self.queue.fill(|piece| {
                piece.epoch = Epoch(self.epoch);
                piece.clock = self.clock;
                piece.first = time + before;
                piece.at = at.map(|at| Moment {
                    at: at.at.after(frames_to_ns(before)),
                    ..at
                });
                piece.frames = part.len() / CHANNELS;
                piece.samples[..part.len()].copy_from_slice(part);
                true
            });
        }
    }
}

/// When the sender sent, on our clock. The packet that was fastest within the last seconds
/// had the least delay, and that is at most a round trip.
#[derive(Default)]
struct Arrivals {
    /// The least of arrival minus time stamp, and since when it is collected.
    now: Option<(i64, u64)>,
    before: Option<i64>,
}

impl Arrivals {
    /// Long enough for a quiet moment in a busy network. The clocks move by less than 1 ms
    /// meanwhile, at 100 parts in a million.
    const WINDOW_NS: u64 = 5_000_000_000;
    /// That movement, and the sound that Opus holds back at the sender.
    const ERROR_NS: u64 = 8_000_000;

    fn take(&mut self, time: u64, arrived: Moment, round_trip_ns: Option<u64>) -> Option<Moment> {
        let arrived_ns = arrived.at.ns();
        let since = i64::try_from(frames_to_ns(time)).ok()?;
        let offset = i64::try_from(arrived_ns).ok()?.checked_sub(since)?;
        match &mut self.now {
            Some((least, begun)) if arrived_ns.saturating_sub(*begun) < Self::WINDOW_NS => {
                *least = offset.min(*least);
            }
            now => self.before = now.replace((offset, arrived_ns)).map(|(least, _)| least),
        }
        let least = self.now.map(|(least, _)| least).into_iter();
        let least = least.chain(self.before).min()?;
        Some(Moment {
            at: RawTime::from_ns(u64::try_from(least.checked_add(since)?).ok()?),
            error_ns: round_trip_ns? + arrived.error_ns + Self::ERROR_NS,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(ns: u64) -> Moment {
        Moment {
            at: RawTime::from_ns(ns),
            error_ns: 0,
        }
    }

    fn line(first: u64, due_ns: u64) -> Line {
        Line {
            format: FORMAT,
            clock: Clock::Engine,
            first,
            due: RawTime::from_ns(due_ns),
            reference_ns: None,
            bus: None,
        }
    }

    fn tone(first: u64, frames: usize) -> Vec<f32> {
        (first..first + frames as u64)
            .flat_map(|frame| {
                let turn = frame as f32 / RATE as f32 * std::f32::consts::TAU;
                [(turn * 440.0).sin() * 0.5, (turn * 1_000.0).sin() * 0.25]
            })
            .collect()
    }

    /// Packets of ten blocks of 5 ms are due evenly, and those of a new line replace them.
    #[test]
    fn paces_and_replaces() {
        let (mut sink, mut source) = output(192_000, 100).unwrap();
        source.set_listened(true);
        let early = 100_000_000 + frames_to_ns(source.late_frames);
        assert_eq!(sink.lead_ns(), early + 30_000_000);
        let give = |sink: &mut Sink, first: u64, due_ns: u64| {
            for index in 0..20 {
                assert!(sink.write(Block {
                    first: first + index * 240,
                    due: RawTime::from_ns(due_ns + index * 5_000_000),
                    samples: Samples::Pcm(&tone(first + index * 240, 240)),
                }));
            }
        };
        let second = 1_000_000_000;
        assert!(sink.begin(line(7_000, second)));
        give(&mut sink, 7_000, second);
        source.encode();
        let seen: Vec<_> = source
            .ready
            .iter()
            .map(|packet| (packet.time, packet.at.ns(), packet.begins))
            .collect();
        assert_eq!(
            seen,
            (0..5)
                .map(|n| (n * 960, second - early + n * PACKET_NS, n == 0))
                .collect::<Vec<_>>()
        );
        // The first two are sent; the third is due just when the new line begins.
        source.ready.drain(..2);
        let due = second + 2 * PACKET_NS;
        assert!(sink.begin(line(50_000, due + 10_000_000)));
        give(&mut sink, 50_000, due + 10_000_000);
        source.encode();
        let seen: Vec<_> = source
            .ready
            .iter()
            .map(|packet| (packet.time, packet.begins))
            .collect();
        // One packet of the old line is due before the new one, which starts 10 ms after it.
        assert_eq!(seen[..3], [(1_920, false), (2_880, true), (3_840, false)]);
    }

    /// What leaves when, in made-up time. The blocks come at the given times. Whoever sends
    /// either looks every 5 ms, or sleeps until `next` says or the bell rings.
    fn leave(blocks: &[(u64, u64, u64, usize)], sleeps: bool) -> (Vec<(u64, u64, Vec<u8>)>, u32) {
        use std::io::Read as _;
        const STEP: u64 = 100_000;
        let (mut sink, mut source) = output(64_000, 0).unwrap();
        let mut ear = source.ear.take().unwrap();
        source.set_listened(true);
        let (mut left, mut turns, mut at) = (Vec::new(), 0, Some(0));
        let mut blocks = blocks.iter().peekable();
        let mut last = None;
        for now in (0..1_500_000_000).step_by(STEP as usize) {
            while let Some(&&(comes, first, due_ns, frames)) =
                blocks.peek().filter(|block| block.0 <= now)
            {
                blocks.next();
                // A frame has no whole number of nanoseconds.
                let goes_on = last.is_some_and(|(next, due): (u64, u64)| {
                    next == first && due.abs_diff(due_ns) <= 1
                });
                if !goes_on {
                    assert!(sink.begin(line(first, due_ns)));
                }
                assert!(sink.write(Block {
                    first,
                    due: RawTime::from_ns(due_ns),
                    samples: Samples::Pcm(&tone(first, frames)),
                }));
                last = Some((first + frames as u64, due_ns + frames_to_ns(frames as u64)));
                assert!(comes <= now);
            }
            let rang = sleeps && ear.read(&mut [0; 64]).is_ok();
            if !rang && at.is_none_or(|at| now < at) {
                continue;
            }
            turns += 1;
            source.encode();
            while let Some(packet) = source.ready.pop_front_if(|packet| packet.at.ns() <= now) {
                left.push((now, packet.time, packet.bytes.to_vec()));
            }
            at = if sleeps {
                source.next(RawTime::from_ns(now)).map(RawTime::ns)
            } else {
                Some(now + 5_000_000)
            };
        }
        (left, turns)
    }

    /// A block that comes after the last look, but before the endpoint says that it waits.
    #[test]
    fn looks_once_more_before_it_waits() {
        use std::io::Read as _;
        let (mut sink, mut source) = output(64_000, 0).unwrap();
        let mut ear = source.ear.take().unwrap();
        source.set_listened(true);
        source.encode();
        assert!(sink.begin(line(0, 1_000_000_000)));
        assert_eq!(source.next(RawTime::from_ns(5)), Some(RawTime::from_ns(5)));
        source.encode();
        let late = 2_000_000_000;
        assert_eq!(source.next(RawTime::from_ns(late)), None);
        assert!(ear.read(&mut [0; 8]).is_err());
        let sound = [0.1; 480];
        for index in 0..3 {
            assert!(sink.write(Block {
                first: index * 240,
                due: RawTime::from_ns(1_000_000_000 + index * 5_000_000),
                samples: Samples::Pcm(&sound),
            }));
        }
        // It rings once, not for each.
        assert_eq!(ear.read(&mut [0; 8]).unwrap(), 1);
        assert!(ear.read(&mut [0; 8]).is_err());
    }

    /// Blocks of several lengths, up to 20 ms late, after a silence that ends at any moment
    /// of the sleep. The same packets leave as if somebody looked every 5 ms, and none later.
    #[test]
    fn sleeps_without_missing_a_block() {
        let lead = 30_000_000 + frames_to_ns(312);
        for (round, frames) in [240, 64, 241, 480, 1_024]
            .into_iter()
            .cycle()
            .take(40)
            .enumerate()
        {
            let mut blocks: Vec<(u64, u64, u64, usize)> = Vec::new();
            // Two parts with silence between them, each at another moment.
            for start in [0, 700_300_000 + round as u64 * 1_300_000] {
                let first = start / 1_000;
                for index in 0..(400_000_000 / frames_to_ns(frames)) {
                    let since = index * frames;
                    let due_ns = start + lead + frames_to_ns(since);
                    // In order, but each with a delay of its own.
                    let late = (index * 7_919 + round as u64 * 104_729) % 20_000_000;
                    let before = blocks.last().map_or(0, |&(comes, ..)| comes);
                    let comes = (due_ns - lead + late * u64::from(index % 3 == 1)).max(before);
                    blocks.push((comes, first + since, due_ns, frames as usize));
                }
            }
            let (looked, _) = leave(&blocks, false);
            let (slept, turns) = leave(&blocks, true);
            assert!(looked.len() >= 38, "{}", looked.len());
            assert_eq!(slept.len(), looked.len(), "round {round}");
            for (slept, looked) in slept.iter().zip(&looked) {
                assert_eq!((slept.1, &slept.2), (looked.1, &looked.2), "round {round}");
                assert!(
                    slept.0 <= looked.0,
                    "round {round}: {} {}",
                    slept.0,
                    looked.0
                );
            }
            // A block for which a packet waits wakes it, but no other.
            assert!(
                turns as usize <= blocks.len() + looked.len() + 10,
                "{turns}"
            );

            // In time, it is one for each packet, and a few for each beginning. To look every
            // 5 ms was 300.
            for block in &mut blocks {
                block.0 = block.2 - lead;
            }
            let (left, turns) = leave(&blocks, true);
            assert_eq!(left.len(), looked.len());
            assert!(
                turns as usize <= left.len() + 10,
                "{turns} for {}",
                left.len()
            );
        }
    }

    /// Louder than full scale it stays loud, and neither wraps round nor ends anything.
    #[test]
    fn limits_a_loud_mix() {
        let mut peaks = Vec::new();
        for gain in [0.0, 2.0, 1e9, f32::INFINITY] {
            let (mut sink, mut source) = output(192_000, 0).unwrap();
            let (mut reader, mut feed) = input().unwrap();
            source.set_listened(true);
            assert!(sink.begin(line(0, 1_000_000_000)));
            for index in 0..40 {
                let mut loud = tone(index * 240, 240);
                loud.iter_mut().for_each(|sample| *sample *= gain);
                loud[7] = f32::NAN;
                assert!(sink.write(Block {
                    first: index * 240,
                    due: RawTime::from_ns(1_000_000_000 + index * 5_000_000),
                    samples: Samples::Pcm(&loud),
                }));
            }
            source.encode();
            for packet in &source.ready {
                feed.take(packet.time, &packet.bytes, exact(0), None);
            }
            let (mut buffer, mut peak) = ([0.0f32; 1_920], 0f32);
            while let Read::Frames { frames, .. } = reader.read(SamplesMut::Pcm(&mut buffer)) {
                assert!(buffer.iter().all(|sample| sample.is_finite()));
                peak = buffer[..frames * 2]
                    .iter()
                    .fold(peak, |peak, s| peak.max(s.abs()));
            }
            peaks.push(peak);
        }
        // Silence with NaN in it stays silent.
        assert!(peaks[0] < 0.001, "{peaks:?}");
        let loud = |peak: &f32| (0.8..2.0).contains(peak);
        assert!(peaks[1..].iter().all(loud), "{peaks:?}");
    }

    /// Only another bus, in the middle of a packet.
    #[test]
    fn goes_on_evenly_over_a_new_line() {
        let (mut sink, mut source) = output(64_000, 0).unwrap();
        source.set_listened(true);
        let give = |sink: &mut Sink, index: u64| {
            assert!(sink.write(Block {
                first: index * 480,
                due: RawTime::from_ns(1_000_000_000 + index * 10_000_000),
                samples: Samples::Pcm(&tone(index * 480, 480)),
            }));
        };
        assert!(sink.begin(line(0, 1_000_000_000)));
        (0..3).for_each(|index| give(&mut sink, index));
        assert!(sink.begin(line(3 * 480, 1_030_000_000)));
        (3..6).for_each(|index| give(&mut sink, index));
        source.encode();
        let seen: Vec<_> = source
            .ready
            .iter()
            .map(|packet| (packet.time, packet.begins))
            .collect();
        assert_eq!(seen, [(0, true), (960, false), (1_920, false)]);
        let other = Clock::Own(OwnClock::new());
        assert!(!sink.begin(Line {
            clock: other,
            ..line(0, 0)
        }));
    }

    #[test]
    fn has_room_for_a_stalled_encoder_and_then_refuses() {
        let (mut sink, _source) = output(64_000, 0).unwrap();
        let silence = [0.0; 480];
        let block = Block {
            first: 0,
            due: RawTime::from_ns(0),
            samples: Samples::Pcm(&silence),
        };
        assert_eq!((0..100).filter(|_| sink.write(block)).count(), PARTS_OUT);
        let long = [0.0; 3 * PART_FRAMES * CHANNELS];
        assert!(!sink.write(Block {
            samples: Samples::Pcm(&long),
            ..block
        }));
    }

    /// Encoded, sent with a loss, decoded and read in blocks of another size.
    #[test]
    fn passes_sound_and_says_what_was_lost() {
        let (mut sink, mut source) = output(192_000, 0).unwrap();
        source.set_listened(true);
        let late = source.late_frames;
        let (mut reader, mut feed) = input().unwrap();
        assert!(sink.begin(line(0, 1_000_000_000)));
        for index in 0..60 {
            assert!(sink.write(Block {
                first: index * 480,
                due: RawTime::from_ns(1_000_000_000 + index * 10_000_000),
                samples: Samples::Pcm(&tone(index * 480, 480)),
            }));
            // 40 ms at once, the most that the core gives.
            if index % 4 == 3 {
                source.encode();
            }
        }
        assert_eq!(source.ready.len(), 30);
        for (index, packet) in source.ready.iter().enumerate() {
            if index != 10 {
                let arrived = 5_000_000_000 + index as u64 * PACKET_NS + (index as u64 % 3) * 1_000;
                feed.take(packet.time, &packet.bytes, exact(arrived), Some(2_000_000));
            }
        }
        let (mut next, mut lost, mut error) = (0, Vec::new(), 0f32);
        // Not a part at a time, nor several.
        let mut buffer = [0.0; 302];
        loop {
            match reader.read(SamplesMut::Pcm(&mut buffer)) {
                Read::Frames {
                    epoch,
                    first,
                    frames,
                    at,
                } => {
                    assert_eq!((epoch, first), (Epoch(0), next));
                    let at = at.unwrap();
                    assert!(at.at.ns().abs_diff(5_000_000_000 + frames_to_ns(first)) <= 1);
                    assert_eq!(at.error_ns, 10_000_000);
                    // Not at the beginning, and not just after the loss.
                    if first > 2_000 && !(9_600..14_400).contains(&first) {
                        for (heard, sent) in
                            buffer[..frames * 2].iter().zip(tone(first - late, frames))
                        {
                            error = error.max((heard - sent).abs());
                        }
                    }
                    next += frames as u64;
                }
                Read::Lost { first, frames, .. } => {
                    assert_eq!(first, next);
                    lost.push((first, frames));
                    next += frames;
                }
                other => {
                    assert_eq!(other, Read::Empty);
                    break;
                }
            }
        }
        assert_eq!((next, lost), (30 * 960, vec![(9_600, 960)]));
        assert!(error < 0.03, "{error}");

        // It begins 300 frames before the end of the last one: these are not passed on again.
        feed.take(
            next - 300,
            &source.ready[0].bytes,
            exact(6_000_000_000),
            None,
        );
        let mut end = next;
        while let Read::Frames {
            epoch: Epoch(0),
            first,
            frames,
            ..
        } = reader.read(SamplesMut::Pcm(&mut [0.0; 1_920]))
        {
            assert_eq!(first, end);
            end += frames as u64;
        }
        assert_eq!(end, next + 660);

        let before = reader.clock();
        feed.restart();
        feed.take(77, &source.ready[0].bytes, exact(9_000_000_000), None);
        let read = reader.read(SamplesMut::Pcm(&mut buffer));
        assert!(
            matches!(
                read,
                Read::Frames {
                    epoch: Epoch(1),
                    first: 77,
                    at: None,
                    ..
                }
            ),
            "{read:?}"
        );
        assert_ne!(reader.clock(), before);
    }

    #[test]
    fn takes_the_fastest_packets_for_the_time() {
        let mut arrivals = Arrivals::default();
        for index in 0..1_000u64 {
            // Up to 30 ms late, now and then on time.
            let late = (index * 7 % 31) * 1_000_000;
            let sent = 3_000_000_000 + index * PACKET_NS;
            let at = arrivals
                .take(index * 960, exact(sent + late), Some(1_000_000))
                .unwrap();
            if index > 31 {
                assert_eq!(at.at.ns(), sent, "{index}");
            }
        }
    }
}
