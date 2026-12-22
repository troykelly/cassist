// SPDX-License-Identifier: Apache-2.0
//! Audio core of the private local player.
//!
//! One owner thread renders a [`crate::session::Session`] and feeds `aplay`.
//! Decoding and device access live in separate, disposable processes. The
//! position reported here is what was *rendered*: up to about a third of a
//! second of it can still be queued in the output pipe, `aplay` and ALSA.

use std::{fs::File, path::PathBuf};

mod linux;
mod process;
#[cfg(test)]
mod tests;

/// Absolute tool paths and the ALSA device name passed to `aplay -D`.
pub(super) struct Config {
    pub(super) ffmpeg: PathBuf,
    pub(super) aplay: PathBuf,
    pub(super) device: String,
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

/// An open regular file. `label` is only ever returned through [`Status`].
pub(super) struct Track {
    pub(super) file: File,
    pub(super) format: Format,
    pub(super) label: String,
}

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
    /// Content rendered so far, not content heard.
    pub(super) rendered_position_ms: u64,
    pub(super) error: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Error {
    Unavailable,
    Busy,
    NotActive,
    InvalidTrack,
    InvalidPosition,
    DecoderUnavailable,
    DecoderFailed,
    OutputUnavailable,
    OutputFailed,
    Internal,
}

impl Error {
    pub(super) fn category(&self) -> &'static str {
        match self {
            Self::Unavailable => "player_unavailable",
            Self::Busy => "player_busy",
            Self::NotActive => "not_active",
            Self::InvalidTrack => "invalid_track",
            Self::InvalidPosition => "invalid_position",
            Self::DecoderUnavailable => "decoder_unavailable",
            Self::DecoderFailed => "decoder_failed",
            Self::OutputUnavailable => "output_unavailable",
            Self::OutputFailed => "output_failed",
            Self::Internal => "internal",
        }
    }
}

pub(super) use linux::Player;
