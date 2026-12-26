// SPDX-License-Identifier: Apache-2.0
//! Encryption for str0m and its DTLS, by ring, which the engine uses for TLS already.
//! Their own choices would add a second C library, or many more packages.
//!
//! ring has no bare AES. Three things need it: the oldest cipher of SRTP, which every
//! implementation must have (RFC 8827, section 6.5), the keys of SRTP (RFC 3711, section
//! 4.3), and record numbers in DTLS 1.3.

use aes::{
    cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit},
    Aes128, Aes256,
};
use dimpl::{
    crypto::{
        Aad, ActiveKeyExchange, Buf, Cipher, CryptoProvider as DtlsCrypto, Dtls12CipherSuite,
        Dtls13CipherSuite, HashAlgorithm, HashContext, HashProvider, HmacProvider, KeyProvider,
        NamedGroup, Nonce, SecureRandom, SignatureAlgorithm, SignatureVerifier, SigningKey,
        SupportedDtls12CipherSuite, SupportedDtls13CipherSuite, SupportedKxGroup, TmpBuf,
    },
    CryptoError as DtlsError, CryptoOperation as Operation,
};
use ring::{
    aead::{self, LessSafeKey, UnboundKey, AES_128_GCM, AES_256_GCM},
    agreement, digest, hmac,
    rand::{SecureRandom as _, SystemRandom},
    signature::{self, EcdsaKeyPair, UnparsedPublicKey},
};
use std::{
    fmt,
    sync::{Arc, OnceLock},
    time::Instant,
};
use str0m::{
    config::DtlsVersion,
    crypto::{
        dtls::{DtlsCert, DtlsImplError, DtlsInstance, DtlsOutput, DtlsProvider, ProtocolVersion},
        AeadAes128GcmCipher, AeadAes256GcmCipher, Aes128CmSha1_80Cipher, CryptoError,
        CryptoProvider, Sha1HmacProvider, Sha1Provider, Sha256Provider, SrtpProvider,
        SupportedAeadAes128Gcm, SupportedAeadAes256Gcm, SupportedAes128CmSha1_80,
    },
};
use x509_parser::{
    oid_registry::{OID_EC_P256, OID_KEY_TYPE_EC_PUBLIC_KEY, OID_NIST_EC_P384},
    parse_x509_certificate,
};

const TAG: usize = 16;
/// Far below the 1500 bytes of a network, for tunnels.
const DTLS_MTU: usize = 1_200;

/// Everything here is without state: str0m asks for `'static` parts.
#[derive(Debug)]
struct Ring;

pub(super) fn provider() -> CryptoProvider {
    CryptoProvider {
        srtp_provider: &Ring,
        sha1_hmac_provider: &Ring,
        sha1_provider: &Ring,
        sha256_provider: &Ring,
        dtls_provider: &Ring,
    }
}

fn digest_into<const N: usize>(algorithm: &'static digest::Algorithm, data: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(digest::digest(algorithm, data).as_ref());
    out
}

impl Sha1Provider for Ring {
    fn sha1(&self, data: &[u8]) -> [u8; 20] {
        digest_into(&digest::SHA1_FOR_LEGACY_USE_ONLY, data)
    }
}

impl Sha256Provider for Ring {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        digest_into(&digest::SHA256, data)
    }
}

impl Sha1HmacProvider for Ring {
    fn sha1_hmac(&self, key: &[u8], payloads: &[&[u8]]) -> [u8; 20] {
        let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
        let mut context = hmac::Context::with_key(&key);
        for payload in payloads {
            context.update(payload);
        }
        let mut out = [0; 20];
        out.copy_from_slice(context.sign().as_ref());
        out
    }
}

fn block(cipher: &impl BlockEncrypt<BlockSize = aes::cipher::consts::U16>, block: &mut [u8; 16]) {
    cipher.encrypt_block(GenericArray::from_mut_slice(block));
}

// SRTP.

impl SrtpProvider for Ring {
    fn aes_128_cm_sha1_80(&self) -> &'static dyn SupportedAes128CmSha1_80 {
        &Ring
    }

    fn aead_aes_128_gcm(&self) -> &'static dyn SupportedAeadAes128Gcm {
        &Ring
    }

    fn aead_aes_256_gcm(&self) -> &'static dyn SupportedAeadAes256Gcm {
        &Ring
    }

    // One block. `output` has room for a second one, which some libraries write as padding
    // and nobody reads.
    fn srtp_aes_128_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        let mut one = <[u8; 16]>::try_from(input).expect("one block");
        block(&Aes128::new_from_slice(key).expect("16 bytes"), &mut one);
        output[..16].copy_from_slice(&one);
    }

    fn srtp_aes_256_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        let mut one = <[u8; 16]>::try_from(input).expect("one block");
        block(&Aes256::new_from_slice(key).expect("32 bytes"), &mut one);
        output[..16].copy_from_slice(&one);
    }
}

/// AES in counter mode, RFC 3711 section 4.1.1. The tag is str0m's work.
struct Counter(Aes128);

impl fmt::Debug for Counter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Counter")
    }
}

impl Aes128CmSha1_80Cipher for Counter {
    fn encrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        let mut counter = u128::from_be_bytes(*iv);
        for (from, to) in input.chunks(16).zip(output.chunks_mut(16)) {
            let mut key = counter.to_be_bytes();
            block(&self.0, &mut key);
            for ((to, from), key) in to.iter_mut().zip(from).zip(key) {
                *to = from ^ key;
            }
            counter = counter.wrapping_add(1);
        }
        Ok(())
    }

    fn decrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        self.encrypt(iv, input, output)
    }
}

impl SupportedAes128CmSha1_80 for Ring {
    fn create_cipher(&self, key: [u8; 16], _: bool) -> Box<dyn Aes128CmSha1_80Cipher> {
        Box::new(Counter(Aes128::new(&key.into())))
    }
}

#[derive(Debug)]
struct Gcm(LessSafeKey);

impl Gcm {
    fn new(key: &[u8]) -> Option<Self> {
        let algorithm = match key.len() {
            16 => &AES_128_GCM,
            32 => &AES_256_GCM,
            _ => return None,
        };
        Some(Self(LessSafeKey::new(
            UnboundKey::new(algorithm, key).ok()?,
        )))
    }

    fn seal(&self, iv: &[u8; 12], aad: &[u8], input: &[u8], output: &mut [u8]) -> Option<()> {
        let (text, rest) = output.split_at_mut(input.len());
        text.copy_from_slice(input);
        let nonce = aead::Nonce::assume_unique_for_key(*iv);
        let tag = self
            .0
            .seal_in_place_separate_tag(nonce, aead::Aad::from(aad), text)
            .ok()?;
        rest[..TAG].copy_from_slice(tag.as_ref());
        Some(())
    }

    fn open(
        &self,
        iv: &[u8; 12],
        aads: &[&[u8]],
        input: &[u8],
        output: &mut [u8],
    ) -> Option<usize> {
        let (text, tag) = input.split_at(input.len().checked_sub(TAG)?);
        let tag = aead::Tag::try_from(tag).ok()?;
        let output = &mut output[..text.len()];
        output.copy_from_slice(text);
        let nonce = aead::Nonce::assume_unique_for_key(*iv);
        // RTP has one part, RTCP two.
        let joined;
        let aad = match aads {
            [one] => *one,
            many => {
                joined = many.concat();
                &joined
            }
        };
        // On a wrong tag, ring clears what it decrypted.
        self.0
            .open_in_place_separate_tag(nonce, aead::Aad::from(aad), tag, output, 0..)
            .ok()?;
        Some(text.len())
    }
}

fn refused() -> CryptoError {
    CryptoError::Other("AES-GCM".into())
}

macro_rules! srtp_gcm {
    ($supported:ident, $cipher:ident, $bytes:literal) => {
        impl $supported for Ring {
            fn create_cipher(&self, key: [u8; $bytes], _: bool) -> Box<dyn $cipher> {
                Box::new(Gcm::new(&key).expect("a right length"))
            }
        }

        impl $cipher for Gcm {
            fn encrypt(
                &mut self,
                iv: &[u8; 12],
                aad: &[u8],
                input: &[u8],
                output: &mut [u8],
            ) -> Result<(), CryptoError> {
                self.seal(iv, aad, input, output).ok_or_else(refused)
            }

            fn decrypt(
                &mut self,
                iv: &[u8; 12],
                aads: &[&[u8]],
                input: &[u8],
                output: &mut [u8],
            ) -> Result<usize, CryptoError> {
                self.open(iv, aads, input, output).ok_or_else(refused)
            }
        }
    };
}

srtp_gcm!(SupportedAeadAes128Gcm, AeadAes128GcmCipher, 16);
srtp_gcm!(SupportedAeadAes256Gcm, AeadAes256GcmCipher, 32);

// DTLS.

/// Room for the messages of one handshake.
const HANDSHAKE_BYTES: usize = 64 * 1024;
/// More than any datagram after that.
const RECORD_BYTES: usize = 2_048;

struct Session {
    dtls: dimpl::Dtls,
    buffer: Vec<u8>,
    /// Something did not fit. Nothing is passed on after that.
    failed: bool,
    since: Instant,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Session")
    }
}

/// Making one checks every algorithm with known answers, so it is made once.
fn configuration() -> Result<Arc<dimpl::Config>, CryptoError> {
    static CONFIGURATION: OnceLock<Arc<dimpl::Config>> = OnceLock::new();
    if let Some(ready) = CONFIGURATION.get() {
        return Ok(ready.clone());
    }
    let new = dimpl::Config::builder()
        .with_crypto_provider(dtls_crypto())
        // ICE has shown already that the peer owns its address.
        .use_server_cookie(false)
        // Without one, there is nothing to compare with the fingerprint in the offer.
        .require_client_certificate(true)
        .mtu(DTLS_MTU)
        .build()
        .map_err(CryptoError::DtlsImpl)?;
    Ok(CONFIGURATION.get_or_init(|| Arc::new(new)).clone())
}

impl DtlsProvider for Ring {
    fn generate_certificate(&self) -> Option<DtlsCert> {
        // The curve that everybody must know (RFC 8827, section 6.5); rcgen would take
        // another one. The fingerprint is in the answer. Nobody looks at the name.
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).ok()?;
        let certificate = rcgen::CertificateParams::new(vec!["cassist.invalid".into()])
            .and_then(|parameters| parameters.self_signed(&key))
            .ok()?;
        Some(DtlsCert {
            certificate: certificate.der().to_vec(),
            private_key: key.serialize_der(),
        })
    }

    fn new_dtls(
        &self,
        certificate: &DtlsCert,
        now: Instant,
        version: DtlsVersion,
        _: Option<usize>,
    ) -> Result<Box<dyn DtlsInstance>, CryptoError> {
        let configuration = configuration()?;
        let certificate = certificate.clone();
        let dtls = match version {
            DtlsVersion::Dtls12 => dimpl::Dtls::new_12(configuration, certificate, now),
            DtlsVersion::Dtls13 => dimpl::Dtls::new_13(configuration, certificate, now),
            _ => dimpl::Dtls::new_auto(configuration, certificate, now),
        };
        Ok(Box::new(Session {
            dtls,
            buffer: vec![0; HANDSHAKE_BYTES],
            failed: false,
            since: now,
        }))
    }
}

impl Session {
    fn check(&self) -> Result<(), DtlsImplError> {
        if self.failed {
            let error = dimpl::CertificateError::ParseFailed;
            return Err(DtlsImplError::CertificateError(error));
        }
        Ok(())
    }
}

impl DtlsInstance for Session {
    fn set_active(&mut self, active: bool) {
        self.dtls.set_active(active);
    }

    fn handle_packet(&mut self, packet: &[u8]) -> Result<(), DtlsImplError> {
        self.check()?;
        self.dtls.handle_packet(packet)
    }

    fn poll_output<'a>(&mut self, out: &'a mut [u8]) -> DtlsOutput<'a> {
        // This time is over, so str0m calls `handle_timeout` at once, and that says why.
        let failed = DtlsOutput::Timeout(self.since);
        if self.failed {
            return failed;
        }
        loop {
            let (is_packet, bytes) = match self.dtls.poll_output(&mut self.buffer) {
                DtlsOutput::Packet(bytes) => (true, bytes),
                DtlsOutput::PeerCert(bytes) => (false, bytes),
                // The sound does not come this way, and there is nothing else.
                DtlsOutput::ApplicationData(_) => continue,
                DtlsOutput::Connected => {
                    // Many can listen, and none needs the large one any more.
                    self.buffer = vec![0; RECORD_BYTES];
                    return DtlsOutput::Connected;
                }
                DtlsOutput::Timeout(at) => return DtlsOutput::Timeout(at),
                DtlsOutput::KeyingMaterial(keys, profile) => {
                    return DtlsOutput::KeyingMaterial(keys, profile)
                }
                DtlsOutput::CloseNotify => return DtlsOutput::CloseNotify,
                // It does not fit, or is something new that nobody here knows.
                _ => {
                    self.failed = true;
                    return failed;
                }
            };
            if bytes.len() > out.len() {
                self.failed = true;
                return failed;
            }
            let out = &mut out[..bytes.len()];
            out.copy_from_slice(bytes);
            return if is_packet {
                DtlsOutput::Packet(out)
            } else {
                DtlsOutput::PeerCert(out)
            };
        }
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), DtlsImplError> {
        self.check()?;
        self.dtls.handle_timeout(now)
    }

    fn send_application_data(&mut self, data: &[u8]) -> Result<usize, DtlsImplError> {
        self.check()?;
        self.dtls.send_application_data(data)
    }

    fn is_active(&self) -> bool {
        self.dtls.is_active()
    }

    fn protocol_version(&self) -> Option<ProtocolVersion> {
        self.dtls.protocol_version()
    }

    fn is_closing(&self) -> bool {
        self.dtls.is_closing()
    }

    fn is_closed(&self) -> bool {
        self.dtls.is_closed()
    }

    fn close(&mut self) -> Result<(), DtlsImplError> {
        self.dtls.close()
    }
}

fn dtls_crypto() -> DtlsCrypto {
    DtlsCrypto {
        kx_groups: &[&Group::X25519, &Group::P256, &Group::P384],
        signature_verification: &Ring,
        key_provider: &Ring,
        secure_random: &Ring,
        hash_provider: &Ring,
        hmac_provider: &Ring,
        cipher_suites: &[&Suite::Aes128, &Suite::Aes256],
        dtls13_cipher_suites: &[&Suite::Aes128, &Suite::Aes256],
    }
}

const fn failed(operation: Operation) -> DtlsError {
    DtlsError::OperationFailed(operation)
}

#[derive(Clone, Copy, Debug)]
enum Suite {
    Aes128,
    Aes256,
}

impl Suite {
    fn hash(self) -> HashAlgorithm {
        match self {
            Self::Aes128 => HashAlgorithm::SHA256,
            Self::Aes256 => HashAlgorithm::SHA384,
        }
    }

    fn key_bytes(self) -> usize {
        match self {
            Self::Aes128 => 16,
            Self::Aes256 => 32,
        }
    }

    fn cipher(self, key: &[u8]) -> Result<Box<dyn Cipher>, DtlsError> {
        (key.len() == self.key_bytes())
            .then(|| Gcm::new(key))
            .flatten()
            .map(|gcm| Box::new(gcm) as Box<dyn Cipher>)
            .ok_or(failed(Operation::CreateCipher))
    }
}

impl SupportedDtls12CipherSuite for Suite {
    fn suite(&self) -> Dtls12CipherSuite {
        match self {
            Self::Aes128 => Dtls12CipherSuite::ECDHE_ECDSA_AES128_GCM_SHA256,
            Self::Aes256 => Dtls12CipherSuite::ECDHE_ECDSA_AES256_GCM_SHA384,
        }
    }

    fn hash_algorithm(&self) -> HashAlgorithm {
        self.hash()
    }

    /// Of the MAC, the key and the fixed part of the nonce (RFC 5288).
    fn key_lengths(&self) -> (usize, usize, usize) {
        (0, self.key_bytes(), 4)
    }

    fn explicit_nonce_len(&self) -> usize {
        8
    }

    fn tag_len(&self) -> usize {
        TAG
    }

    fn create_cipher(&self, key: &[u8]) -> Result<Box<dyn Cipher>, DtlsError> {
        self.cipher(key)
    }
}

impl SupportedDtls13CipherSuite for Suite {
    fn suite(&self) -> Dtls13CipherSuite {
        match self {
            Self::Aes128 => Dtls13CipherSuite::AES_128_GCM_SHA256,
            Self::Aes256 => Dtls13CipherSuite::AES_256_GCM_SHA384,
        }
    }

    fn hash_algorithm(&self) -> HashAlgorithm {
        self.hash()
    }

    fn key_len(&self) -> usize {
        self.key_bytes()
    }

    fn iv_len(&self) -> usize {
        12
    }

    fn tag_len(&self) -> usize {
        TAG
    }

    fn create_cipher(&self, key: &[u8]) -> Result<Box<dyn Cipher>, DtlsError> {
        self.cipher(key)
    }

    fn encrypt_sn(&self, key: &[u8], sample: &[u8; 16]) -> [u8; 16] {
        let mut mask = *sample;
        match self {
            Self::Aes128 => block(&Aes128::new_from_slice(key).expect("16 bytes"), &mut mask),
            Self::Aes256 => block(&Aes256::new_from_slice(key).expect("32 bytes"), &mut mask),
        }
        mask
    }
}

impl Cipher for Gcm {
    fn encrypt(&mut self, text: &mut Buf, aad: Aad, nonce: Nonce) -> Result<(), DtlsError> {
        let nonce = aead::Nonce::assume_unique_for_key(nonce.0);
        self.0
            .seal_in_place_append_tag(nonce, aead::Aad::from(&aad[..]), text)
            .map_err(|_| failed(Operation::Encrypt))
    }

    fn decrypt(&mut self, text: &mut TmpBuf, aad: Aad, nonce: Nonce) -> Result<(), DtlsError> {
        let nonce = aead::Nonce::assume_unique_for_key(nonce.0);
        let length = self
            .0
            .open_in_place(nonce, aead::Aad::from(&aad[..]), text.as_mut())
            .map_err(|_| failed(Operation::Decrypt))?
            .len();
        text.truncate(length);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum Group {
    X25519,
    P256,
    P384,
}

impl Group {
    fn named(self) -> NamedGroup {
        match self {
            Self::X25519 => NamedGroup::X25519,
            Self::P256 => NamedGroup::Secp256r1,
            Self::P384 => NamedGroup::Secp384r1,
        }
    }

    fn algorithm(self) -> &'static agreement::Algorithm {
        match self {
            Self::X25519 => &agreement::X25519,
            Self::P256 => &agreement::ECDH_P256,
            Self::P384 => &agreement::ECDH_P384,
        }
    }
}

struct Exchange {
    group: Group,
    private: agreement::EphemeralPrivateKey,
    public: Buf,
}

impl fmt::Debug for Exchange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Exchange({:?})", self.group)
    }
}

impl SupportedKxGroup for Group {
    fn name(&self) -> NamedGroup {
        self.named()
    }

    fn start_exchange(&self, mut public: Buf) -> Result<Box<dyn ActiveKeyExchange>, DtlsError> {
        let private =
            agreement::EphemeralPrivateKey::generate(self.algorithm(), &SystemRandom::new())
                .map_err(|_| failed(Operation::GenerateEphemeralKey))?;
        let key = private
            .compute_public_key()
            .map_err(|_| failed(Operation::ComputePublicKey))?;
        public.clear();
        public.extend_from_slice(key.as_ref());
        Ok(Box::new(Exchange {
            group: *self,
            private,
            public,
        }))
    }
}

impl ActiveKeyExchange for Exchange {
    fn pub_key(&self) -> &[u8] {
        &self.public
    }

    /// ring refuses points that are not on the curve, and a result of zero.
    fn complete(self: Box<Self>, peer: &[u8], out: &mut Buf) -> Result<(), DtlsError> {
        let peer = agreement::UnparsedPublicKey::new(self.group.algorithm(), peer);
        agreement::agree_ephemeral(self.private, &peer, |secret| {
            out.clear();
            out.extend_from_slice(secret);
        })
        .map_err(|_| DtlsError::InvalidPublicKey(self.group.named()))
    }

    fn group(&self) -> NamedGroup {
        self.group.named()
    }
}

/// Only for our own certificate, which `generate_certificate` makes with P-256.
struct Signer(EcdsaKeyPair);

impl fmt::Debug for Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Signer")
    }
}

impl KeyProvider for Ring {
    fn load_private_key(&self, key: &[u8]) -> Result<Box<dyn SigningKey>, DtlsError> {
        EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_ASN1_SIGNING,
            key,
            &SystemRandom::new(),
        )
        .map(|pair| Box::new(Signer(pair)) as Box<dyn SigningKey>)
        .map_err(|_| DtlsError::InvalidPrivateKey)
    }
}

impl SigningKey for Signer {
    fn sign(
        &mut self,
        data: &[u8],
        requested: HashAlgorithm,
        out: &mut Buf,
    ) -> Result<(), DtlsError> {
        if requested != HashAlgorithm::SHA256 {
            return Err(DtlsError::SigningKeyHashMismatch {
                key_hash: HashAlgorithm::SHA256,
                requested,
            });
        }
        let signature = self
            .0
            .sign(&SystemRandom::new(), data)
            .map_err(|_| failed(Operation::Sign))?;
        out.clear();
        out.extend_from_slice(signature.as_ref());
        Ok(())
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ECDSA
    }

    fn hash_algorithm(&self) -> HashAlgorithm {
        HashAlgorithm::SHA256
    }

    fn supported_hash_algorithms(&self) -> &[HashAlgorithm] {
        &[HashAlgorithm::SHA256]
    }
}

impl SignatureVerifier for Ring {
    /// That the certificate is the right one, str0m sees by its fingerprint.
    fn verify_signature(
        &self,
        certificate: &[u8],
        data: &[u8],
        signature: &[u8],
        hash: HashAlgorithm,
        algorithm: SignatureAlgorithm,
    ) -> Result<(), DtlsError> {
        if algorithm != SignatureAlgorithm::ECDSA {
            return Err(DtlsError::UnsupportedSignatureAlgorithm(algorithm));
        }
        let (_, certificate) =
            parse_x509_certificate(certificate).map_err(|_| DtlsError::CertificateParseFailed)?;
        let key = certificate.public_key();
        if key.algorithm.algorithm != OID_KEY_TYPE_EC_PUBLIC_KEY {
            return Err(DtlsError::UnsupportedPublicKeyAlgorithm);
        }
        let curve = key
            .algorithm
            .parameters
            .as_ref()
            .ok_or(DtlsError::MissingEcCurveParameter)?
            .as_oid()
            .map_err(|_| DtlsError::InvalidEcCurveParameter)?;
        let group = if curve == OID_EC_P256 {
            NamedGroup::Secp256r1
        } else if curve == OID_NIST_EC_P384 {
            NamedGroup::Secp384r1
        } else {
            return Err(DtlsError::UnsupportedEcCurve);
        };
        let check = match (group, hash) {
            (NamedGroup::Secp256r1, HashAlgorithm::SHA256) => &signature::ECDSA_P256_SHA256_ASN1,
            (NamedGroup::Secp256r1, HashAlgorithm::SHA384) => &signature::ECDSA_P256_SHA384_ASN1,
            (NamedGroup::Secp384r1, HashAlgorithm::SHA256) => &signature::ECDSA_P384_SHA256_ASN1,
            (NamedGroup::Secp384r1, HashAlgorithm::SHA384) => &signature::ECDSA_P384_SHA384_ASN1,
            _ => {
                return Err(DtlsError::UnsupportedSignatureVerification {
                    signature: algorithm,
                    hash,
                    group,
                })
            }
        };
        UnparsedPublicKey::new(check, &key.subject_public_key.data)
            .verify(data, signature)
            .map_err(|_| DtlsError::SignatureVerificationFailed {
                signature: algorithm,
                hash,
                group,
            })
    }
}

impl SecureRandom for Ring {
    fn fill(&self, buffer: &mut [u8]) -> Result<(), DtlsError> {
        SystemRandom::new()
            .fill(buffer)
            .map_err(|_| failed(Operation::FillRandom))
    }
}

struct Hash(digest::Context);

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Hash")
    }
}

impl HashProvider for Ring {
    fn create_hash(&self, algorithm: HashAlgorithm) -> Box<dyn HashContext> {
        Box::new(Hash(digest::Context::new(match algorithm {
            HashAlgorithm::SHA256 => &digest::SHA256,
            HashAlgorithm::SHA384 => &digest::SHA384,
            // Only those of the suites above are ever asked for.
            _ => unreachable!("no such suite"),
        })))
    }
}

impl HashContext for Hash {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn clone_and_finalize(&self, out: &mut Buf) {
        out.clear();
        out.extend_from_slice(self.0.clone().finish().as_ref());
    }
}

impl HmacProvider for Ring {
    fn hmac(
        &self,
        hash: HashAlgorithm,
        key: &[u8],
        data: &[u8],
        out: &mut [u8],
    ) -> Result<usize, DtlsError> {
        let algorithm = match hash {
            HashAlgorithm::SHA256 => hmac::HMAC_SHA256,
            HashAlgorithm::SHA384 => hmac::HMAC_SHA384,
            _ => return Err(DtlsError::UnsupportedHmacHash(hash)),
        };
        let tag = hmac::sign(&hmac::Key::new(algorithm, key), data);
        out[..tag.as_ref().len()].copy_from_slice(tag.as_ref());
        Ok(tag.as_ref().len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex<const N: usize>(text: &str) -> [u8; N] {
        std::array::from_fn(|index| u8::from_str_radix(&text[index * 2..][..2], 16).unwrap())
    }

    /// RFC 3711, appendix B.2, over the end of a block and of a byte in the counter.
    #[test]
    fn makes_the_key_stream_of_the_rfc() {
        let mut cipher = SupportedAes128CmSha1_80::create_cipher(
            &Ring,
            hex("2B7E151628AED2A6ABF7158809CF4F3C"),
            true,
        );
        let expected = [
            (
                "F0F1F2F3F4F5F6F7F8F9FAFBFCFD0000",
                "E03EAD0935C95E80E166B16DD92B4EB4",
                "D23513162B02D0F72A43A2FE4A5F97AB",
            ),
            (
                "F0F1F2F3F4F5F6F7F8F9FAFBFCFDFEFF",
                "EC8CDF7398607CB0F2D21675EA9EA1E4",
                "362B7C3C6773516318A077D7FC5073AE",
            ),
        ];
        for (iv, first, second) in expected {
            let mut out = [0; 40];
            cipher.encrypt(&hex(iv), &[0; 27], &mut out).unwrap();
            assert_eq!(out[..16], hex::<16>(first));
            assert_eq!(out[16..27], hex::<16>(second)[..11]);
            assert_eq!(out[27..], [0; 13]);
        }
    }

    /// FIPS 197, appendix C.
    #[test]
    fn encrypts_the_blocks_of_the_standard() {
        let text: [u8; 16] = hex("00112233445566778899aabbccddeeff");
        let key: [u8; 32] = std::array::from_fn(|index| index as u8);
        let mut out = [0; 32];
        Ring.srtp_aes_128_ecb_round(&key[..16], &text, &mut out);
        assert_eq!(out[..16], hex::<16>("69c4e0d86a7b0430d8cdb78070b4c55a"));
        Ring.srtp_aes_256_ecb_round(&key, &text, &mut out);
        assert_eq!(out[..16], hex::<16>("8ea2b7ca516745bfeafc49904b496089"));
    }

    /// RFC 2202, the second case, in two parts.
    #[test]
    fn signs_with_sha1() {
        assert_eq!(
            Ring.sha1_hmac(b"Jefe", &[b"what do ya want ", b"for nothing?"]),
            hex("effcdf6ae5eb2fa2d27416d5f184df9c259a7c79")
        );
    }

    /// RFC 7714, sections 16.1 and 16.2, with the nonce that str0m makes of the salt.
    #[test]
    fn seals_the_packets_of_the_rfc() {
        use str0m::crypto::{AeadAes128Gcm, AeadAes256Gcm};
        let key: [u8; 32] = std::array::from_fn(|index| index as u8);
        let salt = hex("517569642070726f2071756f");
        let header: [u8; 12] = hex("8040f17b8041f8d35501a0b2");
        let text = b"Gallia est omnis divisa in partes tres";
        let iv = AeadAes128Gcm::rtp_iv(salt, 0x5501_a0b2, 0, 0xf17b);
        assert_eq!(iv, hex("51753c6580c2726f20718414"));
        assert_eq!(iv, AeadAes256Gcm::rtp_iv(salt, 0x5501_a0b2, 0, 0xf17b));
        let expected: [(usize, [u8; 54]); 2] = [
            (
                16,
                hex(concat!(
                    "f24de3a3fb34de6cacba861c9d7e4bcabe633bd50d294e6f42a5f47a51c7d19b",
                    "36de3adf8833899d7f27beb16a9152cf765ee4390cce"
                )),
            ),
            (
                32,
                hex(concat!(
                    "32b1de78a822fe12ef9f78fa332e33aab18012389a58e2f3b50b2a0276ffae0f",
                    "1ba63799b87b7aa3db36dfffd6b0f9bb7878d7a76c13"
                )),
            ),
        ];
        for (bytes, expected) in expected {
            let gcm = Gcm::new(&key[..bytes]).unwrap();
            let mut sealed = [0; 54];
            gcm.seal(&iv, &header, text, &mut sealed).unwrap();
            assert_eq!(sealed, expected);
            let mut out = [0; 38];
            assert_eq!(gcm.open(&iv, &[&header], &sealed, &mut out), Some(38));
            assert_eq!(&out, text);
        }
        // After 65,536 packets the number in the header begins again, but never the nonce.
        assert_ne!(iv, AeadAes128Gcm::rtp_iv(salt, 0x5501_a0b2, 1, 0xf17b));
    }

    #[test]
    fn refuses_a_changed_packet() {
        let gcm = Gcm::new(&[7; 32]).unwrap();
        let mut sealed = [0; 5 + TAG];
        gcm.seal(&[1; 12], b"header", b"hello", &mut sealed)
            .unwrap();
        let mut out = [0; 5];
        assert_eq!(
            gcm.open(&[1; 12], &[b"head", b"er"], &sealed, &mut out),
            Some(5)
        );
        assert_eq!(&out, b"hello");
        for index in 0..sealed.len() {
            let mut changed = sealed;
            changed[index] ^= 1;
            assert_eq!(gcm.open(&[1; 12], &[b"header"], &changed, &mut out), None);
        }
        assert_eq!(gcm.open(&[1; 12], &[b"other"], &sealed, &mut out), None);
        assert_eq!(
            gcm.open(&[1; 12], &[b"header"], &sealed[..15], &mut out),
            None
        );
    }

    /// dimpl compares hashes, HMAC, both ciphers, record numbers, signatures and key
    /// exchanges with known answers here.
    #[test]
    fn passes_the_checks_of_the_dtls_library() {
        dtls_crypto().validate().unwrap();
        assert!(configuration().unwrap().require_client_certificate());
    }

    /// RFC 7714, sections 17.1 to 17.4, in the parts that str0m gives.
    #[test]
    fn seals_the_reports_of_the_rfc() {
        use str0m::crypto::AeadAes128Gcm;
        let key: [u8; 32] = std::array::from_fn(|index| index as u8);
        let iv = AeadAes128Gcm::rtcp_iv(hex("517569642070726f2071756f"), 0x4d61_7273, 0x5d4);
        assert_eq!(iv, hex("517524055203726f207170bb"));
        let head: [u8; 8] = hex("81c8000d4d617273");
        let text: [u8; 44] = hex(concat!(
            "4e5450314e545032525450200000042a0000e9304c756e61",
            "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
        ));
        let mut sealed = [0; 60];
        let small = Gcm::new(&key[..16]).unwrap();
        let large = Gcm::new(&key).unwrap();
        let aad: [u8; 12] = hex("81c8000d4d617273800005d4");
        small.seal(&iv, &aad, &text, &mut sealed).unwrap();
        assert_eq!(
            sealed,
            hex::<60>(concat!(
                "63e94885dcdab67ca727d7662f6b7e997ff5c0f76c06f32dc676a5f1730d6fda",
                "4ce09b4686303ded0bb9275bc84aa45896cf4d2fc5abf87245d9eade"
            ))
        );
        let sealed: [u8; 60] = hex(concat!(
            "d50ae4d1f5ce5d304ba297e47d470c282c3ece5dbffe0a50a2eaa5c1110555be",
            "8415f658c61de0476f1b6fad1d1eb30c4446839f57ff6f6cb26ac3be"
        ));
        let mut out = [0; 44];
        assert_eq!(large.open(&iv, &[&aad], &sealed, &mut out), Some(44));
        assert_eq!(out, text);
        // Not encrypted, only with a tag.
        let whole = [&head[..], &text].concat();
        let word: [u8; 4] = hex("000005d4");
        for (gcm, tag) in [
            (small, "841dd9683dd78ec92ae58790125f62b3"),
            (large, "91db4afbfeee5a978fab4393ed2615fe"),
        ] {
            let tag: [u8; 16] = hex(tag);
            assert_eq!(gcm.open(&iv, &[&whole, &word], &tag, &mut []), Some(0));
            assert_eq!(gcm.open(&iv, &[&whole, &[0; 4]], &tag, &mut []), None);
        }
    }

    /// FIPS 180-4: "abc", in two parts where that is possible.
    #[test]
    fn hashes_what_it_is_given() {
        let sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sha384 = concat!(
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed",
            "8086072ba1e7cc2358baeca134c825a7"
        );
        assert_eq!(
            Ring.sha1(b"abc"),
            hex("a9993e364706816aba3e25717850c26c9cd0d89d")
        );
        assert_eq!(Ring.sha256(b"abc"), hex(sha256));
        let run = |algorithm| {
            let mut hash = Ring.create_hash(algorithm);
            hash.update(b"a");
            let mut out = Buf::new();
            hash.clone_and_finalize(&mut out);
            hash.update(b"bc");
            hash.clone_and_finalize(&mut out);
            out.into_vec()
        };
        assert_eq!(run(HashAlgorithm::SHA256), hex::<32>(sha256));
        assert_eq!(run(HashAlgorithm::SHA384), hex::<48>(sha384));
    }

    /// The name of each group with the length of its keys, so that no two are swapped.
    #[test]
    fn exchanges_keys_and_refuses_bad_points() {
        let groups = dtls_crypto().kx_groups;
        let expected = [
            (NamedGroup::X25519, 32),
            (NamedGroup::Secp256r1, 65),
            (NamedGroup::Secp384r1, 97),
        ];
        assert_eq!(groups.len(), expected.len());
        for (group, (name, bytes)) in groups.iter().zip(expected) {
            assert_eq!(group.name(), name);
            let start = || group.start_exchange(Buf::new()).unwrap();
            let (one, other) = (start(), start());
            assert_eq!((one.group(), one.pub_key().len()), (name, bytes));
            let (one_key, other_key) = (one.pub_key().to_vec(), other.pub_key().to_vec());
            let (mut secret, mut same) = (Buf::new(), Buf::new());
            one.complete(&other_key, &mut secret).unwrap();
            other.complete(&one_key, &mut same).unwrap();
            assert_eq!(secret[..], same[..]);
            assert!(secret.iter().any(|&byte| byte != 0));

            // Of small order, not on the curve, too short, and nothing.
            let mut off = vec![4; bytes];
            off[bytes - 1] = 1;
            let zero = vec![0; bytes];
            for bad in [&zero[..], &off[..bytes - 1], &[]] {
                let mut out = Buf::new();
                assert!(start().complete(bad, &mut out).is_err(), "{name:?}");
                assert!(out.is_empty());
            }
            if name != NamedGroup::X25519 {
                assert!(start().complete(&off, &mut Buf::new()).is_err());
            }
        }
    }

    #[test]
    fn refuses_a_changed_record() {
        for (suite, bytes) in [(Suite::Aes128, 16), (Suite::Aes256, 32)] {
            assert!(suite.cipher(&vec![1; bytes - 1]).is_err());
            let mut cipher = suite.cipher(&vec![1; bytes]).unwrap();
            let aad = |first| {
                let mut aad = Aad(Default::default());
                aad.0.push(first);
                aad
            };
            let mut sealed = Buf::new();
            sealed.extend_from_slice(b"hello");
            cipher.encrypt(&mut sealed, aad(1), Nonce([2; 12])).unwrap();
            let mut open = |bytes: &[u8], first, nonce| {
                let mut bytes = bytes.to_vec();
                let mut text = TmpBuf::new(&mut bytes);
                cipher
                    .decrypt(&mut text, aad(first), Nonce([nonce; 12]))
                    .ok()
                    .map(|()| text.as_ref().to_vec())
            };
            assert_eq!(open(&sealed, 1, 2).unwrap(), b"hello");
            assert_eq!(open(&sealed, 3, 2), None);
            assert_eq!(open(&sealed, 1, 3), None);
            assert_eq!(open(&sealed[..TAG - 1], 1, 2), None);
            for index in 0..sealed.len() {
                let mut changed = sealed.to_vec();
                changed[index] ^= 1;
                assert_eq!(open(&changed, 1, 2), None);
            }
        }
    }

    /// OpenSSL made these: ring signs only with the hash that belongs to a curve. Those two
    /// pairs are in the checks of dimpl.
    #[test]
    fn checks_a_signature_with_the_hash_of_the_other_curve() {
        let text = b"signed by another program";
        for (certificate, signature, hash, other) in [
            (
                &include_bytes!("crypto/p256.der")[..],
                &include_bytes!("crypto/p256-sha384.der")[..],
                HashAlgorithm::SHA384,
                HashAlgorithm::SHA256,
            ),
            (
                &include_bytes!("crypto/p384.der")[..],
                &include_bytes!("crypto/p384-sha256.der")[..],
                HashAlgorithm::SHA256,
                HashAlgorithm::SHA384,
            ),
        ] {
            let check = |text: &[u8], hash, algorithm| {
                Ring.verify_signature(certificate, text, signature, hash, algorithm)
                    .is_ok()
            };
            assert!(check(text, hash, SignatureAlgorithm::ECDSA));
            assert!(!check(text, other, SignatureAlgorithm::ECDSA));
            assert!(!check(b"something else", hash, SignatureAlgorithm::ECDSA));
            assert!(!check(text, hash, SignatureAlgorithm::RSA));
        }
    }

    /// Nothing may follow a certificate that did not fit, least of all `Connected`.
    #[test]
    fn ends_a_session_whose_output_does_not_fit() {
        let now = Instant::now();
        let certificate = Ring.generate_certificate().unwrap();
        let mut session = Ring
            .new_dtls(&certificate, now, DtlsVersion::Dtls12, None)
            .unwrap();
        session.set_active(true);
        session.handle_timeout(now).unwrap();
        // The first packet of a client has more than 20 bytes.
        for _ in 0..3 {
            let mut small = [0; 20];
            let output = session.poll_output(&mut small);
            assert!(matches!(output, DtlsOutput::Timeout(at) if at <= now));
        }
        assert!(matches!(
            session.poll_output(&mut [0; 2_000]),
            DtlsOutput::Timeout(_)
        ));
        assert!(session.handle_timeout(now).is_err());
        assert!(session.handle_packet(&[22; 40]).is_err());
    }

    #[test]
    fn refuses_a_wrong_signature() {
        let made = Ring.generate_certificate().unwrap();
        let mut key = Ring.load_private_key(&made.private_key).unwrap();
        let mut signature = Buf::new();
        key.sign(b"data", HashAlgorithm::SHA256, &mut signature)
            .unwrap();
        let check = |data: &[u8], hash| {
            Ring.verify_signature(
                &made.certificate,
                data,
                &signature,
                hash,
                SignatureAlgorithm::ECDSA,
            )
        };
        assert!(check(b"data", HashAlgorithm::SHA256).is_ok());
        assert!(check(b"dats", HashAlgorithm::SHA256).is_err());
        assert!(check(b"data", HashAlgorithm::SHA384).is_err());
        assert!(key
            .sign(b"data", HashAlgorithm::SHA384, &mut Buf::new())
            .is_err());
    }

    /// Two whole peers: ICE, DTLS and SRTP, in both versions of DTLS. The time is made up.
    #[test]
    fn connects_two_peers_that_send_sound() {
        // Over the end of the 16 bits of the number in a packet, too.
        use std::{collections::VecDeque, time::Duration};
        use str0m::{
            media::{Direction, MediaKind},
            net::{Protocol, Receive},
            rtp::RtpWrite,
            Candidate, Event, Input, Output, RtcConfig,
        };

        for version in [DtlsVersion::Dtls12, DtlsVersion::Dtls13] {
            let mut now = Instant::now();
            let addresses = ["10.0.0.1:5000", "10.0.0.2:5000"].map(|text| text.parse().unwrap());
            let mut peers = addresses.map(|address| {
                let mut peer = RtcConfig::new()
                    .set_crypto_provider(Arc::new(provider()))
                    .set_dtls_version(version)
                    .set_rtp_mode(true)
                    .build(now);
                peer.add_local_candidate(Candidate::host(address, "udp").unwrap());
                peer
            });
            let mut change = peers[0].sdp_api();
            let mid = change.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
            let (offer, pending) = change.apply().unwrap();
            let answer = peers[1].sdp_api().accept_offer(offer).unwrap();
            peers[0].sdp_api().accept_answer(pending, answer).unwrap();

            let mut wires = [VecDeque::new(), VecDeque::new()];
            let (mut sent, mut heard) = (0u8, Vec::new());
            for step in 0..2_000 {
                now += Duration::from_millis(5);
                if step % 4 == 0 && peers[0].is_connected() && sent < 100 {
                    let media = peers[0].media(mid).unwrap();
                    let kind = media.remote_pts()[0];
                    let mut direct = peers[0].direct_api();
                    let stream = direct.stream_tx_by_mid(mid, None).unwrap();
                    stream.write_rtp(RtpWrite::new(
                        kind,
                        (65_486 + u64::from(sent)).into(),
                        u32::from(sent) * 960,
                        now,
                        vec![0xfc, sent, 1, 2],
                    ));
                    sent += 1;
                }
                for me in 0..2 {
                    peers[me].handle_input(Input::Timeout(now)).unwrap();
                    while let Some((source, bytes)) = wires[me].pop_front() {
                        let bytes: Vec<u8> = bytes;
                        let receive = Receive {
                            proto: Protocol::Udp,
                            source,
                            destination: addresses[me],
                            contents: bytes.as_slice().try_into().unwrap(),
                        };
                        peers[me]
                            .handle_input(Input::Receive(now, receive))
                            .unwrap();
                    }
                    loop {
                        match peers[me].poll_output().unwrap() {
                            Output::Timeout(_) => break,
                            Output::Transmit(packet) => {
                                wires[1 - me].push_back((addresses[me], packet.contents.to_vec()))
                            }
                            Output::Event(Event::RtpPacket(packet)) => {
                                assert_eq!(*packet.seq_no, 65_486 + heard.len() as u64);
                                heard.push(packet.payload[1]);
                            }
                            Output::Event(_) => {}
                        }
                    }
                }
                if heard.len() == 100 {
                    break;
                }
            }
            assert_eq!(heard, (0..100).collect::<Vec<u8>>(), "{version}");
        }
    }
}
