//! Crash-safe storage of paired-controller records in one private directory.
//!
//! The file is replaced as a whole: write a temporary file, sync it, rename it
//! over the old one, sync the directory. A crash leaves the old content or the
//! new content, never a mixture. Anything unexpected on disk is an error for
//! the caller to report. It is never treated as an empty store. Only an explicit
//! `Store::reset` discards content.
//!
//! The checksum detects damage, not tampering: whoever can write the file can
//! also write a matching checksum. Nor can the store tell that an older copy
//! was restored. Such a copy can bring back a revoked controller, for as long as
//! it is used, and for about 90 days without. Stop the player before restoring
//! one. If the directory is replaced while the store is open, saves go to the old directory, not to the
//! one that the path names now. `Store::is_directory` lets the caller check.
//!
//! Every call blocks on the filesystem. Keep them off render and async threads.
//! The caller creates the directory, and makes its own entry durable.

use super::{
    is_unsafe_in_name, life::Kept, Claim, CodeFrom, ControllerId, GrantId, Hash, InvalidScope,
    Kind, MadeFor, Permission, MAX_NAME, MAX_WIRE_INTEGER,
};
use nix::{
    errno::Errno,
    fcntl::{openat, renameat, AtFlags, Flock, FlockArg, OFlag},
    sys::{
        memfd::{memfd_create, MFdFlags},
        stat::{fchmod, fstat, fstatat, FileStat, Mode, SFlag},
    },
    unistd::{fsync, read, unlinkat, write, UnlinkatFlags},
};
use serde::{
    de::{self, IgnoredAny, Visitor},
    Deserialize, Deserializer, Serialize, Serializer,
};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, fmt, os::fd::OwnedFd};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

const FILE: &str = "controllers.json";
/// One fixed name is enough: the directory lock admits a single writer.
const TEMPORARY: &str = "controllers.json.tmp";
/// While a test has a file of this name in the directory, its disk is full. The faults in
/// `tests` are for one thread only, and a service opens and saves on threads of its own.
#[cfg(test)]
pub(crate) const FULL: &str = "synthetic-full-disk";
/// The format of the first release, or a lower one, means that the player was updated. Whoever
/// adds backups takes the next number, so that a store in the new format without its marker
/// means that it was restored; writes the marker first, and only then the new format; and does
/// neither while an update is on trial. Versions 1 to 3 were never published. They are refused
/// and not converted: the owner pairs again.
const VERSION: u64 = 4;
const MAX_FILE: usize = 64 * 1024;
pub(super) const MAX_RECORDS: usize = 32;
const MAX_ORIGIN: usize = 512;
/// Above the largest valid encoding, so buffers holding digests never move.
const ENCODED_CAPACITY: usize = 48 * 1024;

/// The engine identity that the records belong to.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Identity {
    pub(super) origin: String,
    pub(super) pin: [u8; 32],
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Record {
    /// Names this controller to the owner. Below `Loaded::next_number`, and
    /// never given to another one.
    pub(super) number: u32,
    /// What the client calls itself. Only to show. Empty if there is none.
    pub(super) name: String,
    pub(super) controller_id: String,
    pub(super) grant_id: String,
    /// Of the bearer, or of the cookie of a browser.
    pub(super) token_digest: Hash,
    pub(super) right: Permission,
    pub(super) made_for: MadeFor,
    pub(super) claims: Option<Claim>,
    pub(super) outputs: Outputs,
    /// When a browser moved to its present address. This version moves none, and keeps it.
    pub(super) moved_at: Option<u64>,
    /// Whether it was ever used. Without that, a pairing may be the left-over of an
    /// answer that never arrived.
    pub(super) used: bool,
    /// How much time had passed at the last use, as `Kept::passed` counts it. Pairing is one.
    /// This alone decides when it ends.
    pub(super) last_use: u64,
    /// Unix seconds, by the clock of then, or 0 if that was never set. These two only show
    /// something and decide nothing.
    pub(super) paired_at: u64,
    /// `None` if it was never used, or not since a clock was believed.
    pub(super) last_used_at: Option<u64>,
}

const ENGINE: &str = "engine";
const HOME_ASSISTANT: &str = "home_assistant";

/// A controller ID has 22 characters, so it is never one of the words.
fn code_from(text: &str) -> Result<CodeFrom, InvalidScope> {
    Ok(match text {
        ENGINE => CodeFrom::Engine,
        HOME_ASSISTANT => CodeFrom::HomeAssistant,
        id => CodeFrom::Client(ControllerId::parse(id)?),
    })
}

/// Which outputs a controller may use. A version that knows only `All` keeps a list as it is,
/// and gives that controller no access: it cannot tell what the list allows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Outputs {
    All,
    /// Their ids, from 1 to `MAX_OUTPUTS`, each once.
    Only(Vec<String>),
}

const MAX_OUTPUTS: usize = 8;
/// Of the ids of the router.
const MAX_OUTPUT_ID: usize = 16;

/// The player was off for longer than what counts of it. Shown to the owner for some time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WasOff {
    /// Unix seconds, by the clock.
    pub(super) since: u64,
    /// How much time had passed when this was found.
    pub(super) found: u64,
}

/// What a store holds. Nothing in it is checked before it is written or after it was read
/// elsewhere than here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Content {
    /// May include some that have ended: this module does not count time.
    pub(super) records: Vec<Record>,
    pub(super) kept: Kept,
    pub(super) was_off: Option<WasOff>,
    /// The number for the next controller, from 1.
    pub(super) next_number: u32,
    /// Whether a client was ever paired here. Unlike the number, a pairing that could
    /// not be saved does not count.
    pub(super) ever_paired: bool,
}

impl Content {
    /// Of a new store.
    pub(super) const EMPTY: Self = Self {
        records: Vec::new(),
        kept: Kept {
            passed: 0,
            clock: None,
        },
        was_off: None,
        next_number: 1,
        ever_paired: false,
    };
}

#[derive(Debug)]
#[cfg_attr(test, derive(PartialEq, Eq))]
pub(super) struct Loaded {
    pub(super) content: Content,
    /// The file names another origin. The next save replaces that.
    pub(super) moved: bool,
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Identity([REDACTED])")
    }
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Record([REDACTED])")
    }
}

/// What is known about the stored content after a save that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Durable {
    /// The content from before this save is certainly still the durable one.
    /// Given only after this `Store` has completed a save.
    Old,
    /// A crash now may leave the content of this save, of the one before it,
    /// or of an earlier one, by this process or a previous one, that was not
    /// known to be durable. A later successful save settles it.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    /// A record or a time is not one this format can hold.
    Invalid,
    TooLarge,
    NoSpace,
    Io(Errno),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Error {
    InvalidIdentity,
    UnsafeDirectory,
    InUse,
    UnsafeFile,
    TooLarge,
    Damaged,
    /// By a newer version. Going back to that one can still read it.
    UnsupportedVersion,
    /// By an earlier version, none of which was ever published.
    OldVersion,
    OtherIdentity,
    /// Opening failed in the operating system. Says nothing about the content.
    Unavailable(Errno),
    /// The only error that `Store::save` returns. `Store::reset` may too.
    Save {
        cause: Cause,
        durable: Durable,
    },
}

impl Error {
    pub(super) fn category(&self) -> &'static str {
        match self {
            Self::InvalidIdentity => "pairing_store_invalid_identity",
            Self::UnsafeDirectory => "pairing_store_unsafe_directory",
            Self::InUse => "pairing_store_in_use",
            Self::UnsafeFile => "pairing_store_unsafe_file",
            Self::TooLarge => "pairing_store_too_large",
            Self::Damaged => "pairing_store_damaged",
            Self::UnsupportedVersion => "pairing_store_unsupported_version",
            Self::OldVersion => "pairing_store_old_version",
            Self::OtherIdentity => "pairing_store_other_identity",
            Self::Unavailable(_) => "pairing_store_unavailable",
            // Not knowing matters more to the caller than the cause.
            Self::Save {
                durable: Durable::Unknown,
                ..
            } => "pairing_save_unknown",
            Self::Save { cause, .. } => match cause {
                Cause::Invalid => "pairing_save_invalid",
                Cause::TooLarge => "pairing_save_too_large",
                Cause::NoSpace => "pairing_save_no_space",
                Cause::Io(_) => "pairing_save_failed",
            },
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.category())
    }
}

impl std::error::Error for Error {}

impl From<Errno> for Cause {
    fn from(error: Errno) -> Self {
        match error {
            Errno::ENOSPC | Errno::EDQUOT => Self::NoSpace,
            other => Self::Io(other),
        }
    }
}

/// Every system call here, so that tests can fail or stop at each one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    CreateOwnerProbe,
    StatOwnerProbe,
    StatDirectory,
    ReopenDirectory,
    LockDirectory,
    OpenFile,
    StatFile,
    ReadFile,
    StatTemporary,
    RemoveTemporary,
    CreateTemporary,
    SetTemporaryMode,
    WriteTemporary,
    SyncTemporary,
    Rename,
    SyncDirectory,
}

/// Runs one system call, again if a signal interrupted it.
fn step<T>(step: Step, mut call: impl FnMut() -> nix::Result<T>) -> nix::Result<T> {
    loop {
        #[cfg(test)]
        let result = tests::fault::run(step, &mut call);
        #[cfg(not(test))]
        let result = {
            let _ = step;
            call()
        };
        if !matches!(result, Err(Errno::EINTR)) {
            return result;
        }
    }
}

/// Bytes to ask for in one read or write. Tests force short transfers.
#[cfg(not(test))]
fn transfer(wanted: usize) -> usize {
    wanted
}
#[cfg(test)]
use tests::fault::transfer;

/// The open store. Dropping it releases the directory.
pub(super) struct Store {
    directory: Flock<OwnedFd>,
    owner: u32,
    identity: Identity,
    /// The highest that was loaded or given to a save.
    passed: u64,
    next_number: u32,
    /// Whether the visible file is known to be durable. Only a complete save
    /// by this store shows that: see `open`.
    settled: bool,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("settled", &self.settled)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Another origin than the stored one is accepted, and stored by the next
    /// save. A crash before that leaves the old one. Another pin is refused.
    pub(super) fn open(dir: OwnedFd, identity: &Identity) -> Result<(Self, Loaded), Error> {
        let mut store = Self::claim(dir, identity)?;
        let loaded = match read_file(&store.directory, store.owner)? {
            Some(bytes) => decode(&bytes, identity)?,
            None => Loaded {
                content: Content::EMPTY,
                moved: false,
            },
        };
        store.passed = loaded.content.kept.passed;
        store.next_number = loaded.content.next_number;
        store.clear_temporary()?;
        // An earlier process may have renamed the file and then stopped before
        // its directory sync. This does not settle the store: if that sync was
        // tried and failed, the system may report the failure only that once.
        store.sync_directory().map_err(Error::Unavailable)?;
        Ok((store, loaded))
    }

    /// Discards every record and the time that has passed, starts the numbers again, and
    /// opens the empty store. For an explicit request only, never as a reaction
    /// to a failed `open`.
    ///
    /// It does not read the content, so the file may be damaged, too large, or
    /// of another identity or version. It must still be a private file of ours.
    /// After an error the old content may remain: call this again.
    pub(super) fn reset(dir: OwnedFd, identity: &Identity) -> Result<Self, Error> {
        let mut store = Self::claim(dir, identity)?;
        open_file(&store.directory, store.owner)?;
        store.clear_temporary()?;
        // Replacing is safer than removing. A second attempt to remove finds
        // nothing to do, and cannot show that the first one became durable.
        store.save(Content::EMPTY)?;
        Ok(store)
    }

    /// Whether `dir` is the directory that this store holds. Open the path
    /// again and pass the result, to learn whether it was replaced.
    pub(super) fn is_directory(&self, dir: &OwnedFd) -> Result<bool, Error> {
        let stat = |fd: &OwnedFd| step(Step::StatDirectory, || fstat(fd));
        let held = stat(&self.directory).map_err(Error::Unavailable)?;
        let other = stat(dir).map_err(Error::Unavailable)?;
        Ok((held.st_dev, held.st_ino) == (other.st_dev, other.st_ino))
    }

    /// Checks and locks the directory, and touches nothing in it.
    fn claim(dir: OwnedFd, identity: &Identity) -> Result<Self, Error> {
        if !valid_origin(&identity.origin) {
            return Err(Error::InvalidIdentity);
        }
        let owner = effective_owner().map_err(Error::Unavailable)?;
        let stat = step(Step::StatDirectory, || fstat(&dir)).map_err(Error::Unavailable)?;
        if !is_private(&stat, SFlag::S_IFDIR, 0o700, owner) {
            return Err(Error::UnsafeDirectory);
        }
        // The lock belongs to an open file description. Take a fresh one, so
        // that a duplicate of the caller's descriptor cannot share the lock.
        let directory = step(Step::ReopenDirectory, || {
            let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
            openat(&dir, ".", flags, Mode::empty())
        })
        .map_err(Error::Unavailable)?;
        drop(dir);
        let mut unlocked = Some(directory);
        let directory = step(Step::LockDirectory, || {
            let directory = unlocked.take().ok_or(Errno::EBADF)?;
            Flock::lock(directory, FlockArg::LockExclusiveNonblock).map_err(|(directory, error)| {
                unlocked = Some(directory);
                error
            })
        })
        .map_err(|error| match error {
            Errno::EWOULDBLOCK => Error::InUse,
            other => Error::Unavailable(other),
        })?;
        Ok(Self {
            directory,
            owner,
            identity: identity.clone(),
            passed: 0,
            next_number: 1,
            settled: false,
        })
    }

    /// Replaces the stored content. The stored passed time and next number are the
    /// highest ones loaded or given to any accepted save so far, even if that
    /// save failed. `ever_paired` is stored as given: after a pairing that failed, it
    /// can go back.
    pub(super) fn save(&mut self, mut content: Content) -> Result<(), Error> {
        content.kept.passed = content.kept.passed.max(self.passed);
        content.next_number = content.next_number.max(self.next_number);
        encode(&self.identity, &content)
            .and_then(|bytes| {
                self.passed = content.kept.passed;
                self.next_number = content.next_number;
                self.replace(&bytes).map_err(Cause::from)
            })
            .map_err(|cause| Error::Save {
                cause,
                durable: if self.settled {
                    Durable::Old
                } else {
                    Durable::Unknown
                },
            })
    }

    fn replace(&mut self, bytes: &[u8]) -> nix::Result<()> {
        self.remove_temporary()?;
        if let Err(error) = self.write_temporary(bytes) {
            let _ = self.remove_temporary(); // Else the next open or save does.
            return Err(error);
        }
        // From here the new content may be visible. A failed rename counts
        // too: not every filesystem promises that it then changed nothing.
        self.settled = false;
        let directory = &*self.directory;
        if let Err(error) = step(Step::Rename, || {
            renameat(directory, TEMPORARY, directory, FILE)
        }) {
            let _ = self.remove_temporary();
            return Err(error);
        }
        self.sync_directory()?;
        self.settled = true;
        Ok(())
    }

    fn write_temporary(&self, bytes: &[u8]) -> nix::Result<()> {
        #[cfg(test)]
        if fstatat(&*self.directory, FULL, AtFlags::AT_SYMLINK_NOFOLLOW).is_ok() {
            return Err(Errno::ENOSPC);
        }
        let mode = Mode::S_IRUSR | Mode::S_IWUSR;
        let file = step(Step::CreateTemporary, || {
            let flags = OFlag::O_WRONLY
                | OFlag::O_CREAT
                | OFlag::O_EXCL
                | OFlag::O_NOFOLLOW
                | OFlag::O_CLOEXEC;
            openat(&*self.directory, TEMPORARY, flags, mode)
        })?;
        // The umask may have removed bits that a load requires.
        step(Step::SetTemporaryMode, || fchmod(&file, mode))?;
        let mut rest = bytes;
        while !rest.is_empty() {
            let part = &rest[..transfer(rest.len())];
            let written = step(Step::WriteTemporary, || write(&file, part))?;
            if written == 0 {
                return Err(Errno::EIO);
            }
            rest = &rest[written..];
        }
        step(Step::SyncTemporary, || fsync(&file))
    }

    fn sync_directory(&self) -> nix::Result<()> {
        step(Step::SyncDirectory, || fsync(&*self.directory))
    }

    fn clear_temporary(&self) -> Result<(), Error> {
        self.remove_temporary().map_err(|error| match error {
            Errno::EEXIST => Error::UnsafeFile,
            other => Error::Unavailable(other),
        })
    }

    /// Removes a temporary file of ours. Anything else under that name stays,
    /// and is reported as `EEXIST`.
    fn remove_temporary(&self) -> nix::Result<()> {
        let stat = match step(Step::StatTemporary, || {
            fstatat(&*self.directory, TEMPORARY, AtFlags::AT_SYMLINK_NOFOLLOW)
        }) {
            Err(Errno::ENOENT) => return Ok(()),
            other => other?,
        };
        // A crash before the mode was set can leave fewer bits, never more.
        let mode = stat.st_mode & 0o600;
        if !is_private(&stat, SFlag::S_IFREG, mode, self.owner) {
            return Err(Errno::EEXIST);
        }
        step(Step::RemoveTemporary, || {
            unlinkat(&*self.directory, TEMPORARY, UnlinkatFlags::NoRemoveDir)
        })
    }
}

/// The owner that files created by this process get, read from an anonymous
/// one. That is the effective user, as nothing here sets a filesystem user.
fn effective_owner() -> nix::Result<u32> {
    let probe = step(Step::CreateOwnerProbe, || {
        memfd_create("cassist-owner", MFdFlags::MFD_CLOEXEC)
    })?;
    Ok(step(Step::StatOwnerProbe, || fstat(&probe))?.st_uid)
}

fn is_private(stat: &FileStat, kind: SFlag, mode: u32, owner: u32) -> bool {
    stat.st_mode & SFlag::S_IFMT.bits() == kind.bits()
        && stat.st_mode & 0o7777 == mode
        && stat.st_uid == owner
}

/// The stored file, if there is one, once it is known to be private and ours.
fn open_file(directory: &OwnedFd, owner: u32) -> Result<Option<OwnedFd>, Error> {
    let file = match step(Step::OpenFile, || {
        // Nonblocking, so that a FIFO is refused instead of waited for.
        let flags = OFlag::O_RDONLY
            | OFlag::O_NOFOLLOW
            | OFlag::O_NONBLOCK
            | OFlag::O_NOCTTY
            | OFlag::O_CLOEXEC;
        openat(directory, FILE, flags, Mode::empty())
    }) {
        Ok(file) => file,
        Err(Errno::ENOENT) => return Ok(None),
        // A symlink, a socket, or a mode that shuts out even the owner.
        Err(Errno::ELOOP | Errno::ENXIO | Errno::EACCES) => return Err(Error::UnsafeFile),
        Err(error) => return Err(Error::Unavailable(error)),
    };
    let stat = step(Step::StatFile, || fstat(&file)).map_err(Error::Unavailable)?;
    // No links would also mean that it was replaced since it was opened. That cannot happen
    // here: only the store replaces it, and it holds the lock of the folder while it reads.
    if !is_private(&stat, SFlag::S_IFREG, 0o600, owner) || stat.st_nlink != 1 {
        return Err(Error::UnsafeFile);
    }
    Ok(Some(file))
}

fn read_file(directory: &OwnedFd, owner: u32) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
    let Some(file) = open_file(directory, owner)? else {
        return Ok(None);
    };
    // One byte more than allowed shows a file that is too large.
    let mut bytes = Zeroizing::new(vec![0_u8; MAX_FILE + 1]);
    let mut length = 0;
    while length < bytes.len() {
        let end = length + transfer(bytes.len() - length);
        let count = step(Step::ReadFile, || read(&file, &mut bytes[length..end]))
            .map_err(Error::Unavailable)?;
        if count == 0 {
            break;
        }
        length += count;
    }
    if length > MAX_FILE {
        return Err(Error::TooLarge);
    }
    bytes.truncate(length);
    Ok(Some(bytes))
}

/// 32 bytes as exactly 64 lowercase hexadecimal digits.
struct Hex(Zeroizing<[u8; 32]>);

impl Hex {
    fn new(bytes: &[u8; 32]) -> Self {
        Self(Zeroizing::new(*bytes))
    }
}

impl Serialize for Hex {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut text = Zeroizing::new([0_u8; 64]);
        for (pair, byte) in text.as_chunks_mut::<2>().0.iter_mut().zip(self.0.iter()) {
            *pair = [
                DIGITS[usize::from(byte >> 4)],
                DIGITS[usize::from(byte & 15)],
            ];
        }
        serializer.serialize_str(std::str::from_utf8(text.as_slice()).expect("ASCII digits"))
    }
}

impl<'de> Deserialize<'de> for Hex {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Digits;

        impl Visitor<'_> for Digits {
            type Value = Hex;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("64 lowercase hexadecimal digits")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Hex, E> {
                // The message must not repeat the value.
                let invalid = || E::custom("invalid digest");
                let nibble = |digit: u8| match digit {
                    b'0'..=b'9' => Some(digit - b'0'),
                    b'a'..=b'f' => Some(digit - b'a' + 10),
                    _ => None,
                };
                if text.len() != 64 {
                    return Err(invalid());
                }
                let mut bytes = Zeroizing::new([0_u8; 32]);
                let pairs = text.as_bytes().as_chunks::<2>().0;
                for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
                    let high = nibble(*high).ok_or_else(invalid)?;
                    let low = nibble(*low).ok_or_else(invalid)?;
                    *byte = (high << 4) | low;
                }
                Ok(Hex(bytes))
            }
        }

        deserializer.deserialize_str(Digits)
    }
}

/// Read first and alone, so that a newer format is not reported as damage.
#[derive(Deserialize)]
struct Header {
    version: u64,
}

/// `encode` writes these fields by hand, in this order.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    #[serde(rename = "version")]
    _version: IgnoredAny,
    /// Checked by encoding the content again.
    #[serde(rename = "checksum")]
    _checksum: IgnoredAny,
    #[serde(borrow)]
    body: Body<'a>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Body<'a> {
    origin: &'a str,
    pin: Hex,
    /// Seconds. See `life.rs`.
    passed: u64,
    clock: Option<u64>,
    was_off: Option<WasOffEntry>,
    next_number: u32,
    ever_paired: bool,
    #[serde(borrow)]
    records: Vec<Entry<'a>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WasOffEntry {
    since: u64,
    found: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry<'a> {
    number: u32,
    /// JSON escapes a quote or backslash in it, so it cannot always be borrowed.
    #[serde(borrow)]
    name: Cow<'a, str>,
    controller_id: &'a str,
    grant_id: &'a str,
    token_digest: Hex,
    right: Permission,
    #[serde(borrow)]
    outputs: OutputsEntry<'a>,
    /// Only a browser has it. The field is always there.
    browser_at: Option<&'a str>,
    claims: Option<Claim>,
    #[serde(borrow)]
    code_from: Cow<'a, str>,
    used: bool,
    moved_at: Option<u64>,
    last_use: u64,
    paired_at: u64,
    last_used_at: Option<u64>,
}

/// `"all"`, or the ids.
#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum OutputsEntry<'a> {
    #[serde(borrow)]
    Word(&'a str),
    #[serde(borrow)]
    Ids(Vec<&'a str>),
}

const ALL: &str = "all";

impl<'a> From<&'a Outputs> for OutputsEntry<'a> {
    fn from(outputs: &'a Outputs) -> Self {
        match outputs {
            Outputs::All => Self::Word(ALL),
            Outputs::Only(ids) => Self::Ids(ids.iter().map(String::as_str).collect()),
        }
    }
}

impl TryFrom<&OutputsEntry<'_>> for Outputs {
    type Error = InvalidScope;

    fn try_from(entry: &OutputsEntry<'_>) -> Result<Self, InvalidScope> {
        match entry {
            OutputsEntry::Word(ALL) => Ok(Self::All),
            OutputsEntry::Word(_) => Err(InvalidScope),
            OutputsEntry::Ids(ids) => Ok(Self::Only(ids.iter().map(|&id| id.to_owned()).collect())),
        }
    }
}

fn valid_outputs(outputs: &Outputs) -> bool {
    let Outputs::Only(ids) = outputs else {
        return true;
    };
    let plain = |id: &String| {
        (1..=MAX_OUTPUT_ID).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_alphanumeric())
    };
    (1..=MAX_OUTPUTS).contains(&ids.len())
        && ids.iter().all(plain)
        && ids
            .iter()
            .enumerate()
            .all(|(index, id)| !ids[..index].contains(id))
}

fn checksum(body: &[u8]) -> Hash {
    Sha256::new()
        .chain_update(b"cassist paired controllers\0")
        .chain_update(VERSION.to_be_bytes())
        .chain_update(body)
        .finalize()
        .into()
}

/// Printable ASCII that JSON does not escape, so it has one spelling.
fn valid_origin(origin: &str) -> bool {
    (1..=MAX_ORIGIN).contains(&origin.len())
        && origin
            .bytes()
            .all(|c| c.is_ascii_graphic() && c != b'"' && c != b'\\')
}

fn valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME && !name.chars().any(is_unsafe_in_name)
}

fn is_time(time: u64) -> bool {
    time <= MAX_WIRE_INTEGER
}

/// No two may share anything, and none can have been used later than now.
fn valid_records(records: &[Record], next_number: u32, passed: u64) -> bool {
    records.iter().enumerate().all(|(index, record)| {
        ControllerId::parse(&record.controller_id).is_ok()
            && GrantId::parse(&record.grant_id).is_ok()
            && record.last_use <= passed
            && is_time(record.paired_at)
            && record.last_used_at.is_none_or(is_time)
            && (1..next_number).contains(&record.number)
            && valid_name(&record.name)
            && valid_outputs(&record.outputs)
            && record.moved_at.is_none_or(is_time)
            && match &record.made_for.kind {
                Kind::Client => true,
                Kind::Browser { at } => valid_origin(at) && at.starts_with("https://"),
            }
            && records[..index].iter().all(|earlier| {
                earlier.number != record.number
                    && earlier.controller_id != record.controller_id
                    && earlier.grant_id != record.grant_id
                    // One token must not name two controllers.
                    && !bool::from(earlier.token_digest.ct_eq(&record.token_digest))
            })
    })
}

fn valid_time(content: &Content) -> bool {
    is_time(content.kept.passed)
        && content.kept.clock.is_none_or(is_time)
        && content
            .was_off
            .is_none_or(|off| is_time(off.since) && off.found <= content.kept.passed)
}

impl<'a> From<&'a Record> for Entry<'a> {
    fn from(record: &'a Record) -> Self {
        Self {
            number: record.number,
            name: Cow::Borrowed(&record.name),
            controller_id: &record.controller_id,
            grant_id: &record.grant_id,
            token_digest: Hex::new(&record.token_digest),
            right: record.right,
            outputs: (&record.outputs).into(),
            browser_at: match &record.made_for.kind {
                Kind::Client => None,
                Kind::Browser { at } => Some(at),
            },
            claims: record.claims,
            code_from: match record.made_for.code_from {
                CodeFrom::Engine => ENGINE.into(),
                CodeFrom::HomeAssistant => HOME_ASSISTANT.into(),
                CodeFrom::Client(id) => id.wire().into(),
            },
            used: record.used,
            moved_at: record.moved_at,
            last_use: record.last_use,
            paired_at: record.paired_at,
            last_used_at: record.last_used_at,
        }
    }
}

impl TryFrom<&Entry<'_>> for Record {
    type Error = InvalidScope;

    fn try_from(entry: &Entry<'_>) -> Result<Self, InvalidScope> {
        Ok(Self {
            number: entry.number,
            name: entry.name.clone().into_owned(),
            controller_id: entry.controller_id.to_owned(),
            grant_id: entry.grant_id.to_owned(),
            token_digest: *entry.token_digest.0,
            right: entry.right,
            made_for: MadeFor {
                kind: entry
                    .browser_at
                    .map_or(Kind::Client, |at| Kind::Browser { at: at.to_owned() }),
                code_from: code_from(&entry.code_from)?,
            },
            claims: entry.claims,
            outputs: (&entry.outputs).try_into()?,
            moved_at: entry.moved_at,
            used: entry.used,
            last_use: entry.last_use,
            paired_at: entry.paired_at,
            last_used_at: entry.last_used_at,
        })
    }
}

fn encode(identity: &Identity, content: &Content) -> Result<Zeroizing<Vec<u8>>, Cause> {
    if content.records.len() > MAX_RECORDS {
        return Err(Cause::TooLarge);
    }
    if !valid_origin(&identity.origin)
        || content.next_number == 0
        || !(content.ever_paired || content.records.is_empty())
        || (content.ever_paired && content.next_number == 1)
        || !valid_time(content)
        || !valid_records(&content.records, content.next_number, content.kept.passed)
    {
        return Err(Cause::Invalid);
    }
    let body = Body {
        origin: &identity.origin,
        pin: Hex::new(&identity.pin),
        passed: content.kept.passed,
        clock: content.kept.clock,
        was_off: content.was_off.map(|off| WasOffEntry {
            since: off.since,
            found: off.found,
        }),
        next_number: content.next_number,
        ever_paired: content.ever_paired,
        records: content.records.iter().map(Entry::from).collect(),
    };
    let mut content = Zeroizing::new(Vec::with_capacity(ENCODED_CAPACITY));
    serde_json::to_writer(&mut *content, &body).map_err(|_| Cause::Invalid)?;
    Ok(seal(&content))
}

fn seal(body: &[u8]) -> Zeroizing<Vec<u8>> {
    let checksum = serde_json::to_string(&Hex::new(&checksum(body))).expect("plain string");
    let start = format!("{{\"version\":{VERSION},\"checksum\":{checksum},\"body\":");
    let mut bytes = Zeroizing::new(Vec::with_capacity(start.len() + body.len() + 2));
    bytes.extend_from_slice(start.as_bytes());
    bytes.extend_from_slice(body);
    bytes.extend_from_slice(b"}\n");
    bytes
}

/// The same content, where each record has this list.
#[cfg(test)]
pub(super) fn with_outputs(bytes: &[u8], ids: &[&str]) -> Vec<u8> {
    let Envelope { mut body, .. }: Envelope<'_> = serde_json::from_slice(bytes).unwrap();
    for entry in &mut body.records {
        entry.outputs = OutputsEntry::Ids(ids.to_vec());
    }
    seal(&serde_json::to_vec(&body).unwrap()).to_vec()
}

/// The origin in it, unchecked.
pub(super) fn origin(bytes: &[u8]) -> Option<String> {
    let Envelope { body, .. }: Envelope<'_> = serde_json::from_slice(bytes).ok()?;
    Some(body.origin.to_owned())
}

/// Only the grant of each record, unchecked.
pub(super) fn grants(bytes: &[u8]) -> Option<Vec<String>> {
    let Envelope { body, .. }: Envelope<'_> = serde_json::from_slice(bytes).ok()?;
    let grant = |entry: &Entry<'_>| entry.grant_id.to_owned();
    Some(body.records.iter().map(grant).collect())
}

pub(super) fn decode(bytes: &[u8], identity: &Identity) -> Result<Loaded, Error> {
    let header: Header = serde_json::from_slice(bytes).map_err(|_| Error::Damaged)?;
    match header.version {
        VERSION => {}
        0 => return Err(Error::Damaged),
        1..VERSION => return Err(Error::OldVersion),
        _ => return Err(Error::UnsupportedVersion),
    }
    let Envelope { body, .. }: Envelope<'_> =
        serde_json::from_slice(bytes).map_err(|_| Error::Damaged)?;
    let found = Identity {
        origin: body.origin.to_owned(),
        pin: *body.pin.0,
    };
    let loaded = Loaded {
        content: Content {
            records: body
                .records
                .iter()
                .map(Record::try_from)
                .collect::<Result<_, InvalidScope>>()
                .map_err(|InvalidScope| Error::Damaged)?,
            kept: Kept {
                passed: body.passed,
                clock: body.clock,
            },
            was_off: body.was_off.map(|off| WasOff {
                since: off.since,
                found: off.found,
            }),
            next_number: body.next_number,
            ever_paired: body.ever_paired,
        },
        moved: found.origin != identity.origin,
    };
    // Content has exactly one encoding. Comparing with it checks the values,
    // the checksum, and every byte that a JSON parser would let pass.
    let expected = encode(&found, &loaded.content).map_err(|cause| match cause {
        Cause::TooLarge => Error::TooLarge,
        _ => Error::Damaged,
    })?;
    if expected.as_slice() != bytes {
        return Err(Error::Damaged);
    }
    // Clients pin the key, so it alone says whose records these are. The origin
    // is only where they find it. Whether to follow that is for them to decide.
    if found.pin != identity.pin {
        return Err(Error::OtherIdentity);
    }
    Ok(loaded)
}
