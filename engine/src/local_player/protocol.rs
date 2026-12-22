// SPDX-License-Identifier: Apache-2.0
//! One JSON request line and one JSON response line per connection.

use super::library::Listing;
use serde::{Deserialize, Serialize};
use std::{
    fs::{DirBuilder, File, OpenOptions, Permissions},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

/// Largest request, including its newline.
pub(super) const MAX_REQUEST: usize = 4_096;
/// Largest response a client accepts. A full listing stays below this.
pub(super) const MAX_RESPONSE: u64 = 1 << 20;
/// Limit for reading a request, and separately for writing its response.
pub(super) const IO_LIMIT: Duration = Duration::from_secs(2);
/// Limit for carrying out one command.
pub(super) const COMMAND_LIMIT: Duration = Duration::from_secs(10);
pub(super) const SOCKET: &str = "player.sock";

#[derive(Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Request {
    // Braces make serde refuse unknown fields here too.
    List { path: Option<String> },
    Play { path: String },
    Pause {},
    Resume {},
    Stop {},
    Next {},
    Previous {},
    Status {},
    Seek { milliseconds: u64 },
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Response {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) status: Option<StatusReport>,
    /// For `play`, holds no entries: it only reports what a queue left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) listing: Option<Listing>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct StatusReport {
    pub(super) state: String,
    pub(super) track: Option<String>,
    pub(super) rendered_position_ms: u64,
    pub(super) error: Option<String>,
    /// What a listener hears is not measured.
    pub(super) presentation: String,
    /// Differs for every playback of a track. Absent without a track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) track_instance: Option<u64>,
    /// Absent without a track, and null if its length is unknown.
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) duration_ms: Option<Option<u64>>,
    /// Position from 1 in the folder being played. Absent for a single file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) queue_position: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) queue_length: Option<usize>,
    /// Present, and true, if the folder holds more than the queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) queue_truncated: Option<bool>,
    /// Present if any track of the folder could not be played.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) skipped_tracks: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_skipped: Option<Skipped>,
}

/// Keeps null apart from an absent field.
fn nullable<'de, D: serde::Deserializer<'de>>(source: D) -> Result<Option<Option<u64>>, D::Error> {
    Option::deserialize(source).map(Some)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Skipped {
    pub(super) track: String,
    pub(super) error: String,
}

/// Finds the private socket directory, creating it only for the server.
pub(super) fn socket_directory(create: bool) -> Result<PathBuf, &'static str> {
    const REFUSED: &str = "runtime_directory_refused";
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or("runtime_directory_missing")?;
    let user = current_user()?;
    let parent = open_directory(&runtime).map_err(|_| "runtime_directory_missing")?;
    let parent = parent.metadata().map_err(|_| REFUSED)?;
    if parent.uid() != user || parent.mode() & 0o022 != 0 {
        return Err(REFUSED);
    }

    let path = runtime.join("cassist");
    if create {
        match DirBuilder::new().mode(0o700).create(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(REFUSED);
            }
            _ => {}
        }
    }
    let directory = open_directory(&path).map_err(|error| {
        if !create && error.kind() == std::io::ErrorKind::NotFound {
            "not_running"
        } else {
            REFUSED
        }
    })?;
    let metadata = directory.metadata().map_err(|_| REFUSED)?;
    if metadata.uid() != user {
        return Err(REFUSED);
    }
    if metadata.mode() & 0o777 != 0o700 {
        if !create {
            return Err(REFUSED);
        }
        directory
            .set_permissions(Permissions::from_mode(0o700))
            .map_err(|_| REFUSED)?;
    }
    Ok(path)
}

fn open_directory(path: &Path) -> std::io::Result<File> {
    use nix::fcntl::OFlag;
    OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW).bits())
        .open(path)
}

/// Reads this process's effective UID from the kernel's credentials for a
/// socket pair, exactly as the peer check does.
pub(super) fn current_user() -> Result<u32, &'static str> {
    let read = || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()?;
        let _context = runtime.enter();
        let (socket, _peer) = tokio::net::UnixStream::pair()?;
        std::io::Result::Ok(socket.peer_cred()?.uid())
    };
    read().map_err(|_| "user_unavailable")
}
