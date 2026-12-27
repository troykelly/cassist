// SPDX-License-Identifier: Apache-2.0
//! The few requests of WHIP and WHEP, one for each connection.

use std::{fmt::Write, io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};
use zeroize::Zeroizing;

const MAX_HEAD: usize = 8 * 1024;
/// An offer of a browser with every codec has about 10 KiB.
const MAX_BODY: usize = 64 * 1024;
const MAX_FIELDS: usize = 48;
/// For a whole request.
const TIME: Duration = Duration::from_secs(10);

#[derive(Debug, Default, PartialEq)]
pub(super) struct Request {
    pub method: String,
    pub path: String,
    pub token: Option<Zeroizing<String>>,
    pub content: Option<String>,
    pub if_match: Option<String>,
    pub body: String,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Reply {
    pub status: u16,
    /// Whole lines, each with its end.
    pub fields: String,
    pub body: String,
}

impl Reply {
    pub fn status(status: u16) -> Self {
        Self {
            status,
            ..Self::default()
        }
    }

    pub fn field(mut self, name: &str, value: &str) -> Self {
        write!(self.fields, "{name}: {value}\r\n").expect("a string");
        self
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        428 => "Precondition Required",
        431 => "Request Header Fields Too Large",
        _ => "Service Unavailable",
    }
}

/// `Err(None)`: nobody is there any more.
pub(super) async fn read(stream: &mut (impl AsyncRead + Unpin)) -> Result<Request, Option<u16>> {
    timeout(TIME, read_all(stream)).await.map_err(|_| None)?
}

async fn read_all(stream: &mut (impl AsyncRead + Unpin)) -> Result<Request, Option<u16>> {
    // It can hold the token.
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_HEAD + MAX_BODY));
    let (mut request, length, start) = loop {
        if stream.read_buf(&mut *bytes).await.map_err(|_| None)? == 0 {
            return Err(None);
        }
        if let Some(head) = head(&bytes)? {
            break head;
        }
        if bytes.len() >= MAX_HEAD {
            return Err(Some(431));
        }
    };
    if length > MAX_BODY {
        return Err(Some(413));
    }
    while bytes.len() < start + length {
        if stream.read_buf(&mut *bytes).await.map_err(|_| None)? == 0 {
            return Err(None);
        }
    }
    request.body = std::str::from_utf8(&bytes[start..start + length])
        .map_err(|_| Some(400))?
        .into();
    Ok(request)
}

/// With the length of the body and where it begins, once the whole head is there.
fn head(bytes: &[u8]) -> Result<Option<(Request, usize, usize)>, Option<u16>> {
    let mut fields = [httparse::EMPTY_HEADER; MAX_FIELDS];
    let mut parsed = httparse::Request::new(&mut fields);
    let start = match parsed.parse(bytes) {
        Ok(httparse::Status::Complete(start)) => start,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(httparse::Error::TooManyHeaders) => return Err(Some(431)),
        Err(_) => return Err(Some(400)),
    };
    let mut request = Request {
        method: parsed.method.unwrap_or_default().into(),
        path: parsed.path.unwrap_or_default().into(),
        ..Request::default()
    };
    let mut length = None;
    for field in parsed.headers.iter() {
        let value = std::str::from_utf8(field.value).map_err(|_| Some(400))?;
        let once = |place: &mut Option<String>| match place.replace(value.into()) {
            None => Ok(()),
            Some(_) => Err(Some(400)),
        };
        match field.name.to_ascii_lowercase().as_str() {
            // Two lengths, or one in another form, are how requests are smuggled.
            "content-length" => {
                let digits = !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
                if !digits || length.is_some() {
                    return Err(Some(400));
                }
                length = Some(value.parse().map_err(|_| Some(413))?);
            }
            "transfer-encoding" => return Err(Some(400)),
            "content-type" => once(&mut request.content)?,
            "if-match" => once(&mut request.if_match)?,
            "authorization" => {
                let token = value
                    .split_once(' ')
                    .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
                    .map(|(_, token)| Zeroizing::new(token.trim().to_owned()));
                if request.token.is_some() {
                    return Err(Some(400));
                }
                request.token = token;
            }
            _ => {}
        }
    }
    Ok(Some((request, length.unwrap_or(0), start)))
}

pub(super) async fn write(stream: &mut (impl AsyncWrite + Unpin), reply: &Reply) -> io::Result<()> {
    let mut text = format!("HTTP/1.1 {} {}\r\n", reply.status, reason(reply.status));
    text.push_str(&reply.fields);
    if reply.status != 204 {
        write!(text, "Content-Length: {}\r\n", reply.body.len()).expect("a string");
    }
    // Any page may ask: only the token opens anything, and no browser adds that by itself.
    text.push_str(
        "Access-Control-Allow-Origin: *\r\n\
         Access-Control-Expose-Headers: ETag, Location\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n",
    );
    text.push_str(&reply.body);
    timeout(TIME, async {
        stream.write_all(text.as_bytes()).await?;
        stream.shutdown().await
    })
    .await
    .map_err(|_| io::ErrorKind::TimedOut)?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_text(text: &str) -> Result<Request, Option<u16>> {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(read(&mut text.as_bytes()))
    }

    #[test]
    fn reads_an_offer() {
        let request = read_text(
            "POST /whip HTTP/1.1\r\nHost: a\r\nauthorization: bearer secret\r\n\
             Content-Type: application/sdp\r\nContent-Length: 3\r\n\r\nv=0",
        )
        .unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/whip");
        assert_eq!(request.token.unwrap().as_str(), "secret");
        assert_eq!(request.content.unwrap(), "application/sdp");
        assert_eq!(request.body, "v=0");
    }

    #[test]
    fn refuses_what_is_unclear_or_too_long() {
        for (head, status) in [
            ("Content-Length: 1\r\nContent-Length: 1", Some(400)),
            ("Content-Length: +1", Some(400)),
            ("Transfer-Encoding: chunked", Some(400)),
            ("Content-Length: 65537", Some(413)),
            ("Content-Length: 99999999999999999999999", Some(413)),
            (
                "Authorization: Bearer a\r\nAuthorization: Bearer b",
                Some(400),
            ),
            // The body never comes.
            ("Content-Length: 9", None),
        ] {
            let text = format!("POST / HTTP/1.1\r\n{head}\r\n\r\nx");
            assert_eq!(read_text(&text), Err(status), "{head}");
        }
        let long = format!("GET / HTTP/1.1\r\nA: {}", "a".repeat(MAX_HEAD + MAX_BODY));
        assert_eq!(read_text(&long), Err(Some(431)));
        let many = format!(
            "GET / HTTP/1.1\r\n{}\r\n",
            "A: b\r\n".repeat(MAX_FIELDS + 1)
        );
        assert_eq!(read_text(&many), Err(Some(431)));
        assert_eq!(read_text("nonsense\r\n\r\n"), Err(Some(400)));
    }
}
