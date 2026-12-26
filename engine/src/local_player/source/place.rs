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
use nix::fcntl::OFlag;
use std::{
    ffi::OsString,
    fs::{File, Permissions},
    io::ErrorKind,
    os::unix::fs::{chown, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// Beside the player's own socket.
const FOLDER: &str = "source";
/// Beside the socket of the service, for it alone: whoever can open a file can also lock it.
const LOCK: &str = ".lock";
const SOCKET: &str = "source.sock";
/// For the player and for all commands that talk to the service.
const SOCKET_VARIABLE: &str = "CASSIST_SOURCE_SOCKET";
const USER_VARIABLE: &str = "CASSIST_SOURCE_USER";

const RUNNING: Problem = "A source service is running already.";
const NO_USER: Problem = "\
The other user of the source service is not in /etc/passwd, or is root or nobody. Check the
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

/// What the player says if the environment makes no sense. Then the service is never asked, and
/// nobody else is asked in its place.
pub(in crate::local_player) fn problem() -> Option<&'static str> {
    let named = Meeting::named(
        std::env::var_os(SOCKET_VARIABLE),
        std::env::var_os(USER_VARIABLE),
    );
    named.is_err().then_some("source_user_refused")
}

/// What the kernel says for every user that it cannot name, for example of a container.
const ANYBODY: u32 = 65_534;

/// The number of a user, by a name in `/etc/passwd` or by itself. Never root, who can do all
/// that this is meant to prevent, and never the one that stands for many.
fn user_named(name: &str) -> Option<u32> {
    let number = match name.bytes().all(|byte| byte.is_ascii_digit()) {
        true => name.parse().ok(),
        false => number_in(&std::fs::read_to_string("/etc/passwd").ok()?, name),
    };
    number.filter(|number| ![0, ANYBODY, u32::MAX].contains(number))
}

fn number_in(table: &str, name: &str) -> Option<u32> {
    let mut found = table.lines().filter_map(|line| {
        let mut fields = line.split(':');
        let is_it = fields.next() == Some(name);
        is_it.then(|| fields.nth(1)?.parse().ok()).flatten()
    });
    found.next()
}

/// Whether others may be able to open the file of a lock, and so to hold it.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Others {
    MustNot,
    /// Some disks know no modes. Then the worst is that the service does not start.
    MayOpen,
}

/// A file for the lock of one service. It stays, and holds nothing. Nobody else can open it, if
/// the disk can do that.
pub(super) fn lock_in(folder: &Path, others: Others) -> std::io::Result<File> {
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    options.mode(0o600).custom_flags(OFlag::O_NOFOLLOW.bits());
    let lock = options.open(folder.join(LOCK))?;
    // One that somebody else had put there would be his.
    let found = lock.metadata()?;
    let is_closed = found.mode() & 0o077 == 0 || others == Others::MayOpen;
    let is_own = found.is_file() && is_closed;
    is_own
        .then_some(lock)
        .ok_or(ErrorKind::PermissionDenied.into())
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
        let lock = lock_in(folder, Others::MustNot).map_err(|_| NO_RUNTIME)?;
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
        let folder = folder.ok_or(BAD_FOLDER)?;
        let found = File::open(folder).and_then(|folder| folder.metadata());
        let found = found.map_err(|_| BAD_FOLDER)?;
        let own = current_user().map_err(|_| INTERNAL)?;
        // Whoever can write there can put a socket of his own in this place.
        if !found.is_dir() || found.uid() != own || found.mode() & 0o022 != 0 {
            return Err(BAD_FOLDER);
        }
        let lock = lock_in(folder, Others::MustNot).map_err(|_| BAD_FOLDER)?;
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
    use crate::local_player::{
        library::Library,
        source::{service, shelf::ROOT},
        Scratch,
    };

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
        for name in [
            "0",
            "root",
            "nobody",
            "65534",
            "",
            "nobody-has-this-name",
            "4294967295",
            "-1",
        ] {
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

    /// Every way from the player to a book, with names that make no sense: nobody is asked, also
    /// not the service at the usual place, and no copy is opened. The variables belong to a whole
    /// process, so this runs in one of its own.
    #[test]
    fn without_a_good_name_nobody_else_is_asked() {
        use std::process::Command;
        for names in [
            &[
                (SOCKET_VARIABLE, "/run/x"),
                (USER_VARIABLE, "nobody-has-this-name"),
            ][..],
            &[(SOCKET_VARIABLE, "/run/x"), (USER_VARIABLE, "65534")],
            &[(SOCKET_VARIABLE, "/run/x"), (USER_VARIABLE, "0")],
            &[(SOCKET_VARIABLE, "run/x"), (USER_VARIABLE, "7")],
            &[(SOCKET_VARIABLE, "/run/x")],
            &[(USER_VARIABLE, "7")],
        ] {
            // As the runtime folder of a user is, whatever TMPDIR and the umask are: the name of a
            // socket has room for 107 bytes, and a folder in which others can write is refused.
            let scratch = Scratch::in_memory();
            std::fs::set_permissions(&scratch.0, Permissions::from_mode(0o700)).unwrap();
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", "--ignored", "--nocapture"]);
            command.arg("local_player::source::place::tests::with_a_bad_name");
            command.env("XDG_RUNTIME_DIR", &scratch.0);
            command.envs(names.iter().copied());
            let output = command.output().unwrap();
            let said = String::from_utf8_lossy(&output.stdout);
            let why = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success() && said.contains("1 passed"),
                "{names:?} {said} {why}"
            );
        }
    }

    #[test]
    #[ignore = "only within the test before this one"]
    fn with_a_bad_name() {
        const BOOK: &str = "0123456789abcdef0123456789abcdef";
        assert_eq!(problem(), Some("source_user_refused"));
        // Somebody listens at the usual place.
        let usual = Meeting::usual().unwrap();
        std::fs::create_dir(usual.socket.parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&usual.socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        assert!(Meeting::service().is_err());
        // The root, a library, a podcast, and "Already copied" with one of its copies.
        for path in ["", "/b-1", "/p-1", "/p-1/i-2", "/c-copies"] {
            assert!(service::browse(&format!("{ROOT}{path}")).is_err(), "{path}");
        }
        let copy = format!("/c-copies/x-{BOOK}");
        for path in ["/b-1/i-2", "/p-1/i-2/e-3", &copy, &format!("{copy}/t-11")] {
            let path = format!("{ROOT}{path}");
            for begin in [false, true] {
                assert!(service::ready(&path, begin).is_err(), "{path}");
            }
            let (_open, ended) = tokio::sync::oneshot::channel();
            let followed = service::follow(&path, ended, |_| ());
            assert!(matches!(followed, Some(Err(_))), "{path}");
        }
        let nobody = listener.accept().unwrap_err();
        assert_eq!(nobody.kind(), std::io::ErrorKind::WouldBlock);
        // A copy that is there stays, and is not opened.
        let scratch = Scratch::new();
        let (music, copies) = (scratch.0.join("music"), scratch.0.join("copies"));
        for folder in [&music, &copies.join(BOOK)] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("1 one.flac"), "").unwrap();
        }
        let library = Library::open(&music).unwrap().with_copies(&music, &copies);
        assert!(library.select("1 one.flac").is_ok());
        for path in [
            format!("/source/{BOOK}"),
            format!("/source/{BOOK}/1 one.flac"),
        ] {
            assert_eq!(library.select(&path).err(), Some("not_found"));
        }
        assert!(copies.join(BOOK).join("1 one.flac").exists());
    }
}
