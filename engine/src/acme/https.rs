// SPDX-License-Identifier: Apache-2.0
//! One HTTPS request at a time, with limits for everything that a server can send.
//! Follows no redirect, and says nothing about what went wrong beyond its kind.

use super::{
    problem::{Code, Failure},
    times,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use hyper::{
    body::{Body as _, Incoming},
    client::conn::http1,
    header::{
        HeaderMap, HeaderValue, AUTHORIZATION, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST,
        RETRY_AFTER, USER_AGENT,
    },
    Method, Request, StatusCode,
};
use hyper_util::rt::TokioIo;
use rustls::pki_types::{pem::PemObject, CertificateDer, ServerName};
use std::{
    future::poll_fn,
    io::Read as _,
    net::{SocketAddr, ToSocketAddrs},
    pin::Pin,
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpStream, sync::oneshot, task::JoinSet, time::timeout};
use tokio_rustls::TlsConnector;
use url::Url;

/// Where Debian and Fedora, and what is made from them, keep all of them.
const SYSTEM: [&str; 2] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
];
const MAX_ROOTS_FILE: u64 = 8 * 1024 * 1024;
const MAX_BODY: usize = 256 * 1024;
const LIMIT: Duration = Duration::from_secs(30);
const CONNECT: Duration = Duration::from_secs(8);

pub(super) struct Reply {
    pub(super) status: StatusCode,
    pub(super) headers: HeaderMap,
    pub(super) body: Vec<u8>,
}

impl Reply {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }

    pub(super) fn wait(&self, now: u64) -> Option<u64> {
        times::retry_after(self.headers.get(RETRY_AFTER)?.to_str().ok()?, now)
    }
}

pub(super) struct Call<'a> {
    pub(super) method: Method,
    pub(super) url: &'a str,
    /// Goes only into the header `Authorization`.
    pub(super) bearer: Option<&'a str>,
    /// Its type and its text.
    pub(super) body: Option<(&'static str, String)>,
}

#[derive(Clone)]
pub(super) struct Https(TlsConnector);

impl Https {
    /// Trusts the authorities of this computer, or only `own`, in PEM.
    pub(super) fn new(own: Option<&str>) -> Result<Self, Failure> {
        let system;
        let pem = match own {
            Some(pem) => pem.as_bytes(),
            None => {
                system = SYSTEM.iter().find_map(read);
                system.as_deref().ok_or(Code::NoInternet)?
            }
        };
        let mut roots = rustls::RootCertStore::empty();
        // One old certificate that cannot be used must not spoil the others.
        roots.add_parsable_certificates(CertificateDer::pem_slice_iter(pem).flatten());
        if roots.is_empty() {
            return Err(Code::AuthorityRefused.into());
        }
        #[allow(deprecated, reason = "classical TLS, as everywhere in the engine")]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| Code::NoInternet)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.resumption = rustls::client::Resumption::disabled();
        Ok(Self(TlsConnector::from(Arc::new(config))))
    }

    /// Any whole answer is a success here, whatever its status is.
    pub(super) async fn send(&self, call: Call<'_>) -> Result<Reply, Failure> {
        timeout(LIMIT, self.send_inner(call))
            .await
            .map_err(|_| Code::NoInternet)?
            .map_err(Failure::from)
    }

    async fn send_inner(&self, call: Call<'_>) -> Result<Reply, Code> {
        const FAILED: Code = Code::NoInternet;
        let url = parse(call.url).ok_or(Code::AuthorityFailed)?;
        let host = url.host_str().ok_or(FAILED)?;
        let port = url.port_or_known_default().ok_or(FAILED)?;
        let socket = connect(lookup(host, port).await?).await?;
        let name = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let name = ServerName::try_from(name).map_err(|_| FAILED)?;
        let stream = self.0.connect(name, socket).await;
        let stream = stream.map_err(|error| explain(&error))?;
        let mut builder = http1::Builder::new();
        builder.max_buf_size(64 * 1024);
        let connection = builder.handshake::<_, String>(TokioIo::new(stream)).await;
        let (mut sender, connection) = connection.map_err(|_| FAILED)?;
        // Ends with this call, also if that is dropped.
        let mut driver = JoinSet::new();
        driver.spawn(connection);

        let target = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        let mut request = Request::builder()
            .method(call.method)
            .uri(target)
            .header(HOST, authority)
            .header(USER_AGENT, concat!("cassist/", env!("CARGO_PKG_VERSION")))
            .header(CONNECTION, "close");
        if let Some(bearer) = call.bearer {
            let value = zeroize::Zeroizing::new(format!("Bearer {bearer}"));
            let mut value = HeaderValue::from_str(&value).map_err(|_| Code::TokenRefused)?;
            value.set_sensitive(true);
            request = request.header(AUTHORIZATION, value);
        }
        let mut text = String::new();
        if let Some((kind, body)) = call.body {
            request = request
                .header(CONTENT_TYPE, kind)
                .header(CONTENT_LENGTH, body.len());
            text = body;
        }
        let request = request.body(text).map_err(|_| Code::AuthorityFailed)?;
        let response = sender.send_request(request).await.map_err(|_| FAILED)?;
        let (head, body) = response.into_parts();
        Ok(Reply {
            status: head.status,
            headers: head.headers,
            body: collect(body).await?,
        })
    }
}

/// Only the certificates in this text, written again. A key that somebody pasted with
/// them must not be kept or shown. `None` if there is none that can be used.
pub(super) fn only_certificates(pem: &str) -> Option<String> {
    let found = CertificateDer::pem_slice_iter(pem.as_bytes()).flatten();
    let usable = found.filter(|der| webpki::anchor_from_trusted_cert(der).is_ok());
    let mut text = String::new();
    for der in usable {
        text.push_str("-----BEGIN CERTIFICATE-----\n");
        for line in STANDARD.encode(&der).as_bytes().chunks(64) {
            text.push_str(std::str::from_utf8(line).ok()?);
            text.push('\n');
        }
        text.push_str("-----END CERTIFICATE-----\n");
    }
    (!text.is_empty()).then_some(text)
}

/// A certificate that seems to be too old or too new means that our clock is wrong: the
/// servers asked here are used by many others.
fn explain(error: &std::io::Error) -> Code {
    use rustls::{CertificateError as Reason, Error};
    let inner = error.get_ref().and_then(|error| error.downcast_ref());
    match inner {
        Some(Error::InvalidCertificate(
            Reason::Expired
            | Reason::ExpiredContext { .. }
            | Reason::NotValidYet
            | Reason::NotValidYetContext { .. },
        )) => Code::ClockWrong,
        _ => Code::NoInternet,
    }
}

/// Only `https`, and without a user or a password in it.
pub(super) fn parse(url: &str) -> Option<Url> {
    let parsed = Url::parse(url).ok().filter(|_| url.len() <= 2048)?;
    let plain = parsed.scheme() == "https"
        && parsed.has_host()
        && parsed.username().is_empty()
        && parsed.password().is_none();
    plain.then_some(parsed)
}

async fn collect(mut body: Incoming) -> Result<Vec<u8>, Code> {
    let mut bytes = Vec::new();
    while let Some(frame) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let Ok(data) = frame.map_err(|_| Code::NoInternet)?.into_data() else {
            continue;
        };
        if bytes.len() + data.len() > MAX_BODY {
            return Err(Code::AuthorityFailed);
        }
        bytes.extend_from_slice(&data);
    }
    Ok(bytes)
}

/// On a thread of its own, because the system's way to ask blocks.
pub(super) async fn lookup(host: &str, port: u16) -> Result<Vec<SocketAddr>, Code> {
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let (answer, answered) = oneshot::channel();
    std::thread::Builder::new()
        .name("cassist-lookup".into())
        .spawn(move || {
            let found = (host.as_str(), port).to_socket_addrs();
            let _ = answer.send(found.map(|found| found.take(8).collect::<Vec<_>>()));
        })
        .map_err(|_| Code::NoInternet)?;
    let found = answered.await.map_err(|_| Code::NoInternet)?;
    found
        .ok()
        .filter(|found| !found.is_empty())
        .ok_or(Code::NoInternet)
}

/// One after the other, since many homes have IPv6 addresses that lead nowhere.
async fn connect(addresses: Vec<SocketAddr>) -> Result<TcpStream, Code> {
    for address in addresses {
        if let Ok(Ok(socket)) = timeout(CONNECT, TcpStream::connect(address)).await {
            return Ok(socket);
        }
    }
    Err(Code::NoInternet)
}

fn read(path: &&'static str) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(MAX_ROOTS_FILE).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

#[test]
fn takes_only_plain_https_addresses() {
    for good in ["https://acme.example/dir", "https://[::1]:14000/dir?x=1"] {
        assert!(parse(good).is_some(), "{good}");
    }
    let long = format!("https://a.example/{}", "x".repeat(3000));
    for bad in [
        "http://acme.example/",
        "https://user@acme.example/",
        "https://:secret@acme.example/",
        "file:///etc/passwd",
        "/relative",
        "",
        &long,
    ] {
        assert!(parse(bad).is_none(), "{bad}");
    }
}
