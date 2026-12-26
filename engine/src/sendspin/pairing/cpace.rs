// SPDX-License-Identifier: Apache-2.0
//! The cryptography of pairing: CPACE-X25519-SHA512 of draft-irtf-cfrg-cpace-21, between a server
//! that begins and a client that answers, and the sealing of §11.12.
//!
//! **The code of a pairing is short, so nothing here may take longer for one code than for
//! another:** no branch and no index depends on it. The arithmetic comes from `crypto-bigint`
//! and `curve25519-dalek`, which promise that for what is used here.

#[cfg(test)]
mod tests;

use super::{
    super::wire::{client::Suite, Raw, Secret},
    Crypto, Proof, Sealed, Side,
};
use crypto_bigint::{const_monty_params, modular::ConstMontyForm, U256};
use curve25519_dalek::MontgomeryPoint;
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, CHACHA20_POLY1305},
    hmac,
};
use sha2::{Digest, Sha256, Sha512};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// The names of both sides, as the specification sets them.
const SERVER: &[u8] = b"server";
const CLIENT: &[u8] = b"client";
/// Of the curve and its hash, in the draft.
const NAME: &[u8] = b"CPace255";
const NAME_ISK: &[u8] = b"CPace255_ISK";
/// How many bytes SHA-512 takes at once.
const HASH_BLOCK: usize = 128;

const_monty_params!(
    Prime,
    U256,
    "7fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffed",
    "2^255 - 19, the field of Curve25519."
);
type Field = ConstMontyForm<Prime, { U256::LIMBS }>;

/// Half of the curve's A, which is 486,662.
const HALF_A: Field = Field::new(&U256::from_u32(243_331));
/// The prime less 2: to this power, a number becomes its inverse.
const TO_INVERSE: U256 =
    U256::from_be_hex("7fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeb");
/// Half of the prime less 1: to this power, a square becomes 1 and any other number -1.
const TO_SIGN: U256 =
    U256::from_be_hex("3ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff6");

/// Puts the length before each part. All of ours are shorter than 128 bytes, so it is one byte.
fn with_lengths(parts: &[&[u8]]) -> Zeroizing<Vec<u8>> {
    // At its full length from the beginning, as growing would leave a part of the code behind.
    let length = parts.iter().map(|part| part.len() + 1).sum();
    let mut all = Zeroizing::new(Vec::with_capacity(length));
    for part in parts {
        debug_assert!(part.len() < 128);
        all.push(part.len() as u8);
        all.extend_from_slice(part);
    }
    all
}

/// The point of the curve that belongs to a code (the draft, 8.2). Whoever does not know the code
/// does not know the point.
fn generator(code: &[u8], context: &[u8], sid: &[u8]) -> Zeroizing<[u8; 32]> {
    // The code fills the first block of the hash alone, together with the name.
    let padding = (HASH_BLOCK - 1).saturating_sub(code.len() + 1 + NAME.len() + 1);
    let zeros = [0; HASH_BLOCK];
    let text = with_lengths(&[NAME, code, &zeros[..padding], context, sid]);
    let hash = Zeroizing::new(<[u8; 64]>::from(Sha512::digest(&*text)));
    let mut number = Zeroizing::new([0; 32]);
    number.copy_from_slice(&hash[..32]);
    number[31] &= 0x7f;
    to_curve(&number)
}

/// Elligator 2 for Curve25519 (RFC 9380, 6.7.1, and the draft, A.5), only the first coordinate.
///
/// Neither special case of the general map can occur here: `1 + 2 r^2` is never 0, because -1/2 is
/// no square in this field, and the curve has no point with `y = 0` but that at 0, which `v` never
/// is. So `sign` is 1 or -1.
fn to_curve(number: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    let one = Field::ONE;
    let r = Field::new(&U256::from_le_slice(number));
    let a = HALF_A.add(&HALF_A);
    let square = r.square();
    let below = one.add(&square.add(&square));
    let v = a.neg().mul(&below.pow(&TO_INVERSE));
    // v^3 + A v^2 + v
    let right = v.square().add(&a.mul(&v)).add(&one).mul(&v);
    let sign = right.pow(&TO_SIGN);
    // v if it is a square, and else -v - A, without a branch.
    let x = sign.mul(&v).sub(&one.sub(&sign).mul(&HALF_A));
    let mut bytes = Zeroizing::new([0; 32]);
    bytes.copy_from_slice(x.retrieve().to_le_bytes().as_ref());
    bytes
}

/// X25519. `None` for a point of a small group, which would make the result known to all.
fn multiply(scalar: &[u8; 32], point: &[u8; 32]) -> Option<Zeroizing<[u8; 32]>> {
    let result = MontgomeryPoint(*point).mul_clamped(*scalar);
    let result = Zeroizing::new(result.to_bytes());
    let is_zero: bool = result.ct_eq(&[0; 32]).into();
    (!is_zero).then_some(result)
}

/// The key that both sides have in the end.
fn intermediate_key(
    sid: &[u8],
    shared: &[u8; 32],
    server: &[u8],
    client: &[u8],
) -> Zeroizing<[u8; 64]> {
    let hash = Sha512::new()
        .chain_update(&*with_lengths(&[NAME_ISK, sid, shared]))
        .chain_update(server)
        .chain_update(client);
    Zeroizing::new(hash.finalize().into())
}

/// The real one, for a connection with these ciphers.
#[derive(Clone, Copy, Debug)]
pub struct Cpace(pub Suite);

/// A secret number of our own, and what came from the code with it.
pub struct Run {
    sid: Vec<u8>,
    scalar: Zeroizing<[u8; 32]>,
    share: [u8; 32],
}

impl Run {
    fn new(scalar: Zeroizing<[u8; 32]>, point: &[u8; 32], sid: &[u8]) -> Self {
        // Never of a small group: the map above does not give such a point, except for an input
        // that nobody can find. Then all would be zero, and the other side refuses it.
        let share = multiply(&scalar, point).map_or([0; 32], |share| *share);
        let sid = sid.to_vec();
        Self { sid, scalar, share }
    }
}

impl Cpace {
    fn cipher(self, what: Sealed, sid: &[u8], key: &[u8; 64]) -> LessSafeKey {
        let label: &[u8] = match what {
            Sealed::Psk => b"sendspin-pair-psk-wrap-v1",
            Sealed::Nonce => b"sendspin-pair-nonce-wrap-v1",
        };
        let hash = Sha256::new()
            .chain_update(label)
            .chain_update(sid)
            .chain_update(key);
        let key = Zeroizing::new(<[u8; 32]>::from(hash.finalize()));
        let algorithm = match self.0 {
            Suite::ChaChaPoly => &CHACHA20_POLY1305,
            Suite::AesGcm => &AES_256_GCM,
        };
        let key = UnboundKey::new(algorithm, &*key).expect("both ciphers take 32 bytes");
        LessSafeKey::new(key)
    }
}

/// Always the same, as each key seals one thing only.
fn nonce() -> Nonce {
    Nonce::assume_unique_for_key([0; 12])
}

impl Crypto for Cpace {
    type Run = Run;

    fn random(&mut self) -> Zeroizing<[u8; 32]> {
        let mut bytes = Zeroizing::new([0; 32]);
        // Without it nothing here is safe, and Linux always has it once it has started.
        getrandom::fill(&mut *bytes).expect("the system gives random numbers");
        bytes
    }

    fn begin(&mut self, code: &[u8], sid: &[u8]) -> (Run, Raw<32>) {
        let run = Run::new(self.random(), &generator(code, b"", sid), sid);
        let share = Raw(run.share);
        (run, share)
    }

    fn finish(&self, run: Run, side: Side, theirs: Raw<32>) -> Option<Proof> {
        let shared = multiply(&run.scalar, &theirs.0)?;
        let (server, client) = match side {
            Side::Server => (&run.share, &theirs.0),
            Side::Client => (&theirs.0, &run.share),
        };
        let server = with_lengths(&[server, SERVER]);
        let client = with_lengths(&[client, CLIENT]);
        let key = intermediate_key(&run.sid, &shared, &server, &client);
        let hash = Sha512::new()
            .chain_update(b"CPaceMac")
            .chain_update(&run.sid)
            .chain_update(key.as_slice());
        let mac = Zeroizing::new(<[u8; 64]>::from(hash.finalize()));
        let mac = hmac::Key::new(hmac::HMAC_SHA512, &*mac);
        let tag = |of: &[u8]| {
            let mut tag = [0; 64];
            tag.copy_from_slice(hmac::sign(&mac, of).as_ref());
            Raw(tag)
        };
        Some(Proof {
            server_tag: tag(&server),
            client_tag: tag(&client),
            key,
        })
    }

    fn seal(&self, what: Sealed, sid: &[u8], key: &[u8; 64], open: &[u8; 32]) -> Raw<48> {
        let mut sealed = [0; 48];
        let (text, tag) = sealed.split_at_mut(32);
        text.copy_from_slice(open);
        let cipher = self.cipher(what, sid, key);
        let made = cipher
            .seal_in_place_separate_tag(nonce(), Aad::empty(), text)
            .expect("32 bytes are not too many");
        tag.copy_from_slice(made.as_ref());
        Raw(sealed)
    }

    fn unseal(&self, what: Sealed, sid: &[u8], key: &[u8; 64], sealed: Raw<48>) -> Option<Secret> {
        let mut bytes = Zeroizing::new(sealed.0);
        let cipher = self.cipher(what, sid, key);
        let open = cipher
            .open_in_place(nonce(), Aad::empty(), bytes.as_mut_slice())
            .ok()?;
        (&*open).try_into().ok().map(Secret)
    }
}
