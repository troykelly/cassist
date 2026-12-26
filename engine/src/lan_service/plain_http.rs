// SPDX-License-Identifier: Apache-2.0
//! The port without encryption, usually 80. It only sends browsers on to HTTPS.
//!
//! Nothing that a client sends here is kept, checked as a password or token, or used as
//! a command. A request that could carry one is refused before its body is read. The one
//! other thing that it answers is the question of an ACME server (HTTP-01, RFC 8555,
//! section 8.3), if the owner chose that.

use super::{
    accept::{Accept, Admissions, Failure},
    identity::{local_interface, WebName},
};
use std::{
    io,
    net::{SocketAddr, TcpListener},
    sync::{Arc, Mutex, PoisonError},
    thread::JoinHandle,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::oneshot,
    task::JoinSet,
    time::{self, Instant},
};

const MAX_HEAD: usize = 8 * 1024;
const MAX_FIELDS: usize = 64;
const MAX_CONNECTIONS: usize = 16;
const DEADLINE: Duration = Duration::from_secs(5);
/// How much of a refused request is thrown away, so that the client sees the answer.
const DRAIN: usize = 64 * 1024;
const ACME: &str = "/.well-known/acme-challenge/";

/// The answer to the question of an ACME server, while one is expected.
#[derive(Default)]
pub struct Challenge(Mutex<Shared>);

#[derive(Default)]
struct Shared {
    /// How many ports could give the answer.
    ports: usize,
    /// The token, and the answer.
    expected: Option<(String, String)>,
}

impl Challenge {
    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether anybody could ask at all.
    pub(crate) fn is_served(&self) -> bool {
        self.lock().ports > 0
    }

    pub(crate) fn expect(&self, token: &str, answer: &str) {
        self.lock().expected = Some((token.to_owned(), answer.to_owned()));
    }

    pub(crate) fn clear(&self) {
        self.lock().expected = None;
    }

    fn answer(&self, asked: &str) -> Option<String> {
        let shared = self.lock();
        let (token, answer) = shared.expected.as_ref()?;
        (token == asked).then(|| answer.clone())
    }
}

/// Runs until it is dropped.
#[must_use]
pub struct PlainHttp {
    address: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
    challenge: Arc<Challenge>,
}

struct Site {
    /// `https://` with the address of the engine.
    origin: String,
    port: u16,
    web: Arc<WebName>,
    challenge: Arc<Challenge>,
}

impl PlainHttp {
    /// `origin` is that of the HTTPS service, with its address, and `web` the name that
    /// it shares with it.
    pub fn start(
        listener: TcpListener,
        origin: &str,
        web: Arc<WebName>,
        challenge: Arc<Challenge>,
    ) -> io::Result<Self> {
        let refused = || io::Error::from(io::ErrorKind::InvalidInput);
        let address = listener.local_addr()?;
        let target = url::Url::parse(origin).map_err(|_| refused())?;
        if !local_interface(address.ip()) || target.scheme() != "https" {
            return Err(refused());
        }
        let site = Arc::new(Site {
            origin: target.origin().ascii_serialization(),
            port: target.port_or_known_default().ok_or_else(refused)?,
            web,
            challenge: Arc::clone(&challenge),
        });
        listener.set_nonblocking(true)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        let listener = {
            let _entered = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (stop, stopped) = oneshot::channel();
        let worker = std::thread::Builder::new()
            .name("cassist-plain-http".into())
            .spawn(move || runtime.block_on(run(listener, site, stopped)))?;
        challenge.lock().ports += 1;
        Ok(Self {
            address,
            stop: Some(stop),
            worker: Some(worker),
            challenge,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }
}

impl Drop for PlainHttp {
    fn drop(&mut self) {
        self.challenge.lock().ports -= 1;
        drop(self.stop.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

async fn run(listener: impl Accept, site: Arc<Site>, mut stop: oneshot::Receiver<()>) {
    let mut admissions = Admissions::new();
    let mut tasks = JoinSet::new();
    loop {
        let now = Instant::now();
        let deferred = admissions.wait_until(now);
        tokio::select! {
            biased;
            _ = &mut stop => return,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            _ = time::sleep_until(deferred.unwrap_or(now)), if deferred.is_some() => {}
            incoming = listener.next_socket(), if deferred.is_none() && tasks.len() < MAX_CONNECTIONS => {
                let accepted = Instant::now();
                admissions.record(accepted);
                let mut socket = match incoming {
                    Ok((socket, _)) => socket,
                    Err(error) => match Failure::of(&error) {
                        Failure::Connection => continue,
                        Failure::Resources => {
                            admissions.pause(accepted);
                            continue;
                        }
                        // HTTPS itself still works.
                        Failure::Listener => return,
                    },
                };
                let site = Arc::clone(&site);
                tasks.spawn(async move {
                    let _ = time::timeout_at(accepted + DEADLINE, serve(&mut socket, &site)).await;
                });
            }
        }
    }
}

async fn serve(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), site: &Site) -> io::Result<()> {
    let mut bytes = zeroize::Zeroizing::new(vec![0; MAX_HEAD]);
    let mut filled = 0;
    let answer = loop {
        let read = stream.read(&mut bytes[filled..]).await?;
        if read == 0 {
            return Ok(());
        }
        filled += read;
        if let Some(answer) = site.answer(&bytes[..filled]) {
            break answer;
        }
        if filled == MAX_HEAD {
            break refuse("431 Request Header Fields Too Large");
        }
    };
    drop(bytes);
    stream.write_all(answer.as_bytes()).await?;
    stream.shutdown().await?;
    // Closing with unread data would take the answer away from the client.
    let mut rest = zeroize::Zeroizing::new([0; 1024]);
    let mut drained = 0;
    while drained < DRAIN {
        match stream.read(&mut rest[..]).await? {
            0 => break,
            read => drained += read,
        }
    }
    Ok(())
}

fn refuse(status: &str) -> String {
    respond(
        status,
        "",
        "This address is only for encrypted connections.\n",
    )
}

fn respond(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nContent-Type: text/plain\r\n\
         {headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

impl Site {
    /// `None` until the head is complete.
    fn answer(&self, head: &[u8]) -> Option<String> {
        const BAD: &str = "400 Bad Request";
        let mut slots = [httparse::EMPTY_HEADER; MAX_FIELDS];
        let mut request = httparse::Request::new(&mut slots);
        match request.parse(head) {
            Ok(httparse::Status::Complete(_)) => {}
            Ok(httparse::Status::Partial) => return None,
            Err(_) => return Some(refuse(BAD)),
        }
        let is_head = request.method == Some("HEAD");
        if !is_head && request.method != Some("GET") {
            return Some(refuse("403 Forbidden"));
        }
        // What follows a question mark can be a secret, and is not repeated.
        let path = request.path.unwrap_or_default();
        let path = path.split(['?', '#']).next().unwrap_or_default();
        if let Some(token) = path.strip_prefix(ACME) {
            let answer = self.challenge.answer(token);
            return Some(match answer {
                Some(answer) if !is_head => respond("200 OK", "", &answer),
                _ => refuse("404 Not Found"),
            });
        }
        let mut hosts = request
            .headers
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case("Host"));
        let host = hosts
            .next()
            .and_then(|host| std::str::from_utf8(host.value).ok());
        let target = host.filter(|_| hosts.next().is_none());
        // Whoever asks for a name that is not ours gets no link at all.
        let Some(target) = target.and_then(|host| self.target(host)) else {
            return Some(refuse(BAD));
        };
        // Always the first page: a path can hold a secret too. And not a permanent
        // redirect, which a browser would keep when the name is gone.
        let location = format!("Location: {target}/\r\n");
        Some(respond("307 Temporary Redirect", &location, ""))
    }

    /// Where to go for one of our own names, always from our own list.
    fn target(&self, host: &str) -> Option<String> {
        let own = self.origin.strip_prefix("https://")?;
        let name = |host: &str| match host.rsplit_once(':') {
            // The colons inside the brackets of IPv6 are none before a port.
            Some((name, port)) if !port.ends_with(']') => name.to_owned(),
            _ => host.to_owned(),
        };
        if name(own) == name(host) {
            return Some(self.origin.clone());
        }
        self.named(host)
    }

    /// The HTTPS origin for the owner's name. No other name is ever repeated.
    fn named(&self, host: &str) -> Option<String> {
        let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
        let known = self.web.name()?;
        let is_known = known.eq_ignore_ascii_case(name);
        is_known.then(|| match self.port {
            443 => format!("https://{known}"),
            port => format!("https://{known}:{port}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpStream,
    };

    fn site(origin: &str) -> Site {
        let web = Arc::new(WebName::default());
        web.set("cassist.example.com").unwrap();
        Site {
            origin: origin.into(),
            port: url::Url::parse(origin)
                .unwrap()
                .port_or_known_default()
                .unwrap(),
            web,
            challenge: Arc::default(),
        }
    }

    fn location(site: &Site, path: &str, host: &str) -> String {
        let head = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        let answer = site.answer(head.as_bytes()).unwrap();
        assert!(answer.starts_with("HTTP/1.1 307 "), "{answer}");
        assert!(!answer.contains("Strict-Transport"), "{answer}");
        let line = answer
            .lines()
            .find_map(|line| line.strip_prefix("Location: "));
        line.unwrap().to_owned()
    }

    #[test]
    fn sends_a_browser_on_to_the_first_page_of_our_own_names() {
        let high = site("https://192.168.1.20:8443");
        let own = "https://192.168.1.20:8443/";
        let named = "https://cassist.example.com:8443/";
        for (path, host, expected) in [
            ("/", "192.168.1.20", own),
            ("/", "192.168.1.20:80", own),
            // Neither the path nor what follows it: both could hold a secret.
            ("/rooms/secret?token=abc", "192.168.1.20", own),
            ("//evil.example/x", "192.168.1.20", own),
            ("/", "Cassist.example.com", named),
            ("/", "cassist.example.com:80", named),
        ] {
            assert_eq!(location(&high, path, host), expected, "{path} {host}");
        }
        let normal = site("https://192.168.1.20");
        assert_eq!(
            location(&normal, "/", "192.168.1.20"),
            "https://192.168.1.20/"
        );
        let name = "cassist.example.com";
        assert_eq!(location(&normal, "/", name), "https://cassist.example.com/");
        let v6 = site("https://[fd00::1]:8443");
        for host in ["[fd00::1]", "[fd00::1]:80"] {
            assert_eq!(location(&v6, "/", host), "https://[fd00::1]:8443/");
        }
    }

    #[test]
    fn a_foreign_name_gets_no_link() {
        let site = site("https://192.168.1.20:8443");
        for host in [
            "evil.example",
            "192.168.1.21",
            "",
            "192.168.1.20.evil.example",
            "[fd00::1]",
        ] {
            let head = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
            let answer = site.answer(head.as_bytes()).unwrap();
            assert!(answer.starts_with("HTTP/1.1 400 "), "{host}");
            assert!(
                !answer.contains("https") && !answer.contains("192.168"),
                "{host}"
            );
        }
        let answer = site.answer(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        assert!(answer.starts_with("HTTP/1.1 400 "));
    }

    #[test]
    fn refuses_everything_else() {
        let site = site("https://192.168.1.20");
        let status = |head: &str| {
            let answer = site.answer(head.as_bytes()).unwrap();
            assert!(!answer.contains("secret"), "{answer}");
            answer[9..12].to_owned()
        };
        for method in ["POST", "PUT", "DELETE", "OPTIONS", "CONNECT", "PATCH"] {
            let head = format!("{method} /v1/pairing HTTP/1.1\r\nHost: a\r\nX: secret\r\n\r\n");
            assert_eq!(status(&head), "403");
        }
        assert_eq!(status("nonsense\r\n\r\n"), "400");
        assert_eq!(
            status("GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n"),
            "400"
        );
        assert_eq!(site.answer(b"GET / HTTP/1.1\r\nHost: a\r\n"), None);
    }

    #[test]
    fn answers_only_the_question_that_is_expected() {
        let site = site("https://192.168.1.20");
        let ask = |method: &str, token: &str| {
            let head = format!("{method} {ACME}{token} HTTP/1.1\r\nHost: a\r\n\r\n");
            site.answer(head.as_bytes()).unwrap()
        };
        assert!(ask("GET", "abc").starts_with("HTTP/1.1 404 "));
        site.challenge.expect("abc", "abc.print");
        let answer = ask("GET", "abc");
        assert!(answer.starts_with("HTTP/1.1 200 ") && answer.ends_with("\r\n\r\nabc.print"));
        for other in ["", "ab", "abc/", "ABC"] {
            assert!(ask("GET", other).starts_with("HTTP/1.1 404 "), "{other}");
        }
        assert!(ask("POST", "abc").starts_with("HTTP/1.1 403 "));
        site.challenge.clear();
        assert!(ask("GET", "abc").starts_with("HTTP/1.1 404 "));
    }

    #[test]
    fn runs_until_it_is_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let challenge = Arc::<Challenge>::default();
        let web = Arc::default();
        let start = |listener, origin| {
            PlainHttp::start(listener, origin, Arc::clone(&web), Arc::clone(&challenge))
        };
        assert!(start(listener.try_clone().unwrap(), "http://127.0.0.1").is_err());
        let server = start(listener, "https://127.0.0.1:8443").unwrap();
        assert!(challenge.is_served());
        let ask = |request: &[u8]| {
            let mut client = TcpStream::connect(server.local_addr()).unwrap();
            client.write_all(request).unwrap();
            let mut answer = String::new();
            client.read_to_string(&mut answer).unwrap();
            answer
        };
        let answer = ask(b"GET /x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(answer.contains("\r\nLocation: https://127.0.0.1:8443/\r\n"));
        // The body is still on its way when the answer comes.
        let mut post = b"POST /v1/pairing HTTP/1.1\r\nContent-Length: 20000\r\n\r\n".to_vec();
        post.resize(post.len() + 20000, b'x');
        assert!(ask(&post).starts_with("HTTP/1.1 403 "));
        let long = [b"GET / HTTP/1.1\r\nX: ".as_slice(), &[b'x'; MAX_HEAD]].concat();
        assert!(ask(&long).starts_with("HTTP/1.1 431 "));
        let address = server.local_addr();
        drop(server);
        assert!(!challenge.is_served());
        assert!(TcpStream::connect(address).is_err());
    }
}
