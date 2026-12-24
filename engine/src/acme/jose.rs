// SPDX-License-Identifier: Apache-2.0
//! Signed requests: RFC 7515 with ES256, as RFC 8555 section 6.2 needs them.

use super::problem::Code;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::{
    hmac,
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair as _, ECDSA_P256_SHA256_FIXED_SIGNING},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub(super) fn encode(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The key of the account. No `Debug`, so that it cannot be printed.
pub(super) struct AccountKey(EcdsaKeyPair);

/// Who signs: the key itself for a new account, and afterwards its address.
pub(super) enum Signer<'a> {
    Key,
    Account(&'a str),
}

impl AccountKey {
    /// PKCS#8.
    pub(super) fn generate() -> Result<Zeroizing<Vec<u8>>, Code> {
        let key =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new());
        let key = key.map_err(|_| Code::AuthorityFailed)?;
        Ok(Zeroizing::new(key.as_ref().to_vec()))
    }

    pub(super) fn parse(der: &[u8]) -> Result<Self, Code> {
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der, &SystemRandom::new())
            .map(Self)
            .map_err(|_| Code::SettingsLost)
    }

    /// The members in the order that RFC 7638 needs.
    fn jwk(&self) -> String {
        let point = &self.0.public_key().as_ref()[1..];
        let (x, y) = point.split_at(32);
        format!(
            r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
            encode(x),
            encode(y)
        )
    }

    fn jwk_value(&self) -> serde_json::Value {
        serde_json::from_str(&self.jwk()).expect("fixed form")
    }

    /// What proves that the holder of this account answers. RFC 8555, section 8.1.
    pub(super) fn authorization(&self, token: &str) -> String {
        format!("{token}.{}", encode(Sha256::digest(self.jwk())))
    }

    /// Without `payload`, this only reads ("POST-as-GET").
    pub(super) fn sign(
        &self,
        signer: &Signer<'_>,
        nonce: &str,
        url: &str,
        payload: Option<&serde_json::Value>,
    ) -> Result<String, Code> {
        let mut head = json!({"alg": "ES256", "nonce": nonce, "url": url});
        match signer {
            Signer::Key => head["jwk"] = self.jwk_value(),
            Signer::Account(address) => head["kid"] = json!(address),
        }
        let head = encode(head.to_string());
        let payload = payload.map_or(String::new(), |payload| encode(payload.to_string()));
        let signature = self
            .0
            .sign(&SystemRandom::new(), format!("{head}.{payload}").as_bytes())
            .map_err(|_| Code::AuthorityFailed)?;
        Ok(json!({
            "protected": head, "payload": payload, "signature": encode(signature)
        })
        .to_string())
    }

    /// Ties this account to a customer number that some authorities want. RFC 8555,
    /// section 7.3.4.
    pub(super) fn bind(
        &self,
        id: &str,
        secret: &str,
        url: &str,
    ) -> Result<serde_json::Value, Code> {
        let secret = URL_SAFE_NO_PAD.decode(secret.trim_end_matches('='));
        let secret = Zeroizing::new(secret.map_err(|_| Code::AuthorityRefused)?);
        let head = encode(json!({"alg": "HS256", "kid": id, "url": url}).to_string());
        let payload = encode(self.jwk());
        let key = hmac::Key::new(hmac::HMAC_SHA256, &secret);
        let tag = hmac::sign(&key, format!("{head}.{payload}").as_bytes());
        Ok(json!({"protected": head, "payload": payload, "signature": encode(tag)}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};

    #[test]
    fn signs_what_it_says() {
        let key = AccountKey::parse(&AccountKey::generate().unwrap()).unwrap();
        let signed = |signer, payload: Option<&serde_json::Value>| {
            let text = key
                .sign(&signer, "n1", "https://a.invalid/x", payload)
                .unwrap();
            let body: serde_json::Value = serde_json::from_str(&text).unwrap();
            let part = |name: &str| body[name].as_str().unwrap().to_owned();
            let input = format!("{}.{}", part("protected"), part("payload"));
            let signature = URL_SAFE_NO_PAD.decode(part("signature")).unwrap();
            UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key.0.public_key().as_ref())
                .verify(input.as_bytes(), &signature)
                .unwrap();
            let head = URL_SAFE_NO_PAD.decode(part("protected")).unwrap();
            let head: serde_json::Value = serde_json::from_slice(&head).unwrap();
            (head, part("payload"))
        };
        let (head, payload) = signed(Signer::Key, Some(&json!({})));
        assert_eq!(payload, encode("{}"));
        assert_eq!(
            (&head["nonce"], &head["alg"]),
            (&json!("n1"), &json!("ES256"))
        );
        assert_eq!(head["jwk"], key.jwk_value());
        assert!(head.get("kid").is_none());
        let (head, payload) = signed(Signer::Account("https://a.invalid/1"), None);
        assert_eq!(payload, "");
        assert_eq!(head["kid"], json!("https://a.invalid/1"));
        assert!(head.get("jwk").is_none());
        assert!(key.authorization("tok").starts_with("tok."));
        assert!(AccountKey::parse(b"nonsense").is_err());
        assert!(key.bind("id", "***", "https://a.invalid").is_err());
        assert!(key.bind("id", "c2VjcmV0", "https://a.invalid").is_ok());
    }
}
