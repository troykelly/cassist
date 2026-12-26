// SPDX-License-Identifier: Apache-2.0
//! The file with the address and the API key of one server.
//!
//! It has the mode 0000 from the start, as a backup of the player has. A helper of
//! the player runs as the same user, but its limits keep it from changing a mode. So
//! the file is opened only while no player and no helper runs.

use super::{Problem, INTERNAL};
use crate::{
    audiobookshelf::Client,
    local_player::{backup::stopped::Stopped, owner::NO_RUNTIME, protocol::current_user},
    url_source::{HttpsTrust, OriginRule},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use nix::{
    fcntl::OFlag,
    sys::signal::{SigSet, SigmaskHow, Signal},
};
use rustls::pki_types::{pem::PemObject, CertificateDer};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, IsTerminal, Read, Write},
    net::IpAddr,
    os::{
        fd::AsFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
    time::Duration,
};
use url::Url;
use zeroize::Zeroizing;

const VERSION: u32 = 1;
const MAX_FILE: usize = 64 * 1024;
const MAX_KEY: usize = 2_041;
/// Of the certificates that the owner names. They have to fit into the file.
const MAX_OWN: usize = 32 * 1024;
const MAX_SYSTEM: usize = 4 * 1024 * 1024;
const MAX_ROOTS: usize = 256;
/// Where Debian and Fedora, and what is made from them, keep all of them.
const SYSTEM: [&str; 2] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
];
const WAIT: Duration = Duration::from_secs(20);

const NOT_HTTPS: Problem = "\
The address must begin with https:// and must be complete, without a user, a
question mark or a \"#\".
With http://, anybody in your network can read the API key and what you play. If the
server has only that and you accept it, add --allow-plain-http to this command.";
const NOT_PLAIN: Problem = "\
--allow-plain-http is only for an address that begins with http://, and cannot be used
with --ca. Leave it out for https://, which is better.";
const NOT_PRIVATE: Problem = "\
Without encryption, only a server in your own network can be used. The address of this
one is not private, so the API key would go through the internet. Use https://.";
const NO_ADDRESS: Problem = "\
No usable IP address was found for this server. Check the name, or name the IP
address with --address.";
const NO_KEY: Problem = "\
There is no usable API key on standard input. Save the key in a private file and
add \"< KEYFILE\" to this command.";
const BAD_CA: Problem = "The file after --ca has no usable certificates in PEM format.";
const NO_ROOTS: Problem = "\
This computer's list of trusted certificates was not found. Install the package
ca-certificates, or name your own with --ca.";
pub(super) const EXISTS: Problem = "The account file exists already. Choose another name.";
const NOT_SAVED: Problem = "The account file could not be written. Nothing was saved.";
const NO_MODES: Problem = "\
This disk or user cannot close a file, so the API key would lie open. Choose
another folder, and do not run this as root. Nothing was saved.";
const MISSING: Problem = "The account file cannot be read. Check its name.";
const UNKNOWN: Problem = "This is no account file, or it is from another version.";
const PLAYER_RUNS: Problem = "\
A player is running, or one of its programs is. The API key is not opened then.
Stop the player itself, run this again, and start the player. Or use the source
service: see the player's guide.";
const BAD_URL: Problem = "\
This address cannot be used. The part after the name of the server may only have
letters, digits, \"_\", \"-\" and single slashes.";

pub(super) struct Account {
    url: String,
    address: IpAddr,
    /// Empty for those of the system.
    roots: Vec<Vec<u8>>,
    /// The owner agreed that everybody in the network can read the key.
    plain_http: bool,
    key: Zeroizing<String>,
}

/// Borrows the key, so that no copy is made that nobody wipes.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stored<'a> {
    version: u32,
    kind: &'a str,
    url: &'a str,
    address: IpAddr,
    roots: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    plain_http: bool,
    key: &'a str,
}

const KIND: &str = "audiobookshelf";

impl Account {
    /// Reads the key from standard input.
    pub(super) fn new(
        url: &str,
        address: Option<IpAddr>,
        ca: Option<&Path>,
        plain_http: bool,
    ) -> Result<Self, Problem> {
        // It would show the key while it is typed.
        if io::stdin().is_terminal() {
            return Err(NO_KEY);
        }
        let parsed = Url::parse(url).map_err(|_| NOT_HTTPS)?;
        if plain_http && (!url.starts_with("http://") || ca.is_some()) {
            return Err(NOT_PLAIN);
        }
        if !plain_http && !url.starts_with("https://") {
            return Err(NOT_HTTPS);
        }
        let origin = parsed.origin().ascii_serialization();
        let rule = |ip| {
            let rule = OriginRule::new(&origin, ip).map_err(|_| NO_ADDRESS)?;
            let fits = !plain_http || rule.allows_plain_http();
            fits.then_some(()).ok_or(NOT_PRIVATE)
        };
        let address = match address {
            Some(address) => address,
            // Only now. Later, the same address is used whatever the name means.
            None => {
                let found = parsed.socket_addrs(|| None).map_err(|_| NO_ADDRESS)?;
                let first = found.first().ok_or(NO_ADDRESS)?.ip();
                let mut found = found.iter().map(|found| found.ip());
                found.find(|ip| rule(*ip).is_ok()).unwrap_or(first)
            }
        };
        rule(address)?;
        let roots = match ca {
            Some(path) => {
                let roots = certificates(path, MAX_OWN).ok_or(BAD_CA)?;
                let bytes: usize = roots.iter().map(Vec::len).sum();
                if roots.is_empty() || bytes > MAX_OWN {
                    return Err(BAD_CA);
                }
                roots
            }
            None => Vec::new(),
        };
        Ok(Self {
            url: url.to_owned(),
            address,
            roots,
            plain_http,
            // Not through the buffer of `Stdin`, which nobody wipes.
            key: io::stdin()
                .as_fd()
                .try_clone_to_owned()
                .ok()
                .and_then(|input| read_key(File::from(input)))
                .ok_or(NO_KEY)?,
        })
    }

    pub(super) fn is_plain_http(&self) -> bool {
        self.plain_http
    }

    pub(super) fn address(&self) -> IpAddr {
        self.address
    }

    pub(super) fn client(&self) -> Result<Client, Problem> {
        let url = Url::parse(&self.url).map_err(|_| UNKNOWN)?;
        let origin = url.origin().ascii_serialization();
        let rule = OriginRule::new(&origin, self.address).map_err(|_| UNKNOWN)?;
        // It checks the address and the scheme itself, and so does the one below.
        if self.plain_http {
            if url.scheme() != "http" || !rule.allows_plain_http() {
                return Err(UNKNOWN);
            }
            let client = Client::authorize_plain_http(&self.url, rule, &self.key, WAIT);
            return client.map_err(|_| BAD_URL);
        }
        let system;
        let roots = if self.roots.is_empty() {
            let mut found = SYSTEM.iter();
            system = found
                .find_map(|path| certificates(Path::new(path), MAX_SYSTEM))
                .ok_or(NO_ROOTS)?;
            &system
        } else {
            &self.roots
        };
        let roots: Vec<&[u8]> = roots.iter().map(Vec::as_slice).collect();
        let trust = HttpsTrust::from_der(&roots).map_err(|_| NO_ROOTS)?;
        Client::authorize(&self.url, rule, trust, &self.key, WAIT).map_err(|_| BAD_URL)
    }

    /// Makes a file that nobody can open, not even its owner. Never replaces one.
    pub(super) fn save(&self, path: &Path) -> Result<(), Problem> {
        let stored = Stored {
            version: VERSION,
            kind: KIND,
            url: &self.url,
            address: self.address,
            roots: self.roots.iter().map(|der| STANDARD.encode(der)).collect(),
            plain_http: self.plain_http,
            key: &self.key,
        };
        // Never grows, which would leave a copy of the key behind.
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_FILE));
        serde_json::to_writer(&mut *bytes, &stored).map_err(|_| INTERNAL)?;
        if bytes.len() > MAX_FILE {
            return Err(NOT_SAVED);
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o0)
            .open(path)
            .map_err(|error| match error.kind() {
                io::ErrorKind::AlreadyExists => EXISTS,
                _ => NOT_SAVED,
            })?;
        // Before the key is in it. Some disks forget a mode, and nothing stops root.
        let shut = file.metadata().is_ok_and(|file| file.mode() & 0o7777 == 0)
            && File::open(path).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
        let result = if shut {
            let written = file.write_all(&bytes).and_then(|()| file.sync_all());
            written.map_err(|_| NOT_SAVED)
        } else {
            Err(NO_MODES)
        };
        if result.is_err() {
            let _ = std::fs::remove_file(path);
        }
        result
    }

    /// Not inside a runtime: see `current_user`.
    pub(super) fn open(path: &Path) -> Result<Self, Problem> {
        let owner = current_user().map_err(|_| INTERNAL)?;
        // Also keeps a player from starting. So no helper of one can run meanwhile
        // without the lock that this looks at.
        let _stopped = Stopped::new().map_err(|error| match error {
            "already_running" | "state_directory_not_ready" => PLAYER_RUNS,
            _ => NO_RUNTIME,
        })?;
        Self::read(path, owner)
    }

    /// Opens the file for a moment. Leaves it shut, unless it is no account file.
    fn read(path: &Path, owner: u32) -> Result<Self, Problem> {
        let (bytes, before) = read_shut(path, owner)?;
        Self::parse(&bytes).ok_or_else(|| {
            // Somebody else's, such as another key.
            let _ = std::fs::set_permissions(path, Permissions::from_mode(before));
            UNKNOWN
        })
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let stored: Stored = serde_json::from_slice(bytes).ok()?;
        if stored.version != VERSION || stored.kind != KIND {
            return None;
        }
        let roots = stored.roots.iter().map(|root| STANDARD.decode(root).ok());
        Some(Self {
            url: stored.url.to_owned(),
            address: stored.address,
            roots: roots.collect::<Option<_>>()?,
            plain_http: stored.plain_http,
            key: Zeroizing::new(stored.key.to_owned()),
        })
    }
}

/// Also returns the mode that it had.
fn read_shut(path: &Path, owner: u32) -> Result<(Zeroizing<Vec<u8>>, u32), Problem> {
    let found = std::fs::symlink_metadata(path).map_err(|_| MISSING)?;
    if !found.is_file() || found.uid() != owner {
        return Err(MISSING);
    }
    // Only what `save` makes, and what a killed command left. Never another file.
    let before = found.mode() & 0o7777;
    if before != 0 && before != 0o400 {
        return Err(UNKNOWN);
    }
    // An interrupt must not leave it open. There is only this thread yet.
    let mut signals = SigSet::empty();
    for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP] {
        signals.add(signal);
    }
    let before_this = signals.thread_swap_mask(SigmaskHow::SIG_BLOCK);
    let before_this = before_this.map_err(|_| INTERNAL)?;
    let _ = std::fs::set_permissions(path, Permissions::from_mode(0o400));
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path);
    let shut = std::fs::set_permissions(path, Permissions::from_mode(0o0));
    let _ = before_this.thread_set_mask();
    let file = opened.map_err(|_| MISSING)?;
    shut.map_err(|_| NO_MODES)?;
    let same = file
        .metadata()
        .is_ok_and(|now| (now.dev(), now.ino()) == (found.dev(), found.ino()));
    if !same {
        return Err(MISSING);
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_FILE + 2));
    // Cut off if it is too long, and then not understood.
    let read = file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes);
    read.map_err(|_| MISSING)?;
    Ok((bytes, before))
}

/// One line. Its form is checked again by the client.
fn read_key(source: impl Read) -> Option<Zeroizing<String>> {
    // Room for the end of the line, and to notice that there is more.
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_KEY + 5));
    source
        .take(MAX_KEY as u64 + 3)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    let text = text.strip_suffix('\r').unwrap_or(text);
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte);
    let usable = (1..=MAX_KEY).contains(&text.len()) && text.bytes().all(plain);
    usable.then(|| Zeroizing::new(text.to_owned()))
}

/// Those that can be used, in PEM. `None` if the file cannot be read.
fn certificates(path: &Path, limit: usize) -> Option<Vec<Vec<u8>>> {
    let mut pem = Vec::new();
    // PEM is a third larger than what it holds.
    let limit = limit as u64 * 2;
    let file = File::open(path).ok()?;
    file.take(limit + 1).read_to_end(&mut pem).ok()?;
    if pem.len() as u64 > limit {
        return None;
    }
    let found = CertificateDer::pem_slice_iter(&pem).flatten();
    // One old certificate that cannot be used must not spoil the others.
    let usable = found.filter(|der| webpki::anchor_from_trusted_cert(der).is_ok());
    let mut usable: Vec<_> = usable.map(|der| der.to_vec()).collect();
    // Debian adds those of the owner at the end, so if there are too many, the first go.
    Some(usable.split_off(usable.len().saturating_sub(MAX_ROOTS)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_player::Scratch;
    use std::{fs, os::unix::fs::symlink};

    fn account() -> Account {
        Account {
            url: "https://books.invalid/shelf".into(),
            address: [127, 0, 0, 1].into(),
            roots: vec![b"synthetic".to_vec()],
            plain_http: false,
            key: Zeroizing::new("synthetic-key".into()),
        }
    }

    #[test]
    fn a_saved_account_is_shut_before_and_after_it_is_read() {
        let scratch = Scratch::new();
        let owner = current_user().unwrap();
        let path = scratch.0.join("account");
        let mode = || fs::metadata(&path).unwrap().mode() & 0o7777;
        account().save(&path).unwrap();
        assert_eq!(mode(), 0);
        assert!(File::open(&path).is_err());
        assert_eq!(account().save(&path), Err(EXISTS));
        // The second mode is what a killed command leaves.
        for before in [0, 0o400] {
            fs::set_permissions(&path, Permissions::from_mode(before)).unwrap();
            let read = Account::read(&path, owner).ok().unwrap();
            assert_eq!(mode(), 0);
            assert_eq!(read.url, account().url);
            assert_eq!(read.address, account().address);
            assert_eq!(read.roots, account().roots);
            assert_eq!(*read.key, *account().key);
        }
        assert_eq!(Account::read(&path, owner + 1).err(), Some(MISSING));
    }

    #[test]
    fn of_too_many_certificates_the_last_stay() {
        let scratch = Scratch::new();
        let path = scratch.0.join("roots");
        let key = rcgen::KeyPair::generate().unwrap();
        let made: Vec<_> = (0..MAX_ROOTS + 2)
            .map(|_| {
                let names = vec!["books.invalid".to_owned()];
                let params = rcgen::CertificateParams::new(names).unwrap();
                params.self_signed(&key).unwrap()
            })
            .collect();
        let text: String = made
            .iter()
            .map(|made| {
                let der = STANDARD.encode(made.der());
                format!("-----BEGIN CERTIFICATE-----\n{der}\n-----END CERTIFICATE-----\n")
            })
            .collect();
        fs::write(&path, text).unwrap();
        let found = certificates(&path, MAX_SYSTEM).unwrap();
        assert_eq!(found.len(), MAX_ROOTS);
        assert_eq!(found.last().unwrap(), &made.last().unwrap().der().to_vec());
        assert_eq!(found[0], made[2].der().to_vec());
    }

    /// The address alone never turns encryption off, and neither does the mark.
    #[test]
    fn only_both_together_mean_plain_http() {
        let client = |url: &str, plain_http, address: [u8; 4]| {
            let account = Account {
                url: url.into(),
                address: address.into(),
                roots: Vec::new(),
                plain_http,
                key: Zeroizing::new("synthetic-key".into()),
            };
            account.client().map(drop).err()
        };
        let home = [192, 168, 1, 20];
        assert_eq!(client("http://books.invalid:13378", true, home), None);
        assert_eq!(client("http://books.invalid", true, [127, 0, 0, 1]), None);
        for (url, plain_http, address) in [
            ("http://books.invalid", false, home),
            ("https://books.invalid", true, home),
            ("http://books.invalid", true, [192, 0, 2, 1]),
            ("http://books.invalid", true, [100, 64, 0, 1]),
        ] {
            assert!(client(url, plain_http, address).is_some(), "{url}");
            if plain_http {
                assert_eq!(client(url, plain_http, address), Some(UNKNOWN));
            }
        }
        // What an account with https looks like has not changed.
        let scratch = Scratch::new();
        let path = scratch.0.join("account");
        account().save(&path).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("plain"));
    }

    #[test]
    fn other_files_keep_their_mode() {
        let scratch = Scratch::new();
        let owner = current_user().unwrap();
        let letter = scratch.0.join("letter");
        fs::write(&letter, "something else").unwrap();
        symlink(&letter, scratch.0.join("link")).unwrap();
        // The second one is read, as a killed command could have left it.
        for mode in [0o644, 0o400] {
            fs::set_permissions(&letter, Permissions::from_mode(mode)).unwrap();
            assert_eq!(Account::read(&letter, owner).err(), Some(UNKNOWN));
            assert_eq!(fs::metadata(&letter).unwrap().mode() & 0o7777, mode);
        }
        assert_eq!(
            Account::read(&scratch.0.join("link"), owner).err(),
            Some(MISSING)
        );
        assert_eq!(fs::metadata(&letter).unwrap().mode() & 0o7777, 0o400);
        assert!(Account::parse(b"something else").is_none());
    }

    #[test]
    fn a_key_is_one_plain_line() {
        let key = |text: &str| read_key(text.as_bytes()).map(|key| key.to_string());
        for text in ["a.b-c", "a.b-c\n", "a.b-c\r\n"] {
            assert_eq!(key(text).as_deref(), Some("a.b-c"));
        }
        for text in ["", "\n", "a b", "a\nb", "a\n\n", "\u{e9}"] {
            assert_eq!(key(text), None, "{text:?}");
        }
        assert!(key(&"x".repeat(MAX_KEY)).is_some());
        assert!(key(&"x".repeat(MAX_KEY + 1)).is_none());
        assert!(key(&"x".repeat(MAX_KEY * 2)).is_none());
    }
}
