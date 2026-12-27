//! The whole way of a paired device: the real server process, the code that its
//! owner gets from the real command, and a client that knows nothing else.
//!
//! The client is the test's own. It shows that the engine keeps to its contract,
//! not that a product does.
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider},
    pki_types::{CertificateDer, ServerName, UnixTime},
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme,
    StreamOwned,
};
use sha2::{Digest, Sha256};
use std::{io, sync::Arc};
use tokio_tungstenite::tungstenite::{self, protocol::Role, Message, WebSocket};

type Tls = StreamOwned<ClientConnection, TcpStream>;

/// Accepts one key, whatever the certificate says, as a paired device does.
#[derive(Debug)]
struct Pinned(String, Arc<CryptoProvider>);

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let (_, parsed) = x509_parser::parse_x509_certificate(leaf).unwrap();
        let pin = URL_SAFE_NO_PAD.encode(Sha256::digest(parsed.public_key().raw));
        if pin != self.0 {
            return Err(CertificateError::ApplicationVerificationFailure.into());
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        leaf: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.1.signature_verification_algorithms;
        verify_tls12_signature(message, leaf, signed, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        leaf: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.1.signature_verification_algorithms;
        verify_tls13_signature(message, leaf, signed, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.1.signature_verification_algorithms.supported_schemes()
    }
}

/// What a device learns from the code, and from nothing else.
struct Engine {
    address: SocketAddr,
    pin: String,
    grant: String,
}

impl Engine {
    fn from_code(code: &str) -> Self {
        let envelope = URL_SAFE_NO_PAD.decode(code).unwrap();
        let envelope: Value = serde_json::from_slice(&envelope).unwrap();
        assert_eq!(envelope["version"], 1);
        let text = |name: &str| envelope[name].as_str().unwrap().to_owned();
        let origin = text("origin");
        Self {
            address: origin.strip_prefix("https://").unwrap().parse().unwrap(),
            pin: text("spkiSha256"),
            grant: text("grant"),
        }
    }

    fn connect(&self, pin: &str) -> io::Result<Tls> {
        #[allow(deprecated, reason = "match the server's classical provider")]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned(pin.into(), provider)))
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let mut socket = TcpStream::connect_timeout(&self.address, LIMIT)?;
        socket.set_read_timeout(Some(LIMIT))?;
        socket.set_write_timeout(Some(LIMIT))?;
        let name = ServerName::from(self.address.ip());
        let mut client = ClientConnection::new(Arc::new(config), name).unwrap();
        while client.is_handshaking() {
            client.complete_io(&mut socket)?;
        }
        Ok(StreamOwned::new(client, socket))
    }

    /// The status and the body of the answer to one request.
    fn request(&self, request: &str, headers: &str, body: &str) -> (u16, String) {
        let mut tls = self.connect(&self.pin).unwrap();
        let host = self.address;
        write!(
            tls,
            "{request} HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n{body}"
        )
        .unwrap();
        let mut answer = String::new();
        tls.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, body.to_owned())
    }

    fn pair(&self) -> (u16, Value) {
        let nonce = URL_SAFE_NO_PAD.encode([7; 32]);
        let body = json!({"grant": self.grant, "retryNonce": nonce}).to_string();
        let headers = format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
        let (status, answer) = self.request("POST /v1/pairing", &headers, &body);
        (status, serde_json::from_str(&answer).unwrap())
    }

    fn capabilities(&self, token: &str) -> u16 {
        let headers = format!("Authorization: Bearer {token}\r\n");
        self.request("GET /v1/capabilities", &headers, "").0
    }

    /// The app socket, with the player extension that the reply must confirm.
    fn open(&self, token: &str) -> Device {
        self.open_with(token, "")
    }

    /// `more` is one more header line that the engine must echo.
    fn open_with(&self, token: &str, more: &str) -> Device {
        let mut tls = self.connect(&self.pin).unwrap();
        write!(
            tls,
            "GET /v1/app HTTP/1.1\r\nHost: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Protocol: cassist.app.v1\r\nCassist-Local-Player: 1\r\n{more}\
             Authorization: Bearer {token}\r\n\r\n",
            self.address
        )
        .unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            tls.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap();
        assert!(head.starts_with("HTTP/1.1 101 "), "{head}");
        assert_eq!(head.matches("\r\nCassist-Local-Player: 1\r\n").count(), 1);
        for header in [
            "Cassist-Player-Volume",
            "Cassist-Player-Tags",
            "Cassist-Player-Preparing",
            "Cassist-Player-Modes",
        ] {
            assert_eq!(head.contains(header), more.contains(header), "{header}");
        }
        assert!(head.contains(more));
        let mut device = Device {
            socket: WebSocket::from_raw_socket(tls, Role::Client, None),
            last: 0,
            watch: Value::Null,
            sequence: 0,
            shown: Value::Null,
            seen: Vec::new(),
        };
        let hello = device.read();
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["maxInFlight"], 4);
        device
    }
}

/// One connection, and what the player last showed on it.
pub(super) struct Device {
    socket: WebSocket<Tls>,
    last: u64,
    watch: Value,
    sequence: u64,
    pub(super) shown: Value,
    /// Every snapshot, in order.
    pub(super) seen: Vec<Value>,
}

impl Device {
    fn read(&mut self) -> Value {
        let message = self.socket.read().unwrap();
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    }

    fn say(&mut self, message: &Value) {
        let text = Message::Text(message.to_string().into());
        self.socket.send(text).unwrap();
    }

    fn show(&mut self, sequence: u64, snapshot: &mut Value) {
        self.sequence = sequence;
        self.shown = snapshot.take();
        self.seen.push(self.shown.clone());
        let watch = &self.watch;
        self.say(&json!({"type": "watchAck", "watchId": watch, "sequence": sequence}));
    }

    /// Takes one event and acknowledges it. None is left out or repeated.
    fn event(&mut self, mut message: Value) {
        assert_eq!(message["type"], "watchEvent", "{message}");
        assert_eq!(message["watchId"], self.watch);
        assert_eq!(message["sequence"], self.sequence + 1);
        self.show(self.sequence + 1, &mut message["snapshot"]);
    }

    /// The body of the result. Events can come before it.
    pub(super) fn ask(&mut self, op: &str, body: &Value) -> Value {
        let mut message = self.answer(op, body);
        assert_eq!(message["type"], "result", "{op}: {message}");
        message["body"].take()
    }

    /// The result or the error.
    pub(super) fn answer(&mut self, op: &str, body: &Value) -> Value {
        self.last += 1;
        let id = self.last;
        self.say(&json!({
            "type": "request", "id": id, "op": op, "timeoutMs": 5000, "body": body,
        }));
        loop {
            let message = self.read();
            if message["type"] == "watchEvent" {
                self.event(message);
                continue;
            }
            assert_eq!(message["id"], id);
            return message;
        }
    }

    fn start_watch(&mut self) {
        let mut body = self.ask("localplayer.watch", &json!({}));
        assert_eq!(body["sequence"], 0);
        self.watch = body["watchId"].take();
        self.show(0, &mut body["snapshot"]);
    }

    fn command(&mut self, command: &Value) {
        let body = self.ask("localplayer.command", command);
        assert_eq!(body, json!({"outcome": "accepted"}), "{command}");
    }

    /// Never asks again: the player has to tell by itself.
    pub(super) fn until(&mut self, what: &str, ready: impl Fn(&Value) -> bool) {
        let limit = Instant::now() + LIMIT;
        while !ready(&self.shown) {
            assert!(Instant::now() < limit, "timed out: {what}: {}", self.shown);
            let message = self.read();
            self.event(message);
        }
    }

    fn position(&self) -> u64 {
        self.shown["track"]["positionMs"].as_u64().unwrap()
    }

    /// The engine ends the connection by itself, not this side by its time limit.
    fn assert_ended(mut self) {
        loop {
            match self.socket.read() {
                Ok(Message::Close(_)) => return,
                // An event may still have been on its way.
                Ok(_) => {}
                Err(tungstenite::Error::Io(error)) => {
                    let kind = error.kind();
                    let waited = [io::ErrorKind::WouldBlock, io::ErrorKind::TimedOut];
                    assert!(!waited.contains(&kind), "the connection stays open");
                    return;
                }
                Err(_) => return,
            }
        }
    }
}

/// The code that the owner gets on standard output.
fn code(fixture: &Fixture, address: &str, command: &[&str]) -> String {
    let (made, stdout, stderr) = fixture.client(command);
    assert!(made, "{stderr}");
    assert!(stdout.lines().any(|line| line == address));
    let code = stdout.lines().max_by_key(|line| line.len()).unwrap();
    code.to_owned()
}

/// A new device that may control the player and watches it.
pub(super) fn paired(fixture: &Fixture, address: &str) -> Device {
    paired_with(fixture, address, "")
}

pub(super) fn paired_with(fixture: &Fixture, address: &str, more: &str) -> Device {
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let engine = Engine::from_code(&code(fixture, address, &["pair"]));
    let (status, receipt) = engine.pair();
    assert_eq!(status, 201);
    let mut device = engine.open_with(receipt["accessToken"].as_str().unwrap(), more);
    device.start_watch();
    device
}

/// `seek_ms` lies far behind what plays until then, also at the stub's speed.
///
/// Steady progress causes no event, so the device learns the position only from the
/// events of its own commands. That sound comes out is seen from the owner's side.
fn pair_and_control(mut fixture: Fixture, address: &str, seek_ms: u64) {
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let code = code(&fixture, address, &["pair"]);
    let engine = Engine::from_code(&code);
    assert_eq!(format!("https://{}", engine.address), address);

    // Another key than the one in the code gets not even the grant.
    let other = URL_SAFE_NO_PAD.encode([7; 32]);
    assert!(engine.connect(&other).is_err());
    let (status, receipt) = engine.pair();
    assert_eq!(status, 201);
    assert_eq!(receipt["permission"], "control");
    let token = receipt["accessToken"].as_str().unwrap().to_owned();
    let (_, listed, _) = fixture.client(&["paired"]);
    assert!(!listed.contains(&token) && !listed.contains(&engine.grant));
    assert_eq!(engine.capabilities(&token), 200);

    let mut device = engine.open_with(
        &token,
        "Cassist-Player-Volume: 1\r\nCassist-Player-Tags: 1\r\nCassist-Player-Modes: 1\r\n",
    );
    device.start_watch();
    assert_eq!(device.shown["state"], "stopped");
    assert_eq!(device.shown["controlAllowed"], true);
    let root = device.ask("localplayer.browse", &json!({}));
    let album = &root["items"][0];
    assert_eq!(
        (&album["title"], &album["kind"]),
        (&json!("album"), &json!("folder"))
    );
    let inside = device.ask("localplayer.browse", &json!({"id": album["id"]}));
    let items = inside["items"].as_array().unwrap();
    let titles: Vec<_> = items.iter().map(|item| &item["title"]).collect();
    assert_eq!(titles, ["1 first", "2 second"]);

    device.command(&json!({"kind": "play", "id": album["id"]}));
    device.until("the first track", |shown| {
        shown["state"] == "playing" && shown["track"]["title"] == "1 first"
    });
    assert_eq!(
        device.shown["queue"],
        json!({"position": 1, "length": 2, "truncated": false})
    );
    fixture.wait("sound", |fixture| fixture.position() > 0);
    let begun = fixture.position();
    fixture.wait("progress", |fixture| fixture.position() > begun);
    // Silence can come first, and a real decoder gives other samples than the stub.
    fixture.wait("sound at the output", |fixture| {
        fixture.received(0).iter().any(|&byte| byte != 0)
    });

    device.command(&json!({"kind": "pause"}));
    device.until("a pause", |shown| shown["state"] == "paused");
    let paused = device.position();
    assert!(begun < paused && paused < seek_ms, "{begun} {paused}");
    assert_eq!(fixture.status()["state"], "paused");

    let instance = device.shown["track"]["trackInstance"].clone();
    let seek = json!({"kind": "seek", "positionMs": seek_ms, "trackInstance": instance});
    device.command(&seek);
    device.until("the new position", |shown| {
        shown["track"]["positionMs"].as_u64() >= Some(seek_ms)
    });
    assert_eq!(device.shown["state"], "paused");
    device.command(&json!({"kind": "resume"}));
    device.until("a resume", |shown| shown["state"] == "playing");
    fixture.wait("sound after the seek", |fixture| {
        fixture.position() > seek_ms
    });
    device.command(&json!({"kind": "pause"}));
    device.until("a second pause", |shown| shown["state"] == "paused");
    assert!(device.position() > seek_ms);
    assert_eq!(device.shown["track"]["trackInstance"], instance);

    assert_eq!(device.shown["tags"], Value::Null);
    assert_eq!(device.shown["volume"], 100);
    device.command(&json!({"kind": "volume", "percent": 40}));
    device.until("the volume", |shown| shown["volume"] == 40);
    assert_eq!(device.shown["track"]["trackInstance"], instance);
    assert_eq!(fixture.status()["volume"], 40);

    device.command(&json!({"kind": "repeat", "mode": "all"}));
    device.until("the repeat", |shown| shown["modes"]["repeat"] == "all");
    assert_eq!(device.shown["track"]["trackInstance"], instance);
    assert_eq!(fixture.status()["repeat"], "all");
    device.command(&json!({"kind": "repeat", "mode": "off"}));

    device.command(&json!({"kind": "next"}));
    device.until("the next track", |shown| {
        shown["track"]["title"] == "2 second"
    });
    assert_eq!(device.shown["queue"]["position"], 2);
    let next = &device.shown["track"]["trackInstance"];
    assert!(next.as_u64() > instance.as_u64());
    // The device must not seek in what no longer plays.
    let late = device.ask("localplayer.command", &seek);
    assert_eq!(
        late,
        json!({"outcome": "rejected", "reason": "stale_track"})
    );

    device.command(&json!({"kind": "stop"}));
    device.until("silence", |shown| shown["state"] == "stopped");
    assert_eq!(device.shown["track"], Value::Null);
    fixture.wait("tools to end", Fixture::children_gone);

    // At once, and without a question to the device.
    let (removed, stdout, stderr) = fixture.client(&["unpair", "1"]);
    assert!(removed, "{stdout}{stderr}");
    device.assert_ended();
    assert_eq!(engine.capabilities(&token), 401);
    // The code was used, so it is worth nothing now.
    assert_eq!(engine.pair().0, 403);

    let (status, log) = fixture.signal_server(Signal::SIGTERM);
    assert!(status.success());
    // So no secret and no name either.
    assert_eq!(log, "identity_key_created\n");
}

#[test]
fn a_device_pairs_and_controls_the_running_player() {
    let (fixture, address) = networked();
    for name in ["1 first", "2 second"] {
        fixture.track(&format!("album/{name}.flac"), LONG);
    }
    pair_and_control(fixture, &address, 3_600_000);
}

/// The computer is lost. Its successor has the backup, and the device notices only
/// that the player was away.
#[test]
fn a_paired_device_connects_again_after_a_restore() {
    let (mut fixture, address) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let none = json!({"time": null, "pairingsChanged": false});
    fixture.wait("a look at the last backup", |fixture| {
        fixture.status()["lan"]["lastBackup"] == none
    });
    let pair = |fixture: &Fixture| {
        let engine = Engine::from_code(&code(fixture, &address, &["pair"]));
        let (status, receipt) = engine.pair();
        assert_eq!(status, 201);
        let token = receipt["accessToken"].as_str().unwrap().to_owned();
        (engine, token)
    };
    let (engine, kept) = pair(&fixture);
    let (_, removed_before) = pair(&fixture);
    let (_, removed_after) = pair(&fixture);
    assert!(fixture.client(&["unpair", "2"]).0);

    let disk = super::disk::Folder::new();
    let file = disk.0.join("player.backup");
    let file = file.to_str().unwrap();
    let (made, _, stderr) = fixture.client(&["backup", file]);
    assert!(made, "{stderr}");
    // Left out if the disk is slow at that moment.
    let until = |changed: bool| {
        fixture.wait("the last backup", |fixture| {
            let last = &fixture.status()["lan"]["lastBackup"];
            last["time"].is_u64() && last["pairingsChanged"] == changed
        });
    };
    until(false);
    assert!(fixture.client(&["unpair", "3"]).0);
    until(true);
    fixture.signal_server(Signal::SIGTERM);

    let state = fixture.path("state");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_dir_all(&state).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
    let state = state.to_str().unwrap();
    let options = ["restore", "--state", state, "--with-pairings", file];
    let (restored, stdout, stderr) = fixture.client(&options);
    assert!(restored, "{stderr}");
    assert!(stdout.contains("ID 1, control") && stdout.contains("ID 3, control"));
    assert!(!stdout.contains("ID 2,"), "{stdout}");

    fixture.start();
    fixture.wait("network control again", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    // The same key, which the device still has from its code, and the same token.
    assert_eq!(engine.capabilities(&kept), 200);
    let mut device = engine.open(&kept);
    device.start_watch();
    assert_eq!(device.shown["state"], "stopped");
    // As the command warns: only what was removed before the backup stays so.
    assert_eq!(engine.capabilities(&removed_before), 401);
    assert_eq!(engine.capabilities(&removed_after), 200);
    let (_, log) = fixture.signal_server(Signal::SIGTERM);
    assert_eq!(log, "", "no new key");
}

/// The player answers only once a removal is saved, and saves again before it reads.
#[test]
fn a_removal_beside_a_backup_is_never_lost() {
    let (fixture, address) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let disk = super::disk::Folder::new();
    for number in 1..=4 {
        let engine = Engine::from_code(&code(&fixture, &address, &["pair"]));
        assert_eq!(engine.pair().0, 201);
        let file = disk.0.join(format!("{number}.backup"));
        let id = number.to_string();
        // A process of its own, and the removal beside it.
        let mut backup = fixture.command();
        backup.arg("backup").arg(&file);
        backup.stdout(Stdio::null()).stderr(Stdio::piped());
        let began = Instant::now();
        let backup = backup.spawn().unwrap();
        let (is_removed, _, unpair_said) = fixture.client(&["unpair", &id]);
        let removal_took = began.elapsed();
        let backup = backup.wait_with_output().unwrap();
        let both_took = began.elapsed();
        // Neither prints a secret there. Say which one failed, and why.
        let backup_said = String::from_utf8_lossy(&backup.stderr);
        assert!(
            is_removed && backup.status.success(),
            "round {number}\nunpair {is_removed} after {removal_took:?}: {unpair_said}\n\
             backup {:?} after {both_took:?}: {backup_said}",
            backup.status.code()
        );
        // Whatever this one holds, the next one does not hold the device.
        let next = disk.0.join(format!("{number}.next"));
        assert!(fixture.client(&["backup", next.to_str().unwrap()]).0);
        fs::set_permissions(&next, fs::Permissions::from_mode(0o400)).unwrap();
        let held = fs::read(&next).unwrap();
        // Nor does any of them hold the secret of a code.
        let grant = engine.grant.as_bytes();
        assert!(!held.windows(grant.len()).any(|part| part == grant));
        let id = format!("\"number\":{number},");
        assert!(!held.windows(id.len()).any(|part| part == id.as_bytes()));
    }
}

/// What the installation does, and then the first browser.
#[test]
fn the_first_browser_gets_the_setup_and_no_second_one_does() {
    let (fixture, address) = networked();
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let first = || {
        let mut command = fixture.command();
        command.args(["pair", "--browser", "--first-setup"]);
        let output = command.output().unwrap();
        let code = String::from_utf8(output.stdout).unwrap();
        (output.status.code(), code.trim_end().to_owned())
    };
    // The code of an app is no pairing yet. It only tells this test the key.
    let engine = Engine::from_code(&code(&fixture, &address, &["pair"]));
    let (status, repeated) = first();
    assert_eq!(status, Some(0));
    let (status, code) = first();
    assert_eq!(status, Some(0));
    let ask = |path: &str, lines: &str, body: &str| {
        let host = engine.address;
        let length = body.len();
        let lines = format!("Origin: https://{host}\r\n{lines}Content-Length: {length}\r\n");
        engine.request(&format!("POST /v1/browser/{path}"), &lines, body)
    };
    let enter = |code: &str| {
        let nonce = URL_SAFE_NO_PAD.encode([7; 32]);
        let body = json!({"code": code, "retryNonce": nonce, "name": "Synthetic browser"});
        ask("pair", "", &body.to_string())
    };
    assert_eq!(enter(&repeated).0, 403);
    // The fingerprint of the certificate, which `status` shows too.
    let shown = fixture.status()["lan"]["fingerprint"].clone();
    let text = fixture.client(&["pair", "--browser"]).1;
    assert!(text.contains(shown.as_str().unwrap()), "{text}");
    assert_eq!(enter(&code).0, 403, "a newer code ends it");
    let (status, code) = first();
    assert_eq!(status, Some(0));
    let (status, body) = enter(&code);
    assert_eq!(
        (status, &*body),
        (200, r#"{"paired":true,"right":"setup"}"#)
    );
    assert_eq!(first(), (Some(3), String::new()));
    let list = fixture.client(&["paired"]).1;
    assert!(list.contains("1   setup      "), "{list}");
    assert!(list.contains("  Synthetic browser\n"), "{list}");
    assert!(fixture.client(&["unpair", "1"]).0);
    // Not even with an empty list.
    assert_eq!(first(), (Some(3), String::new()));
}

/// Real files and a real decoder. Only the sound card is missing.
#[test]
#[ignore = "needs /usr/bin/ffmpeg with a FLAC encoder"]
fn a_device_controls_real_ffmpeg() {
    const FFMPEG: &str = "/usr/bin/ffmpeg";
    let (mut fixture, address) = networked();
    // Again, so that the player tries out its limits with the real one.
    let (status, _) = fixture.signal_server(Signal::SIGTERM);
    assert!(status.success());
    fs::remove_file(fixture.path("ffmpeg")).unwrap();
    symlink(FFMPEG, fixture.path("ffmpeg")).unwrap();
    let state = fixture.path("state");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    for folder in ["identity", "pairings"] {
        fs::remove_dir_all(state.join(folder)).unwrap();
    }
    fixture.start();
    fixture.wait("an answer about network control", |fixture| {
        fixture.status()["lan"]["state"] != "starting"
    });
    assert_eq!(fixture.status()["lan"]["state"], "running");
    let album = fixture.path("library/album");
    fs::create_dir(&album).unwrap();
    for (name, tone) in [("1 first", 200), ("2 second", 300)] {
        let made = Command::new(FFMPEG)
            .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg(format!(
                "sine=frequency={tone}:sample_rate=8000:duration=1200"
            ))
            .arg(album.join(format!("{name}.flac")))
            .status()
            .unwrap();
        assert!(made.success());
    }
    pair_and_control(fixture, &address, 900_000);
}

/// Home Assistant's own client in a process of its own. It gets what an owner
/// would type, and finds out everything else by itself.
#[test]
#[ignore = "needs CASSIST_SYNTHETIC_HA_PYTHON, a Python with the client's packages"]
fn home_assistants_client_controls_the_running_player() {
    const STEPS: &[&str] = &[
        "code",
        "paired",
        "linked",
        "linked-again",
        "browsed",
        "many-pages",
        "playing",
        "paused",
        "sought",
        "resumed",
        "next",
        "stale",
        "stopped",
        "viewer",
        "idle",
        "woken",
        "quiet",
        "restarted",
    ];
    const DONE: &str = "CASSIST_PLAYER_LINK_HA_OK";
    let python = std::env::var_os("CASSIST_SYNTHETIC_HA_PYTHON").expect("the client's Python");
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (mut fixture, address) = networked();
    for name in ["1 first", "2 second"] {
        fixture.track(&format!("album/{name}.flac"), LONG);
    }
    for number in 1..=1_000 {
        fixture.track(&format!("many/{number:04}.flac"), LONG);
    }
    fixture.wait("network control", |fixture| {
        fixture.status()["lan"]["state"] == "running"
    });
    let view_only = code(&fixture, &address, &["pair", "--view-only"]);
    let code = code(&fixture, &address, &["pair"]);
    // Dies with this test, like the server.
    let mut client = Command::new("/usr/bin/python3")
        .args(["-ISB", "-c", LAUNCH])
        .arg(std::process::id().to_string())
        .args(["default-children", "", ""])
        .arg(python)
        .args(["-I", "-B"])
        .arg(checkout.join("tools/ha-client/player_link_driver.py"))
        .arg(checkout)
        .env_clear()
        .env("HOME", &fixture.root)
        .env("TMPDIR", &fixture.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Never an argument or in the environment, where others could read it.
    let mut input = client.stdin.take().unwrap();
    write!(input, "{code}\n{address}\n{view_only}\n").unwrap();
    drop(input);
    let mut said = Vec::new();
    for line in BufReader::new(client.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        match line.as_str() {
            "idle" => fixture.accept(&["play", "album"]),
            "quiet" => {
                fixture.wait("tools to end", Fixture::children_gone);
                let (status, log) = fixture.signal_server(Signal::SIGTERM);
                assert!(status.success());
                assert_eq!(log, "identity_key_created\n");
                fixture.start();
            }
            // The first device that used its code, not the first code.
            "restarted" => assert!(fixture.client(&["unpair", "1"]).0),
            _ => {}
        }
        said.push(line);
    }
    let status = client.wait().unwrap();
    // The engine may ask a device to come again later just after it has left.
    let waited = said.extract_if(.., |line| line == "waited").count();
    let expected = [STEPS, &[DONE]].concat();
    if said != expected {
        // Not captured either. The client says only fixed words, and on a failure
        // the kind of the error and its lines.
        let after = said.iter().rfind(|line| STEPS.contains(&line.as_str()));
        let after = after.map_or("none", String::as_str);
        let failed = said.iter().find(|line| line.starts_with("failed "));
        let failed = failed.map_or("ended", String::as_str);
        let mut output = io::stdout().lock();
        writeln!(
            output,
            "CASSIST_PLAYER_LINK_HA_STOPPED after={after} {failed}"
        )
        .unwrap();
        output.flush().unwrap();
    }
    assert_eq!(said, expected);
    assert!(status.success());
    fixture.wait("tools to end", Fixture::children_gone);
    let (status, log) = fixture.signal_server(Signal::SIGTERM);
    assert!(status.success());
    assert_eq!(log, "", "the same key, and nothing to report");
    // Not captured, so that a caller can demand it.
    let mut output = io::stdout().lock();
    writeln!(output, "{DONE} waited={waited}").unwrap();
    output.flush().unwrap();
}
