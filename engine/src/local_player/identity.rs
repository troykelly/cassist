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

use nix::{
    errno::Errno,
    fcntl::{open, openat, renameat, AtFlags, Flock, FlockArg, OFlag},
    sys::stat::{fchmod, fstat, fstatat, mkdirat, FileStat, Mode, SFlag},
    unistd::{fsync, read, unlinkat, write, UnlinkatFlags},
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
use std::{
    fmt,
    net::IpAddr,
    os::fd::{AsRawFd, OwnedFd},
    path::{Path, PathBuf},
};
use x509_parser::{parse_x509_certificate, time::ASN1Time};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

/// PKCS#8 with the public key, which shows damage to either half.
const KEY: &str = "key.der";
const CERTIFICATE: &str = "certificate.der";
/// One name is enough: the lock on the directory admits a single writer.
const TEMPORARY: &str = "new.tmp";
/// What the LAN service accepts, and far more than either file needs.
const MAX_FILE: usize = 8 * 1024;

const DAY: i64 = 24 * 60 * 60;
/// 1 January 2026. A clock before this was never set.
const EARLIEST_CLOCK: i64 = 1_767_225_600;
/// Allows for a device whose clock is behind.
const BACKDATED: i64 = DAY;
const LIFETIME: i64 = 3650 * DAY;
/// Renewed at a start with less than this left: a running service cannot.
const RENEW_BEFORE: i64 = 365 * DAY;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Error {
    /// It is never created here: a disk that is not mounted would then lead to
    /// a new key.
    StateMissing,
    UnsafeDirectory,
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
    /// The cryptography failed, for example without random numbers.
    Failed,
}

impl Error {
    pub(super) fn category(self) -> &'static str {
        match self {
            Self::StateMissing => "state_directory_missing",
            Self::UnsafeDirectory => "identity_unsafe_directory",
            Self::InUse => "identity_in_use",
            Self::UnsafeFile => "identity_unsafe_file",
            Self::KeyMissing => "identity_key_missing",
            Self::KeyDamaged => "identity_key_damaged",
            Self::Clock => "identity_clock_wrong",
            Self::NoSpace => "identity_no_space",
            Self::Unavailable(_) => "identity_unavailable",
            Self::Failed => "identity_failed",
        }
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
pub(super) struct Identity {
    pub(super) leaf: CertificateDer<'static>,
    key: Zeroizing<Vec<u8>>,
    /// The key is new, as nothing here showed an earlier one. Tell the owner: a
    /// disk that is not mounted can leave an empty directory in its place. Also
    /// set if the key is there without a certificate or any pairing: the start
    /// that made it may have failed before it could tell.
    pub(super) created: bool,
    /// The certificate should have been renewed, but that failed. It is still
    /// valid, and the next start tries again.
    pub(super) not_renewed: Option<Error>,
}

impl Identity {
    /// Give `LocalService` a `clone_key` of this: it wipes what it takes.
    pub(super) fn key(&self) -> Zeroizing<PrivateKeyDer<'static>> {
        Zeroizing::new(PrivatePkcs8KeyDer::from(self.key.to_vec()).into())
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Identity([REDACTED])")
    }
}

/// The open state directory. Keep it for as long as the LAN service runs: it
/// keeps other players away from the key.
pub(super) struct Folder {
    state: OwnedFd,
    identity: Flock<OwnedFd>,
    owner: u32,
}

impl Folder {
    /// `state` must exist, be private (0700), belong to `owner`, who is the
    /// user of this process, and not be a symlink.
    pub(super) fn open(state: &Path, owner: u32) -> Result<Self, Error> {
        // Without a slash at the end, which would follow a symlink.
        let path: PathBuf = state.components().collect();
        let state = open(&path, FOLDER, Mode::empty()).map_err(|error| match error {
            Errno::ENOENT => Error::StateMissing,
            other => folder_error(other),
        })?;
        check_folder(&state, owner)?;
        let identity = make_folder(&state, "identity", owner)?;
        let identity = Flock::lock(identity, FlockArg::LockExclusiveNonblock).map_err(
            |(_, error)| match error {
                Errno::EWOULDBLOCK => Error::InUse,
                other => other.into(),
            },
        )?;
        let folder = Self {
            state,
            identity,
            owner,
        };
        // Left by a crash. Nothing ever used it.
        folder.remove_temporary()?;
        Ok(folder)
    }

    /// Reads the key and certificate, and makes what may be made. `now` is in
    /// Unix seconds. Another `address` gets another certificate.
    pub(super) fn load(&self, address: IpAddr, now: u64) -> Result<Identity, Error> {
        let now = i64::try_from(now).map_err(|_| Error::Clock)?;
        let stored = self.read(KEY)?;
        let made = stored.is_none();
        let key = match stored {
            Some(bytes) => {
                let key = Key::parse(bytes)?;
                // An earlier player may have stopped just before this.
                self.sync()?;
                check_clock(now)?;
                key
            }
            None => {
                if self.has_pairings()? || self.read(CERTIFICATE)?.is_some() {
                    return Err(Error::KeyMissing);
                }
                check_clock(now)?;
                let key = Key::generate()?;
                self.replace(KEY, &key.der)?;
                key
            }
        };

        let certificate = self.read(CERTIFICATE)?;
        let created = made || (certificate.is_none() && !self.has_pairings()?);
        let current = certificate.and_then(|der| {
            let until = usable_until(&der, &key, address, now)?;
            Some((der, until))
        });
        let mut not_renewed = None;
        let leaf = match current {
            Some((der, until)) if until - now >= RENEW_BEFORE => der.to_vec(),
            current => {
                let renewed = certify(&key, address, now).and_then(|der| {
                    self.replace(CERTIFICATE, &der)?;
                    Ok(der)
                });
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

    /// The directory for the pairing store. Call `load` first: once there are
    /// pairings, a missing key is never made again.
    pub(super) fn pairings(&self) -> Result<OwnedFd, Error> {
        make_folder(&self.state, "pairings", self.owner)
    }

    /// Whether the pairing store ever saved anything, readable or not.
    fn has_pairings(&self) -> Result<bool, Error> {
        let Some(folder) = open_folder(&self.state, "pairings", self.owner)? else {
            return Ok(false);
        };
        Ok(!is_empty(&folder)?)
    }

    /// The content of a private file of ours, with at most one byte more than
    /// allowed. Neither a key nor a certificate can be that long.
    fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        let file = match step(Step::OpenFile, || {
            // Nonblocking, so that a FIFO is refused instead of waited for.
            let flags = OFlag::O_RDONLY
                | OFlag::O_NOFOLLOW
                | OFlag::O_NONBLOCK
                | OFlag::O_NOCTTY
                | OFlag::O_CLOEXEC;
            openat(&*self.identity, name, flags, Mode::empty())
        }) {
            Ok(file) => file,
            Err(Errno::ENOENT) => return Ok(None),
            Err(Errno::ELOOP | Errno::ENXIO | Errno::EACCES) => return Err(Error::UnsafeFile),
            Err(error) => return Err(error.into()),
        };
        let stat = fstat(&file)?;
        if !is_private(&stat, SFlag::S_IFREG, 0o600, self.owner) || stat.st_nlink != 1 {
            return Err(Error::UnsafeFile);
        }
        // Never grows, which would leave a copy of the key behind.
        let mut bytes = Zeroizing::new(vec![0_u8; MAX_FILE + 1]);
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
    fn replace(&self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        self.remove_temporary()?;
        let replaced = self.write_temporary(bytes).and_then(|()| {
            step(Step::Rename, || {
                renameat(&*self.identity, TEMPORARY, &*self.identity, name)
            })
        });
        if let Err(error) = replaced {
            let _ = self.remove_temporary(); // Else the next start does.
            return Err(error.into());
        }
        self.sync()
    }

    fn write_temporary(&self, bytes: &[u8]) -> nix::Result<()> {
        let mode = Mode::S_IRUSR | Mode::S_IWUSR;
        let file = step(Step::CreateTemporary, || {
            let flags = OFlag::O_WRONLY
                | OFlag::O_CREAT
                | OFlag::O_EXCL
                | OFlag::O_NOFOLLOW
                | OFlag::O_CLOEXEC;
            openat(&*self.identity, TEMPORARY, flags, mode)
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

    fn sync(&self) -> Result<(), Error> {
        Ok(step(Step::SyncDirectory, || fsync(&*self.identity))?)
    }

    /// Anything under that name that is not ours stays, and is an error.
    fn remove_temporary(&self) -> Result<(), Error> {
        let stat = match step(Step::StatTemporary, || {
            fstatat(&*self.identity, TEMPORARY, AtFlags::AT_SYMLINK_NOFOLLOW)
        }) {
            Err(Errno::ENOENT) => return Ok(()),
            other => other?,
        };
        // A crash before the mode was set can leave fewer bits, never more.
        let mode = stat.st_mode & 0o600;
        if !is_private(&stat, SFlag::S_IFREG, mode, self.owner) {
            return Err(Error::UnsafeFile);
        }
        Ok(step(Step::RemoveTemporary, || {
            unlinkat(&*self.identity, TEMPORARY, UnlinkatFlags::NoRemoveDir)
        })?)
    }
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
fn open_folder(state: &OwnedFd, name: &str, owner: u32) -> Result<Option<OwnedFd>, Error> {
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

/// Opens a folder in the state directory, and makes it if there is none. Its
/// own entry is durable after this.
fn make_folder(state: &OwnedFd, name: &str, owner: u32) -> Result<OwnedFd, Error> {
    let folder = if let Some(folder) = open_folder(state, name, owner)? {
        folder
    } else {
        match step(Step::MakeFolder, || mkdirat(state, name, Mode::S_IRWXU)) {
            // Another player was faster. The lock decides between them.
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(error) => return Err(error.into()),
        }
        open_folder(state, name, owner)?.ok_or(Error::Unavailable(Errno::ENOENT))?
    };
    // Also if it was there: an earlier player may have stopped before this.
    step(Step::SyncState, || fsync(state))?;
    Ok(folder)
}

fn is_private(stat: &FileStat, kind: SFlag, mode: u32, owner: u32) -> bool {
    stat.st_mode & SFlag::S_IFMT.bits() == kind.bits()
        && stat.st_mode & 0o7777 == mode
        && stat.st_uid == owner
}

fn check_clock(now: i64) -> Result<(), Error> {
    if now < EARLIEST_CLOCK {
        return Err(Error::Clock);
    }
    Ok(())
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
    params.not_before = time(now - BACKDATED)?;
    params.not_after = time(now.saturating_add(LIFETIME))?;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let certificate = params.self_signed(key).map_err(|_| Error::Failed)?;
    let der = certificate.der().to_vec();
    usable_until(&der, key, address, now).ok_or(Error::Failed)?;
    Ok(der)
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
    let leaf = CertificateDer::from(der);
    let named = webpki::EndEntityCert::try_from(&leaf)
        .ok()?
        .verify_is_valid_for_subject_name(&ServerName::from(address))
        .is_ok();
    let from = certificate.validity().not_before.timestamp();
    let until = certificate.validity().not_after.timestamp();
    (ours && named && (from..=until).contains(&now)).then_some(until)
}
