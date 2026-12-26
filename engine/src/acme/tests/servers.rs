// SPDX-License-Identifier: Apache-2.0
//! A synthetic authority, DNS and Cloudflare, in one place, so that a record written at
//! one is what the others see. All of it only on this computer.

use super::super::jose::encode;
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use domain::base::{Message, Rtype};
use rcgen::{CertificateParams, CertifiedIssuer, KeyPair, PublicKeyData, SignatureAlgorithm};
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_FIXED};
use rustls::pki_types::PrivatePkcs8KeyDer;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream, UdpSocket},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};
use x509_parser::{
    certification_request::X509CertificationRequest, prelude::FromDer, time::ASN1Time,
};

pub(super) const TOKEN: &str = "synthetic-token";
pub(super) const NOW: u64 = 1_800_000_000;

pub(super) struct Canned {
    pub(super) status: u16,
    pub(super) headers: String,
    pub(super) body: Vec<u8>,
}

pub(super) fn pem(label: &str, der: &[u8]) -> String {
    let text = STANDARD.encode(der);
    let lines = text.as_bytes().chunks(64).map(String::from_utf8_lossy);
    let lines: Vec<_> = lines.collect();
    let lines = lines.join("\n");
    format!("-----BEGIN {label}-----\n{lines}\n-----END {label}-----\n")
}

/// An error as an authority sends it.
pub(super) fn problem(status: u16, kind: &str, headers: &str) -> Canned {
    let kind = format!("urn:ietf:params:acme:error:{kind}");
    Canned {
        status,
        headers: headers.into(),
        body: json!({"type": kind, "detail": "SECRET DETAIL"})
            .to_string()
            .into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Death {
    /// The request never arrives.
    Before,
    /// It takes effect, but nobody hears the answer.
    After,
}

pub(super) struct Order {
    pub(super) name: String,
    pub(super) replaces: Option<String>,
    account: usize,
    status: &'static str,
    authorization: &'static str,
    is_http: bool,
    chain: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) kind: String,
    pub(super) content: String,
}

pub(super) struct Inner {
    pub(super) requests: Vec<String>,
    /// Answers instead of the real ones, for requests that begin like this.
    pub(super) canned: HashMap<&'static str, VecDeque<Canned>>,
    pub(super) dies_at: Option<(usize, Death)>,
    pub(super) accounts: Vec<Value>,
    pub(super) orders: Vec<Order>,
    pub(super) records: Vec<Entry>,
    pub(super) zones: Vec<&'static str>,
    pub(super) cnames: HashMap<&'static str, &'static str>,
    pub(super) window: Option<(&'static str, &'static str)>,
    /// Of the certificates, in seconds.
    pub(super) life: u64,
    /// By the clock of the authority.
    pub(super) now: u64,
    /// So many questions for the record are answered with the old state.
    pub(super) dns_lags: usize,
    /// Says over UDP only that the answer is too long for that.
    pub(super) dns_cuts: bool,
    /// The token may write only proofs.
    pub(super) refuses_addresses: bool,
    /// Every question reaches the router's resolver, whomever it is for.
    pub(super) dns_is_in_the_way: bool,
    /// Every name without a record of its own leads there.
    pub(super) wildcard: Option<&'static str>,
    /// Where the authority looks for a proof by HTTP.
    pub(super) http: Option<SocketAddr>,
    nonces: HashSet<String>,
    counter: usize,
}

pub(super) struct Servers {
    pub(super) inner: Mutex<Inner>,
    pub(super) is_dead: Arc<AtomicBool>,
    pub(super) https: SocketAddr,
    pub(super) dns: SocketAddr,
    /// The only certificate to trust, in PEM.
    pub(super) root: String,
    authority: CertifiedIssuer<'static, KeyPair>,
}

/// The key in a request for a certificate.
struct Public(Vec<u8>);

impl PublicKeyData for Public {
    fn der_bytes(&self) -> &[u8] {
        &self.0
    }
    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

type Reply = (u16, String, Vec<u8>);

fn answer(status: u16, body: &Value) -> Reply {
    (status, String::new(), body.to_string().into())
}

impl Servers {
    pub(super) fn start() -> Arc<Self> {
        let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let key = PrivatePkcs8KeyDer::from(made.signing_key.serialize_der());
        let config = rustls::ServerConfig::builder_with_provider(crate::lan_service::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![made.cert.der().clone()], key.into())
            .unwrap();
        let mut params = CertificateParams::new([]).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        // The same number for both, which another test may have for one of them.
        let (socket, long) = std::iter::repeat_with(|| {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            let long = TcpListener::bind(socket.local_addr().unwrap());
            long.ok().map(|long| (socket, long))
        })
        .flatten()
        .next()
        .unwrap();
        let servers = Arc::new(Self {
            inner: Mutex::new(Inner {
                requests: Vec::new(),
                canned: HashMap::new(),
                dies_at: None,
                accounts: Vec::new(),
                orders: Vec::new(),
                records: Vec::new(),
                zones: vec!["example.com"],
                cnames: HashMap::new(),
                window: None,
                life: 90 * 24 * 3600,
                now: NOW,
                dns_lags: 0,
                dns_cuts: false,
                refuses_addresses: false,
                dns_is_in_the_way: false,
                wildcard: None,
                http: None,
                nonces: HashSet::new(),
                counter: 0,
            }),
            is_dead: Arc::default(),
            https: listener.local_addr().unwrap(),
            dns: socket.local_addr().unwrap(),
            root: pem("CERTIFICATE", made.cert.der()),
            authority: CertifiedIssuer::self_signed(params, key).unwrap(),
        });
        // Each ends at the first connection after the servers are dropped.
        let (weak, config) = (Arc::downgrade(&servers), Arc::new(config));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let Some(own) = weak.upgrade() else { return };
                let config = Arc::clone(&config);
                std::thread::spawn(move || own.serve(stream, config));
            }
        });
        let weak = Arc::downgrade(&servers);
        std::thread::spawn(move || loop {
            let mut buffer = [0; 1500];
            let Ok((length, from)) = socket.recv_from(&mut buffer) else {
                continue;
            };
            let Some(own) = weak.upgrade() else { return };
            if let Some(mut answer) = own.resolve(&buffer[..length]) {
                if own.lock().dns_cuts {
                    answer[2] |= 2;
                    answer.truncate(length);
                    answer[7] = 0;
                }
                let _ = socket.send_to(&answer, from);
            }
        });
        let weak = Arc::downgrade(&servers);
        std::thread::spawn(move || {
            for mut stream in long.incoming().flatten() {
                let Some(own) = weak.upgrade() else { return };
                std::thread::spawn(move || {
                    let mut length = [0; 2];
                    while stream.read_exact(&mut length).is_ok() {
                        let mut question = vec![0; u16::from_be_bytes(length).into()];
                        stream.read_exact(&mut question).unwrap();
                        let answer = own.resolve(&question).unwrap_or_default();
                        let length = u16::try_from(answer.len()).unwrap().to_be_bytes();
                        stream
                            .write_all(&[&length, answer.as_slice()].concat())
                            .unwrap();
                    }
                });
            }
        });
        servers
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    pub(super) fn url(&self, path: &str) -> String {
        format!("https://{}{path}", self.https)
    }

    pub(super) fn say(&self, to: &'static str, canned: Canned) {
        self.lock().canned.entry(to).or_default().push_back(canned);
    }

    pub(super) fn count(&self, beginning: &str) -> usize {
        let inner = self.lock();
        let requests = inner.requests.iter();
        requests.filter(|line| line.starts_with(beginning)).count()
    }

    fn serve(&self, stream: TcpStream, config: Arc<rustls::ServerConfig>) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let connection = rustls::ServerConnection::new(config).unwrap();
        let mut tls = rustls::StreamOwned::new(connection, stream);
        let (mut bytes, mut buffer) = (Vec::new(), [0; 4096]);
        let (method, target, bearer, start, length) = loop {
            let mut slots = [httparse::EMPTY_HEADER; 32];
            let mut request = httparse::Request::new(&mut slots);
            if let Ok(httparse::Status::Complete(start)) = request.parse(&bytes) {
                let header = |name: &str| {
                    let mut found = request.headers.iter();
                    let found = found.find(|header| header.name.eq_ignore_ascii_case(name));
                    found.map(|header| String::from_utf8(header.value.to_vec()).unwrap())
                };
                let length = header("Content-Length").map_or(0, |length| length.parse().unwrap());
                break (
                    request.method.unwrap().to_owned(),
                    request.path.unwrap().to_owned(),
                    header("Authorization"),
                    start,
                    length,
                );
            }
            match tls.read(&mut buffer) {
                Ok(read) if read > 0 => bytes.extend_from_slice(&buffer[..read]),
                _ => return,
            }
        };
        while bytes.len() < start + length {
            match tls.read(&mut buffer) {
                Ok(read) if read > 0 => bytes.extend_from_slice(&buffer[..read]),
                _ => return,
            }
        }
        if self.is_dead.load(Ordering::SeqCst) {
            return;
        }
        let line = format!("{method} {target}");
        let death = {
            let mut inner = self.lock();
            inner.requests.push(line.clone());
            let count = inner.requests.len();
            inner.dies_at.filter(|(at, _)| *at + 1 == count)
        };
        if let Some((_, death)) = death {
            self.is_dead.store(true, Ordering::SeqCst);
            if death == Death::Before {
                return;
            }
        }
        let canned = {
            let mut inner = self.lock();
            let mut canned = inner.canned.iter_mut();
            let canned = canned.find(|(to, _)| line.starts_with(**to));
            canned.and_then(|(_, canned)| canned.pop_front())
        };
        let (status, headers, body) = match canned {
            Some(canned) => (canned.status, canned.headers, canned.body),
            None => self.handle(&method, &target, bearer.as_deref(), &bytes[start..]),
        };
        if death.is_some() {
            return;
        }
        // Every answer brings a new one, also an error.
        let nonce = {
            let mut inner = self.lock();
            inner.counter += 1;
            let nonce = format!("nonce-{}", inner.counter);
            inner.nonces.insert(nonce.clone());
            nonce
        };
        let nonce = match headers.contains("Replay-Nonce") {
            true => String::new(),
            false => format!("Replay-Nonce: {nonce}\r\n"),
        };
        let head = format!(
            "HTTP/1.1 {status} x\r\n{headers}{nonce}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = tls.write_all(head.as_bytes());
        if method != "HEAD" {
            let _ = tls.write_all(&body);
        }
        tls.conn.send_close_notify();
        let _ = tls.flush();
    }

    fn handle(&self, method: &str, target: &str, bearer: Option<&str>, body: &[u8]) -> Reply {
        if let Some(path) = target.strip_prefix("/cf") {
            return self.cloudflare(method, path, bearer, body);
        }
        assert_eq!(bearer, None, "the token is only for Cloudflare");
        match (method, target) {
            ("GET", "/dir") => answer(
                200,
                &json!({
                    "newNonce": self.url("/nonce"), "newAccount": self.url("/account"),
                    "newOrder": self.url("/order"), "renewalInfo": self.url("/ari"),
                }),
            ),
            ("HEAD", "/nonce") => (200, String::new(), Vec::new()),
            ("GET", _) if target.starts_with("/ari/") => match self.lock().window {
                Some((start, end)) => {
                    let window = json!({"suggestedWindow": {"start": start, "end": end}});
                    (
                        200,
                        "Retry-After: 21600\r\n".into(),
                        window.to_string().into(),
                    )
                }
                None => answer(404, &json!({})),
            },
            ("POST", _) => self.signed(target, body),
            _ => answer(404, &json!({})),
        }
    }

    /// Checks everything that RFC 8555 lets an authority check.
    fn signed(&self, target: &str, body: &[u8]) -> Reply {
        let refuse = |kind| {
            let canned = problem(400, kind, "");
            (canned.status, canned.headers, canned.body)
        };
        let body: Value = serde_json::from_slice(body).unwrap();
        let part = |name: &str| body[name].as_str().unwrap();
        let decoded = |name| URL_SAFE_NO_PAD.decode(part(name)).unwrap();
        let head: Value = serde_json::from_slice(&decoded("protected")).unwrap();
        assert_eq!(head["alg"], "ES256");
        assert_eq!(head["url"], self.url(target));
        let mut inner = self.lock();
        if !inner.nonces.remove(head["nonce"].as_str().unwrap()) {
            return refuse("badNonce");
        }
        let account = match head.get("kid").and_then(Value::as_str) {
            Some(kid) => {
                assert!(head.get("jwk").is_none());
                let number = kid.strip_prefix(&self.url("/account/")).unwrap();
                let number: usize = number.parse().unwrap();
                if number >= inner.accounts.len() {
                    return refuse("accountDoesNotExist");
                }
                Some(number)
            }
            None => None,
        };
        let jwk = match account {
            Some(number) => inner.accounts[number].clone(),
            None => head["jwk"].clone(),
        };
        let point = |name: &str| URL_SAFE_NO_PAD.decode(jwk[name].as_str().unwrap()).unwrap();
        let key = [vec![4], point("x"), point("y")].concat();
        let input = format!("{}.{}", part("protected"), part("payload"));
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key)
            .verify(input.as_bytes(), &decoded("signature"))
            .expect("a wrong signature");
        let payload = decoded("payload");
        let payload: Value = serde_json::from_slice(&payload).unwrap_or(Value::Null);

        if target == "/account" {
            assert_eq!(payload["termsOfServiceAgreed"], true);
            let known = inner.accounts.iter().position(|known| *known == jwk);
            let number = known.unwrap_or_else(|| {
                inner.accounts.push(jwk.clone());
                inner.accounts.len() - 1
            });
            let location = format!("Location: {}\r\n", self.url(&format!("/account/{number}")));
            return (201, location, b"{}".to_vec());
        }
        let account = account.expect("signed with the key alone");
        if target == "/order" {
            let name = payload["identifiers"][0]["value"].as_str().unwrap();
            inner.orders.push(Order {
                name: name.to_owned(),
                replaces: payload["replaces"].as_str().map(str::to_owned),
                account,
                status: "pending",
                authorization: "pending",
                is_http: false,
                chain: String::new(),
            });
            let number = inner.orders.len() - 1;
            let location = format!("Location: {}\r\n", self.url(&format!("/order/{number}")));
            return (201, location, self.show(&inner, number).to_string().into());
        }
        let (kind, number) = target[1..].split_once('/').unwrap();
        let number: usize = number.trim_end_matches("/http").parse().unwrap();
        assert_eq!(inner.orders[number].account, account);
        match kind {
            "order" => {}
            "authz" => {
                assert_eq!(payload, Value::Null);
                let order = &inner.orders[number];
                let error = json!({"type": "urn:ietf:params:acme:error:unauthorized"});
                let error = (order.authorization == "invalid").then_some(error);
                let challenge = |kind: &str, path: &str| {
                    json!({
                        "type": kind, "status": order.authorization, "error": error,
                        "url": self.url(&format!("/chall/{number}{path}")),
                        "token": format!("synthetic-challenge-{number}"),
                    })
                };
                let challenges = [
                    json!({"type": "unknown-99", "status": "pending"}),
                    challenge("http-01", "/http"),
                    challenge("dns-01", ""),
                ];
                return answer(
                    200,
                    &json!({"status": order.authorization, "challenges": challenges}),
                );
            }
            "chall" => {
                assert_eq!(payload, json!({}));
                let token = format!("synthetic-challenge-{number}");
                let thumb = format!(
                    r#"{{"crv":"P-256","kty":"EC","x":{},"y":{}}}"#,
                    jwk["x"], jwk["y"]
                );
                let expected = format!("{token}.{}", encode(Sha256::digest(thumb)));
                let is_http = target.ends_with("/http");
                let is_right = if is_http {
                    ask_http(inner.http.unwrap(), &token).ends_with(&expected)
                } else {
                    let name = format!("_acme-challenge.{}", inner.orders[number].name);
                    let name = inner.end_of(&name);
                    let value = encode(Sha256::digest(&expected));
                    let mut records = inner.records.iter();
                    records.any(|one| {
                        one.name == name
                            && one.kind == "TXT"
                            && one.content.trim_matches('"') == value
                    })
                };
                let order = &mut inner.orders[number];
                order.is_http = is_http;
                order.authorization = if is_right { "valid" } else { "invalid" };
                order.status = if is_right { "ready" } else { "invalid" };
                return answer(200, &json!({}));
            }
            "final" => {
                assert_eq!(inner.orders[number].status, "ready");
                let request = URL_SAFE_NO_PAD.decode(payload["csr"].as_str().unwrap());
                let chain = self.issue(&inner, number, &request.unwrap());
                let order = &mut inner.orders[number];
                order.chain = chain;
                order.status = "processing";
                return answer(200, &self.show(&inner, number));
            }
            "cert" => {
                return (
                    200,
                    String::new(),
                    inner.orders[number].chain.clone().into(),
                )
            }
            _ => panic!("{target}"),
        }
        let shown = self.show(&inner, number);
        if inner.orders[number].status == "processing" {
            inner.orders[number].status = "valid";
        }
        answer(200, &shown)
    }

    fn show(&self, inner: &Inner, number: usize) -> Value {
        let order = &inner.orders[number];
        let url = |kind: &str| self.url(&format!("/{kind}/{number}"));
        json!({
            "status": order.status,
            "identifiers": [{"type": "dns", "value": order.name}],
            "authorizations": [url("authz")], "finalize": url("final"),
            "certificate": (order.status == "valid").then(|| url("cert")),
        })
    }

    fn issue(&self, inner: &Inner, number: usize, request: &[u8]) -> String {
        let (_, request) = X509CertificationRequest::from_der(request).unwrap();
        let info = &request.certification_request_info;
        let key = Public(info.subject_pki.subject_public_key.data.to_vec());
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &key.0)
            .verify(info.raw, &request.signature_value.data)
            .unwrap();
        self.certify(&inner.orders[number].name, &key, inner.now, inner.life)
    }

    fn certify(&self, name: &str, key: &Public, now: u64, life: u64) -> String {
        let time = |at: u64| {
            let at = ASN1Time::from_timestamp(at.try_into().unwrap());
            at.unwrap().to_datetime()
        };
        let mut params = CertificateParams::new([name.to_owned()]).unwrap();
        params.not_before = time(now - 3600);
        params.not_after = time(now - 3600 + life);
        params.use_authority_key_identifier_extension = true;
        let leaf = params.signed_by(key, &self.authority).unwrap();
        [leaf.der(), self.authority.as_ref().der()]
            .map(|der| pem("CERTIFICATE", der))
            .concat()
    }

    /// One that nobody asked for, with another key.
    pub(super) fn foreign(&self, name: &str) -> String {
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let key = Public(key.der_bytes().to_vec());
        self.certify(name, &key, NOW, 90 * 24 * 3600)
    }

    fn cloudflare(&self, method: &str, path: &str, bearer: Option<&str>, body: &[u8]) -> Reply {
        let ok = |result: Value| answer(200, &json!({"success": true, "result": result}));
        let url = url::Url::parse(&format!("https://x{path}")).unwrap();
        let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
        let mut inner = self.lock();
        if bearer != Some(&format!("Bearer {TOKEN}")) {
            return answer(403, &json!({"success": false, "errors": [{"code": 9109}]}));
        }
        if url.path() == "/zones" {
            let zones = inner.zones.iter().enumerate();
            let zones = zones.filter(|(_, zone)| **zone == query["name"]);
            return ok(zones
                .map(|(at, zone)| json!({"id": format!("zone{at}"), "name": zone, "status": "active"}))
                .collect());
        }
        let mut parts = url.path().trim_start_matches("/zones/zone").splitn(3, '/');
        let zone = inner.zones[parts.next().unwrap().parse::<usize>().unwrap()];
        assert_eq!(parts.next(), Some("dns_records"));
        let id = parts.next();
        match (method, id) {
            ("GET", None) => {
                let found = inner
                    .records
                    .iter()
                    .filter(|one| one.name == query["name"] && one.kind == query["type"]);
                ok(found
                    .map(|one| {
                        json!({"id": one.id, "name": one.name, "type": one.kind, "content": one.content})
                    })
                    .collect())
            }
            ("POST", None) => {
                let body: Value = serde_json::from_slice(body).unwrap();
                let text = |name: &str| body[name].as_str().unwrap().to_owned();
                assert!(text("name").ends_with(zone));
                if inner.refuses_addresses && text("type") != "TXT" {
                    return answer(403, &json!({"success": false}));
                }
                inner.counter += 1;
                let entry = Entry {
                    id: format!("record{}", inner.counter),
                    name: text("name"),
                    kind: text("type"),
                    content: text("content"),
                };
                assert!(!inner.records.iter().any(|one| {
                    (&one.name, &one.kind, &one.content)
                        == (&entry.name, &entry.kind, &entry.content)
                }));
                assert!(entry.kind == "TXT" || body["proxied"] == false);
                inner.records.push(entry);
                let entry = inner.records.last().unwrap();
                ok(
                    json!({"id": entry.id, "name": entry.name, "type": entry.kind, "content": entry.content}),
                )
            }
            ("DELETE", Some(id)) => {
                let before = inner.records.len();
                inner.records.retain(|one| one.id != id);
                match inner.records.len() < before {
                    true => ok(json!({"id": id})),
                    false => answer(404, &json!({"success": false})),
                }
            }
            _ => panic!("{method} {path}"),
        }
    }

    fn resolve(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        let question = Message::from_octets(bytes).ok()?;
        let asked = question.sole_question().ok()?;
        let name = asked.qname().to_string().to_ascii_lowercase();
        let name = name.trim_end_matches('.').to_owned();
        let mut inner = self.lock();
        if self.is_dead.load(Ordering::SeqCst) {
            return None;
        }
        let wire = |name: &str| {
            let mut wire = Vec::new();
            for label in name.split('.') {
                wire.push(u8::try_from(label.len()).unwrap());
                wire.extend_from_slice(label.as_bytes());
            }
            wire.push(0);
            wire
        };
        let here = vec![127, 0, 0, 1];
        let answers: Vec<Vec<u8>> = match asked.qtype() {
            Rtype::NS if inner.zones.contains(&name.as_str()) => vec![wire(&format!("ns.{name}"))],
            Rtype::A if name.starts_with("ns.") || inner.http.is_some() => vec![here],
            Rtype::CNAME => {
                let is_own = inner.records.iter().any(|one| one.name == name);
                let wildcard = inner.wildcard.filter(|to| !is_own && *to != name);
                let to = inner.cnames.get(name.as_str()).copied().or(wildcard);
                to.map(wire).into_iter().collect()
            }
            Rtype::TXT if inner.dns_lags > 0 => {
                inner.dns_lags -= 1;
                Vec::new()
            }
            Rtype::TXT => {
                let records = inner.records.iter().filter(|one| one.name == name);
                let texts = records.map(|one| one.content.trim_matches('"').as_bytes());
                // In two parts, as a server may send it.
                texts
                    .map(|text| {
                        let (one, two) = text.split_at(text.len() / 2);
                        let part = |part: &[u8]| [&[part.len() as u8], part].concat();
                        [part(one), part(two)].concat()
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        // Without what comes after the question.
        let mut reply = bytes[..12 + wire(&name).len() + 4].to_vec();
        // The responsible server says so. Not a resolver, which is asked with recursion.
        let is_resolver = bytes[2] & 1 == 1 || inner.dns_is_in_the_way;
        reply[2] |= if is_resolver { 0x80 } else { 0x84 };
        reply[7] = answers.len() as u8;
        reply[8..12].fill(0);
        for data in answers {
            reply.extend_from_slice(&[0xc0, 12]);
            reply.extend_from_slice(&asked.qtype().to_int().to_be_bytes());
            reply.extend_from_slice(&[0, 1, 0, 0, 0, 60]);
            reply.extend_from_slice(&(data.len() as u16).to_be_bytes());
            reply.extend_from_slice(&data);
        }
        Some(reply)
    }
}

impl Drop for Servers {
    /// Wakes the threads, so that no socket stays open for the other tests.
    fn drop(&mut self) {
        for address in [self.https, self.dns] {
            let _ = TcpStream::connect(address);
        }
        if let Ok(socket) = UdpSocket::bind("127.0.0.1:0") {
            let _ = socket.send_to(&[], self.dns);
        }
    }
}

impl Inner {
    fn end_of(&self, name: &str) -> String {
        match self.cnames.get(name) {
            Some(next) => self.end_of(next),
            None => name.to_owned(),
        }
    }
}

fn ask_http(address: SocketAddr, token: &str) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    let path = format!("/.well-known/acme-challenge/{token}");
    write!(stream, "GET {path} HTTP/1.1\r\nHost: a.example.com\r\n\r\n").unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    text
}
