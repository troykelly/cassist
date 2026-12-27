#[cfg(target_os = "linux")]
use super::browser;
use super::{keepalive::Connection, library, sessions, ws, State};
#[cfg(target_os = "linux")]
use crate::lan::Typist;
use crate::lan::{
    AccessError, Claim, ControllerId, Introduction, PairingError, Permission, Secret,
};
use serde::{Deserialize, Serialize};
use std::{io, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeroize::Zeroizing;

const MAX_HEADER: usize = 8192;
pub(super) const MAX_BODY: usize = 4096;
const MAX_GRAPH_BODY: usize = 24 * 1024;
const MAX_FIELDS: usize = 32;
const MAX_TARGET: usize = 1024;
/// In seconds. A device is back soon after the update that can read its limit.
pub(super) const NO_ACCESS_WAIT: u64 = 60;

#[cfg_attr(test, derive(Debug))]
pub(super) enum Problem {
    Invalid,
    Unauthenticated,
    NotFound,
    InvalidGrant,
    /// Only for browsers, which have their own form of errors.
    WouldShrink,
    /// Could not be written to the disk. `/v1` says that it is unavailable.
    NotSaved,
    /// Every place for a device is taken. `/v1` says that it is limited.
    NoPlace,
    TooLarge,
    UnsupportedMedia,
    RateLimited,
    Unavailable,
    /// The credential is good, and this version cannot tell what it allows.
    NoAccessNow,
    Forbidden,
    InvalidState,
    UnsupportedCommand,
    CapabilityUnsupported,
    SessionLimit,
    QueueLimit,
    EngineChanged,
    StaleRevision,
    Precondition,
    IdempotencyConflict,
    ReplayCapacity,
    CursorExpired,
}

impl From<AccessError> for Problem {
    fn from(error: AccessError) -> Self {
        match error {
            AccessError::Unauthenticated => Self::Unauthenticated,
            AccessError::NotFound => Self::NotFound,
            AccessError::Forbidden => Self::Forbidden,
            AccessError::Unavailable => Self::Unavailable,
            AccessError::LimitUnknown => Self::NoAccessNow,
        }
    }
}

impl From<crate::session_control::Error> for Problem {
    fn from(error: crate::session_control::Error) -> Self {
        use crate::session_control::Error;
        match error {
            Error::SessionLimit => Self::SessionLimit,
            Error::QueueLimit => Self::QueueLimit,
            Error::InvalidState => Self::InvalidState,
            Error::Exhausted => Self::Unavailable,
        }
    }
}

pub(super) struct Reply {
    pub(super) status: &'static str,
    pub(super) headers: String,
    pub(super) body: Vec<u8>,
}

impl Reply {
    pub(super) fn json(
        status: &'static str,
        headers: String,
        body: &impl Serialize,
    ) -> Result<Self, Problem> {
        let body = serde_json::to_vec(body).map_err(|_| Problem::Unavailable)?;
        if body.len() > 64 * 1024 {
            return Err(Problem::Unavailable);
        }
        Ok(Self {
            status,
            headers,
            body,
        })
    }
}

impl Problem {
    pub(super) async fn send<S: AsyncWrite + Unpin>(self, stream: &mut S) -> io::Result<()> {
        let (status, kind, title, headers) = match self {
            Self::Invalid => ("400 Bad Request", "invalid_request", "Invalid request", ""),
            Self::Unauthenticated => (
                "401 Unauthorized",
                "unauthenticated",
                "Unauthenticated",
                "WWW-Authenticate: Bearer realm=\"cassist-local\"\r\n",
            ),
            Self::NotFound => ("404 Not Found", "not_found", "Not found", ""),
            Self::Forbidden => ("403 Forbidden", "forbidden", "Forbidden", ""),
            Self::InvalidState => ("409 Conflict", "invalid_state", "Invalid state", ""),
            Self::UnsupportedCommand => (
                "409 Conflict",
                "unsupported_command",
                "Unsupported command",
                "",
            ),
            Self::CapabilityUnsupported => (
                "409 Conflict",
                "capability_unsupported",
                "Capability unsupported",
                "",
            ),
            Self::SessionLimit => ("409 Conflict", "session_limit", "Session limit", ""),
            Self::QueueLimit => ("409 Conflict", "queue_limit", "Queue limit", ""),
            Self::EngineChanged => (
                "409 Conflict",
                "engine_instance_changed",
                "Engine instance changed",
                "",
            ),
            Self::StaleRevision => (
                "412 Precondition Failed",
                "stale_revision",
                "Stale revision",
                "",
            ),
            Self::Precondition => (
                "428 Precondition Required",
                "precondition_required",
                "Precondition required",
                "",
            ),
            Self::IdempotencyConflict => (
                "409 Conflict",
                "idempotency_conflict",
                "Idempotency conflict",
                "",
            ),
            Self::ReplayCapacity => (
                "429 Too Many Requests",
                "replay_capacity",
                "Replay capacity",
                "Retry-After: 1\r\n",
            ),
            Self::CursorExpired => ("410 Gone", "cursor_expired", "Cursor expired", ""),
            Self::InvalidGrant => (
                "403 Forbidden",
                "invalid_pairing_grant",
                "Invalid pairing grant",
                "",
            ),
            Self::WouldShrink => (
                "409 Conflict",
                "right_would_shrink",
                "Right would shrink",
                "",
            ),
            Self::TooLarge => (
                "413 Content Too Large",
                "body_too_large",
                "Body too large",
                "",
            ),
            Self::UnsupportedMedia => (
                "415 Unsupported Media Type",
                "unsupported_media_type",
                "Unsupported media type",
                "",
            ),
            Self::NoPlace | Self::RateLimited => (
                "429 Too Many Requests",
                "rate_limited",
                "Rate limited",
                "Retry-After: 1\r\n",
            ),
            Self::NotSaved | Self::Unavailable => (
                "503 Service Unavailable",
                "unavailable",
                "Unavailable",
                "Retry-After: 1\r\n",
            ),
            Self::NoAccessNow => (
                "503 Service Unavailable",
                "no_access_now",
                "No access now",
                "Retry-After: 60\r\n",
            ),
        };
        let why = match self {
            Self::NoAccessNow => r#","noAccess":"limit_unknown""#,
            _ => "",
        };
        let body = format!(
            r#"{{"type":"/problems/{kind}","title":"{title}","status":{}{why}}}"#,
            &status[..3]
        );
        send(
            stream,
            status,
            "application/problem+json",
            headers,
            body.as_bytes(),
        )
        .await
    }
}

pub(super) struct PairingRequest {
    pub(super) grant: Secret,
    pub(super) retry_nonce: Secret,
    pub(super) introduction: Introduction,
    /// Never set from the body of `/v1/pairing`.
    #[cfg(target_os = "linux")]
    pub(super) browser: Option<crate::lan::BrowserAt>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PairingBody {
    grant: MaybeSecret,
    retry_nonce: MaybeSecret,
    name: Option<String>,
    claims: Option<String>,
}

/// A text that may be a secret. Of any other text, nothing is kept.
struct MaybeSecret(Option<Secret>);

impl<'de> Deserialize<'de> for MaybeSecret {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = MaybeSecret;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a text")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<MaybeSecret, E> {
                Ok(MaybeSecret(Secret::parse(value).ok()))
            }
        }
        decoder.deserialize_str(Visitor)
    }
}

impl PairingRequest {
    fn parse(body: &[u8]) -> Result<Self, Problem> {
        // Require an object (Serde's derive also accepts positional arrays).
        if !body.trim_ascii_start().starts_with(b"{") {
            return Err(Problem::Invalid);
        }
        let body: PairingBody = serde_json::from_slice(body).map_err(|_| Problem::Invalid)?;
        Ok(Self {
            // The program makes this one, so here it is the request that is wrong.
            retry_nonce: body.retry_nonce.0.ok_or(Problem::Invalid)?,
            // A person may type this one. Clients tell people to update after a 400,
            // which would not help against a typing error.
            grant: body.grant.0.ok_or(Problem::InvalidGrant)?,
            introduction: Introduction::new(
                body.name.as_deref().unwrap_or_default(),
                body.claims.as_deref().map(Claim::said),
            ),
            #[cfg(target_os = "linux")]
            browser: None,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PairingReply<'a> {
    controller_id: String,
    engine_instance: &'a str,
    access_token: &'a str,
    token_type: &'static str,
    expires_at_unix_seconds: u64,
    permission: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    right: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Capabilities<'a> {
    engine_instance: &'a str,
    permission: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    right: Option<&'static str>,
    features: Features,
    target_set_ids: Vec<Box<str>>,
    graph_ids: [&'static str; 0],
    max_sessions: u8,
    max_queue_entries: u8,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Features {
    session_control: &'static str,
    queue_editing: &'static str,
    seek: &'static str,
    presentation_evidence: &'static str,
    graph_editing: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider_library: Option<&'static str>,
}

/// The words of `/v1`. Its clients refuse any other one, after their code was used up.
/// So whoever may set up is told there only that it may control.
fn permission(p: Permission) -> &'static str {
    match p {
        Permission::Control | Permission::Setup => "control",
        Permission::Read => "read",
    }
}

/// The field `right`, which older clients ignore. Only there if it says more, so nothing
/// changes for a pairing without the right to set up.
fn more_than_permission(p: Permission) -> Option<&'static str> {
    (p == Permission::Setup).then_some("setup")
}

struct Head {
    route: Route,
    header_len: usize,
    length: usize,
    bearer: Option<Secret>,
    preconditions: sessions::Preconditions,
}

enum Route {
    Pair,
    Capabilities,
    App(ws::Handshake),
    Sessions(sessions::Route),
    Library(Result<library::Browse, Problem>),
    Other,
}

impl Head {
    fn parse(raw: &[u8], state: &State) -> Result<Self, Problem> {
        let mut slots = [httparse::EMPTY_HEADER; MAX_FIELDS];
        let mut request = httparse::Request::new(&mut slots);
        let httparse::Status::Complete(header_len) =
            request.parse(raw).map_err(|_| Problem::Invalid)?
        else {
            return Err(Problem::Invalid);
        };
        let target = request.path.ok_or(Problem::Invalid)?;
        if request.version != Some(1)
            || !target.starts_with('/')
            || target.starts_with("//")
            || target.len() > MAX_TARGET
            || !target
                .bytes()
                .all(|b| (b'!'..=b'~').contains(&b) && !matches!(b, b'#' | b'\\'))
            || raw.starts_with(b"\r")
        {
            return Err(Problem::Invalid);
        }
        let route = match (request.method, target) {
            (Some("POST"), "/v1/pairing") => Route::Pair,
            (Some("GET"), "/v1/capabilities") => Route::Capabilities,
            (Some("GET"), "/v1/app") => Route::App(ws::Handshake::parse(request.headers)?),
            _ => sessions::Route::parse(request.method, target)
                .map(Route::Sessions)
                .or_else(|| library::Browse::parse_http(request.method, target).map(Route::Library))
                .unwrap_or(Route::Other),
        };
        let mut host = None;
        let mut authorization = None;
        let mut duplicate_authorization = false;
        let mut content_length = None;
        let mut content_type = None;
        let mut content_encoding = None;
        let mut key = None;
        let mut revision = None;
        let mut instance = None;
        for header in request.headers {
            let name = |candidate| header.name.eq_ignore_ascii_case(candidate);
            let slot = if name("Host") {
                &mut host
            } else if name("Authorization") {
                duplicate_authorization |= authorization.replace(header.value).is_some();
                continue;
            } else if name("Content-Length") {
                &mut content_length
            } else if name("Content-Type") {
                &mut content_type
            } else if name("Content-Encoding") {
                &mut content_encoding
            } else if name("Idempotency-Key") {
                &mut key
            } else if name("If-Match") {
                &mut revision
            } else if name("Engine-Instance") {
                &mut instance
            } else if matches!(route, Route::App(_))
                && ws::Handshake::is_upgrade_header(header.name)
            {
                continue;
            } else if (matches!(route, Route::App(_))
                && header.name.to_ascii_lowercase().starts_with("x-forwarded-"))
                || [
                    "Cookie",
                    "Origin",
                    "Transfer-Encoding",
                    "Expect",
                    "Upgrade",
                    "Trailer",
                    "Forwarded",
                    "X-Forwarded-Host",
                    "X-Forwarded-Proto",
                    "Proxy-Authorization",
                ]
                .iter()
                .any(|&candidate| name(candidate))
            {
                return Err(Problem::Invalid);
            } else {
                continue;
            };
            if slot.replace(header.value).is_some() {
                return Err(Problem::Invalid);
            }
        }
        if !host.is_some_and(|host| state.identity.accepts_host(host)) {
            return Err(Problem::Invalid);
        }
        let length = if let Some(bytes) = content_length {
            if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
                return Err(Problem::Invalid);
            }
            bytes.iter().fold(0usize, |n, b| {
                n.saturating_mul(10).saturating_add(usize::from(*b - b'0'))
            })
        } else {
            0
        };
        let max_body = if request.method == Some("PUT") && target.starts_with("/v1/graphs/") {
            MAX_GRAPH_BODY
        } else {
            MAX_BODY
        };
        if length > max_body {
            return Err(Problem::TooLarge);
        }
        match &route {
            Route::Pair => {
                if authorization.is_some() || length == 0 {
                    return Err(Problem::Invalid);
                }
                if !content_type.is_some_and(is_json)
                    || !content_encoding.is_none_or(|value| value.eq_ignore_ascii_case(b"identity"))
                {
                    return Err(Problem::UnsupportedMedia);
                }
            }
            Route::Sessions(route) if route.has_body() => {
                if length == 0 {
                    return Err(Problem::Invalid);
                }
                if !content_type.is_some_and(is_json)
                    || !content_encoding.is_none_or(|value| value.eq_ignore_ascii_case(b"identity"))
                {
                    return Err(Problem::UnsupportedMedia);
                }
            }
            Route::Sessions(_) if length != 0 => return Err(Problem::Invalid),
            Route::Capabilities if length != 0 => return Err(Problem::Invalid),
            Route::App(_)
                if content_length.is_some()
                    || content_type.is_some()
                    || content_encoding.is_some()
                    || key.is_some()
                    || revision.is_some()
                    || instance.is_some() =>
            {
                return Err(Problem::Invalid)
            }
            _ => (),
        }
        let bearer = if duplicate_authorization {
            None
        } else {
            authorization.and_then(parse_bearer)
        };
        Ok(Self {
            route,
            header_len,
            length,
            bearer,
            preconditions: sessions::Preconditions {
                key: header_string(key)?,
                revision: header_string(revision)?,
                instance: header_string(instance)?,
            },
        })
    }
}

fn header_string(header: Option<&[u8]>) -> Result<Option<String>, Problem> {
    header
        .map(|value| {
            std::str::from_utf8(value)
                .map(str::to_owned)
                .map_err(|_| Problem::Invalid)
        })
        .transpose()
}

fn is_json(value: &[u8]) -> bool {
    let Ok(value) = std::str::from_utf8(value) else {
        return false;
    };
    let mut pieces = value.split(';');
    pieces
        .next()
        .is_some_and(|mime| mime.trim_ascii().eq_ignore_ascii_case("application/json"))
        && pieces.next().is_none_or(|parameter| {
            parameter.split_once('=').is_some_and(|(name, value)| {
                name.trim_ascii().eq_ignore_ascii_case("charset")
                    && (value.trim_ascii().eq_ignore_ascii_case("utf-8")
                        || value.trim_ascii().eq_ignore_ascii_case("\"utf-8\""))
            })
        })
        && pieces.next().is_none()
}

fn parse_bearer(value: &[u8]) -> Option<Secret> {
    let value = std::str::from_utf8(value).ok()?;
    let (scheme, credential) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("Bearer").then_some(())?;
    Secret::parse(credential.trim_start_matches(' ')).ok()
}

pub(super) async fn serve<'a, S: Connection>(
    stream: &mut S,
    state: &'a Arc<State>,
) -> io::Result<Option<ws::Admission<'a>>> {
    // Initialized fixed-size buffers allow wiping body and credentials whether
    // a request succeeds, fails or is cancelled. Parse the headers only once.
    let mut bytes = Zeroizing::new(vec![0; MAX_HEADER]);
    let mut filled: usize = 0;
    loop {
        let start = filled.saturating_sub(3);
        let read = stream.read(&mut bytes[filled..]).await?;
        if read == 0 {
            return Ok(None);
        }
        filled += read;
        #[cfg(target_os = "linux")]
        if state.pairings.is_some() && browser::is_for_browser(&bytes[..filled]) == Some(true) {
            return serve_browser(stream, state, bytes, filled)
                .await
                .map(|()| None);
        }
        if bytes[start..filled].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if filled == MAX_HEADER {
            return Problem::Invalid.send(stream).await.map(|()| None);
        }
    }
    // httparse tolerates LF delimiters. This endpoint only accepts CRLF.
    let delimiter = bytes[..filled]
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap()
        + 4;
    if bytes[..delimiter]
        .split_inclusive(|&b| b == b'\n')
        .any(|line| !line.ends_with(b"\r\n"))
    {
        return Problem::Invalid.send(stream).await.map(|()| None);
    }
    let head = match Head::parse(&bytes[..delimiter], state) {
        Ok(head) => head,
        Err(error) => return error.send(stream).await.map(|()| None),
    };
    let buffered_body = &bytes[head.header_len..filled];
    if buffered_body.len() > head.length {
        // No pipelining. Never interpret trailing data as a second request.
        return Problem::Invalid.send(stream).await.map(|()| None);
    }
    if let Route::App(handshake) = head.route {
        drop(bytes);
        // Also if it cannot get a socket now, for example because its old one is still open.
        if let Some(controller) = head
            .bearer
            .as_ref()
            .and_then(|bearer| paired(state, bearer))
        {
            stream.proved(controller);
        }
        let watch = handshake.1 && state.sessions.is_some();
        let commands = handshake.2 && state.sessions.is_some();
        let admission = head
            .bearer
            .ok_or(Problem::Unauthenticated)
            .and_then(|bearer| ws::Admission::new(state, bearer, watch, commands, handshake.3))
            .map(|admission| admission.with_local_wave(handshake.local_wave_offered()));
        return match admission {
            Ok(admission) => {
                // Before the reply, because without probes the engine must not
                // negotiate. Other sockets stay as they are.
                let probed = handshake.local_player_offered() && stream.keep_alive().is_ok();
                let admission = admission.with_local_player(probed);
                let echoes = state.local_player.echoes(&admission);
                let admission = admission.with_volume(echoes && handshake.volume_offered());
                let admission = admission.with_tags(echoes && handshake.tags_offered());
                let admission = admission.with_preparing(echoes && handshake.preparing_offered());
                let admission = admission.with_modes(echoes && handshake.modes_offered());
                handshake.accept(stream, &admission, echoes).await?;
                Ok(Some(admission))
            }
            Err(error) => error.send(stream).await.map(|()| None),
        };
    }
    serve_http(stream, state, head, bytes, filled)
        .await
        .map(|()| None)
}

/// One request, and then the connection closes, as for everybody else.
#[cfg(target_os = "linux")]
async fn serve_browser<S: Connection>(
    stream: &mut S,
    state: &Arc<State>,
    first: Zeroizing<Vec<u8>>,
    mut filled: usize,
) -> io::Result<()> {
    let mut bytes = Zeroizing::new(vec![0; browser::MAX_HEADER + MAX_BODY]);
    bytes[..filled].copy_from_slice(&first[..filled]);
    drop(first);
    // How far the end of the head was looked for, so that no byte is searched again and
    // again if they come one by one.
    let mut searched: usize = 0;
    let answer = loop {
        let from = searched.saturating_sub(3);
        let ends = bytes[from..filled].windows(4).any(|w| w == b"\r\n\r\n");
        if !ends && filled < browser::MAX_HEADER {
            searched = filled;
            let read = stream.read(&mut bytes[filled..browser::MAX_HEADER]).await?;
            if read == 0 {
                return Ok(());
            }
            filled += read;
            continue;
        }
        let head = match browser::Head::parse(&bytes[..filled], &state.identity) {
            Ok(Some(head)) => head,
            Err(refusal) => break refusal.into(),
            Ok(None) => break browser::Refusal::Invalid.into(),
        };
        let (start, end) = (head.header_length, head.header_length + head.body_length);
        if filled > end {
            // No second request behind this one.
            break browser::Refusal::Invalid.into();
        }
        stream.read_exact(&mut bytes[filled..end]).await?;
        let typist = if stream.is_from_here() {
            Typist::Here
        } else {
            Typist::Network(stream.sender())
        };
        // Pairing and leaving may have to wait for the disk.
        stream.takes_time();
        let answer = head.answer(state, typist, &bytes[start..end]).await;
        if let Some(controller) = answer.for_whom {
            stream.proved(controller);
        }
        break answer;
    };
    send(
        stream,
        answer.status,
        answer.media,
        &answer.headers,
        &answer.body,
    )
    .await
}

async fn serve_http<S: Connection>(
    stream: &mut S,
    state: &Arc<State>,
    head: Head,
    bytes: Zeroizing<Vec<u8>>,
    filled: usize,
) -> io::Result<()> {
    let buffered_body = &bytes[head.header_len..filled];
    let bearer = match head.route {
        Route::Pair => {
            let mut body = Zeroizing::new(vec![0; head.length]);
            body[..buffered_body.len()].copy_from_slice(buffered_body);
            stream.read_exact(&mut body[buffered_body.len()..]).await?;
            drop(bytes);
            let payload = match PairingRequest::parse(&body) {
                Ok(payload) => payload,
                Err(problem) => return problem.send(stream).await,
            };
            drop(body);
            // From here on the code may be used, so the answer gets time of its own.
            stream.takes_time();
            return match pairing_reply(state, payload).await {
                Ok((controller, reply)) => {
                    stream.proved(controller);
                    send(stream, "201 Created", "application/json", "", &reply).await
                }
                Err(problem) => problem.send(stream).await,
            };
        }
        _ => head.bearer,
    };
    let Some(bearer) = bearer else {
        return Problem::Unauthenticated.send(stream).await;
    };
    if let Some(controller) = paired(state, &bearer) {
        stream.proved(controller);
    }
    if let Route::Sessions(route) = head.route {
        let mut body = Zeroizing::new(vec![0; head.length]);
        body[..buffered_body.len()].copy_from_slice(buffered_body);
        stream.read_exact(&mut body[buffered_body.len()..]).await?;
        drop(bytes);
        return match sessions::dispatch(state, &bearer, route, head.preconditions, &body) {
            Ok(reply) => {
                send(
                    stream,
                    reply.status,
                    "application/json",
                    &reply.headers,
                    &reply.body,
                )
                .await
            }
            Err(problem) => problem.send(stream).await,
        };
    }
    drop(bytes);
    if let Route::Library(route) = head.route {
        return match library::dispatch(state, &bearer, route)
            .await
            .and_then(|body| Reply::json("200 OK", String::new(), &body))
        {
            Ok(reply) => {
                send(
                    stream,
                    reply.status,
                    "application/json",
                    &reply.headers,
                    &reply.body,
                )
                .await
            }
            Err(problem) => problem.send(stream).await,
        };
    }
    match capabilities(state, &bearer) {
        Ok(reply) if matches!(head.route, Route::Capabilities) => {
            let body = serde_json::to_vec(&reply).expect("fixed capabilities");
            send(stream, "200 OK", "application/json", "", &body).await
        }
        Ok(_) => Problem::NotFound.send(stream).await,
        Err(problem) => problem.send(stream).await,
    }
}

pub(super) fn capabilities<'a>(
    state: &'a State,
    bearer: &Secret,
) -> Result<impl Serialize + 'a, Problem> {
    let access = sessions::capabilities(state, bearer)?;
    let features = Features {
        session_control: "unsupported",
        queue_editing: if !access.sessions {
            "unsupported"
        } else if access.permission < Permission::Control || access.targets.is_empty() {
            "unavailable"
        } else {
            "available"
        },
        seek: "unsupported",
        presentation_evidence: "unsupported",
        graph_editing: "unsupported",
        provider_library: access.provider_library,
    };
    Ok(Capabilities {
        engine_instance: &state.instance,
        permission: permission(access.permission),
        right: more_than_permission(access.permission),
        features,
        target_set_ids: access.targets,
        graph_ids: [],
        // The schema requires positive limit fields, even when the
        // session capabilities are unsupported. These are v1 maxima.
        max_sessions: 32,
        max_queue_entries: 128,
    })
}

/// Who was paired, and the answer for it.
type Paired = (ControllerId, Zeroizing<Vec<u8>>);

/// Memory first. This alone answers every request without a store, and with one
/// every invalid grant, replay and grant that is not stored. So nobody without
/// a valid grant can use up the few places that wait for the disk.
async fn pairing_reply(state: &Arc<State>, request: PairingRequest) -> Result<Paired, Problem> {
    let reply = redeem(state, &request)?;
    #[cfg(target_os = "linux")]
    if state.pairings.is_some() && matches!(reply, Err(PairingError::Unavailable)) {
        let request = Arc::new(request);
        super::pairing::redeem(state, &request).await?;
        // The receipt exists now. Replay it, so that a revocation since then
        // still counts, as it does for every other reply.
        return redeem(state, &request)?.map_err(Problem::from);
    }
    reply.map_err(Problem::from)
}

/// Only so that this address is remembered. Each route checks the token again, with the
/// right that it needs.
fn paired(state: &State, bearer: &Secret) -> Option<ControllerId> {
    let mut authority = state.authority().ok()?;
    let now = state.now().ok()?;
    let user = authority.authenticate(now, bearer).ok()?;
    Some(user.controller_id())
}

/// Prepares the reply under the authority lock. The inner error is the
/// authority's own answer about this request.
fn redeem(
    state: &State,
    request: &PairingRequest,
) -> Result<Result<Paired, PairingError>, Problem> {
    let mut authority = state.authority()?;
    let now = state.now()?;
    let receipt = match authority.redeem(now, &request.grant, &request.retry_nonce) {
        Ok(receipt) => receipt,
        Err(error) => return Ok(Err(error)),
    };
    let reply = PairingReply {
        controller_id: receipt.controller_id.wire(),
        engine_instance: &state.instance,
        access_token: receipt.access_token.expose(),
        token_type: "Bearer",
        expires_at_unix_seconds: receipt.expires_at_unix_seconds,
        permission: permission(receipt.permission),
        right: more_than_permission(receipt.permission),
    };
    // Never too small, so that growing leaves no copy of the token behind.
    let mut body = Zeroizing::new(Vec::with_capacity(512));
    serde_json::to_writer(&mut *body, &reply).expect("fixed response into Vec");
    Ok(Ok((receipt.controller_id, body)))
}

async fn send<S: AsyncWrite + Unpin>(
    stream: &mut S,
    status: &str,
    media: &str,
    headers: &str,
    body: &[u8],
) -> io::Result<()> {
    let head = Zeroizing::new(format!("HTTP/1.1 {status}\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Type: {media}\r\nContent-Length: {}\r\n{headers}\r\n", body.len()));
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    stream.shutdown().await
}
