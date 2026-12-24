// SPDX-License-Identifier: Apache-2.0
//! Everything that must survive a restart, in one private file. It is replaced as a
//! whole, so the old or the new state is there, never a mixture.

use super::problem::Code;
use crate::local_player::{read_private_file, replace_private_file};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{de::Error as _, Deserialize, Deserializer, Serialize, Serializer};
use std::{collections::BTreeMap, fmt, net::IpAddr, os::fd::OwnedFd};
use zeroize::Zeroizing;

const FILE: &str = "web.json";
const TEMPORARY: &str = "web.tmp";
const MAX_FILE: usize = 256 * 1024;
const VERSION: u32 = 1;

/// Text that is never shown, not even by `Debug`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Hidden(Zeroizing<String>);

impl Hidden {
    pub(super) fn show(&self) -> &str {
        &self.0
    }
}

impl From<String> for Hidden {
    fn from(text: String) -> Self {
        Self(Zeroizing::new(text))
    }
}

impl fmt::Debug for Hidden {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Serialize for Hidden {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Hidden {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::from)
    }
}

/// A private key, in base64 in the file.
#[derive(Clone, Default)]
pub(super) struct Key(pub(super) Zeroizing<Vec<u8>>);

impl Serialize for Key {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&Zeroizing::new(STANDARD.encode(&*self.0)))
    }
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Hidden::deserialize(deserializer)?;
        let bytes = STANDARD.decode(text.show());
        let bytes = bytes.map_err(|_| D::Error::custom("invalid key"))?;
        Ok(Self(Zeroizing::new(bytes)))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Dns,
    Http,
}

/// Values for the fields of a provider.
pub(super) type Values = BTreeMap<String, Hidden>;

/// What the owner chose.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Settings {
    pub(super) name: String,
    pub(super) method: Method,
    /// Only for `dns` or `write_address`.
    pub(super) provider: Option<String>,
    pub(super) values: Values,
    pub(super) write_address: bool,
    pub(super) authority: Authority,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Authority {
    pub(super) directory: String,
    /// In PEM, for an authority at home. Otherwise, those of this computer are trusted.
    pub(super) root: Option<String>,
    /// A customer number and its secret, which some authorities want.
    pub(super) customer: Option<(String, Hidden)>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Account {
    pub(super) directory: String,
    pub(super) key: Key,
    /// `None` until the authority has answered.
    pub(super) url: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Order {
    pub(super) url: String,
    pub(super) key: Key,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub(super) struct RenewalInfo {
    pub(super) start: u64,
    pub(super) end: u64,
    /// When to ask again. Not stored, so a start asks once.
    #[serde(skip)]
    pub(super) check: u64,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Certificate {
    pub(super) name: String,
    pub(super) directory: String,
    #[serde(with = "chain")]
    pub(super) chain: Vec<Vec<u8>>,
    pub(super) key: Key,
    pub(super) from: u64,
    pub(super) until: u64,
    pub(super) issued: u64,
    pub(super) renewal: Option<RenewalInfo>,
}

/// A DNS record that this engine wrote.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Record {
    pub(super) name: String,
    pub(super) kind: Kind,
    pub(super) value: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) enum Kind {
    #[serde(rename = "TXT")]
    Txt,
    A,
    #[serde(rename = "AAAA")]
    Aaaa,
    #[serde(rename = "CNAME")]
    Cname,
}

impl Kind {
    pub(super) fn word(self) -> &'static str {
        match self {
            Self::Txt => "TXT",
            Self::A => "A",
            Self::Aaaa => "AAAA",
            Self::Cname => "CNAME",
        }
    }

    pub(super) fn of(address: IpAddr) -> Self {
        match address {
            IpAddr::V4(_) => Self::A,
            IpAddr::V6(_) => Self::Aaaa,
        }
    }
}

/// The address record of the name.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Address {
    pub(super) record: Record,
    /// The number that the provider gave it.
    pub(super) number: Option<String>,
    pub(super) is_written: bool,
    /// The owner had made the same one already. That one is never removed.
    pub(super) is_owners: bool,
}

/// A record to remove, with what is needed for that, also after the owner chose
/// something else.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Leftover {
    /// Ours, not that of the provider.
    pub(super) id: String,
    pub(super) record: Record,
    pub(super) number: Option<String>,
    pub(super) provider: String,
    pub(super) values: Values,
    /// Nobody heard whether it was written, so it may still appear.
    pub(super) is_unsure: bool,
    pub(super) failures: u32,
    /// Those of them that were an answer.
    pub(super) refusals: u32,
    pub(super) next: u64,
}

/// A record that is still there, and that only the owner can remove now.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Left {
    pub(super) id: String,
    pub(super) record: Record,
    pub(super) number: Option<String>,
    pub(super) provider: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Failures {
    pub(super) count: u32,
    /// The word of the last problem.
    pub(super) code: Option<String>,
    pub(super) next: u64,
    /// Until then, a server asked to be left alone.
    pub(super) blocked: u64,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Stored {
    version: u32,
    pub(super) settings: Option<Settings>,
    pub(super) account: Option<Account>,
    pub(super) order: Option<Order>,
    pub(super) certificate: Option<Certificate>,
    pub(super) leftovers: Vec<Leftover>,
    pub(super) left_behind: Vec<Left>,
    pub(super) address: Option<Address>,
    /// Of the certificate.
    pub(super) failures: Failures,
    pub(super) address_failures: Failures,
    /// What somebody else wrote for this name.
    pub(super) conflict: Option<Record>,
    /// Until then, the DNS provider asked to be left alone.
    pub(super) provider_blocked: u64,
    /// Nobody knows yet whether these settings work.
    pub(super) is_new: bool,
}

mod chain {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        chain: &[Vec<u8>],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(chain.iter().map(|der| STANDARD.encode(der)))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Vec<u8>>, D::Error> {
        let texts = Vec::<String>::deserialize(deserializer)?;
        let chain = texts.iter().map(|text| STANDARD.decode(text));
        chain
            .collect::<Result<_, _>>()
            .map_err(|_| D::Error::custom("invalid certificate"))
    }
}

pub(super) struct Store {
    folder: OwnedFd,
    owner: u32,
    /// As if the computer lost its power before the next save after so many. Says so to
    /// everybody who looks here.
    #[cfg(test)]
    pub(super) dies_after: Option<(usize, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
}

impl Store {
    /// The folder must be private, and used by nobody else.
    pub(super) fn new(folder: OwnedFd, owner: u32) -> Self {
        Self {
            folder,
            owner,
            #[cfg(test)]
            dies_after: None,
        }
    }

    pub(super) fn load(&self) -> Result<Stored, Code> {
        let bytes = read_private_file(&self.folder, FILE, self.owner, MAX_FILE);
        match bytes.map_err(|()| Code::SettingsLost)? {
            None => Ok(Stored::default()),
            Some(bytes) => serde_json::from_slice::<Stored>(&bytes)
                .ok()
                .filter(|stored| stored.version == VERSION)
                .ok_or(Code::SettingsLost),
        }
    }

    /// Returns only once this would survive a power cut.
    pub(super) fn save(&mut self, stored: &mut Stored) -> Result<(), Code> {
        #[cfg(test)]
        if let Some((left, is_dead)) = &mut self.dies_after {
            if *left == 0 {
                is_dead.store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(Code::NotSaved);
            }
            *left -= 1;
        }
        stored.version = VERSION;
        // Never grows, which would leave a copy of a secret behind.
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_FILE));
        serde_json::to_writer(&mut *bytes, stored).map_err(|_| Code::NotSaved)?;
        if bytes.len() > MAX_FILE {
            return Err(Code::NotSaved);
        }
        replace_private_file(&self.folder, TEMPORARY, FILE, self.owner, &bytes)
            .map_err(|()| Code::NotSaved)
    }
}
