// SPDX-License-Identifier: Apache-2.0
//! Audio core of the private local player.
//!
//! One owner thread renders a [`crate::session::Session`] and feeds `aplay`.
//! Decoding and device access live in separate, disposable processes. The
//! position reported here is what was *rendered*: up to about a third of a
//! second of it can still be queued in the output pipe, `aplay` and ALSA.

use crate::speaker_stream::Address;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    os::fd::OwnedFd,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc, Mutex,
    },
};

mod anchor;
mod board;
// Tested, but the player does not use it yet.
#[cfg_attr(not(test), expect(dead_code))]
mod frames;
mod handover;
mod length;
mod linux;
mod process;
mod queue;
mod speakers;
#[cfg(test)]
mod tests;

pub(crate) struct Config {
    /// An absolute path, as is that of `aplay`.
    pub(crate) ffmpeg: PathBuf,
    pub(crate) sink: Sink,
    pub(crate) helpers: Helpers,
}

/// Where the sound goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Sink {
    /// The ALSA device name is passed to `aplay -D`. Raw `hw:` devices are
    /// refused: on one without 48 kHz, `aplay` only warns and plays at the wrong
    /// speed. `plughw:` converts, and only when needed.
    Card { aplay: PathBuf, device: String },
    /// To speakers on the network. No other program is involved.
    Speakers(Address),
}

impl Config {
    /// Without a sound server or anything else that can load modules for its clients.
    /// Those would run without any limits. The player itself sends to speakers, so
    /// for them there is not even an `aplay`.
    pub(crate) fn is_direct(&self) -> bool {
        match &self.sink {
            Sink::Card { device, .. } => device.starts_with("plughw:"),
            Sink::Speakers(_) => true,
        }
    }
}

/// How helper programs run. By default as without network control.
#[derive(Default)]
pub(crate) struct Helpers {
    pub(crate) limits: Arc<Limits>,
    /// Shared locks. Every helper inherits them while this exists, with or without
    /// limits. The next player opens its state folder only once all are gone. One
    /// can come late, for the helpers from then on. None is ever taken out.
    pub(crate) lifelines: Arc<Mutex<Vec<OwnedFd>>>,
}

/// What a trial of the limits showed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trial {
    /// Every format can be decoded with them.
    Work,
    /// It ran out of time, or was given up. Nothing else went wrong until then, and none of
    /// its programs is left.
    Slow,
    /// They failed, perhaps only this time.
    Unclear,
    /// This system can never limit a helper.
    NotPossible,
}

/// Whether `ffmpeg` and `aplay` run with limits, and what is known about that. See
/// `confine`. Only `ffmpeg` is tried out: for `aplay`, that would open the sound card.
/// Each of these but the last only ever turns true.
#[derive(Default)]
pub(crate) struct Limits {
    /// Always, once the player was started with network control.
    pub(crate) wanted: AtomicBool,
    /// A trial showed that every format can be decoded with them.
    pub(crate) work: AtomicBool,
    /// This system can never limit a helper. Nothing else takes the limits away: a
    /// failure can come from a busy computer, or from a helper that was taken over.
    pub(crate) refused: AtomicBool,
    /// No key lies open. Only then can they be given up.
    pub(crate) shut: AtomicBool,
    /// One bit for each format that was heard with them.
    heard: AtomicU8,
    /// Music is wanted but not there yet, so a trial must wait or end.
    pub(crate) opening: AtomicBool,
}

impl Limits {
    pub(crate) fn apply(&self) -> bool {
        let given = |flag: &AtomicBool| flag.load(Ordering::SeqCst);
        given(&self.wanted) && !(given(&self.refused) && given(&self.shut))
    }

    fn hear(&self, format: Format) {
        self.heard.fetch_or(1 << format as u8, Ordering::Relaxed);
    }

    /// Whether a file of this format may have failed only because of them.
    fn may_be_why(&self, format: Format) -> bool {
        let heard = self.heard.load(Ordering::Relaxed) & (1 << format as u8) != 0;
        !heard && !self.work.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    Flac,
    Mp3,
    /// MP4 family: `.m4a` and `.m4b`.
    Mp4,
    /// Raw ADTS AAC.
    Aac,
    Wav,
}

/// The caller guarantees that `file` is an open, readable regular file. It is
/// not checked here, because asking dead network storage may never return.
/// `label` is only ever returned through [`Status`].
pub(super) struct Track {
    pub(super) file: File,
    pub(super) format: Format,
    pub(super) label: String,
    /// Only for a copy from a music server.
    pub(super) origin: Option<Origin>,
}

/// Names of the files to play in order, at least one. They are opened only when
/// needed, so any of them may have changed or gone by then.
pub(super) struct Folder {
    /// From the library root, without a final slash. Empty for the root.
    pub(super) path: String,
    pub(super) names: Vec<String>,
    /// The directory holds more than was read into `names`.
    pub(super) truncated: bool,
    /// Which of the names to begin with, from 0, and at how many milliseconds.
    pub(super) start: (usize, u64),
    /// Holds a lock that keeps a copy from being removed while it plays.
    #[allow(dead_code, reason = "held for its lock")]
    pub(super) in_use: Option<File>,
}

/// Opens one track by its path from the library root, checking it again. Runs
/// on a thread of its own, because storage may never answer.
pub(super) type Opener = Arc<dyn Fn(&str) -> Result<Track, &'static str> + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Stopped,
    Playing,
    Paused,
    Failed,
}

/// The volume, from 0 to 100.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(try_from = "u8", into = "u8")]
pub(crate) struct Percent(u8);

impl Percent {
    /// The only one that leaves every sample as it is.
    pub(super) const FULL: Self = Self(100);
    /// Of a player whose volume nobody ever set: 18 dB below the full one. This and `QUIET` are
    /// only for sound that Cassist itself makes quieter. A device with a volume of its own keeps
    /// that, and Cassist never raises it by itself.
    pub(super) const FIRST: Self = Self(50);
    /// If somebody set a volume that cannot be read: 27 dB below the full one. That can still be
    /// heard, so nobody turns up the amplifier in vain, and startles nobody.
    pub(super) const QUIET: Self = Self(35);

    pub(crate) fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for Percent {
    type Error = &'static str;

    fn try_from(percent: u8) -> Result<Self, Self::Error> {
        if percent > 100 {
            return Err("above 100");
        }
        Ok(Self(percent))
    }
}

impl From<Percent> for u8 {
    fn from(percent: Percent) -> Self {
        percent.0
    }
}

/// Where the volume comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VolumeFrom {
    /// Somebody set it, in this run or before.
    Choice,
    /// Nobody ever did.
    Nobody,
    /// Somebody may have, but it could not be read.
    Unread,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Status {
    pub(super) state: State,
    pub(super) track: Option<String>,
    /// Differs for every playback of a track since the server started, even of
    /// the same one again. Pausing and seeking keep it. `None` without a track.
    pub(super) instance: Option<u64>,
    /// As the file states it. `None` if it does not, or is not yet read.
    pub(super) duration_ms: Option<u64>,
    /// As the file names itself. Read together with the length.
    pub(super) tags: Tags,
    /// Seeks accepted since the server started. A difference means that the
    /// position jumped, even if several changes were noticed as one.
    pub(super) seeks: u64,
    pub(super) volume: Percent,
    pub(super) volume_from: VolumeFrom,
    pub(super) modes: Modes,
    /// Rises with each real pause and resume, and when the position turns out
    /// to be more than a second from where it should be by then.
    pub(super) clock_breaks: u64,
    /// Content rendered so far, not content heard.
    pub(super) rendered_position_ms: u64,
    pub(super) error: Option<&'static str>,
    /// Only for a folder. Kept if it fails, like `track`.
    pub(super) queue: Option<QueueStatus>,
    /// Tracks of the folder that could not be played when last tried. Kept
    /// after the folder ends, until the next `play` or `stop`.
    pub(super) skipped: usize,
    pub(super) last_skipped: Option<(String, &'static str)>,
}

/// How a folder goes on. Kept from one playback to the next, until the player ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Modes {
    pub(super) repeat: Repeat,
    pub(super) shuffle: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Repeat {
    #[default]
    Off,
    /// The whole folder, or a single file.
    All,
    /// The track that plays.
    One,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QueueStatus {
    /// In the order of playing, counted from 1.
    pub(super) position: usize,
    pub(super) length: usize,
    pub(super) truncated: bool,
    /// A book or an episode, which is neither repeated nor shuffled.
    pub(super) fixed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Error {
    Unavailable,
    ShuttingDown,
    Busy,
    NotActive,
    /// The playback that a command was meant for is over.
    TrackChanged,
    InvalidPosition,
    UnsupportedDevice,
    DecoderUnavailable,
    DecoderFailed,
    /// Perhaps only because of its limits.
    DecoderLimits,
    /// No audio in time. Reported as a failure, but it may be the storage.
    DecoderStalled,
    OutputUnavailable,
    /// Its limits could not be set, so it was not started.
    OutputLimits,
    OutputFailed,
    /// The network address for speakers cannot be used.
    SpeakersUnavailable,
    /// No playback was current when the sleep was asked for.
    NothingPlaying,
    /// The delay does not fit in programme frames, or leaves no fade frame.
    SleepRefused,
    /// This timer is not the one on the playback it was accepted for.
    SleepStale,
    /// A track of a folder could not be opened, for this reason.
    Library(&'static str),
    Internal,
}

impl Error {
    pub(super) fn category(&self) -> &'static str {
        match self {
            Self::Unavailable => "player_unavailable",
            Self::ShuttingDown => "shutting_down",
            Self::Busy => "player_busy",
            Self::NotActive => "not_active",
            Self::TrackChanged => "track_changed",
            Self::InvalidPosition => "invalid_position",
            Self::UnsupportedDevice => "unsupported_device",
            Self::DecoderUnavailable => "decoder_unavailable",
            Self::DecoderLimits => "decoder_limits",
            Self::DecoderFailed | Self::DecoderStalled => "decoder_failed",
            Self::OutputUnavailable => "output_unavailable",
            Self::OutputLimits => "output_limits",
            Self::OutputFailed => "output_failed",
            Self::SpeakersUnavailable => "speakers_unavailable",
            Self::NothingPlaying => "not_playing",
            Self::SleepRefused => "sleep_refused",
            Self::SleepStale => "sleep_stale",
            Self::Library(category) => category,
            Self::Internal => "internal",
        }
    }
}

pub(super) use board::Changes;
pub(super) use handover::{Command, Completion, Refusal};
pub(super) use length::{Origin, Tags};
pub(super) use linux::{Player, MAX_POSITION_MS};
pub(super) use process::{have_limits, output_error};
pub(crate) use process::{try_limits, try_limits_again};

#[cfg(test)]
mod sink_tests {
    use super::*;

    #[test]
    fn only_a_card_by_its_own_name_and_speakers_are_direct() {
        let config = |sink| Config {
            ffmpeg: "/nonexistent".into(),
            sink,
            helpers: Helpers::default(),
        };
        let card = |device: &str| Sink::Card {
            aplay: "/nonexistent".into(),
            device: device.into(),
        };
        let speakers = Address::new("127.0.0.1:5004".parse().unwrap()).unwrap();
        assert!(config(Sink::Speakers(speakers)).is_direct());
        assert!(config(card("plughw:0")).is_direct());
        assert!(!config(card("default")).is_direct());
    }
}
