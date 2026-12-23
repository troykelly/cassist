//! Engine-local, pinned HTTP(S) source grants and one bounded ingest stream.
//!
//! This is not a control endpoint or an HTTP forwarder. Only the trusted engine
//! grantor may construct grants, after authenticating and authorizing a session.

use crate::file_source::{RetainedUrlWave, MAX_MEMORY_BYTES};
use hyper::{
    body::{Body, Bytes, Frame, Incoming, SizeHint},
    client::conn::http1,
    header::{
        HeaderValue, ACCEPT_ENCODING, AUTHORIZATION, CONNECTION, CONTENT_ENCODING, CONTENT_LENGTH,
        CONTENT_RANGE, COOKIE, HOST, LOCATION, TRANSFER_ENCODING,
    },
    Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use std::{
    fmt,
    future::{poll_fn, Future},
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::Poll,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::{watch, OwnedSemaphorePermit, Semaphore, SemaphorePermit},
    time::{timeout_at, Instant},
};
use tokio_rustls::{
    rustls::{
        self,
        pki_types::{CertificateDer, ServerName},
    },
    TlsConnector,
};
use url::{Host, Origin, Url};

const MAX_URL_BYTES: usize = 4096;
const MAX_ORIGINS: usize = 8;
const MAX_REDIRECTS: usize = 5;
const MAX_HEADER_BYTES: usize = 2048;
const HTTP_BUFFER_BYTES: usize = 32 * 1024;
pub const MAX_READ_BYTES: usize = 16 * 1024;
const MAX_WAIT: Duration = Duration::from_secs(30);

/// Redacted failure categories. No HTTP values or wrapped transport errors.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Error {
    InvalidPolicy,
    InvalidUrl,
    Denied,
    Busy,
    Revoked,
    Timeout,
    Transport,
    Response,
    RedirectLimit,
    BodyLimit,
    InvalidRead,
    Closed,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for Error {}

/// One exact scheme/normalized host/effective port and one approved IP. A hop
/// can use this address only; there is no runtime name resolution or fallback.
/// The grantor must obtain pins from trusted configuration, not requester DNS.
#[derive(Clone)]
pub struct OriginRule {
    origin: Origin,
    address: SocketAddr,
}

impl OriginRule {
    /// Whether it is a plain HTTP server in a private network, or on this computer.
    pub(crate) fn allows_plain_http(&self) -> bool {
        let private = match self.address.ip() {
            IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
            IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
        };
        private && matches!(&self.origin, Origin::Tuple(scheme, _, _) if scheme == "http")
    }

    pub(crate) fn destination(&self, url: &Url) -> Option<SocketAddr> {
        (self.origin == url.origin()).then_some(self.address)
    }

    pub fn new(origin: &str, ip: IpAddr) -> Result<Self, Error> {
        let url = parse_absolute(origin)?;
        if url.path() != "/" || url.query().is_some() || !permitted_ip(ip) {
            return Err(Error::InvalidPolicy);
        }
        match url.host() {
            Some(Host::Ipv4(host)) if IpAddr::V4(host) != ip => return Err(Error::InvalidPolicy),
            Some(Host::Ipv6(host)) if IpAddr::V6(host) != ip => return Err(Error::InvalidPolicy),
            _ => (),
        }
        let port = url.port_or_known_default().ok_or(Error::InvalidPolicy)?;
        if port == 0 {
            return Err(Error::InvalidPolicy);
        }
        Ok(Self {
            origin: url.origin(),
            address: SocketAddr::new(ip, port),
        })
    }
}

fn permitted_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !ip.is_unspecified()
                && ip.octets()[0] != 0
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && !ip.is_link_local()
        }
        IpAddr::V6(ip) => {
            !ip.is_unspecified()
                && !ip.is_multicast()
                && !ip.is_unicast_link_local()
                && (ip.is_loopback() || ip.to_ipv4().is_none())
        }
    }
}

/// Explicit engine-owned trust anchors for HTTPS. Does not load roots, proxy
/// settings, identities or credentials from the process environment.
#[derive(Clone)]
pub struct HttpsTrust(TlsConnector);

impl HttpsTrust {
    pub fn from_der(roots: &[&[u8]]) -> Result<Self, Error> {
        if roots.is_empty() || roots.len() > 256 {
            return Err(Error::InvalidPolicy);
        }
        let mut store = rustls::RootCertStore::empty();
        for der in roots {
            if der.len() > 16 * 1024 {
                return Err(Error::InvalidPolicy);
            }
            store
                .add(CertificateDer::from(*der))
                .map_err(|_| Error::InvalidPolicy)?;
        }
        // Use the smaller ring backend on supported targets. This is classical
        // Web PKI TLS only, with no post-quantum key exchange.
        #[allow(deprecated)]
        let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|_| Error::InvalidPolicy)?
        .with_root_certificates(store)
        .with_no_client_auth();
        cfg.resumption = rustls::client::Resumption::disabled();
        Ok(Self(TlsConnector::from(Arc::new(cfg))))
    }
}

/// Engine-owned credentials, never exposed by headers, debug or serialization.
#[derive(Clone, Default)]
pub struct PrivateHeaders {
    authorization: Option<HeaderValue>,
    cookie: Option<HeaderValue>,
    emby_token: Option<HeaderValue>,
}

impl PrivateHeaders {
    pub fn new(authorization: Option<&str>, cookie: Option<&str>) -> Result<Self, Error> {
        Ok(Self {
            authorization: authorization.map(Self::parse).transpose()?,
            cookie: cookie.map(Self::parse).transpose()?,
            emby_token: None,
        })
    }

    pub(crate) fn emby(token: &str) -> Result<Self, Error> {
        if !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        {
            return Err(Error::InvalidPolicy);
        }
        Ok(Self {
            emby_token: Some(Self::parse(token)?),
            ..Self::default()
        })
    }

    fn parse(value: &str) -> Result<HeaderValue, Error> {
        if value.is_empty() || value.len() > MAX_HEADER_BYTES {
            return Err(Error::InvalidPolicy);
        }
        let mut value = HeaderValue::from_str(value).map_err(|_| Error::InvalidPolicy)?;
        value.set_sensitive(true);
        Ok(value)
    }

    fn is_empty(&self) -> bool {
        self.authorization.is_none() && self.cookie.is_none() && self.emby_token.is_none()
    }
}

pub struct Limits {
    /// Deadline across all connects, handshakes, redirects and response heads.
    pub open: Duration,
    /// Deadline for each caller read, including gaps within HTTP framing.
    pub read: Duration,
    /// Maximum decoded HTTP body bytes (chunk framing excluded, no compression).
    pub body_bytes: u64,
}

/// A session-scoped grant for one configured initial URL, not an arbitrary URL
/// fetch capability. Rules authorize the whole origin for redirects (not paths).
/// Share only within the same authorized session. No implicit retry or replay.
pub struct HttpSource {
    initial: Url,
    origins: Vec<OriginRule>,
    tls: Option<HttpsTrust>,
    private: PrivateHeaders,
    limits: Limits,
    redirects: usize,
    revoked: watch::Sender<bool>,
    active: Semaphore,
}

impl HttpSource {
    pub fn authorize(
        initial: &str,
        origins: Vec<OriginRule>,
        tls: Option<HttpsTrust>,
        private: PrivateHeaders,
        limits: Limits,
    ) -> Result<Self, Error> {
        Self::build(initial, origins, tls, private, limits, false)
    }

    /// Sends the private headers without encryption, so everybody on the way can read
    /// them. Only for an owner who has agreed to that for this very server, only over
    /// plain HTTP, only to one private address, and without redirects.
    pub(crate) fn authorize_in_the_clear(
        initial: &str,
        rule: OriginRule,
        private: PrivateHeaders,
        limits: Limits,
    ) -> Result<Self, Error> {
        if !rule.allows_plain_http() {
            return Err(Error::InvalidPolicy);
        }
        let source = Self::build(initial, vec![rule], None, private, limits, true)?;
        Ok(source.without_redirects())
    }

    fn build(
        initial: &str,
        origins: Vec<OriginRule>,
        tls: Option<HttpsTrust>,
        private: PrivateHeaders,
        limits: Limits,
        in_the_clear: bool,
    ) -> Result<Self, Error> {
        let initial = parse_absolute(initial)?;
        if origins.is_empty()
            || origins.len() > MAX_ORIGINS
            || origins.iter().enumerate().any(|(i, rule)| {
                origins[..i]
                    .iter()
                    .any(|earlier| earlier.origin == rule.origin)
                    || (tls.is_none()
                        && matches!(&rule.origin, Origin::Tuple(scheme, _, _) if scheme == "https"))
            })
            || private.emby_token.is_some()
            || (!private.is_empty() && initial.scheme() != "https" && !in_the_clear)
            || limits.open.is_zero()
            || limits.open > MAX_WAIT
            || limits.read.is_zero()
            || limits.read > MAX_WAIT
            || limits.body_bytes == 0
        {
            return Err(Error::InvalidPolicy);
        }
        let (revoked, _) = watch::channel(false);
        let grant = Self {
            initial,
            origins,
            tls,
            private,
            limits,
            redirects: MAX_REDIRECTS,
            revoked,
            active: Semaphore::new(1),
        };
        grant.destination(&grant.initial)?;
        Ok(grant)
    }

    fn destination(&self, url: &Url) -> Result<SocketAddr, Error> {
        self.origins
            .iter()
            .find_map(|rule| rule.destination(url))
            .ok_or(Error::Denied)
    }

    pub(crate) fn without_redirects(mut self) -> Self {
        self.redirects = 0;
        self
    }

    /// Permanently revoke this grant. An in-flight operation wakes immediately
    /// when polled; the owner must also drop idle streams and retire queued PCM.
    pub fn revoke(&self) {
        self.revoked.send_replace(true);
    }

    async fn revocation(&self) {
        let mut rx = self.revoked.subscribe();
        let _ = rx.wait_for(|revoked| *revoked).await;
    }

    /// Run on a timer and I/O enabled Tokio ingest runtime, not the render loop.
    pub async fn open(&self) -> Result<SourceRead<'_>, Error> {
        if *self.revoked.borrow() {
            return Err(Error::Revoked);
        }
        let permit = self.active.try_acquire().map_err(|_| Error::Busy)?;
        let deadline = Instant::now() + self.limits.open;
        tokio::select! {
            biased;
            _ = self.revocation() => Err(Error::Revoked),
            answered = timeout_at(deadline, self.open_inner()) => {
                let transfer = answered.map_err(|_| Error::Timeout)??;
                if *self.revoked.borrow() {
                    return Err(Error::Revoked);
                }
                Ok(SourceRead { grant: self, transfer: Some(transfer), permit: Some(permit), eof: false })
            }
        }
    }

    async fn open_inner(&self) -> Result<Transfer, Error> {
        let mut url = self.initial.clone();
        let mut private = &self.private;
        let empty = PrivateHeaders::default();
        for hop in 0..=self.redirects {
            let address = self.destination(&url)?;
            let (response, driver) =
                send(&url, address, self.tls.as_ref(), request(&url, private)?).await?;
            match response.status() {
                StatusCode::OK => {
                    return Transfer::framed(response, driver, self.limits.body_bytes)
                }
                StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT => {
                    if hop == self.redirects {
                        return Err(Error::RedirectLimit);
                    }
                    let mut locations = response.headers().get_all(LOCATION).iter();
                    let location = locations
                        .next()
                        .and_then(|v| v.to_str().ok())
                        .ok_or(Error::Response)?;
                    if locations.next().is_some() {
                        return Err(Error::Response);
                    }
                    let next = parse_reference(&url, location)?;
                    if url.scheme() == "https" && next.scheme() != "https" {
                        return Err(Error::Denied);
                    }
                    self.destination(&next)?;
                    if next.origin() != url.origin() {
                        private = &empty;
                    }
                    url = next;
                    // Never read redirect bodies; dropping the driver closes the socket.
                }
                _ => return Err(Error::Response),
            }
        }
        Err(Error::RedirectLimit)
    }
}

/// Private one-shot transport policy, not an output grant. No raw request
/// options, alternate origins, redirects, credentials, or replay escape.
pub(crate) struct FixedHttpsWave(Box<HttpSource>);

/// Category-only errors. Never attach a URL, header or dependency error.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum RetainError {
    Transport(Error),
    InvalidWave,
}

impl From<Error> for RetainError {
    fn from(error: Error) -> Self {
        Self::Transport(error)
    }
}

/// Only this module can construct a completed, privately collected body.
pub(crate) struct CollectedWave {
    body: Box<[u8]>,
    slot: OwnedSemaphorePermit,
}

impl CollectedWave {
    pub(crate) fn into_parts(self) -> (Box<[u8]>, OwnedSemaphorePermit) {
        (self.body, self.slot)
    }
}

// Independent of Emby's single original-body slot. Together these paths can
// retain at most 8 MiB of payload, excluding transport/parser overhead.
static URL_WAVE_SLOT: std::sync::LazyLock<Arc<Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(Semaphore::new(1)));

#[cfg(test)]
pub(crate) static URL_WAVE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Observe reclamation of the process-wide slot. The body drops before its
/// permit, so an available permit also proves the retained body is gone.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn url_wave_slot() -> &'static Semaphore {
    &URL_WAVE_SLOT
}

impl FixedHttpsWave {
    // Exercised through the actual private owner and importer fixtures. No
    // production manager is authorized to issue this fixed policy yet.
    #[allow(dead_code)]
    pub(crate) fn new(
        url: &str,
        pin: IpAddr,
        trust: HttpsTrust,
        limits: Limits,
    ) -> Result<Self, RetainError> {
        let parsed = parse_absolute(url)?;
        if parsed.scheme() != "https"
            || parsed.query().is_some()
            || !(44..=MAX_MEMORY_BYTES as u64).contains(&limits.body_bytes)
        {
            return Err(Error::InvalidPolicy.into());
        }
        let rule = OriginRule::new(&parsed.origin().ascii_serialization(), pin)?;
        Ok(Self(Box::new(
            HttpSource::authorize(
                url,
                vec![rule],
                Some(trust),
                PrivateHeaders::default(),
                limits,
            )?
            .without_redirects(),
        )))
    }

    /// Cancellation/deadline apply to this attempt, never confer live rights.
    /// The caller retains its separately authorized shared output fence.
    pub(crate) async fn retain(
        self,
        deadline: std::time::Instant,
        cancelled: impl Future<Output = ()>,
    ) -> Result<Arc<RetainedUrlWave>, RetainError> {
        let before_deadline = || std::time::Instant::now() < deadline;
        if !before_deadline() {
            return Err(Error::Timeout.into());
        }
        let mut cancelled = std::pin::pin!(cancelled);
        let collected = tokio::select! {
            biased;
            _ = &mut cancelled => return Err(Error::Revoked.into()),
            collected = timeout_at(Instant::from_std(deadline), self.collect(deadline)) => {
                collected.map_err(|_| Error::Timeout)??
            }
        };
        if !before_deadline() {
            return Err(Error::Timeout.into());
        }
        let parsed =
            RetainedUrlWave::from_collected(collected).map_err(|_| RetainError::InvalidWave);
        tokio::select! {
            biased;
            _ = &mut cancelled => Err(Error::Revoked.into()),
            result = std::future::ready(parsed) => {
                if before_deadline() { result.map(Arc::new) } else { Err(Error::Timeout.into()) }
            }
        }
    }

    async fn collect(self, deadline: std::time::Instant) -> Result<CollectedWave, Error> {
        let slot = Arc::clone(&URL_WAVE_SLOT)
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        let grant = self.0;
        let url = &grant.initial;
        let address = grant.destination(url)?;
        let (response, driver) = timeout_at(
            Instant::now() + grant.limits.open,
            send(
                url,
                address,
                grant.tls.as_ref(),
                request(url, &grant.private)?,
            ),
        )
        .await
        .map_err(|_| Error::Timeout)??;
        if response.status() != StatusCode::OK || response.headers().contains_key(CONTENT_RANGE) {
            return Err(Error::Response);
        }
        // Hyper normalized CL+TE to TE; both unknown length and normalized
        // chunked responses are inadmissible here. Never reparse raw HTTP.
        let mut lengths = response.headers().get_all(CONTENT_LENGTH).iter();
        let length = lengths
            .next()
            .and_then(|n| n.to_str().ok())
            .filter(|n| !n.is_empty() && n.as_bytes().iter().all(u8::is_ascii_digit))
            .and_then(|n| n.parse::<u64>().ok())
            .ok_or(Error::Response)?;
        if lengths.next().is_some() || response.headers().contains_key(TRANSFER_ENCODING) {
            return Err(Error::Response);
        }
        if !(44..=grant.limits.body_bytes).contains(&length) {
            return Err(Error::BodyLimit);
        }
        let mut transfer = Transfer::framed(response, driver, length)?;
        if std::time::Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        let mut body = vec![0; length as usize].into_boxed_slice();
        let mut offset = 0;
        loop {
            if std::time::Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
            timeout_at(Instant::now() + grant.limits.read, transfer.fill())
                .await
                .map_err(|_| Error::Timeout)??;
            let pending = std::mem::take(&mut transfer.pending);
            if pending.is_empty() {
                break;
            }
            let end = offset + pending.len();
            body.get_mut(offset..end)
                .ok_or(Error::BodyLimit)?
                .copy_from_slice(&pending);
            offset = end;
        }
        if offset != body.len() {
            return Err(Error::Response);
        }
        Ok(CollectedWave { body, slot })
    }
}

fn clean_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_URL_BYTES
        && !value
            .bytes()
            .any(|b| b <= b' ' || b == 0x7f || matches!(b, b'\\' | b'#'))
}

fn valid_authority(value: &str) -> bool {
    let authority = value.split(['/', '?']).next().unwrap_or_default();
    !authority.is_empty() && !authority.contains('@')
}

fn validate(url: Url) -> Result<Url, Error> {
    if matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.as_str().len() <= MAX_URL_BYTES
    {
        Ok(url)
    } else {
        Err(Error::InvalidUrl)
    }
}

pub(crate) fn parse_absolute(value: &str) -> Result<Url, Error> {
    if !clean_reference(value)
        || !value.split_once("://").is_some_and(|(s, a)| {
            (s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
                && valid_authority(a)
        })
    {
        return Err(Error::InvalidUrl);
    }
    validate(Url::parse(value).map_err(|_| Error::InvalidUrl)?)
}

fn parse_reference(base: &Url, value: &str) -> Result<Url, Error> {
    if !clean_reference(value) {
        return Err(Error::InvalidUrl);
    }
    if let Some(authority) = value.strip_prefix("//") {
        if !valid_authority(authority) {
            return Err(Error::InvalidUrl);
        }
    } else if value
        .split(['/', '?'])
        .next()
        .is_some_and(|part| part.contains(':'))
    {
        return parse_absolute(value);
    }
    validate(base.join(value).map_err(|_| Error::InvalidUrl)?)
}

fn request(url: &Url, private: &PrivateHeaders) -> Result<Request<Once>, Error> {
    request_with_body(url, private, hyper::Method::GET, None)
}

fn request_with_body(
    url: &Url,
    private: &PrivateHeaders,
    method: hyper::Method,
    json: Option<Vec<u8>>,
) -> Result<Request<Once>, Error> {
    let mut builder = Request::builder()
        .method(method)
        .uri(&url[url::Position::BeforePath..])
        .header(
            HOST,
            &url[url::Position::BeforeHost..url::Position::AfterPort],
        )
        .header(CONNECTION, "close")
        .header(ACCEPT_ENCODING, "identity");
    if let Some(body) = &json {
        builder = builder
            .header(hyper::header::CONTENT_TYPE, "application/json")
            .header(CONTENT_LENGTH, body.len());
    }
    let mut request = builder
        .body(Once(json.map(Bytes::from)))
        .map_err(|_| Error::InvalidUrl)?;
    if let Some(header) = &private.authorization {
        request.headers_mut().insert(AUTHORIZATION, header.clone());
    }
    if let Some(header) = &private.cookie {
        request.headers_mut().insert(COOKIE, header.clone());
    }
    Ok(request)
}

struct Once(Option<Bytes>);

impl Body for Once {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        Poll::Ready(self.0.take().map(|bytes| Ok(Frame::data(bytes))))
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_none()
    }
    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.0.as_ref().map_or(0, |data| data.len() as u64))
    }
}

async fn send(
    url: &Url,
    address: SocketAddr,
    tls: Option<&HttpsTrust>,
    request: Request<Once>,
) -> Result<(Response<Incoming>, Driver), Error> {
    let socket = TcpStream::connect(address)
        .await
        .map_err(|_| Error::Transport)?;
    let io: Box<dyn Transport> = if url.scheme() == "https" {
        let name = match url.host().ok_or(Error::InvalidUrl)? {
            Host::Domain(domain) => {
                ServerName::try_from(domain.to_owned()).map_err(|_| Error::InvalidUrl)?
            }
            Host::Ipv4(v4) => ServerName::IpAddress(IpAddr::V4(v4).into()),
            Host::Ipv6(v6) => ServerName::IpAddress(IpAddr::V6(v6).into()),
        };
        let tls = tls.ok_or(Error::InvalidPolicy)?;
        Box::new(
            tls.0
                .connect(name, socket)
                .await
                .map_err(|_| Error::Transport)?,
        )
    } else {
        Box::new(socket)
    };
    let (mut sender, conn) = http1::Builder::new()
        .max_headers(64)
        .max_buf_size(HTTP_BUFFER_BYTES)
        .handshake(TokioIo::new(io))
        .await
        .map_err(|_| Error::Transport)?;
    let mut driver: Driver = Some(Box::pin(conn));
    let response = drive(&mut driver, sender.send_request(request)).await?;
    Ok((response, driver))
}

/// One authenticated, deadline-bounded provider API hop. No redirects, retries,
/// proxies, DNS or returned headers. Only GET 200 is consumed as JSON bytes;
/// PATCH status and all error statuses drop the connection without reading bodies.
///
/// Without `tls`, the private headers are sent in the clear: see
/// [`HttpSource::authorize_in_the_clear`].
pub(crate) async fn provider_json(
    url: &Url,
    rule: &OriginRule,
    tls: Option<&HttpsTrust>,
    private: &PrivateHeaders,
    patch: Option<Vec<u8>>,
    wait: Duration,
    limit: u64,
) -> Result<(StatusCode, Vec<u8>), Error> {
    let scheme_fits = match tls {
        Some(_) => url.scheme() == "https",
        None => url.scheme() == "http" && rule.allows_plain_http(),
    };
    if !scheme_fits || wait.is_zero() || wait > MAX_WAIT {
        return Err(Error::InvalidPolicy);
    }
    let address = rule.destination(url).ok_or(Error::Denied)?;
    let read = patch.is_none();
    let method = if read {
        hyper::Method::GET
    } else {
        hyper::Method::PATCH
    };
    let mut request = request_with_body(url, private, method, patch)?;
    if let Some(token) = &private.emby_token {
        if !read {
            return Err(Error::InvalidPolicy);
        }
        request.headers_mut().insert("x-emby-token", token.clone());
    }
    if read {
        request.headers_mut().insert(
            hyper::header::ACCEPT,
            HeaderValue::from_static("application/json"),
        );
    }
    request.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store"),
    );
    timeout_at(Instant::now() + wait, async {
        let (response, driver) = send(url, address, tls, request).await?;
        let status = response.status();
        let mut bytes = Vec::new();
        if read && status == StatusCode::OK {
            let mut transfer = Transfer::framed(response, driver, limit)?;
            if let Some(n) = transfer.body.size_hint().exact() {
                bytes.reserve_exact(n as usize);
            }
            loop {
                transfer.fill().await?;
                if transfer.pending.is_empty() {
                    break;
                }
                bytes.extend_from_slice(&std::mem::take(&mut transfer.pending));
            }
        }
        Ok((status, bytes))
    })
    .await
    .map_err(|_| Error::Timeout)?
}

/// A single fixed-route artwork hop. Consume only an explicitly framed image
/// success, never error bodies, redirect locations or provider headers.
pub(crate) async fn provider_artwork(
    url: &Url,
    rule: &OriginRule,
    tls: &HttpsTrust,
    private: &PrivateHeaders,
    deadline: Instant,
    limit: u64,
) -> Result<(StatusCode, ArtworkFormat, Vec<u8>), Error> {
    if url.scheme() != "https" {
        return Err(Error::InvalidPolicy);
    }
    let address = rule.destination(url).ok_or(Error::Denied)?;
    let mut request = request_with_body(url, private, hyper::Method::GET, None)?;
    request.headers_mut().insert(
        hyper::header::ACCEPT,
        HeaderValue::from_static("image/png, image/jpeg"),
    );
    request.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store"),
    );
    timeout_at(deadline, async {
        let (response, driver) = send(url, address, Some(tls), request).await?;
        let status = response.status();
        let mut bytes = Vec::new();
        let mut format = ArtworkFormat::Png;
        if status == StatusCode::OK {
            let mut types = response
                .headers()
                .get_all(hyper::header::CONTENT_TYPE)
                .iter();
            format = match types.next().map(HeaderValue::as_bytes) {
                Some(b"image/png") => ArtworkFormat::Png,
                Some(b"image/jpeg") => ArtworkFormat::Jpeg,
                _ => return Err(Error::Response),
            };
            if types.next().is_some() {
                return Err(Error::Response);
            }
            let mut transfer = Transfer::framed(response, driver, limit)?;
            if let Some(n) = transfer.body.size_hint().exact() {
                bytes.reserve_exact(n as usize);
            }
            loop {
                transfer.fill().await?;
                if transfer.pending.is_empty() {
                    break;
                }
                bytes.extend_from_slice(&std::mem::take(&mut transfer.pending));
            }
        }
        Ok((status, format, bytes))
    })
    .await
    .map_err(|_| Error::Timeout)?
}

#[derive(Clone, Copy)]
pub(crate) enum ArtworkFormat {
    Png,
    Jpeg,
}

/// Exact selectors from the private Emby metadata check, not caller URLs.
#[allow(
    dead_code,
    reason = "only used by undispatched original-audio qualification"
)]
pub(crate) struct OriginalWave<'a> {
    pub item: &'a crate::emby::Id,
    pub variant: &'a crate::emby::Id,
    pub audio_index: u32,
    pub bytes: u64,
}

/// One static Emby GET. Shares the bounded transport, not the generic URL
/// grant. Rejects every unapproved response before allocating the full body.
#[allow(
    dead_code,
    reason = "only used by undispatched original-audio qualification"
)]
pub(crate) async fn provider_original_wave(
    base: &Url,
    rule: &OriginRule,
    tls: &HttpsTrust,
    private: &PrivateHeaders,
    source: OriginalWave<'_>,
    deadline: Instant,
) -> Result<(StatusCode, Option<Box<[u8]>>), Error> {
    if base.scheme() != "https"
        || base.query().is_some()
        || base.fragment().is_some()
        || private.authorization.is_some()
        || private.cookie.is_some()
        || !(44..=crate::file_source::MAX_MEMORY_BYTES as u64).contains(&source.bytes)
    {
        return Err(Error::InvalidPolicy);
    }
    let token = private.emby_token.as_ref().ok_or(Error::InvalidPolicy)?;
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| Error::InvalidPolicy)?
        .pop_if_empty()
        .extend(["Audio", source.item.as_str(), "stream"]);
    url.query_pairs_mut()
        .append_pair("Static", "true")
        .append_pair("MediaSourceId", source.variant.as_str())
        .append_pair("AudioStreamIndex", &source.audio_index.to_string());
    let address = rule.destination(&url).ok_or(Error::Denied)?;
    let mut request = request(&url, private)?;
    request.headers_mut().insert("x-emby-token", token.clone());
    request
        .headers_mut()
        .insert(hyper::header::ACCEPT, HeaderValue::from_static("audio/wav"));
    request.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store"),
    );
    timeout_at(deadline, async {
        let (response, driver) = send(&url, address, Some(tls), request).await?;
        let status = response.status();
        if status != StatusCode::OK {
            return Ok((status, None));
        }
        let headers = response.headers();
        let mut types = headers.get_all(hyper::header::CONTENT_TYPE).iter();
        if types.next().map(HeaderValue::as_bytes) != Some(b"audio/wav")
            || types.next().is_some()
            || headers.contains_key(hyper::header::CONTENT_RANGE)
            || headers.contains_key(TRANSFER_ENCODING)
            || response.body().size_hint().exact() != Some(source.bytes)
        {
            return Err(Error::Response);
        }
        // Transfer::framed checks the normalized Content-Length and encoding.
        // Do not parse raw headers a second time. Extra bytes outside this
        // HTTP message can never become media; this connection is never reused.
        let mut transfer = Transfer::framed(response, driver, source.bytes)?;
        let mut bytes = vec![0; source.bytes as usize].into_boxed_slice();
        let mut offset = 0;
        loop {
            transfer.fill().await?;
            let pending = std::mem::take(&mut transfer.pending);
            if pending.is_empty() {
                break;
            }
            let end = offset + pending.len();
            bytes
                .get_mut(offset..end)
                .ok_or(Error::BodyLimit)?
                .copy_from_slice(&pending);
            offset = end;
        }
        if offset != bytes.len() {
            return Err(Error::Response);
        }
        Ok((status, Some(bytes)))
    })
    .await
    .map_err(|_| Error::Timeout)?
}

trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}

type Driver = Option<Pin<Box<dyn Future<Output = Result<(), hyper::Error>> + Send>>>;

// Drive exactly this connection while waiting for its response or body frame;
// there is no spawned task or socket that can survive dropping the operation.
async fn drive<T, E>(
    driver: &mut Driver,
    operation: impl Future<Output = Result<T, E>>,
) -> Result<T, Error> {
    let mut operation = std::pin::pin!(operation);
    poll_fn(|cx| {
        let first = operation.as_mut().poll(cx);
        if let Poll::Ready(result) = first {
            return Poll::Ready(result.map_err(|_| Error::Transport));
        }
        if let Some(conn) = driver {
            if conn.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            *driver = None;
        }
        // The final connection poll can publish a frame or EOF before returning.
        match operation.as_mut().poll(cx) {
            Poll::Ready(result) => Poll::Ready(result.map_err(|_| Error::Transport)),
            Poll::Pending => Poll::Ready(Err(Error::Transport)),
        }
    })
    .await
}

struct Transfer {
    body: Incoming,
    driver: Driver,
    pending: Bytes,
    remaining: u64,
}

impl Transfer {
    fn framed(response: Response<Incoming>, driver: Driver, limit: u64) -> Result<Self, Error> {
        let headers = response.headers();
        let mut length = headers.get_all(CONTENT_LENGTH).iter();
        let mut encoding = headers.get_all(TRANSFER_ENCODING).iter();
        // Inspect only Hyper's parsed headers. It trims field-edge
        // whitespace and removes Content-Length when TE is present.
        // Never recover raw framing or attempt a second parse.
        // Close-delimited responses cannot distinguish truncation
        // from normal completion. Require explicit framing instead.
        let framed = match (length.next(), encoding.next()) {
            (Some(n), None) => !n.is_empty() && n.as_bytes().iter().all(u8::is_ascii_digit),
            (None, Some(v)) => v.as_bytes().eq_ignore_ascii_case(b"chunked"),
            _ => false,
        };
        if !framed
            || headers.contains_key(CONTENT_ENCODING)
            || length.next().is_some()
            || encoding.next().is_some()
        {
            return Err(Error::Response);
        }
        let body = response.into_body();
        if body.size_hint().exact().is_some_and(|n| n > limit) {
            return Err(Error::BodyLimit);
        }
        Ok(Transfer {
            body,
            driver,
            pending: Bytes::new(),
            remaining: limit,
        })
    }

    async fn fill(&mut self) -> Result<(), Error> {
        if !self.pending.is_empty() {
            return Ok(());
        }
        loop {
            let next = drive(
                &mut self.driver,
                poll_fn(|cx| {
                    Pin::new(&mut self.body)
                        .poll_frame(cx)
                        .map(Option::transpose)
                }),
            )
            .await?;
            let Some(frame) = next else {
                return Ok(());
            };
            if let Ok(data) = frame.into_data() {
                if data.is_empty() {
                    continue;
                }
                self.remaining = self
                    .remaining
                    .checked_sub(data.len() as u64)
                    .ok_or(Error::BodyLimit)?;
                self.pending = data;
                return Ok(());
            }
            // No trailer fields are exported or acted on.
        }
    }
}

/// The only output is HTTP body bytes into caller-owned ingest memory. Response
/// headers, status, redirect URLs and request headers never enter the renderer.
pub struct SourceRead<'a> {
    grant: &'a HttpSource,
    transfer: Option<Transfer>,
    permit: Option<SemaphorePermit<'a>>,
    eof: bool,
}

impl SourceRead<'_> {
    /// Read at most one bounded block; `Ok(0)` means clean EOF. A read error
    /// never mutates `dst`. Transport/policy/deadline failures close the stream;
    /// invalid buffer lengths are caller errors and leave it unchanged.
    pub async fn read(&mut self, dst: &mut [u8]) -> Result<usize, Error> {
        if dst.is_empty() || dst.len() > MAX_READ_BYTES {
            return Err(Error::InvalidRead);
        }
        if *self.grant.revoked.borrow() {
            self.close();
            return Err(Error::Revoked);
        }
        let Some(transfer) = self.transfer.as_mut() else {
            return if self.eof { Ok(0) } else { Err(Error::Closed) };
        };
        let deadline = Instant::now() + self.grant.limits.read;
        let result = tokio::select! {
            biased;
            _ = self.grant.revocation() => Err(Error::Revoked),
            filled = timeout_at(deadline, transfer.fill()) => filled.unwrap_or(Err(Error::Timeout)),
        };
        // Linearize publication under the revocation read guard: a completed
        // revoke cannot race newly copied bytes into the consumer's block.
        let revoked = self.grant.revoked.borrow();
        let result = if *revoked {
            Err(Error::Revoked)
        } else {
            result
        };
        let count = match result {
            Ok(()) if !transfer.pending.is_empty() => {
                let n = dst.len().min(transfer.pending.len());
                dst[..n].copy_from_slice(&transfer.pending.split_to(n));
                return Ok(n);
            }
            Ok(()) => {
                self.eof = true;
                Ok(0)
            }
            Err(error) => Err(error),
        };
        drop(revoked);
        self.close();
        count
    }

    fn close(&mut self) {
        self.transfer = None;
        self.permit = None;
    }
}

#[cfg(test)]
mod retained_tests;

#[cfg(test)]
mod plain_http_tests {
    use super::*;

    #[test]
    fn secrets_go_in_the_clear_only_to_a_private_address() {
        let private = || PrivateHeaders::new(Some("Bearer synthetic"), None).unwrap();
        let limits = || Limits {
            open: Duration::from_secs(1),
            read: Duration::from_secs(1),
            body_bytes: 1,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for (origin, ip, allowed) in [
            ("http://books.invalid", "192.168.1.20", true),
            ("http://books.invalid", "10.0.0.2", true),
            ("http://books.invalid", "127.0.0.1", true),
            ("http://books.invalid", "fd00::1", true),
            ("https://books.invalid", "192.168.1.20", false),
            ("http://books.invalid", "192.0.2.1", false),
            ("http://books.invalid", "100.64.0.1", false),
            ("http://books.invalid", "2001:db8::1", false),
        ] {
            let rule = OriginRule::new(origin, ip.parse().unwrap()).unwrap();
            let source =
                HttpSource::authorize_in_the_clear(origin, rule.clone(), private(), limits());
            assert_eq!(source.is_ok(), allowed, "{origin} {ip}");
            if allowed {
                assert_eq!(source.ok().unwrap().redirects, 0);
                // The way of everybody else still refuses it.
                let source = HttpSource::authorize(origin, vec![rule], None, private(), limits());
                assert_eq!(source.err(), Some(Error::InvalidPolicy));
                continue;
            }
            // Refused before anything is sent.
            let url = Url::parse(origin).unwrap();
            let wait = Duration::from_secs(1);
            let headers = private();
            let asked = provider_json(&url, &rule, None, &headers, None, wait, 1);
            assert_eq!(runtime.block_on(asked).err(), Some(Error::InvalidPolicy));
        }
    }
}
