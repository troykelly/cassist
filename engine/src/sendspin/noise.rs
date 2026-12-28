// SPDX-License-Identifier: Apache-2.0
//! The encryption of a connection (§7): Noise KKpsk2, always begun by the server. The only place
//! that knows the crate `snow`.
//!
//! The private keys, lasting and new, are wiped when they are dropped. The arithmetic can leave
//! copies on the stack, and `snow` and `ring` do not wipe what they work out from them, such as the
//! keys of the ciphers.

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
    resolvers::{BoxedCryptoResolver, CryptoResolver, RingResolver},
    types::{Cipher, Dh, Hash, Random},
    Builder, HandshakeState, TransportState,
};
use zeroize::{Zeroize, Zeroizing};

/// The most bytes of a message of Noise.
pub const MAX_MESSAGE: usize = 65_535;
/// The seal at the end of each.
const TAG: usize = 16;
/// The place of the pre-shared key: at the end of the second message.
const PSK: usize = 2;

/// How many messages may go under one key. For AES-GCM a careful limit: the standard (NIST SP
/// 800-38D, 8.3) demands it only for numbers that are not simply counted, and ours are. Noise asks
/// for less than 2^56 bytes, and so many of the longest messages are 2^48. At 200 messages in a
/// second it lasts for 248 days.
const MOST_AES: u64 = 1 << 32;
/// `snow` stops there itself, as the last number has another purpose in Noise.
const MOST_CHACHA: u64 = u64::MAX;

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

/// X25519 as `snow` wants it, but with private keys that are wiped when dropped.
#[derive(Default)]
struct X25519 {
    private: Zeroizing<[u8; 32]>,
    public: [u8; 32],
}

impl X25519 {
    fn work_out_public(&mut self) {
        self.public = MontgomeryPoint::mul_base_clamped(*self.private).to_bytes();
    }
}

impl Dh for X25519 {
    fn name(&self) -> &'static str {
        "25519"
    }

    fn pub_len(&self) -> usize {
        32
    }

    fn priv_len(&self) -> usize {
        32
    }

    fn set(&mut self, private: &[u8]) {
        self.private.copy_from_slice(private);
        self.work_out_public();
    }

    fn generate(&mut self, random: &mut dyn Random) -> std::result::Result<(), snow::Error> {
        random.try_fill_bytes(&mut *self.private)?;
        self.work_out_public();
        Ok(())
    }

    fn pubkey(&self) -> &[u8] {
        &self.public
    }

    fn privkey(&self) -> &[u8] {
        &*self.private
    }

    /// `snow` can give more room than the key needs.
    fn dh(&self, public: &[u8], out: &mut [u8]) -> std::result::Result<(), snow::Error> {
        let public = public.first_chunk().ok_or(snow::Error::Dh)?;
        let shared = MontgomeryPoint(*public).mul_clamped(*self.private);
        let shared = Zeroizing::new(shared.to_bytes());
        let out = out.first_chunk_mut().ok_or(snow::Error::Dh)?;
        *out = *shared;
        Ok(())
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
        match choice {
            DHChoice::Curve25519 => Some(Box::<X25519>::default()),
            _ => None,
        }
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

/// What came before a handshake.
#[derive(Clone, Copy, Debug)]
pub enum Before<'a> {
    /// The first one of a connection: the exact bytes of both messages in the clear. Only here a
    /// client that does not know the key may go on without it.
    Clear {
        client_init: &'a [u8],
        server_init: &'a [u8],
    },
    /// A new one on the same connection: the [`hash`](Session::hash) of the last one.
    Handshake { hash: [u8; 32] },
}

impl Before<'_> {
    fn prologue(self) -> Vec<u8> {
        match self {
            Self::Clear {
                client_init,
                server_init,
            } => [client_init, server_init].concat(),
            Self::Handshake { hash } => hash.to_vec(),
        }
    }

    fn may_fall_back(self) -> bool {
        matches!(self, Self::Clear { .. })
    }
}

/// The keys that a client of ours has, besides the open one.
#[derive(Clone, Copy)]
pub struct Known<'a> {
    pub pairing: Option<&'a Secret>,
    /// Each with the server that it was made with.
    pub servers: &'a [(Id, &'a Secret)],
}

impl Known<'_> {
    /// The key that a server means. `None` if it is not known here. An error if it was made with
    /// another server than this one: that is no lost pairing, so there must be no going on without
    /// one either (§7.4).
    fn find(&self, server: Id, choice: &KeyChoice) -> Result<Option<Key>> {
        let fits = |psk: &Secret| key_id(psk) == choice.psk_id;
        let kind = choice.psk_category;
        let psk = match kind {
            KeyKind::Sentinel => Some(sentinel()).filter(fits),
            KeyKind::Pairing => self.pairing.filter(|psk| fits(psk)).cloned(),
            KeyKind::LongTerm => {
                let mut found = self.servers.iter().filter(|(_, psk)| fits(psk)).peekable();
                let is_known = found.peek().is_some();
                let ours = found.find(|(id, _)| *id == server);
                if is_known && ours.is_none() {
                    return Err(Broken);
                }
                ours.map(|(_, psk)| (*psk).clone())
            }
        };
        Ok(psk.map(|psk| Key { kind, psk }))
    }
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
    before: Before,
) -> Result<(Begun, Vec<u8>)> {
    let mut state = builder(suite)?
        .local_private_key(&ours.private.0)?
        .remote_public_key(&theirs.0)?
        .prologue(&before.prologue())?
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
        may_fall_back: before.may_fall_back() && key.kind != KeyKind::Sentinel,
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

/// Answers a handshake as a client. Gives the second message.
///
/// **The server has proven nothing yet when this returns.** Its first message can be an old one that
/// somebody plays again, if both messages in the clear were the same. So before a message of the
/// server has been opened with the new [`Session`], nothing may follow from it: no other server
/// loses its place, and the pairing does not count as used.
pub fn answer(
    suite: Suite,
    ours: &Identity,
    theirs: Id,
    before: Before,
    message: &[u8],
    known: &Known,
) -> Result<(Session, Vec<u8>)> {
    let mut state = builder(suite)?
        .local_private_key(&ours.private.0)?
        .remote_public_key(&theirs.0)?
        .prologue(&before.prologue())?
        .build_responder()?;
    let mut inside = [0; ROOM];
    if message.len() > ROOM {
        return Err(Broken);
    }
    let length = state.read_message(message, &mut inside)?;
    let choice = KeyChoice::from_bytes(&inside[..length]).map_err(|_| Broken)?;
    let key = match known.find(theirs, &choice)? {
        Some(key) => key,
        // The server learns from this that its key is not known here (§7.5).
        None if before.may_fall_back() => Key::open(),
        None => return Err(Broken),
    };
    state.set_psk(PSK, &key.psk.0)?;
    let mut message = vec![0; ROOM];
    let length = state.write_message(KEY_ANSWER, &mut message)?;
    message.truncate(length);
    Ok((Session::new(state, suite, key.kind)?, message))
}

/// An encrypted connection.
pub struct Session {
    /// Gone after the first failure, and its keys with it.
    transport: Option<TransportState>,
    /// How many messages may go in each direction.
    most: u64,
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
            transport: Some(state.into_transport_mode()?),
            most: match suite {
                Suite::AesGcm => MOST_AES,
                Suite::ChaChaPoly => MOST_CHACHA,
            },
            suite,
            kind,
            hash,
            plain: Vec::new(),
        })
    }

    /// Whether it is time for a new handshake, which a server can begin at any moment (§7.8). Long
    /// before the last message that these keys may be used for.
    pub fn wants_new_keys(&self) -> bool {
        self.transport.as_ref().is_some_and(|transport| {
            transport.sending_nonce().max(transport.receiving_nonce()) >= self.most / 2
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
    /// that this needs. After any failure nothing works any more, in both directions: the connection
    /// has to be closed.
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
        let result = match &mut self.transport {
            Some(transport) if transport.sending_nonce() < self.most => {
                transport.write_message(&self.plain, sealed)
            }
            _ => Err(snow::Error::Input),
        };
        if is_secret {
            self.plain.zeroize();
        }
        sealed.truncate(*result.as_ref().unwrap_or(&0));
        self.keep_if(result.is_ok())
    }

    /// Decrypts one message into `plain`, whose room is used again. After any failure `plain` is
    /// empty and wiped, and nothing works any more, in both directions: the connection has to be
    /// closed.
    pub fn open(&mut self, sealed: &[u8], plain: &mut Vec<u8>) -> Result<()> {
        // With room for the seal, too: with less, `snow` decrypts in a new piece of memory each time,
        // copies the result, and does not wipe it.
        let room = sealed.len().min(MAX_MESSAGE);
        if plain.capacity() < room {
            // Growing would leave the message before in the old place.
            plain.zeroize();
        }
        plain.resize(room, 0);
        let result = match &mut self.transport {
            // `snow` also refuses what is too short or too long.
            Some(transport) if transport.receiving_nonce() < self.most => {
                transport.read_message(sealed, plain)
            }
            _ => Err(snow::Error::Input),
        };
        match result {
            Ok(length) => plain.truncate(length),
            Err(_) => plain.zeroize(),
        }
        self.keep_if(result.is_ok())
    }

    /// After a failure the keys go: `snow` would try the next message with the same number, as if
    /// nothing had happened.
    fn keep_if(&mut self, is_good: bool) -> Result<()> {
        if is_good {
            return Ok(());
        }
        self.transport = None;
        self.plain.zeroize();
        Err(Broken)
    }
}
