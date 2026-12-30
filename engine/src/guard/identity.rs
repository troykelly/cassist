// SPDX-License-Identifier: Apache-2.0
//! The player's own TLS key and certificate, in its private state directory.
//!
//! `identity/` holds both. `pairings/` belongs to the pairing store alone.
//! Paired devices pin the key, so it is made once, and never again while there
//! is any sign of an earlier one. The certificate can be made again from it.
//!
//! Every call blocks on the disk, without a limit. Keep them off async threads
//! and away from everything that playback waits for.
//!
//! What this process holds of the key is wiped after use, with one exception:
//! ring's own copies, here and in the TLS server, cannot be wiped.
#![allow(dead_code, reason = "only Debug reads the errno in an error")]

use super::{addresses::Wanted, backup::stopped::Stopped, server::thread_builder, volume};
use crate::lan_service::networks::{self, Networks};
use nix::{
    errno::Errno,
    fcntl::{fcntl, open, openat, renameat, AtFlags, FcntlArg, FdFlag, Flock, FlockArg, OFlag},
    sys::{
        stat::{self, fchmod, fstat, fstatat, mkdirat, FileStat, Mode, SFlag},
        statfs::{
            fstatfs, BTRFS_SUPER_MAGIC, EXT4_SUPER_MAGIC, F2FS_SUPER_MAGIC, OVERLAYFS_SUPER_MAGIC,
            TMPFS_MAGIC, XFS_SUPER_MAGIC,
        },
    },
    unistd::{fsync, mkdir, read, unlinkat, write, UnlinkatFlags},
};
use rcgen::{
    CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyUsagePurpose,
    PublicKeyData, SerialNumber, SignatureAlgorithm, SigningKey,
};
use ring::{
    rand::SystemRandom,
    signature::{
        EcdsaKeyPair, KeyPair, UnparsedPublicKey, ECDSA_P256_SHA256_ASN1,
        ECDSA_P256_SHA256_ASN1_SIGNING,
    },
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    ffi::OsString,
    fmt,
    fs::{File, Permissions, TryLockError},
    net::{IpAddr, SocketAddr},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{
            ffi::OsStringExt,
            fs::{MetadataExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};
use x509_parser::{extensions::GeneralName, parse_x509_certificate, time::ASN1Time};
use zeroize::Zeroizing;

pub(crate) mod restore;
#[cfg(test)]
mod tests;

/// PKCS#8 with the public key, which shows damage to either half.
const KEY: &str = "key.der";
const CERTIFICATE: &str = "certificate.der";
/// The one before. If the clock was wrong when it was replaced, it can be the right one.
const EARLIER: &str = "certificate.old";
/// The certificates of all other addresses, one after the other.
const ADDRESSES: &str = "addresses.der";
/// When the last backup was made. Only a help for the owner.
const BACKED_UP: &str = "backup.time";
/// Not `TEMPORARY`: the service can renew its certificate at the same moment.
const NEW_BACKED_UP: &str = "backup.tmp";
/// Of the player. Here because this folder outlasts a restart of the computer.
const VOLUME: &str = "volume";
/// For the same reason as `NEW_BACKED_UP`.
const NEW_VOLUME: &str = "volume.tmp";
/// One name is enough: the lock on the directory admits a single writer.
const TEMPORARY: &str = "new.tmp";
/// What the LAN service accepts, and far more than either file needs.
const MAX_FILE: usize = 8 * 1024;
/// The networks that the owner added.
const NETWORKS: &str = "networks.json";
/// Each certificate has about 500 bytes.
const MAX_ADDRESSES: usize = 64 * 1024;
/// Some providers give a home other addresses every day.
const MAX_STORED: usize = 100;

const DAY: i64 = 24 * 60 * 60;
/// A clock before this was never set.
const EARLIEST_CLOCK: i64 = crate::BUILT as i64;
/// The end of a certificate that was made with such a clock. It begins when the program
/// was built, and is made again once the clock is right.
const PROVISIONAL: i64 = EARLIEST_CLOCK + LIFETIME;
/// Home Assistant stops for good if a certificate is not valid by its own clock, so
/// allow for one that is behind, and for ours being ahead.
const BACKDATED: i64 = 7 * DAY;
const LIFETIME: i64 = 800 * DAY;
/// Macs refuse a certificate that is valid for longer, in some browsers for good.
const LONGEST: i64 = 825 * DAY;
/// For the same reason as `BACKDATED`. Checked at a start, and while the service runs.
const RENEW_BEFORE: i64 = 200 * DAY;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    /// It is never created here: a disk that is not mounted would then lead to
    /// a new key.
    StateMissing,
    UnsafeDirectory,
    /// Its mode does not keep this user out, for example because the player runs
    /// as root or the disk has no modes.
    NotClosed,
    /// Another program of this user is inside, for example a terminal. The way in
    /// through `/proc` stays open to a helper then.
    Entered,
    /// Another player uses this state. The only error that may go away.
    InUse,
    UnsafeFile,
    /// There was a key, as pairings or a certificate exist. Never replaced.
    KeyMissing,
    /// Never replaced, even without pairings.
    KeyDamaged,
    /// Nothing was made. Correct the clock.
    Clock,
    NoSpace,
    Unavailable(Errno),
    /// This program could not be looked at, so nobody knows whether it is inside.
    Unseen(Program, Errno),
    /// There was not enough time to look at all programs. No program is to blame.
    LookTooSlow,
    /// The cryptography failed, for example without random numbers.
    Failed,
    /// `player restore` was stopped before its end. Nothing is made until it is run
    /// again.
    RestoreUnfinished,
    /// There is a key already, which a restore never replaces.
    KeyExists,
    /// Only the key was asked for, but there are pairings, which would stay.
    PairingsPresent,
    /// An unfinished restore of another file, or with the other choice.
    OtherRestore,
    /// Not a folder of a player. A restore would shut its owner out.
    NotEmpty,
    /// The pairings cannot be used, for this reason.
    Pairings(&'static str),
}

impl Error {
    pub(crate) fn category(self) -> &'static str {
        match self {
            Self::StateMissing => "state_directory_missing",
            Self::UnsafeDirectory => "identity_unsafe_directory",
            Self::NotClosed => "state_directory_not_closed",
            Self::Entered => "state_directory_entered",
            Self::Unseen(..) => "state_directory_unclear",
            Self::LookTooSlow => "state_directory_check_slow",
            Self::InUse => "identity_in_use",
            Self::UnsafeFile => "identity_unsafe_file",
            Self::KeyMissing => "identity_key_missing",
            Self::KeyDamaged => "identity_key_damaged",
            Self::Clock => "identity_clock_wrong",
            Self::NoSpace => "identity_no_space",
            Self::Unavailable(_) => "identity_unavailable",
            Self::Failed => "identity_failed",
            Self::RestoreUnfinished => "restore_unfinished",
            Self::KeyExists => "restore_key_exists",
            Self::PairingsPresent => "restore_pairings_present",
            Self::OtherRestore => "restore_other_begun",
            Self::NotEmpty => "restore_folder_not_empty",
            Self::Pairings(category) => category,
        }
    }
}

/// The name of another program, for the owner. It chose that itself, so only plain
/// characters stay.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Program([u8; 15]);

impl Program {
    const NONE: Self = Self([b' '; 15]);

    fn of(process: &Path) -> Self {
        let name = std::fs::read(process.join("comm")).unwrap_or_default();
        let Self(mut plain) = Self::NONE;
        for (place, byte) in plain.iter_mut().zip(name.trim_ascii()) {
            let keeps = byte.is_ascii_alphanumeric() || b"-_.".contains(byte);
            *place = if keeps { *byte } else { b'?' };
        }
        Self(plain)
    }
}

impl std::fmt::Display for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = std::str::from_utf8(&self.0).unwrap_or_default().trim_end();
        f.write_str(if name.is_empty() { "unknown" } else { name })
    }
}

impl std::fmt::Debug for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self}")
    }
}

impl From<Errno> for Error {
    fn from(error: Errno) -> Self {
        match error {
            Errno::ENOSPC | Errno::EDQUOT => Self::NoSpace,
            other => Self::Unavailable(other),
        }
    }
}

/// The system calls that tests can fail or stop at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    MakeFolder,
    SetFolderMode,
    /// Of the state directory itself, by a restore.
    SetStateMode,
    SyncState,
    OpenFile,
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

/// The key and a certificate for it that is valid now.
pub(crate) struct Identity {
    pub(crate) leaf: CertificateDer<'static>,
    key: Zeroizing<Vec<u8>>,
    /// The key is new, as nothing here showed an earlier one. Tell the owner: a
    /// disk that is not mounted can leave an empty directory in its place. Also
    /// set if the key is there without a certificate or any pairing: the start
    /// that made it may have failed before it could tell.
    pub(crate) created: bool,
    /// The certificate should have been renewed, but that failed. It is still
    /// valid, and the next start tries again.
    pub(crate) not_renewed: Option<Error>,
}

impl Identity {
    /// Give `LocalService` a `clone_key` of this: it wipes what it takes.
    pub(crate) fn key(&self) -> Zeroizing<PrivateKeyDer<'static>> {
        Zeroizing::new(PrivatePkcs8KeyDer::from(self.key.to_vec()).into())
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Identity([REDACTED])")
    }
}

/// What becomes of the state directory once its folders are open.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// Nobody gets to the key by its path any more, not even this user, who is
    /// also the user of the helper programs. Their filter keeps them from
    /// changing that. It stays so when the player ends.
    Closed,
    /// So that tests can look inside.
    #[cfg(test)]
    Open,
}

const OPEN: u32 = 0o700;
/// Without a way through it. It can still be opened, to lock it.
const CLOSED: u32 = 0o400;

/// The open state directory. Keep it until the player ends: everything is
/// reached through it, and it keeps other players away from the key.
pub(crate) struct Folder {
    /// Locked, together with every lifeline: exclusively while it is opened, and
    /// shared from then on. Closing it does not unlock those, which `Flock` would
    /// do. Never turned back into an exclusive lock: a failed try can lose it.
    state: File,
    path: PathBuf,
    /// Also locked, because an older player locks only this one.
    identity: Flock<OwnedFd>,
    pairings: OwnedFd,
    owner: u32,
    /// All writers share one temporary file, also threads that nobody waits for any more.
    writing: Mutex<()>,
    /// When the directory was closed. Any later change of its mode shows here.
    closed_at: Option<(i64, i64)>,
}

/// A folder that may not be durable yet, and may have somebody inside. It gives
/// out neither the key nor the pairings before `settle`, only the volume.
#[must_use]
pub(crate) struct Unsettled(Folder);

impl Unsettled {
    /// See `Folder::lifeline`. The lock is there already.
    pub(crate) fn lifeline(&self) -> Result<OwnedFd, Error> {
        self.0.lifeline()
    }

    /// See `Folder::volume`. The only content that may be read before `settle`: it is no secret,
    /// and decides about nothing else.
    pub(crate) fn volume(&self) -> Result<Option<u8>, Error> {
        self.0.volume()
    }

    /// Makes sure that the folder is durable and closed, and that nobody else is
    /// inside. Removes what a crash left. Can wait for the disk.
    pub(crate) fn settle(self) -> Result<Folder, Error> {
        self.0.settle()
    }
}

impl Folder {
    /// `state` must exist, be private (0700, or 0400 as an earlier player left
    /// it), belong to `owner`, who is the user of this process, and not be a
    /// symlink.
    ///
    /// It is open for a moment here, so no helper program of this user's player
    /// may run. `begin` is asked last, right before that: `false` means that it
    /// is too late, and leaves everything as it is. Nothing here waits for a
    /// disk to write. Call `settle` before anything else.
    pub(crate) fn open(
        state: &Path,
        owner: u32,
        access: Access,
        begin: impl FnOnce() -> bool,
    ) -> Result<Unsettled, Error> {
        // Without a slash at the end, which would follow a symlink.
        let path: PathBuf = state.components().collect();
        let state = open(&path, FOLDER, Mode::empty()).map_err(|error| match error {
            Errno::ENOENT => Error::StateMissing,
            other => folder_error(other),
        })?;
        let state = File::from(state);
        state.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => Error::InUse,
            TryLockError::Error(error) => errno(&error).into(),
        })?;
        let stat = fstat(&state)?;
        let is = |mode| is_private(&stat, SFlag::S_IFDIR, mode, owner);
        if is(restore::RESTORING) {
            return Err(Error::RestoreUnfinished);
        }
        if !is(CLOSED) && !is(OPEN) {
            return Err(Error::UnsafeDirectory);
        }
        // A closed folder cannot be copied, but its empty shell can. A backup of
        // that must not look like a new player, or every device would have to be
        // paired again. Its names can be read before it is opened.
        if is(CLOSED) && !has_identity(&state)? {
            return Err(Error::KeyMissing);
        }
        if access == Access::Closed && !keeps_modes(&state)? {
            return Err(Error::NotClosed);
        }
        if !begin() {
            return Err(Error::InUse);
        }
        let was_closed = is(CLOSED);
        fchmod(&state, Mode::from_bits_truncate(OPEN))?;
        let folders = open_all(&state, owner);
        let mut closed_at = None;
        // Also after an error, unless nothing is in it yet: a closed folder
        // without a key would be taken for an empty copy.
        let has_key = || has_identity(&state) != Ok(false);
        if access == Access::Closed && (folders.is_ok() || was_closed || has_key()) {
            close(&state)?;
            closed_at = Some(changed_at(&state)?);
            // Linux does this in one step, so nobody else gets the lock. If that
            // is ever not so, this fails, or `settle` sees the change.
            state.try_lock_shared().map_err(|_| Error::InUse)?;
        }
        let (identity, pairings) = folders?;
        Ok(Unsettled(Self {
            state,
            path,
            identity,
            pairings,
            owner,
            writing: Mutex::default(),
            closed_at,
        }))
    }

    fn settle(self) -> Result<Self, Error> {
        self.settle_after(|folder| folder.is_entered(START_LOOK))
    }

    /// `look` is whether somebody else is inside.
    fn settle_after(self, look: impl FnOnce(&Self) -> Result<bool, Error>) -> Result<Self, Error> {
        // Also if nothing was made: an earlier player may have stopped before this.
        step(Step::SyncState, || fsync(&self.state))?;
        if self.closed_at.is_some() {
            let stays_closed = || Ok::<_, Error>(self.is_closed()? && self.is_untouched());
            if !stays_closed()? {
                return Err(Error::NotClosed);
            }
            // Only now, as nobody else gets in from here on.
            if look(&self)? {
                return Err(Error::Entered);
            }
            // Unless somebody opened it during the look, and came in behind it.
            if !stays_closed()? {
                return Err(Error::NotClosed);
            }
        }
        // Left by a crash. Nothing ever used it.
        self.remove_temporary()?;
        Ok(self)
    }

    /// Tries to get in by the path, as a helper program would. Any other answer
    /// than the expected one is no proof.
    fn is_closed(&self) -> Result<bool, Error> {
        let refused = |name| {
            let inside = open(&self.path.join(name), FOLDER, Mode::empty());
            matches!(inside, Err(Errno::EACCES))
        };
        Ok(self.has_closed_mode()? && refused("identity") && refused("pairings"))
    }

    fn has_closed_mode(&self) -> Result<bool, Error> {
        let stat = fstat(&self.state)?;
        Ok(is_private(&stat, SFlag::S_IFDIR, CLOSED, self.owner))
    }

    /// Whether nobody opened the directory since, not even for a moment. Does not
    /// wait for a disk. Older kernels count this time in steps of up to 10 ms: whoever
    /// opens and closes it within the step in which it was closed is not noticed.
    pub(crate) fn is_untouched(&self) -> bool {
        let same = changed_at(&self.state).is_ok_and(|time| Some(time) == self.closed_at);
        same && self.has_closed_mode() == Ok(true)
    }

    /// Whether another process has its own way in, which `/proc` would show to a
    /// helper. One that this user may not look at is no way for a helper either:
    /// both have the same rights. Any other failure is no proof. Can hang if a
    /// program uses a dead network drive.
    pub(crate) fn is_entered(&self, limit: Duration) -> Result<bool, Error> {
        // If something else is mounted there, it has another way in.
        let mount = mount_of(&self.state)?;
        if mount_of(&*self.identity)? != mount || mount_of(&self.pairings)? != mount {
            return Err(Error::UnsafeDirectory);
        }
        // By their numbers, because another mount shows other paths.
        let mut inside = HashSet::new();
        for folder in [&*self.identity, &self.pairings] {
            let stat = fstat(folder)?;
            inside.insert((stat.st_dev, stat.st_ino));
            let entries = std::fs::read_dir(format!("/proc/self/fd/{}", folder.as_raw_fd()));
            for entry in entries.map_err(|error| errno(&error))? {
                let entry = entry.map_err(|error| errno(&error))?;
                let any = OFlag::O_PATH | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
                let name = entry.file_name();
                let file = match openat(folder, name.as_os_str(), any, Mode::empty()) {
                    Ok(file) => File::from(file),
                    // A temporary file that is gone by now.
                    Err(Errno::ENOENT) => continue,
                    Err(error) => return Err(error.into()),
                };
                if mount_of(&file)? != mount {
                    return Err(Error::UnsafeDirectory);
                }
                if let Ok(stat) = file.metadata() {
                    // No player makes one. Somebody deeper inside would not be
                    // noticed below.
                    if stat.is_dir() {
                        return Err(Error::UnsafeDirectory);
                    }
                    inside.insert((stat.dev(), stat.ino()));
                }
            }
        }
        someone_stays_in(&inside, limit)
    }

    /// The directory of the pairings, as the next start will find it.
    pub(crate) fn find_pairings(&self) -> Result<OwnedFd, Error> {
        let found = open(&self.path, FOLDER, Mode::empty())?;
        let (held, found) = (fstat(&self.state)?, fstat(&found)?);
        let same = (held.st_dev, held.st_ino) == (found.st_dev, found.st_ino);
        if same && self.is_closed()? {
            // Nobody could have replaced what is inside.
            return self.pairings();
        }
        let path = self.path.join("pairings");
        open(&path, FOLDER, Mode::empty()).map_err(folder_error)
    }

    /// Reads the key and certificate, and makes what may be made. `now` is in
    /// Unix seconds. Another `address` gets another certificate. Unless `is_sure`, the clock
    /// may be wrong, and the present certificate stays whatever it says: paired devices look
    /// at the key alone, and the running service renews it once the clock is believed.
    pub(crate) fn load(&self, address: IpAddr, now: u64, is_sure: bool) -> Result<Identity, Error> {
        let now = i64::try_from(now).map_err(|_| Error::Clock)?;
        let stored = self.read(KEY)?;
        let made = stored.is_none();
        let key = match stored {
            Some(bytes) => {
                let key = Key::parse(bytes)?;
                // An earlier player may have stopped just before this.
                self.sync()?;
                // The key comes last, so the restore had only this left to do.
                if restore::is_marked(&self.pairings)? {
                    restore::unmark(&self.pairings, self.owner)?;
                }
                key
            }
            None => {
                if restore::is_marked(&self.pairings)? {
                    return Err(Error::RestoreUnfinished);
                }
                if self.has_pairings()?
                    || self.read(CERTIFICATE)?.is_some()
                    || self.was_backed_up()?
                {
                    return Err(Error::KeyMissing);
                }
                let key = Key::generate()?;
                self.replace(KEY, &key.der)?;
                key
            }
        };

        let certificate = self.read(CERTIFICATE)?;
        let created = made || (certificate.is_none() && !self.has_pairings()?);
        // While the clock is probably behind, the present one is used as it is.
        let current = certificate.as_ref().and_then(|der| {
            let (from, ends) = lifetime(der, &key, address)?;
            if ends < EARLIEST_CLOCK {
                return None; // It has surely ended, whatever the clock says.
            }
            if !is_sure {
                return Some((der.clone(), true));
            }
            let until = usable_until(der, &key, address, now.max(from))?;
            let is_enough = now < from
                || (until - now >= RENEW_BEFORE && until != PROVISIONAL && !is_too_long(der));
            Some((der.clone(), is_enough))
        });
        // The clock was behind when the present one was made, and is right again.
        let mut not_renewed = None;
        let current = current.or_else(|| {
            let present = certificate.as_ref().filter(|_| is_sure);
            let der = self.earlier(present, &key, address, now)?;
            // It is the right one, also if the disk cannot keep that now.
            not_renewed = self.replace(CERTIFICATE, &der).err();
            Some((der, true))
        });
        let leaf = match current {
            Some((der, true)) => der.to_vec(),
            current => {
                let renewed = self.certify_anew(certificate.as_ref(), &key, address, now);
                match (renewed, current) {
                    (Ok(der), _) => der,
                    (Err(error), Some((der, _))) => {
                        not_renewed = Some(error);
                        der.to_vec()
                    }
                    (Err(error), None) => return Err(error),
                }
            }
        };
        Ok(Identity {
            leaf: leaf.into(),
            key: key.der,
            created,
            not_renewed,
        })
    }

    /// Whether a running service has to get a new certificate, if the clock is right.
    /// `validity` is that of the one in use. One that begins later than now was made
    /// while the clock was ahead, and a very long one by an early player: Macs refuse it.
    pub(crate) fn is_due(validity: (i64, i64), now: u64) -> bool {
        let (from, until) = validity;
        i64::try_from(now).is_ok_and(|now| {
            now >= EARLIEST_CLOCK
                && (now < from
                    || until - now < RENEW_BEFORE
                    || until == PROVISIONAL
                    || until - from > LONGEST)
        })
    }

    /// Makes a certificate for the present time, whatever the old one says, or takes the one
    /// before it again if that fits: browsers know it already. Only if `is_due` says so and
    /// the clock is surely right.
    pub(crate) fn renew(&self, address: IpAddr, now: u64) -> Result<Vec<u8>, Error> {
        let now = i64::try_from(now).map_err(|_| Error::Clock)?;
        let key = Key::parse(self.read(KEY)?.ok_or(Error::KeyMissing)?)?;
        let present = self.read(CERTIFICATE)?;
        if let Some(der) = self.earlier(present.as_ref(), &key, address, now) {
            self.replace(CERTIFICATE, &der)?;
            return Ok(der.to_vec());
        }
        self.certify_anew(present.as_ref(), &key, address, now)
    }

    /// The address in the stored certificate, if the service can start with it.
    pub(crate) fn certified_address(&self) -> Option<IpAddr> {
        let der = self.read(CERTIFICATE).ok()??;
        let (_, certificate) = parse_x509_certificate(&der).ok()?;
        let names = certificate.subject_alternative_name().ok()??;
        let address = names
            .value
            .general_names
            .iter()
            .find_map(|name| match name {
                GeneralName::IPAddress(bytes) => match bytes.len() {
                    4 => <[u8; 4]>::try_from(*bytes).ok().map(IpAddr::from),
                    _ => <[u8; 16]>::try_from(*bytes).ok().map(IpAddr::from),
                },
                _ => None,
            })?;
        super::private_address(SocketAddr::new(address, 8443)).ok()?;
        Some(address)
    }

    /// The address that new devices got before this start.
    ///
    /// Known limit: the store saves it only when it opens. If the address changed since, this
    /// is the older one, and a start goes back to it if this computer still has it. Both work.
    /// If it is gone, devices paired after the change are marked `address_changed` too, without
    /// need. Settle this before the owner's page or the announcements rely on either.
    pub(crate) fn earlier_origin(&self) -> Option<SocketAddr> {
        let stored = restore::read_pairings(&self.pairings, self.owner).ok()??;
        let origin = crate::lan::stored_origin(&stored)?;
        origin.strip_prefix("https://")?.parse().ok()
    }

    /// Empty if the owner never added one. `Failed` if the list is damaged: any other error
    /// may pass.
    pub(crate) fn networks(&self) -> Result<Networks, Error> {
        let stored = read_private(&self.identity, NETWORKS, self.owner, networks::MOST_BYTES)?;
        let stored = stored.map(|bytes| Networks::decode(&bytes));
        stored
            .unwrap_or_else(|| Ok(Networks::default()))
            .map_err(|_| Error::Failed)
    }

    pub(crate) fn save_networks(&self, networks: &Networks) -> Result<(), Error> {
        let bytes = networks.encode().map_err(|_| Error::Failed)?;
        self.replace(NETWORKS, &bytes)
    }

    /// One certificate for each of these addresses. `load` must have made the key. `shown`
    /// are those in use now. The second value says why they could not be stored: then the
    /// next start makes others, and browsers ask again whether to trust them.
    pub(crate) fn certify_all(
        &self,
        wanted: &[Wanted],
        shown: &Leaves,
        when: When,
        (now, is_sure): (u64, bool),
    ) -> Result<(Leaves, Option<Error>), Error> {
        let now = i64::try_from(now).map_err(|_| Error::Clock)?;
        let key = Key::parse(self.read(KEY)?.ok_or(Error::KeyMissing)?)?;
        let main = self.read(CERTIFICATE)?;
        // Without this file everything still works.
        let file = read_private(&self.identity, ADDRESSES, self.owner, MAX_ADDRESSES);
        let (file, mut failed) = match file {
            Ok(file) => (file.unwrap_or_default(), None),
            Err(error) => (Zeroizing::default(), Some(error)),
        };
        let stored = split(&file);
        let is_good = |der: &[u8], address| {
            // First, because it is much cheaper than the signature.
            let known = is_for(der, address).then(|| lifetime(der, &key, address));
            let Some((from, until)) = known.flatten() else {
                return false;
            };
            // As in `load`: unless the clock is believed, the present one is used as it is.
            match when {
                _ if until < EARLIEST_CLOCK => false,
                _ if !is_sure => true,
                When::Renewal if now < from => false,
                _ if now < from => true,
                When::Change => until >= now,
                When::Start | When::Renewal => until - now >= RENEW_BEFORE && until != PROVISIONAL,
            }
        };
        let mut found = Vec::with_capacity(wanted.len());
        for &Wanted { address, .. } in wanted {
            let in_use = shown.iter().find(|(shown, _)| *shown == address);
            let in_use = in_use.map(|(_, der)| der.as_ref());
            // A clock that jumps for a moment must not change what devices see.
            let stays = in_use.filter(|_| when == When::Change);
            let known = in_use
                .into_iter()
                .chain(main.as_ref().map(|der| der.as_slice()));
            let mut known = known.chain(stored.iter().copied());
            let der = match stays.or_else(|| known.find(|der| is_good(der, address))) {
                Some(der) => der.to_vec(),
                None => certify(&key, address, now)?,
            };
            found.push((address, CertificateDer::from(der)));
        }

        let is_main = |der: &[u8]| main.as_ref().is_some_and(|main| main.as_slice() == der);
        let mut keep: Vec<&[u8]> = Vec::new();
        for ((_, der), wanted) in found.iter().zip(wanted) {
            if wanted.is_stable && !is_main(der) {
                keep.push(der);
            }
        }
        // Then those of addresses that are away now, the latest first, until they would be
        // renewed anyway.
        for &der in &stored {
            let is_here = wanted.iter().any(|own| is_for(der, own.address));
            let lasts = begins(der).is_some_and(|from| now < from + LIFETIME - RENEW_BEFORE);
            if !is_here && (lasts || !is_sure) && !is_main(der) && keep.len() < MAX_STORED {
                keep.push(der);
            }
        }
        // Another order alone is not worth a write.
        let is_same = keep.len() == stored.len() && keep.iter().all(|der| stored.contains(der));
        if failed.is_none() && !is_same {
            failed = self.replace(ADDRESSES, &keep.concat()).err();
        }
        Ok((found, failed))
    }

    /// Keeps the present certificate beside the new one.
    fn certify_anew(
        &self,
        present: Option<&Zeroizing<Vec<u8>>>,
        key: &Key,
        address: IpAddr,
        now: i64,
    ) -> Result<Vec<u8>, Error> {
        let new = certify(key, address, now)?;
        if let Some(present) = present {
            if lifetime(present, key, address).is_some() && !is_too_long(present) {
                // Only a help, so a new one is made also without it.
                let _ = self.replace(EARLIER, present);
            }
        }
        self.replace(CERTIFICATE, &new)?;
        Ok(new)
    }

    /// The certificate before the present one, if that does not fit this time and this one does.
    /// One that cannot be read is only a help that is missing.
    fn earlier(
        &self,
        present: Option<&Zeroizing<Vec<u8>>>,
        key: &Key,
        address: IpAddr,
        now: i64,
    ) -> Option<Zeroizing<Vec<u8>>> {
        let (from, until) = lifetime(present?, key, address)?;
        if now < EARLIEST_CLOCK || (from..=until).contains(&now) {
            return None;
        }
        let earlier = self.read(EARLIER).ok()??;
        usable_until(&earlier, key, address, now)?;
        Some(earlier)
    }

    /// The directory for the pairing store. Call `load` first: once there are
    /// pairings, a missing key is never made again.
    pub(crate) fn pairings(&self) -> Result<OwnedFd, Error> {
        Ok(self.pairings.try_clone().map_err(|error| errno(&error))?)
    }

    /// For the helper programs, which all inherit it. The directory stays locked
    /// until the player and every helper are gone, so the next player cannot open
    /// it while an old one still runs.
    pub(crate) fn lifeline(&self) -> Result<OwnedFd, Error> {
        as_lifeline(self.state.try_clone().map_err(|error| errno(&error))?)
    }

    /// Then there was a key, whatever else is lost.
    fn was_backed_up(&self) -> Result<bool, Error> {
        match fstatat(&*self.identity, BACKED_UP, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(Errno::ENOENT) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Whether the pairing store ever saved anything, readable or not.
    fn has_pairings(&self) -> Result<bool, Error> {
        Ok(!is_empty(&self.pairings)?)
    }

    fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        read_private(&self.identity, name, self.owner, MAX_FILE)
    }

    fn replace(&self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        let _alone = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        replace_private(&self.identity, TEMPORARY, name, self.owner, bytes)
    }

    fn sync(&self) -> Result<(), Error> {
        Ok(step(Step::SyncDirectory, || fsync(&*self.identity))?)
    }

    /// Anything under that name that is not ours stays, and is an error.
    fn remove_temporary(&self) -> Result<(), Error> {
        remove_private(&self.identity, TEMPORARY, self.owner)
    }

    /// Notes that a backup was made at `time`, in Unix seconds, and of which pairings.
    pub(crate) fn note_backup(&self, time: u64, pairings: Option<&[u8]>) -> Result<(), Error> {
        let note = format!("{time} {}\n", fingerprint(pairings));
        let note = note.as_bytes();
        replace_private(&self.identity, NEW_BACKED_UP, BACKED_UP, self.owner, note)
    }

    pub(crate) fn save_volume(&self, percent: u8) -> Result<(), Error> {
        let text = volume::written(percent);
        replace_private(
            &self.identity,
            NEW_VOLUME,
            VOLUME,
            self.owner,
            text.as_bytes(),
        )
    }

    /// `None` if none was ever saved.
    pub(crate) fn volume(&self) -> Result<Option<u8>, Error> {
        let read = read_private(&self.identity, VOLUME, self.owner, volume::LONGEST)?;
        let Some(content) = read else {
            return Ok(None);
        };
        let percent = volume::parse(&content).ok_or(Error::UnsafeFile)?;
        Ok(Some(percent.get()))
    }

    /// The time of the last backup, and whether the pairings were changed since.
    /// `None` if there is none. An error if that cannot be told.
    pub(crate) fn last_backup(&self) -> Result<Option<(u64, bool)>, Error> {
        match self.read(BACKED_UP)? {
            Some(note) => self.read_note(&note).map(Some).ok_or(Error::UnsafeFile),
            None => Ok(None),
        }
    }

    fn read_note(&self, note: &[u8]) -> Option<(u64, bool)> {
        let note = std::str::from_utf8(note).ok()?.strip_suffix('\n')?;
        let (time, saved) = note.split_once(' ')?;
        let pairings = restore::read_pairings(&self.pairings, self.owner).ok()?;
        let changed = saved != fingerprint(pairings.as_ref().map(|bytes| bytes.as_slice()));
        Some((time.parse().ok()?, changed))
    }

    /// What a backup holds of this folder. Never makes anything.
    pub(crate) fn export(&self) -> Result<Exported, Error> {
        let key = match self.read(KEY)? {
            Some(key) => Key::parse(key)?.der,
            None if restore::is_marked(&self.pairings)? => return Err(Error::RestoreUnfinished),
            None => return Err(Error::KeyMissing),
        };
        let certificate = self.read(CERTIFICATE)?;
        Ok(Exported {
            key,
            certificate: certificate.map(|der| der.to_vec()).unwrap_or_default(),
            pairings: restore::read_pairings(&self.pairings, self.owner)?,
        })
    }
}

/// Tells which devices the stored pairings name. The file itself also changes with
/// each start.
fn fingerprint(pairings: Option<&[u8]>) -> String {
    let ids = pairings.and_then(crate::lan::stored_grants);
    let mut digest = Sha256::new();
    for id in ids.unwrap_or_default() {
        digest.update(id.as_bytes());
        digest.update(b"\n");
    }
    let digest = digest.finalize();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What a backup holds, of a folder that no player uses. Makes no
/// key, at most the folder for the pairings, and does not
/// touch a folder without a key: it may be another one, named by mistake.
pub(crate) fn export_stopped(
    _stopped: &Stopped,
    state: &Path,
    owner: u32,
) -> Result<(Folder, Exported), Error> {
    let path: PathBuf = state.components().collect();
    let found = open(&path, FOLDER, Mode::empty()).map_err(|error| match error {
        Errno::ENOENT => Error::StateMissing,
        other => folder_error(other),
    })?;
    let found = File::from(found);
    let mode = fstat(&found)?.st_mode & 0o7777;
    if mode == OPEN && !holds_key(&found) {
        return Err(Error::KeyMissing);
    }
    drop(found);
    let folder = Folder::open(state, owner, Access::Closed, || true)?.settle()?;
    let exported = folder.export()?;
    Ok((folder, exported))
}

/// The content of the files, each as it is stored.
pub(crate) struct Exported {
    pub(crate) key: Zeroizing<Vec<u8>>,
    /// Empty if there is none. A start makes another one.
    pub(crate) certificate: Vec<u8>,
    pub(crate) pairings: Option<Zeroizing<Vec<u8>>>,
}

/// How often to open a file that has lost its name, and the pause before each new try.
const MOST_OPENED: u32 = 100;
const OPEN_PAUSE: Duration = Duration::from_millis(1);

/// Opens a file again if it was replaced meanwhile, for example by a save during a
/// backup. During the replacement, an open can still give the old file, many times in a
/// row, so there is a pause. Checks nothing else.
fn open_named(
    mut open: impl FnMut() -> Result<Option<OwnedFd>, Error>,
) -> Result<Option<(OwnedFd, FileStat)>, Error> {
    for opened in 1.. {
        let Some(file) = open()? else {
            return Ok(None);
        };
        let stat = fstat(&file)?;
        if stat.st_nlink != 0 {
            return Ok(Some((file, stat)));
        }
        if opened == MOST_OPENED {
            break;
        }
        std::thread::sleep(OPEN_PAUSE);
    }
    Err(Error::Unavailable(Errno::ESTALE))
}

/// The content of a private file of ours, with at most one byte more than
/// allowed. Neither a key nor a certificate can be that long.
pub(crate) fn read_private(
    folder: &OwnedFd,
    name: &str,
    owner: u32,
    most: usize,
) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
    let opened = open_named(|| {
        let file = step(Step::OpenFile, || {
            // Nonblocking, so that a FIFO is refused instead of waited for.
            let flags = OFlag::O_RDONLY
                | OFlag::O_NOFOLLOW
                | OFlag::O_NONBLOCK
                | OFlag::O_NOCTTY
                | OFlag::O_CLOEXEC;
            openat(folder, name, flags, Mode::empty())
        });
        match file {
            Ok(file) => Ok(Some(file)),
            Err(Errno::ENOENT) => Ok(None),
            Err(Errno::ELOOP | Errno::ENXIO | Errno::EACCES) => Err(Error::UnsafeFile),
            Err(error) => Err(error.into()),
        }
    })?;
    let Some((file, stat)) = opened else {
        return Ok(None);
    };
    if !is_private(&stat, SFlag::S_IFREG, 0o600, owner) || stat.st_nlink != 1 {
        return Err(Error::UnsafeFile);
    }
    // Never grows, which would leave a copy of the key behind.
    let mut bytes = Zeroizing::new(vec![0_u8; most + 1]);
    let mut length = 0;
    while length < bytes.len() {
        let count = step(Step::ReadFile, || read(&file, &mut bytes[length..]))?;
        if count == 0 {
            break;
        }
        length += count;
    }
    bytes.truncate(length);
    Ok(Some(bytes))
}

/// Returns only once the new content would survive a power cut. After an
/// error, the old or the new content is there, never a mixture.
pub(crate) fn replace_private(
    folder: &OwnedFd,
    temporary: &str,
    name: &str,
    owner: u32,
    bytes: &[u8],
) -> Result<(), Error> {
    remove_private(folder, temporary, owner)?;
    let replaced = write_private(folder, temporary, bytes)
        .and_then(|()| step(Step::Rename, || renameat(folder, temporary, folder, name)));
    if let Err(error) = replaced {
        let _ = remove_private(folder, temporary, owner); // Else the next start does.
        return Err(error.into());
    }
    Ok(step(Step::SyncDirectory, || fsync(folder))?)
}

fn write_private(folder: &OwnedFd, name: &str, bytes: &[u8]) -> nix::Result<()> {
    let mode = Mode::S_IRUSR | Mode::S_IWUSR;
    let file = step(Step::CreateTemporary, || {
        let flags =
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        openat(folder, name, flags, mode)
    })?;
    // The umask may have removed bits that a load requires.
    step(Step::SetTemporaryMode, || fchmod(&file, mode))?;
    let mut rest = bytes;
    while !rest.is_empty() {
        let written = step(Step::WriteTemporary, || write(&file, rest))?;
        if written == 0 {
            return Err(Errno::EIO);
        }
        rest = &rest[written..];
    }
    step(Step::SyncTemporary, || fsync(&file))
}

fn remove_private(folder: &OwnedFd, name: &str, owner: u32) -> Result<(), Error> {
    let stat = match step(Step::StatTemporary, || {
        fstatat(folder, name, AtFlags::AT_SYMLINK_NOFOLLOW)
    }) {
        Err(Errno::ENOENT) => return Ok(()),
        other => other?,
    };
    // A crash before the mode was set can leave fewer bits, never more.
    let mode = stat.st_mode & 0o600;
    if !is_private(&stat, SFlag::S_IFREG, mode, owner) {
        return Err(Error::UnsafeFile);
    }
    Ok(step(Step::RemoveTemporary, || {
        unlinkat(folder, name, UnlinkatFlags::NoRemoveDir)
    })?)
}

const FOLDER: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_DIRECTORY)
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_CLOEXEC);

fn folder_error(error: Errno) -> Error {
    match error {
        // A symlink, another kind of file, or a mode that shuts out the owner.
        Errno::ENOTDIR | Errno::ELOOP | Errno::EACCES => Error::UnsafeDirectory,
        other => other.into(),
    }
}

/// A folder in the private directory of the socket, which is in memory. It is
/// locked like the state directory, and at once also if the disk is slow. Only
/// the lock counts, so it is never removed.
pub(crate) fn open_barrier(directory: &Path) -> Result<File, Error> {
    let path = directory.join("helpers");
    match mkdir(&path, Mode::S_IRWXU) {
        Ok(()) | Err(Errno::EEXIST) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(open(&path, FOLDER, Mode::empty())?.into())
}

pub(crate) fn as_lifeline(locked: File) -> Result<OwnedFd, Error> {
    // Tests run side by side in one process, and start programs that would keep
    // the locks of others.
    if cfg!(not(test)) {
        fcntl(&locked, FcntlArg::F_SETFD(FdFlag::empty()))?;
    }
    Ok(locked.into())
}

/// For a run of the player that cannot use the state directory. Its helpers must
/// not find it open, for example after an update of the player. One that outlives
/// this run must keep the next player from opening it: that is what the lifeline
/// is for. It shares the lock with everybody who does not open the folder. If
/// another player keeps that for long, `late` gets the lifeline afterwards.
///
/// Also returns whether no key lies open now.
pub(crate) fn keep_shut(
    state: &Path,
    late: impl FnOnce(OwnedFd) + Send + 'static,
) -> (Option<OwnedFd>, bool) {
    let path: PathBuf = state.components().collect();
    let find = || open(&path, FOLDER, Mode::empty()).map(File::from).ok();
    // Another player has it for itself only for the moment of opening it.
    let lock = |state: &File| {
        (0..20).any(|before| {
            if before > 0 {
                std::thread::sleep(Duration::from_millis(50));
            }
            state.try_lock_shared().is_ok()
        })
    };
    let found = find();
    let mut locked = found.as_ref().is_some_and(lock);
    let shut = shut_in(&path);
    // Some modes let nobody look at the folder before that.
    let state = found.or_else(|| {
        let state = find()?;
        locked = lock(&state);
        Some(state)
    });
    let Some(state) = state else {
        return (None, shut);
    };
    if locked {
        return (as_lifeline(state).ok(), shut);
    }
    // Without this thread, only the lock in the runtime folder is left.
    let _ = thread_builder("local-player-lock").spawn(move || {
        if state.lock_shared().is_ok() {
            if let Ok(lifeline) = as_lifeline(state) {
                late(lifeline);
            }
        }
    });
    (None, shut)
}

/// Closes the directory if a player ever made a key in it, whatever its mode is
/// and also behind a symlink, as a helper would follow that too. Returns whether
/// no key lies open.
fn shut_in(path: &Path) -> bool {
    // Needs no right to read it.
    let any = OFlag::O_PATH | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    let state = match open(path, any, Mode::empty()) {
        Ok(state) => state,
        // Nor does a helper get there: it has the same rights.
        Err(error) => {
            let nothing = [Errno::ENOENT, Errno::ENOTDIR, Errno::EACCES, Errno::ELOOP];
            return nothing.contains(&error);
        }
    };
    let lets_in = || fstat(&state).map_or(true, |stat| stat.st_mode & 0o111 != 0);
    // The names keep a wrong path from shutting an ordinary folder.
    if !lets_in() || !holds_key(&state) {
        return true;
    }
    let itself = format!("/proc/self/fd/{}", state.as_raw_fd());
    let _ = std::fs::set_permissions(itself, Permissions::from_mode(CLOSED));
    !lets_in()
}

fn close(state: &File) -> Result<(), Error> {
    let closed = || fchmod(state, Mode::from_bits_truncate(CLOSED));
    // Once more, because helpers run next to it otherwise.
    closed().or_else(|_| closed()).map_err(|_| Error::NotClosed)
}

fn changed_at(state: &File) -> Result<(i64, i64), Error> {
    let stat = fstat(state)?;
    Ok((stat.st_ctime, stat.st_ctime_nsec))
}

/// Whether a player ever made a key here. Also `true` if that cannot be told.
fn holds_key(state: &impl AsFd) -> bool {
    // The last one can hold a whole key after a crash.
    [KEY, CERTIFICATE, TEMPORARY].iter().any(|name| {
        let path = Path::new("identity").join(name);
        let found = fstatat(state, &path, AtFlags::AT_SYMLINK_NOFOLLOW);
        !matches!(found, Err(Errno::ENOENT | Errno::ENOTDIR))
    })
}

/// The number of the mount that an open folder was reached through.
fn mount_of(folder: &impl AsRawFd) -> Result<String, Error> {
    let path = format!("/proc/self/fdinfo/{}", folder.as_raw_fd());
    let text = std::fs::read_to_string(path).map_err(|error| errno(&error))?;
    let number = text.lines().find_map(|line| line.strip_prefix("mnt_id:"));
    let number = number.ok_or(Error::Unavailable(Errno::ENODATA))?;
    Ok(number.trim().to_owned())
}

/// Works on a closed directory too, because it only reads the names.
fn has_identity(state: &File) -> Result<bool, Error> {
    let entries = std::fs::read_dir(format!("/proc/self/fd/{}", state.as_raw_fd()));
    for entry in entries.map_err(|error| errno(&error))? {
        if entry.map_err(|error| errno(&error))?.file_name() == "identity" {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Where a line of `mountinfo` mounts something that is named like one of the
/// inner folders, or lies in such a folder. Without the slash at the beginning.
fn mounted_alone(line: &[u8]) -> Option<PathBuf> {
    let mut fields = line.split(|byte| *byte == b' ').skip(3);
    let (root, place) = (fields.next()?, fields.next()?);
    let mut names = root.rsplit(|byte| *byte == b'/').take(2);
    if !names.any(|name| name == b"identity" || name == b"pairings") {
        return None;
    }
    // Spaces and the like are written as a backslash and three octal digits.
    let mut path = Vec::with_capacity(place.len());
    let mut rest = place.strip_prefix(b"/")?;
    while let Some((first, after)) = rest.split_first() {
        let digits = after.get(..3).filter(|_| *first == b'\\');
        let digits = digits.and_then(|digits| std::str::from_utf8(digits).ok());
        match digits.and_then(|digits| u8::from_str_radix(digits, 8).ok()) {
            Some(byte) => {
                path.push(byte);
                rest = &after[3..];
            }
            None => {
                path.push(*first);
                rest = after;
            }
        }
    }
    Some(OsString::from_vec(path).into())
}

/// Whether a line of `mountinfo` names another disk than all of `inside`. Never says so
/// on btrfs, where files have other numbers than their mount.
fn is_elsewhere(line: &[u8], inside: &HashSet<(u64, u64)>) -> bool {
    let line = String::from_utf8_lossy(line);
    let Some((mount, disk)) = line.split_once(" - ") else {
        return false;
    };
    let device = mount.split(' ').nth(2).and_then(|numbers| {
        let (major, minor) = numbers.split_once(':')?;
        Some((major.parse::<u64>().ok()?, minor.parse::<u64>().ok()?))
    });
    let is_other = |(major, minor)| {
        let here = |&(device, _): &(u64, u64)| (stat::major(device), stat::minor(device));
        !inside.iter().any(|place| here(place) == (major, minor))
    };
    !disk.starts_with("btrfs ") && device.is_some_and(is_other)
}

/// For all looks together, before the key is used or written. After that, nobody knows.
/// No helper runs yet then, so whoever has left before the end cannot have let one in. A
/// look ends once it has found nobody. It takes this long only on a computer that is very
/// busy, or beside a program with very many threads and open files.
pub(crate) const START_LOOK: Duration = Duration::from_secs(10);
/// The same while the service runs. That look opens nothing, and comes again.
pub(crate) const LATER_LOOK: Duration = Duration::from_secs(2);

/// A process that is just being started has everything open for a moment, and does
/// not count. Nor does one that cannot be looked at for a moment, for example because
/// it changes what it has open. A failure that stays is a failure, and never "nobody".
///
/// What this cannot see: a program that is inside and starts itself again and again as
/// another process, as one look that finds nobody is enough; one that moves what it has
/// open between two numbers; and one in a removed folder that nobody may look into. All
/// of them were inside before the folder was closed, and run as the same user.
fn someone_stays_in(inside: &HashSet<(u64, u64)>, limit: Duration) -> Result<bool, Error> {
    let until = Instant::now() + limit;
    stays(10, Duration::from_millis(50), until, || {
        someone_is_in(&processes()?, inside, until)
    })
}

fn stays(
    looks: usize,
    pause: Duration,
    until: Instant,
    mut look: impl FnMut() -> Result<bool, Error>,
) -> Result<bool, Error> {
    let mut last = look();
    // All looks share their time, so on a busy computer the last one is normally cut off.
    // Then what an earlier one found is the better reason. It is an error all the same:
    // nobody knows whether that still holds.
    let better = |known: Option<Error>, last: Result<bool, Error>| match last {
        Ok(true) => Some(Error::Entered),
        Err(error) if error != Error::LookTooSlow && known != Some(Error::Entered) => Some(error),
        _ => known,
    };
    let mut known = better(None, last);
    for _ in 1..looks {
        if last == Ok(false) || Instant::now() + pause >= until {
            break;
        }
        std::thread::sleep(pause);
        last = look();
        known = better(known, last);
    }
    match last {
        Err(Error::LookTooSlow) => Err(known.unwrap_or(Error::LookTooSlow)),
        last => last,
    }
}

/// How often to look again at a descriptor that another program reuses meanwhile.
const LOOKS: usize = 100;

/// It has ended, or this user may not look at it.
fn unless_hidden<T>(result: std::io::Result<T>) -> Result<Option<T>, Error> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(error) => match errno(&error) {
            Errno::ENOENT | Errno::ESRCH | Errno::EACCES | Errno::EPERM => Ok(None),
            other => Err(other.into()),
        },
    }
}

/// What is in a folder of `/proc`. Nothing if it is hidden.
fn list(folder: PathBuf) -> Result<Vec<PathBuf>, Error> {
    let Some(entries) = unless_hidden(std::fs::read_dir(folder))? else {
        return Ok(Vec::new());
    };
    let entries = entries.map(|entry| unless_hidden(entry.map(|entry| entry.path())));
    entries.filter_map(Result::transpose).collect()
}

fn all_processes() -> Result<Vec<PathBuf>, Error> {
    let mut all = list("/proc".into())?;
    all.retain(|process| {
        let name = process.file_name().and_then(|name| name.to_str());
        name.is_some_and(|name| name.bytes().all(|byte| byte.is_ascii_digit()))
    });
    Ok(all)
}

#[cfg(not(test))]
use all_processes as processes;

/// Only this one and those that it started, so that a test does not depend on what else
/// runs on the computer.
#[cfg(test)]
fn processes() -> Result<Vec<PathBuf>, Error> {
    let own = std::process::id().to_string();
    let mut all = all_processes()?;
    all.retain(|process| {
        let stat = std::fs::read_to_string(process.join("stat")).unwrap_or_default();
        let parent = stat
            .rsplit(')')
            .next()
            .and_then(|rest| rest.split_whitespace().nth(1));
        process.ends_with(&own) || parent == Some(&own)
    });
    Ok(all)
}

/// Whether any of these processes works in one of these places or has it open.
///
/// One that cannot be looked at does not end this: it must not hide the others. Only if
/// nobody was found, the first failure is the answer.
fn someone_is_in(
    processes: &[PathBuf],
    inside: &HashSet<(u64, u64)>,
    until: Instant,
) -> Result<bool, Error> {
    let mut failed = None;
    for process in processes {
        if Instant::now() >= until {
            return Err(failed.unwrap_or(Error::LookTooSlow));
        }
        match process_is_in(process, inside, until) {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(error) => {
                failed.get_or_insert_with(|| blamed(process, error));
            }
        }
    }
    failed.map_or(Ok(false), Err)
}

/// Why this process could not be looked at. That our own time ran out is not its fault.
/// `ETIMEDOUT` is something else: a network drive on which it has a file answered so.
fn blamed(process: &Path, error: Error) -> Error {
    match error {
        Error::Unavailable(error) => Error::Unseen(Program::of(process), error),
        other => other,
    }
}

/// Like `someone_is_in`, a failure is the answer only if everything else was looked at.
fn process_is_in(
    process: &Path,
    inside: &HashSet<(u64, u64)>,
    until: Instant,
) -> Result<bool, Error> {
    let mut failed = None;
    let mut keep = |error: Error| {
        failed.get_or_insert(error);
    };
    // One of the folders or files can be mounted alone at another place. A
    // process that has ended has no mounts, which is an error of its own.
    let mounts = match std::fs::read(process.join("mountinfo")) {
        Err(error) if errno(&error) == Errno::EINVAL => Vec::new(),
        mounts => unless_hidden(mounts)
            .unwrap_or_else(|error| {
                keep(error);
                None
            })
            .unwrap_or_default(),
    };
    for line in mounts.split(|byte| *byte == b'\n') {
        let Some(place) = mounted_alone(line) else {
            continue;
        };
        match unless_hidden(std::fs::metadata(process.join("root").join(place))) {
            Ok(Some(found)) if inside.contains(&(found.dev(), found.ino())) => return Ok(true),
            Ok(_) => {}
            // Something else was mounted over it. That matters only if it can be ours.
            Err(Error::Unavailable(Errno::ENOTDIR)) if is_elsewhere(line, inside) => {}
            Err(error) => keep(error),
        }
    }
    // What this process has open is meant to be.
    if process.ends_with(std::process::id().to_string()) {
        return failed.map_or(Ok(false), Err);
    }
    let threads = list(process.join("task")).unwrap_or_else(|error| {
        keep(error);
        Vec::new()
    });
    for thread in threads {
        // Each thread can have a working directory of its own. It can have files of its
        // own too, and outlive the first thread.
        let files = list(thread.join("fd")).unwrap_or_else(|error| {
            keep(error);
            Vec::new()
        });
        for link in [thread.join("cwd"), thread.join("root")]
            .into_iter()
            .chain(files)
        {
            if Instant::now() >= until {
                // Not `ETIMEDOUT`, which a network drive can answer by itself.
                return Err(failed.unwrap_or(Error::LookTooSlow));
            }
            match leads_in(&link, inside) {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(error) => keep(error),
            }
        }
    }
    failed.map_or(Ok(false), Err)
}

/// Whether a link of `/proc` leads to one of these places, or to something that was
/// removed below one, which still leads back there.
///
/// The other program can close what is there and open something else under the same
/// number between two looks. Then this begins again, as nobody has looked at the new
/// one yet. It opens nothing itself: another player would take that for a way in.
fn leads_in(link: &Path, inside: &HashSet<(u64, u64)>) -> Result<bool, Error> {
    until_it_holds_still(|| look(link.to_owned(), inside, |place| std::fs::metadata(place)))
}

/// Never "nobody" because nothing could be seen.
fn until_it_holds_still(
    mut look: impl FnMut() -> Result<Option<bool>, Error>,
) -> Result<bool, Error> {
    for _ in 0..LOOKS {
        if let Some(answer) = look()? {
            return Ok(answer);
        }
    }
    Err(Errno::ENOTDIR.into())
}

/// `None` if a folder became something else meanwhile. Each place is looked up only
/// once. Like every look at `/proc`, this can miss a program that moves what it has
/// open from one number to another on purpose.
fn look(
    mut link: PathBuf,
    inside: &HashSet<(u64, u64)>,
    mut metadata: impl FnMut(&Path) -> std::io::Result<std::fs::Metadata>,
) -> Result<Option<bool>, Error> {
    let mut here = unless_hidden(metadata(&link))?;
    let mut removed = true;
    while let Some(found) = here {
        if inside.contains(&(found.dev(), found.ino())) {
            return Ok(Some(true));
        }
        if !removed || !found.is_dir() {
            break;
        }
        link.push("..");
        here = match metadata(&link) {
            Err(error) if errno(&error) == Errno::ENOTDIR => return Ok(None),
            parent => unless_hidden(parent)?,
        };
        // Go on from a removed one only.
        removed = here.as_ref().is_some_and(|parent| parent.nlink() == 0);
    }
    Ok(Some(false))
}

/// Opens both folders, and makes what may be made.
fn open_all(state: &File, owner: u32) -> Result<(Flock<OwnedFd>, OwnedFd), Error> {
    let identity = lock(make_folder(state, "identity", owner)?)?;
    Ok((identity, make_folder(state, "pairings", owner)?))
}

/// Only file systems of this computer that are known to refuse by mode. Others,
/// above all those of a network, may answer from memory or not at all.
fn keeps_modes(folder: &File) -> Result<bool, Error> {
    let kind = fstatfs(folder)?.filesystem_type();
    let known = [
        EXT4_SUPER_MAGIC,
        BTRFS_SUPER_MAGIC,
        XFS_SUPER_MAGIC,
        F2FS_SUPER_MAGIC,
        OVERLAYFS_SUPER_MAGIC,
        TMPFS_MAGIC,
    ];
    Ok(known.contains(&kind))
}

fn errno(error: &std::io::Error) -> Errno {
    Errno::from_raw(error.raw_os_error().unwrap_or(0))
}

fn lock(folder: OwnedFd) -> Result<Flock<OwnedFd>, Error> {
    Flock::lock(folder, FlockArg::LockExclusiveNonblock).map_err(|(_, error)| match error {
        Errno::EWOULDBLOCK => Error::InUse,
        other => other.into(),
    })
}

fn check_folder(folder: &OwnedFd, owner: u32) -> Result<(), Error> {
    if is_private(&fstat(folder)?, SFlag::S_IFDIR, 0o700, owner) {
        Ok(())
    } else {
        Err(Error::UnsafeDirectory)
    }
}

fn is_empty(folder: &OwnedFd) -> Result<bool, Error> {
    let path = format!("/proc/self/fd/{}", folder.as_raw_fd());
    match std::fs::read_dir(path).and_then(|mut entries| entries.next().transpose()) {
        Ok(entry) => Ok(entry.is_none()),
        Err(error) => Err(Errno::from_raw(error.raw_os_error().unwrap_or(0)).into()),
    }
}

/// Opens a folder in the state directory, if there is one.
fn open_folder(state: &File, name: &str, owner: u32) -> Result<Option<OwnedFd>, Error> {
    let folder = match openat(state, name, FOLDER, Mode::empty()) {
        Ok(folder) => folder,
        Err(Errno::ENOENT) => return Ok(None),
        Err(error) => return Err(folder_error(error)),
    };
    // The umask can remove bits, and a crash can leave a new folder like that.
    // Nobody else ever had access, so complete it. One that is in use never
    // looks like this: somebody changed it, and must know why.
    let stat = fstat(&folder)?;
    let mode = stat.st_mode & 0o700;
    if mode != 0o700 && is_private(&stat, SFlag::S_IFDIR, mode, owner) && is_empty(&folder)? {
        step(Step::SetFolderMode, || fchmod(&folder, Mode::S_IRWXU))?;
    }
    check_folder(&folder, owner)?;
    Ok(Some(folder))
}

/// Opens a folder in the state directory, and makes it if there is none.
fn make_folder(state: &File, name: &str, owner: u32) -> Result<OwnedFd, Error> {
    if let Some(folder) = open_folder(state, name, owner)? {
        return Ok(folder);
    }
    match step(Step::MakeFolder, || mkdirat(state, name, Mode::S_IRWXU)) {
        // Another player was faster. The lock decides between them.
        Ok(()) | Err(Errno::EEXIST) => {}
        Err(error) => return Err(error.into()),
    }
    open_folder(state, name, owner)?.ok_or(Error::Unavailable(Errno::ENOENT))
}

fn is_private(stat: &FileStat, kind: SFlag, mode: u32, owner: u32) -> bool {
    stat.st_mode & SFlag::S_IFMT.bits() == kind.bits()
        && stat.st_mode & 0o7777 == mode
        && stat.st_uid == owner
}

/// An ECDSA P-256 key. No `Debug`, so that it cannot be printed.
struct Key {
    pair: EcdsaKeyPair,
    der: Zeroizing<Vec<u8>>,
}

impl Key {
    fn generate() -> Result<Self, Error> {
        let document =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new())
                .map_err(|_| Error::Failed)?;
        Self::parse(Zeroizing::new(document.as_ref().to_vec())).map_err(|_| Error::Failed)
    }

    /// Checks also that both halves belong together.
    fn parse(der: Zeroizing<Vec<u8>>) -> Result<Self, Error> {
        let pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &der, &SystemRandom::new())
                .map_err(|_| Error::KeyDamaged)?;
        Ok(Self { pair, der })
    }
}

impl PublicKeyData for Key {
    fn der_bytes(&self) -> &[u8] {
        self.pair.public_key().as_ref()
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

impl SigningKey for Key {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        let signature = self.pair.sign(&SystemRandom::new(), message);
        let signature = signature.map_err(|_| rcgen::Error::RemoteKeyError)?;
        Ok(signature.as_ref().to_vec())
    }
}

/// Makes a self-signed certificate. Devices check the key, the address and the
/// dates, and no authority.
fn certify(key: &Key, address: IpAddr, now: i64) -> Result<Vec<u8>, Error> {
    let time = |seconds| {
        ASN1Time::from_timestamp(seconds)
            .map(|time| time.to_datetime())
            .map_err(|_| Error::Clock)
    };
    let mut serial = [0_u8; 16];
    getrandom::fill(&mut serial).map_err(|_| Error::Failed)?;
    // Positive, and never zero.
    serial[0] = (serial[0] & 0x7f) | 0x40;

    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, "Cassist player");
    let names = [address.to_string()];
    let mut params = CertificateParams::new(names).map_err(|_| Error::Failed)?;
    params.distinguished_name = name;
    params.serial_number = Some(SerialNumber::from_slice(&serial));
    // With a clock that was never set, it can only begin when the program was built.
    let (from, now) = match now < EARLIEST_CLOCK {
        true => (EARLIEST_CLOCK, EARLIEST_CLOCK),
        false => (now - BACKDATED, now),
    };
    params.not_before = time(from)?;
    params.not_after = time(now.saturating_add(LIFETIME))?;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let certificate = params.self_signed(key).map_err(|_| Error::Failed)?;
    let der = certificate.der().to_vec();
    usable_until(&der, key, address, now).ok_or(Error::Failed)?;
    Ok(der)
}

/// Each address with its certificate.
pub(crate) type Leaves = Vec<(IpAddr, CertificateDer<'static>)>;

/// Why certificates for addresses are asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum When {
    /// The service starts. Those that end within months are made anew.
    Start,
    /// An address came or went. No certificate in use changes.
    Change,
    /// The clock is surely right.
    Renewal,
}

/// The single certificates, up to the first damaged one.
fn split(mut file: &[u8]) -> Vec<&[u8]> {
    let mut found = Vec::new();
    while let Ok((rest, _)) = parse_x509_certificate(file) {
        found.push(&file[..file.len() - rest.len()]);
        file = rest;
    }
    found
}

fn begins(der: &[u8]) -> Option<i64> {
    let (_, certificate) = parse_x509_certificate(der).ok()?;
    Some(certificate.validity().not_before.timestamp())
}

/// When a certificate of this key, for this address, begins and ends.
fn lifetime(der: &[u8], key: &Key, address: IpAddr) -> Option<(i64, i64)> {
    let from = begins(der)?;
    Some((from, usable_until(der, key, address, from)?))
}

/// As older players made it.
fn is_too_long(der: &[u8]) -> bool {
    parse_x509_certificate(der).is_ok_and(|(_, certificate)| {
        let validity = certificate.validity();
        validity.not_after.timestamp() - validity.not_before.timestamp() > LONGEST
    })
}

fn is_for(der: &[u8], address: IpAddr) -> bool {
    webpki::EndEntityCert::try_from(&CertificateDer::from(der)).is_ok_and(|leaf| {
        let name = ServerName::from(address);
        leaf.verify_is_valid_for_subject_name(&name).is_ok()
    })
}

/// The end of the certificate's validity, if it is undamaged, made with this
/// key, for this address, and valid now.
fn usable_until(der: &[u8], key: &Key, address: IpAddr, now: i64) -> Option<i64> {
    if der.len() > MAX_FILE {
        return None;
    }
    let Ok(([], certificate)) = parse_x509_certificate(der) else {
        return None;
    };
    let signature = &certificate.signature_value;
    let ours = certificate.public_key().raw == key.subject_public_key_info()
        && certificate.signature_algorithm == certificate.tbs_certificate.signature
        && signature.unused_bits == 0
        && UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, key.der_bytes())
            .verify(certificate.tbs_certificate.as_ref(), &signature.data)
            .is_ok();
    let named = is_for(der, address);
    let from = certificate.validity().not_before.timestamp();
    let until = certificate.validity().not_after.timestamp();
    (ours && named && (from..=until).contains(&now)).then_some(until)
}
