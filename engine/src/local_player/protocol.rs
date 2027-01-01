// SPDX-License-Identifier: Apache-2.0
//! One JSON request line and one JSON response line per connection.

use super::{
    audio::{Percent, Repeat},
    library::Listing,
};
use crate::lan::{Claim, NoAccess, Permission};
use serde::{Deserialize, Serialize};
use std::{
    fs::{DirBuilder, File, OpenOptions, Permissions},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use zeroize::Zeroizing;

/// Largest request, including its newline.
pub(super) const MAX_REQUEST: usize = 4_096;
/// Largest response a client accepts. A full listing stays below this.
pub(crate) const MAX_RESPONSE: u64 = 1 << 20;
/// Limit for reading a request, and separately for writing its response.
pub(super) const IO_LIMIT: Duration = Duration::from_secs(2);
/// Limit for carrying out one command.
pub(crate) const COMMAND_LIMIT: Duration = Duration::from_secs(10);
pub(super) const SOCKET: &str = "player.sock";

#[derive(Deserialize, Serialize)]
#[serde(
    tag = "command",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum Request {
    // Braces make serde refuse unknown fields here too.
    List {
        path: Option<String>,
    },
    Play {
        path: String,
        /// For a folder: which file to begin with, from 0, and at how many milliseconds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<(usize, u64)>,
    },
    Pause {},
    Resume {},
    Stop {},
    Next {},
    Previous {},
    Status {},
    Seek {
        milliseconds: u64,
    },
    Volume {
        percent: Percent,
    },
    Repeat {
        mode: Repeat,
    },
    Shuffle {
        on: bool,
    },
    /// Silence the current playback after this many milliseconds of programme
    /// time. Not wall time, and not a position in the file.
    Sleep {
        after_ms: u64,
    },
    /// Cancel the timer accepted for this playback. `timer` is its generation.
    #[serde(rename = "cancelsleep")]
    CancelSleep {
        timer: u64,
    },
    /// Asks for a one-time code that pairs one device over the network.
    Pair {
        right: Permission,
    },
    /// The same for one browser. Its code is short, as a person types it.
    #[serde(rename = "pairbrowser")]
    PairBrowser {
        right: Permission,
        /// Only if no device was ever paired here. The player checks that in the step
        /// that makes the code.
        first_only: bool,
    },
    Paired {},
    /// `pairing` is a number of up to 10 digits, or a whole grant ID.
    Unpair {
        pairing: String,
    },
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Response {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    /// Only with `lan_failed`: the category of what went wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    /// Only for `pair`, `paired` and `unpair`: older clients refuse it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lan: Option<LanAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) status: Option<StatusReport>,
    /// For `play`, holds no entries: it only reports what a queue left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) listing: Option<Listing>,
    /// Only for `sleep`: the generation to pass to `cancelsleep`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) timer: Option<u64>,
}

/// The answer to `pair`, `paired` or `unpair`, under the name of that command.
/// It can hold a pairing code, so it must never get a derived `Debug`.
#[derive(Deserialize, Serialize)]
#[serde(
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum LanAnswer {
    Pair {
        /// `https://ADDRESS:PORT`, exactly as the code holds it.
        address: String,
        code: PairCode,
        expires_in_seconds: u64,
        /// The player made a new key, so every device must be paired again.
        new_key: bool,
    },
    #[serde(rename = "pairbrowser")]
    PairBrowser {
        /// Where the browser has to go, as `https://ADDRESS:PORT`.
        address: String,
        code: PairCode,
        expires_in_seconds: u64,
        /// Of the certificate, as browsers show it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fingerprint: Option<String>,
        /// Every place is taken, so only a browser that is paired already can use it.
        #[serde(default)]
        full: bool,
    },
    Paired {
        /// Newest first.
        pairings: Vec<PairingEntry>,
        /// Fixed names of what the owner should know. Empty if all is well.
        health: Vec<String>,
        /// Without access, but not off the disk for sure: a restart could bring them back.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed: Vec<RemovedEntry>,
        /// In Unix seconds, if the player was off for long by the clock.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        was_off_since: Option<u64>,
    },
    Unpair {
        /// Absent if the player does not know it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        number: Option<u32>,
        /// Whether this request removed a pairing.
        found: bool,
        saved: RemovalSave,
    },
}

/// Times are in Unix seconds, by the clock of the player.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PairingEntry {
    pub(crate) number: u32,
    pub(crate) right: Permission,
    /// What the device calls itself. Only to show, and already safe for that.
    pub(crate) name: String,
    /// What it says it is. Nobody checked that.
    pub(crate) claims: Option<Claim>,
    /// Whether it was ever used since it was paired.
    pub(crate) used: bool,
    /// 0 if the clock was not set then.
    pub(crate) paired_at: u64,
    /// Only if a clock was believed at that moment.
    pub(crate) last_used: Option<u64>,
    /// How many whole days without a use until it ends.
    pub(crate) ends_after_days: u64,
    /// Paired with the code that was issued last.
    pub(crate) latest_code: bool,
    /// Why it has no access now, although nobody has removed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) no_access: Option<NoAccess>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RemovedEntry {
    pub(crate) number: u32,
    /// As in `PairingEntry`.
    pub(crate) name: String,
}

/// Whether a removal will survive a restart.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RemovalSave {
    /// Also if the pairing was gone already and everything was saved again.
    Saved,
    NotSaved,
    StillSaving,
    DirectoryReplaced,
    /// The pairing was gone already, and nothing was saved now.
    RemovedBefore,
    /// From a newer player. The client reports it and does not guess.
    #[serde(untagged)]
    Unknown(String),
}

/// A pairing code: a secret until it is used or expires. Wiped when dropped.
pub(crate) struct PairCode(Zeroizing<String>);

impl PairCode {
    /// Longest accepted code. A real one has about 220 characters.
    const MAX: usize = 1_024;

    /// Takes unpadded base64url only, so printing it cannot control a terminal.
    pub(crate) fn new(code: Zeroizing<String>) -> Option<Self> {
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
        ((1..=Self::MAX).contains(&code.len()) && code.bytes().all(plain)).then_some(Self(code))
    }

    /// Only for the one place that prints it.
    pub(crate) fn reveal(&self) -> &str {
        &self.0
    }
}

impl Serialize for PairCode {
    fn serialize<S: serde::Serializer>(&self, target: S) -> Result<S::Ok, S::Error> {
        target.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for PairCode {
    /// Borrows from the received line, so no other copy is made. The error does
    /// not repeat the code.
    fn deserialize<D: serde::Deserializer<'de>>(source: D) -> Result<Self, D::Error> {
        let refused = || -> D::Error { serde::de::Error::custom("pairing code refused") };
        let code = <&str>::deserialize(source).map_err(|_| refused())?;
        Self::new(Zeroizing::new(code.to_owned())).ok_or_else(refused)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StatusReport {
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
    /// What the file itself says. Each is absent if it does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) album: Option<String>,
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
    /// Absent at 100, because an older client refuses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) volume: Option<Percent>,
    /// Present, and true, if somebody may have set a volume that the player does not know,
    /// until somebody sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) volume_unread: Option<bool>,
    /// Absent if off, for the same reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) repeat: Option<Repeat>,
    /// The same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) shuffle: Option<bool>,
    /// Present, and `unavailable`, if the folder after `--source-cache` cannot be used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source_cache: Option<String>,
    /// Only if the service for books is not asked, `source_user_refused`, or if its last answer
    /// was one for a newer player, `source_other_version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source: Option<String>,
    /// Present only if the player was started with network control, because an
    /// older client refuses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) lan: Option<LanReport>,
}

/// Whether paired devices can reach the player. Holds no secret.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LanReport {
    /// `starting`, `running` or `failed`. `off` only if a key may be in reach of helpers
    /// although `--state` was given.
    pub(crate) state: String,
    /// With `failed` and `off`: the category, as with `lan_failed`. With `running` only
    /// `home_network_unknown` and `no_home_network`: then no other device gets in,
    /// `no_private_address`: then no new one can be paired, or
    /// `network_card_unclear`: then none does over `cards`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    /// Only with `state_directory_unclear`: the program that is in the way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) program: Option<String>,
    /// `https://ADDRESS:PORT`, if it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) address: Option<String>,
    /// The SHA-256 of the player's own certificate, as browsers show it. Only with
    /// `running`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fingerprint: Option<String>,
    /// A removed device has no access, but a restart could bring it back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) unsaved_removal: bool,
    /// The names of network cards of which nobody can tell whether all behind them are at home.
    /// No other device gets in over them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) cards: Vec<String>,
    /// Those of them that are a bridge, bond or team, each with the port that keeps it closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) closed: Vec<(String, String)>,
    /// Only with `no_home_network`: what the player found instead, as `virtual`, `tunnel`,
    /// `mobile` and `public_address`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) saw: Vec<String>,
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
pub(crate) fn socket_directory(create: bool) -> Result<PathBuf, &'static str> {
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
pub(crate) fn current_user() -> Result<u32, &'static str> {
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

#[cfg(test)]
mod wire {
    use super::{Request, Response};

    #[test]
    fn older_commands_keep_their_bytes_and_only_sleep_returns_a_timer() {
        let volume = br#"{"command":"volume","percent":40}"#;
        assert!(matches!(
            serde_json::from_slice::<Request>(volume).unwrap(),
            Request::Volume { .. }
        ));
        let mut response = Response::default();
        assert_eq!(serde_json::to_vec(&response).unwrap(), b"{}");
        response.timer = Some(17);
        assert_eq!(serde_json::to_vec(&response).unwrap(), br#"{"timer":17}"#);
        let sleep = br#"{"command":"sleep","afterMs":1000}"#;
        assert!(matches!(
            serde_json::from_slice::<Request>(sleep).unwrap(),
            Request::Sleep { after_ms: 1000 }
        ));
        let cancel = br#"{"command":"cancelsleep","timer":17}"#;
        assert!(matches!(
            serde_json::from_slice::<Request>(cancel).unwrap(),
            Request::CancelSleep { timer: 17 }
        ));
        // An older success still has no timer field for a later client to require.
        assert!(serde_json::from_slice::<Response>(b"{}")
            .unwrap()
            .timer
            .is_none());
    }
}
