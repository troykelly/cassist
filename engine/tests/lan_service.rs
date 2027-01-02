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

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "lan_service/foreground.rs"]
mod foreground;
#[path = "lan_service/player_token.rs"]
mod player_token;

struct Fixture {
    service: LocalService,
    peer: Peer,
}

struct Peer {
    address: SocketAddr,
    leaf: CertificateDer<'static>,
    client: Arc<ClientConfig>,
}

impl std::ops::Deref for Fixture {
    type Target = Peer;

    fn deref(&self) -> &Peer {
        &self.peer
    }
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
    Fixture {
        service,
        peer: Peer::new(address, leaf),
    }
}

impl Peer {
    fn new(address: SocketAddr, leaf: CertificateDer<'static>) -> Self {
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
        Self {
            address,
            leaf,
            client: Arc::new(client),
        }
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

impl Peer {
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
        let response = self.exchange_raw(host, head, body, tls);
        let mut reply = Reply::parse(&response);
        reply.tls_bytes = (tls.sock.bytes_out, tls.sock.bytes_in);
        reply
    }

    fn exchange_raw(
        &self,
        host: &str,
        head: &str,
        body: &[u8],
        tls: &mut StreamOwned<ClientConnection, CountedSocket>,
    ) -> Vec<u8> {
        let head = head.replace("@host", &format!("{host}:{}", self.address.port()));
        let mut request = head.into_bytes();
        request.extend_from_slice(body);
        tls.write_all(&request).unwrap();
        tls.flush().unwrap();
        let mut response = Vec::new();
        tls.read_to_end(&mut response).unwrap();
        response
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

const UPGRADE: &str = "GET /v1/app HTTP/1.1\r\nHost: @host\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: cassist.app.v1\r\n";
type AppClient =
    tokio_tungstenite::tungstenite::WebSocket<StreamOwned<ClientConnection, CountedSocket>>;

fn app_pair(f: &Fixture) -> (Value, cassist_engine::lan::GrantId) {
    let handoff = f.service.issue_grant(Permission::Read, acl()).unwrap();
    let grant = serde_json::from_slice(&handoff.envelope).unwrap();
    let body = pairing(&grant, NONCE);
    let receipt = f.request(&pair_head(body.len()), &body);
    assert_eq!(receipt.status, 201);
    (receipt.body, handoff.id)
}

fn app_head(token: &Value) -> String {
    format!(
        "{UPGRADE}Authorization: Bearer {}\r\n\r\n",
        token.as_str().unwrap()
    )
}

fn app_connect(f: &Peer, token: &Value) -> AppClient {
    app_connect_watch(f, token, false)
}

fn app_connect_watch(f: &Peer, token: &Value, watch: bool) -> AppClient {
    app_connect_offer(f, token, watch, watch)
}

fn app_connect_offer(f: &Peer, token: &Value, offer: bool, echo: bool) -> AppClient {
    app_connect_extensions(f, token, offer, echo, false, false)
}

fn app_connect_extensions(
    f: &Peer,
    token: &Value,
    offer: bool,
    echo: bool,
    commands: bool,
    command_echo: bool,
) -> AppClient {
    app_connect_headers(
        f,
        token,
        (offer, echo),
        (commands, command_echo),
        ("", false),
    )
}

fn app_connect_headers(
    f: &Peer,
    token: &Value,
    (offer, echo): (bool, bool),
    (commands, command_echo): (bool, bool),
    (detail, detail_echo): (&str, bool),
) -> AppClient {
    app_connect_headers_with_wave(
        f,
        token,
        (offer, echo),
        (commands, command_echo),
        (detail, detail_echo),
        false,
    )
}

fn app_connect_headers_with_wave(
    f: &Peer,
    token: &Value,
    (offer, echo): (bool, bool),
    (commands, command_echo): (bool, bool),
    (detail, detail_echo): (&str, bool),
    wave: bool,
) -> AppClient {
    use tokio_tungstenite::tungstenite::{protocol::Role, WebSocket};
    let mut tls = f.peer("127.0.0.1", &leaf_pin(&f.leaf)).unwrap();
    let mut head = app_head(token).replace("@host", &f.address.to_string());
    if offer {
        head.insert_str(head.len() - 2, "Cassist-Session-Watch: 1\r\n");
    }
    if commands {
        head.insert_str(head.len() - 2, "Cassist-Session-Commands: 1\r\n");
    }
    head.insert_str(head.len() - 2, detail);
    if wave {
        head.insert_str(head.len() - 2, "Cassist-Local-Wave: 1\r\n");
    }
    tls.write_all(head.as_bytes()).unwrap();
    tls.flush().unwrap();
    let mut reply = Vec::new();
    while !reply.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        tls.read_exact(&mut byte).unwrap();
        reply.push(byte[0]);
        assert!(reply.len() < 512);
    }
    let reply = std::str::from_utf8(&reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 101 "));
    assert!(reply.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"));
    assert!(reply.contains("Sec-WebSocket-Protocol: cassist.app.v1\r\n"));
    assert_eq!(reply.contains("Cassist-Session-Watch: 1\r\n"), echo);
    assert_eq!(
        reply.contains("Cassist-Session-Commands: 1\r\n"),
        command_echo
    );
    assert_eq!(
        reply.contains("Cassist-Library-Audio-Detail: 1\r\n"),
        detail_echo
    );
    let mut wave_echo = reply.lines().filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("Cassist-Local-Wave")
            .then_some(value)
    });
    assert_eq!(wave_echo.next(), wave.then_some(" 1"));
    assert_eq!(wave_echo.next(), None);
    WebSocket::from_raw_socket(tls, Role::Client, None)
}

fn app_read(client: &mut AppClient) -> Value {
    serde_json::from_str(client.read().unwrap().to_text().unwrap()).unwrap()
}

fn app_send_frame(client: &mut AppClient, message: Value) {
    use tokio_tungstenite::tungstenite::Message;
    client
        .send(Message::Text(message.to_string().into()))
        .unwrap();
}

fn app_watch(client: &mut AppClient, id: u32, body: Value) -> Value {
    app_send_frame(
        client,
        json!({"type":"request","id":id,"op":"session.watch","timeoutMs":5000,"body":body}),
    );
    app_read(client)
}

fn watch_quiet(client: &mut AppClient) {
    use tokio_tungstenite::tungstenite::Error;
    let stream = &client.get_mut().sock.tcp;
    stream
        .set_read_timeout(Some(Duration::from_millis(70)))
        .unwrap();
    assert!(
        matches!(client.read(), Err(Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut))
    );
    client
        .get_mut()
        .sock
        .tcp
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
}

#[test]
fn app_wss_watch_coalesces_and_fences_shared_sessions() {
    let f = session_fixture();
    let owner = session_pair(&f, session_acl(true));
    let reader = session_pair(&f, session_acl(true));
    let token = &reader["accessToken"];
    let reader_id = ControllerId::parse(reader["controllerId"].as_str().unwrap()).unwrap();
    let caps = f.request(&cap_head(&owner["accessToken"]), &[]).body;
    assert!(caps["features"].get("sessionWatch").is_none());
    let create = |n| {
        let headers = format!(
            "{}Engine-Instance: {}\r\n",
            key(n),
            caps["engineInstance"].as_str().unwrap()
        );
        let result = request_session(
            &f,
            &owner,
            "POST",
            "/v1/sessions",
            &headers,
            r#"{"targetSetId":"syntheticTarget"}"#,
        );
        assert_eq!(result.status, 201);
        result
    };
    let created = create(0);
    let path = created
        .headers
        .lines()
        .find_map(|h| h.strip_prefix("Location: "))
        .unwrap();
    let id = path.rsplit('/').next().unwrap();
    f.service
        .set_session_read_share(id, reader_id, true)
        .unwrap();
    let mut client = app_connect_watch(&f, token, true);
    app_read(&mut client);
    app_send_frame(
        &mut client,
        json!({"type":"request","id":1,"op":"engine.capabilities","timeoutMs":5000,"body":{}}),
    );
    assert_eq!(
        app_read(&mut client)["body"]["features"]["sessionWatch"],
        "available"
    );
    let list = app_watch(&mut client, 2, json!({"scope":"list"}));
    assert_eq!(
        list["body"]["snapshot"],
        json!({"scope":"list","sessions":{"sessionIds":[id]}})
    );
    let detail = app_watch(&mut client, 3, json!({"scope":"detail","sessionId":id}));
    assert_eq!(detail["body"]["sequence"], 0);
    assert_eq!(
        detail["body"]["snapshot"]["session"],
        request_session(&f, &reader, "GET", path, "", "").body
    );
    assert_eq!(
        detail["body"]["snapshot"]["status"],
        request_session(&f, &reader, "GET", &format!("{path}/now-playing"), "", "").body
    );
    assert_eq!(
        app_watch(&mut client, 4, json!({"scope":"list"}))["code"],
        "rate_limited"
    );
    let ack = |client: &mut AppClient, watch: &Value, sequence| {
        app_send_frame(
            client,
            json!({"type":"watchAck","watchId":watch["body"]["watchId"],"sequence":sequence}),
        )
    };
    ack(&mut client, &list, 0);
    let edit = |n, rev: &Value| {
        let headers = format!("{}If-Match: {}\r\n", key(n), rev.as_str().unwrap());
        let result = request_session(
            &f,
            &owner,
            "POST",
            path,
            &headers,
            r#"{"kind":"enqueue","sourceId":"syntheticSource","beforeEntryId":null}"#,
        );
        assert_eq!(result.status, 200);
        result.body
    };
    let first = edit(1, &created.body["revision"]);
    let latest = edit(2, &first["revision"]);
    assert_eq!(edit(2, &first["revision"]), latest);
    let _hidden = create(3);
    watch_quiet(&mut client);
    ack(&mut client, &detail, 0);
    let event = app_read(&mut client);
    assert_eq!(event["type"], "watchEvent");
    assert_eq!(event["sequence"], 1);
    assert_eq!(event["watchId"], detail["body"]["watchId"]);
    assert_eq!(
        event["snapshot"]["session"]["queue"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        event["snapshot"]["revision"],
        event["snapshot"]["status"]["controlRevision"]
    );
    ack(&mut client, &detail, 0);
    f.service
        .set_session_read_share(id, reader_id, true)
        .unwrap();
    watch_quiet(&mut client);
    f.service
        .set_session_read_share(id, reader_id, false)
        .unwrap();
    let a = app_read(&mut client);
    let b = app_read(&mut client);
    // Independent watches do not impose a cross-watch order.
    let (end, next) = if a["type"] == "watchEnd" {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(
        end,
        json!({"type":"watchEnd","watchId":event["watchId"],"code":"not_found"})
    );
    assert_eq!(next["watchId"], list["body"]["watchId"]);
    assert_eq!(next["snapshot"]["sessions"], json!({"sessionIds":[]}));
    ack(&mut client, &detail, 999);
    watch_quiet(&mut client);
    ack(&mut client, &list, 3);
    assert_eq!(
        app_read(&mut client),
        json!({"type":"watchEnd","watchId":next["watchId"],"code":"resync_required"})
    );
    assert_eq!(
        app_watch(&mut client, 5, json!({"scope":"detail","sessionId":id}))["code"],
        "not_found"
    );
    assert!(f.service.revoke_controller(reader_id).unwrap());
    assert!(client.read().is_err());
}

#[test]
fn app_wss_watch_negotiation_and_ack_expiry() {
    let plain = setup("127.0.0.1", "127.0.0.1:0");
    let (plain_user, _) = app_pair(&plain);
    let header = |token: &Value| {
        let mut head = app_head(token);
        head.insert_str(head.len() - 2, "Cassist-Session-Watch: 1\r\n");
        head
    };
    let mut unsupported = app_connect_offer(&plain, &plain_user["accessToken"], true, false);
    app_read(&mut unsupported);
    assert_eq!(
        app_watch(&mut unsupported, 1, json!({"scope":"list"}))["code"],
        "capability_unsupported"
    );

    let f = session_fixture();
    let auth = session_pair(&f, session_acl(true));
    let token = &auth["accessToken"];
    let mut legacy = app_connect(&f, token);
    app_read(&mut legacy);
    assert_eq!(
        app_watch(&mut legacy, 1, json!({"scope":"list"}))["code"],
        "capability_unsupported"
    );
    legacy.close(None).unwrap();
    drop(legacy);
    let auth = session_pair(&f, session_acl(true));
    let token = &auth["accessToken"];
    let mut duplicate = header(token);
    duplicate.insert_str(duplicate.len() - 2, "cassist-session-watch: 1\r\n");
    assert_eq!(f.request(&duplicate, &[]).status, 400);
    let mut client = app_connect_watch(&f, token, true);
    app_read(&mut client);
    assert_eq!(
        app_watch(&mut client, 1, json!({"scope":"list","sessionId":"extra"}))["code"],
        "invalid_request"
    );
    let list = app_watch(&mut client, 2, json!({"scope":"list"}));
    let watch_id = &list["body"]["watchId"];
    assert_eq!(list["body"]["sequence"], 0);
    let started = Instant::now();
    client
        .get_mut()
        .sock
        .tcp
        .set_read_timeout(Some(Duration::from_secs(14)))
        .unwrap();
    assert_eq!(
        app_read(&mut client),
        json!({"type":"watchEnd","watchId":watch_id,"code":"resync_required"})
    );
    assert!(started.elapsed() >= Duration::from_secs(9));
    let fresh = app_watch(&mut client, 3, json!({"scope":"list"}));
    assert_eq!(fresh["body"]["sequence"], 0);
    assert_ne!(fresh["body"]["watchId"], *watch_id);
    app_send_frame(
        &mut client,
        json!({"type":"watchClose","watchId":fresh["body"]["watchId"]}),
    );
    app_send_frame(
        &mut client,
        json!({"type":"watchClose","watchId":fresh["body"]["watchId"]}),
    );
    assert_eq!(
        app_watch(&mut client, 4, json!({"scope":"list"}))["body"]["sequence"],
        0
    );
}

#[test]
fn app_wss_same_record_cancel_suppresses_pending_result() {
    use tokio_tungstenite::tungstenite::Message;
    fn masked_text(buf: &mut Vec<u8>, text: &[u8]) {
        assert!(text.len() <= 125);
        let mask = [1, 2, 3, 4];
        buf.extend([0x81, 0x80 | text.len() as u8]);
        buf.extend(mask);
        buf.extend(text.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    }
    let f = setup("127.0.0.1", "127.0.0.1:0");
    let (receipt, _) = app_pair(&f);
    let mut client = app_connect(&f, &receipt["accessToken"]);
    app_read(&mut client);
    let mut record = Vec::new();
    masked_text(
        &mut record,
        br#"{"type":"request","id":1,"op":"engine.capabilities","timeoutMs":5000,"body":{}}"#,
    );
    masked_text(&mut record, br#"{"type":"cancel","id":1}"#);
    client.get_mut().write_all(&record).unwrap();
    client.get_mut().flush().unwrap();
    assert_eq!(
        app_read(&mut client),
        json!({"type":"error","id":1,"code":"cancelled"})
    );
    client
        .send(Message::Text(
            r#"{"type":"request","id":2,"op":"engine.capabilities","timeoutMs":5000,"body":{}}"#
                .into(),
        ))
        .unwrap();
    let result = app_read(&mut client);
    assert_eq!(result["type"], "result");
    assert_eq!(result["id"], 2);
}

#[test]
fn app_wss_deadline_starts_before_message_reassembly() {
    use tokio_tungstenite::tungstenite::{
        protocol::frame::{
            coding::{Data, OpCode},
            Frame,
        },
        Message,
    };
    let f = setup("127.0.0.1", "127.0.0.1:0");
    let (receipt, _) = app_pair(&f);
    let mut client = app_connect(&f, &receipt["accessToken"]);
    app_read(&mut client);
    client
        .send(Message::Frame(Frame::message(
            br#"{"type":"request","id":1,"#.to_vec(),
            OpCode::Data(Data::Text),
            false,
        )))
        .unwrap();
    client.send(Message::Ping(vec![9].into())).unwrap();
    assert!(matches!(client.read().unwrap(), Message::Pong(_)));
    thread::sleep(Duration::from_millis(20));
    client
        .send(Message::Frame(Frame::message(
            br#""op":"engine.capabilities","timeoutMs":5,"body":{}}"#.to_vec(),
            OpCode::Data(Data::Continue),
            true,
        )))
        .unwrap();
    assert_eq!(
        app_read(&mut client),
        json!({"type":"error","id":1,"code":"deadline_exceeded"})
    );
}

#[test]
#[ignore = "informational constrained loopback probe"]
fn measure_app_wss() {
    use tokio_tungstenite::tungstenite::Message;
    let f = setup("127.0.0.1", "127.0.0.1:0");
    let (receipt, _) = app_pair(&f);
    let mut client = app_connect(&f, &receipt["accessToken"]);
    app_read(&mut client);
    let socket = &client.get_ref().sock;
    let (start_in, start_out) = (socket.bytes_in, socket.bytes_out);
    let start = Instant::now();
    let mut payload_sent = 0;
    let mut payload_received = 0;
    for id in 1..=24 {
        let text = format!(
            r#"{{"type":"request","id":{id},"op":"engine.capabilities","timeoutMs":5000,"body":{{}}}}"#
        );
        payload_sent += text.len();
        client.send(Message::Text(text.into())).unwrap();
        let result = client.read().unwrap();
        let text = result.to_text().unwrap();
        payload_received += text.len();
        let message: Value = serde_json::from_str(text).unwrap();
        assert_eq!(message["id"], id);
        assert_eq!(message["type"], "result");
    }
    let socket = &client.get_ref().sock;
    println!(
        "24 capability reads: {:?}, {} bytes TLS download / {} upload ({} / {} JSON bytes)",
        start.elapsed(),
        socket.bytes_in - start_in,
        socket.bytes_out - start_out,
        payload_received,
        payload_sent
    );
}

#[test]
fn app_wss_real_read_and_authority_invalidation() {
    use tokio_tungstenite::tungstenite::Message;
    let f = setup("127.0.0.1", "127.0.0.1:0");
    let (receipt, grant) = app_pair(&f);
    let token = &receipt["accessToken"];
    let caps = f.request(&cap_head(token), &[]).body;
    let mut client = app_connect(&f, token);
    let hello = app_read(&mut client);
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["version"], 1);
    assert_eq!(hello["binding"], "direct_tls");
    assert_eq!(hello["maxInFlight"], 1);
    assert_eq!(hello["engineInstance"], caps["engineInstance"]);
    assert_eq!(
        URL_SAFE_NO_PAD
            .decode(hello["connectionId"].as_str().unwrap())
            .unwrap()
            .len(),
        16
    );
    assert_eq!(f.request(&app_head(token), &[]).status, 429);
    client
        .send(Message::Text(
            r#"{"id":1,"type":"request","op":"engine.capabilities","timeoutMs":5000,"body":{}}"#
                .into(),
        ))
        .unwrap();
    assert_eq!(
        app_read(&mut client),
        json!({"type":"result","id":1,"body":caps})
    );
    let id = ControllerId::parse(receipt["controllerId"].as_str().unwrap()).unwrap();
    f.service
        .replace_binding(id, Permission::Control, acl())
        .unwrap();
    let started = Instant::now();
    assert!(client.read().is_err());
    assert!(started.elapsed() < Duration::from_secs(2));
    let mut fresh = app_connect(&f, token);
    let next = app_read(&mut fresh);
    assert_ne!(next["connectionId"], hello["connectionId"]);
    assert!(f.service.revoke_grant(grant).unwrap());
    assert!(fresh.read().is_err());
    assert_eq!(f.request(&app_head(token), &[]).status, 401);
}

#[test]
fn app_wss_rejects_wrong_upgrade_and_wire_data() {
    use tokio_tungstenite::tungstenite::{
        protocol::frame::{
            coding::{CloseCode, Data, OpCode},
            Frame,
        },
        Message,
    };
    let f = setup("127.0.0.1", "127.0.0.1:0");
    let (receipt, _) = app_pair(&f);
    let token = &receipt["accessToken"];
    let head = app_head(token);
    for header in [
        "Origin: https://127.0.0.1",
        "Sec-WebSocket-Extensions: permessage-deflate",
        "Cookie: ignored=1",
        "Content-Length: 0",
        "Sec-WebSocket-Protocol: cassist.app.v1",
    ] {
        assert_eq!(
            f.request(
                &head.replace("\r\n\r\n", &format!("\r\n{header}\r\n\r\n")),
                &[]
            )
            .status,
            400
        );
    }
    assert_eq!(
        f.request(&head.replace("cassist.app.v1", "cassist.app.v0"), &[])
            .status,
        400
    );
    assert_eq!(f.request(&app_head(&json!(NONCE)), &[]).status, 401);
    assert!(f.peer("127.0.0.1", DIFFERENT_NONCE).is_err());
    let mut ws = app_connect(&f, token);
    app_read(&mut ws);
    // Fragmented request with an interleaved ping and an unknown cancel ID.
    ws.send(Message::Frame(Frame::message(
        b"{\"type\":\"request\",\"id\":1,".to_vec(),
        OpCode::Data(Data::Text),
        false,
    )))
    .unwrap();
    ws.send(Message::Ping(b"x".to_vec().into())).unwrap();
    assert!(matches!(ws.read().unwrap(), Message::Pong(_)));
    ws.send(Message::Frame(Frame::message(
        b"\"op\":\"library.detail\",\"timeoutMs\":5000,\"body\":{}}".to_vec(),
        OpCode::Data(Data::Continue),
        true,
    )))
    .unwrap();
    assert_eq!(
        app_read(&mut ws),
        json!({"type":"error","id":1,"code":"capability_unsupported"})
    );
    ws.send(Message::Text(r#"{"type":"cancel","id":999}"#.into()))
        .unwrap();
    ws.send(Message::Text(r#"{"type":"request","id":2,"op":"engine.capabilities","timeoutMs":5000,"body":{},"unexpected":1}"#.into())).unwrap();
    assert_eq!(
        app_read(&mut ws),
        json!({"type":"error","id":2,"code":"invalid_request"})
    );
    ws.send(Message::Text(
        r#"{"type":"request","id":2,"op":"engine.capabilities","timeoutMs":5000,"body":{}}"#.into(),
    ))
    .unwrap();
    assert!(
        matches!(ws.read().unwrap(),Message::Close(Some(reason)) if reason.code==CloseCode::Protocol)
    );
}

#[test]
fn app_upgrade_denial_matches_shared_client_fixture() {
    // The Home Assistant client tests consume this file. Changing these bytes
    // changes when that client treats its stored credential as rejected, or
    // the engine as temporarily unavailable.
    let shared: Value = serde_json::from_str(include_str!(
        "../../custom_components/cassist/tests/upgrade_denial.json"
    ))
    .unwrap();
    let f = setup("127.0.0.1", "127.0.0.1:0");
    let refused = |key: &str, case: &str, head: &str| {
        let mut tls = f.peer("127.0.0.1", &leaf_pin(&f.leaf)).unwrap();
        let response = f.exchange_raw("127.0.0.1", head, &[], &mut tls);
        assert_eq!(
            std::str::from_utf8(&response).unwrap(),
            shared[key].as_str().unwrap(),
            "{case} bearer"
        );
    };
    let denied = |case: &str, head: &str| refused("response", case, head);
    let (receipt, grant) = app_pair(&f);
    let token = &receipt["accessToken"];
    let live = app_head(token);
    // Positive control: this exact token upgrades when sent correctly, so only
    // the header form can explain the next two denials. Keep the socket open:
    // a wrongly accepted bearer then gets a prompt 429, not a second upgrade.
    let mut active = app_connect(&f, token);
    assert_eq!(app_read(&mut active)["type"], "hello");
    refused("rate_limited", "already connected live", &live);
    denied("wrong-scheme live", &live.replace("Bearer ", "Basic "));
    let authorization = format!("Authorization: Bearer {}\r\n", token.as_str().unwrap());
    denied(
        "duplicated live",
        &live.replace(&authorization, &authorization.repeat(2)),
    );
    denied("missing", &format!("{UPGRADE}\r\n"));
    denied("unknown", &app_head(&json!(NONCE)));
    assert!(f.service.revoke_grant(grant).unwrap());
    denied("revoked", &live);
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
    let (fresh, _) = app_pair(&fixture);
    let mut active = app_connect(&fixture, &fresh["accessToken"]);
    let hello = app_read(&mut active);
    assert_eq!(hello["type"], "hello");
    assert!(fresh["engineInstance"].is_string());
    assert_eq!(hello["engineInstance"], fresh["engineInstance"]);

    // Test the already accepted stream, not a fresh connection to a port
    // another fixture may bind after shutdown. The existing unit test
    // stopped_run_closes_its_queued_listener_connection covers destruction
    // of the listening socket itself while its runtime is still alive.
    fixture.service.shutdown().unwrap();
    let result = active.get_mut().read(&mut [0u8; 1]);
    assert!(
        matches!(result, Ok(0))
            || matches!(result, Err(ref err) if matches!(err.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset)),
        "accepted TLS stream did not terminate: {result:?}"
    );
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
    // Connect while this specific listener still owns the port. Leave the
    // connection in its accept queue and do not duplicate the listener.
    let deadline = Duration::from_secs(3);
    let mut queued = TcpStream::connect_timeout(&address, deadline).unwrap();
    queued.set_read_timeout(Some(deadline)).unwrap();
    let (_, key) = keypair("another.invalid");
    let Err(error) = LocalService::start(
        socket,
        &format!("https://engine.invalid:{}", address.port()),
        fixture.leaf.clone(),
        key,
    ) else {
        panic!("listener started with a mismatched TLS key");
    };
    // Another test or process may now reuse the ephemeral port; connecting to
    // that address would not establish whether this listener was retained.
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(error.to_string(), "local certificate and key do not match");
    match queued.read(&mut [0]) {
        Ok(0) => (),
        Err(error) if error.kind() == io::ErrorKind::ConnectionReset => (),
        outcome => panic!("failed listener did not release its queued connection: {outcome:?}"),
    }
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

    // Complete TLS on a fresh connection to witness an accepted task, not
    // just a TCP connection sitting in the kernel's accept queue.
    let cancellation_started = Instant::now();
    let mut accepted = fixture.peer("127.0.0.1", &pin).unwrap();
    let read_deadline = Duration::from_secs(2);
    accepted
        .sock
        .tcp
        .set_read_timeout(Some(read_deadline))
        .unwrap();
    let mut clients = Vec::new();
    for _ in 0..7 {
        let client = TcpStream::connect_timeout(&fixture.address, read_deadline).unwrap();
        client.set_read_timeout(Some(read_deadline)).unwrap();
        clients.push(client);
    }
    let start = Instant::now();
    fixture.service.shutdown().unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    // Observe this service's own connections before their five-second
    // admission deadlines, rather than probing a port that may be reused.
    assert!(cancellation_started.elapsed() < Duration::from_secs(5));
    match accepted.read(&mut [0]) {
        Ok(0) => (),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::UnexpectedEof
            ) => {}
        outcome => panic!("shutdown did not close the accepted TLS connection: {outcome:?}"),
    }
    for mut client in clients {
        match client.read(&mut [0]) {
            Ok(0) => (),
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => (),
            outcome => panic!("shutdown did not close its TCP connection: {outcome:?}"),
        }
    }
    assert!(cancellation_started.elapsed() < Duration::from_secs(5));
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
    assert!(TcpStream::connect(fixture.peer.address).is_err());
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
    stalled: Arc<AtomicUsize>,
    abandoned: Arc<AtomicUsize>,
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
    let (upstream, catalog, _, _) = provider_fixture_parts();
    (upstream, catalog)
}

fn provider_fixture_parts() -> (Upstream, LibraryCatalog, String, CertificateDer<'static>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!(
        "https://fixture.invalid:{}",
        listener.local_addr().unwrap().port()
    );
    let (leaf, key) = keypair("fixture.invalid");
    let trust_der = leaf.clone();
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
                roots: ["abs-root", "abs-podcasts", "abs-sibling"]
                    .into_iter()
                    .map(|id| abs::Id::new(id).unwrap())
                    .collect(),
            },
        )
        .unwrap(),
        LibraryAccount::new(
            "privateEmby",
            "Music",
            LibraryAdapter::Emby {
                client: Arc::new(emby),
                roots: vec![
                    emby::Id::new("emby-root").unwrap(),
                    emby::Id::new("1").unwrap(),
                ],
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
    let stalled = Arc::new(AtomicUsize::new(0));
    let stalled_worker = stalled.clone();
    let abandoned = Arc::new(AtomicUsize::new(0));
    let abandoned_worker = abandoned.clone();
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
                        tokio::time::timeout(Duration::from_secs(3), answer_provider(tls.clone(), socket, mode, &stalled_worker, &abandoned_worker)).await.unwrap();
                    }
                }
            }
        });
    });
    (
        Upstream {
            mode,
            calls,
            stalled,
            abandoned,
            stop: Some(stop),
            worker: Some(worker),
        },
        catalog,
        origin,
        trust_der,
    )
}

const ABS_ITEM_EXCESS: usize = 45;
const ABS_ITEM_FOREIGN_LIBRARY: usize = 46;
const ABS_ITEM_DUPLICATE: usize = 47;
const ABS_ITEM_WRONG_MEDIA: usize = 48;
const ABS_ROOT_EXACT_CAP: usize = 49;
const ABS_ROOT_INVALID_EXTRA: usize = 50;
const ABS_INVALID_ITEM_MODES: [usize; 4] = [
    ABS_ITEM_EXCESS,
    ABS_ITEM_FOREIGN_LIBRARY,
    ABS_ITEM_DUPLICATE,
    ABS_ITEM_WRONG_MEDIA,
];

async fn answer_provider(
    tls: tokio_rustls::TlsAcceptor,
    socket: tokio::net::TcpStream,
    mode: usize,
    stalled: &AtomicUsize,
    abandoned: &AtomicUsize,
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
        path.starts_with("/abs/") || path.starts_with("/api/"),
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
    if mode == 3 {
        // Wait for the engine to abandon the in-progress upstream transport.
        stalled.fetch_add(1, Ordering::SeqCst);
        let mut byte = [0];
        assert!(!matches!(socket.read(&mut byte).await, Ok(1)));
        abandoned.fetch_add(1, Ordering::SeqCst);
        return;
    }
    let body = match url.path() {
        "/abs/api/libraries" | "/api/libraries" => {
            assert!(url.query().is_none());
            if matches!(mode, ABS_ROOT_EXACT_CAP | ABS_ROOT_INVALID_EXTRA) {
                let mut rows: Vec<_> = (0..254)
                    .map(|i| json!({"id":format!("private-root-{i}"),"name":"Private fixture","mediaType":"book"}))
                    .collect();
                // Keep one eligible row at the cap, after all the unallowlisted rows.
                rows.insert(
                    0,
                    json!({"id":"abs-sibling","name":"First by provider","mediaType":"podcast"}),
                );
                rows.push(json!({"id":"abs-root","name":"Last by provider","mediaType":"book"}));
                if mode == ABS_ROOT_INVALID_EXTRA {
                    rows.push(json!({"id":false,"name":"x".repeat(8192),"mediaType":"book"}));
                }
                json!({"libraries":rows})
            } else if mode >= 30 && !ABS_INVALID_ITEM_MODES.contains(&mode) {
                json!({"libraries":[{"id":"abs-podcasts","name":"Synthetic podcasts","mediaType":if mode==37 {"book"} else {"podcast"}},{"id":"abs-sibling","name":"Sibling podcasts","mediaType":"podcast"}]})
            } else {
                json!({"libraries":[{"id":"abs-root","name":"Fiction","mediaType":"book"},{"id":"abs-hidden","name":"Hidden","mediaType":"book"}]})
            }
        }
        "/abs/api/libraries/abs-podcasts/items" => {
            assert_eq!(url.query(), Some("limit=100&page=0&minified=1"));
            if mode == 40 {
                json!({"results":[{"id":"podcast-private","libraryId":"abs-podcasts","mediaType":"podcast","isMissing":false,"isInvalid":false,"media":{"metadata":{"title":"Title abs-podcasts"}}},{"id":"ordinary-podcast","libraryId":"abs-podcasts","mediaType":"podcast","media":{"metadata":{"title":"Ordinary podcast"}}}],"total":2,"limit":100,"page":0})
            } else {
                json!({"results":[{"id":"podcast-private","libraryId":"abs-podcasts","mediaType":"podcast","isMissing":false,"isInvalid":false,"media":{"metadata":{"title":"Synthetic podcast"}}},{"id":"missing-podcast","libraryId":"abs-podcasts","mediaType":"podcast","isMissing":true,"media":{"metadata":{"title":"Missing podcast"}}},{"id":"unknown-podcast","libraryId":"abs-podcasts","mediaType":"podcast","media":{"metadata":{"title":"Unknown podcast"}}}],"total":3,"limit":100,"page":0})
            }
        }
        "/abs/api/items/podcast-private" => {
            assert_eq!(url.query(), Some("expanded=1"));
            if mode == 36 {
                stalled.fetch_add(1, Ordering::SeqCst);
                let mut byte = [0];
                assert!(!matches!(socket.read(&mut byte).await, Ok(1)));
                abandoned.fetch_add(1, Ordering::SeqCst);
                return;
            }
            let count = if mode == 35 { 101 } else { 33 };
            let rows: Vec<_> = (0..count).map(|i| json!({"id":format!("episode-{}", if mode == 34 {0} else {i}),"title":if mode == 32 && i == 0 {"Changed episode"} else if i == 1 {"podcast-private abs-podcasts"} else {"Synthetic episode"},"audioTrack":{"path":"/private/synthetic-episode.mp3"},"enclosure":{"url":"https://fixture.invalid/not-used"}})).collect();
            let mut podcast = json!({"id":if mode == 38 {"other-podcast"} else {"podcast-private"},"libraryId":if mode == 31 {"abs-sibling"} else {"abs-podcasts"},"mediaType":"podcast","isInvalid":mode==33,"media":{"episodes":rows},"userMediaProgress":{"unexpected":"ignored"}});
            if mode != 39 {
                podcast["isMissing"] = json!(false);
            }
            podcast
        }
        "/abs/api/libraries/abs-root/items" | "/api/libraries/abs-root/items" => {
            assert_eq!(url.query(), Some("limit=100&page=0&minified=1"));
            if mode == 29 {
                json!({"results":[{"id":"abs-item-private","libraryId":"abs-root","mediaType":"book","media":{"metadata":{"title":"Title abs-root"}}},{"id":"abs-item-public","libraryId":"abs-root","mediaType":"book","media":{"metadata":{"title":"Ordinary audiobook"}}}],"total":2,"limit":100,"page":0})
            } else if ABS_INVALID_ITEM_MODES.contains(&mode) {
                let count = if mode == ABS_ITEM_EXCESS { 101 } else { 2 };
                let mut rows: Vec<_> = (0..count).map(|i| json!({"id":format!("abs-item-{}",if mode==ABS_ITEM_DUPLICATE {0} else {i}),"libraryId":if mode==ABS_ITEM_FOREIGN_LIBRARY && i==1 {"abs-hidden"} else {"abs-root"},"mediaType":if mode==ABS_ITEM_WRONG_MEDIA && i==1 {"podcast"} else {"book"},"media":{"metadata":{"title":"Story"}}})).collect();
                if mode == ABS_ITEM_EXCESS {
                    rows[100] = json!({"id":false,"media":{"metadata":{"title":"x".repeat(8192)}}});
                }
                json!({"results":rows,"total":count,"limit":100,"page":0})
            } else {
                let total = if mode == 2 { 101 } else { 33 };
                let rows:Vec<_> = (0..total.min(100)).map(|i| json!({"id":format!("abs-item-{i}"),"libraryId":"abs-root","mediaType":"book","media":{"metadata":{"title":if mode==1 && i==0 {"Updated"} else {"Story"}}}})).collect();
                json!({"results": rows,"total":total,"limit":100,"page":0})
            }
        }
        "/emby/emby/System/Info/Public" | "/emby/System/Info/Public" => json!({"Id":"server-1"}),
        "/emby/emby/Users/user-1/Views" | "/emby/Users/user-1/Views" => {
            let kind = match mode {
                4 => "FutureProviderKind",
                5 => "BoxSet",
                _ => "CollectionFolder",
            };
            if mode == 16 {
                json!({"Items":[],"TotalRecordCount":0})
            } else if mode == 42 {
                json!({"Items":[{"Id":"1","Name":"Music library","Type":kind,"IsFolder":true}],"TotalRecordCount":1})
            } else {
                json!({"Items":[{"Id":"emby-root","Name":"Music library","Type":kind,"IsFolder":true}],"TotalRecordCount":1})
            }
        }
        "/emby/emby/Users/user-1/Items" | "/emby/Users/user-1/Items" => {
            for (key, value) in [
                ("StartIndex", "0"),
                ("Limit", "100"),
                ("Recursive", "false"),
            ] {
                assert!(url.query_pairs().any(|(k, v)| k == key && v == value));
            }
            let parent = url.query_pairs().find(|(k, _)| k == "ParentId").unwrap().1;
            if parent == "emby-folder" {
                assert!(url
                    .query_pairs()
                    .any(|(k, v)| k == "IncludeItemTypes" && v == "MusicAlbum"));
                if matches!(mode, 43 | 44) {
                    let mut items: Vec<_> = (0..101).map(|i| json!({"Id":format!("extra-album-{i}"),"Type":"MusicAlbum","ParentId":"emby-folder"})).collect();
                    if mode == 44 {
                        items[100] = json!({"Id":false});
                    }
                    json!({"Items":items,"TotalRecordCount":101})
                } else {
                    json!({"Items":[{"Id":"emby-album","Type":"MusicAlbum","Name":"Synthetic album","ParentId":"emby-folder"}],"TotalRecordCount":1})
                }
            } else if parent == "emby-album" {
                assert!(url
                    .query_pairs()
                    .any(|(k, v)| k == "IncludeItemTypes" && v == "Audio"));
                let total = match mode {
                    43 | 44 => 101,
                    25 => 100,
                    _ => 33,
                };
                let mut items: Vec<_> = (0..total).map(|i| {
                    let mut row = json!({"Id":format!("emby-track-{i}"),"Type":"Audio","MediaType":"Audio","Name":if mode == 17 {"Changed track"} else {"Synthetic track"},"ParentId":if mode==15 {"wrong-parent"} else {"emby-album"}});
                    // The physically valid page deliberately contains absent,
                    // different and matching logical album IDs. A foreign
                    // physical parent still fails with a matching AlbumId.
                    if mode == 15 || i % 3 == 2 {
                        row["AlbumId"] = json!("emby-album");
                    } else if i % 3 == 1 {
                        row["AlbumId"] = json!("different-logical-album");
                    }
                    row
                }).collect();
                if mode == 44 {
                    items[100] = json!({"Id":false});
                }
                json!({"Items":items,"TotalRecordCount":total})
            } else if mode == 42 {
                assert_eq!(parent, "1");
                json!({"Items":[
                    {"Id":"song-a","Name":"Music 1984","Type":"Audio","ParentId":"1"},
                    {"Id":"song-b","Name":"Music 2004","Type":"Audio","ParentId":"1"}
                ],"TotalRecordCount":2})
            } else if mode == 41 {
                assert_eq!(parent, "emby-root");
                json!({"Items":[
                    {"Id":"emby-child","Name":"Song emby-root mix","Type":"Audio","ParentId":"emby-root"},
                    {"Id":"emby-folder","Name":"emby-root","Type":"Folder","IsFolder":true,"ParentId":"emby-root"},
                    {"Id":"emby-artist","Name":"Music 1984","Type":"MusicArtist","ParentId":"emby-root"}
                ],"TotalRecordCount":3})
            } else if matches!(mode, 9 | 10) {
                assert_eq!(parent, "emby-root");
                let items: Vec<_> = (0..100).map(|i| json!({"Id":format!("emby-test-{mode}-{i}"),"Name":"Song","Type":"Audio","ParentId":"emby-root"})).collect();
                json!({"Items":items,"TotalRecordCount":100})
            } else {
                assert_eq!(parent, "emby-root");
                json!({"Items":[{"Id":"emby-child","Name":"Song","Type":"Audio","ParentId":"emby-root","RunTimeTicks":33330000},{"Id":"emby-folder","Type":"Folder","IsFolder":true,"Name":"https://discard.invalid","ParentId":"emby-root"}],"TotalRecordCount":2})
            }
        }
        "/emby/Users/user-1/Items/emby-folder" | "/emby/Users/user-1/Items/emby-album" => {
            for (key, value) in [
                ("Fields", "ParentId"),
                ("EnableImages", "false"),
                ("EnableUserData", "false"),
            ] {
                assert!(url.query_pairs().any(|(k, v)| k == key && v == value));
            }
            let folder = url.path().ends_with("emby-folder");
            if mode == 18 && !folder {
                stalled.fetch_add(1, Ordering::SeqCst);
                let mut byte = [0];
                assert!(!matches!(socket.read(&mut byte).await, Ok(1)));
                abandoned.fetch_add(1, Ordering::SeqCst);
                return;
            }
            json!({"Id":if folder {"emby-folder"} else {"emby-album"},"Type":if folder {"Folder"} else {"MusicAlbum"},"IsFolder":true,"ParentId":if mode == 14 {"wrong-parent"} else if folder {"emby-root"} else {"emby-folder"},"ServerId":"server-1"})
        }
        "/emby/emby/Users/user-1/Items/emby-child" | "/emby/Users/user-1/Items/emby-child" => {
            if mode == 8 {
                stalled.fetch_add(1, Ordering::SeqCst);
                let mut byte = [0];
                assert!(!matches!(socket.read(&mut byte).await, Ok(1)));
                abandoned.fetch_add(1, Ordering::SeqCst);
                return;
            }
            json!({"Id":if mode==7 {"other-item"} else {"emby-child"},"ServerId":if mode==11 {"other-server"} else {"server-1"},"Name":"Song","Type":"Audio","MediaType":"Audio","ParentId":if mode==6 {"other-root"} else {"emby-root"},"RunTimeTicks":33330000,"Overview":if mode==12 {"https://hidden.invalid"} else {"Synthetic song detail"},"Path":"/private/synthetic-only.mp3"})
        }
        path if path.starts_with("/emby/Users/user-1/Items/emby-track-") => {
            for (key, value) in [
                ("Fields", "ParentId,Overview"),
                ("EnableImages", "false"),
                ("EnableUserData", "false"),
            ] {
                assert!(url.query_pairs().any(|(k, v)| k == key && v == value));
            }
            if mode == 23 {
                stalled.fetch_add(1, Ordering::SeqCst);
                let mut byte = [0];
                assert!(!matches!(socket.read(&mut byte).await, Ok(1)));
                abandoned.fetch_add(1, Ordering::SeqCst);
                return;
            }
            let id = path.rsplit('/').next().unwrap();
            json!({"Id":if mode==21 {"wrong-track"} else {id},"ServerId":if mode==22 {"other-server"} else {"server-1"},"Name":if mode==24 {"emby-folder internal"} else {"Synthetic track"},"Type":"Audio","MediaType":"Audio","ParentId":if mode==20 {"other-album"} else {"emby-album"},"AlbumId":"emby-album","Overview":if mode==24 {"emby-album internal"} else {"Synthetic track detail"},"Path":"/private/synthetic-only.mp3"})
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
    assert_eq!(roots.body["items"][0]["children"], "available");
    let id = roots.body["items"][0]["id"].as_str().unwrap();
    let path = format!("/v1/library/items/{id}/children");
    let page = browse(&fixture, &pair, &path);
    assert_eq!(page.status, 200);
    assert_eq!(page.body["items"].as_array().unwrap().len(), 32);
    assert!(page.body["items"][0]["artworkId"].is_null());
    let cursor = page.body["nextCursor"].as_str().unwrap();
    let calls = || upstream.calls.load(Ordering::SeqCst);
    assert_eq!(calls(), 3);
    assert_eq!(
        browse(&fixture, &denied, &format!("{path}?after=x")).status,
        404
    );
    assert_eq!(
        browse(&fixture, &pair, &format!("{roots_path}?after=x")).status,
        410
    );
    let mut raw = URL_SAFE_NO_PAD.decode(cursor).unwrap();
    for start in [0u16, 31, 33, 128, u16::MAX] {
        raw[8..10].copy_from_slice(&start.to_be_bytes());
        let invalid = format!("{path}?after={}", URL_SAFE_NO_PAD.encode(&raw));
        assert_eq!(browse(&fixture, &pair, &invalid).status, 410);
    }
    raw[8..10].copy_from_slice(&64u16.to_be_bytes());
    let invalid = format!("{roots_path}?after={}", URL_SAFE_NO_PAD.encode(&raw));
    assert_eq!(browse(&fixture, &pair, &invalid).status, 410);
    raw[8..10].copy_from_slice(&32u16.to_be_bytes());
    raw[..8].copy_from_slice(&u64::MAX.to_be_bytes());
    let future = format!("{path}?after={}", URL_SAFE_NO_PAD.encode(&raw));
    assert_eq!(browse(&fixture, &pair, &future).status, 410);
    assert_eq!(calls(), 3);
    let next = format!("{path}?after={cursor}");
    let second = browse(&fixture, &pair, &next);
    assert_eq!(calls(), 5);
    assert_eq!(second.status, 200);
    assert_eq!(second.body["items"].as_array().unwrap().len(), 1);
    assert!(second.body["nextCursor"].is_null());
    upstream.mode.store(1, Ordering::SeqCst);
    assert_eq!(browse(&fixture, &pair, &next).status, 410);
    assert_eq!(calls(), 7);
    upstream.mode.store(2, Ordering::SeqCst);
    assert_eq!(browse(&fixture, &pair, &path).status, 503);
    let emby_provider = providers.body["providers"][1]["id"].as_str().unwrap();
    let roots = browse(
        &fixture,
        &pair,
        &format!("/v1/providers/{emby_provider}/libraries"),
    );
    assert_eq!(roots.status, 200);
    assert_eq!(roots.body["items"][0]["children"], "available");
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
    for (mode, expected) in [(4, "unavailable"), (5, "unsupported")] {
        upstream.mode.store(mode, Ordering::SeqCst);
        let roots = browse(
            &fixture,
            &pair,
            &format!("/v1/providers/{emby_provider}/libraries"),
        );
        assert_eq!(roots.status, 200);
        assert_eq!(roots.body["items"][0]["children"], expected);
    }
}

#[test]
fn app_wss_library_reads_are_scoped_without_provider_fallback() {
    use tokio_tungstenite::tungstenite::Message;
    let (upstream, catalog) = provider_fixture();
    let fixture = setup_with_catalogs("127.0.0.1", "127.0.0.1:0", None, Some(catalog));
    let pair = session_pair(&fixture, library_acl());
    let token = &pair["accessToken"];
    let caps = fixture.request(&cap_head(token), &[]).body;
    let mut client = app_connect(&fixture, token);
    app_read(&mut client);
    client
        .send(Message::Text(
            r#"{"type":"request","id":1,"op":"engine.capabilities","timeoutMs":5000,"body":{}}"#
                .into(),
        ))
        .unwrap();
    assert_eq!(
        app_read(&mut client),
        json!({"type":"result","id":1,"body":caps})
    );
    client
        .send(Message::Text(
            r#"{"type":"request","id":2,"op":"library.providers","timeoutMs":5000,"body":{}}"#
                .into(),
        ))
        .unwrap();
    let providers = app_read(&mut client);
    assert_eq!(providers["type"], "result");
    assert_eq!(providers["body"]["providers"].as_array().unwrap().len(), 2);
    for provider in providers["body"]["providers"].as_array().unwrap() {
        assert_eq!(
            provider["features"],
            json!({"browse":"available","search":"unsupported","continueListening":"unsupported","artwork":"unsupported","resolve":"unsupported"})
        );
    }
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 0);
    let provider = &providers["body"]["providers"][0]["id"];
    let https = browse(&fixture, &pair, "/v1/providers");
    assert_ne!(provider, &https.body["providers"][0]["id"]);
    assert_eq!(
        browse(
            &fixture,
            &pair,
            &format!("/v1/providers/{}/libraries", provider.as_str().unwrap())
        )
        .status,
        404
    );
    assert_eq!(
        app_call(
            &mut client,
            3,
            "library.roots",
            json!({"providerId":https.body["providers"][0]["id"]}),
            5000
        )["code"],
        "not_found"
    );
    assert_eq!(
        app_call(
            &mut client,
            4,
            "library.roots",
            json!({"providerId":provider,"after":null}),
            5000
        )["code"],
        "invalid_request"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 0);
    let roots = app_call(
        &mut client,
        5,
        "library.roots",
        json!({"providerId":provider}),
        5000,
    );
    assert_eq!(roots["type"], "result");
    assert_eq!(roots["body"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(roots["body"]["items"][0]["children"], "available");
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 1);
    let root = &roots["body"]["items"][0]["id"];
    let page = app_call(
        &mut client,
        6,
        "library.children",
        json!({"itemId":root}),
        5000,
    );
    assert_eq!(page["body"]["items"].as_array().unwrap().len(), 32);
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 3);
    let cursor = &page["body"]["nextCursor"];
    let page2 = app_call(
        &mut client,
        7,
        "library.children",
        json!({"itemId":root,"after":cursor}),
        5000,
    );
    assert_eq!(page2["body"]["items"].as_array().unwrap().len(), 1);
    assert!(page2["body"]["nextCursor"].is_null());
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 5);
    upstream.mode.store(1, Ordering::SeqCst);
    assert_eq!(
        app_call(
            &mut client,
            8,
            "library.children",
            json!({"itemId":root,"after":cursor}),
            5000
        )["code"],
        "cursor_expired"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 7);
    upstream.mode.store(2, Ordering::SeqCst);
    assert_eq!(
        app_call(
            &mut client,
            9,
            "library.children",
            json!({"itemId":root}),
            5000
        )["code"],
        "unavailable"
    );
    let calls = upstream.calls.load(Ordering::SeqCst);
    assert_eq!(
        app_call(&mut client, 10, "library.search", json!({}), 5000)["code"],
        "capability_unsupported"
    );
    assert_eq!(
        app_call(&mut client, 11, "library.artwork", json!({}), 5000)["code"],
        "unsupported_operation"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), calls);
    for (id, op, body) in [
        (
            12,
            "library.roots",
            json!({"providerId":provider,"after":"x"}),
        ),
        (13, "library.children", json!({"itemId":root,"after":"x"})),
    ] {
        assert_eq!(
            app_call(&mut client, id, op, body, 5000)["code"],
            "cursor_expired"
        );
    }
    assert_eq!(upstream.calls.load(Ordering::SeqCst), calls);
    // Idle is passive: no refresh of provider discovery or page state.
    thread::sleep(Duration::from_millis(1100));
    assert_eq!(upstream.calls.load(Ordering::SeqCst), calls);
    client.close(None).unwrap();
    let _ = client.read();
    drop(client);
    let mut fresh = app_connect(&fixture, token);
    app_read(&mut fresh);
    assert_eq!(
        app_call(
            &mut fresh,
            1,
            "library.roots",
            json!({"providerId":provider}),
            5000
        )["code"],
        "not_found"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), calls);
}

fn app_send(client: &mut AppClient, id: u32, op: &str, body: Value, timeout_ms: u32) {
    use tokio_tungstenite::tungstenite::Message;
    client
        .send(Message::Text(
            json!({"type":"request","id":id,"op":op,"timeoutMs":timeout_ms,"body":body})
                .to_string()
                .into(),
        ))
        .unwrap();
}
fn app_call(client: &mut AppClient, id: u32, op: &str, body: Value, timeout_ms: u32) -> Value {
    app_send(client, id, op, body, timeout_ms);
    app_read(client)
}

#[test]
fn abs_root_discovery_enforces_provider_cap_on_both_transports() {
    let (upstream, catalog) = provider_fixture();
    let fixture = setup_with_catalogs("127.0.0.1", "127.0.0.1:0", None, Some(catalog));
    let pair = session_pair(&fixture, library_acl());
    let denied = session_pair(&fixture, acl());
    let providers = browse(&fixture, &pair, "/v1/providers");
    let provider = providers.body["providers"][0]["id"].as_str().unwrap();
    let path = format!("/v1/providers/{provider}/libraries");
    let mut client = app_connect(&fixture, &pair["accessToken"]);
    app_read(&mut client);
    let providers = app_call(&mut client, 1, "library.providers", json!({}), 5000);
    let provider = &providers["body"]["providers"][0]["id"];
    let mut other = app_connect(&fixture, &denied["accessToken"]);
    app_read(&mut other);

    upstream
        .mode
        .store(ABS_ROOT_INVALID_EXTRA, Ordering::SeqCst);
    let calls = || upstream.calls.load(Ordering::SeqCst);
    let before = calls();
    assert_eq!(browse(&fixture, &denied, &path).status, 404);
    let denied = app_call(
        &mut other,
        1,
        "library.roots",
        json!({"providerId":provider}),
        5000,
    );
    assert_eq!(denied["code"], "not_found");
    assert_eq!(calls(), before);
    let response = browse(&fixture, &pair, &path);
    assert_eq!(response.status, 503);
    assert!(response.body.get("items").is_none());
    assert_eq!(calls(), before + 1);
    let reply = app_call(
        &mut client,
        2,
        "library.roots",
        json!({"providerId":provider}),
        5000,
    );
    assert_eq!(reply["code"], "unavailable");
    assert!(reply.get("body").is_none());
    assert_eq!(calls(), before + 2);

    upstream.mode.store(ABS_ROOT_EXACT_CAP, Ordering::SeqCst);
    let verify = |body: &Value| {
        let roots = body["items"].as_array().unwrap();
        assert_eq!(roots.len(), 2);
        assert!(roots
            .iter()
            .any(|root| root["title"] == "First by provider"));
        assert!(roots.iter().any(|root| root["title"] == "Last by provider"));
        assert!(roots[0]["id"].as_str().unwrap() < roots[1]["id"].as_str().unwrap());
        assert_eq!(body.get("nextCursor"), Some(&Value::Null));
    };
    let response = browse(&fixture, &pair, &path);
    assert_eq!(response.status, 200);
    verify(&response.body);
    assert_eq!(calls(), before + 3);
    let reply = app_call(
        &mut client,
        3,
        "library.roots",
        json!({"providerId":provider}),
        5000,
    );
    assert_eq!(reply["type"], "result");
    verify(&reply["body"]);
    assert_eq!(calls(), before + 4);
}

#[test]
fn abs_root_items_reject_excess_and_wrong_scope_on_both_transports() {
    let (upstream, catalog) = provider_fixture();
    let fixture = setup_with_catalogs("127.0.0.1", "127.0.0.1:0", None, Some(catalog));
    let pair = session_pair(&fixture, library_acl());
    let denied = session_pair(&fixture, acl());
    let providers = browse(&fixture, &pair, "/v1/providers");
    let provider = providers.body["providers"][0]["id"].as_str().unwrap();
    let roots = browse(
        &fixture,
        &pair,
        &format!("/v1/providers/{provider}/libraries"),
    );
    let root = roots.body["items"][0]["id"].as_str().unwrap();
    let path = format!("/v1/library/items/{root}/children");
    let mut client = app_connect(&fixture, &pair["accessToken"]);
    app_read(&mut client);
    let ws = app_call(&mut client, 1, "library.providers", json!({}), 5000);
    let roots = app_call(
        &mut client,
        2,
        "library.roots",
        json!({"providerId":ws["body"]["providers"][0]["id"]}),
        5000,
    );
    let root = &roots["body"]["items"][0]["id"];
    let mut other = app_connect(&fixture, &denied["accessToken"]);
    app_read(&mut other);
    let before = upstream.calls.load(Ordering::SeqCst);
    assert_eq!(browse(&fixture, &denied, &path).status, 404);
    assert_eq!(
        app_call(
            &mut other,
            1,
            "library.children",
            json!({"itemId":root}),
            5000
        )["code"],
        "not_found"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), before);

    for (index, mode) in ABS_INVALID_ITEM_MODES.into_iter().enumerate() {
        upstream.mode.store(mode, Ordering::SeqCst);
        let before = upstream.calls.load(Ordering::SeqCst);
        let response = browse(&fixture, &pair, &path);
        assert_eq!(response.status, 503);
        assert!(response.body.get("items").is_none());
        let response = app_call(
            &mut client,
            3 + index as u32,
            "library.children",
            json!({"itemId":root}),
            5000,
        );
        assert_eq!(response["code"], "unavailable");
        assert!(response.get("body").is_none());
        assert_eq!(upstream.calls.load(Ordering::SeqCst) - before, 4);
    }
    upstream.mode.store(0, Ordering::SeqCst);
    let before = upstream.calls.load(Ordering::SeqCst);
    let page = browse(&fixture, &pair, &path);
    assert_eq!(page.status, 200);
    assert_eq!(page.body["items"].as_array().unwrap().len(), 32);
    let reply = app_call(
        &mut client,
        7,
        "library.children",
        json!({"itemId":root}),
        5000,
    );
    assert_eq!(reply["type"], "result");
    assert_eq!(reply["body"]["items"].as_array().unwrap().len(), 32);
    assert_eq!(upstream.calls.load(Ordering::SeqCst) - before, 4);
}

#[test]
fn abs_children_hide_enclosing_library_id_on_both_transports() {
    let (upstream, catalog) = provider_fixture();
    let fixture = setup_with_catalogs("127.0.0.1", "127.0.0.1:0", None, Some(catalog));
    let pair = session_pair(&fixture, library_acl());
    let providers = browse(&fixture, &pair, "/v1/providers");
    let provider = providers.body["providers"][0]["id"].as_str().unwrap();
    let roots_path = format!("/v1/providers/{provider}/libraries");
    let mut client = app_connect_headers(
        &fixture,
        &pair["accessToken"],
        (false, false),
        (false, false),
        ("Cassist-Library-Audio-Detail: 1\r\n", true),
    );
    app_read(&mut client);
    let ws = app_call(&mut client, 1, "library.providers", json!({}), 5000);
    let ws_provider = &ws["body"]["providers"][0]["id"];
    for (index, (mode, root_title, root_raw, kind, ordinary)) in [
        (29, "Fiction", "abs-root", "audiobook", "Ordinary audiobook"),
        (
            40,
            "Synthetic podcasts",
            "abs-podcasts",
            "podcast",
            "Ordinary podcast",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        upstream.mode.store(mode, Ordering::SeqCst);
        let before = upstream.calls.load(Ordering::SeqCst);
        let roots = browse(&fixture, &pair, &roots_path);
        assert_eq!(roots.status, 200);
        let root = roots.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["title"] == root_title)
            .unwrap();
        let page = browse(
            &fixture,
            &pair,
            &format!(
                "/v1/library/items/{}/children",
                root["id"].as_str().unwrap()
            ),
        );
        assert_eq!(page.status, 200);
        let roots = app_call(
            &mut client,
            2 + 2 * index as u32,
            "library.roots",
            json!({"providerId":ws_provider}),
            5000,
        );
        let root = roots["body"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["title"] == root_title)
            .unwrap();
        let ws_page = app_call(
            &mut client,
            3 + 2 * index as u32,
            "library.children",
            json!({"itemId":root["id"]}),
            5000,
        );
        assert_eq!(ws_page["type"], "result");
        for body in [&page.body, &ws_page["body"]] {
            let items = body["items"].as_array().unwrap();
            assert_eq!(items.len(), 2);
            assert!(items
                .iter()
                .all(|row| row["kind"] == kind && row["selection"] == "unsupported"));
            assert!(items.iter().any(|row| row["title"] == "Untitled"));
            assert!(items.iter().any(|row| row["title"] == ordinary));
            assert!(!body.to_string().contains(root_raw));
            assert!(body["nextCursor"].is_null());
        }
        assert_eq!(upstream.calls.load(Ordering::SeqCst) - before, 6);
        // HTTP never grants nested navigation; the existing negotiated socket
        // still does, even when the eligible podcast's display title is hidden.
        assert!(page.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["children"] == "unsupported"));
        let items = ws_page["body"]["items"].as_array().unwrap();
        assert_eq!(
            items
                .iter()
                .filter(|row| row["children"] == "available")
                .count(),
            if mode == 40 { 1 } else { 0 }
        );
    }
}

#[test]
fn app_wss_abs_podcast_episodes_revalidate_exact_scope() {
    let (upstream, catalog) = provider_fixture();
    upstream.mode.store(30, Ordering::SeqCst);
    let fixture = setup_with_catalogs("127.0.0.1", "127.0.0.1:0", None, Some(catalog));
    let pair = session_pair(&fixture, library_acl());
    let mut client = app_connect_headers(
        &fixture,
        &pair["accessToken"],
        (false, false),
        (false, false),
        ("Cassist-Library-Audio-Detail: 1\r\n", true),
    );
    app_read(&mut client);
    let providers = app_call(&mut client, 1, "library.providers", json!({}), 5000);
    let roots = app_call(
        &mut client,
        2,
        "library.roots",
        json!({"providerId":providers["body"]["providers"][0]["id"]}),
        5000,
    );
    let root = roots["body"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["title"] == "Synthetic podcasts")
        .unwrap();
    let podcasts = app_call(
        &mut client,
        3,
        "library.children",
        json!({"itemId":root["id"]}),
        5000,
    );
    let podcasts = podcasts["body"]["items"].as_array().unwrap();
    let available = podcasts
        .iter()
        .find(|row| row["children"] == "available")
        .unwrap();
    let unavailable = podcasts
        .iter()
        .find(|row| row["title"] == "Missing podcast")
        .unwrap();
    assert_eq!(unavailable["children"], "unsupported");
    assert_eq!(
        podcasts
            .iter()
            .find(|row| row["title"] == "Unknown podcast")
            .unwrap()["children"],
        "unsupported"
    );
    assert_eq!(
        app_call(
            &mut client,
            4,
            "library.children",
            json!({"itemId":unavailable["id"]}),
            5000
        )["code"],
        "not_found"
    );
    let body = json!({"itemId":available["id"]});
    let another = session_pair(&fixture, library_acl());
    let mut other = app_connect_offer(&fixture, &another["accessToken"], false, false);
    app_read(&mut other);
    assert_eq!(
        app_call(&mut other, 1, "library.children", body.clone(), 5000)["code"],
        "not_found"
    );
    assert_eq!(
        app_call(&mut client, 5, "library.detail", body.clone(), 5000)["code"],
        "not_found"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 3);
    let first = app_call(&mut client, 6, "library.children", body.clone(), 5000);
    let episodes = first["body"]["items"].as_array().unwrap();
    assert_eq!(episodes.len(), 32);
    assert!(episodes.iter().all(|row| row["kind"] == "episode"
        && row["children"] == "unsupported"
        && row["selection"] == "unsupported"));
    assert_eq!(first["body"]["detailItemIds"], json!([]));
    let after = json!({"itemId":available["id"], "after":first["body"]["nextCursor"]});
    let last = app_call(&mut client, 7, "library.children", after.clone(), 5000);
    let tail = last["body"]["items"].as_array().unwrap();
    assert_eq!(tail.len(), 1);
    assert!(episodes
        .iter()
        .chain(tail)
        .any(|row| row["title"] == "Untitled"));
    assert!(episodes
        .iter()
        .chain(tail)
        .any(|row| row["title"] == "Synthetic episode"));
    for page in [&first, &last] {
        assert!(!page["body"].to_string().contains("abs-podcasts"));
        assert!(!page["body"].to_string().contains("podcast-private"));
    }
    assert!(last["body"]["nextCursor"].is_null());
    assert!(!first.to_string().contains("/private/"));
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 7);
    upstream.mode.store(32, Ordering::SeqCst);
    assert_eq!(
        app_call(&mut client, 8, "library.children", after, 5000)["code"],
        "cursor_expired"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 9);
    let invalid = json!({"itemId":available["id"], "after":"x"});
    assert_eq!(
        app_call(&mut client, 9, "library.children", invalid, 5000)["code"],
        "cursor_expired"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 9);
    for (index, (mode, code, count)) in [
        (31, "not_found", 2),
        (33, "not_found", 2),
        (34, "unavailable", 2),
        (35, "unavailable", 2),
        (37, "not_found", 1),
        (38, "not_found", 2),
        (39, "not_found", 2),
    ]
    .into_iter()
    .enumerate()
    {
        upstream.mode.store(mode, Ordering::SeqCst);
        let before = upstream.calls.load(Ordering::SeqCst);
        let reply = app_call(
            &mut client,
            10 + index as u32,
            "library.children",
            body.clone(),
            5000,
        );
        assert_eq!(reply["code"], code);
        assert!(reply.get("body").is_none());
        assert_eq!(upstream.calls.load(Ordering::SeqCst) - before, count);
    }
}

#[test]
fn emby_children_hide_root_id_with_and_without_navigation_and_detail() {
    let (upstream, catalog) = provider_fixture();
    upstream.mode.store(41, Ordering::SeqCst);
    let fixture = setup_with_catalogs("127.0.0.1", "127.0.0.1:0", None, Some(catalog));
    let pair = session_pair(&fixture, library_acl());
    let calls = || upstream.calls.load(Ordering::SeqCst);
    let verify = |page: &Value, navigation: &str, detail: bool| {
        let rows = page["items"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        let row = |kind: &str| rows.iter().find(|item| item["kind"] == kind).unwrap();
        assert_eq!(row("song")["title"], "Untitled");
        assert_eq!(row("folder")["title"], "Untitled");
        assert_eq!(row("artist")["title"], "Music 1984");
        assert_eq!(row("folder")["children"], navigation);
        if detail {
            assert_eq!(page["detailItemIds"], json!([row("song")["id"]]));
        } else {
            assert!(page.get("detailItemIds").is_none());
        }
    };
    let providers = browse(&fixture, &pair, "/v1/providers");
    let provider = providers.body["providers"][1]["id"].as_str().unwrap();
    let roots = browse(
        &fixture,
        &pair,
        &format!("/v1/providers/{provider}/libraries"),
    );
    assert_eq!(calls(), 2);
    let root = roots.body["items"][0]["id"].as_str().unwrap();
    let page = browse(
        &fixture,
        &pair,
        &format!("/v1/library/items/{root}/children"),
    );
    assert_eq!(page.status, 200);
    verify(&page.body, "unsupported", false);
    assert_eq!(calls(), 6);
    for detail in [false, true] {
        let before = calls();
        let offer = if detail {
            "Cassist-Library-Audio-Detail: 1\r\n"
        } else {
            ""
        };
        let mut client = app_connect_headers(
            &fixture,
            &pair["accessToken"],
            (false, false),
            (false, false),
            (offer, detail),
        );
        app_read(&mut client);
        let capabilities = app_call(&mut client, 1, "engine.capabilities", json!({}), 5000);
        assert_eq!(
            capabilities["body"]["features"]["libraryAudioDetail"] == "available",
            detail
        );
        let providers = app_call(&mut client, 2, "library.providers", json!({}), 5000);
        assert_eq!(calls(), before);
        let roots = app_call(
            &mut client,
            3,
            "library.roots",
            json!({"providerId":providers["body"]["providers"][1]["id"]}),
            5000,
        );
        assert_eq!(calls() - before, 2);
        let page = app_call(
            &mut client,
            4,
            "library.children",
            json!({"itemId":roots["body"]["items"][0]["id"]}),
            5000,
        );
        assert_eq!(page["type"], "result");
        verify(&page["body"], "available", detail);
        assert_eq!(calls() - before, 6);
    }

    // Even a single digit is opaque, not a number with token boundaries.
    upstream.mode.store(42, Ordering::SeqCst);
    let before = calls();
    let roots = browse(
        &fixture,
        &pair,
        &format!("/v1/providers/{provider}/libraries"),
    );
    assert_eq!(calls() - before, 2);
    let root = roots.body["items"][0]["id"].as_str().unwrap();
    let page = browse(
        &fixture,
        &pair,
        &format!("/v1/library/items/{root}/children"),
    );
    assert_eq!(page.status, 200);
    let rows = page.body["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row["title"] == "Untitled"));
    assert!(rows.iter().any(|row| row["title"] == "Music 2004"));
    assert_eq!(calls() - before, 6);
}

#[test]
fn app_wss_physical_music_rejects_other_socket_and_detail_locators_before_io() {
    let (upstream, catalog) = provider_fixture();
    let fixture = setup_with_catalogs("127.0.0.1", "127.0.0.1:0", None, Some(catalog));
    let pair = session_pair(&fixture, library_acl());
    let connect = |token: &Value| {
        app_connect_headers(
            &fixture,
            token,
            (false, false),
            (false, false),
            ("Cassist-Library-Audio-Detail: 1\r\n", true),
        )
    };
    let mut first = connect(&pair["accessToken"]);
    app_read(&mut first);
    let providers = app_call(&mut first, 1, "library.providers", json!({}), 5000);
    let roots = app_call(
        &mut first,
        2,
        "library.roots",
        json!({"providerId": providers["body"]["providers"][1]["id"]}),
        5000,
    );
    let children = app_call(
        &mut first,
        3,
        "library.children",
        json!({"itemId":roots["body"]["items"][0]["id"]}),
        5000,
    );
    let rows = children["body"]["items"].as_array().unwrap();
    let folder = rows.iter().find(|row| row["kind"] == "folder").unwrap();
    let song = rows.iter().find(|row| row["kind"] == "song").unwrap();
    assert_eq!(folder["children"], "available");
    let body = json!({"itemId":folder["id"]});
    assert_eq!(
        app_call(&mut first, 4, "library.detail", body.clone(), 5000)["code"],
        "not_found"
    );
    assert_eq!(
        app_call(
            &mut first,
            5,
            "library.children",
            json!({"itemId":song["id"]}),
            5000
        )["code"],
        "not_found"
    );
    assert_eq!(
        app_call(
            &mut first,
            6,
            "library.children",
            json!({"itemId":"AAAAAAAAAAAAAAAAAAAAAAAA"}),
            5000
        )["code"],
        "not_found"
    );
    let other = session_pair(&fixture, library_acl());
    let mut second = connect(&other["accessToken"]);
    app_read(&mut second);
    assert_eq!(
        app_call(&mut second, 1, "library.children", body.clone(), 5000)["code"],
        "not_found"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 6);
    let albums = app_call(&mut first, 7, "library.children", body.clone(), 5000);
    let folder_body = body;
    assert_eq!(albums["body"]["items"][0]["kind"], "album");
    assert_eq!(albums["body"]["detailItemIds"], json!([]));
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 10);
    let body = json!({"itemId":albums["body"]["items"][0]["id"]});
    let tracks = app_call(&mut first, 8, "library.children", body.clone(), 5000);
    assert_eq!(tracks["type"], "result");
    let rows = tracks["body"]["items"].as_array().unwrap();
    assert_eq!(rows.len(), 32);
    assert!(rows
        .iter()
        .all(|row| row["kind"] == "song" && row["children"] == "unsupported"));
    assert_eq!(
        tracks["body"]["detailItemIds"],
        json!(rows.iter().map(|row| &row["id"]).collect::<Vec<_>>())
    );
    let last = app_call(
        &mut first,
        9,
        "library.children",
        json!({"itemId":body["itemId"], "after":tracks["body"]["nextCursor"]}),
        5000,
    );
    assert_eq!(last["body"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        last["body"]["detailItemIds"],
        json!([last["body"]["items"][0]["id"]])
    );
    assert!(last["body"]["nextCursor"].is_null());
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 20);
    upstream.mode.store(15, Ordering::SeqCst);
    let wrong = app_call(&mut first, 10, "library.children", body, 5000);
    assert_eq!(wrong["code"], "not_found");
    assert!(wrong.get("body").is_none());
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 25);
    let song = json!({"itemId":rows[0]["id"]});
    assert_eq!(
        app_call(&mut second, 2, "library.detail", song.clone(), 5000)["code"],
        "not_found"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 25);
    for (i, (mode, calls, code)) in [
        (16, 2, "not_found"),
        (14, 3, "not_found"),
        (20, 5, "not_found"),
        (21, 5, "unavailable"),
        (22, 5, "unavailable"),
        (0, 5, ""),
        (24, 5, ""),
    ]
    .into_iter()
    .enumerate()
    {
        upstream.mode.store(mode, Ordering::SeqCst);
        let before = upstream.calls.load(Ordering::SeqCst);
        let reply = app_call(
            &mut first,
            11 + i as u32,
            "library.detail",
            song.clone(),
            5000,
        );
        assert_eq!(upstream.calls.load(Ordering::SeqCst) - before, calls);
        if code.is_empty() {
            assert_eq!(reply["type"], "result");
            assert_eq!(reply["body"]["item"]["id"], song["itemId"]);
            assert_eq!(
                reply["body"]["item"]["title"],
                if mode == 24 {
                    "Untitled"
                } else {
                    "Synthetic track"
                }
            );
            assert_eq!(
                reply["body"]["description"],
                if mode == 24 {
                    Value::Null
                } else {
                    json!("Synthetic track detail")
                }
            );
            assert!(!reply.to_string().contains("/private/"));
        } else {
            assert_eq!(reply["code"], code);
            assert!(reply.get("body").is_none());
        }
    }
    upstream.mode.store(23, Ordering::SeqCst);
    let before = upstream.calls.load(Ordering::SeqCst);
    let held = app_call(&mut first, 18, "library.detail", song.clone(), 1000);
    assert_eq!(
        held,
        json!({"type":"error", "id":18,"code":"deadline_exceeded"})
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst) - before, 5);
    assert_eq!(upstream.stalled.load(Ordering::SeqCst), 1);
    let release = Instant::now() + Duration::from_secs(2);
    while upstream.abandoned.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < release);
        thread::sleep(Duration::from_millis(5));
    }
    let album_body = json!({"itemId":albums["body"]["items"][0]["id"]});
    for (index, mode) in [43, 44].into_iter().enumerate() {
        upstream.mode.store(mode, Ordering::SeqCst);
        for (offset, (body, calls)) in [(&folder_body, 4), (&album_body, 5)]
            .into_iter()
            .enumerate()
        {
            let id = 19 + (2 * index + offset) as u32;
            let before = upstream.calls.load(Ordering::SeqCst);
            let reply = app_call(&mut first, id, "library.children", (*body).clone(), 5000);
            assert_eq!(
                reply,
                json!({"type":"error","id":id,"code":"unavailable","retryAfterMs":1000})
            );
            assert_eq!(upstream.calls.load(Ordering::SeqCst) - before, calls);
        }
    }
    upstream.mode.store(25, Ordering::SeqCst);
    let album = &albums["body"]["items"][0]["id"];
    let mut ids = std::collections::HashSet::new();
    let mut request = json!({"itemId":album});
    let first_track = song["itemId"].clone();
    for (id, expected) in [(23, 32), (24, 32), (25, 32), (26, 4)] {
        let reply = app_call(&mut first, id, "library.children", request, 5000);
        let hints = reply["body"]["detailItemIds"].as_array().unwrap();
        assert_eq!(hints.len(), expected);
        for hint in hints {
            assert!(ids.insert(hint.as_str().unwrap().to_owned()));
        }
        request = json!({"itemId":album,"after":reply["body"]["nextCursor"]});
    }
    assert_eq!(ids.len(), 100);
    let calls = upstream.calls.load(Ordering::SeqCst);
    let invalid = json!({"itemId":album,"after":"x"});
    assert_eq!(
        app_call(&mut first, 27, "library.children", invalid, 5000)["code"],
        "cursor_expired"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), calls);
    let old_root = &roots["body"]["items"][0]["id"];
    // Three pages of other emitted rows exceed the same mixed 128-entry
    // budget, evicting the two navigation locators and early track hints.
    upstream.mode.store(9, Ordering::SeqCst);
    let mut request = json!({"itemId":old_root});
    for id in 28..=30 {
        let reply = app_call(&mut first, id, "library.children", request, 5000);
        assert_eq!(reply["body"]["detailItemIds"].as_array().unwrap().len(), 32);
        request = json!({"itemId":old_root,"after":reply["body"]["nextCursor"]});
    }
    let calls = upstream.calls.load(Ordering::SeqCst);
    let evicted = app_call(
        &mut first,
        31,
        "library.detail",
        json!({"itemId":first_track}),
        5000,
    );
    assert_eq!(evicted["code"], "not_found");
    assert_eq!(upstream.calls.load(Ordering::SeqCst), calls);
}

#[test]
fn app_wss_direct_audio_detail_is_negotiated_and_rechecks_parent() {
    let (upstream, catalog) = provider_fixture();
    let fixture = setup_with_catalogs("127.0.0.1", "127.0.0.1:0", None, Some(catalog));
    let offer = "Cassist-Library-Audio-Detail: 1\r\n";
    let pair = session_pair(&fixture, library_acl());
    let mut client = app_connect_headers(
        &fixture,
        &pair["accessToken"],
        (false, false),
        (false, false),
        (offer, true),
    );
    app_read(&mut client);
    assert_eq!(
        app_call(&mut client, 1, "engine.capabilities", json!({}), 5000)["body"]["features"]
            ["libraryAudioDetail"],
        "available"
    );
    let providers = app_call(&mut client, 2, "library.providers", json!({}), 5000);
    let provider = &providers["body"]["providers"][1]["id"];
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 0);
    let roots = app_call(
        &mut client,
        3,
        "library.roots",
        json!({"providerId":provider}),
        5000,
    );
    assert_eq!(roots["type"], "result");
    assert!(roots["body"].get("detailItemIds").is_none());
    let root = &roots["body"]["items"][0]["id"];
    let children = app_call(
        &mut client,
        4,
        "library.children",
        json!({"itemId":root}),
        5000,
    );
    let song = children["body"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "song")
        .unwrap();
    assert_eq!(children["body"]["detailItemIds"], json!([song["id"]]));
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 6);
    let request = json!({"itemId":song["id"]});
    let other = session_pair(&fixture, library_acl());
    {
        let mut other = app_connect_headers(
            &fixture,
            &other["accessToken"],
            (false, false),
            (false, false),
            (offer, true),
        );
        app_read(&mut other);
        assert_eq!(
            app_call(&mut other, 1, "library.detail", request.clone(), 5000)["code"],
            "not_found"
        );
    }
    assert_eq!(
        app_call(
            &mut client,
            5,
            "library.detail",
            json!({"itemId":song["id"],"raw":"other"}),
            5000
        )["code"],
        "invalid_request"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 6);
    let detail = app_call(&mut client, 6, "library.detail", request.clone(), 5000);
    assert_eq!(
        detail["body"],
        json!({"kind":"emby","item":song,"description":"Synthetic song detail","resume":{"state":"unavailable"},"chapters":"unsupported","versions":"unsupported","productionYear":null,"seriesTitle":null,"seasonNumber":null,"episodeNumber":null,"artists":[]})
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 9);
    for (id, mode, expected) in [
        (7, 6, "not_found"),
        (8, 7, "unavailable"),
        (9, 11, "unavailable"),
    ] {
        upstream.mode.store(mode, Ordering::SeqCst);
        assert_eq!(
            app_call(&mut client, id, "library.detail", request.clone(), 5000)["code"],
            expected
        );
    }
    upstream.mode.store(12, Ordering::SeqCst);
    let redacted = app_call(&mut client, 10, "library.detail", request.clone(), 5000);
    assert_eq!(redacted["type"], "result");
    assert_eq!(redacted["body"]["description"], Value::Null);
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 21);
    let duplicate_offer = format!("{offer}{offer}");
    let mut old = app_connect_headers(
        &fixture,
        &other["accessToken"],
        (false, false),
        (false, false),
        (&duplicate_offer, false),
    );
    app_read(&mut old);
    assert_eq!(
        app_call(&mut old, 1, "library.detail", request.clone(), 5000)["code"],
        "capability_unsupported"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 21);
    // Publish four complete pages (100 locators), then a further 32. The
    // original song must no longer carry a usable locator on this socket.
    let mut cursor = Value::Null;
    for id in 11..=15 {
        upstream
            .mode
            .store(if id == 15 { 10 } else { 9 }, Ordering::SeqCst);
        let body = if cursor.is_null() {
            json!({"itemId":root})
        } else {
            json!({"itemId":root,"after":cursor})
        };
        let page = app_call(&mut client, id, "library.children", body, 5000);
        let expected = if id == 14 { 4 } else { 32 };
        assert_eq!(
            page["body"]["detailItemIds"].as_array().unwrap().len(),
            expected
        );
        cursor = page["body"]["nextCursor"].clone();
    }
    assert_eq!(
        app_call(&mut client, 16, "library.detail", request, 5000)["code"],
        "not_found"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 41);
}

#[test]
fn app_wss_inflight_library_cancel_deadline_and_revoke_release_work() {
    use tokio_tungstenite::tungstenite::Message;
    let (upstream, catalog) = provider_fixture();
    let fixture = setup_with_catalogs("127.0.0.1", "127.0.0.1:0", None, Some(catalog));
    let pair = session_pair(&fixture, library_acl());
    let token = &pair["accessToken"];
    let mut client = app_connect(&fixture, token);
    app_read(&mut client);
    let providers = app_call(&mut client, 1, "library.providers", json!({}), 5000);
    let provider = &providers["body"]["providers"][0]["id"];
    let roots = json!({"providerId":provider});
    upstream.mode.store(3, Ordering::SeqCst);
    let wait_for = |counter: &AtomicUsize, n| {
        let limit = Instant::now() + Duration::from_secs(2);
        while counter.load(Ordering::SeqCst) < n {
            assert!(
                Instant::now() < limit,
                "synthetic provider did not receive request"
            );
            thread::sleep(Duration::from_millis(1));
        }
    };
    app_send(&mut client, 2, "library.roots", roots.clone(), 5000);
    wait_for(&upstream.stalled, 1);
    client
        .send(Message::Text(r#"{"type":"cancel","id":2}"#.into()))
        .unwrap();
    assert_eq!(
        app_read(&mut client),
        json!({"type":"error","id":2,"code":"cancelled"})
    );
    wait_for(&upstream.abandoned, 1);
    app_send(&mut client, 3, "library.roots", roots.clone(), 100);
    wait_for(&upstream.stalled, 2);
    assert_eq!(
        app_read(&mut client),
        json!({"type":"error","id":3,"code":"deadline_exceeded"})
    );
    wait_for(&upstream.abandoned, 2);
    app_send(&mut client, 4, "library.roots", roots.clone(), 5000);
    wait_for(&upstream.stalled, 3);
    let controller = ControllerId::parse(pair["controllerId"].as_str().unwrap()).unwrap();
    fixture
        .service
        .replace_binding(controller, Permission::Read, acl())
        .unwrap();
    assert!(client.read().is_err());
    wait_for(&upstream.abandoned, 3);
    drop(client);
    let mut fresh = app_connect(&fixture, token);
    app_read(&mut fresh);
    assert_eq!(
        app_call(&mut fresh, 1, "library.providers", json!({}), 5000)["body"],
        json!({"providers":[]})
    );
    assert_eq!(
        app_call(&mut fresh, 2, "library.roots", roots, 5000)["code"],
        "not_found"
    );
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 3);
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
fn session_limit_preserves_existing_watch_and_allows_retry_after_retirement() {
    let f = session_fixture();
    let owner = session_pair(&f, session_acl(true));
    let token = &owner["accessToken"];
    let caps = f.request(&cap_head(token), &[]).body;
    let instance = caps["engineInstance"].as_str().unwrap();
    let limit = caps["maxSessions"].as_u64().unwrap();
    // Use the advertised v1 bound, below the controller's 64-receipt quota.
    assert!((2..=32).contains(&limit));
    let create = |n| {
        request_session(
            &f,
            &owner,
            "POST",
            "/v1/sessions",
            &format!("{}Engine-Instance: {instance}\r\n", key(n)),
            r#"{"targetSetId":"syntheticTarget"}"#,
        )
    };
    let first = create(0);
    assert_eq!(first.status, 201);
    let id = first.body["sessionId"].as_str().unwrap();
    let path = format!("/v1/sessions/{id}");
    for n in 1..limit - 1 {
        assert_eq!(create(n).status, 201, "slot {n}");
    }
    let other = create(limit - 1);
    assert_eq!(other.status, 201);
    let other_id = other.body["sessionId"].as_str().unwrap();
    let other_path = format!("/v1/sessions/{other_id}");
    let other_rev = other.body["revision"].as_str().unwrap();

    let mut client = app_connect_extensions(&f, token, true, true, true, true);
    assert_eq!(app_read(&mut client)["type"], "hello");
    let watch = app_watch(&mut client, 1, json!({"scope":"detail","sessionId":id}));
    let watch_id = watch["body"]["watchId"].as_str().unwrap();
    let revision = watch["body"]["snapshot"]["revision"].as_str().unwrap();
    assert_eq!(first.body["revision"], revision);
    app_send_frame(
        &mut client,
        json!({"type":"watchAck","watchId":watch_id,"sequence":0}),
    );
    let snapshot = || request_session(&f, &owner, "GET", &path, "", "");
    let before = snapshot();
    assert_eq!(before.status, 200);
    create(limit).problem(409, "session_limit", "Session limit");
    let after = snapshot();
    assert_eq!(after.status, 200);
    assert_eq!(after.body, before.body);
    assert_eq!(create(0).body, first.body);

    let delete_headers = format!("{}If-Match: {other_rev}\r\n", key(limit + 1));
    let retire = || request_session(&f, &owner, "DELETE", &other_path, &delete_headers, "");
    assert_eq!(retire().status, 204);
    assert_eq!(retire().status, 204);
    // The refusal must not leave a receipt for this exact create request.
    let retry = create(limit);
    assert_eq!(retry.status, 201);
    let retry_id = retry.body["sessionId"].as_str().unwrap();
    assert_ne!(retry_id, id);
    assert_ne!(retry_id, other_id);
    assert!(retry
        .headers
        .lines()
        .any(|header| header == format!("Location: /v1/sessions/{retry_id}")));
    let replay = create(limit);
    assert_eq!(replay.status, 201);
    assert_eq!(replay.body, retry.body);

    let edit = request_session(
        &f,
        &owner,
        "POST",
        &path,
        &format!("{}If-Match: {revision}\r\n", key(limit + 2)),
        r#"{"kind":"enqueue","sourceId":"syntheticSource","beforeEntryId":null}"#,
    );
    assert_eq!(edit.status, 200);
    let event = app_read(&mut client);
    assert_eq!(event["type"], "watchEvent");
    assert_eq!(event["watchId"], watch_id);
    assert_eq!(event["sequence"], 1);
    assert_eq!(event["snapshot"]["revision"], edit.body["revision"]);
    assert_eq!(
        event["snapshot"]["session"]["queue"][0]["sourceId"],
        "syntheticSource"
    );
}

#[test]
fn app_wss_stopped_queue_commands_share_cas_watch_and_replay() {
    let f = session_fixture();
    let owner = session_pair(&f, session_acl(true));
    let token = &owner["accessToken"];
    let caps = f.request(&cap_head(token), &[]).body;
    assert!(caps["features"].get("sessionCommands").is_none());
    let created = request_session(
        &f,
        &owner,
        "POST",
        "/v1/sessions",
        &format!(
            "{}Engine-Instance: {}\r\n",
            key(0),
            caps["engineInstance"].as_str().unwrap()
        ),
        r#"{"targetSetId":"syntheticTarget"}"#,
    );
    assert_eq!(created.status, 201);
    let id = &created.body["sessionId"];
    let path = format!("/v1/sessions/{}", id.as_str().unwrap());
    let mut client = app_connect_extensions(&f, token, true, true, true, true);
    assert_eq!(app_read(&mut client)["type"], "hello");
    let caps = app_call(&mut client, 1, "engine.capabilities", json!({}), 5000);
    let features = &caps["body"]["features"];
    assert_eq!(features["sessionCommands"], "available");
    assert_eq!(features["sessionControl"], "unsupported");
    assert_eq!(features["seek"], "unsupported");
    assert!(features.get("sessionPositionStart").is_none());
    let watch = app_watch(&mut client, 2, json!({"scope":"detail","sessionId":id}));
    let watch_id = &watch["body"]["watchId"];
    let rev = &watch["body"]["snapshot"]["revision"];
    app_send_frame(
        &mut client,
        json!({"type":"watchAck","watchId":watch_id,"sequence":0}),
    );
    let command = json!({"kind":"enqueue","sourceId":"syntheticSource","beforeEntryId":null});
    let body = |revision: &Value, n: u64, command: &Value| {
        json!({"sessionId":id,"ifMatch":revision,
        "idempotencyKey":format!("00000000-0000-4000-8000-{n:012x}"), "command":command})
    };
    let accepted = app_call(
        &mut client,
        3,
        "session.command",
        body(rev, 1, &command),
        5000,
    );
    assert_eq!(accepted["body"]["outcome"], "accepted");
    let next = &accepted["body"]["receipt"]["revision"];
    let event = app_read(&mut client);
    assert_eq!(event["type"], "watchEvent");
    assert_eq!(event["watchId"], *watch_id);
    assert_eq!(event["snapshot"]["revision"], *next);
    assert_eq!(
        event["snapshot"]["session"]["queue"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        event["snapshot"]["status"]["presentation"]["state"],
        "unknown"
    );
    app_send_frame(
        &mut client,
        json!({"type":"watchAck","watchId":watch_id,"sequence":1}),
    );
    let rejected = app_call(
        &mut client,
        4,
        "session.command",
        body(rev, 2, &command),
        5000,
    );
    assert_eq!(rejected["body"]["code"], "stale_revision");
    let duplicate = app_call(
        &mut client,
        5,
        "session.command",
        body(next, 2, &command),
        5000,
    );
    assert_eq!(duplicate["body"]["code"], "idempotency_conflict");
    let replay = app_call(
        &mut client,
        6,
        "session.command",
        body(next, 1, &command),
        5000,
    );
    assert_eq!(replay["body"]["code"], "idempotency_conflict");
    let unsupported = app_call(
        &mut client,
        7,
        "session.command",
        body(next, 3, &json!({"kind":"play","entryId":"entry"})),
        5000,
    );
    assert_eq!(unsupported["code"], "capability_unsupported");
    let bridged = request_session(
        &f,
        &owner,
        "POST",
        &path,
        &format!("{}If-Match: {}\r\n", key(1), rev.as_str().unwrap()),
        &command.to_string(),
    );
    assert_eq!(bridged.status, 409);
    let fresh = app_call(&mut client, 8, "engine.capabilities", json!({}), 5000);
    assert_eq!(fresh["body"]["features"]["queueEditing"], "available");
    watch_quiet(&mut client);
    let snapshot = request_session(&f, &owner, "GET", &path, "", "");
    assert_eq!(snapshot.body["queue"].as_array().unwrap().len(), 1);
    let entry = &snapshot.body["queue"][0]["id"];
    // A second real command with a new key/validator changes the same owner.
    let removed = app_call(
        &mut client,
        9,
        "session.command",
        body(next, 4, &json!({"kind":"remove","entryId":entry})),
        5000,
    );
    assert_eq!(removed["body"]["outcome"], "accepted");
    let removed_revision = &removed["body"]["receipt"]["revision"];
    let event = app_read(&mut client);
    assert!(event["snapshot"]["session"]["queue"]
        .as_array()
        .unwrap()
        .is_empty());
    app_send_frame(
        &mut client,
        json!({"type":"watchAck","watchId":watch_id,"sequence":2}),
    );
    // Send the command, but intentionally never consume its terminal receipt.
    // Observe the accepted state through the separate privileged HTTP test harness.
    let lost_body = body(removed_revision, 5, &command);
    app_send(&mut client, 10, "session.command", lost_body.clone(), 5000);
    let deadline = Instant::now() + Duration::from_secs(2);
    let committed = loop {
        let r = request_session(&f, &owner, "GET", &path, "", "");
        if r.body["queue"].as_array().unwrap().len() == 1 {
            break r;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(50));
    };
    let committed_revision = committed
        .headers
        .lines()
        .find_map(|h| h.strip_prefix("ETag: "))
        .expect("current validator");
    client.close(None).unwrap();
    drop(client);
    // The same key is rejected after reconnect even without the old receipt.
    thread::sleep(Duration::from_millis(100));
    let mut client = app_connect_extensions(&f, token, true, true, true, true);
    assert_eq!(app_read(&mut client)["type"], "hello");
    let replay = app_call(&mut client, 1, "session.command", lost_body, 5000);
    assert_eq!(replay["body"]["code"], "idempotency_conflict");
    {
        use tokio_tungstenite::tungstenite::{
            protocol::frame::{
                coding::{Data, OpCode},
                Frame,
            },
            Message,
        };
        let frame = json!({"type":"request","id":2,"op":"session.command","timeoutMs":5,"body":body(&json!(committed_revision),6,&command)}).to_string();
        client
            .send(Message::Frame(Frame::message(
                frame.as_bytes()[..1].to_vec(),
                OpCode::Data(Data::Text),
                false,
            )))
            .unwrap();
        client.send(Message::Ping(vec![9].into())).unwrap();
        assert!(matches!(client.read().unwrap(), Message::Pong(_)));
        thread::sleep(Duration::from_millis(20));
        client
            .send(Message::Frame(Frame::message(
                frame.as_bytes()[1..].to_vec(),
                OpCode::Data(Data::Continue),
                true,
            )))
            .unwrap();
        assert_eq!(app_read(&mut client)["code"], "deadline_exceeded");
    }
    let owner_id = ControllerId::parse(owner["controllerId"].as_str().unwrap()).unwrap();
    let reader = session_pair(&f, session_acl(true));
    let reader_id = ControllerId::parse(reader["controllerId"].as_str().unwrap()).unwrap();
    f.service
        .set_session_read_share(id.as_str().unwrap(), reader_id, true)
        .unwrap();
    let shared = request_session(&f, &reader, "GET", &path, "", "");
    assert_eq!(shared.body["controlAllowed"], false);
    assert_eq!(shared.body["queue"], committed.body["queue"]);
    f.service.revoke_controller(owner_id).unwrap();
    assert!(client.read().is_err());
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
    assert_eq!(
        snapshot.body["queue"],
        json!([{"id":entry,"sourceId":"syntheticSource"}])
    );
    let removed = command(
        &owner,
        2,
        revision,
        &format!(r#"{{"kind":"remove","entryId":"{entry}"}}"#),
    );
    assert_eq!(removed.status, 200);
    assert_eq!(
        request_session(&f, &owner, "GET", path, "", "").body["queue"],
        json!([])
    );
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

#[path = "lan_service/java_commands_fixture.rs"]
mod java_commands_fixture;
#[path = "lan_service/java_library_fixture.rs"]
mod java_library_fixture;
