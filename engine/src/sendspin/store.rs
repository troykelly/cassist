// SPDX-License-Identifier: Apache-2.0
//! The keys, pairings and permissions of Sendspin, in one private file beside the key of the
//! engine. It is replaced as a whole, so the old or the new state is there, never a mixture.
//!
//! **It never writes over what it cannot read, and never makes a new key where one was:** with a
//! new key, the engine is a stranger to every device that was paired. Whether one was there is
//! told by a [`Mark`] in the ordinary settings, since a lost file cannot tell it. It names the key
//! of the engine at that time: with another one, the owner has begun anew, and need not say so a
//! second time. The order is always: first the key is safe on the disk, then the mark, and only
//! then the key is used. So a power cut can leave a key without a mark, but never a mark without a
//! key.
//!
//! One thing cannot be told: if somebody puts back old settings from a time before the key, and the
//! file is lost as well, that looks like the very first start.
//!
//! Every change blocks on the disk. Keep it off threads for sound and for the network.

#[cfg(test)]
mod tests;

use super::{
    pairing::sentinel,
    rules::Trust,
    wire::{Id, Raw, Secret, Text},
};
use crate::local_player::{read_private_file, replace_private_file};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use nix::{
    errno::Errno,
    fcntl::AtFlags,
    sys::stat::{fstatat, SFlag},
    unistd::{fsync, unlinkat, UnlinkatFlags},
};
use serde::{
    de::{Error as _, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::os::fd::OwnedFd;
use zeroize::Zeroizing;

const FILE: &str = "sendspin.json";
const TEMPORARY: &str = "sendspin.tmp";
/// Of this file, whose word for updates is `sendspin`. The tools for releases read this line. A new
/// field, or a new word in an old one, needs a higher number.
const VERSION: u64 = 1;
/// The only limit for the number of devices: about a thousand.
const MAX_FILE: usize = 256 * 1024;
/// Servers that one client of ours remembers. At least 5 are demanded (§11.2).
const MAX_SERVERS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// What it holds makes no sense here. Nothing was changed.
    Damaged,
    /// Nobody could look into it: a disk that fails, wrong rights, or somebody else's file. That
    /// says nothing about what it holds. Nothing was changed.
    NotReached,
    /// A later version of Cassist has written it. Nothing was changed.
    Newer,
    /// It cannot be told whether the change would survive a power cut. In memory, it did not
    /// happen.
    NotSaved,
    /// There is no room for more. Nothing was changed.
    Full,
    /// A key that must never stand there, such as the one that everybody knows. Saved, it would
    /// make the whole file count as damaged at the next start. Nothing was changed.
    Refused,
    /// There is one already.
    Exists,
    /// No such client of ours.
    Unknown,
    /// The engine has no key of its own that can be read. Until it has, no first key is made here,
    /// and none is used for the first time.
    NoEngineKey,
}

impl<'de, const N: usize> Deserialize<'de> for Raw<N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Zeroizing::new(String::deserialize(deserializer)?);
        let bytes = URL_SAFE_NO_PAD.decode(&*text).map(Zeroizing::new);
        let bytes = bytes
            .ok()
            .and_then(|bytes| bytes.as_slice().try_into().ok());
        bytes.map(Self).ok_or(D::Error::custom("no key"))
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Raw::deserialize(deserializer).map(|raw| Self(raw.0))
    }
}

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self)
    }
}

/// A device that the owner of our server has allowed or paired.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub id: Id,
    /// As it last called itself, for lists while it is away.
    pub name: Text,
    pub permit: Permit,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Permit {
    /// Without a pairing. The input needs a yes of its own.
    Approved { source: bool },
    /// With the key of the pairing.
    Paired(Secret),
}

/// A client of ours, for other servers: one for each input and output of that kind.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Own {
    /// The lasting id of the input or the output that it belongs to.
    pub line: String,
    /// Private. The id of the client is its public side.
    pub key: Secret,
    /// Whoever knows it can pair, at any time.
    pub pairing_psk: Secret,
    /// The one that was used last stands last.
    pub servers: Vec<Server>,
    /// The server that played here last. It need not be paired.
    pub last_playback: Option<Id>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub id: Id,
    pub name: Text,
    pub psk: Secret,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Content {
    /// Stays the first field: see [`version_of`].
    version: u64,
    /// Private, of our server.
    key: Secret,
    devices: Vec<Device>,
    own: Vec<Own>,
}

impl Content {
    /// A copy with room for one more of each, so that no list has to move and leave its old memory
    /// with keys in it. Some copies stay all the same, for example where one was taken out.
    fn with_room(&self) -> Self {
        fn copy<T: Clone>(all: &[T]) -> Vec<T> {
            let mut copy = Vec::with_capacity(all.len() + 1);
            copy.extend_from_slice(all);
            copy
        }
        let mut content = Self {
            version: self.version,
            key: self.key.clone(),
            devices: copy(&self.devices),
            own: copy(&self.own),
        };
        for own in &mut content.own {
            own.servers = copy(&own.servers);
        }
        content
    }

    /// What only a fault can write.
    fn is_sound(&self) -> bool {
        fn differ<T: Ord>(mut all: Vec<T>) -> bool {
            all.sort_unstable();
            all.windows(2).all(|two| two[0] != two[1])
        }
        let open = sentinel();
        let devices = self.devices.iter();
        differ(devices.clone().map(|device| device.id).collect())
            && devices
                .clone()
                .all(|device| !matches!(&device.permit, Permit::Paired(key) if *key == open))
            && differ(self.own.iter().map(|own| own.line.as_str()).collect())
            // Two with one key would be one client, and a server would throw one of them out.
            // Compared where they are, as copies in a list would not be wiped.
            && (self.own.iter().enumerate())
                .all(|(place, own)| self.own[place + 1..].iter().all(|other| own.key != other.key))
            && self.own.iter().all(|own| {
                own.pairing_psk != open
                    && own.key != self.key
                    && own.servers.len() <= MAX_SERVERS
                    && differ(own.servers.iter().map(|server| server.id).collect())
                    && own.servers.iter().all(|server| server.psk != open)
            })
    }
}

pub struct Store {
    folder: OwnedFd,
    owner: u32,
    content: Content,
    /// The last save failed, perhaps only at its last step. So the disk can hold something else
    /// than the memory, and the next change is written even if it seems to change nothing.
    is_unsure: bool,
}

/// The public fingerprint of the key of the engine.
pub type Fingerprint = [u8; 32];

/// What the ordinary settings say about a key of Sendspin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// They were read, and there never was one.
    None,
    /// There was one, beside this key of the engine.
    Of(Fingerprint),
    /// They are not readable, or were lost once and begun anew, so nobody knows.
    Unknown,
}

/// What lies in the folder.
pub enum Found {
    Store(Store),
    /// It is there, but the mark is not, or it names another key of the engine.
    Unmarked(Unmarked),
    /// Nothing, and there never was with this key of the engine: the first one can be made.
    Never(Folder),
    /// Nothing, but there was a key, or nobody knows. Only the owner can say that a new one is to
    /// be made: every device has to be paired again then.
    Lost(Folder),
}

/// A store whose mark has to be written before it is used.
pub struct Unmarked(Store);

impl Unmarked {
    /// Only after the mark would survive a power cut.
    pub fn marked(self) -> Store {
        self.0
    }
}

/// A folder without a store.
pub struct Folder {
    folder: OwnedFd,
    owner: u32,
}

impl Folder {
    /// Makes the store, with this private key for our server. It is safe on the disk after that.
    /// Fails if a file has come since the folder was looked at, such as one that somebody put back.
    /// Only one that comes in the very moment of this call would still be replaced.
    pub fn create(self, key: Secret) -> Result<Unmarked, Error> {
        match read_private_file(&self.folder, FILE, self.owner, MAX_FILE) {
            Ok(None) => {}
            Ok(Some(_)) | Err(()) => return Err(Error::Exists),
        }
        let content = Content {
            version: VERSION,
            key,
            devices: Vec::new(),
            own: Vec::new(),
        };
        let mut store = Store {
            folder: self.folder,
            owner: self.owner,
            content,
            is_unsure: true,
        };
        store.make_sure()?;
        Ok(Unmarked(store))
    }
}

/// The folder must be private, and used by nobody else for `sendspin.json` and `sendspin.tmp`.
/// **Only one store for a folder,** under the lock of the state folder: of two, the later one would
/// bring back what the other has removed. `engine` is the key of the engine, once it is read and
/// safe on the disk.
pub fn open(
    folder: OwnedFd,
    owner: u32,
    mark: Mark,
    engine: Option<Fingerprint>,
) -> Result<Found, Error> {
    remove_leftover(&folder, owner);
    let bytes = read_private_file(&folder, FILE, owner, MAX_FILE);
    let bytes = bytes.map_err(|()| Error::NotReached)?;
    let Some(bytes) = bytes else {
        let empty = Folder { folder, owner };
        let engine = engine.ok_or(Error::NoEngineKey)?;
        return Ok(match mark {
            Mark::None => Found::Never(empty),
            Mark::Of(other) if other != engine => Found::Never(empty),
            Mark::Of(_) | Mark::Unknown => Found::Lost(empty),
        });
    };
    // First only the version: a later one can look quite different, and be too long for this one.
    if version_of(&bytes).is_some_and(|version| version > VERSION) {
        return Err(Error::Newer);
    }
    if bytes.len() > MAX_FILE {
        return Err(Error::Damaged);
    }
    let content = serde_json::from_slice::<Content>(&bytes)
        .ok()
        .filter(|content| content.version == VERSION && content.is_sound())
        .ok_or(Error::Damaged)?;
    let mut store = Store {
        folder,
        owner,
        content,
        // Whoever wrote it may not have come to the end. So the first change is written in any case.
        is_unsure: true,
    };
    let is_marked = match (mark, engine) {
        // Without a mark that is known, the key goes on, since it is there. Nothing has to be
        // written then: "unknown" protects it as well as a name.
        (Mark::Unknown, _) => true,
        // It was in use, and nobody can say now what a new mark should name. The music plays on.
        (Mark::Of(_), None) => true,
        // It was never used, as the mark comes first. A device that is paired with it now would
        // have a key that nothing protects.
        (Mark::None, None) => return Err(Error::NoEngineKey),
        (Mark::None, Some(_)) => false,
        (Mark::Of(marked), Some(engine)) => marked == engine,
    };
    if is_marked {
        return Ok(Found::Store(store));
    }
    // It can be there, and still be lost by a power cut. So it is written once more, as the mark must
    // never come before the key.
    store.make_sure()?;
    Ok(Found::Unmarked(Unmarked(store)))
}

/// The version, which always stands first, also if the end of the file is missing.
fn version_of(bytes: &[u8]) -> Option<u64> {
    struct First<'a>(&'a mut Option<u64>);
    impl<'de> Visitor<'de> for First<'_> {
        type Value = ();

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<(), A::Error> {
            if fields.next_key::<String>()?.as_deref() == Some("version") {
                *self.0 = Some(fields.next_value()?);
            }
            Ok(())
        }
    }
    let mut version = None;
    // It ends with an error after the first field. That one is all that is wanted.
    let _ = serde_json::Deserializer::from_slice(bytes).deserialize_map(First(&mut version));
    version
}

/// Deletes all keys of Sendspin, for an owner whose computer or disk was stolen: whoever has them
/// could pass for this engine, or for its devices. Every device has to be paired again. Also for a
/// file that is damaged or newer, and fine if there is none.
///
/// Before that, no [`Store`] of this folder may be left, or its next change would bring all back.
/// And only after that, the engine may get its new key: in the other order, a cut between the two
/// would let the stolen keys go on in silence. It is safe on the disk when this returns. The
/// blocks of the disk are not wiped.
///
/// It goes by the two names alone: a link of that name goes too, but never what it points to. If one
/// cannot be deleted, the other one still goes.
pub fn destroy(folder: &OwnedFd) -> Result<(), Error> {
    let gone = [FILE, TEMPORARY].map(|name| {
        let result = unlinkat(folder, name, UnlinkatFlags::NoRemoveDir);
        matches!(result, Ok(()) | Err(Errno::ENOENT))
    });
    let is_safe = fsync(folder).is_ok();
    (is_safe && gone == [true; 2])
        .then_some(())
        .ok_or(Error::NotSaved)
}

/// Removes what a crash has left behind, with all keys in it. Only an ordinary private file of this
/// user can be that. Anything else is not ours: it stays, and the next save refuses it. Nothing here
/// stops the opening, as the keys can still be read.
fn remove_leftover(folder: &OwnedFd, owner: u32) {
    let Ok(stat) = fstatat(folder, TEMPORARY, AtFlags::AT_SYMLINK_NOFOLLOW) else {
        return;
    };
    let is_file = stat.st_mode & SFlag::S_IFMT.bits() == SFlag::S_IFREG.bits();
    if is_file && stat.st_uid == owner && stat.st_mode & 0o077 == 0 {
        let _ = unlinkat(folder, TEMPORARY, UnlinkatFlags::NoRemoveDir);
    }
}

impl Store {
    fn save(&self, content: &Content) -> Result<(), Error> {
        // Never grows, which would leave a copy of a secret behind.
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_FILE));
        let mut room = Room(&mut bytes);
        serde_json::to_writer(&mut room, content).map_err(|_| Error::Full)?;
        let saved = replace_private_file(&self.folder, TEMPORARY, FILE, self.owner, &bytes);
        #[cfg(test)]
        if tests::FAILS_AT_THE_END.get() {
            return Err(Error::NotSaved);
        }
        saved.map_err(|()| Error::NotSaved)
    }

    /// Writes what is in memory, if the disk may hold something else.
    fn make_sure(&mut self) -> Result<(), Error> {
        if self.is_unsure {
            self.save(&self.content)?;
            self.is_unsure = false;
        }
        Ok(())
    }

    /// All or nothing. What changes nothing is not written.
    fn change<T>(
        &mut self,
        change: impl FnOnce(&mut Content) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut content = self.content.with_room();
        let result = change(&mut content)?;
        if !content.is_sound() {
            return Err(Error::Refused);
        }
        if content != self.content || self.is_unsure {
            self.is_unsure = true;
            self.save(&content)?;
            self.is_unsure = false;
            self.content = content;
        }
        Ok(result)
    }

    /// The private key of our server.
    pub fn key(&self) -> &Secret {
        &self.content.key
    }

    pub fn devices(&self) -> &[Device] {
        &self.content.devices
    }

    fn device(&self, id: Id) -> Option<&Device> {
        self.devices().iter().find(|device| device.id == id)
    }

    pub fn trust(&self, id: Id) -> Trust {
        match self.device(id).map(|device| &device.permit) {
            None => Trust::Unknown,
            Some(Permit::Approved { source }) => Trust::Approved { source: *source },
            Some(Permit::Paired(_)) => Trust::Paired,
        }
    }

    /// The key of the pairing with a device.
    pub fn psk(&self, id: Id) -> Option<&Secret> {
        match &self.device(id)?.permit {
            Permit::Paired(key) => Some(key),
            Permit::Approved { .. } => None,
        }
    }

    /// The owner allows a device without a pairing. One that is paired stays paired: that is
    /// more, and must never become less by this.
    pub fn approve(&mut self, id: Id, name: Text, source: bool) -> Result<(), Error> {
        self.change(|content| {
            let permit = Permit::Approved { source };
            match content.devices.iter_mut().find(|device| device.id == id) {
                Some(device) if matches!(device.permit, Permit::Paired(_)) => {}
                Some(device) => *device = Device { id, name, permit },
                None => content.devices.push(Device { id, name, permit }),
            }
            Ok(())
        })
    }

    /// A pairing takes the place of an older one, and of a permission without one (§11.4).
    pub fn pair(&mut self, id: Id, name: Text, key: Secret) -> Result<(), Error> {
        self.change(|content| {
            let permit = Permit::Paired(key);
            match content.devices.iter_mut().find(|device| device.id == id) {
                Some(device) => *device = Device { id, name, permit },
                None => content.devices.push(Device { id, name, permit }),
            }
            Ok(())
        })
    }

    /// Takes the permission and the pairing away. Nothing happens if there is none.
    pub fn forget(&mut self, id: Id) -> Result<(), Error> {
        self.change(|content| {
            content.devices.retain(|device| device.id != id);
            Ok(())
        })
    }

    /// A device calls itself something else now.
    pub fn rename(&mut self, id: Id, name: Text) -> Result<(), Error> {
        self.change(|content| {
            for device in &mut content.devices {
                if device.id == id {
                    device.name = name.clone();
                }
            }
            Ok(())
        })
    }

    pub fn own(&self, line: &str) -> Option<&Own> {
        self.content.own.iter().find(|own| own.line == line)
    }

    pub fn all_own(&self) -> &[Own] {
        &self.content.own
    }

    /// Makes a client of ours for this input or output.
    pub fn add_own(&mut self, line: &str, key: Secret, pairing_psk: Secret) -> Result<(), Error> {
        self.change(|content| {
            if content.own.iter().any(|own| own.line == line) {
                return Err(Error::Exists);
            }
            content.own.push(Own {
                line: line.to_owned(),
                key,
                pairing_psk,
                servers: Vec::new(),
                last_playback: None,
            });
            Ok(())
        })
    }

    pub fn remove_own(&mut self, line: &str) -> Result<(), Error> {
        self.change(|content| {
            content.own.retain(|own| own.line != line);
            Ok(())
        })
    }

    fn change_own<T>(
        &mut self,
        line: &str,
        change: impl FnOnce(&mut Own) -> T,
    ) -> Result<T, Error> {
        self.change(|content| {
            let own = content.own.iter_mut().find(|own| own.line == line);
            own.map(change).ok_or(Error::Unknown)
        })
    }

    /// Stores a pairing with a server. If there is no room, the one that was not used for the
    /// longest time goes, but never one that is connected: `open` names those. Gives the one that
    /// went.
    pub fn pair_own(
        &mut self,
        line: &str,
        server: Server,
        open: &[Id],
    ) -> Result<Option<Id>, Error> {
        let evicted = self.change_own(line, |own| {
            own.servers.retain(|one| one.id != server.id);
            let mut evicted = None;
            if own.servers.len() >= MAX_SERVERS {
                let place = own.servers.iter().position(|one| !open.contains(&one.id));
                // Whoever lets servers in has to let in fewer than that (§11.2).
                let place = place.ok_or(Error::Full)?;
                evicted = Some(own.servers.remove(place).id);
            }
            own.servers.push(server);
            Ok(evicted)
        });
        evicted?
    }

    pub fn unpair_own(&mut self, line: &str, server: Id) -> Result<(), Error> {
        self.change_own(line, |own| own.servers.retain(|one| one.id != server))
    }

    /// A server has connected with its pairing. Written only if another one was used last, so with
    /// one server only once after each start. A failure must not keep the server out.
    pub fn used_own(&mut self, line: &str, server: Id) -> Result<(), Error> {
        self.change_own(line, |own| {
            if let Some(place) = own.servers.iter().position(|one| one.id == server) {
                own.servers[place..].rotate_left(1);
            }
        })
    }

    pub fn played_own(&mut self, line: &str, server: Id) -> Result<(), Error> {
        self.change_own(line, |own| own.last_playback = Some(server))
    }
}

/// Refuses whatever would need more memory than there is.
struct Room<'a>(&'a mut Vec<u8>);

impl std::io::Write for Room<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.0.capacity() - self.0.len() || bytes.len() + self.0.len() > MAX_FILE {
            return Err(std::io::ErrorKind::StorageFull.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
