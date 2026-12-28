// SPDX-License-Identifier: Apache-2.0
//! Pairing (§11): both sides as state machines, without network, clock or cryptography of their
//! own. Times are microseconds of [`RawTime`](crate::io::RawTime).
//!
//! What a [`Fault`] means here: close the connection without a word, and store nothing.

mod client;
pub mod cpace;
mod server;
#[cfg(test)]
mod tests;
pub mod token;

pub use client::{holds_output, Client, ClientStep, Window};
pub use server::{Server, ServerStep};

use super::wire::{
    pair::{CodeFormat, Method},
    server::KeyKind,
    Fault, Raw, Secret,
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// Rounds with one code, on both sides.
const MAX_ROUNDS: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Server,
    Client,
}

/// What both sides know after a run of the PAKE, if they had the same code.
pub struct Proof {
    pub server_tag: Raw<64>,
    pub client_tag: Raw<64>,
    pub key: Zeroizing<[u8; 64]>,
}

/// The cryptography of pairing (§11.11, §11.12).
pub trait Crypto {
    /// One run: a secret number of our own, what came from the code, and the `sid` of the run, so
    /// that the end cannot get another one than the beginning.
    type Run;

    fn random(&mut self) -> Zeroizing<[u8; 32]>;
    /// Gives what the other side has to get, too.
    fn begin(&mut self, code: &[u8], sid: &[u8]) -> (Self::Run, Raw<32>);
    /// `None` for a share that no honest side sends.
    fn finish(&self, run: Self::Run, side: Side, theirs: Raw<32>) -> Option<Proof>;
    fn seal(&self, what: Sealed, sid: &[u8], key: &[u8; 64], open: &[u8; 32]) -> Raw<48>;
    /// `None` if it was not sealed with this key.
    fn unseal(&self, what: Sealed, sid: &[u8], key: &[u8; 64], sealed: Raw<48>) -> Option<Secret>;
}

/// Each of the two has a label of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sealed {
    Psk,
    Nonce,
}

/// The connection on which somebody pairs.
#[derive(Clone, Copy, Debug)]
pub struct Channel {
    /// The hash of the last Noise handshake. Two connections never have the same, so somebody in
    /// between cannot pass a pairing on.
    pub hash: [u8; 32],
    /// How many pairings the server has asked for since then, this one included.
    pub index: u32,
    /// The kind of key that fitted in that handshake.
    pub key: KeyKind,
}

impl Channel {
    /// Whether this way belongs to this connection. The pairing PSK hands the new key over as it
    /// is, so it must never be used where anybody could be at the other end (§11.5).
    fn fits(&self, method: Method) -> bool {
        match self.key {
            KeyKind::Pairing => method == Method::Psk,
            KeyKind::Sentinel => method != Method::Psk,
            KeyKind::LongTerm => false,
        }
    }

    fn sid(&self, round: u32) -> Vec<u8> {
        let mut sid = b"sendspin-pair-pake-v1".to_vec();
        sid.extend(self.hash);
        sid.extend(self.index.to_be_bytes());
        sid.extend(round.to_be_bytes());
        sid
    }

    /// The code that a device shows for this pairing, as both sides work it out.
    fn code(&self, format: CodeFormat, nonce_a: &[u8; 32], nonce_b: &[u8; 32]) -> Code {
        let digest = Sha256::new()
            .chain_update(b"sendspin-pairing-code-derive-v1")
            .chain_update(self.hash)
            .chain_update(nonce_a)
            .chain_update(nonce_b)
            .finalize();
        let digest = Zeroizing::new(<[u8; 32]>::from(digest));
        Code(Zeroizing::new(match format {
            CodeFormat::QrCode => digest[..24].to_vec(),
            // The whole digest as one number, modulo a million.
            CodeFormat::Digits => {
                let rest = digest.iter().fold(0_u64, |rest, byte| {
                    (rest << 8 | u64::from(*byte)) % 1_000_000
                });
                format!("{rest:06}").into_bytes()
            }
        }))
    }
}

/// A code, as it goes into the PAKE: digits as text, or the 24 bytes of a picture.
#[derive(Clone)]
pub struct Code(Zeroizing<Vec<u8>>);

impl Code {
    /// What somebody typed. Spaces and hyphens do not count. `None` if it cannot be the code.
    pub fn typed(method: Method, text: &str) -> Option<Self> {
        // With all its room from the beginning, as growing would leave digits behind.
        let mut digits = Zeroizing::new(Vec::with_capacity(9));
        let typed = text.bytes().filter(|byte| !matches!(byte, b' ' | b'-'));
        digits.extend(typed.take(9));
        let length = match method {
            Method::DynamicCode => 6,
            Method::StaticCode => 8,
            Method::Psk => return None,
        };
        (digits.len() == length && digits.iter().all(u8::is_ascii_digit)).then_some(Self(digits))
    }

    /// What was read from a picture.
    pub fn seen(bytes: [u8; 24]) -> Self {
        Self(Zeroizing::new(bytes.to_vec()))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    fn is(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl std::fmt::Debug for Code {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Code(..)")
    }
}

/// What a client promises before it knows anything of the server.
fn commitment(nonce_b: &[u8; 32]) -> Raw<32> {
    let hash = Sha256::new()
        .chain_update(b"sendspin-pair-commit-v1")
        .chain_update(nonce_b);
    Raw(hash.finalize().into())
}

fn is_same<const N: usize>(one: &Raw<N>, other: &Raw<N>) -> bool {
    one.0.ct_eq(&other.0).into()
}

/// The key that everybody knows, for connections without a pairing (§7.4).
pub fn sentinel() -> Secret {
    Secret(Sha256::digest(b"sendspin-sentinel-psk-v1").into())
}

type Result<T> = std::result::Result<T, Fault>;
