// SPDX-License-Identifier: Apache-2.0
//! One speaker: plays the stream of a player at the time the player names.
//!
//! The card plays all the time, silence if there is nothing else. Its position
//! tells when the next sample written to it will be heard. That sample is then the
//! one of the stream that is due at that moment. So nothing depends on how fast a
//! program or a card starts. See `docs/speaker.md`.

mod buffer;
mod card;
mod output;

use crate::{
    rtp::MulticastReceiver,
    shared_time::{Follower, Heard, RawClock, SAMPLE_RATE},
    speaker_stream::Address,
};
use buffer::Buffer;
use card::Position;
use nix::{
    errno::Errno,
    sys::epoll::{Epoll, EpollCreateFlags, EpollEvent, EpollFlags, EpollTimeout},
};
use output::Output;
use std::{
    ffi::OsString,
    io::{self, Write},
    net::IpAddr,
    path::PathBuf,
};

const MS: u64 = 1_000_000;
const SECOND: i128 = 1_000_000_000;
const USAGE: &str = "invalid_arguments";

const ASK_EVERY: u64 = 200 * MS;
const LOOK_EVERY: u64 = 20 * MS;
const RETRY_AFTER: u64 = 1_000 * MS;
/// Written to the card at once: 21 ms, one page of the pipe.
const BLOCK_FRAMES: usize = 1_024;
const BLOCK_BYTES: usize = BLOCK_FRAMES * 4;
/// Further off than this (5 ms), the stream is taken up at the right sample again.
const MAX_OFF: u32 = 240;
/// Silence is better than music at a time that is known less well than this.
const MAX_ERROR_NS: u64 = 10 * MS;
/// Datagrams taken before anything else gets its turn.
const MAX_DATAGRAMS: usize = 64;

const MUSIC: u64 = 0;
const TIME: u64 = 1;
const CARD: u64 = 2;

struct Options {
    from: Address,
    aplay: PathBuf,
    device: String,
}

fn options(mut args: impl Iterator<Item = OsString>) -> Result<Options, &'static str> {
    let (mut from, mut aplay, mut device) = (None, None, None);
    while let Some(name) = args.next() {
        let slot = match name.to_str() {
            Some("--from") => &mut from,
            Some("--aplay") => &mut aplay,
            Some("--device") => &mut device,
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
    Ok(Options {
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
    /// Timestamp of the next frame to be written. `None` while silent.
    cursor: Option<u32>,
}

impl Stream {
    /// The timestamp of the frame that is due at local time `heard`.
    fn due_at(&self, heard: i64, now: u64) -> Option<u32> {
        let ssrc = self.follower.ssrc()?;
        let known = self.buffer.latest(ssrc)?;
        let due = self.follower.due(ssrc, known, now)?;
        if due.error_ns > MAX_ERROR_NS {
            return None;
        }
        let ns = i128::from(heard) - i128::from(due.ns);
        let frames = (ns * i128::from(SAMPLE_RATE) + SECOND / 2).div_euclid(SECOND);
        // The buffer finds nothing for a time that is far away.
        Some(known.wrapping_add(i32::try_from(frames).ok()? as u32))
    }

    /// Fills `block`, the first frame of which is heard at local time `heard`.
    fn fill(&mut self, heard: Option<i64>, now: u64, block: &mut [u8; BLOCK_BYTES]) {
        block.fill(0);
        let Some(due) = heard.and_then(|heard| self.due_at(heard, now)) else {
            self.cursor = None;
            return;
        };
        let start = self
            .cursor
            .filter(|cursor| (cursor.wrapping_sub(due) as i32).unsigned_abs() <= MAX_OFF)
            .unwrap_or(due);
        for (index, frame) in block.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if let Some(sound) = self.buffer.frame(start.wrapping_add(index as u32)) {
                *frame = sound;
            }
        }
        self.cursor = Some(start.wrapping_add(BLOCK_FRAMES as u32));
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
    stream: Stream,
    playing: Option<Playing>,
    ask_at: u64,
    look_at: u64,
    start_at: u64,
    /// What was reported last, so that each change is reported once.
    reported: &'static str,
}

impl Speaker {
    fn new(options: Options) -> io::Result<Self> {
        let follower = Follower::connect(options.from.time())?;
        // The kernel has chosen the interface that leads to the player.
        let IpAddr::V4(local) = follower.socket().local_addr()?.ip() else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let music = options.from.group(local)?.join(options.from.music())?;
        let epoll = Epoll::new(EpollCreateFlags::EPOLL_CLOEXEC)?;
        let readable = |token| EpollEvent::new(EpollFlags::EPOLLIN, token);
        epoll.add(music.socket(), readable(MUSIC))?;
        epoll.add(follower.socket(), readable(TIME))?;
        Ok(Self {
            options,
            clock: RawClock::new()?,
            epoll,
            music,
            stream: Stream {
                follower,
                buffer: Buffer::new(),
                cursor: None,
            },
            playing: None,
            ask_at: 0,
            look_at: 0,
            start_at: 0,
            reported: "",
        })
    }

    fn serve(&mut self) -> io::Result<()> {
        loop {
            let now = self.clock.now()?;
            self.keep_time(now)?;
            self.take_music();
            if let Err(category) = self.play(now) {
                // The card or `aplay` failed. Everything else goes on.
                self.stop_playing();
                self.start_at = now + RETRY_AFTER;
                self.tell(category);
            }
            let next = match self.playing {
                Some(_) => self.ask_at.min(self.look_at),
                None => self.ask_at.min(self.start_at),
            };
            let wait = next.saturating_sub(self.clock.now()?).div_ceil(MS);
            let wait = EpollTimeout::from(u16::try_from(wait).unwrap_or(u16::MAX));
            let mut events = [EpollEvent::empty(); 3];
            match self.epoll.wait(&mut events, wait) {
                Ok(_) | Err(Errno::EINTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn tell(&mut self, category: &'static str) {
        if self.reported != category {
            self.reported = category;
            report(category);
        }
    }

    fn keep_time(&mut self, now: u64) -> io::Result<()> {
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
        Ok(())
    }

    fn take_music(&mut self) {
        let ssrc = self.stream.follower.ssrc();
        for _ in 0..MAX_DATAGRAMS {
            match self.music.receive_packet() {
                Ok(Some(Ok(packet))) if Some(packet.ssrc) == ssrc => {
                    self.stream.buffer.insert(&packet);
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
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
            playing.output.look(&self.clock, &mut playing.position)?;
        }
        loop {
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
                _ => return Err("output_failed"),
            }
        }
        if self.stream.cursor.is_some() {
            self.tell("playing");
        } else if playing.position.heard_at(0).is_some() {
            self.tell("waiting_for_player");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
