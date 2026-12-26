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
//! was restored. Such a copy can bring back a revoked controller until its
//! stored expiry, and for as long as it is used. Stop the player before restoring
//! one. If the directory is replaced while the store is open, saves go to the old directory, not to the
//! one that the path names now. `Store::is_directory` lets the caller check.
//!
//! Every call blocks on the filesystem. Keep them off render and async threads.
//! The caller creates the directory, and makes its own entry durable.

use super::{
    is_unsafe_in_name, Claim, CodeFrom, ControllerId, GrantId, Hash, InvalidScope, Kind, MadeFor,
    Permission, MAX_NAME, MAX_WIRE_INTEGER,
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
/// Versions 1 and 2 were never published. They are refused like any other version, and
/// not converted: the owner pairs again.
const VERSION: u64 = 3;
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

#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq, Eq))]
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
    /// Whether it was ever used. Without that, a pairing may be the left-over of an
    /// answer that never arrived.
    pub(super) used: bool,
    /// Unix seconds, by the wall clock at that moment.
    pub(super) paired_at: u64,
    /// Unix seconds. A use moves it, a load never does.
    pub(super) expires_at: u64,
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

#[derive(Debug)]
#[cfg_attr(test, derive(PartialEq, Eq))]
pub(super) struct Loaded {
    /// May include expired records: this module does not read a clock.
    pub(super) records: Vec<Record>,
    pub(super) wall_high_water: u64,
    /// The number for the next controller, from 1.
    pub(super) next_number: u32,
    /// Whether a client was ever paired here. Unlike the number, a pairing that could
    /// not be saved does not count.
    pub(super) ever_paired: bool,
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
    /// A record or the wall time is not one this format can hold.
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
    UnsupportedVersion,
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
    wall_high_water: u64,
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
                records: Vec::new(),
                wall_high_water: 0,
                next_number: 1,
                ever_paired: false,
                moved: false,
            },
        };
        store.wall_high_water = loaded.wall_high_water;
        store.next_number = loaded.next_number;
        store.clear_temporary()?;
        // An earlier process may have renamed the file and then stopped before
        // its directory sync. This does not settle the store: if that sync was
        // tried and failed, the system may report the failure only that once.
        store.sync_directory().map_err(Error::Unavailable)?;
        Ok((store, loaded))
    }

    /// Discards every record and the wall time, starts the numbers again, and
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
        store.save(&[], 0, 1, false)?;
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
            wall_high_water: 0,
            next_number: 1,
            settled: false,
        })
    }

    /// Replaces the stored content. The stored wall time and next number are the
    /// highest ones loaded or given to any accepted save so far, even if that
    /// save failed. `ever_paired` is stored as given: after a pairing that failed, it
    /// can go back.
    pub(super) fn save(
        &mut self,
        records: &[Record],
        wall_high_water: u64,
        next_number: u32,
        ever_paired: bool,
    ) -> Result<(), Error> {
        let wall_high_water = wall_high_water.max(self.wall_high_water);
        let next_number = next_number.max(self.next_number);
        encode(
            &self.identity,
            records,
            wall_high_water,
            next_number,
            ever_paired,
        )
        .and_then(|bytes| {
            self.wall_high_water = wall_high_water;
            self.next_number = next_number;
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
    wall_high_water: u64,
    next_number: u32,
    ever_paired: bool,
    #[serde(borrow)]
    records: Vec<Entry<'a>>,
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
    /// Which outputs it may use. Only `all` until there is a choice.
    outputs: Outputs,
    /// Only a browser has it. The field is always there.
    browser_at: Option<&'a str>,
    claims: Option<Claim>,
    #[serde(borrow)]
    code_from: Cow<'a, str>,
    used: bool,
    /// When a browser moved to its present address. This version cannot move one, so it
    /// writes null, and takes anything else for damage.
    moved_at: (),
    paired_at: u64,
    expires_at: u64,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outputs {
    All,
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

fn valid_records(records: &[Record], next_number: u32) -> bool {
    records.iter().enumerate().all(|(index, record)| {
        ControllerId::parse(&record.controller_id).is_ok()
            && GrantId::parse(&record.grant_id).is_ok()
            && (1..=MAX_WIRE_INTEGER).contains(&record.expires_at)
            && (1..record.expires_at).contains(&record.paired_at)
            && (1..next_number).contains(&record.number)
            && valid_name(&record.name)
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

fn encode(
    identity: &Identity,
    records: &[Record],
    wall_high_water: u64,
    next_number: u32,
    ever_paired: bool,
) -> Result<Zeroizing<Vec<u8>>, Cause> {
    if records.len() > MAX_RECORDS {
        return Err(Cause::TooLarge);
    }
    if !valid_origin(&identity.origin)
        || next_number == 0
        || !(ever_paired || records.is_empty())
        || (ever_paired && next_number == 1)
        || !valid_records(records, next_number)
        || wall_high_water > MAX_WIRE_INTEGER
    {
        return Err(Cause::Invalid);
    }
    let body = Body {
        origin: &identity.origin,
        pin: Hex::new(&identity.pin),
        wall_high_water,
        next_number,
        ever_paired,
        records: records
            .iter()
            .map(|record| Entry {
                number: record.number,
                name: Cow::Borrowed(&record.name),
                controller_id: &record.controller_id,
                grant_id: &record.grant_id,
                token_digest: Hex::new(&record.token_digest),
                right: record.right,
                outputs: Outputs::All,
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
                moved_at: (),
                paired_at: record.paired_at,
                expires_at: record.expires_at,
            })
            .collect(),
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
    if header.version != VERSION {
        return Err(Error::UnsupportedVersion);
    }
    let Envelope { body, .. }: Envelope<'_> =
        serde_json::from_slice(bytes).map_err(|_| Error::Damaged)?;
    let found = Identity {
        origin: body.origin.to_owned(),
        pin: *body.pin.0,
    };
    let loaded = Loaded {
        records: body
            .records
            .iter()
            .map(|entry| {
                Ok(Record {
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
                    used: entry.used,
                    paired_at: entry.paired_at,
                    expires_at: entry.expires_at,
                })
            })
            .collect::<Result<_, InvalidScope>>()
            .map_err(|InvalidScope| Error::Damaged)?,
        wall_high_water: body.wall_high_water,
        next_number: body.next_number,
        ever_paired: body.ever_paired,
        moved: found.origin != identity.origin,
    };
    // Content has exactly one encoding. Comparing with it checks the values,
    // the checksum, and every byte that a JSON parser would let pass.
    let expected = encode(
        &found,
        &loaded.records,
        loaded.wall_high_water,
        loaded.next_number,
        loaded.ever_paired,
    )
    .map_err(|cause| match cause {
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
