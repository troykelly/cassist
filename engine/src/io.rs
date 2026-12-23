// SPDX-License-Identifier: Apache-2.0
//! What every kind of live input and output has in common. See `engine/io.md`.
//!
//! A programme has one clock and one endless count of frames. It takes sound from inputs and
//! gives it to outputs. All times here are nanoseconds of `CLOCK_MONOTONIC` on this
//! computer, as in [`crate::broadcast_clock`]. Whoever has another clock converts it.
//!
//! **Nothing here waits.** The renderer calls these methods, so each does its network, its
//! files and its devices elsewhere, on its own thread or task, and only passes on what is
//! there already.

mod kinds;
mod registry;

pub use registry::{InputKind, OutputKind, Registry};

use crate::broadcast_clock::Domain;
use std::num::{NonZeroU16, NonZeroU32};

/// Most frames that are passed at once.
pub const MAX_BLOCK_FRAMES: usize = 1_024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coding {
    /// Linear sound as `f32`, interleaved, full scale at 1.0. Holds 24 bits exactly.
    Pcm,
    /// Whole AES3 subframes as in ST 2110-31, one `u32` for each channel and frame. It can
    /// be sound or anything else. **Nobody may change a bit:** no volume, no mixing, no
    /// other rate, no silence that is made up.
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
    /// The one of the programme itself, for example an output that is told when to play.
    Programme,
    /// A shared one, such as PTP or gPTP. Equal domains run at the same speed.
    Reference(Domain),
    /// One of its own, such as a sound card or a sender on the network. It always runs a
    /// little faster or slower, and the core adapts the rate.
    Own,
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
    /// No sound for now. It goes on by itself once the cause is gone. For an input, also if
    /// its sender is gone: it goes on waiting for it, for as long as nobody drops it, and the
    /// programme is silent and says so. For an output, only within the same connection.
    Suspended(Reason),
    /// Over for good. An output ends when its device is lost, or taken by somebody else: it
    /// never takes it back by itself. An input ends only if waiting is of no use.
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
        /// stream the time in its packets, not the time of arrival. `None` if nobody knows.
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
}

/// One reader. If several programmes play the same input, the core reads it once and shares
/// what it gets.
pub trait Input: Send {
    /// Never changes. Another format is another input.
    fn format(&self) -> Format;
    fn clock(&self) -> Clock;
    fn state(&self) -> State;
    /// Gives the next frames, at most as many as fit. Must not wait, allocate or fail: what
    /// is not there is [`Read::Empty`]. `into` has the coding of the format, and whole
    /// frames.
    fn read(&mut self, into: SamplesMut<'_>) -> Read;
}

/// Frames for an output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Block<'a> {
    /// Its number in the programme. It only grows. A hole means that these frames never
    /// come: play silence, or nothing with AES3.
    pub first: u64,
    /// When the first frame is to be heard. A correction by the owner is in it already.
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

/// One for all that get the same sound, so that it is encoded once. It lasts while nobody
/// listens, if others can come.
pub trait Output: Send {
    fn format(&self) -> Format;
    fn clock(&self) -> Clock;
    fn state(&self) -> State;
    /// How long before their time the frames must be here, for example the buffer of the
    /// device. The programme waits for the slowest of its outputs. It may grow.
    fn lead_ns(&self) -> u64;
    /// Must not wait, allocate or fail. `false` if there is no room: these frames are lost
    /// for this output, and the programme and all others go on.
    fn write(&mut self, block: Block<'_>) -> bool;
    /// Passes on each listener that is known now. A multicast stream may know none.
    fn listeners(&self, _each: &mut dyn FnMut(Listener)) {}
    /// Of the device itself, from 0 to 1. `None` if it has none or it is not known.
    fn volume(&self) -> Option<f32> {
        None
    }
    /// Only passes on the wish. Whether it worked, `volume` shows. `false` if it cannot.
    fn set_volume(&mut self, _volume: f32) -> bool {
        false
    }
}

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
        (_, Clock::Programme) => Ok(()),
        (Clock::Reference(input), Clock::Reference(output)) if input == output => Ok(()),
        _ => Err(CLOCK),
    }
}

#[cfg(test)]
mod tests;
