// SPDX-License-Identifier: Apache-2.0
//! Explicit, once-only outbound capabilities leg. The caller is the trusted
//! installation owner, not an app, LAN client or a remote message. No task is
//! spawned and no I/O occurs until that owner explicitly runs a session.
mod authority;
mod socket_io;
#[cfg(test)]
mod tests;
mod wire;

pub use authority::Owner;
use authority::{wall_ms, Fence};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::{CertificateDer, ServerName};
use sha2::{Digest, Sha256};
use socket_io::{BoundedRead, FencedIo, WriteBudget};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::{self, Instant},
};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::{
    client_async_with_config,
    tungstenite::{
        client::IntoClientRequest,
        http::{HeaderValue, Response},
        protocol::WebSocketConfig,
        Message,
    },
    WebSocketStream,
};
use wire::{Binding, MAX_FRAME, PROTOCOL};
use zeroize::Zeroizing;

const _: () = assert!(matches!(log::STATIC_MAX_LEVEL, log::LevelFilter::Off));
const OPEN: Duration = Duration::from_secs(5);
const MAX_SAFE: u64 = (1 << 53) - 1;

/// The verified values must originate from the **same** independently approved
/// installation, including endpoint/address approval, registration opt-in,
/// attestation, and local consent. This constructor does not establish them.
/// The only route to this port is trusted engine code; never deserialize this
/// struct from HTTP, a CLI, an environment variable or an application message.
/// No fields are logged or retained in error values.
pub struct VerifiedInstallation<'a> {
    pub environment: &'a str,
    pub tenant: &'a str,
    pub registration: &'a str,
    pub route: &'a str,
    pub generation: &'a str,
    pub instance: &'a str,
    pub lease: &'a str,
    /// One-time bearer preimage, without the `Bearer ` prefix.
    pub proof: Zeroizing<String>,
    pub expires_ms: u64,
    /// A previously approved fixed address, not a DNS resolution request.
    pub endpoint: SocketAddr,
    pub hostname: &'a str,
    pub path: &'a str,
    pub roots: &'a [&'a [u8]],
}

/// Coarse failures; no response body, socket address, certificate or proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidInstallation,
    Ended,
    Transport,
    Protocol,
}

/// Non-cloneable, one-installation, one-attempt capability. `run` consumes it.
pub struct Installed {
    // Retires even when the installed future was never first-polled.
    _retire: Retire,
    owner: Arc<Fence>,
    binding: Binding,
    proof: Zeroizing<String>,
    endpoint: SocketAddr,
    hostname: ServerName<'static>,
    uri: String,
    connector: TlsConnector,
    expires: Instant,
    upgrade_cutoff: Instant,
    proof_until: u64,
}

// Consuming or cancelling the run retires the exact owner even if the caller
// retains its handle; the guard does not retain the socket or proof.
struct Retire(Arc<Fence>);

impl Drop for Retire {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(a == 0
                || a == 10
                || a == 127
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && (b == 0 || b == 168 || (b == 88 && c == 99)))
                || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113))
        }
        IpAddr::V6(ip) => {
            // Conservative global-unicast subset, excluding transition and
            // special/documentation allocations. No mapped or ULA addresses.
            let [a, b, _, _, _, _, _, _] = ip.segments();
            (a & 0xe000) == 0x2000
                && a != 0x2002
                && a != 0x3fff
                && !(a == 0x2001 && (b <= 0x01ff || b == 0x0db8))
        }
    }
}

fn decimal(s: &str) -> Option<u64> {
    let n = s.parse::<u64>().ok()?;
    (n > 0 && n <= MAX_SAFE && n.to_string() == s).then_some(n)
}

fn check_proof(input: &VerifiedInstallation<'_>, now: u64) -> Option<u64> {
    if input.proof.len() > 81 {
        return None;
    }
    let mut parts = input.proof.split('.');
    if parts.next()? != "cv1" {
        return None;
    }
    let revision = parts.next()?;
    decimal(revision)?;
    let until = decimal(parts.next()?)?;
    let random = parts.next()?;
    if parts.next().is_some()
        || until <= now
        || until - now > 60_000
        || !wire::token(random, 43, 43)
        || !random
            .as_bytes()
            .last()
            .is_some_and(|n| b"AEIMQUYcgkosw048".contains(n))
    {
        return None;
    }
    // Correlate the existing alias commitment without issuing or persisting a
    // proof. Serialization is exactly the previously reviewed scoped vector.
    let encoded = Zeroizing::new(
        serde_json::to_vec(&[
            "cassist-wss-lease-v1",
            input.environment,
            input.tenant,
            input.registration,
            input.route,
            "engine",
            input.proof.as_str(),
        ])
        .ok()?,
    );
    let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(encoded.as_slice()));
    (input.lease == format!("{revision}_{hash}")).then_some(until)
}

impl Installed {
    pub fn from_verified(input: VerifiedInstallation<'_>) -> Result<(Self, Owner), Error> {
        if input.endpoint.port() != 443 || !public_address(input.endpoint.ip()) {
            return Err(Error::InvalidInstallation);
        }
        Self::prepare(input)
    }

    fn prepare(input: VerifiedInstallation<'_>) -> Result<(Self, Owner), Error> {
        let denied = Error::InvalidInstallation;
        if ![input.environment, input.tenant, input.registration]
            .iter()
            .all(|s| wire::token(s, 16, 96))
            || input.hostname.len() > 253
            || !input.hostname.contains('.')
            || !input
                .hostname
                .bytes()
                .all(|n| n.is_ascii_lowercase() || n.is_ascii_digit() || matches!(n, b'.' | b'-'))
            || input.path.len() > 256
            || !input.path.starts_with('/')
            || input.path.starts_with("//")
            || !input
                .path
                .bytes()
                .all(|n| n.is_ascii_alphanumeric() || matches!(n, b'/' | b'-' | b'_'))
            || input.roots.is_empty()
            || input.roots.len() > 16
        {
            return Err(denied);
        }
        let hostname = ServerName::try_from(input.hostname.to_owned()).map_err(|_| denied)?;
        if !matches!(&hostname, ServerName::DnsName(_)) {
            return Err(denied);
        }
        let binding = Binding::new(input.route, input.generation, input.instance, input.lease)
            .ok_or(denied)?;
        let now = wall_ms().ok_or(denied)?;
        let mono = Instant::now();
        let proof_until = check_proof(&input, now).ok_or(denied)?;
        let owner = Fence::new(now, input.expires_ms).ok_or(denied)?;
        let expires = mono
            .checked_add(Duration::from_millis(input.expires_ms - now))
            .ok_or(denied)?;
        let upgrade_cutoff = mono
            .checked_add(Duration::from_millis(proof_until - now))
            .ok_or(denied)?
            .min(expires);
        let mut store = rustls::RootCertStore::empty();
        for der in input.roots {
            if der.is_empty() || der.len() > 16 * 1024 {
                return Err(denied);
            }
            store.add(CertificateDer::from(*der)).map_err(|_| denied)?;
        }
        #[allow(deprecated)]
        let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|_| denied)?
        .with_root_certificates(store)
        .with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        cfg.resumption = rustls::client::Resumption::disabled();
        let uri = format!(
            "wss://{}:{}{}",
            input.hostname,
            input.endpoint.port(),
            input.path
        );
        Ok((
            Self {
                _retire: Retire(Arc::clone(&owner)),
                owner: Arc::clone(&owner),
                binding,
                proof: input.proof,
                endpoint: input.endpoint,
                hostname,
                uri,
                connector: TlsConnector::from(Arc::new(cfg)),
                expires,
                upgrade_cutoff,
                proof_until,
            },
            Owner(owner),
        ))
    }

    /// The caller runs this on a control-plane executor, never the renderer.
    /// Cancelling this future drops the socket and consumes this installation.
    pub async fn run(self) -> Result<(), Error> {
        self.run_with_ready(|| {}).await
    }

    async fn run_with_ready(self, ready: impl FnOnce()) -> Result<(), Error> {
        let owner = Arc::clone(&self.owner);
        let expires = self.expires;
        tokio::select! { biased;
            _ = owner.revoked() => Err(Error::Ended),
            _ = time::sleep_until(expires) => Err(Error::Ended),
            result = self.connect_and_serve(ready) => result,
        }
    }

    async fn connect_and_serve(self, ready: impl FnOnce()) -> Result<(), Error> {
        let open = self.upgrade_cutoff.min(Instant::now() + OPEN);
        self.owner
            .release(open, Some(self.proof_until), || ())
            .map_err(|_| Error::Ended)?;
        let budget = Arc::new(WriteBudget::new(self.expires, open, Some(self.proof_until)));
        let mut ws = time::timeout_at(open, async {
            let tcp = TcpStream::connect(self.endpoint)
                .await
                .map_err(|_| Error::Transport)?;
            let guarded = FencedIo::new(tcp, Arc::clone(&self.owner), Arc::clone(&budget));
            let tls = self
                .connector
                .connect(self.hostname, guarded)
                .await
                .map_err(|_| Error::Transport)?;
            if tls.get_ref().1.alpn_protocol() != Some(b"http/1.1".as_slice()) {
                return Err(Error::Protocol);
            }
            self.owner
                .release(open, Some(self.proof_until), || ())
                .map_err(|_| Error::Ended)?;
            let mut request = self
                .uri
                .into_client_request()
                .map_err(|_| Error::Protocol)?;
            let mut header = Zeroizing::new(String::with_capacity(7 + self.proof.len()));
            header.push_str("Bearer ");
            header.push_str(self.proof.as_str());
            let mut auth = HeaderValue::from_str(&header).map_err(|_| Error::Protocol)?;
            auth.set_sensitive(true);
            request.headers_mut().insert("authorization", auth);
            request
                .headers_mut()
                .insert("sec-websocket-protocol", HeaderValue::from_static(PROTOCOL));
            let config = WebSocketConfig::default()
                .read_buffer_size(MAX_FRAME)
                .write_buffer_size(0)
                .max_write_buffer_size(MAX_FRAME + 128)
                .max_message_size(Some(MAX_FRAME))
                .max_frame_size(Some(MAX_FRAME));
            let bounded = BoundedRead::new(tls);
            let (mut ws, response) = client_async_with_config(request, bounded, Some(config))
                .await
                .map_err(|_| Error::Protocol)?;
            if !strict_response(&response) {
                return Err(Error::Protocol);
            }
            self.owner
                .release(open, Some(self.proof_until), || ())
                .map_err(|_| Error::Ended)?;
            ws.get_mut().message_mode();
            Ok(ws)
        })
        .await
        .map_err(|_| Error::Ended)??;
        // The consumed proof is unnecessary after the one upgrade.
        drop(self.proof);
        ready();
        serve(&mut ws, &self.owner, &self.binding, &budget, self.expires).await
    }
}

/// Answer reads in order on one established leg until it ends.
///
/// A read whose own deadline passed is dropped and its ticket stays spent. The
/// last point where that is harmless is the `commit` check directly before
/// `send`: nothing of the reply has left this function yet. `send` then queues
/// the frame in the WebSocket and TLS buffers, which cannot be recalled, even
/// if no byte has reached the socket. From there the frame must be completed
/// or the leg must end, so the request deadline no longer applies to it: it
/// gets its own fixed bound, and the relay discards a result that is late. No
/// other frame can follow an unfinished one, because every failure returns.
async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<BoundedRead<S>>,
    owner: &Fence,
    binding: &Binding,
    budget: &WriteBudget,
    expires: Instant,
) -> Result<(), Error> {
    let mut high = 0;
    loop {
        budget.set(expires).map_err(|_| Error::Ended)?;
        let event = ws.next().await;
        let started = ws.get_mut().finish_message();
        match event {
            Some(Ok(Message::Text(text))) => {
                let (id, millis) = binding.read(text.as_str(), high).ok_or(Error::Protocol)?;
                high = id;
                let result = binding.result(id).ok_or(Error::Protocol)?;
                let deadline = started + Duration::from_millis(u64::from(millis));
                let Some(now) = owner.commit(deadline, expires).map_err(|_| Error::Ended)? else {
                    continue;
                };
                let bound = (now + OPEN).min(expires);
                budget.set(bound).map_err(|_| Error::Ended)?;
                time::timeout_at(bound, ws.send(Message::Text(result.into())))
                    .await
                    .map_err(|_| Error::Ended)?
                    .map_err(|_| Error::Transport)?;
            }
            Some(Ok(Message::Close(_))) => {
                // The library may queue an automatic close reply. Permit
                // its flush only inside a bounded deadline and fence.
                let deadline = (started + OPEN).min(expires);
                budget.set(deadline).map_err(|_| Error::Ended)?;
                time::timeout_at(deadline, ws.flush())
                    .await
                    .map_err(|_| Error::Ended)?
                    .map_err(|_| Error::Transport)?;
                return Ok(());
            }
            None => return Ok(()),
            Some(Err(_)) => return Err(Error::Transport),
            // Do not poll a queued automatic Pong or allow control frames
            // to reset the timer/budget of an incomplete text message.
            _ => return Err(Error::Protocol),
        }
    }
}

fn strict_response<T>(response: &Response<T>) -> bool {
    let headers = response.headers();
    [
        "upgrade",
        "connection",
        "sec-websocket-accept",
        "sec-websocket-protocol",
    ]
    .iter()
    .all(|name| headers.get_all(*name).iter().count() == 1)
        && headers
            .get("sec-websocket-protocol")
            .is_some_and(|h| h.as_bytes() == PROTOCOL.as_bytes())
        && ![
            "sec-websocket-extensions",
            "content-length",
            "transfer-encoding",
            "location",
            "set-cookie",
        ]
        .iter()
        .any(|name| headers.contains_key(*name))
}
