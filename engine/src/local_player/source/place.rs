// SPDX-License-Identifier: Apache-2.0
//! Where the source service and the player meet, and which user each of them expects there.
//!
//! Usually both are the same user, in the folder that only this user can open. A package can
//! give the service a user of its own, so that neither can read the keys of the other. Then each
//! side names the other one, and the kernel says who it is. A group only opens the way: it is
//! never enough.

use super::{Problem, INTERNAL};
use crate::local_player::{
    owner::NO_RUNTIME,
    protocol::{current_user, socket_directory},
    server::Socket,
};
use std::{
    ffi::OsString,
    fs::{File, Permissions},
    os::unix::fs::{chown, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// Beside the player's own socket, but in a folder that only a service locks.
const FOLDER: &str = "source";
const SOCKET: &str = "source.sock";
/// For the player and for all commands that talk to the service.
const SOCKET_VARIABLE: &str = "CASSIST_SOURCE_SOCKET";
const USER_VARIABLE: &str = "CASSIST_SOURCE_USER";

const RUNNING: Problem = "A source service is running already.";
const NO_USER: Problem = "\
The other user of the source service is not in /etc/passwd, or is root. Check the
name after --engine-user, or in CASSIST_SOURCE_USER.";
const NOT_BOTH: Problem = "\
CASSIST_SOURCE_SOCKET and CASSIST_SOURCE_USER belong together, and the first is a path
that begins with \"/\". Set both, or none.";
const BAD_FOLDER: Problem = "\
The folder of the socket must belong to the user of the source service, and nobody else
may write to it.";
const NO_GROUP: Problem = "\
The socket could not be given to the group of its folder. The user of the source
service must be in that group.";

/// The other side of a connection.
pub(super) struct Meeting {
    pub(super) socket: PathBuf,
    /// The only user that may be there.
    pub(super) user: u32,
}

impl Meeting {
    /// The service, for whoever asks it. Not inside a runtime: see `current_user`.
    pub(super) fn service() -> Result<Self, Problem> {
        let read = |name| std::env::var_os(name);
        Self::named(read(SOCKET_VARIABLE), read(USER_VARIABLE))?.map_or_else(Self::usual, Ok)
    }

    fn named(socket: Option<OsString>, user: Option<OsString>) -> Result<Option<Self>, Problem> {
        let (socket, user) = match (socket, user) {
            (None, None) => return Ok(None),
            (Some(socket), Some(user)) => (PathBuf::from(socket), user),
            _ => return Err(NOT_BOTH),
        };
        if !socket.is_absolute() {
            return Err(NOT_BOTH);
        }
        let user = user.to_str().and_then(user_named).ok_or(NO_USER)?;
        Ok(Some(Self { socket, user }))
    }

    /// The same user, in the folder of this user.
    fn usual() -> Result<Self, Problem> {
        let folder = socket_directory(true).map_err(|_| NO_RUNTIME)?.join(FOLDER);
        Ok(Self {
            socket: folder.join(SOCKET),
            user: current_user().map_err(|_| INTERNAL)?,
        })
    }
}

/// Whether what the environment says makes sense. The player asks before it starts, because
/// later nobody would see why there are no books.
pub(in crate::local_player) fn check_environment() -> Result<(), &'static str> {
    let named = Meeting::named(
        std::env::var_os(SOCKET_VARIABLE),
        std::env::var_os(USER_VARIABLE),
    );
    named.map_or(Err("source_user_refused"), |_| Ok(()))
}

/// The number of a user, by a name in `/etc/passwd` or by itself. Never root, who can do all
/// that this is meant to prevent.
fn user_named(name: &str) -> Option<u32> {
    let number = match name.bytes().all(|byte| byte.is_ascii_digit()) {
        true => name.parse().ok(),
        false => number_in(&std::fs::read_to_string("/etc/passwd").ok()?, name),
    };
    number.filter(|number| *number != 0)
}

fn number_in(table: &str, name: &str) -> Option<u32> {
    let mut found = table.lines().filter_map(|line| {
        let mut fields = line.split(':');
        let is_it = fields.next() == Some(name);
        is_it.then(|| fields.nth(1)?.parse().ok()).flatten()
    });
    found.next()
}

/// The one service at its place.
pub(super) struct Place {
    socket: PathBuf,
    /// The only user that it answers.
    pub(super) user: u32,
    /// Of the socket, if that user is another one.
    group: Option<u32>,
    /// The kernel drops it with the process, so a socket that is left is stale.
    _lock: File,
}

impl Place {
    /// For the player of the same user. Not inside a runtime: see `current_user`.
    pub(super) fn take() -> Result<Self, Problem> {
        let Meeting { socket, user } = Meeting::usual()?;
        let folder = socket.parent().ok_or(INTERNAL)?;
        match std::fs::create_dir(folder) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(NO_RUNTIME)
            }
            _ => {}
        }
        let lock = File::open(folder).map_err(|_| NO_RUNTIME)?;
        lock.try_lock().map_err(|_| RUNNING)?;
        Ok(Self {
            socket,
            user,
            group: None,
            _lock: lock,
        })
    }

    /// For the player of another user, in a folder that exists already.
    pub(super) fn take_for(player: &str, socket: &Path) -> Result<Self, Problem> {
        let user = user_named(player).ok_or(NO_USER)?;
        let folder = socket.parent().filter(|_| socket.is_absolute());
        let lock = File::open(folder.ok_or(BAD_FOLDER)?).map_err(|_| BAD_FOLDER)?;
        let found = lock.metadata().map_err(|_| BAD_FOLDER)?;
        let own = current_user().map_err(|_| INTERNAL)?;
        // Whoever can write there can put a socket of his own in this place.
        if !found.is_dir() || found.uid() != own || found.mode() & 0o022 != 0 {
            return Err(BAD_FOLDER);
        }
        lock.try_lock().map_err(|_| RUNNING)?;
        Ok(Self {
            socket: socket.to_owned(),
            user,
            group: Some(found.gid()),
            _lock: lock,
        })
    }

    pub(super) fn open(&self) -> Result<Socket, Problem> {
        let socket = Socket::bind(self.socket.clone()).map_err(|_| NO_RUNTIME)?;
        if let Some(group) = self.group {
            // Only its owner can connect until both are done.
            chown(&self.socket, None, Some(group)).map_err(|_| NO_GROUP)?;
            let mode = Permissions::from_mode(0o660);
            std::fs::set_permissions(&self.socket, mode).map_err(|_| NO_GROUP)?;
        }
        Ok(socket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_is_found_by_the_whole_name() {
        const TABLE: &str = "\
root:x:0:0:root:/root:/bin/bash
_cassist-source:x:991:990::/:/usr/sbin/nologin
broken
_cassist:x:992:989::/:/usr/sbin/nologin
_cassist:x:7:7::/:/bin/sh
half:x:many:1::/:/bin/sh
";
        let number = |name| number_in(TABLE, name);
        assert_eq!(number("_cassist"), Some(992));
        assert_eq!(number("_cassist-source"), Some(991));
        for name in ["cassist", "_cass", "broken", "half", "", "x"] {
            assert_eq!(number(name), None, "{name}");
        }
        for name in ["0", "root", "", "nobody-has-this-name", "99999999999", "-1"] {
            assert_eq!(user_named(name), None, "{name}");
        }
        assert_eq!(user_named("992"), Some(992));
    }

    #[test]
    fn both_are_named_or_none() {
        let some = |text: &str| Some(OsString::from(text));
        let named = |socket, user| Meeting::named(socket, user).map(|found| found.is_some());
        assert_eq!(named(None, None), Ok(false));
        assert_eq!(named(some("/run/x/s"), some("7")), Ok(true));
        for (socket, user, problem) in [
            (some("/run/x/s"), None, NOT_BOTH),
            (None, some("7"), NOT_BOTH),
            (some("run/x/s"), some("7"), NOT_BOTH),
            (some("/run/x/s"), some("0"), NO_USER),
            (some("/run/x/s"), some("nobody-has-this-name"), NO_USER),
        ] {
            assert_eq!(named(socket, user), Err(problem));
        }
    }
}
