// SPDX-License-Identifier: Apache-2.0
//! The file that `player backup` makes: the key, its certificate and the pairings.
//!
//! It holds the private key, so nothing here has a derived `Debug`, and the content
//! is wiped after use. The checksum finds damage, not a change on purpose.

pub(super) mod command;
pub(super) mod restore;
mod source;
pub(crate) mod spool;
pub(crate) use crate::guard::stopped;
pub(super) mod target;

use super::identity::Exported;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const MAGIC: &[u8; 22] = b"cassist-player-backup\n";
const VERSION: u32 = 1;
const DIGEST: usize = 32;
/// The name, the version, the time and three lengths. Only the name and the version
/// keep their place in every later version.
const HEAD: usize = MAGIC.len() + 4 + 8 + 3 * 4;
/// More than a key, a certificate and all pairings can take.
pub(super) const MAX_FILE: usize = 128 * 1024;

const DAMAGED: &str = "backup_file_damaged";

pub(crate) struct Archive {
    /// When it was made, in Unix seconds.
    pub(crate) time: u64,
    pub(crate) content: Exported,
}

impl Archive {
    pub(crate) fn encode(&self) -> Result<Zeroizing<Vec<u8>>, &'static str> {
        let none = Zeroizing::default();
        let parts: [&[u8]; 3] = [
            &self.content.key,
            &self.content.certificate,
            self.content.pairings.as_ref().unwrap_or(&none),
        ];
        let length = HEAD + parts.iter().map(|part| part.len()).sum::<usize>() + DIGEST;
        if length > MAX_FILE {
            return Err("internal");
        }
        // Never grows, which would leave a copy of the key behind.
        let mut bytes = Zeroizing::new(Vec::with_capacity(length));
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION.to_be_bytes());
        bytes.extend_from_slice(&self.time.to_be_bytes());
        for part in parts {
            let length = u32::try_from(part.len()).map_err(|_| "internal")?;
            bytes.extend_from_slice(&length.to_be_bytes());
        }
        for part in parts {
            bytes.extend_from_slice(part);
        }
        let digest = Sha256::digest(&*bytes);
        bytes.extend_from_slice(&digest);
        Ok(bytes)
    }

    /// Also returns the checksum, which tells one backup from another.
    pub(super) fn decode(bytes: &[u8]) -> Result<(Self, [u8; DIGEST]), &'static str> {
        let Some(rest) = bytes.strip_prefix(MAGIC) else {
            // Cut in the middle of the name, or something else.
            let is_cut = !bytes.is_empty() && MAGIC.starts_with(bytes);
            return Err(if is_cut {
                DAMAGED
            } else {
                "backup_file_unknown"
            });
        };
        let (version, _) = rest.split_first_chunk().ok_or(DAMAGED)?;
        if u32::from_be_bytes(*version) != VERSION {
            return Err("backup_file_newer");
        }
        let (sealed, digest) = bytes.split_last_chunk::<DIGEST>().ok_or(DAMAGED)?;
        if sealed.len() < HEAD || Sha256::digest(sealed).as_slice() != digest {
            return Err(DAMAGED);
        }
        let (head, mut rest) = sealed.split_at(HEAD);
        let (numbers, _) = head[MAGIC.len() + 4..].as_chunks::<4>();
        let numbers: Vec<_> = numbers
            .iter()
            .map(|part| u32::from_be_bytes(*part))
            .collect();
        let [high, low, lengths @ ..] = numbers.as_slice() else {
            return Err(DAMAGED);
        };
        let mut parts = Vec::with_capacity(lengths.len());
        for length in lengths {
            let length = usize::try_from(*length).map_err(|_| DAMAGED)?;
            let (part, after) = rest.split_at_checked(length).ok_or(DAMAGED)?;
            parts.push(part);
            rest = after;
        }
        let ([key, certificate, pairings], []) = (parts.as_slice(), rest) else {
            return Err(DAMAGED);
        };
        let archive = Self {
            time: (u64::from(*high) << 32) | u64::from(*low),
            content: Exported {
                key: Zeroizing::new(key.to_vec()),
                certificate: certificate.to_vec(),
                pairings: (!pairings.is_empty()).then(|| Zeroizing::new(pairings.to_vec())),
            },
        };
        Ok((archive, *digest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(pairings: Option<&[u8]>) -> Archive {
        Archive {
            time: 1_782_864_000,
            content: Exported {
                key: Zeroizing::new(b"synthetic key".to_vec()),
                certificate: b"synthetic certificate".to_vec(),
                pairings: pairings.map(|bytes| Zeroizing::new(bytes.to_vec())),
            },
        }
    }

    #[test]
    fn gives_back_what_it_was_made_of() {
        for pairings in [None, Some(&b"synthetic pairings"[..])] {
            let made = archive(pairings);
            let bytes = made.encode().unwrap();
            let (found, id) = Archive::decode(&bytes).unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(found.time, made.time);
            assert!(found.content.key == made.content.key);
            assert_eq!(found.content.certificate, made.content.certificate);
            assert!(found.content.pairings == made.content.pairings);
            assert!(bytes.ends_with(&id));
        }
    }

    #[test]
    fn refuses_every_damaged_or_cut_file() {
        let bytes = archive(Some(b"synthetic pairings")).encode().unwrap();
        for at in 0..bytes.len() {
            let mut damaged = bytes.to_vec();
            damaged[at] ^= 1;
            assert!(Archive::decode(&damaged).is_err(), "{at}");
            assert!(Archive::decode(&bytes[..at]).is_err(), "{at}");
        }
        assert!(Archive::decode(&[&bytes[..], b"x"].concat()).is_err());
        let error = |bytes: &[u8]| Archive::decode(bytes).err();
        assert_eq!(
            error(b"another file, not one of ours"),
            Some("backup_file_unknown")
        );
        assert_eq!(error(b"short"), Some("backup_file_unknown"));
        assert_eq!(error(&MAGIC[..5]), Some(DAMAGED));
        // A newer format is not called damage.
        let mut newer = bytes.to_vec();
        newer[MAGIC.len() + 3] = 2;
        assert_eq!(error(&newer), Some("backup_file_newer"));
        // Nothing after the number has to look like today.
        let other = [&MAGIC[..], &7_u32.to_be_bytes(), b"anything"].concat();
        assert_eq!(error(&other), Some("backup_file_newer"));
    }
}
