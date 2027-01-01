// SPDX-License-Identifier: Apache-2.0
//! One speaker: plays the stream of a player at the time the player names.
//!
//! The card plays all the time, silence if there is nothing else. Its position
//! tells when the next sample written to it will be heard. That sample is then the
//! one of the stream that is due at that moment. So nothing depends on how fast a
//! program or a card starts. See `docs/speaker.md`.

mod buffer;
mod card;
mod filter;
mod gap;
mod output;
mod repair;
mod speed;

use crate::{
    rate::Speed,
    rtp::{MulticastReceiver, Packet, MAX_DATAGRAM},
    shared_time::{Follower, Heard, RawClock, SAMPLE_RATE},
    speaker_stream::{Address, PACKET_FRAMES},
};
use buffer::{Buffer, REACH_NS};
use card::Position;
use filter::Filter;
use gap::Fade;
use nix::{
    errno::Errno,
    sys::epoll::{Epoll, EpollCreateFlags, EpollEvent, EpollFlags, EpollTimeout},
};
use output::Output;
use repair::Repair;
use speed::Place;
use std::{
    ffi::OsString,
    io::{self, Write},
    net::{IpAddr, UdpSocket},
    path::PathBuf,
};

const MS: u64 = 1_000_000;
const USAGE: &str = "invalid_arguments";

const ASK_EVERY: u64 = 200 * MS;
/// Not a multiple of the 4 or 10 ms in which some drivers move. Otherwise every look
/// could come at the same moment of a step.
const LOOK_EVERY: u64 = 21 * MS;
const RETRY_AFTER: u64 = 1_000 * MS;
/// After so long without music, the way to the player is looked for again: this
/// computer may have another address by now, or a new network interface. Answers
/// about the time prove nothing: they can go on although the group was left. While
/// the player sends nothing, this happens again and again, and harms nothing.
const REJOIN_AFTER: u64 = 10_000 * MS;
/// Written to the card at once: 21 ms, one page of the pipe.
const BLOCK_FRAMES: usize = 1_024;
const BLOCK_BYTES: usize = BLOCK_FRAMES * 4;
/// Further off than this (5 ms), the stream is taken up at the right sample again.
const MAX_OFF: f64 = 240.0;
/// Silence is better than music at a time that is known less well than this. Two
/// speakers can then be twice as far apart, and from about 50 ms on that is an echo.
const MAX_ERROR_NS: u64 = 25 * MS;
/// But it begins only below this, or it could go on and off all the time.
const MAX_START_ERROR_NS: u64 = 20 * MS;
/// A better word about the time is said only after it has been true for so long.
const CALM: u64 = 10_000 * MS;
/// Known this well, the time tells whether a packet belongs here at all. It can be
/// known better by the time that the packet is due.
const MAX_TAKE_ERROR_NS: u64 = 50 * MS;
/// Datagrams taken before anything else gets its turn.
const MAX_DATAGRAMS: usize = 64;
/// Writes to the output before that. A real card is far slower, but nothing else could
/// go on beside a program that takes everything at once.
const MAX_WRITES: usize = 16;
/// More would leave too little time for the network, or reach back to packets that are
/// not kept any more.
const MAX_SHIFT_MS: i64 = 200;

const MUSIC: u64 = 0;
const TIME: u64 = 1;
const CARD: u64 = 2;
const REPEATED: u64 = 3;

struct Options {
    from: Address,
    aplay: PathBuf,
    device: String,
    /// By how much the sound leaves the card before it is due. Negative for later.
    earlier_ns: i64,
}

fn options(mut args: impl Iterator<Item = OsString>) -> Result<Options, &'static str> {
    let (mut from, mut aplay, mut device) = (None, None, None);
    let (mut earlier, mut later) = (None, None);
    while let Some(name) = args.next() {
        let slot = match name.to_str() {
            Some("--from") => &mut from,
            Some("--aplay") => &mut aplay,
            Some("--device") => &mut device,
            Some("--earlier") => &mut earlier,
            Some("--later") => &mut later,
            _ => return Err(USAGE),
        };
        let value = args.next().ok_or(USAGE)?;
        if slot.replace(value).is_some() {
            return Err(USAGE);
        }
    }
    let text = |value: Option<OsString>| value.and_then(|value| value.into_string().ok());
    let from = text(from).ok_or(USAGE)?;
    let from = from.parse().ok().and_then(Address::new);
    let device = text(device).ok_or(USAGE)?;
    // Only then does `aplay` itself hold the card, so that its position is known.
    if !device.starts_with("plughw:") || device.len() > 128 || device.chars().any(char::is_control)
    {
        return Err("unsupported_device");
    }
    let milliseconds = |value: Option<OsString>| match value {
        None => Ok(None),
        Some(value) => {
            let value = value.to_str().and_then(|value| value.parse().ok());
            let value = value.filter(|value| (0..=MAX_SHIFT_MS).contains(value));
            value.map(Some).ok_or("shift_refused")
        }
    };
    let shift = match (milliseconds(earlier)?, milliseconds(later)?) {
        (Some(_), Some(_)) => return Err(USAGE),
        (earlier, later) => earlier.unwrap_or(0) - later.unwrap_or(0),
    };
    Ok(Options {
        earlier_ns: shift * MS as i64,
        from: from.ok_or("speakers_address_refused")?,
        aplay: aplay
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(USAGE)?,
        device,
    })
}

/// Runs until the process is ended. Failures print one short category.
pub fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let result = options(args).and_then(|options| {
        Speaker::new(options)
            .and_then(|mut speaker| speaker.serve())
            .map_err(|_| "speaker_unavailable")
    });
    result.map_err(|category| {
        report(category);
        io::Error::from(io::ErrorKind::Other)
    })
}

fn report(category: &str) {
    let _ = writeln!(io::stderr(), "{category}");
}

/// What is to be heard, and when.
struct Stream {
    follower: Follower,
    buffer: Buffer,
    /// By how much the sound leaves the card before it is due. Negative for later.
    earlier_ns: i64,
    /// Place of the next frame to be written. `None` while silent.
    cursor: Option<Place>,
    /// How far the time of the latest block can be wrong.
    error_ns: u64,
    speed: Speed,
    filter: Filter,
    fade: Fade,
}

/// What the owner is told while it plays, from best to worst. Only up to 10 ms is it
/// called in sync.
const WORDS: [(u64, &str); 3] = [
    (5 * MS, "in_sync_within_5_ms"),
    (10 * MS, "in_sync_within_10_ms"),
    // The greatest error with which it plays, and what it may be catching up.
    (u64::MAX, "playing_within_30_ms"),
];

fn word_for(error_ns: u64) -> &'static str {
    let found = WORDS.iter().find(|(most, _)| error_ns <= *most);
    found.map_or(WORDS[2].1, |(_, word)| word)
}

/// `None` for anything that is not about the time. It is less than every other rank, so
/// the first word after it is said at once.
fn rank(word: &str) -> Option<usize> {
    WORDS.iter().position(|(_, known)| *known == word)
}

impl Stream {
    /// Takes a packet only if it is due soon. Otherwise one forged packet could lead
    /// the stream to where no true one ever follows. Returns whether it was taken.
    fn take(&mut self, packet: &Packet<'_>, now: u64) -> bool {
        let due = self.follower.due(packet.ssrc, packet.timestamp, now);
        let due = due.filter(|due| due.error_ns <= MAX_TAKE_ERROR_NS);
        let soon = due.zip(i64::try_from(now).ok()).is_some_and(|(due, now)| {
            due.ns
                .checked_sub(now)
                .is_some_and(|wait| (0..REACH_NS).contains(&wait))
        });
        soon && self.buffer.insert(packet)
    }

    /// The place in the stream that is due at local time `heard`.
    fn due_at(&mut self, heard: i64, now: u64) -> Option<Place> {
        let ssrc = self.follower.ssrc()?;
        let known = self.buffer.latest(ssrc)?;
        let due = self.follower.due(ssrc, known, now)?;
        let most = match self.cursor {
            Some(_) => MAX_ERROR_NS,
            None => MAX_START_ERROR_NS,
        };
        if due.error_ns > most {
            return None;
        }
        self.error_ns = due.error_ns;
        let ns = heard.checked_sub(due.ns)?;
        let frames = ns as f64 * f64::from(SAMPLE_RATE) / 1e9;
        // The buffer finds nothing for a time that is far away.
        let known = Place {
            frame: known,
            part: 0.0,
        };
        (frames.abs() < f64::from(i32::MAX)).then(|| known.plus(frames))
    }

    /// Fills `block`, the first frame of which leaves the card at local time `heard`.
    fn fill(&mut self, heard: Option<i64>, now: u64, block: &mut [u8; BLOCK_BYTES]) {
        block.fill(0);
        // What comes after the card takes time too. The owner says how much.
        let heard = heard.and_then(|heard| heard.checked_add(self.earlier_ns));
        let Some(due) = heard.and_then(|heard| self.due_at(heard, now)) else {
            self.cursor = None;
            self.fade.reset();
            return;
        };
        let start = self
            .cursor
            .filter(|cursor| cursor.after(due).abs() <= MAX_OFF)
            .unwrap_or(due);
        let behind = due.after(start);
        // What it is still catching up counts too.
        self.error_ns += (behind.abs() * 1e9 / f64::from(SAMPLE_RATE)) as u64;
        let step = self.speed.next(behind, BLOCK_FRAMES);
        let buffer = &self.buffer;
        self.filter
            .load(start.frame, |timestamp| buffer.frame(timestamp));
        for (index, frame) in block.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let place = start.plus(index as f64 * step);
            *frame = self.sound(place.frame.wrapping_sub(start.frame) as usize, place);
        }
        let end = start.plus(BLOCK_FRAMES as f64 * step);
        // Nothing at all came for this time, so there is nothing to continue.
        let any = (0..=BLOCK_FRAMES)
            .step_by(PACKET_FRAMES)
            .any(|index| self.buffer.frame(start.plus(index as f64).frame).is_some());
        self.cursor = any.then_some(end);
    }

    /// One frame of S16LE stereo, so many frames after the beginning of the block. What is
    /// missing is silence, with soft edges.
    fn sound(&mut self, frames: usize, place: Place) -> [u8; 4] {
        let whole = |timestamp| self.buffer.frame(timestamp).is_some();
        // Outside of every packet. Between two frames, the first one counts.
        let edge = self.buffer.edge().filter(|_| whole(place.frame));
        let Some(edge) = edge else {
            self.fade.reset();
            return [0; 4];
        };
        let loudness = self.fade.next(place.frame, edge, whole);
        let sound = self.filter.at(frames, place.part);
        let [left, right] = sound.map(|value| {
            // The cast limits what goes beyond the loudest value.
            ((f64::from(value) * loudness).round() as i16).to_le_bytes()
        });
        [left[0], left[1], right[0], right[1]]
    }
}

/// The running output and what is known about its card.
struct Playing {
    output: Output,
    position: Position,
    /// Frames given to `aplay` since it started.
    written: u64,
    block: [u8; BLOCK_BYTES],
    /// Bytes of the block already given.
    given: usize,
}

struct Speaker {
    options: Options,
    clock: RawClock,
    epoll: Epoll,
    music: MulticastReceiver,
    /// Packets that were lost are asked for here, and come back here.
    repeated: UdpSocket,
    repair: Repair,
    repair_at: u64,
    stream: Stream,
    playing: Option<Playing>,
    ask_at: u64,
    look_at: u64,
    start_at: u64,
    /// When to look for the way to the player again. Put off by all music taken.
    rejoin_at: u64,
    /// Local time of the last packet that was kept, on either path.
    kept_at: Option<u64>,
    /// What was reported last, so that each change is reported once.
    reported: &'static str,
    /// Since when a better word about the time would be true, and the worst since then.
    better_since: Option<(u64, &'static str)>,
}

impl Speaker {
    fn new(options: Options) -> io::Result<Self> {
        let follower = Follower::connect(options.from.time())?;
        let music = join(options.from, follower.socket())?;
        let epoll = Epoll::new(EpollCreateFlags::EPOLL_CLOEXEC)?;
        let repeated = Follower::open(options.from.time())?;
        listen(&epoll, &music, follower.socket(), &repeated)?;
        let earlier_ns = options.earlier_ns;
        Ok(Self {
            options,
            clock: RawClock::new()?,
            epoll,
            music,
            repeated,
            repair: Repair::new(),
            repair_at: 0,
            stream: Stream {
                follower,
                buffer: Buffer::new(),
                earlier_ns,
                cursor: None,
                error_ns: 0,
                speed: Speed::new(SAMPLE_RATE),
                filter: Filter::new(),
                fade: Fade::default(),
            },
            playing: None,
            ask_at: 0,
            look_at: 0,
            start_at: 0,
            rejoin_at: REJOIN_AFTER,
            kept_at: None,
            reported: "",
            better_since: None,
        })
    }

    fn serve(&mut self) -> io::Result<()> {
        loop {
            self.turn()?;
            let next = match self.playing {
                Some(_) => self.ask_at.min(self.look_at),
                None => self.ask_at.min(self.start_at),
            };
            let wait = next.saturating_sub(self.clock.now()?).div_ceil(MS);
            let wait = EpollTimeout::from(u16::try_from(wait).unwrap_or(u16::MAX));
            let mut events = [EpollEvent::empty(); 4];
            match self.epoll.wait(&mut events, wait) {
                Ok(_) | Err(Errno::EINTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Everything that can be done without waiting.
    fn turn(&mut self) -> io::Result<()> {
        let now = self.clock.now()?;
        self.keep_time(now);
        // Not `now`: nothing is known about a time before the latest answer.
        let now_later = self.clock.now()?;
        // Before any packet of this turn. A packet can still be wanted 700 ms
        // after it arrived: 500 ms of lead and 200 ms of later output. Twice the
        // reach is the next bound that still holds it.
        self.forget_if_quiet(now_later);
        self.take_music(now_later);
        self.take_repeated(now_later);
        self.ask_again(now);
        if now >= self.rejoin_at {
            self.rejoin_at = now + REJOIN_AFTER;
            // Without a network, this fails until there is one again.
            let _ = self.rejoin();
        }
        if let Err(category) = self.play(now) {
            // The card or `aplay` failed. Everything else goes on.
            self.stop_playing();
            self.start_at = now + RETRY_AFTER;
            self.tell(category);
        }
        Ok(())
    }

    /// New sockets for the way that leads to the player now. Everything known about
    /// its clock stays: only the answers may have been missing.
    fn rejoin(&mut self) -> io::Result<()> {
        let socket = Follower::open(self.options.from.time())?;
        let music = join(self.options.from, &socket)?;
        let repeated = Follower::open(self.options.from.time())?;
        listen(&self.epoll, &music, &socket, &repeated)?;
        // All of it worked. The old ones leave `epoll` as they are closed.
        self.stream.follower.replace_socket(socket);
        self.music = music;
        self.repeated = repeated;
        Ok(())
    }

    fn tell(&mut self, category: &'static str) {
        if self.reported != category {
            self.reported = category;
            report(category);
        }
    }

    /// A worse word at once. A better one only after some time, and then the worst that
    /// was true meanwhile.
    fn tell_time(&mut self, now: u64) {
        let mut word = word_for(self.stream.error_ns);
        if rank(word) < rank(self.reported) {
            let (since, worst) = self.better_since.get_or_insert((now, word));
            if rank(word) > rank(worst) {
                *worst = word;
            }
            if now < since.saturating_add(CALM) {
                return;
            }
            word = *worst;
        }
        self.better_since = None;
        self.tell(word);
    }

    fn keep_time(&mut self, now: u64) {
        for _ in 0..MAX_DATAGRAMS {
            let clock = &self.clock;
            match self.stream.follower.hear(|| clock.now()) {
                Ok(Heard::Nothing) => break,
                Ok(Heard::Answer { restarted: true }) => self.stream.cursor = None,
                Ok(_) => {}
                // The network is away. The next question shows whether it is back.
                Err(_) => break,
            }
        }
        if now >= self.ask_at {
            self.ask_at = now + ASK_EVERY;
            let clock = &self.clock;
            let _ = self.stream.follower.ask(|| clock.now());
        }
    }

    /// The same acceptance as one datagram in `turn`: a packet that is not
    /// taken does not move when the last good one was kept.
    pub(super) fn take_one(&mut self, packet: &Packet<'_>, now: u64) -> bool {
        let taken = self.stream.take(packet, now);
        if taken {
            self.kept_at = Some(now);
        }
        taken
    }

    /// Local time of the last packet that was kept.
    pub(super) fn kept_at(&self) -> Option<u64> {
        self.kept_at
    }

    /// A quiet stretch longer than twice the reach is another stretch of the
    /// stream, even when the timestamp has wrapped back inside it.
    pub(super) fn forget_if_quiet(&mut self, now: u64) {
        let Some(kept) = self.kept_at else {
            return;
        };
        if now.saturating_sub(kept) < 2 * REACH_NS as u64 {
            return;
        }
        self.kept_at = None;
        self.stream.buffer.clear();
        self.stream.cursor = None;
        self.stream.fade.reset();
    }

    fn take_music(&mut self, now: u64) {
        for _ in 0..MAX_DATAGRAMS {
            match self.music.receive_packet() {
                Ok(Some(Ok(packet))) => {
                    if self.stream.take(&packet, now) {
                        self.kept_at = Some(now);
                        self.rejoin_at = now + REJOIN_AFTER;
                    }
                }
                Ok(Some(Err(_))) => {}
                Ok(None) | Err(_) => break,
            }
        }
    }

    /// Not a sign that the music itself still arrives, so this puts off no rejoin.
    fn take_repeated(&mut self, now: u64) {
        let mut bytes = [0; MAX_DATAGRAM + 1];
        for _ in 0..MAX_DATAGRAMS {
            // Any error can pass, and there is nothing to be done about it.
            let Ok(length) = self.repeated.recv(&mut bytes) else {
                break;
            };
            if let Ok(packet) = Packet::parse(&bytes[..length]) {
                if self.stream.take(&packet, now) {
                    self.kept_at = Some(now);
                }
            }
        }
    }

    fn ask_again(&mut self, now: u64) {
        let Some(cursor) = self.stream.cursor.filter(|_| now >= self.repair_at) else {
            return;
        };
        self.repair_at = now + LOOK_EVERY;
        if let Some(wanted) = self.repair.wanted(&self.stream.buffer, cursor, now) {
            let _ = self.repeated.send(&wanted.write());
        }
    }

    fn stop_playing(&mut self) {
        if let Some(playing) = self.playing.take() {
            let _ = self.epoll.delete(playing.output.pipe());
        }
        self.stream.cursor = None;
    }

    fn play(&mut self, now: u64) -> Result<(), &'static str> {
        if self.playing.is_none() {
            if now < self.start_at {
                return Ok(());
            }
            let output = Output::start(&self.options.aplay, &self.options.device)
                .map_err(|_| "output_unavailable")?;
            let writable = EpollEvent::new(EpollFlags::EPOLLOUT, CARD);
            self.epoll
                .add(output.pipe(), writable)
                .map_err(|_| "output_unavailable")?;
            self.playing = Some(Playing {
                output,
                position: Position::default(),
                written: 0,
                block: [0; BLOCK_BYTES],
                given: BLOCK_BYTES,
            });
            self.look_at = now;
        }
        let Some(playing) = &mut self.playing else {
            return Ok(());
        };
        if now >= self.look_at {
            self.look_at = now + LOOK_EVERY;
            let unsure = BLOCK_FRAMES as u64;
            playing
                .output
                .look(playing.written, unsure, &self.clock, &mut playing.position)?;
        }
        for _ in 0..MAX_WRITES {
            if playing.given == BLOCK_BYTES {
                let heard = playing.position.heard_at(playing.written);
                let now = self.clock.now().map_err(|_| "output_failed")?;
                self.stream.fill(heard, now, &mut playing.block);
                playing.written += BLOCK_FRAMES as u64;
                playing.given = 0;
            }
            match playing.output.write(&playing.block[playing.given..]) {
                Ok(count) if count > 0 => playing.given += count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                _ => return Err(playing.output.failure()),
            }
        }
        if self.stream.cursor.is_some() {
            self.tell_time(now);
        } else if playing.position.heard_at(0).is_some() {
            self.tell("waiting_for_player");
        }
        Ok(())
    }
}

/// The kernel has chosen the interface that leads to the player.
fn join(from: Address, time: &UdpSocket) -> io::Result<MulticastReceiver> {
    let IpAddr::V4(local) = time.local_addr()?.ip() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    from.group(local)?.join_shared(from.music())
}

fn listen(
    epoll: &Epoll,
    music: &MulticastReceiver,
    time: &UdpSocket,
    repeated: &UdpSocket,
) -> io::Result<()> {
    let readable = |token| EpollEvent::new(EpollFlags::EPOLLIN, token);
    epoll.add(music.socket(), readable(MUSIC))?;
    epoll.add(time, readable(TIME))?;
    epoll.add(repeated, readable(REPEATED))?;
    Ok(())
}

#[cfg(test)]
mod tests;
