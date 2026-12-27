// SPDX-License-Identifier: Apache-2.0
//! What every kind of live input and output has in common. See `engine/io.md`.
//!
//! The engine is a router. Inputs and outputs exist on their own, and routes lead from any
//! input to any outputs, or nowhere. Each input and each output counts its own frames, in
//! its own format and at its own speed; the core keeps how they belong together. All times
//! here are [`RawTime`]: `CLOCK_MONOTONIC_RAW` of this computer, which no time
//! service bends. Whoever has another clock converts it.
//!
//! Each has two sides. [`Input`] and [`Output`] belong to the renderer alone. **There,
//! nothing waits,** and nothing takes a lock that any other thread takes: network, files and
//! devices are on a thread or task of their own.
//! [`Control`] is for everybody else, at any time and from any thread.

mod kinds;
mod registry;
mod time;

pub use registry::{InputKind, Opened, OutputKind, Registry};
pub use time::RawTime;

use crate::broadcast_clock::Domain;
use serde_json::Value;
use std::{
    net::IpAddr,
    num::{NonZeroU16, NonZeroU32},
    sync::atomic::{AtomicU64, Ordering},
};

/// Most frames that are passed at once.
pub const MAX_BLOCK_FRAMES: usize = 1_024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coding {
    /// Linear sound as `f32`, interleaved, full scale at 1.0. Holds 24 bits exactly.
    Pcm,
    /// Whole AES3 subframes, one `u32` for each channel and frame. It can be sound or
    /// anything else. **Nobody may change a bit:** no volume, no mixing, no other rate, no
    /// silence that is made up. Zero is no silence here, but a wrong subframe.
    ///
    /// It is the AM824 subframe of ST 2110-31:2022, 5.4, read as a big-endian number. Bits 31
    /// and 30 are zero, 29 is B (first subframe of a block), 28 is F (first subframe of a
    /// frame), 27 is P, 26 is C, 25 is U, 24 is V. Bits 23 to 0 are the AES3 time slots 27
    /// down to 4, so the auxiliary bits are the lowest. The channels are always even, and
    /// both subframes of a pair stand next to each other.
    Aes3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub coding: Coding,
    pub rate: NonZeroU32,
    pub channels: NonZeroU16,
}

/// Whose clock counts the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// The one of the engine itself: a player for files, or an output that is told when to
    /// play.
    Engine,
    /// A shared one, such as PTP or gPTP. Equal domains run at the same speed.
    Reference(Domain),
    /// The clock of one stream, such as CRF in Milan. Its times are written in those of the
    /// reference, but it runs at a speed of its own. Only both together make it the same.
    Media { reference: Domain, stream: u64 },
    /// Any other one, such as a sender on the network, or a device that plays at a speed of
    /// its own. Such an output says how fast it is by [`Output::measured`].
    Own(OwnClock),
}

/// Different clocks never run equally fast, so the core adapts the rate between them.
/// Copies are the same clock: use one for all that hangs on one device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnClock(u64);

impl OwnClock {
    #[allow(clippy::new_without_default, reason = "each is another clock")]
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// A word for programs, `[a-z][a-z0-9_]{0,63}`, never a name, an address or a secret. Clients
/// get it as it is. A new one needs no change here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Reason(&'static str);

impl Reason {
    /// Use it for a constant, so that a wrong word does not compile.
    pub const fn new(word: &'static str) -> Self {
        let bytes = word.as_bytes();
        assert!(!bytes.is_empty() && bytes.len() <= 64 && bytes[0].is_ascii_lowercase());
        let mut index = 0;
        while index < bytes.len() {
            assert!(matches!(bytes[index], b'a'..=b'z' | b'0'..=b'9' | b'_'));
            index += 1;
        }
        Self(word)
    }

    pub const fn word(self) -> &'static str {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Connecting, waiting for a clock, or filling its buffer.
    Starting,
    Running,
    /// No sound for now, also before the first one. It goes on by itself once the cause is
    /// gone. An input waits so for its sender, however long, and an output that offers a
    /// stream waits so for a listener or a reservation.
    Suspended(Reason),
    /// Over for good. An output that took a device ends when that is lost, or taken by
    /// somebody else: it never takes it back by itself. An input ends only if waiting is of
    /// no use.
    Ended(Reason),
}

/// Frames that belong together, borrowed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Samples<'a> {
    Pcm(&'a [f32]),
    Aes3(&'a [u32]),
}

/// Where an input puts its frames.
#[derive(Debug)]
pub enum SamplesMut<'a> {
    Pcm(&'a mut [f32]),
    Aes3(&'a mut [u32]),
}

/// When something was, as well as it is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moment {
    pub at: RawTime,
    /// The true time is at most so far away.
    pub error_ns: u64,
}

/// A new one begins whenever the count of an input starts again: another sender, another
/// connection, a clock that jumped. Frames of two epochs are never joined.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Epoch(pub u64);

/// What an input had. Frames are counted from anywhere, without a hole within an epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    /// The first `frames` of the buffer are filled.
    Frames {
        epoch: Epoch,
        first: u64,
        frames: usize,
        /// When the first of them is due at the input, by its own clock: for a network
        /// stream the time in its packets. Without a known clock, it can be worked out from
        /// the times of arrival, with an honest error. `None` if nobody knows.
        at: Option<Moment>,
    },
    /// These were lost and will not come any more. The buffer is as it was.
    Lost {
        epoch: Epoch,
        first: u64,
        frames: u64,
    },
    /// Nothing is there now.
    Empty,
    /// The sender changed its format, or it is known only now. Ask for it before the next
    /// `read`, which begins a new epoch.
    NewFormat,
}

/// What the renderer reads. It reads each input once, however many routes it has, and also if
/// it has none.
pub trait Input: Send {
    /// `None` until it is known. Changes only together with [`Read::NewFormat`].
    fn format(&self) -> Option<Format>;
    /// `None` until it is known, for example before a lock. Fixed within an epoch.
    fn clock(&self) -> Option<Clock>;
    /// Gives the next frames, at most as many as fit. Must not wait, allocate or fail: what
    /// is not there is [`Read::Empty`]. `into` has the coding of the format, and whole
    /// frames. While the format is unknown, it is an empty `Pcm`.
    fn read(&mut self, into: SamplesMut<'_>) -> Read;
}

/// The sound that an output gets, so that outputs with the same one can share one encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bus {
    /// Only for comparing. Equal ids and equal formats mean equal frames, bit for bit: a gain
    /// of its own, or another speed, makes another id. Never used again for another sound.
    pub id: u64,
    /// The number, within the bus, of the first frame of the line. Outputs count on their
    /// own, so only this says which of their frames are the same.
    pub first: u64,
}

/// From here on, frames and times grow evenly: each frame is due one period after the one
/// before. A new line replaces the last one. Whatever is due from its beginning on, and came
/// with an earlier line, is dropped, as far as the output still has it. If it only goes on
/// evenly, for example with another bus, nobody may hear a gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    /// What the line was made for. An output that has changed since then refuses it.
    pub format: Format,
    pub clock: Clock,
    /// The number of a frame of this output. It only grows, over all lines.
    pub first: u64,
    /// When that frame is to be heard. A correction by the owner is in it already.
    pub due: RawTime,
    /// The same moment, exactly, in the time of the shared clock, if the output has such a
    /// one. Count on from here for the time stamps in packets: `due` follows a
    /// measurement and wobbles. Always `None` with [`Clock::Media`]: that output takes its
    /// time stamps from its stream.
    pub reference_ns: Option<u64>,
    /// `None` if this output shares its sound with no other.
    pub bus: Option<Bus>,
}

/// Frames for an output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Block<'a> {
    /// A hole after the last block means that these frames never come: play silence, or
    /// nothing with AES3.
    pub first: u64,
    /// When the first frame is to be heard, as well as it is known now.
    pub due: RawTime,
    pub samples: Samples<'a>,
}

/// What an output really played, as far as it can tell. Compared with the time at which the
/// frame was due, this is the error of the sync. Never fill it in from the time of sending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heard {
    pub frame: u64,
    pub at: Moment,
}

/// Whoever hears an output: the device itself, or each of several, for example every speaker
/// in a multicast group or every browser at one address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Listener {
    /// Only tells them apart within this output. Never an address or anything like it.
    pub id: u64,
    /// The latest, or `None` as long as nothing was measured.
    pub heard: Option<Heard>,
    /// Frames that it has ready, if it says so.
    pub buffered: Option<u32>,
    /// How often it had a gap in the sound, if it says so.
    pub gaps: Option<u64>,
}

/// What the renderer writes to. One for all that get the same sound, so that it is encoded
/// once. It lasts while nobody listens, if others can come. Without a route it gets silence,
/// or no blocks at all with AES3; see also [`OutputKind::takes_a_device`].
///
/// While its state is `Starting`, it gets nothing, and nobody waits for it. Once it is
/// `Running`, it joins with the first frame that can still come [`Output::lead_ns`] before its
/// time, not with the one that is due at that moment.
pub trait Output: Send {
    /// `None` until it is known. The core asks for this, `clock` and `lead_ns` before each
    /// block, and begins a new line if one has changed. Refuse blocks until then.
    fn format(&self) -> Option<Format>;
    /// `None` until it is known, for example before a lock.
    fn clock(&self) -> Option<Clock>;
    /// How long before their time the frames must be here, for example the buffer of the
    /// device. If it grows, nobody else gets a gap for that.
    fn lead_ns(&self) -> u64;
    /// Comes before the first block, and whenever the even count breaks: after a pause, a
    /// jump of the clock, or another format. Must not wait or allocate. `false` if it cannot
    /// take it now: it gets no blocks, and the core asks again.
    fn begin(&mut self, line: Line) -> bool;
    /// Must not wait, allocate or fail. `false` if there is no room: these frames are lost
    /// for this output, and all others go on. Also `false` for another coding than its own.
    fn write(&mut self, block: Block<'_>) -> bool;
    /// For a clock of its own: which frame the device was at, and when. Each reading comes
    /// once, then `None`: an old one again would look like a device that stands still. The
    /// frames are those of this output, with holes counted as silence. The core works out the
    /// speed from several readings and adapts the rate. Until there are some, the frames come
    /// at the speed of the engine. An output that adapts by itself has [`Clock::Engine`].
    fn measured(&mut self) -> Option<Heard> {
        None
    }
}

/// What somebody did at the device or at the sender: an open word such as `play`, `pause`,
/// `stop`, `next`, `previous`, `seek` (`value` in seconds) or `volume` (`value` from 0 to 1).
/// It is only told. What follows is decided in the core, in one place for all kinds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Command {
    pub word: Reason,
    pub value: Option<f64>,
}

/// What a kind noticed, so that the user can be told what is wrong and what to do. It stays
/// on this computer: whether anything of it is ever sent is decided elsewhere, by the owner.
/// Never a name, an address, a title or a text of the device in it, only words of yours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fact {
    /// A sum since this was opened, that only grows, such as `connections`, `frames_lost`,
    /// `frames_late`, `silence_ms`, `stalls` or `events_dropped`.
    Total { word: Reason, value: u64 },
    /// Something that happened, passed on once, such as `connected`, `disconnected` (with its
    /// reason), `first_sound` (`value` in milliseconds since it was opened), or a `state`,
    /// `volume` or `rate` as the device says it.
    Event {
        at: RawTime,
        word: Reason,
        /// As in [`Listener::id`], if it concerns only one.
        listener: Option<u64>,
        reason: Option<Reason>,
        value: Option<f64>,
    },
}

/// Most events that a kind keeps until they are fetched. After that the oldest goes, and
/// counts as `events_dropped`.
pub const MAX_EVENTS: usize = 64;

/// Somebody who sends to an input, or tries to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Sender {
    pub address: IpAddr,
    /// This one is heard now.
    pub is_heard: bool,
    /// The owner has allowed it, or the settings name it.
    pub is_known: bool,
    /// How long ago it last sent something.
    pub last_ms: u64,
}

/// Without the address, which must not get into a log.
impl std::fmt::Debug for Sender {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            is_heard,
            is_known,
            last_ms,
            ..
        } = self;
        write!(
            formatter,
            "Sender {{ is_heard: {is_heard}, is_known: {is_known}, last_ms: {last_ms}, .. }}"
        )
    }
}

/// The side for everybody but the renderer: the API, and whatever shows a state. May take a
/// lock for a moment, but only `apply` may wait.
pub trait Control: Send + Sync {
    fn state(&self) -> State;
    /// What is in force now, with everything filled in that was left open, such as an address
    /// or a port. Clients get it, so each secret that is set stands as [`SECRET`]. The core
    /// puts the real one back in its place before it passes settings on.
    fn settings(&self) -> Value;
    /// Changes to these settings while it runs. All or nothing, within about a second: after
    /// an error, everything goes on as before. The same settings again start it anew. See
    /// [`RESTART`] and [`REOPEN`] for a kind that cannot do this.
    fn apply(&self, _settings: &Value) -> Result<(), Reason> {
        Err(RESTART)
    }
    /// Passes on all totals, and the events since the last time, oldest first. Only the core
    /// calls this, about once a second. `false` if this kind notices nothing: that must not
    /// look like "no trouble". What the core sees by itself, such as refused blocks or a new
    /// [`State`], needs no fact.
    fn report(&self, _each: &mut dyn FnMut(Fact)) -> bool {
        false
    }
    /// For an input that takes sound from the network: at most 4 that have sent to it lately.
    /// Only for clients that may change the setup, and never in reports or logs.
    fn senders(&self, _each: &mut dyn FnMut(Sender)) {}
    /// The next thing that somebody did at the other end, once. Only the core calls this.
    fn command(&self) -> Option<Command> {
        None
    }
    /// For an output: passes on each listener that is there now. `false` if it cannot know
    /// whether anybody listens, as with a plain multicast stream: it only sends.
    fn listeners(&self, _each: &mut dyn FnMut(Listener)) -> bool {
        false
    }
    /// Of the device itself, from 0 to 1. `None` if it has none or it is not known. The gain
    /// of a route is another matter, and the core's.
    fn volume(&self) -> Option<f32> {
        None
    }
    /// Only passes on the wish. Whether it worked, `volume` shows. `false` if it cannot.
    fn set_volume(&self, _volume: f32) -> bool {
        false
    }
}

/// The core drops this one, opens another, and if that fails, opens one with the old
/// settings again. So there is a gap, but never two that want the same port.
pub const RESTART: Reason = Reason::new("restart_needed");
/// Two can exist side by side: the core opens another one, and drops this one only when that
/// one runs. Never for a kind that holds something that exists once.
pub const REOPEN: Reason = Reason::new("reopen_needed");
/// Stands in settings for a secret that is set.
pub const SECRET: &str = "(secret)";

const CODING: Reason = Reason::new("coding_mismatch");
const RATE: Reason = Reason::new("rate_mismatch");
const CHANNELS: Reason = Reason::new("channel_mismatch");
const CLOCK: Reason = Reason::new("clock_mismatch");

/// Whether an input can go to an output without a change of any bit. AES3 needs exactly
/// that, all the way: it never goes through a mixer, and never to an output for sound. Such a
/// route runs at the speed of its input, never through a change of the rate. Ask again after
/// each new format and each new epoch, not only when the route is made.
pub fn is_transparent(
    (input, input_clock): (Format, Clock),
    (output, output_clock): (Format, Clock),
) -> Result<(), Reason> {
    if input.coding != output.coding {
        return Err(CODING);
    }
    if input.coding == Coding::Aes3 && input.channels.get() % 2 != 0 {
        return Err(CHANNELS);
    }
    if input.rate != output.rate {
        return Err(RATE);
    }
    if input.channels != output.channels {
        return Err(CHANNELS);
    }
    match (input_clock, output_clock) {
        // It takes the speed of whoever feeds it.
        (_, Clock::Engine) => Ok(()),
        (input, output) if input == output => Ok(()),
        _ => Err(CLOCK),
    }
}

#[cfg(test)]
mod tests;
