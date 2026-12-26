// SPDX-License-Identifier: Apache-2.0
//! The encryption of a connection (§7): Noise KKpsk2, always begun by the server. The only place
//! that knows the crate `snow`.
//!
//! `snow` keeps keys in memory that it does not wipe. What is here is wiped.

#[cfg(test)]
mod tests;

use super::{
    pairing::sentinel,
    wire::{
        client::Suite,
        server::{is_key_answer, KeyChoice, KeyKind, KEY_ANSWER},
        Id, Raw, Secret,
    },
};
use curve25519_dalek::MontgomeryPoint;
use sha2::{Digest, Sha256};
use snow::{
    params::{CipherChoice, DHChoice, HashChoice},
    resolvers::{BoxedCryptoResolver, CryptoResolver, DefaultResolver, RingResolver},
    types::{Cipher, Dh, Hash, Random},
    Builder, HandshakeState, TransportState,
};
use zeroize::Zeroize;

/// The most bytes of a message of Noise.
pub const MAX_MESSAGE: usize = 65_535;
/// The seal at the end of each.
const TAG: usize = 16;
/// The place of the pre-shared key: at the end of the second message.
const PSK: usize = 2;

/// Something does not fit. Close the connection without a word (§7.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Broken;

impl From<snow::Error> for Broken {
    fn from(_: snow::Error) -> Self {
        Self
    }
}

type Result<T> = std::result::Result<T, Broken>;

/// The lasting key of a client or a server.
#[derive(Clone)]
pub struct Identity {
    private: Secret,
    id: Id,
}

impl Identity {
    pub fn new(private: Secret) -> Self {
        let id = Raw(MontgomeryPoint::mul_base_clamped(private.0).to_bytes());
        Self { private, id }
    }

    /// The public side.
    pub fn id(&self) -> Id {
        self.id
    }
}

/// How a key is named without telling it (§7.4).
pub fn key_id(psk: &Secret) -> Raw<32> {
    let hash = Sha256::new()
        .chain_update(b"sendspin-psk-id-v1")
        .chain_update(psk.0);
    Raw(hash.finalize().into())
}

/// A key, and what it is meant as.
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub kind: KeyKind,
    pub psk: Secret,
}

impl Key {
    /// The one that everybody knows.
    pub fn open() -> Self {
        Self {
            kind: KeyKind::Sentinel,
            psk: sentinel(),
        }
    }
}

/// The ciphers and the hash of `ring`, which the engine has anyway. `ring` has no lasting keys
/// for X25519, so that comes from `curve25519-dalek`.
struct Resolver;

impl CryptoResolver for Resolver {
    fn resolve_rng(&self) -> Option<Box<dyn Random>> {
        RingResolver.resolve_rng()
    }

    fn resolve_dh(&self, choice: &DHChoice) -> Option<Box<dyn Dh>> {
        DefaultResolver.resolve_dh(choice)
    }

    fn resolve_hash(&self, choice: &HashChoice) -> Option<Box<dyn Hash>> {
        RingResolver.resolve_hash(choice)
    }

    fn resolve_cipher(&self, choice: &CipherChoice) -> Option<Box<dyn Cipher>> {
        RingResolver.resolve_cipher(choice)
    }
}

fn builder(suite: Suite) -> Result<Builder<'static>> {
    let name = match suite {
        Suite::ChaChaPoly => "Noise_KKpsk2_25519_ChaChaPoly_SHA256",
        Suite::AesGcm => "Noise_KKpsk2_25519_AESGCM_SHA256",
    };
    let params = name.parse().map_err(|_| Broken)?;
    let resolver: BoxedCryptoResolver = Box::new(Resolver);
    Ok(Builder::with_resolver(params, resolver))
}

/// The prologue of the first handshake: the exact bytes of both messages in the clear. For a new
/// one on the same connection, it is the hash of the last one.
pub fn prologue(client_init: &[u8], server_init: &[u8]) -> Vec<u8> {
    [client_init, server_init].concat()
}

/// Enough for a handshake: a public key, a short text and a seal.
const ROOM: usize = 1_024;

/// A handshake that a server has begun.
pub struct Begun {
    state: HandshakeState,
    suite: Suite,
    /// Whether a client that does not know the key may go on without it. Only so in the first
    /// handshake of a connection.
    may_fall_back: bool,
    kind: KeyKind,
}

/// How a handshake ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Both sides have the key.
    Matched,
    /// The client is who it says, but does not know the key: it lost the pairing, for example.
    /// The connection is as one without a pairing. Never remove a pairing for this alone (§7.5).
    KeyUnknown,
}

/// Begins a handshake as a server. Gives the first message.
pub fn begin(
    suite: Suite,
    ours: &Identity,
    theirs: Id,
    key: &Key,
    prologue: &[u8],
    is_first: bool,
) -> Result<(Begun, Vec<u8>)> {
    let mut state = builder(suite)?
        .local_private_key(&ours.private.0)?
        .remote_public_key(&theirs.0)?
        .prologue(prologue)?
        .build_initiator()?;
    state.set_psk(PSK, &key.psk.0)?;
    let choice = KeyChoice {
        psk_id: key_id(&key.psk),
        psk_category: key.kind,
    };
    let mut message = vec![0; ROOM];
    let length = state.write_message(&choice.bytes(), &mut message)?;
    message.truncate(length);
    let begun = Begun {
        state,
        suite,
        may_fall_back: is_first && key.kind != KeyKind::Sentinel,
        kind: key.kind,
    };
    Ok((begun, message))
}

impl Begun {
    /// Takes the answer of the client.
    pub fn finish(mut self, message: &[u8]) -> Result<(Session, Outcome)> {
        let mut inside = [0; ROOM];
        if message.len() > ROOM {
            return Err(Broken);
        }
        let mut outcome = Outcome::Matched;
        let length = match self.state.read_message(message, &mut inside) {
            Ok(length) => length,
            Err(_) if self.may_fall_back => {
                outcome = Outcome::KeyUnknown;
                self.kind = KeyKind::Sentinel;
                self.state.set_psk(PSK, &sentinel().0)?;
                self.state.read_message(message, &mut inside)?
            }
            Err(_) => return Err(Broken),
        };
        if !is_key_answer(&inside[..length]) {
            return Err(Broken);
        }
        Ok((Session::new(self.state, self.suite, self.kind)?, outcome))
    }
}

/// Answers a handshake as a client. `find` looks for a key by its kind and name; the open one
/// needs no search. Gives the second message.
pub fn answer(
    suite: Suite,
    ours: &Identity,
    theirs: Id,
    prologue: &[u8],
    is_first: bool,
    message: &[u8],
    find: impl FnOnce(KeyKind, Raw<32>) -> Option<Secret>,
) -> Result<(Session, Vec<u8>)> {
    let mut state = builder(suite)?
        .local_private_key(&ours.private.0)?
        .remote_public_key(&theirs.0)?
        .prologue(prologue)?
        .build_responder()?;
    let mut inside = [0; ROOM];
    if message.len() > ROOM {
        return Err(Broken);
    }
    let length = state.read_message(message, &mut inside)?;
    let choice = KeyChoice::from_bytes(&inside[..length]).map_err(|_| Broken)?;
    let open = Key::open();
    let found = if choice.psk_category == KeyKind::Sentinel {
        (choice.psk_id == key_id(&open.psk)).then_some(open)
    } else {
        find(choice.psk_category, choice.psk_id).map(|psk| Key {
            kind: choice.psk_category,
            psk,
        })
    };
    // The server learns from this that its key is not known here (§7.5).
    let key = found.or_else(|| is_first.then(Key::open)).ok_or(Broken)?;
    state.set_psk(PSK, &key.psk.0)?;
    let mut message = vec![0; ROOM];
    let length = state.write_message(KEY_ANSWER, &mut message)?;
    message.truncate(length);
    Ok((Session::new(state, suite, key.kind)?, message))
}

/// An encrypted connection.
pub struct Session {
    transport: TransportState,
    suite: Suite,
    kind: KeyKind,
    hash: [u8; 32],
    /// What is encrypted next, in one piece.
    plain: Vec<u8>,
}

impl Session {
    fn new(state: HandshakeState, suite: Suite, kind: KeyKind) -> Result<Self> {
        let hash = state.get_handshake_hash().try_into().map_err(|_| Broken)?;
        Ok(Self {
            transport: state.into_transport_mode()?,
            suite,
            kind,
            hash,
            plain: Vec::new(),
        })
    }

    pub fn suite(&self) -> Suite {
        self.suite
    }

    /// The key that fitted.
    pub fn kind(&self) -> KeyKind {
        self.kind
    }

    /// Two connections never have the same. It goes into pairings, and is the prologue of the
    /// next handshake.
    pub fn hash(&self) -> [u8; 32] {
        self.hash
    }

    /// Encrypts one piece into `sealed`, whose room is used again. `is_secret` wipes the copy
    /// that this needs.
    pub fn seal(
        &mut self,
        head: &[u8],
        data: &[u8],
        is_secret: bool,
        sealed: &mut Vec<u8>,
    ) -> Result<()> {
        self.plain.clear();
        // Before anything is copied, as growing would leave a part of it behind.
        self.plain.reserve(head.len() + data.len());
        self.plain.extend_from_slice(head);
        self.plain.extend_from_slice(data);
        sealed.resize(self.plain.len() + TAG, 0);
        let written = self.transport.write_message(&self.plain, sealed);
        if is_secret {
            self.plain.zeroize();
        }
        sealed.truncate(written?);
        Ok(())
    }

    /// Decrypts one message into `plain`, whose room is used again. After a failure the
    /// connection has to be closed.
    pub fn open(&mut self, sealed: &[u8], plain: &mut Vec<u8>) -> Result<()> {
        if !(TAG..=MAX_MESSAGE).contains(&sealed.len()) {
            return Err(Broken);
        }
        plain.resize(sealed.len() - TAG, 0);
        let length = self.transport.read_message(sealed, plain)?;
        plain.truncate(length);
        Ok(())
    }
}
