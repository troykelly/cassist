// SPDX-License-Identifier: Apache-2.0
//! Audio core of the private local player.
//!
//! One owner thread renders a [`crate::session::Session`] and feeds `aplay`.
//! Decoding and device access live in separate, disposable processes. The
//! position reported here is what was *rendered*: up to about a third of a
//! second of it can still be queued in the output pipe, `aplay` and ALSA.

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
mod handover;
mod length;
mod linux;
mod process;
mod queue;
#[cfg(test)]
mod tests;

/// Absolute tool paths and the ALSA device name passed to `aplay -D`. Raw
/// `hw:` devices are refused: on one without 48 kHz, `aplay` only warns and
/// plays at the wrong speed. `plughw:` converts, and only when needed.
pub(super) struct Config {
    pub(super) ffmpeg: PathBuf,
    pub(super) aplay: PathBuf,
    pub(super) device: String,
    pub(super) helpers: Helpers,
}

/// How helper programs run. By default as without network control.
#[derive(Default)]
pub(super) struct Helpers {
    pub(super) limits: Arc<Limits>,
    /// Shared locks. Every helper inherits them while this exists, with or without
    /// limits. The next player opens its state folder only once all are gone. One
    /// can come late, for the helpers from then on. None is ever taken out.
    pub(super) lifelines: Arc<Mutex<Vec<OwnedFd>>>,
}

/// Whether `ffmpeg` runs with limits, and what is known about that. See `confine`.
/// Each of these only ever turns true.
#[derive(Default)]
pub(super) struct Limits {
    /// Always, once the player was started with network control.
    pub(super) wanted: AtomicBool,
    /// A trial showed that every format can be decoded with them.
    pub(super) work: AtomicBool,
    /// A trial showed that `ffmpeg` cannot work with them.
    pub(super) refused: AtomicBool,
    /// No key lies open. Only then can they be given up.
    pub(super) shut: AtomicBool,
    /// The trial told nothing, and is not repeated any more.
    pub(super) given_up: AtomicBool,
    /// One bit for each format that was heard with them.
    heard: AtomicU8,
    /// Shared with every decoder that has them, to count those.
    decoders: Arc<()>,
}

impl Limits {
    pub(super) fn apply(&self) -> bool {
        let given = |flag: &AtomicBool| flag.load(Ordering::SeqCst);
        given(&self.wanted) && !(given(&self.refused) && given(&self.shut))
    }

    /// Whether a trial showed anything.
    pub(super) fn is_known(&self) -> bool {
        self.work.load(Ordering::SeqCst) || self.refused.load(Ordering::SeqCst)
    }

    pub(super) fn is_decoding(&self) -> bool {
        Arc::strong_count(&self.decoders) > 1
    }

    fn hear(&self, format: Format) {
        self.heard.fetch_or(1 << format as u8, Ordering::Relaxed);
    }

    /// Why a file of this format may have failed that is not damaged.
    fn blame(&self, format: Format) -> Option<Error> {
        let given = |flag: &AtomicBool| flag.load(Ordering::SeqCst);
        if given(&self.work) || self.heard.load(Ordering::Relaxed) & (1 << format as u8) != 0 {
            None
        } else if given(&self.refused) || given(&self.given_up) {
            Some(Error::DecoderLimitsFailed)
        } else {
            Some(Error::DecoderLimitsUnclear)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    Flac,
    Mp3,
    /// MP4 family, including `.m4a`.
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
}

/// Names of the files to play in order, at least one. They are opened only when
/// needed, so any of them may have changed or gone by then.
pub(super) struct Folder {
    /// From the library root, without a final slash. Empty for the root.
    pub(super) path: String,
    pub(super) names: Vec<String>,
    /// The directory holds more than was read into `names`.
    pub(super) truncated: bool,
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

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Status {
    pub(super) state: State,
    pub(super) track: Option<String>,
    /// Differs for every playback of a track since the server started, even of
    /// the same one again. Pausing and seeking keep it. `None` without a track.
    pub(super) instance: Option<u64>,
    /// As the file states it. `None` if it does not, or is not yet read.
    pub(super) duration_ms: Option<u64>,
    /// Seeks accepted since the server started. A difference means that the
    /// position jumped, even if several changes were noticed as one.
    pub(super) seeks: u64,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QueueStatus {
    /// Counted from 1.
    pub(super) position: usize,
    pub(super) length: usize,
    pub(super) truncated: bool,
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
    /// Perhaps only because of its limits. The player finds out by itself.
    DecoderLimitsUnclear,
    /// Because of its limits, which cannot be given up.
    DecoderLimitsFailed,
    /// No audio in time. Reported as a failure, but it may be the storage.
    DecoderStalled,
    OutputUnavailable,
    OutputFailed,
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
            Self::DecoderLimitsUnclear => "decoder_limits_unclear",
            Self::DecoderLimitsFailed => "decoder_limits_failed",
            Self::DecoderFailed | Self::DecoderStalled => "decoder_failed",
            Self::OutputUnavailable => "output_unavailable",
            Self::OutputFailed => "output_failed",
            Self::Library(category) => category,
            Self::Internal => "internal",
        }
    }
}

pub(super) use board::Changes;
pub(super) use handover::{Command, Completion, Refusal};
pub(super) use linux::{Player, MAX_POSITION_MS};
pub(super) use process::can_decode_confined;
