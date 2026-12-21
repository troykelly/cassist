// SPDX-License-Identifier: Apache-2.0
//! Startup-only media delegation. No file capability crosses into the child.

use super::invalid;
use cassist_engine::{file_source::SealedLocalWave, lan_service::LocalWaveMetadata};
use nix::{
    fcntl::OFlag,
    sys::stat::{major, minor},
    unistd::{dup2_stderr, dup2_stdout},
};
use std::{
    fs::{File, OpenOptions},
    io,
    num::NonZeroU64,
    os::{
        fd::AsFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
};

const MAX_SOURCE_BYTES: u64 = 128 * 1024 * 1024;

pub(super) fn take_projection() -> io::Result<[u8; 14]> {
    // Single-threaded, before logging, runtime or child creation. The original
    // descriptor is still present after a CLOEXEC duplicate; retire it first.
    let source = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let sink = OpenOptions::new()
        .write(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_NOCTTY).bits())
        .open("/dev/null")?;
    let stat = sink.metadata()?;
    if !stat.file_type().is_char_device() || (major(stat.rdev()), minor(stat.rdev())) != (1, 3) {
        return Err(invalid());
    }
    dup2_stdout(&sink)?;
    // Drop any inherited fd 2 alias as well; this mode has no diagnostics.
    dup2_stderr(&sink)?;
    drop(sink);
    projection(source)
}

fn projection(source: File) -> io::Result<[u8; 14]> {
    let source = SealedLocalWave::from_file(source, NonZeroU64::new(MAX_SOURCE_BYTES).unwrap())
        .map_err(|_| invalid())?;
    let channels = u16::try_from(source.wave().channels()).map_err(|_| invalid())?;
    let rate = source.wave().sample_rate().get();
    let frames = source.wave().frames();
    drop(source);
    LocalWaveMetadata::new(channels, rate, frames).ok_or_else(invalid)?;
    let mut projection = [0; 14];
    projection[..2].copy_from_slice(&channels.to_be_bytes());
    projection[2..6].copy_from_slice(&rate.to_be_bytes());
    projection[6..].copy_from_slice(&frames.to_be_bytes());
    Ok(projection)
}
