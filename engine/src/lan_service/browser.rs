//! The way in for a browser: `POST /v1/browser/pair` and `/v1/browser/session`.
//!
//! A browser cannot check our pinned key, and cannot set `Authorization` everywhere. So
//! it has paths, a parser and a kind of pairing of its own, and nothing here loosens the
//! way in for apps. Its token is a cookie that scripts cannot read. It counts only under
//! `/v1/browser/`, and only at the host at which the browser was paired. Its port may
//! change. `Host` and `Origin` of each request must have the one that we have now.
//!
//! Nothing here touches the socket. `http` reads, writes and closes.

use super::{
    http::{PairingRequest, Problem, MAX_BODY},
    pairing, Identity, State,
};
use crate::lan::{
    BrowserAt, Claim, ClockSample, ControllerId, Introduction, Kind, PairingError, PairingReceipt,
    Permission, Secret, Typist,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

pub(super) const PREFIX: &[u8] = b"/v1/browser/";
/// Cookies of every other service at the same address come along.
pub(super) const MAX_HEADER: usize = 16 * 1024;
const MAX_FIELDS: usize = 64;
/// The prefix makes browsers refuse it without `Secure`, with `Domain`, or from HTTP.
const COOKIE: &str = "__Host-cassist";
/// 90 days, as long as a pairing lasts after its last use.
const COOKIE_SECONDS: u32 = 7_776_000;

/// Whether these first bytes ask for a path of a browser. `None` if that needs more.
pub(super) fn is_for_browser(bytes: &[u8]) -> Option<bool> {
    let target = match bytes.iter().position(|byte| *byte == b' ') {
        Some(space) => &bytes[space + 1..],
        None if bytes.len() < 16 => return None,
        None => return Some(false),
    };
    if target.len() < PREFIX.len() {
        return if PREFIX.starts_with(target) {
            None
        } else {
            Some(false)
        };
    }
    Some(target.starts_with(PREFIX))
}

/// Without `Connection` and `Content-Length`, which belong to whoever writes it.
pub(super) struct Answer {
    pub(super) status: &'static str,
    pub(super) media: &'static str,
    /// Can hold the cookie.
    pub(super) headers: Zeroizing<String>,
    pub(super) body: Vec<u8>,
    /// Whether more requests may follow on this connection: only after a valid cookie.
    /// The body was read to its end before every such answer.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "each connection still has one request")
    )]
    pub(super) may_stay: bool,
    /// The browser that showed a valid cookie, or was just paired.
    pub(super) for_whom: Option<ControllerId>,
}

impl Answer {
    /// Also makes the browser forget its cookie.
    fn goodbye(body: &impl Serialize) -> Self {
        let mut answer = Self::good(body, None);
        for part in [
            "Set-Cookie: ",
            COOKIE,
            "=; Max-Age=0; Path=/; Secure; HttpOnly; SameSite=Strict\r\n",
        ] {
            answer.headers.push_str(part);
        }
        answer
    }

    fn good(body: &impl Serialize, cookie: Option<&Secret>) -> Self {
        // Room for everything, so that no copy of the cookie is left behind.
        let mut headers = Zeroizing::new(String::with_capacity(256));
        if let Some(cookie) = cookie {
            for part in [
                "Set-Cookie: ",
                COOKIE,
                "=",
                cookie.expose(),
                "; Max-Age=",
                &COOKIE_SECONDS.to_string(),
                "; Path=/; Secure; HttpOnly; SameSite=Strict\r\n",
            ] {
                headers.push_str(part);
            }
        }
        Self {
            status: "200 OK",
            media: "application/json",
            headers,
            body: serde_json::to_vec(body).expect("plain fields"),
            may_stay: false,
            for_whom: None,
        }
    }
}

/// Why a request was refused, with the fixed sentences of the router API. Nothing from
/// the request is in them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    Invalid,
    /// With its name, if that is one that a request could have.
    UnknownField(Option<String>),
    /// Not from our own page, or not at one of our addresses.
    Forbidden,
    /// Never says whether the code was wrong, used, replaced or too old.
    CodeNotValid,
    WouldShrink,
    NoPlace,
    NotSaved,
    NotFound,
    TooLarge,
    TooMany,
    Unavailable,
    /// The cookie is good, and this version cannot tell what it allows.
    NoAccessNow,
}

impl From<Problem> for Refusal {
    fn from(problem: Problem) -> Self {
        match problem {
            Problem::InvalidGrant => Self::CodeNotValid,
            Problem::WouldShrink => Self::WouldShrink,
            Problem::NoPlace => Self::NoPlace,
            Problem::NotSaved => Self::NotSaved,
            Problem::RateLimited => Self::TooMany,
            Problem::NoAccessNow => Self::NoAccessNow,
            _ => Self::Unavailable,
        }
    }
}

impl From<PairingError> for Refusal {
    fn from(error: PairingError) -> Self {
        Problem::from(error).into()
    }
}

impl From<Refusal> for Answer {
    fn from(refusal: Refusal) -> Self {
        let (status, code, message, next) = match &refusal {
            Refusal::Invalid => (
                "400 Bad Request",
                "invalid_request",
                "This request is not valid.",
                "Compare it with the description of the operation.",
            ),
            Refusal::UnknownField(_) => (
                "400 Bad Request",
                "unknown_field",
                "This request has a field that does not exist.",
                "Take the field in `field` out, or correct its name.",
            ),
            Refusal::Forbidden => (
                "403 Forbidden",
                "forbidden",
                "This client may not do that.",
                "Ask the owner to give this client the right it needs.",
            ),
            Refusal::CodeNotValid => (
                "403 Forbidden",
                "code_not_valid",
                "This code is not valid.",
                "Check it, or make a new one.",
            ),
            Refusal::WouldShrink => (
                "409 Conflict",
                "right_would_shrink",
                "This browser may do more now than this code allows.",
                "Use the code on the other device, or end this browser's access first.",
            ),
            Refusal::NoPlace => (
                "409 Conflict",
                "no_place",
                "No more devices can be paired.",
                "Remove one that is not used any more, in the settings or at the computer Cassist \
                 runs on. Then try the same code again, within its 5 minutes.",
            ),
            Refusal::NotSaved => (
                "507 Insufficient Storage",
                "not_saved",
                "The computer Cassist runs on could not save this. Nothing was changed.",
                "Check that its disk is not full.",
            ),
            Refusal::NotFound => (
                "404 Not Found",
                "not_found",
                "There is nothing with this id.",
                "Read state again and use an id from there.",
            ),
            Refusal::TooLarge => (
                "413 Content Too Large",
                "too_large",
                "This request is too large.",
                "Send fewer changes at a time.",
            ),
            Refusal::TooMany => (
                "429 Too Many Requests",
                "rate_limited",
                "Too many requests.",
                "Wait for retryAfterMs, then try again.",
            ),
            Refusal::Unavailable => (
                "503 Service Unavailable",
                "unavailable",
                "The engine cannot answer now.",
                "For a change: ask with the same requestId what became of it. Otherwise try again \
                 later.",
            ),
            Refusal::NoAccessNow => (
                "503 Service Unavailable",
                "no_access_now",
                "This device has no access now.",
                "Keep its pairing, and try again after the time in Retry-After.",
            ),
        };
        let later = match refusal {
            Refusal::TooMany | Refusal::Unavailable => Some(1),
            Refusal::NoAccessNow => Some(super::http::NO_ACCESS_WAIT),
            _ => None,
        };
        let mut error = serde_json::json!({"code": code, "message": message, "next": next});
        if let Some(seconds) = later {
            error["retryAfterMs"] = (seconds * 1_000).into();
        }
        if let Refusal::UnknownField(Some(field)) = &refusal {
            error["field"] = field.as_str().into();
        }
        let number: u16 = status[..3]
            .parse()
            .expect("a status begins with its number");
        let mut body = serde_json::json!({
            "type": format!("/problems/{code}"), "title": message, "status": number,
            "error": error,
        });
        if matches!(refusal, Refusal::NoAccessNow) {
            body["noAccess"] = serde_json::json!(crate::lan::NoAccess::LimitUnknown);
        }
        let headers = later.map(|seconds| format!("Retry-After: {seconds}\r\n"));
        let headers = headers.unwrap_or_default();
        Self {
            status,
            media: "application/problem+json",
            headers: Zeroizing::new(headers),
            body: body.to_string().into_bytes(),
            may_stay: false,
            for_whom: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Path {
    Pair,
    Session,
    Leave,
}

/// A request that comes from our own page at one of our own addresses.
pub(super) struct Head {
    path: Path,
    /// `https://` and our spelling of the address.
    at: String,
    cookie: Option<Secret>,
    pub(super) header_length: usize,
    pub(super) body_length: usize,
}

impl Head {
    /// `None` if the end of the head is not there yet.
    pub(super) fn parse(raw: &[u8], identity: &Identity) -> Result<Option<Self>, Refusal> {
        let Some(end) = raw.windows(4).position(|four| four == b"\r\n\r\n") else {
            return if raw.len() >= MAX_HEADER {
                Err(Refusal::TooLarge)
            } else {
                Ok(None)
            };
        };
        let raw = &raw[..end + 4];
        // `httparse` also takes a bare line feed, and an empty line before the request.
        let mut lines = raw.split_inclusive(|byte| *byte == b'\n');
        if raw.starts_with(b"\r") || lines.any(|line| !line.ends_with(b"\r\n")) {
            return Err(Refusal::Invalid);
        }
        let mut slots = [httparse::EMPTY_HEADER; MAX_FIELDS];
        let mut request = httparse::Request::new(&mut slots);
        let Ok(httparse::Status::Complete(header_length)) = request.parse(raw) else {
            return Err(Refusal::Invalid);
        };
        if request.version != Some(1) {
            return Err(Refusal::Invalid);
        }

        let (mut host, mut origin, mut cookies, mut length) = (None, None, None, None);
        for header in request.headers.iter() {
            let is = |name: &&str| header.name.eq_ignore_ascii_case(name);
            // None of these belongs here. Each could hide a second request behind this
            // one, or is a way in that is not for browsers.
            let refused = [
                "Authorization",
                "Transfer-Encoding",
                "Expect",
                "Upgrade",
                "Trailer",
                "Forwarded",
                "Proxy-Authorization",
            ];
            if refused.iter().any(is) {
                return Err(Refusal::Invalid);
            }
            let slot = if is(&"Host") {
                &mut host
            } else if is(&"Origin") {
                &mut origin
            } else if is(&"Cookie") {
                &mut cookies
            } else if is(&"Content-Length") {
                &mut length
            } else {
                continue;
            };
            if slot.replace(header.value).is_some() {
                return Err(if is(&"Host") || is(&"Origin") {
                    Refusal::Forbidden
                } else {
                    Refusal::Invalid
                });
            }
        }

        // First where it wants to go, then where it comes from. Only then is anything
        // else looked at.
        let own = host.and_then(|host| identity.own_authority(host));
        let at = format!("https://{}", own.ok_or(Refusal::Forbidden)?);
        if origin != Some(at.as_bytes()) {
            return Err(Refusal::Forbidden);
        }
        if request.method == Some("OPTIONS") {
            return Err(Refusal::Forbidden);
        }
        let path = match (request.method, request.path) {
            (Some("POST"), Some("/v1/browser/pair")) => Path::Pair,
            (Some("POST"), Some("/v1/browser/session")) => Path::Session,
            (Some("POST"), Some("/v1/browser/leave")) => Path::Leave,
            _ => return Err(Refusal::NotFound),
        };
        let length = length.ok_or(Refusal::Invalid)?;
        if length.is_empty() || length.len() > 8 || !length.iter().all(u8::is_ascii_digit) {
            return Err(Refusal::Invalid);
        }
        let digit = |sum: usize, byte: &u8| sum * 10 + usize::from(byte - b'0');
        let body_length = length.iter().fold(0, digit);
        if body_length > MAX_BODY {
            return Err(Refusal::TooLarge);
        }
        Ok(Some(Self {
            path,
            at,
            cookie: own_cookie(cookies.unwrap_or_default())?,
            header_length,
            body_length,
        }))
    }

    /// `body` must have `body_length` bytes.
    pub(super) async fn answer(self, state: &Arc<State>, typist: Typist, body: &[u8]) -> Answer {
        let answer = match self.path {
            Path::Pair => self.pair(state, typist, body).await,
            Path::Session => self.session(state, body),
            Path::Leave => self.leave(state, body).await,
        };
        answer.unwrap_or_else(Answer::from)
    }

    fn kind(&self) -> Kind {
        Kind::Browser {
            at: self.at.clone(),
        }
    }

    async fn pair(
        self,
        state: &Arc<State>,
        typist: Typist,
        body: &[u8],
    ) -> Result<Answer, Refusal> {
        let body: PairBody = object(body)?;
        // The page makes this one, so a wrong one is no typing mistake.
        let nonce = Secret::parse(&body.retry_nonce.0).map_err(|_| Refusal::Invalid)?;
        let name = body.name.unwrap_or_default();

        let kind = self.kind();
        let (grant, replaces) = {
            let mut authority = state.authority()?;
            let now = now(state)?;
            // Before the limit: whoever has the nonce was paired already.
            if let Some(receipt) = authority.lost_answer(now, &body.code.0, &nonce, &kind)? {
                return Ok(paired(&receipt));
            }
            let grant = authority.try_browser_code(now, typist, &body.code.0)?;
            if let Some(receipt) = authority.repeated(&grant, &nonce, &kind)? {
                return Ok(paired(&receipt));
            }
            let cookie = self.cookie.as_ref();
            // Also one without access now: this browser has one place, not two.
            let replaces = cookie.and_then(|cookie| authority.whose(cookie, &kind));
            (grant, replaces)
        };
        let request = Arc::new(PairingRequest {
            grant,
            retry_nonce: nonce,
            introduction: Introduction::new(&name, Some(Claim::Browser)),
            browser: Some(BrowserAt {
                at: self.at,
                replaces,
            }),
        });
        pairing::redeem(state, &request)
            .await
            .map_err(Refusal::from)?;
        // The receipt exists now. Repeating it makes a removal since then count.
        let mut authority = state.authority()?;
        authority
            .maintain(now(state)?)
            .map_err(|_| Refusal::Unavailable)?;
        let receipt = authority.repeated(&request.grant, &request.retry_nonce, &kind)?;
        Ok(paired(&receipt.ok_or(Refusal::CodeNotValid)?))
    }

    /// Ends the access at once. The cookie goes only with the answer that this is saved.
    /// Until then it opens nothing, but only it tells who asks again.
    async fn leave(self, state: &Arc<State>, body: &[u8]) -> Result<Answer, Refusal> {
        if !body.is_empty() {
            let Nothing {} = object(body)?;
        }
        let kind = self.kind();
        let (changed, id) = {
            let mut authority = state.authority()?;
            let expired = authority.maintain(now(state)?);
            expired.map_err(|_| Refusal::Unavailable)?;
            // Also one without access now. Nothing may bring it back later.
            let cookie = self.cookie.as_ref();
            let own = cookie.and_then(|cookie| authority.whose(cookie, &kind));
            let removed = || authority.removed_with(self.cookie.as_ref()?, &kind);
            (own.is_some(), own.or_else(removed))
        };
        let left = |saved| Left { changed, saved };
        let Some(id) = id else {
            return Ok(Answer::goodbye(&left("saved")));
        };
        Ok(match pairing::end_own(state, id).await? {
            Some(pairing::RevocationSave::Saved) => Answer::goodbye(&left("saved")),
            Some(_) => Answer::good(&left("not_on_disk"), None),
            None => Answer::good(&left("still_saving"), None),
        })
    }

    /// Never says `paired: false` if that is not certain.
    fn session(&self, state: &State, body: &[u8]) -> Result<Answer, Refusal> {
        if !body.is_empty() {
            let Nothing {} = object(body)?;
        }
        let mut authority = state.authority()?;
        let now = now(state)?;
        let kind = self.kind();
        let not = |leaving: bool| {
            let mut answer = serde_json::json!({"paired": false});
            if leaving {
                // It has left, but that is not saved: see `leave`.
                answer["leaving"] = true.into();
            }
            Ok(Answer::good(&answer, None))
        };
        let Some(cookie) = &self.cookie else {
            return not(false);
        };
        match authority.authenticate_as(now, cookie, &kind) {
            Ok(user) => Ok(Answer {
                may_stay: true,
                for_whom: Some(user.controller_id()),
                ..Answer::good(&Session::new(user.permission()), Some(cookie))
            }),
            Err(crate::lan::AccessError::Unauthenticated) => {
                not(authority.removed_with(cookie, &kind).is_some())
            }
            Err(crate::lan::AccessError::LimitUnknown) => Err(Refusal::NoAccessNow),
            Err(_) => Err(Refusal::Unavailable),
        }
    }
}

#[derive(Serialize)]
struct Left {
    changed: bool,
    saved: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PairBody {
    code: Wiped,
    retry_nonce: Wiped,
    name: Option<String>,
}

/// A text that is wiped, also if something behind it in the request is wrong.
struct Wiped(Zeroizing<String>);

impl<'de> Deserialize<'de> for Wiped {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = Wiped;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a text")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Wiped, E> {
                Ok(Wiped(Zeroizing::new(value.to_owned())))
            }
        }
        decoder.deserialize_str(Visitor)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Nothing {}

#[derive(Serialize)]
struct Session {
    paired: bool,
    right: Permission,
}

impl Session {
    fn new(right: Permission) -> Self {
        let paired = true;
        Self { paired, right }
    }
}

fn paired(receipt: &PairingReceipt) -> Answer {
    let session = Session::new(receipt.permission);
    Answer {
        for_whom: Some(receipt.controller_id),
        ..Answer::good(&session, Some(&receipt.access_token))
    }
}

/// Serde's derive also takes an array for an object.
fn object<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, Refusal> {
    if !body.trim_ascii_start().starts_with(b"{") {
        return Err(Refusal::Invalid);
    }
    serde_json::from_slice(body).map_err(|error| {
        let error = error.to_string();
        let Some(rest) = error.strip_prefix("unknown field `") else {
            return Refusal::Invalid;
        };
        let field = rest.split('`').next().unwrap_or_default();
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
        let is_name = (1..=64).contains(&field.len()) && field.bytes().all(plain);
        Refusal::UnknownField(is_name.then(|| field.to_owned()))
    })
}

/// The caller holds the authority, so no other sample is newer.
fn now(state: &State) -> Result<ClockSample, Refusal> {
    state.now().map_err(|_| Refusal::Unavailable)
}

/// Ours alone, by its exact name. Another service at the same address can set one with
/// this name too, so a second one is refused and not chosen from.
fn own_cookie(cookies: &[u8]) -> Result<Option<Secret>, Refusal> {
    let mut found = None;
    for cookie in cookies.split(|byte| *byte == b';') {
        let cookie = cookie.trim_ascii();
        let Some(value) = cookie.strip_prefix(COOKIE.as_bytes()) else {
            continue;
        };
        let Some(value) = value.strip_prefix(b"=") else {
            continue;
        };
        if found.replace(value).is_some() {
            return Err(Refusal::Invalid);
        }
    }
    Ok(found
        .and_then(|value| std::str::from_utf8(value).ok())
        .and_then(|value| Secret::parse(value).ok()))
}
