// SPDX-License-Identifier: Apache-2.0
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cassist_engine::{
    audiobookshelf as abs, emby,
    lan::{AccessList, ControllerId, Permission},
    lan_service::{LibraryAccount, LibraryAdapter, LibraryCatalog, LocalService, SessionCatalog},
    url_source::{HttpsTrust, OriginRule},
};
use rustls::{
    client::Resumption,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName},
    ClientConfig, ClientConnection, RootCertStore, StreamOwned,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::{self, BufRead, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use x509_parser::parse_x509_certificate;

const NONCE: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const DIFFERENT_NONCE: &str = "BAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

struct Fixture {
    service: LocalService,
    address: SocketAddr,
    leaf: CertificateDer<'static>,
    client: Arc<ClientConfig>,
}

struct CountedSocket {
    tcp: TcpStream,
    bytes_in: usize,
    bytes_out: usize,
}

impl Read for CountedSocket {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let n = self.tcp.read(bytes)?;
        self.bytes_in += n;
        Ok(n)
    }
}

impl Write for CountedSocket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.tcp.write(bytes)?;
        self.bytes_out += n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

fn keypair(san: &str) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec![san.into()]).unwrap();
    (
        cert.der().clone(),
        signing_key.serialize_der().try_into().unwrap(),
    )
}

fn setup(host: &str, bind: &str) -> Fixture {
    setup_with_catalog(host, bind, None)
}

fn setup_with_catalog(host: &str, bind: &str, catalog: Option<SessionCatalog>) -> Fixture {
    setup_with_catalogs(host, bind, catalog, None)
}

fn setup_with_catalogs(
    host: &str,
    bind: &str,
    catalog: Option<SessionCatalog>,
    library: Option<LibraryCatalog>,
) -> Fixture {
    let listener = TcpListener::bind(bind).unwrap();
    let address = listener.local_addr().unwrap();
    let (leaf, key) = keypair(host.trim_matches(['[', ']']));
    let origin = format!("https://{host}:{}", address.port());
    let service =
        LocalService::start_with_catalogs(listener, &origin, leaf.clone(), key, catalog, library)
            .unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(leaf.clone()).unwrap();
    #[allow(deprecated, reason = "match the server's classical provider")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut client = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client.alpn_protocols = vec![b"http/1.1".to_vec()];
    client.resumption = Resumption::disabled();
    Fixture {
        service,
        address,
        leaf,
        client: Arc::new(client),
    }
}

fn acl() -> AccessList {
    AccessList::new(
        &["syntheticTarget"],
        &[],
        &["syntheticGraph"],
        &["syntheticGraph"],
    )
    .unwrap()
}

impl Fixture {
    fn peer(
        &self,
        host: &str,
        expected_pin: &str,
    ) -> io::Result<StreamOwned<ClientConnection, CountedSocket>> {
        let tcp = TcpStream::connect_timeout(&self.address, Duration::from_secs(2))?;
        tcp.set_read_timeout(Some(Duration::from_secs(8)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(8)))?;
        tcp.set_nodelay(true)?;
        let mut socket = CountedSocket {
            tcp,
            bytes_in: 0,
            bytes_out: 0,
        };
        let name = ServerName::try_from(host.to_owned()).unwrap();
        let mut client = ClientConnection::new(Arc::clone(&self.client), name).unwrap();
        while client.is_handshaking() {
            client.complete_io(&mut socket)?;
        }
        let peer = &client.peer_certificates().unwrap()[0];
        let actual = leaf_pin(peer);
        if actual != expected_pin {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "synthetic pin mismatch",
            ));
        }
        assert_eq!(client.alpn_protocol(), Some(b"http/1.1".as_slice()));
        assert_eq!(client.handshake_kind(), Some(rustls::HandshakeKind::Full));
        Ok(StreamOwned::new(client, socket))
    }

    fn request(&self, head: &str, body: &[u8]) -> Reply {
        self.request_as("127.0.0.1", &leaf_pin(&self.leaf), head, body)
    }

    fn request_as(&self, host: &str, pin: &str, head: &str, body: &[u8]) -> Reply {
        let mut tls = self.peer(host, pin).unwrap();
        self.exchange(host, head, body, &mut tls)
    }

    fn exchange(
        &self,
        host: &str,
        head: &str,
        body: &[u8],
        tls: &mut StreamOwned<ClientConnection, CountedSocket>,
    ) -> Reply {
        let head = head.replace("@host", &format!("{host}:{}", self.address.port()));
        let mut request = head.into_bytes();
        request.extend_from_slice(body);
        tls.write_all(&request).unwrap();
        tls.flush().unwrap();
        let mut response = Vec::new();
        tls.read_to_end(&mut response).unwrap();
        let mut reply = Reply::parse(&response);
        reply.tls_bytes = (tls.sock.bytes_out, tls.sock.bytes_in);
        reply
    }
}

fn leaf_pin(leaf: &CertificateDer<'_>) -> String {
    let (_, cert) = parse_x509_certificate(leaf).unwrap();
    URL_SAFE_NO_PAD.encode(Sha256::digest(cert.public_key().raw))
}

struct Reply {
    status: u16,
    headers: String,
    body: Value,
    plaintext_bytes: usize,
    tls_bytes: (usize, usize),
}
impl Reply {
    fn parse(response: &[u8]) -> Self {
        let response = std::str::from_utf8(response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        assert!(headers.contains("\r\nCache-Control: no-store\r\n"));
        assert_eq!(
            headers
                .lines()
                .find_map(|h| h.strip_prefix("Content-Length: "))
                .unwrap()
                .parse::<usize>()
                .unwrap(),
            body.len()
        );
        Self {
            status,
            headers: headers.into(),
            body: if status == 204 {
                assert!(body.is_empty());
                Value::Null
            } else {
                serde_json::from_str(body).unwrap()
            },
            plaintext_bytes: response.len(),
            tls_bytes: (0, 0),
        }
    }

    fn problem(&self, status: u16, kind: &str, title: &str) {
        assert_eq!(self.status, status);
        assert_eq!(
            self.body,
            json!({"type": format!("/problems/{kind}"), "title": title, "status": status})
        );
        assert!(self
            .headers
            .contains("\r\nContent-Type: application/problem+json\r\n"));
        if status == 401 {
            assert!(self
                .headers
                .lines()
                .any(|h| h == "WWW-Authenticate: Bearer realm=\"cassist-local\""));
        }
        if matches!(status, 429 | 503) {
            assert!(self.headers.lines().any(|h| h == "Retry-After: 1"));
        }
    }
}

fn pair_head(len: usize) -> String {
    format!("POST /v1/pairing HTTP/1.1\r\nHost: @host\r\nContent-Type: application/json\r\nContent-Length: {len}\r\n\r\n")
}
fn pairing(grant: &Value, nonce: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"grant": grant["grant"], "retryNonce": nonce})).unwrap()
}
fn cap_head(token: &Value) -> String {
    format!(
        "GET /v1/capabilities HTTP/1.1\r\nHost: @host\r\nAuthorization: Bearer {}\r\n\r\n",
        token.as_str().unwrap()
    )
}

#[test]
fn tls_pair_bearer_and_revocation_on_loopback() {
    let fixture = setup("127.0.0.1", "127.0.0.1:0");
    let handoff = fixture
        .service
        .issue_grant(Permission::Read, acl())
        .unwrap();
    let envelope: Value = serde_json::from_slice(&handoff.envelope).unwrap();
    assert!(handoff.envelope.len() < 1024);
    assert_eq!(envelope["origin"], format!("https://{}", fixture.address));
    assert_eq!(envelope["version"], 1);
    assert_eq!(envelope["spkiSha256"], leaf_pin(&fixture.leaf));
    assert!(fixture.peer("127.0.0.1", DIFFERENT_NONCE).is_err());
    assert!(fixture
        .peer("wrong.invalid", envelope["spkiSha256"].as_str().unwrap())
        .is_err());

    let payload = pairing(&envelope, NONCE);
    let head = pair_head(payload.len());
    let wrong = pairing(&envelope, DIFFERENT_NONCE);
    let mut plaintext = TcpStream::connect(fixture.address).unwrap();
    plaintext
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    // TLS might emit a protocol alert or close. It must not emit any HTTP.
    plaintext
        .write_all(&[head.as_bytes(), &payload].concat())
        .unwrap();
    let mut bytes = [0; 64];
    if let Ok(n) = plaintext.read(&mut bytes) {
        assert!(!bytes[..n].starts_with(b"HTTP"));
    }

    // Competing identical exchanges recover the same controller and token.
    let receipts: Vec<_> = thread::scope(|scope| {
        let one = scope.spawn(|| fixture.request(&head, &payload));
        let two = scope.spawn(|| fixture.request(&head, &payload));
        vec![one.join().unwrap(), two.join().unwrap()]
    });
    assert_eq!(receipts[0].status, 201);
    assert_eq!(receipts[1].status, 201);
    assert_eq!(receipts[0].body, receipts[1].body);
    let receipt = &receipts[0].body;
    assert_eq!(receipt["tokenType"], "Bearer");
    assert_eq!(receipt["permission"], "read");
    fixture
        .request(&head, &wrong)
        .problem(403, "invalid_pairing_grant", "Invalid pairing grant");
    let auth = cap_head(&receipt["accessToken"]);
    let caps = fixture.request(&auth, &[]);
    assert_eq!(caps.status, 200);
    assert_eq!(caps.body["permission"], "read");
    assert_eq!(caps.body["targetSetIds"], json!([]));
    assert_eq!(caps.body["graphIds"], json!([]));
    assert!(caps.body["features"]
        .as_object()
        .unwrap()
        .values()
        .all(|v| v == "unsupported"));
    fixture
        .request(&auth.replace("/v1/capabilities", "/v1/admin/revoke"), &[])
        .problem(404, "not_found", "Not found");
    fixture.request(&cap_head(&json!(NONCE)), &[]).problem(
        401,
        "unauthenticated",
        "Unauthenticated",
    );
    let missing = "GET /v1/capabilities HTTP/1.1\r\nHost: @host\r\n\r\n";
    fixture
        .request(missing, &[])
        .problem(401, "unauthenticated", "Unauthenticated");
    let controller = ControllerId::parse(receipt["controllerId"].as_str().unwrap()).unwrap();
    fixture
        .service
        .replace_binding(controller, Permission::Control, acl())
        .unwrap();
    assert_eq!(fixture.request(&auth, &[]).body["permission"], "control");
    fixture
        .request(&head, &payload)
        .problem(403, "invalid_pairing_grant", "Invalid pairing grant");
    assert!(fixture.service.revoke_grant(handoff.id).unwrap());
    fixture
        .request(&auth, &[])
        .problem(401, "unauthenticated", "Unauthenticated");
    fixture
        .request(&head, &payload)
        .problem(403, "invalid_pairing_grant", "Invalid pairing grant");
    fixture.service.shutdown().unwrap();
    assert!(TcpStream::connect(fixture.address).is_err());
}

#[test]
fn strict_request_framing_and_closed_json() {
    let fixture = setup("127.0.0.1", "127.0.0.1:0");
    let handoff = fixture
        .service
        .issue_grant(Permission::Read, acl())
        .unwrap();
    let envelope: Value = serde_json::from_slice(&handoff.envelope).unwrap();
    let body = pairing(&envelope, NONCE);
    let head = pair_head(body.len());
    for malformed in [
        head.replace("Host: @host", "Host: another.invalid"),
        head.replace("Host: @host", "Host: @host\r\nHost: @host"),
        head.replace(
            "Host: @host",
            "Host: @host\r\nOrigin: https://not-engine.invalid",
        ),
        head.replace("Host: @host", "Host: @host\r\nCookie: session=synth"),
        head.replace("Host: @host", "Host: @host\r\nTransfer-Encoding: chunked"),
        head.replace(
            "Host: @host",
            &format!("Host: @host\r\nContent-Length: {}", body.len()),
        ),
        head.replace("/v1/pairing", "https://@host/v1/pairing"),
        head.replace("POST", "\r\nPOST"),
        head.replace("Host: @host\r\n", "Host: @host\n"),
        head.replace("HTTP/1.1", "HTTP/1.0"),
    ] {
        fixture
            .request(&malformed, &body)
            .problem(400, "invalid_request", "Invalid request");
    }
    let grant = envelope["grant"].as_str().unwrap();
    for invalid in [
        format!(r#"{{"grant":"{grant}","grant":"{grant}","retryNonce":"{NONCE}"}}"#),
        format!(r#"["{grant}","{NONCE}"]"#),
        format!(r#"{{"grant":"{grant}","retryNonce":"{NONCE}","extra":1}}"#),
        format!(r#"{{"grant":"{grant}","retryNonce":"{NONCE}="}}"#),
    ] {
        fixture
            .request(&pair_head(invalid.len()), invalid.as_bytes())
            .problem(400, "invalid_request", "Invalid request");
    }
    fixture
        .request(&head.replace("application/json", "text/plain"), &body)
        .problem(415, "unsupported_media_type", "Unsupported media type");
    fixture
        .request(
            &head.replace("Content-Type", "Content-Encoding: gzip\r\nContent-Type"),
            &body,
        )
        .problem(415, "unsupported_media_type", "Unsupported media type");
    fixture
        .request(&pair_head(4097), &[])
        .problem(413, "body_too_large", "Body too large");
    // None of the malformed exchanges consumed the grant.
    assert_eq!(fixture.request(&head, &body).status, 201);
}

#[test]
fn configured_listener_and_identity_are_owned() {
    let fixture = setup("engine.invalid", "127.0.0.1:0");
    let grant = fixture
        .service
        .issue_grant(Permission::Control, acl())
        .unwrap();
    let envelope: Value = serde_json::from_slice(&grant.envelope).unwrap();
    let pin = envelope["spkiSha256"].as_str().unwrap();
    let body = pairing(&envelope, NONCE);
    let reply = fixture.request_as("engine.invalid", pin, &pair_head(body.len()), &body);
    assert_eq!(reply.status, 201);
    assert_eq!(reply.body["permission"], "control");
    let auth = cap_head(&reply.body["accessToken"]);
    fixture
        .request_as(
            "engine.invalid",
            pin,
            &auth.replace("@host", "other.invalid"),
            &[],
        )
        .problem(400, "invalid_request", "Invalid request");

    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let (_, key) = keypair("another.invalid");
    assert!(LocalService::start(
        socket,
        &format!("https://engine.invalid:{}", address.port()),
        fixture.leaf.clone(),
        key
    )
    .is_err());
    assert!(TcpStream::connect(address).is_err());
}

#[test]
fn closes_slow_peers_by_absolute_deadline_and_cancels_on_shutdown() {
    let fixture = setup("127.0.0.1", "127.0.0.1:0");
    let pin = leaf_pin(&fixture.leaf);
    let mut partial = fixture.peer("127.0.0.1", &pin).unwrap();
    partial.write_all(b"POST /v1/pairing HTTP/1.1\r\n").unwrap();
    partial.flush().unwrap();
    for _ in 0..3 {
        thread::sleep(Duration::from_secs(1));
        partial.write_all(b"X-Partial: abc\r\n").unwrap();
        partial.flush().unwrap();
    }
    let last = Instant::now();
    let mut data = Vec::new();
    // Absolute deadline: elapsed around two seconds since the last trickle,
    // not a new five-second timeout. A mid-request close cannot commit pairing.
    let result = partial.read_to_end(&mut data);
    assert!(data.is_empty());
    assert!(result.is_ok() || result.unwrap_err().kind() == io::ErrorKind::UnexpectedEof);
    assert!(last.elapsed() < Duration::from_secs(4));
    let mut clients = Vec::new();
    for _ in 0..8 {
        clients.push(TcpStream::connect(fixture.address).unwrap());
    }
    let start = Instant::now();
    fixture.service.shutdown().unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(TcpStream::connect(fixture.address).is_err());
}

#[test]
#[ignore = "latency/bytes software loopback probe, not a test threshold"]
fn measure_lan_service_overhead() {
    let fixture = setup("127.0.0.1", "127.0.0.1:0");
    let grant = fixture
        .service
        .issue_grant(Permission::Read, acl())
        .unwrap();
    let envelope: Value = serde_json::from_slice(&grant.envelope).unwrap();
    let payload = pairing(&envelope, NONCE);
    let pin = leaf_pin(&fixture.leaf);
    let head = pair_head(payload.len());
    let initial = fixture.request_as("127.0.0.1", &pin, &head, &payload);
    let cap = cap_head(&initial.body["accessToken"]);
    let mut elapsed = [Vec::new(), Vec::new()];
    let mut observed_bytes = [(0, (0, 0)); 2];
    let mut handshakes = Vec::new();
    for i in 0..14 {
        for mode in [i % 2, 1 - (i % 2)] {
            let start = Instant::now();
            let mut peer = fixture.peer("127.0.0.1", &pin).unwrap();
            handshakes.push(start.elapsed());
            let response = if mode == 0 {
                fixture.exchange("127.0.0.1", &cap, &[], &mut peer)
            } else {
                fixture.exchange("127.0.0.1", &head, &payload, &mut peer)
            };
            elapsed[mode].push(start.elapsed());
            observed_bytes[mode] = (response.plaintext_bytes, response.tls_bytes);
            assert_eq!(response.status, if mode == 0 { 200 } else { 201 });
        }
    }
    handshakes.sort_unstable();
    eprintln!(
        "connect_verify min={:?} median_upper={:?} max={:?}",
        handshakes[0],
        handshakes[handshakes.len() / 2],
        handshakes[handshakes.len() - 1]
    );
    for (mode, times) in elapsed.iter_mut().enumerate() {
        times.sort_unstable();
        eprintln!(
            "mode={mode} min={:?} median_upper={:?} max={:?} http_reply_bytes={} tls_up_down={:?}",
            times[0],
            times[times.len() / 2],
            times[times.len() - 1],
            observed_bytes[mode].0,
            observed_bytes[mode].1
        );
    }
    fixture.service.shutdown().unwrap();
    assert!(TcpStream::connect(fixture.address).is_err());
}

#[test]
#[ignore = "synthetic fixture driven by generated v1 Python client"]
fn generated_client_loopback_fixture() {
    // Do not emit a handoff frame if someone runs all ignored probes manually.
    assert_eq!(
        std::env::var("CASSIST_SYNTHETIC_CLIENT_TEST").as_deref(),
        Ok("1")
    );
    let sessions = std::env::var_os("CASSIST_SYNTHETIC_SESSIONS").is_some();
    let library = std::env::var_os("CASSIST_SYNTHETIC_LIBRARY").is_some();
    let providers = library.then(provider_fixture);
    let (upstream, catalog) = providers.unzip();
    let fixture = if let Some(catalog) = catalog {
        setup_with_catalogs("127.0.0.1", "127.0.0.1:0", None, Some(catalog))
    } else if sessions {
        session_fixture()
    } else {
        setup("127.0.0.1", "127.0.0.1:0")
    };
    let grant = fixture
        .service
        .issue_grant(
            if sessions {
                Permission::Control
            } else {
                Permission::Read
            },
            if sessions {
                session_acl(true)
            } else if library {
                library_acl()
            } else {
                acl()
            },
        )
        .unwrap();
    // Anonymous inherited pipes, not a file, log, command line or network admin.
    // The driver strips the synthetic fixture frame from its output.
    println!(
        "FIXTURE {} {}",
        URL_SAFE_NO_PAD.encode(&grant.envelope),
        URL_SAFE_NO_PAD.encode(&fixture.leaf)
    );
    io::stdout().flush().unwrap();
    let mut command = String::new();
    let mut input = io::stdin().lock();
    input.read_line(&mut command).unwrap();
    if command.trim() == "mutate" {
        let upstream = upstream.as_ref().unwrap();
        upstream.mode.store(1, Ordering::SeqCst);
        println!("MUTATED");
        io::stdout().flush().unwrap();
        command.clear();
        input.read_line(&mut command).unwrap();
    }
    assert_eq!(command.trim(), "revoke");
    assert!(fixture.service.revoke_grant(grant.id).unwrap());
    println!("REVOKED");
    io::stdout().flush().unwrap();
    command.clear();
    input.read_line(&mut command).unwrap();
    assert_eq!(command.trim(), "stop");
    fixture.service.shutdown().unwrap();
}

fn session_fixture() -> Fixture {
    setup_with_catalog(
        "127.0.0.1",
        "127.0.0.1:0",
        Some(
            SessionCatalog::new(
                &["syntheticTarget", "hiddenTarget"],
                &["syntheticSource", "hiddenSource"],
            )
            .unwrap(),
        ),
    )
}

struct Upstream {
    mode: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for Upstream {
    fn drop(&mut self) {
        let _ = self.stop.take().unwrap().send(());
        self.worker.take().unwrap().join().unwrap();
    }
}

fn provider_fixture() -> (Upstream, LibraryCatalog) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!(
        "https://fixture.invalid:{}",
        listener.local_addr().unwrap().port()
    );
    let (leaf, key) = keypair("fixture.invalid");
    let trust = HttpsTrust::from_der(&[leaf.as_ref()]).unwrap();
    let rule = OriginRule::new(&origin, "127.0.0.1".parse().unwrap()).unwrap();
    let abs = abs::Client::authorize(
        &format!("{origin}/abs/"),
        rule.clone(),
        trust.clone(),
        "synthetic-abs",
        Duration::from_secs(2),
    )
    .unwrap();
    let emby = emby::Client::authorize(
        &format!("{origin}/emby/"),
        rule,
        trust,
        emby::Id::new("server-1").unwrap(),
        emby::Id::new("user-1").unwrap(),
        "synthetic-emby",
        Duration::from_secs(2),
    )
    .unwrap();
    let catalog = LibraryCatalog::new(vec![
        LibraryAccount::new(
            "privateAbs",
            "Books",
            LibraryAdapter::Audiobookshelf {
                client: Arc::new(abs),
                roots: vec![abs::Id::new("abs-root").unwrap()],
            },
        )
        .unwrap(),
        LibraryAccount::new(
            "privateEmby",
            "Music",
            LibraryAdapter::Emby {
                client: Arc::new(emby),
                roots: vec![emby::Id::new("emby-root").unwrap()],
            },
        )
        .unwrap(),
    ])
    .unwrap();
    #[allow(deprecated)]
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![leaf], key)
    .unwrap();
    let tls = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let mode = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let (mode_worker, calls_worker) = (mode.clone(), calls.clone());
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    let worker = thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    accepted = listener.accept() => {
                        let (socket,_) = accepted.unwrap();
                        let mode = mode_worker.load(Ordering::SeqCst);
                        calls_worker.fetch_add(1,Ordering::SeqCst);
                        tokio::time::timeout(Duration::from_secs(3), answer_provider(tls.clone(), socket, mode)).await.unwrap();
                    }
                }
            }
        });
    });
    (
        Upstream {
            mode,
            calls,
            stop: Some(stop),
            worker: Some(worker),
        },
        catalog,
    )
}

async fn answer_provider(
    tls: tokio_rustls::TlsAcceptor,
    socket: tokio::net::TcpStream,
    mode: usize,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut socket = tls.accept(socket).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        assert!(head.len() < 8192);
        head.push(socket.read_u8().await.unwrap());
    }
    let head = String::from_utf8(head).unwrap();
    let path = head
        .lines()
        .next()
        .unwrap()
        .strip_prefix("GET ")
        .unwrap()
        .strip_suffix(" HTTP/1.1")
        .unwrap();
    let url = url::Url::parse(&format!("https://fixture.invalid{path}")).unwrap();
    let (is_abs, is_identity) = (
        path.starts_with("/abs/"),
        path.ends_with("/System/Info/Public"),
    );
    assert_eq!(
        head.contains("authorization: Bearer synthetic-abs\r\n"),
        is_abs
    );
    assert_eq!(
        head.contains("x-emby-token: synthetic-emby\r\n"),
        !is_abs && !is_identity
    );
    let body = match url.path() {
        "/abs/api/libraries" => {
            json!({"libraries":[{"id":"abs-root","name":"Fiction","mediaType":"book"},{"id":"abs-hidden","name":"Hidden","mediaType":"book"}]})
        }
        "/abs/api/libraries/abs-root/items" => {
            assert_eq!(url.query(), Some("limit=100&page=0&minified=1"));
            let total = if mode == 2 { 101 } else { 33 };
            let rows:Vec<_> = (0..total.min(100)).map(|i| json!({"id":format!("abs-item-{i}"),"libraryId":"abs-root","mediaType":"book","media":{"metadata":{"title":if mode==1 && i==0 {"Updated"} else {"Story"}}}})).collect();
            json!({"results": rows,"total":total,"limit":100,"page":0})
        }
        "/emby/emby/System/Info/Public" | "/emby/System/Info/Public" => json!({"Id":"server-1"}),
        "/emby/emby/Users/user-1/Views" | "/emby/Users/user-1/Views" => {
            json!({"Items":[{"Id":"emby-root","Name":"Music library","Type":"CollectionFolder","IsFolder":true}],"TotalRecordCount":1})
        }
        "/emby/emby/Users/user-1/Items" | "/emby/Users/user-1/Items" => {
            for (key, value) in [
                ("ParentId", "emby-root"),
                ("StartIndex", "0"),
                ("Limit", "100"),
                ("Recursive", "false"),
            ] {
                assert!(url.query_pairs().any(|(k, v)| k == key && v == value));
            }
            json!({"Items":[{"Id":"emby-child","Name":"Song","Type":"Audio","ParentId":"emby-root","RunTimeTicks":33330000},{"Id":"emby-folder","Type":"Folder","IsFolder":true,"Name":"https://discard.invalid","ParentId":"emby-root"}],"TotalRecordCount":2})
        }
        _ => panic!("unexpected synthetic provider route"),
    };
    let body = serde_json::to_vec(&body).unwrap();
    socket
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    socket.write_all(&body).await.unwrap();
    socket.shutdown().await.unwrap();
}

fn library_acl() -> AccessList {
    acl()
        .with_library_accounts(&["privateAbs", "privateEmby"])
        .unwrap()
}

fn browse(fixture: &Fixture, pair: &Value, path: &str) -> Reply {
    fixture.request(
        &format!(
            "GET {path} HTTP/1.1\r\nHost: @host\r\nAuthorization: Bearer {}\r\n\r\n",
            pair["accessToken"].as_str().unwrap()
        ),
        b"",
    )
}

#[test]
fn actual_provider_reads_are_scoped_bounded_and_revalidated() {
    let (upstream, catalog) = provider_fixture();
    let fixture = setup_with_catalogs("127.0.0.1", "127.0.0.1:0", None, Some(catalog));
    let pair = session_pair(&fixture, library_acl());
    let denied = session_pair(&fixture, acl());
    let other = session_pair(&fixture, library_acl());
    let providers = browse(&fixture, &pair, "/v1/providers");
    assert_eq!(providers.status, 200);
    assert_eq!(
        browse(&fixture, &denied, "/v1/providers").body,
        json!({"providers":[]})
    );
    let provider = providers.body["providers"][0]["id"].as_str().unwrap();
    let roots_path = format!("/v1/providers/{provider}/libraries");
    assert_eq!(browse(&fixture, &denied, &roots_path).status, 404);
    assert_eq!(browse(&fixture, &other, &roots_path).status, 404);
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 0);
    let roots = browse(&fixture, &pair, &roots_path);
    assert_eq!(roots.status, 200);
    assert_eq!(roots.body["items"].as_array().unwrap().len(), 1);
    let id = roots.body["items"][0]["id"].as_str().unwrap();
    let path = format!("/v1/library/items/{id}/children");
    let page = browse(&fixture, &pair, &path);
    assert_eq!(page.status, 200);
    assert_eq!(page.body["items"].as_array().unwrap().len(), 32);
    assert!(page.body["items"][0]["artworkId"].is_null());
    let cursor = page.body["nextCursor"].as_str().unwrap();
    let next = format!("{path}?after={cursor}");
    let second = browse(&fixture, &pair, &next);
    assert_eq!(second.status, 200);
    assert_eq!(second.body["items"].as_array().unwrap().len(), 1);
    assert!(second.body["nextCursor"].is_null());
    upstream.mode.store(1, Ordering::SeqCst);
    assert_eq!(browse(&fixture, &pair, &next).status, 410);
    upstream.mode.store(2, Ordering::SeqCst);
    assert_eq!(browse(&fixture, &pair, &path).status, 503);
    let emby_provider = providers.body["providers"][1]["id"].as_str().unwrap();
    let roots = browse(
        &fixture,
        &pair,
        &format!("/v1/providers/{emby_provider}/libraries"),
    );
    assert_eq!(roots.status, 200);
    let emby_root = roots.body["items"][0]["id"].as_str().unwrap();
    let page = browse(
        &fixture,
        &pair,
        &format!("/v1/library/items/{emby_root}/children"),
    );
    assert_eq!(page.status, 200);
    assert!(page.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["title"] == "Untitled"));
    assert!(page.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["children"] == "unsupported"));
}

fn session_acl(source: bool) -> AccessList {
    AccessList::new(
        &["syntheticTarget"],
        if source { &["syntheticSource"] } else { &[] },
        &[],
        &[],
    )
    .unwrap()
}

fn session_pair(fixture: &Fixture, acl: AccessList) -> Value {
    let grant = fixture
        .service
        .issue_grant(Permission::Control, acl)
        .unwrap();
    let envelope: Value = serde_json::from_slice(&grant.envelope).unwrap();
    let body = pairing(&envelope, NONCE);
    let response = fixture.request(&pair_head(body.len()), &body);
    assert_eq!(response.status, 201);
    response.body
}

fn request_session(
    fixture: &Fixture,
    controller: &Value,
    method: &str,
    path: &str,
    headers: &str,
    payload: &str,
) -> Reply {
    let token = controller["accessToken"].as_str().unwrap();
    let body = if payload.is_empty() {
        String::new()
    } else {
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        )
    };
    fixture.request(&format!("{method} {path} HTTP/1.1\r\nHost: @host\r\nAuthorization: Bearer {token}\r\n{body}{headers}\r\n"), payload.as_bytes())
}

fn key(n: u64) -> String {
    format!("Idempotency-Key: 00000000-0000-4000-8000-{n:012x}\r\n")
}

#[test]
#[ignore = "release ARM64 comparison; synthetic TLS only"]
fn measure_lan_session_control_overhead() {
    let f = session_fixture();
    let owner = session_pair(&f, session_acl(true));
    let caps = f.request(&cap_head(&owner["accessToken"]), &[]);
    let headers = format!(
        "{}Engine-Instance: {}\r\n",
        key(0),
        caps.body["engineInstance"].as_str().unwrap()
    );
    let created = request_session(
        &f,
        &owner,
        "POST",
        "/v1/sessions",
        &headers,
        r#"{"targetSetId":"syntheticTarget"}"#,
    );
    assert_eq!(created.status, 201);
    let path = created
        .headers
        .lines()
        .find_map(|h| h.strip_prefix("Location: "))
        .unwrap();
    let mut revision = created.body["revision"].as_str().unwrap().to_owned();
    for n in 1..=128 {
        let headers = format!("{}If-Match: {revision}\r\n", key(n));
        let response = request_session(
            &f,
            &owner,
            "POST",
            path,
            &headers,
            r#"{"kind":"enqueue","sourceId":"syntheticSource","beforeEntryId":null}"#,
        );
        if n == 64 {
            response.problem(429, "replay_capacity", "Replay capacity");
            break;
        }
        assert_eq!(response.status, 200);
        revision = response.body["revision"].as_str().unwrap().to_owned();
        // Respect the real rolling admission boundary.
        if n == 24 || n == 48 {
            thread::sleep(Duration::from_millis(1010));
        }
    }
    let mut times = Vec::new();
    let mut wire = (0, 0, 0);
    for _ in 0..14 {
        let start = Instant::now();
        let result = request_session(&f, &owner, "GET", path, "", "");
        times.push(start.elapsed());
        assert_eq!(result.body["queue"].as_array().unwrap().len(), 63);
        wire = (
            result.plaintext_bytes,
            result.tls_bytes.0,
            result.tls_bytes.1,
        );
    }
    times.sort_unstable();
    eprintln!("snapshot entries=63 min={:?} median_upper={:?} max={:?} http_down={} tls_up={} tls_down={}", times[0], times[7], times[13], wire.0, wire.1, wire.2);
}

#[test]
fn authenticated_session_reads_share_replay_and_retirement() {
    let f = session_fixture();
    let owner = session_pair(&f, session_acl(true));
    let reader = session_pair(&f, session_acl(true));
    let reader_id = ControllerId::parse(reader["controllerId"].as_str().unwrap()).unwrap();
    let owner_id = ControllerId::parse(owner["controllerId"].as_str().unwrap()).unwrap();
    let caps = f.request(&cap_head(&owner["accessToken"]), &[]);
    assert_eq!(caps.body["targetSetIds"], json!(["syntheticTarget"]));
    assert_eq!(caps.body["features"]["sessionControl"], "unsupported");
    let create_headers = format!(
        "{}Engine-Instance: {}\r\n",
        key(0),
        caps.body["engineInstance"].as_str().unwrap()
    );
    let create = || {
        request_session(
            &f,
            &owner,
            "POST",
            "/v1/sessions",
            &create_headers,
            r#"{"targetSetId":"syntheticTarget"}"#,
        )
    };
    let created = create();
    assert_eq!(created.status, 201);
    let path = created
        .headers
        .lines()
        .find_map(|h| h.strip_prefix("Location: "))
        .unwrap();
    let rev = created.body["revision"].as_str().unwrap();
    let old_cursor = created.body["cursor"].as_str().unwrap();
    let id = path.rsplit('/').next().unwrap();
    assert_eq!(created.body, create().body);
    assert_eq!(
        request_session(&f, &reader, "GET", "/v1/sessions", "", "").body,
        json!({"sessionIds":[]})
    );
    f.service
        .set_session_read_share(id, reader_id, true)
        .unwrap();
    let shared = request_session(&f, &reader, "GET", path, "", "");
    assert_eq!(shared.status, 200);
    assert_eq!(shared.body["controlAllowed"], false);
    assert_ne!(old_cursor, shared.body["cursor"]);
    let changes = format!("{path}/changes?after={old_cursor}");
    request_session(&f, &reader, "GET", &changes, "", "").problem(
        410,
        "cursor_expired",
        "Cursor expired",
    );
    let command = |user: &Value, n, revision: &str, body: &str| {
        request_session(
            &f,
            user,
            "POST",
            path,
            &format!("{}If-Match: {revision}\r\n", key(n)),
            body,
        )
    };
    let add = r#"{"kind":"enqueue","sourceId":"syntheticSource","beforeEntryId":null}"#;
    command(&reader, 1, rev, add).problem(403, "forbidden", "Forbidden");
    command(
        &owner,
        1,
        rev,
        r#"{"kind":"enqueue","sourceId":"syntheticSource"}"#,
    )
    .problem(400, "invalid_request", "Invalid request");
    let commit = command(&owner, 1, rev, add);
    assert_eq!(commit.status, 200);
    let revision = commit.body["revision"].as_str().unwrap();
    assert_eq!(
        command(
            &owner,
            1,
            rev,
            r#"{"beforeEntryId": null, "sourceId":"syntheticSource", "kind":"enqueue"}"#
        )
        .body,
        commit.body
    );
    command(&owner, 1, rev, r#"{"kind":"stop"}"#).problem(
        409,
        "idempotency_conflict",
        "Idempotency conflict",
    );
    command(&owner, 2, rev, add).problem(412, "stale_revision", "Stale revision");
    command(&owner, 2, revision, r#"{"kind":"stop"}"#).problem(
        409,
        "capability_unsupported",
        "Capability unsupported",
    );
    assert_eq!(
        request_session(&f, &owner, "GET", &changes, "", "").body,
        json!({"events":[{"cursor":commit.body["cursor"],"revision":commit.body["revision"]}], "nextCursor":commit.body["cursor"], "hasMore":false})
    );
    let snapshot = request_session(&f, &owner, "GET", path, "", "");
    assert!(snapshot
        .headers
        .lines()
        .any(|h| h == format!("ETag: {revision}")));
    let status = request_session(&f, &owner, "GET", &format!("{path}/now-playing"), "", "");
    assert_eq!(status.body["presentation"], json!({"state":"unknown"}));
    assert_eq!(status.body["controlRevision"], revision);
    let entry = snapshot.body["queue"][0]["id"].as_str().unwrap();
    let removed = command(
        &owner,
        2,
        revision,
        &format!(r#"{{"kind":"remove","entryId":"{entry}"}}"#),
    );
    assert_eq!(removed.status, 200);
    let removed_rev = removed.body["revision"].as_str().unwrap();
    f.service
        .replace_binding(owner_id, Permission::Control, session_acl(false))
        .unwrap();
    command(
        &owner,
        2,
        revision,
        &format!(r#"{{"kind":"remove","entryId":"{entry}"}}"#),
    )
    .problem(404, "not_found", "Not found");
    assert_eq!(request_session(&f, &owner, "GET", path, "", "").status, 200);
    request_session(
        &f,
        &owner,
        "DELETE",
        path,
        &format!("{}If-Match: {removed_rev}\r\n", key(3)),
        "",
    )
    .problem(412, "stale_revision", "Stale revision");
    let fresh_status = request_session(&f, &owner, "GET", &format!("{path}/now-playing"), "", "");
    let fresh_revision = fresh_status.body["controlRevision"].as_str().unwrap();
    let delete_headers = format!("{}If-Match: {fresh_revision}\r\n", key(3));
    let delete = || request_session(&f, &owner, "DELETE", path, &delete_headers, "");
    assert_eq!(delete().status, 204);
    assert_eq!(delete().status, 204);
    request_session(&f, &owner, "GET", path, "", "").problem(404, "not_found", "Not found");
    f.service.revoke_controller(owner_id).unwrap();
    delete().problem(401, "unauthenticated", "Unauthenticated");
}
