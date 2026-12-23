// SPDX-License-Identifier: Apache-2.0
//! What every kind of live input and output has in common. See `engine/io.md`.
//!
//! The engine is a router. Inputs and outputs exist on their own, and routes lead from any
//! input to any outputs, or nowhere. The engine has one clock and one endless count of
//! frames for all of them. All times here are nanoseconds of `CLOCK_MONOTONIC` on this
//! computer, as in [`crate::broadcast_clock`]. Whoever has another clock converts it.
//!
//! Each has two sides. [`Input`] and [`Output`] belong to the renderer alone. **There,
//! nothing waits:** network, files and devices are on a thread or task of their own.
//! [`Control`] is for everybody else, at any time and from any thread.

mod kinds;
mod registry;

pub use registry::{InputKind, Opened, OutputKind, Registry};

use crate::broadcast_clock::Domain;
use serde_json::Value;
use std::{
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
    /// Any other one, such as a sound card or a sender on the network.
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
    pub ns: u64,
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
    /// frames.
    fn read(&mut self, into: SamplesMut<'_>) -> Read;
}

/// From here on, frames and times grow evenly: each frame is due one period after the one
/// before. A new line replaces the last one. Whatever is due from its beginning on, and came
/// with an earlier line, is dropped unheard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    /// The number of a frame of the engine. It only grows, over all lines.
    pub first: u64,
    /// When that frame is to be heard. A correction by the owner is in it already.
    pub due_ns: u64,
    /// The same moment, exactly, in the time of the shared clock, if the output has such a
    /// one. Count on from here for the time stamps in packets: `due_ns` follows a
    /// measurement and wobbles.
    pub reference_ns: Option<u64>,
}

/// Frames for an output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Block<'a> {
    /// A hole after the last block means that these frames never come: play silence, or
    /// nothing with AES3.
    pub first: u64,
    /// When the first frame is to be heard, as well as it is known now.
    pub due_ns: u64,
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
pub trait Output: Send {
    fn format(&self) -> Format;
    fn clock(&self) -> Clock;
    /// How long before their time the frames must be here, for example the buffer of the
    /// device. Outputs that play the same input wait for the slowest of them. If it grows,
    /// that counts only from the next line on.
    fn lead_ns(&self) -> u64;
    /// Comes before the first block, and whenever the even count breaks: after a pause, a
    /// jump of the clock, or a longer lead. Must not wait. `false` if it cannot follow.
    fn begin(&mut self, line: Line) -> bool;
    /// Must not wait, allocate or fail. `false` if there is no room: these frames are lost
    /// for this output, and all others go on.
    fn write(&mut self, block: Block<'_>) -> bool;
}

/// The side for everybody but the renderer: the API, and whatever shows a state. May take a
/// lock for a moment, but only `apply` may wait.
pub trait Control: Send + Sync {
    fn state(&self) -> State;
    /// What is in force now, with everything filled in that was left open, such as an address
    /// or a port. **Without secrets:** clients get it.
    fn settings(&self) -> Value {
        Value::Null
    }
    /// Changes to these settings while it runs. All or nothing, within about a second: after
    /// an error, everything goes on as before. The same settings again start it anew. With
    /// [`REOPEN`], the core opens another one, and then drops this one. So a kind that holds
    /// something that exists once, such as a port, must do it here.
    fn apply(&self, _settings: &Value) -> Result<(), Reason> {
        Err(REOPEN)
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

/// This kind cannot change while it runs.
pub const REOPEN: Reason = Reason::new("reopen_needed");

const CODING: Reason = Reason::new("coding_mismatch");
const RATE: Reason = Reason::new("rate_mismatch");
const CHANNELS: Reason = Reason::new("channel_mismatch");
const CLOCK: Reason = Reason::new("clock_mismatch");

/// Whether an input can go to an output without a change of any bit. AES3 needs exactly
/// that, all the way: it never goes through a mixer, and never to an output for sound.
pub fn is_transparent(
    (input, input_clock): (Format, Clock),
    (output, output_clock): (Format, Clock),
) -> Result<(), Reason> {
    if input.coding != output.coding {
        return Err(CODING);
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
