// SPDX-License-Identifier: Apache-2.0
//! The part of RFC 8555 that a client of one name needs, and RFC 9773.

use super::{
    https::{parse, Call, Https, Reply},
    jose::{encode, AccountKey, Signer},
    problem::{Code, Failure},
    store::{Authority, Certificate, RenewalInfo},
    times,
};
use hyper::{Method, StatusCode};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use x509_parser::{extensions::ParsedExtension, parse_x509_certificate};

const JOSE: &str = "application/jose+json";
/// How often a stale number is replaced by a new one.
const NONCES: usize = 4;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Directory {
    new_nonce: String,
    new_account: String,
    new_order: String,
    renewal_info: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Order {
    pub(super) status: String,
    #[serde(default)]
    pub(super) identifiers: Vec<Identifier>,
    #[serde(default)]
    pub(super) authorizations: Vec<String>,
    #[serde(default)]
    pub(super) finalize: String,
    pub(super) certificate: Option<String>,
    pub(super) error: Option<Refusal>,
}

#[derive(Deserialize)]
pub(super) struct Identifier {
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) value: String,
}

#[derive(Deserialize)]
pub(super) struct Authorization {
    pub(super) status: String,
    #[serde(default)]
    pub(super) challenges: Vec<Challenge>,
}

#[derive(Deserialize)]
pub(super) struct Challenge {
    #[serde(rename = "type")]
    pub(super) kind: String,
    #[serde(default)]
    pub(super) url: String,
    #[serde(default)]
    pub(super) token: String,
    #[serde(default)]
    pub(super) status: String,
    pub(super) error: Option<Refusal>,
}

/// Only the kind is ever read. The rest is text from outside.
#[derive(Default, Deserialize)]
pub(super) struct Refusal {
    #[serde(default, rename = "type")]
    kind: String,
}

impl Refusal {
    fn word(&self) -> &str {
        self.kind
            .strip_prefix("urn:ietf:params:acme:error:")
            .unwrap_or_default()
    }

    /// What it means where a proof was checked.
    pub(super) fn of_proof(&self, is_http: bool) -> Code {
        match self.word() {
            "caa" => Code::CaaRefused,
            "rejectedIdentifier" | "unsupportedIdentifier" => Code::NameRefused,
            "connection" | "tls" | "dns" if is_http => Code::NotReachable,
            _ => Code::CheckFailed,
        }
    }

    fn of_request(&self, status: StatusCode) -> Code {
        match self.word() {
            "rateLimited" => Code::RateLimited,
            "caa" => Code::CaaRefused,
            "rejectedIdentifier" | "unsupportedIdentifier" => Code::NameRefused,
            "unauthorized"
            | "externalAccountRequired"
            | "userActionRequired"
            | "invalidContact"
            | "accountDoesNotExist" => Code::AuthorityRefused,
            _ if status == StatusCode::TOO_MANY_REQUESTS => Code::RateLimited,
            _ => Code::AuthorityFailed,
        }
    }
}

/// A failure with the word of the authority, for the few that need more than a code.
pub(super) struct Trouble {
    pub(super) failure: Failure,
    word: String,
}

impl Trouble {
    /// The authority has forgotten the account, as staging servers do now and then.
    pub(super) fn is_unknown_account(&self) -> bool {
        self.word == "accountDoesNotExist"
    }
}

impl<T: Into<Failure>> From<T> for Trouble {
    fn from(failure: T) -> Self {
        Self {
            failure: failure.into(),
            word: String::new(),
        }
    }
}

pub(super) struct Client {
    https: Https,
    directory: Directory,
    key: AccountKey,
    pub(super) account: Option<String>,
    nonce: Option<String>,
    now: u64,
}

fn read<T: DeserializeOwned>(reply: &Reply) -> Result<T, Code> {
    serde_json::from_slice(&reply.body).map_err(|_| Code::AuthorityFailed)
}

/// An address that the authority sent.
fn checked(url: Option<&str>) -> Result<String, Code> {
    let url = url.filter(|url| parse(url).is_some());
    url.map(str::to_owned).ok_or(Code::AuthorityFailed)
}

fn refused(reply: &Reply, now: u64) -> Trouble {
    let refusal: Refusal = read(reply).unwrap_or_default();
    let code = refusal.of_request(reply.status);
    let is_wait = code == Code::RateLimited || reply.status == StatusCode::SERVICE_UNAVAILABLE;
    Trouble {
        failure: Failure {
            code: if is_wait { Code::RateLimited } else { code },
            wait: is_wait.then(|| reply.wait(now).unwrap_or(times::HOUR)),
        },
        word: refusal.word().to_owned(),
    }
}

impl Client {
    pub(super) async fn open(
        authority: &Authority,
        key: AccountKey,
        account: Option<String>,
        now: u64,
    ) -> Result<Self, Trouble> {
        let https = Https::new(authority.root.as_deref())?;
        let reply = https.send(get(&authority.directory)).await?;
        if !reply.status.is_success() {
            return Err(refused(&reply, now));
        }
        let directory: Directory = read(&reply)?;
        for url in [
            &directory.new_nonce,
            &directory.new_account,
            &directory.new_order,
        ] {
            checked(Some(url))?;
        }
        Ok(Self {
            https,
            directory,
            key,
            account,
            nonce: None,
            now,
        })
    }

    pub(super) fn authorization(&self, token: &str) -> String {
        self.key.authorization(token)
    }

    async fn fresh_nonce(&mut self) -> Result<String, Trouble> {
        if let Some(nonce) = self.nonce.take() {
            return Ok(nonce);
        }
        let mut call = get(&self.directory.new_nonce);
        call.method = Method::HEAD;
        let reply = self.https.send(call).await?;
        if !reply.status.is_success() {
            return Err(refused(&reply, self.now));
        }
        let nonce = reply.header("Replay-Nonce").and_then(usable_nonce);
        Ok(nonce.ok_or(Code::AuthorityFailed)?)
    }

    /// Without `payload`, this only reads.
    async fn post(&mut self, url: &str, payload: Option<&Value>) -> Result<Reply, Trouble> {
        for _ in 0..NONCES {
            let nonce = self.fresh_nonce().await?;
            let signer = match &self.account {
                Some(account) => Signer::Account(account),
                None => Signer::Key,
            };
            let body = self.key.sign(&signer, &nonce, url, payload)?;
            let call = Call {
                method: Method::POST,
                url,
                bearer: None,
                body: Some((JOSE, body)),
            };
            let reply = self.https.send(call).await?;
            self.nonce = reply.header("Replay-Nonce").and_then(usable_nonce);
            if reply.status.is_success() {
                return Ok(reply);
            }
            let trouble = refused(&reply, self.now);
            if trouble.word != "badNonce" {
                return Err(trouble);
            }
        }
        Err(Code::AuthorityFailed.into())
    }

    /// Makes the account, or finds the one that this key has already.
    pub(super) async fn register(&mut self, authority: &Authority) -> Result<String, Trouble> {
        // The owner agreed on the screen, or nothing would have come this far.
        let mut payload = json!({"termsOfServiceAgreed": true});
        let url = self.directory.new_account.clone();
        if let Some((id, secret)) = &authority.customer {
            payload["externalAccountBinding"] = self.key.bind(id, secret.show(), &url)?;
        }
        self.account = None;
        let reply = self.post(&url, Some(&payload)).await?;
        let account = checked(reply.header("Location"))?;
        self.account = Some(account.clone());
        Ok(account)
    }

    /// Returns its address too. `before` is the certificate that this one is for.
    pub(super) async fn order(
        &mut self,
        name: &str,
        before: Option<&Certificate>,
    ) -> Result<(String, Order), Trouble> {
        let mut payload = json!({"identifiers": [{"type": "dns", "value": name}]});
        let before = before.filter(|_| self.directory.renewal_info.is_some());
        if let Some(id) = before.and_then(renewal_id) {
            payload["replaces"] = json!(id);
        }
        let url = self.directory.new_order.clone();
        let mut reply = self.post(&url, Some(&payload)).await;
        let may_be_that = matches!(&reply, Err(trouble) if !matches!(
            trouble.failure.code,
            Code::RateLimited | Code::NoInternet | Code::ClockWrong
        ) && !trouble.is_unknown_account());
        if may_be_that && payload.get("replaces").is_some() {
            // Only a hint, which must never keep anybody from a certificate.
            payload
                .as_object_mut()
                .map(|payload| payload.remove("replaces"));
            reply = self.post(&url, Some(&payload)).await;
        }
        let reply = reply?;
        Ok((checked(reply.header("Location"))?, order_for(&reply, name)?))
    }

    /// Also returns how many seconds to wait before the next look.
    pub(super) async fn read_order(
        &mut self,
        url: &str,
        name: &str,
    ) -> Result<(Order, Option<u64>), Trouble> {
        let reply = self.post(url, None).await?;
        Ok((order_for(&reply, name)?, reply.wait(self.now)))
    }

    pub(super) async fn read_authorization(
        &mut self,
        url: &str,
    ) -> Result<(Authorization, Option<u64>), Trouble> {
        let reply = self.post(&checked(Some(url))?, None).await?;
        Ok((read(&reply)?, reply.wait(self.now)))
    }

    /// The proof is in place, and may be checked.
    pub(super) async fn answer(&mut self, challenge: &str) -> Result<(), Trouble> {
        let url = checked(Some(challenge))?;
        self.post(&url, Some(&json!({}))).await.map(drop)
    }

    pub(super) async fn finalize(&mut self, url: &str, request: &[u8]) -> Result<(), Trouble> {
        let url = checked(Some(url))?;
        let payload = json!({"csr": encode(request)});
        self.post(&url, Some(&payload)).await.map(drop)
    }

    /// The chain in PEM.
    pub(super) async fn download(&mut self, url: Option<&str>) -> Result<Vec<u8>, Trouble> {
        Ok(self.post(&checked(url)?, None).await?.body)
    }

    /// When the authority wants this certificate to be replaced. `None` if it does not
    /// say.
    pub(super) async fn renewal(&self, certificate: &Certificate) -> Option<RenewalInfo> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Info {
            suggested_window: Window,
        }
        #[derive(Deserialize)]
        struct Window {
            start: String,
            end: String,
        }
        let base = checked(self.directory.renewal_info.as_deref()).ok()?;
        let url = format!(
            "{}/{}",
            base.trim_end_matches('/'),
            renewal_id(certificate)?
        );
        let reply = self.https.send(get(&url)).await.ok()?;
        let wait = reply.wait(self.now);
        let info: Info = read(&reply).ok().filter(|_| reply.status.is_success())?;
        let window = info.suggested_window;
        let (start, end) = (times::rfc3339(&window.start)?, times::rfc3339(&window.end)?);
        // RFC 9773, section 4.3.2: reasonable limits, and six hours without an answer.
        let wait = wait.unwrap_or(6 * times::HOUR);
        (start < end).then(|| RenewalInfo {
            start,
            end,
            check: self.now + wait.clamp(times::HOUR, times::DAY),
        })
    }
}

fn get(url: &str) -> Call<'_> {
    Call {
        method: Method::GET,
        url,
        bearer: None,
        body: None,
    }
}

fn usable_nonce(nonce: &str) -> Option<String> {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
    let usable = (1..=512).contains(&nonce.len()) && nonce.bytes().all(plain);
    usable.then(|| nonce.to_owned())
}

/// An order for this name and no other.
fn order_for(reply: &Reply, name: &str) -> Result<Order, Code> {
    let order: Order = read(reply)?;
    let [identifier] = order.identifiers.as_slice() else {
        return Err(Code::AuthorityFailed);
    };
    let fits = identifier.kind == "dns" && identifier.value.eq_ignore_ascii_case(name);
    fits.then_some(order).ok_or(Code::AuthorityFailed)
}

/// RFC 9773, section 4.1.
fn renewal_id(certificate: &Certificate) -> Option<String> {
    let (_, leaf) = parse_x509_certificate(certificate.chain.first()?).ok()?;
    let authority =
        leaf.extensions()
            .iter()
            .find_map(|extension| match extension.parsed_extension() {
                ParsedExtension::AuthorityKeyIdentifier(id) => Some(id.key_identifier.as_ref()?.0),
                _ => None,
            })?;
    Some(format!(
        "{}.{}",
        encode(authority),
        encode(leaf.raw_serial())
    ))
}

/// The example of RFC 9773, section 4.1.
#[test]
fn names_a_certificate_for_its_renewal() {
    let mut params = rcgen::CertificateParams::new(["a.example.com".to_owned()]).unwrap();
    let serial = [0x00, 0x87, 0x65, 0x43, 0x21];
    params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));
    params.use_authority_key_identifier_extension = true;
    let id = "69885b6b87464041e1b37b847ba0ae2cde01c8d4";
    let id: Vec<u8> = (0..20)
        .map(|at| u8::from_str_radix(&id[2 * at..2 * at + 2], 16).unwrap())
        .collect();
    params.key_identifier_method = rcgen::KeyIdMethod::PreSpecified(id);
    let key = rcgen::KeyPair::generate().unwrap();
    let certificate = Certificate {
        chain: vec![params.self_signed(&key).unwrap().der().to_vec()],
        ..Certificate::default()
    };
    let expected = "aYhba4dGQEHhs3uEe6CuLN4ByNQ.AIdlQyE";
    assert_eq!(renewal_id(&certificate).as_deref(), Some(expected));
}
