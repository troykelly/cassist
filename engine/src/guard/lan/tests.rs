// SPDX-License-Identifier: Apache-2.0
use super::super::{fixture::Fixture, protocol::current_user, Scratch};
use super::*;
use nix::errno::Errno;
use rustls::{pki_types::ServerName, ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde_json::{json, Value};
use std::{
    fs::{self, Permissions},
    future::Future,
    io::Read,
    net::{Ipv4Addr, TcpStream},
    os::unix::fs::PermissionsExt,
    sync::atomic::AtomicBool,
};

mod everywhere;

const LONG: Duration = Duration::from_secs(20);
/// Short pauses, and patience that no healthy start here uses up.
const QUICK: Timing = Timing {
    claim: Duration::from_millis(300),
    longer_look: Duration::ZERO,
    first_pause: Duration::from_millis(20),
    longest_pause: Duration::from_millis(100),
    patience: Duration::from_secs(20),
    look_again: Duration::from_millis(20),
    look_at_certificate: Duration::from_millis(20),
    steady: Duration::from_millis(100),
    settled: Duration::from_millis(400),
};
const IMPATIENT: Timing = Timing {
    patience: Duration::from_millis(100),
    ..QUICK
};

/// The real clock, but the test program itself stays as it is.
const FREE: System = System {
    protect: || Ok(()),
    // The test program cannot start itself as a launcher.
    try_limits: |_| Trial::Work,
    try_again: |_, _| Trial::Work,
    ..SYSTEM
};

/// What a full disk, a closed pipe or a reader sees of the log.
#[derive(Clone, Default)]
struct Said(Arc<Mutex<Vec<u8>>>);

impl Write for Said {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Said {
    fn lines(&self) -> Vec<String> {
        let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
        text.lines().map(str::to_owned).collect()
    }
}

struct Closed;

impl Write for Closed {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

/// One computer: its state directory and the listener that systemd holds.
struct Home {
    scratch: Scratch,
    /// The private directory of the socket.
    runtime: Scratch,
    held: TcpListener,
    owner: u32,
    said: Said,
}

impl Home {
    /// Not to be called inside a runtime: finding the user makes one.
    fn new() -> Self {
        let scratch = Scratch::new();
        fs::set_permissions(&scratch.0, Permissions::from_mode(0o700)).unwrap();
        Self {
            scratch,
            runtime: Scratch::new(),
            held: TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
            owner: current_user().unwrap(),
            said: Said::default(),
        }
    }

    fn address(&self) -> SocketAddr {
        self.held.local_addr().unwrap()
    }

    fn origin(&self) -> String {
        format!("https://{}", self.address())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.scratch.0.join(name)
    }

    fn passed(&self) -> Source {
        Source::Passed(self.held.try_clone().unwrap())
    }

    fn lan(&self, source: Source, timing: Timing) -> Arc<Lan> {
        self.logging_to(source, timing, self.said.clone())
    }

    fn logging_to(
        &self,
        source: Source,
        timing: Timing,
        output: impl Write + Send + 'static,
    ) -> Arc<Lan> {
        let state = self.scratch.0.clone();
        let log = Log::start(output);
        Arc::new(Lan::with(source, state, self.owner, timing, FREE, log))
    }

    /// Uses the lock for helpers in `runtime`.
    fn player(&self, runtime: &Path, system: System) -> Lan {
        let (state, log) = (self.scratch.0.clone(), Log::start(self.said.clone()));
        let mut lan = Lan::with(self.passed(), state, self.owner, QUICK, system, log);
        lan.barrier = Some(identity::open_barrier(runtime).unwrap());
        lan
    }

    /// The file that the pairings are saved to.
    fn stored(&self) -> String {
        fs::read_to_string(self.path("pairings/controllers.json")).unwrap()
    }
}

fn audio(device: &str) -> audio::Config {
    audio::Config {
        ffmpeg: "/nonexistent".into(),
        sink: audio::Sink::Card {
            aplay: "/nonexistent".into(),
            device: device.into(),
        },
        helpers: Helpers::default(),
    }
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async { timeout(LONG * 3, work).await.expect("test timed out") })
}

/// The link to a real player with an empty library.
fn link() -> Arc<PlayerLink> {
    // On another thread, because it cannot be made inside a runtime.
    let player = std::thread::spawn(|| Fixture::new().player());
    let runtime = tokio::runtime::Handle::current();
    Arc::new(PlayerLink::new(player.join().unwrap(), runtime))
}

/// Like the player: runs it, and stops it in the same order.
async fn with_running<T>(lan: &Arc<Lan>, work: impl Future<Output = T>) -> T {
    let task = tokio::spawn(Arc::clone(lan).run(link()));
    let result = work.await;
    task.abort();
    let _ = task.await;
    lan.stop(LONG).await;
    result
}

async fn until(what: &str, ready: impl Fn() -> bool) {
    until_within(LONG, what, ready).await;
}

async fn until_within(limit: Duration, what: &str, ready: impl Fn() -> bool) {
    let limit = Instant::now() + limit;
    while !ready() {
        assert!(Instant::now() < limit, "timed out: {what}");
        sleep(Duration::from_millis(5)).await;
    }
}

async fn until_running(lan: &Lan) {
    until("running", || state(lan) == "running").await;
}

async fn until_failed(lan: &Lan, category: &str) {
    until(category, || reason(lan).as_deref() == Some(category)).await;
}

fn state(lan: &Lan) -> String {
    lan.report().unwrap().state
}

fn reason(lan: &Lan) -> Option<String> {
    lan.report().unwrap().reason
}

fn service(lan: &Lan) -> Arc<LocalService> {
    match &*lan.lock() {
        Phase::Running(running) => Arc::clone(&running.service),
        _ => panic!("not running"),
    }
}

/// As the client receives it.
fn seen(response: &Response) -> Value {
    serde_json::to_value(response).unwrap()
}

/// What a device reads from the code, exactly as Home Assistant decodes it.
fn decoded(answer: &Value) -> Value {
    let code = answer["lan"]["pair"]["code"].as_str().unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(code).unwrap()).unwrap()
}

fn grant(answer: &Value) -> String {
    decoded(answer)["grant"].as_str().unwrap().to_owned()
}

/// A connection of a device that trusts this player's key.
fn connect(home: &Home) -> StreamOwned<ClientConnection, TcpStream> {
    let leaf = fs::read(home.path("identity/certificate.der")).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(leaf.into()).unwrap();
    #[allow(deprecated, reason = "match the service's classical provider")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from("127.0.0.1").unwrap();
    let client = ClientConnection::new(Arc::new(config), name).unwrap();
    let socket = TcpStream::connect(home.address()).unwrap();
    socket.set_read_timeout(Some(LONG)).unwrap();
    StreamOwned::new(client, socket)
}

/// Opens the app socket, and tells whether the reply confirms the player.
fn is_echoed(home: &Home, token: &str) -> bool {
    let mut tls = connect(home);
    let host = home.address();
    let text = format!(
        "GET /v1/app HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Protocol: cassist.app.v1\r\nCassist-Local-Player: 1\r\n\
         Authorization: Bearer {token}\r\n\r\n"
    );
    tls.write_all(text.as_bytes()).unwrap();
    let mut reply = Vec::new();
    while !reply.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        tls.read_exact(&mut byte).unwrap();
        reply.push(byte[0]);
    }
    let reply = String::from_utf8(reply).unwrap().to_ascii_lowercase();
    assert!(reply.starts_with("http/1.1 101 "), "{reply}");
    reply.contains("\r\ncassist-local-player: 1\r\n")
}

/// One request over real TLS.
fn request(home: &Home, text: &str) -> (u16, String) {
    let mut tls = connect(home);
    tls.write_all(text.as_bytes()).unwrap();
    let mut response = String::new();
    tls.read_to_string(&mut response).unwrap();
    let status = response.split(' ').nth(1).unwrap().parse().unwrap();
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    (status, body.to_owned())
}

fn redeem_text(home: &Home, grant: &str) -> String {
    let nonce = URL_SAFE_NO_PAD.encode([7; 32]);
    pairing_text(home, &json!({"grant": grant, "retryNonce": nonce}))
}

fn pairing_text(home: &Home, body: &Value) -> String {
    let body = body.to_string();
    format!(
        "POST /v1/pairing HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        home.address(),
        body.len()
    )
}

/// Pairs a device with a new code, and returns its token.
fn pair_device(home: &Home, lan: &Lan, right: Permission) -> String {
    let answer = seen(&lan.pair(right));
    let (status, body) = request(home, &redeem_text(home, &grant(&answer)));
    assert_eq!(status, 201, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    body["accessToken"].as_str().unwrap().to_owned()
}

/// 200 if the device is still paired, else 401.
fn ask(home: &Home, token: &str) -> u16 {
    let host = home.address();
    let text = format!(
        "GET /v1/capabilities HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\n\r\n"
    );
    request(home, &text).0
}

/// Whether a connection is closed at once, without a word.
fn is_turned_away(home: &Home) -> bool {
    let mut socket = TcpStream::connect(home.address()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut byte = [0];
    match socket.read(&mut byte) {
        Ok(read) => read == 0,
        Err(error) => error.kind() == io::ErrorKind::ConnectionReset,
    }
}

/// Runs what waits for the network, while the player goes on.
async fn aside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    on_a_thread(work).await.expect("a device failed")
}

async fn paired_device(home: &Arc<Home>, lan: &Arc<Lan>, right: Permission) -> String {
    let (home, lan) = (Arc::clone(home), Arc::clone(lan));
    aside(move || pair_device(&home, &lan, right)).await
}

async fn asked(home: &Arc<Home>, token: &str) -> u16 {
    let (home, token) = (Arc::clone(home), token.to_owned());
    aside(move || ask(&home, &token)).await
}

async fn turned_away(home: &Arc<Home>) -> bool {
    let home = Arc::clone(home);
    aside(move || is_turned_away(&home)).await
}

fn removal(number: Option<u32>, found: bool, saved: &str) -> Value {
    let mut answer = json!({"found": found, "saved": saved});
    if let Some(number) = number {
        answer["number"] = number.into();
    }
    json!({"lan": {"unpair": answer}})
}

fn numbers(lan: &Lan) -> Vec<u64> {
    let answer = seen(&lan.list(false));
    let pairings = answer["lan"]["paired"]["pairings"].as_array().unwrap();
    let number = |entry: &Value| entry["number"].as_u64().unwrap();
    pairings.iter().map(number).collect()
}

fn health(lan: &Lan) -> Value {
    seen(&lan.list(false))["lan"]["paired"]["health"].clone()
}

#[test]
fn a_code_pairs_one_device_that_stays_paired_after_a_restart() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        assert_eq!(state(&lan), "starting");
        assert_eq!(
            seen(&lan.pair(Permission::Control)),
            json!({"error": "lan_starting"})
        );
        let token = with_running(&lan, async {
            until_running(&lan).await;
            let answer = seen(&lan.pair(Permission::Control));
            let pair = &answer["lan"]["pair"];
            assert_eq!(pair["address"], home.origin());
            assert_eq!(pair["expiresInSeconds"], 300);
            assert_eq!(pair["newKey"], true);
            assert_eq!(pair["clockWarning"], false);
            // The address, the key and the grant. Above all, no nonce.
            let envelope = decoded(&answer);
            let mut fields: Vec<_> = envelope.as_object().unwrap().keys().collect();
            fields.sort();
            assert_eq!(fields, ["grant", "origin", "spkiSha256", "version"]);
            assert_eq!(envelope["origin"], pair["address"]);

            let first = paired_device(&home, &lan, Permission::Control).await;
            let second = paired_device(&home, &lan, Permission::Read).await;
            assert_ne!(first, second);
            let list = seen(&lan.list(false));
            let list = &list["lan"]["paired"];
            assert_eq!(list["health"], json!([]));
            let shown = |index: usize| {
                let entry = &list["pairings"][index];
                (&entry["number"], &entry["right"], &entry["latestCode"])
            };
            assert_eq!(shown(0), (&json!(2), &json!("view"), &json!(true)));
            assert_eq!(shown(1), (&json!(1), &json!("control"), &json!(false)));
            assert_eq!(
                seen(&lan.pair(Permission::Control))["lan"]["pair"]["newKey"],
                false
            );
            // The last code is unused now, so it belongs to none of them.
            let list = seen(&lan.list(false));
            assert_eq!(list["lan"]["paired"]["pairings"][0]["latestCode"], false);
            first
        })
        .await;
        assert!(lan.report().is_none());
        assert_eq!(seen(&lan.list(false)), json!({"error": "shutting_down"}));

        let again = home.lan(home.passed(), QUICK);
        with_running(&again, async {
            until_running(&again).await;
            assert_eq!(asked(&home, &token).await, 200);
            assert_eq!(numbers(&again), [2, 1]);
            assert_eq!(
                seen(&again.pair(Permission::Control))["lan"]["pair"]["newKey"],
                false
            );
        })
        .await;
    });
    // The key was new only once, and no secret is in the log.
    assert_eq!(home.said.lines(), ["identity_key_created"]);
}

/// The device asks for the player over TLS, and the service confirms that. No test
/// has the refusal of `pair`: a service here always gets a player, and only
/// `offers_player`, which `pair` asks, is also tested without one.
#[test]
fn gives_out_a_code_only_if_devices_can_use_the_player() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            let token = paired_device(&home, &lan, Permission::Control).await;
            let answer = seen(&lan.pair(Permission::Control));
            assert!(answer["lan"]["pair"].is_object());
            let device = Arc::clone(&home);
            let echoed = aside(move || is_echoed(&device, &token)).await;
            assert!(echoed);
        })
        .await;
    });
}

#[test]
fn a_code_is_held_without_a_growing_buffer() {
    let home = Home::new();
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            let answer = serde_json::to_vec(&lan.pair(Permission::Read)).unwrap();
            assert!(answer.len() < super::super::server::ANSWER_ROOM / 2);
        })
        .await;
    });
}

#[test]
fn unpairing_ends_access_and_can_be_repeated() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            let tokens = [
                paired_device(&home, &lan, Permission::Control).await,
                paired_device(&home, &lan, Permission::Control).await,
            ];
            assert_eq!(
                seen(&lan.unpair("1").await),
                removal(Some(1), true, "saved")
            );
            assert_eq!(asked(&home, &tokens[0]).await, 401);
            assert_eq!(asked(&home, &tokens[1]).await, 200);
            assert_eq!(numbers(&lan), [2]);
            // Twice does no harm, and saves again.
            assert_eq!(
                seen(&lan.unpair("1").await),
                removal(Some(1), false, "saved")
            );
            // Never given to anybody, so nothing is claimed about these.
            for unknown in ["0", "3", "4294967295", "4294967296", "9999999999"] {
                assert_eq!(
                    seen(&lan.unpair(unknown).await),
                    removal(None, false, "removed_before"),
                    "{unknown}"
                );
            }
            for wrong in ["", "-1", "1 ", "one", "12345678901", "+2"] {
                let refused = json!({"error": "malformed_request"});
                assert_eq!(seen(&lan.unpair(wrong).await), refused, "{wrong}");
            }
            assert_eq!(numbers(&lan), [2]);

            let id = service(&lan).paired_controllers().unwrap()[0].grant_id;
            assert!(home.stored().contains(&id.wire()));
            let removed = seen(&lan.unpair(&id.wire()).await);
            assert_eq!(removed, removal(Some(2), true, "saved"));
            assert!(!home.stored().contains(&id.wire()));
            let removed = seen(&lan.unpair(&id.wire()).await);
            assert_eq!(removed, removal(None, false, "saved"));
            assert_eq!(asked(&home, &tokens[1]).await, 401);
            // Its number is not given to the next one.
            paired_device(&home, &lan, Permission::Control).await;
            assert_eq!(numbers(&lan), [3]);
        })
        .await;
    });
}

#[test]
fn a_hanging_disk_delays_neither_answers_nor_other_commands() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            let token = paired_device(&home, &lan, Permission::Control).await;
            let held = service(&lan).hang_disk();
            let begun = Instant::now();
            let (removed, ()) = tokio::join!(lan.unpair("1"), async {
                sleep(Duration::from_millis(50)).await;
                assert_eq!(numbers(&lan), [0_u64; 0]);
                assert_eq!(state(&lan), "running");
                assert!(seen(&lan.pair(Permission::Control))["lan"]["pair"].is_object());
            });
            assert_eq!(seen(&removed), removal(Some(1), true, "still_saving"));
            assert!(begun.elapsed() < super::super::protocol::COMMAND_LIMIT);
            assert_eq!(health(&lan), json!(["unsaved_removal"]));
            assert_eq!(asked(&home, &token).await, 401);
            // No save runs, but the removal still waits.
            let list = seen(&lan.paired().await);
            let expected = json!(["unsaved_removal", "storage_slow"]);
            assert_eq!(list["lan"]["paired"]["health"], expected);
            drop(held);
            let repeated = seen(&lan.unpair("1").await);
            assert_eq!(repeated, removal(Some(1), false, "saved"));
            assert_eq!(health(&lan), json!([]));
        })
        .await;
    });
}

/// The file system refuses the new file, as it would without any space.
#[test]
fn a_removal_that_was_not_saved_says_so_until_it_is() {
    let home = Arc::new(Home::new());
    let token = block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            let token = paired_device(&home, &lan, Permission::Control).await;
            let folder = home.path("pairings");
            let obstacle = folder.join("controllers.json.tmp");
            fs::create_dir(&obstacle).unwrap();
            let removed = seen(&lan.unpair("1").await);
            assert_eq!(removed, removal(Some(1), true, "not_saved"));
            assert_eq!(health(&lan), json!(["unsaved_removal", "save_failed"]));
            assert_eq!(asked(&home, &token).await, 401);
            let repeated = seen(&lan.unpair("1").await);
            assert_eq!(repeated, removal(Some(1), false, "not_saved"));
            fs::remove_dir(&obstacle).unwrap();
            let repeated = seen(&lan.unpair("1").await);
            assert_eq!(repeated, removal(Some(1), false, "saved"));
            assert_eq!(health(&lan), json!([]));

            // Saved, but where no restart will look.
            fs::rename(&folder, home.path("moved")).unwrap();
            fs::create_dir(&folder).unwrap();
            let repeated = seen(&lan.unpair("1").await);
            assert_eq!(repeated, removal(Some(1), false, "directory_replaced"));
            fs::remove_dir(&folder).unwrap();
            fs::rename(home.path("moved"), &folder).unwrap();
            token
        })
        .await
    });
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            assert_eq!(asked(&home, &token).await, 401);
            // The number is known after a restart too.
            let repeated = seen(&lan.unpair("1").await);
            assert_eq!(repeated, removal(Some(1), false, "saved"));
        })
        .await;
    });
}

#[test]
fn a_device_says_its_name_and_a_wrong_code_is_never_a_wrong_request() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            let grant = grant(&seen(&lan.pair(Permission::Setup)));
            let nonce = URL_SAFE_NO_PAD.encode([7; 32]);
            let sent = async |body: Value| {
                let home = Arc::clone(&home);
                aside(move || request(&home, &pairing_text(&home, &body))).await
            };
            // The last character carries two bits that must not be set.
            let spare = format!("{}B", &grant[..42]);
            let short = &grant[..42];
            let long = format!("{grant}A");
            let foreign = format!("{}!", &grant[..42]);
            let other = URL_SAFE_NO_PAD.encode([8; 32]);
            for wrong in ["", short, &long, &foreign, &spare, &other] {
                let (status, body) = sent(json!({"grant": wrong, "retryNonce": nonce})).await;
                assert_eq!(status, 403, "{body}");
                assert!(body.contains("invalid_pairing_grant"));
            }
            // These are wrong in themselves, and are refused before the code is used.
            for wrong in [
                json!({"grant": 1, "retryNonce": nonce}),
                json!({"grant": grant, "retryNonce": "x"}),
                json!({"grant": grant, "retryNonce": nonce, "name": 1}),
                json!({"grant": grant, "retryNonce": nonce, "claims": ["app"]}),
                json!({"grant": grant, "retryNonce": nonce, "right": "setup"}),
            ] {
                assert_eq!(sent(wrong).await.0, 400);
            }
            let name = format!("Synthetic\n{}", "\"".repeat(200));
            let (status, body) = sent(
                json!({"grant": grant, "retryNonce": nonce, "name": name, "claims": "new word"}),
            )
            .await;
            assert_eq!(status, 201, "{body}");
            let body: Value = serde_json::from_str(&body).unwrap();
            // Clients of this version know no other word.
            assert_eq!(body["permission"], "control");
            assert_eq!(body["right"], "setup");
            let entry = || seen(&lan.list(false))["lan"]["paired"]["pairings"][0].clone();
            let shown = entry();
            assert_eq!(shown["name"], format!("Synthetic{}", "\"".repeat(119)));
            assert_eq!(shown["claims"], "other");
            assert_eq!(
                (&shown["right"], &shown["used"]),
                (&json!("setup"), &json!(false))
            );
            let token = body["accessToken"].as_str().unwrap();
            assert_eq!(asked(&home, token).await, 200);
            assert_eq!(entry()["used"], true);
        })
        .await;
    });
}

#[test]
fn refuses_a_code_when_every_place_is_taken() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            for _ in 0..MAX_PAIRINGS {
                paired_device(&home, &lan, Permission::Control).await;
            }
            let full = json!({"error": "pairing_no_place"});
            assert_eq!(seen(&lan.pair(Permission::Control)), full);
            // A browser that is paired already takes its own place.
            let made = seen(&lan.pair_browser(Permission::Control, false));
            assert_eq!(made["lan"]["pairbrowser"]["full"], true);
            assert_eq!(lan.access().unwrap_err(), AccessTrouble::Full);
            assert_eq!(health(&lan), json!(["pairing_no_place"]));
            let answer = serde_json::to_vec(&lan.list(false)).unwrap();
            assert!((answer.len() as u64) < super::super::protocol::MAX_RESPONSE / 2);
            assert_eq!(
                seen(&lan.unpair("7").await),
                removal(Some(7), true, "saved")
            );
            assert!(seen(&lan.pair(Permission::Control))["lan"]["pair"].is_object());
            assert_eq!(health(&lan), json!([]));
        })
        .await;
    });
}

#[test]
fn a_service_that_ends_by_itself_starts_again_with_its_pairings() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            let token = paired_device(&home, &lan, Permission::Control).await;
            // Without keeping it, or it could not be shut down.
            service(&lan).fail_soon();
            until("the end of the first one", || {
                home.said.lines().contains(&SERVICE_ENDED.to_owned())
            })
            .await;
            until_running(&lan).await;
            // Nobody else accepts: every connection reaches the new service.
            for _ in 0..8 {
                assert_eq!(asked(&home, &token).await, 200);
                sleep(Duration::from_millis(50)).await;
            }
            let list = seen(&lan.list(false));
            // Also what the player remembers beside the store.
            assert_eq!(list["lan"]["paired"]["pairings"][0]["latestCode"], true);
        })
        .await;
    });
    let said = home.said.lines();
    let expected = ["identity_key_created", SERVICE_ENDED, "lan_service_failed"];
    assert_eq!(said, expected);
}

#[test]
fn turns_clients_away_while_the_owner_is_needed() {
    let home = Arc::new(Home::new());
    fs::create_dir(home.path("identity")).unwrap();
    fs::set_permissions(home.path("identity"), Permissions::from_mode(0o755)).unwrap();
    fs::write(home.path("identity/other"), "").unwrap();
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_failed(&lan, "identity_unsafe_directory").await;
            let begun = std::time::Instant::now();
            for _ in 0..5 {
                assert!(turned_away(&home).await);
            }
            assert!(begun.elapsed() >= TURN_AWAY_PAUSE * 4);
            assert!(TURN_AWAY_PAUSE * 32 > Duration::from_secs(1));
            let failed = json!({"error": "lan_failed", "reason": "identity_unsafe_directory"});
            assert_eq!(seen(&lan.pair(Permission::Control)), failed);
            assert_eq!(seen(&lan.list(false)), failed);
            assert_eq!(seen(&lan.unpair("1").await), failed);
            let report = lan.report().unwrap();
            assert_eq!(report.address, Some(home.origin()));
        })
        .await;
    });
    // Not tried again, and said once.
    assert_eq!(home.said.lines(), ["identity_unsafe_directory"]);
    assert!(!home.path("identity/key.der").exists());
}

#[test]
fn waits_for_an_earlier_player_without_calling_that_a_failure() {
    for (timing, shown) in [(QUICK, "starting"), (IMPATIENT, "failed")] {
        let home = Arc::new(Home::new());
        let earlier = unclaimed(&home.scratch.0, home.owner).unwrap();
        block_on(async {
            let lan = home.lan(home.passed(), timing);
            with_running(&lan, async {
                if shown == "failed" {
                    until_failed(&lan, IDENTITY_IN_USE).await;
                } else {
                    sleep(Duration::from_millis(400)).await;
                    assert_eq!((state(&lan).as_str(), reason(&lan)), (shown, None));
                }
                assert!(turned_away(&home).await);
                drop(earlier);
                until_running(&lan).await;
            })
            .await;
        });
        let said = home.said.lines();
        assert_eq!(
            said.contains(&IDENTITY_IN_USE.to_owned()),
            shown == "failed"
        );
    }
}

/// As the player starts it. The service can start again without the folder being
/// opened again.
#[test]
fn a_claimed_state_folder_stays_closed_while_the_service_runs() {
    let home = Arc::new(Home::new());
    let mode = || fs::metadata(&home.scratch.0).unwrap().permissions().mode() & 0o7777;
    block_on(async {
        let runtime = &home.runtime.0;
        let lan = Arc::new(home.player(runtime, FREE));
        let helpers = lan.claim(&audio("plughw:0")).await;
        assert!(helpers.limits.apply());
        assert_eq!(count(&helpers), 2);
        assert_eq!(mode(), 0o400);
        with_running(&lan, async {
            until_running(&lan).await;
            let pair = seen(&lan.pair(Permission::Control));
            assert!(pair["lan"]["pair"].is_object());
            // Nothing is paired, but this saves and then looks at the folder.
            let id = "A".repeat(22);
            let removed = seen(&lan.unpair(&id).await);
            assert_eq!(removed["lan"]["unpair"]["saved"], "saved");
            assert_eq!(mode(), 0o400);
            // Somebody opens it. Closing it again does not help any more.
            fs::set_permissions(&home.scratch.0, Permissions::from_mode(0o700)).unwrap();
            until_failed(&lan, STATE_OPENED).await;
            fs::set_permissions(&home.scratch.0, Permissions::from_mode(0o400)).unwrap();
            sleep(QUICK.longest_pause * 2).await;
            assert_eq!(reason(&lan).as_deref(), Some(STATE_OPENED));
        })
        .await;
        // Another one has to wait, and then gives up without opening it.
        let second = home.player(runtime, FREE);
        let held = lan.folder().unwrap();
        let limited = second.claim(&audio("plughw:0")).await;
        // Its helpers keep the next one out all the same.
        assert!(limited.limits.apply());
        assert_eq!(count(&limited), 2);
        assert_eq!(claim_failure(&second), Some(STATE_NOT_READY));
        assert_eq!(mode(), 0o400);
        drop(held);

        // Without limits for the helpers, the folder is left alone.
        let system = System {
            try_limits: |_| Trial::NotPossible,
            ..FREE
        };
        let third = home.player(runtime, system);
        let unlimited = third.claim(&audio("plughw:0")).await;
        assert!(!unlimited.limits.apply());
        assert_eq!(count(&unlimited), 2);
        assert_eq!(claim_failure(&third), Some(HELPERS_NOT_PROTECTED));
        // The lock lasts as long as a helper holds the lifeline.
        drop((lan, second, third, limited, unlimited));
        let folder = || unclaimed(&home.scratch.0, home.owner).map(drop);
        assert_eq!(folder(), Err(IDENTITY_IN_USE));
        drop(helpers);

        // Now it is free, and each of these keeps it shut and locked for its helpers.
        for (try_limits, device, category) in [
            (
                (|_| Trial::NotPossible) as fn(&Path) -> Trial,
                "plughw:0",
                HELPERS_NOT_PROTECTED,
            ),
            (|_| Trial::Work, "default", SOUND_NOT_DIRECT),
        ] {
            let system = System { try_limits, ..FREE };
            let lan = home.player(runtime, system);
            let helpers = lan.claim(&audio(device)).await;
            assert_eq!(count(&helpers), 2);
            assert_eq!(helpers.limits.apply(), category == SOUND_NOT_DIRECT);
            assert_eq!(claim_failure(&lan), Some(category));
            assert_eq!(folder(), Err(IDENTITY_IN_USE));
            assert_eq!(mode(), 0o400);
        }
        // A program that another test is starting can have a copy for a moment.
        until_within(Duration::from_secs(1), "a free folder", || {
            folder() == Ok(())
        })
        .await;
    });
}

/// How many locks the helpers get that start now.
fn count(helpers: &Helpers) -> usize {
    helpers.lifelines.lock().unwrap().len()
}

/// What a claim that failed says, or `None`.
fn claim_failure(lan: &Lan) -> Option<&'static str> {
    lan.claimed().unwrap().err()
}

/// An old helper holds the lock, so the second player cannot open the folder. The
/// old helper ends, and one of the second player stays. Each player has another
/// runtime folder here, so only the lock of the state folder can tell.
#[test]
fn a_helper_of_a_player_without_the_folder_keeps_the_next_one_out() {
    let home = Home::new();
    let runtimes = [(); 4].map(|()| Scratch::new());
    let players = runtimes
        .each_ref()
        .map(|runtime| home.player(&runtime.0, FREE));
    let device = audio("plughw:0");
    block_on(async {
        let [first, second, third, fourth] = players;
        let old = first.claim(&device).await;
        assert_eq!(claim_failure(&first), None);
        drop(first);
        let stays = second.claim(&device).await;
        assert_eq!(claim_failure(&second), Some(STATE_NOT_READY));
        drop((old, second));
        let refused = third.claim(&device).await;
        assert_eq!(claim_failure(&third), Some(STATE_NOT_READY));
        drop((stays, third, refused));
        fourth.claim(&device).await;
        assert_eq!(claim_failure(&fourth), None);
    });
}

/// The second player gets nothing from the state folder in time, not even its
/// lock. Its helper stays, and only the lock in the runtime folder can tell.
#[test]
fn a_helper_of_a_player_with_a_slow_disk_keeps_the_next_one_out() {
    static HANGS: AtomicBool = AtomicBool::new(true);
    let home = Home::new();
    let hang = System {
        try_limits: |_| {
            while HANGS.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Trial::Work
        },
        ..FREE
    };
    let device = audio("plughw:0");
    block_on(async {
        let runtime = &home.runtime.0;
        let slow = home.player(runtime, hang);
        let stays = slow.claim(&device).await;
        assert_eq!(claim_failure(&slow), Some(STATE_NOT_READY));
        assert_eq!(count(&stays), 1);
        drop(slow);
        // Nobody has the lock of the folder itself.
        until_within(Duration::from_secs(1), "a free folder", || {
            unclaimed(&home.scratch.0, home.owner).is_ok()
        })
        .await;
        let next = home.player(runtime, FREE);
        let refused = next.claim(&device).await;
        assert_eq!(claim_failure(&next), Some(STATE_NOT_READY));
        // The thread that hangs has the locks of its player too. In a real player,
        // it ends with the process at the latest.
        let locks = Arc::downgrade(&stays.lifelines);
        drop((stays, next, refused));
        assert_eq!(locks.strong_count(), 1);
        HANGS.store(false, Ordering::Relaxed);
        until("the end of the slow start", || locks.strong_count() == 0).await;
        HANGS.store(true, Ordering::Relaxed);
        let last = home.player(runtime, FREE);
        last.claim(&device).await;
        assert_eq!(claim_failure(&last), None);
        drop(last);

        // The disk answers after the music has begun. The helpers from then on
        // have the lock of the folder too, whatever the runtime folder is.
        let late = home.player(runtime, hang);
        let helpers = late.claim(&device).await;
        assert_eq!(count(&helpers), 1);
        HANGS.store(false, Ordering::Relaxed);
        until("the late lock", || count(&helpers) == 2).await;
        let elsewhere = Scratch::new();
        let next = home.player(&elsewhere.0, FREE);
        next.claim(&device).await;
        assert_eq!(claim_failure(&next), Some(STATE_NOT_READY));
    });
}

/// The way of a real player: it claims the folder, closes it and runs the service.
#[test]
fn a_start_removes_half_a_key_that_a_crash_left() {
    let home = Arc::new(Home::new());
    let mode = |path: &Path, mode| {
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    };
    let left = home.path("identity/new.tmp");
    block_on(async {
        let mut key = None;
        // The first start makes everything, and the second one nothing.
        for is_left in [false, true] {
            if is_left {
                fs::write(&left, "half a key").unwrap();
                mode(&left, 0o600);
            }
            let lan = Arc::new(home.player(&home.runtime.0, FREE));
            let helpers = lan.claim(&audio("plughw:0")).await;
            assert_eq!(claim_failure(&lan), None);
            with_running(&lan, until_running(&lan)).await;
            drop((helpers, lan));
            mode(&home.scratch.0, 0o700);
            assert!(!left.exists());
            let found = fs::read(home.path("identity/key.der")).unwrap();
            assert_eq!(*key.get_or_insert_with(|| found.clone()), found);
        }
    });
}

/// A trial can fail because the computer is busy, or because a helper that is left
/// uses up what `ffmpeg` needs. That must never take the limits away.
#[test]
fn a_trial_that_fails_keeps_the_limits_and_network_control_off() {
    let home = Home::new();
    let unclear = System {
        try_limits: |_| Trial::Unclear,
        ..FREE
    };
    let unprotected = System {
        protect: || Err(Errno::EPERM),
        ..FREE
    };
    block_on(async {
        for (system, failure) in [(unclear, HELPERS_UNCLEAR), (unprotected, NOT_PROTECTED)] {
            let lan = Arc::new(home.player(&home.runtime.0, system));
            let helpers = lan.claim(&audio("plughw:0")).await;
            assert_eq!(count(&helpers), 2);
            with_running(&lan, async {
                until_failed(&lan, failure).await;
                sleep(QUICK.longest_pause * 2).await;
                assert!(helpers.limits.apply());
            })
            .await;
        }
    });
    assert!(!home.path("identity").exists());
}

/// The folder is opened at the start or never, so that nothing opens it beside a helper.
#[test]
fn a_trial_that_takes_too_long_is_tried_again_while_the_folder_stays_closed() {
    static SLOW: AtomicBool = AtomicBool::new(true);
    let home = Home::new();
    let slow = System {
        try_limits: |_| Trial::Slow,
        try_again: |_, _| match SLOW.load(Ordering::Relaxed) {
            true => Trial::Slow,
            false => Trial::Work,
        },
        ..FREE
    };
    let mode = || fs::metadata(&home.scratch.0).unwrap().permissions().mode() & 0o7777;
    block_on(async {
        let lan = Arc::new(home.player(&home.runtime.0, slow));
        let helpers = lan.claim(&audio("plughw:0")).await;
        assert_eq!(claim_failure(&lan), None);
        assert_eq!((count(&helpers), mode()), (2, 0o400));
        let key = || lan.folder().unwrap().export().is_ok();
        with_running(&lan, async {
            until_failed(&lan, HELPERS_SLOW).await;
            sleep(QUICK.longest_pause * 3).await;
            assert_eq!(reason(&lan).as_deref(), Some(HELPERS_SLOW));
            assert!(helpers.limits.apply());
            assert!(!key());
            SLOW.store(false, Ordering::Relaxed);
            until_running(&lan).await;
            assert!(key());
            assert!(helpers.limits.apply());
            assert_eq!(mode(), 0o400);
        })
        .await;
    });
    // Said once, although it was tried often.
    let said = home.said.lines();
    assert_eq!(said, [HELPERS_SLOW, "identity_key_created"]);
}

/// The limits do not go either, as they could at the start.
#[test]
fn a_later_trial_that_fails_is_the_last_one() {
    static TRIALS: AtomicU32 = AtomicU32::new(0);
    let not_possible = System {
        try_limits: |_| Trial::Slow,
        try_again: |_, _| {
            TRIALS.fetch_add(1, Ordering::Relaxed);
            Trial::NotPossible
        },
        ..FREE
    };
    let unclear = System {
        try_again: |_, _| {
            TRIALS.fetch_add(1, Ordering::Relaxed);
            Trial::Unclear
        },
        ..not_possible
    };
    for system in [not_possible, unclear] {
        let home = Home::new();
        TRIALS.store(0, Ordering::Relaxed);
        block_on(async {
            let lan = Arc::new(home.player(&home.runtime.0, system));
            let helpers = lan.claim(&audio("plughw:0")).await;
            with_running(&lan, async {
                until_failed(&lan, HELPERS_UNCLEAR).await;
                sleep(QUICK.longest_pause * 2).await;
                assert_eq!(reason(&lan).as_deref(), Some(HELPERS_UNCLEAR));
            })
            .await;
            assert_eq!(TRIALS.load(Ordering::Relaxed), 1);
            assert!(helpers.limits.apply());
            // The folder is let go, but the locks for the helpers are not.
            assert_eq!(claim_failure(&lan), Some(HELPERS_UNCLEAR));
            assert_eq!(count(&helpers), 2);
            assert!(unclaimed(&home.scratch.0, home.owner).is_err());
        });
    }
}

/// It begins only when no track is being opened, and ends with the player.
#[test]
fn a_later_trial_leaves_the_music_alone_and_ends_with_the_player() {
    static BEGUN: AtomicU32 = AtomicU32::new(0);
    static ENDED: AtomicU32 = AtomicU32::new(0);
    let home = Home::new();
    let system = System {
        try_limits: |_| Trial::Slow,
        try_again: |_, give_up| {
            BEGUN.fetch_add(1, Ordering::SeqCst);
            while !give_up() {
                std::thread::sleep(Duration::from_millis(1));
            }
            ENDED.fetch_add(1, Ordering::SeqCst);
            Trial::Slow
        },
        ..FREE
    };
    let counts = || (BEGUN.load(Ordering::SeqCst), ENDED.load(Ordering::SeqCst));
    block_on(async {
        let lan = Arc::new(home.player(&home.runtime.0, system));
        let helpers = lan.claim(&audio("plughw:0")).await;
        let opening = |is_so| helpers.limits.opening.store(is_so, Ordering::Relaxed);
        opening(true);
        with_running(&lan, async {
            until_failed(&lan, HELPERS_SLOW).await;
            sleep(QUICK.longest_pause * 3).await;
            assert_eq!(counts(), (0, 0));
            opening(false);
            until("a trial", || counts() == (1, 0)).await;
            opening(true);
            until("its end", || counts() == (1, 1)).await;
            opening(false);
            until("another trial", || counts() == (2, 1)).await;
        })
        .await;
        until("the end with the player", || counts() == (2, 2)).await;
    });
}

/// Network control is off, but its key is still there.
fn without_network_control(home: &Home, system: System) -> Lan {
    let mut lan = home.player(&home.runtime.0, system);
    lan.source = Source::Unusable(OFF);
    lan
}

/// What `status` says, if network control is off.
fn off_reason(lan: &Lan, device: &str, helpers: Helpers) -> Option<String> {
    let audio = audio::Config {
        helpers,
        ..audio(device)
    };
    let report = lan.off(&audio).unwrap().report()?;
    assert_eq!(report.state, "off");
    report.reason
}

#[test]
fn the_locks_and_limits_stay_when_only_they_were_wanted() {
    let home = Home::new();
    fs::create_dir(home.path("identity")).unwrap();
    fs::write(home.path("identity/key.der"), "synthetic").unwrap();
    let is_locked = |path: &Path| fs::File::open(path).unwrap().try_lock().is_err();
    let places = [home.scratch.0.clone(), home.runtime.0.join("helpers")];
    block_on(async {
        let lan = without_network_control(&home, FREE);
        let helpers = lan.claim(&audio("plughw:0")).await;
        assert_eq!(claim_failure(&lan), Some(OFF));
        drop(lan);
        assert!(helpers.limits.apply());
        assert_eq!(count(&helpers), 2);
        assert!(places.iter().all(|place| is_locked(place)));
        let mode = fs::metadata(&home.scratch.0).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o400);
        drop(helpers);
        // A program that another test is starting can have a copy for a moment.
        until_within(Duration::from_secs(1), "free places", || {
            !places.iter().any(|place| is_locked(place))
        })
        .await;
    });
}

/// Nobody can look at a name that is too long, so nobody can tell whether a key lies
/// open there. With network control, that keeps the music from playing.
#[test]
fn an_open_key_is_told_but_keeps_no_music_from_playing_without_network_control() {
    let home = Home::new();
    let never = System {
        try_limits: |_| Trial::NotPossible,
        ..FREE
    };
    block_on(async {
        for (system, device, is_limited, expected) in [
            (never, "plughw:0", false, "state_directory_not_closed"),
            (FREE, "default", true, "state_directory_not_closed"),
            (FREE, "plughw:0", true, "state_directory_not_closed"),
        ] {
            let mut lan = without_network_control(&home, system);
            lan.state = home.path(&"x".repeat(300));
            let helpers = lan.claim(&audio(device)).await;
            assert_eq!(helpers.limits.apply(), is_limited, "{expected}");
            let reason = off_reason(&lan, device, helpers);
            assert_eq!(reason.as_deref(), Some(expected));
        }
        let mut lan = home.player(&home.runtime.0, never);
        lan.state = home.path(&"x".repeat(300));
        let helpers = lan.claim(&audio("plughw:0")).await;
        assert!(helpers.limits.apply());
        assert!(lan.off(&audio("plughw:0")).is_none());

        // Nothing lies open here, as there is no key.
        for (system, device, expected) in [
            (FREE, "plughw:0", None),
            (FREE, "default", Some(SOUND_NOT_DIRECT)),
            (never, "plughw:0", Some(HELPERS_NOT_PROTECTED)),
            (never, "default", Some(HELPERS_NOT_PROTECTED)),
        ] {
            let lan = without_network_control(&home, system);
            let helpers = lan.claim(&audio(device)).await;
            assert_eq!(off_reason(&lan, device, helpers).as_deref(), expected);
        }
    });
}

/// The music does not wait for it any longer, but nobody knows whether the key lies open.
#[test]
fn a_start_that_takes_too_long_is_told_without_network_control() {
    static HANGS: AtomicBool = AtomicBool::new(true);
    let home = Home::new();
    let hang = System {
        try_limits: |_| {
            while HANGS.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Trial::Work
        },
        ..FREE
    };
    block_on(async {
        let lan = without_network_control(&home, hang);
        let helpers = lan.claim(&audio("plughw:0")).await;
        assert!(helpers.limits.apply());
        let locks = Arc::downgrade(&helpers.lifelines);
        let reason = off_reason(&lan, "plughw:0", helpers);
        assert_eq!(reason.as_deref(), Some(STATE_NOT_READY));
        HANGS.store(false, Ordering::Relaxed);
        until("the end of the slow start", || locks.strong_count() == 0).await;
    });
}

/// Every way in which that can come about.
#[test]
fn a_folder_that_may_be_open_is_told_without_network_control() {
    let home = Home::new();
    for (category, is_told) in [
        (OFF, false),
        (HELPERS_UNCLEAR, false),
        (NOT_PROTECTED, false),
        (STATE_NOT_READY, true),
        (UNAVAILABLE, true),
    ] {
        let lan = without_network_control(&home, FREE);
        *lock(&lan.claimed) = Some(Err(category));
        let helpers = Helpers::default();
        helpers.limits.wanted.store(true, Ordering::SeqCst);
        let reason = off_reason(&lan, "plughw:0", helpers);
        assert_eq!(reason.as_deref(), is_told.then_some(category), "{category}");
    }
}

/// The only case in which `ffmpeg` keeps limits that do not work.
#[test]
fn a_key_that_lies_open_keeps_the_limits() {
    let home = Home::new();
    let system = System {
        try_limits: |_| Trial::NotPossible,
        ..FREE
    };
    block_on(async {
        let lan = home.player(&home.runtime.0, system);
        let helpers = lan.claim(&audio("plughw:0")).await;
        assert!(!helpers.limits.apply());
        // Whatever else went wrong, this matters more.
        lan.fail(STATE_NOT_READY);
        assert_eq!(reason(&lan).as_deref(), Some(HELPERS_NOT_PROTECTED));
        helpers.limits.shut.store(false, Ordering::SeqCst);
        assert!(helpers.limits.apply());
        assert_eq!(reason(&lan).as_deref(), Some(KEY_OPEN));
    });
}

/// Music plays without it, but the folder stays shut.
#[test]
fn without_the_lock_in_the_runtime_folder_nothing_is_opened() {
    let home = Home::new();
    fs::write(home.runtime.0.join("helpers"), "").unwrap();
    assert!(identity::open_barrier(&home.runtime.0).is_err());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        let helpers = lan.claim(&audio("plughw:0")).await;
        assert_eq!(claim_failure(&lan), Some(NO_LOCK));
        assert!(helpers.limits.apply());
        assert_eq!(count(&helpers), 1);
    });
    assert!(!home.path("identity").exists());
}

#[test]
fn takes_a_port_as_soon_as_it_is_free() {
    let home = Home::new();
    let address = home.address();
    block_on(async {
        let lan = home.lan(Source::Address(address), QUICK);
        with_running(&lan, async {
            until_failed(&lan, PORT_IN_USE).await;
            sleep(QUICK.longest_pause * 3).await;
            assert_eq!(state(&lan), "failed");
        })
        .await;
    });
    // Said once, although it was tried often.
    let said = home.said.lines();
    assert_eq!(said, [PORT_IN_USE]);
    assert!(!home.path("identity").exists());

    let Home {
        scratch,
        held,
        owner,
        said,
        runtime: _runtime,
    } = home;
    drop(held);
    block_on(async {
        let state_directory = scratch.0.clone();
        let log = Log::start(said);
        let source = Source::Address(address);
        let lan = Lan::with(source, state_directory, owner, QUICK, FREE, log);
        let lan = Arc::new(lan);
        with_running(&lan, until_running(&lan)).await;
    });
}

#[test]
fn an_unusable_listener_needs_a_restart() {
    let home = Home::new();
    block_on(async {
        let lan = home.lan(Source::Unusable("lan_listener_not_passed"), QUICK);
        with_running(&lan, async {
            until_failed(&lan, "lan_listener_not_passed").await;
            sleep(QUICK.longest_pause * 2).await;
            assert_eq!(lan.report().unwrap().address, None);
        })
        .await;
    });
    assert_eq!(home.said.lines(), ["lan_listener_not_passed"]);
    assert!(!home.path("identity").exists());
}

#[test]
fn makes_no_key_in_a_process_that_could_leak_it() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = Arc::new(Lan::with(
            home.passed(),
            home.scratch.0.clone(),
            home.owner,
            QUICK,
            System {
                protect: || Err(Errno::EPERM),
                ..FREE
            },
            Log::start(home.said.clone()),
        ));
        with_running(&lan, async {
            until_failed(&lan, NOT_PROTECTED).await;
            assert!(turned_away(&home).await);
        })
        .await;
    });
    assert!(!home.path("identity").exists());
}

/// Its thread stays behind, as with a disk that never answers.
#[test]
fn storage_that_hangs_at_the_start_is_shown_and_does_not_stop_the_end() {
    static HANGS: AtomicBool = AtomicBool::new(true);
    let home = Arc::new(Home::new());
    let protect = || -> nix::Result<()> {
        while HANGS.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    };
    let hang = System { protect, ..FREE };
    let lan = || {
        let state = home.scratch.0.clone();
        let log = Log::start(home.said.clone());
        Arc::new(Lan::with(
            home.passed(),
            state,
            home.owner,
            IMPATIENT,
            hang,
            log,
        ))
    };
    block_on(async {
        let first = lan();
        with_running(&first, async {
            until_failed(&first, STORAGE_SLOW).await;
            assert!(turned_away(&home).await);
            // It answers after all, and nothing has to be started again.
            HANGS.store(false, Ordering::Relaxed);
            until_running(&first).await;
        })
        .await;

        HANGS.store(true, Ordering::Relaxed);
        let second = lan();
        let begun = with_running(&second, async {
            until_failed(&second, STORAGE_SLOW).await;
            Instant::now()
        })
        .await;
        assert!(begun.elapsed() < Duration::from_secs(2));
        HANGS.store(false, Ordering::Relaxed);
    });
}

/// The service gives up after 3 seconds, and says what remains.
#[test]
fn a_disk_that_hangs_at_the_end_is_left_behind_in_time() {
    let home = Home::new();
    let lan = home.lan(home.passed(), QUICK);
    let held = block_on(async {
        let task = tokio::spawn(Arc::clone(&lan).run(link()));
        until_running(&lan).await;
        let held = service(&lan).hang_disk();
        task.abort();
        let _ = task.await;
        let begun = Instant::now();
        lan.stop(Duration::from_secs(5)).await;
        assert!(begun.elapsed() < Duration::from_secs(5));
        held
    });
    let expected = [
        "identity_key_created",
        "pairing_save_unconfirmed",
        "pairing_directory_in_use",
    ];
    assert_eq!(home.said.lines(), expected);
    drop(held);
}

#[test]
fn works_without_a_log() {
    let home = Home::new();
    block_on(async {
        let lan = home.logging_to(home.passed(), QUICK, Closed);
        with_running(&lan, until_running(&lan)).await;
    });
}

/// A full pipe stops the thread of the log, and nothing else.
#[test]
fn a_log_that_hangs_stops_nothing() {
    struct Hangs(mpsc::Receiver<()>);
    impl Write for Hangs {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let _ = self.0.recv();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let home = Home::new();
    let (release, hangs) = mpsc::channel();
    block_on(async {
        let lan = home.logging_to(home.passed(), QUICK, Hangs(hangs));
        for _ in 0..LOG_LINES * 2 {
            lan.log.say("synthetic");
        }
        let task = tokio::spawn(Arc::clone(&lan).run(link()));
        until_running(&lan).await;
        task.abort();
        let _ = task.await;
        let begun = Instant::now();
        lan.stop(LONG).await;
        assert!(begun.elapsed() < Duration::from_secs(4));
    });
    drop(release);
}

#[test]
fn finds_its_own_addresses_among_routes() {
    const TABLE: &str = "\
Main:
  +-- 0.0.0.0/0 3 0 5
     |-- 0.0.0.0
        /0 universe UNICAST
        +-- 127.0.0.0/31 1 0 0
           |-- 127.0.0.0
              /8 host LOCAL
           |-- 127.0.0.1
              /32 host LOCAL
           |-- 192.168.1.0
              /24 link UNICAST
           |-- 192.168.1.20
              /32 host LOCAL
        |-- 192.168.1.255
           /32 link BROADCAST
        |-- 192.168.1.30
           /24 link UNICAST
           /32 host LOCAL
";
    for (address, ours) in [
        ("127.0.0.1", true),
        ("192.168.1.20", true),
        ("192.168.1.30", true),
        ("192.168.1.2", false),
        ("192.168.1.0", false),
        ("192.168.1.255", false),
        ("127.0.0.0", false),
    ] {
        assert_eq!(lists_v4(TABLE, address), Some(ours), "{address}");
    }
    assert_eq!(lists_v4("", "192.168.1.20"), None);
    assert_eq!(lists_v4("another format", "192.168.1.20"), None);
    assert_eq!(is_ours("::1".parse().unwrap()), Some(true));
    // Reserved for documentation, so no computer has it.
    assert_ne!(is_ours("192.0.2.77".parse().unwrap()), Some(true));

    const TABLE_V6: &str = "\
00000000000000000000000000000001 01 80 10 80       lo
fd000000000000000000000000000020 02 40 00 80     eth0
fe80000000000000000000000000abcd 02 40 20 80     eth0
";
    for (address, ours) in [("fd00::20", true), ("fd00::2", false), ("fd00::", false)] {
        let listed = lists_v6(TABLE_V6, address.parse().unwrap());
        assert_eq!(listed, Some(ours), "{address}");
    }
    assert_eq!(lists_v6("", "fd00::20".parse().unwrap()), None);
}

/// What the installed service sees, because it has a network of its own. The port
/// that systemd passes belongs to the real one.
#[test]
fn a_network_with_only_loopback_does_not_tell_whose_an_address_is() {
    const TABLE: &str = "\
Main:
  +-- 0.0.0.0/0 3 0 5
     +-- 127.0.0.0/8 2 0 2
        +-- 127.0.0.0/31 1 0 0
           |-- 127.0.0.0
              /8 host LOCAL
           |-- 127.0.0.1
              /32 host LOCAL
        |-- 127.255.255.255
           /32 link BROADCAST
";
    const TABLE_V6: &str = "00000000000000000000000000000001 01 80 10 80       lo\n";
    assert_eq!(lists_v4(TABLE, "192.168.1.20"), None);
    assert_eq!(lists_v6(TABLE_V6, "fd00::20".parse().unwrap()), None);
}

#[test]
fn start_errors_keep_their_meaning() {
    let of = |errno: Errno| {
        let error = io::Error::from_raw_os_error(errno as i32);
        start_category(&PairingStartError::Listener(error))
    };
    assert_eq!(of(Errno::EADDRNOTAVAIL), ADDRESS_MISSING);
    assert_eq!(of(Errno::EADDRINUSE), PORT_IN_USE);
    assert_eq!(of(Errno::EMFILE), LISTENER_FAILED);
    let other = PairingStartError::Listener(io::Error::other("synthetic"));
    assert_eq!(start_category(&other), UNAVAILABLE);
    assert!(!may_pass(UNAVAILABLE));
    // Never tried again: only the owner can decide about these.
    for category in ["pairing_store_other_identity", "identity_key_missing"] {
        assert!(!may_pass(category));
    }
}

#[test]
fn names_every_health_problem_once() {
    const HEALTHY: PairingHealth = PairingHealth {
        unsaved_removal: false,
        save_error: None,
        saving_for: None,
        restart_needed: false,
        waiting: 0,
        clock_behind: false,
        failed_pairing: None,
    };
    let none: [&str; 0] = [];
    assert_eq!(health_names(&HEALTHY, 0, false), none);
    let quick = PairingHealth {
        saving_for: Some(Duration::from_secs(1)),
        waiting: 1,
        ..HEALTHY
    };
    assert_eq!(health_names(&quick, 31, false), none);
    let bad = PairingHealth {
        unsaved_removal: true,
        saving_for: Some(SLOW_SAVE),
        restart_needed: true,
        clock_behind: true,
        failed_pairing: Some(RedeemError::Pairing(PairingError::Unavailable)),
        ..HEALTHY
    };
    let expected = [
        "restart_needed",
        "unsaved_removal",
        "storage_slow",
        "clock_behind",
        "pairing_no_place",
        "pairing_failed",
    ];
    assert_eq!(health_names(&bad, MAX_PAIRINGS, false), expected);
    // Told by what is true now, not by an old attempt.
    let place = PairingHealth {
        failed_pairing: Some(RedeemError::NoPlace),
        ..HEALTHY
    };
    assert_eq!(health_names(&place, 31, false), none);
}

/// The clock is right only some time after the player has started. Until then, devices
/// that are paired can use it, and nobody new is.
#[test]
fn runs_before_the_clock_is_right_and_gives_no_code_until_then() {
    static RIGHT: AtomicBool = AtomicBool::new(false);
    let home = Arc::new(Home::new());
    let now = || match RIGHT.load(Ordering::Relaxed) {
        true => (SYSTEM.now)(),
        false => Some(EARLIEST_CLOCK - 1),
    };
    let system = System { now, ..FREE };
    block_on(async {
        let state = home.scratch.0.clone();
        let log = Log::start(home.said.clone());
        let lan = Lan::with(home.passed(), state, home.owner, QUICK, system, log);
        let lan = Arc::new(lan);
        with_running(&lan, async {
            until_running(&lan).await;
            let running = service(&lan);
            let first = running.certificate_validity();
            assert_eq!(first.0, i64::try_from(EARLIEST_CLOCK).unwrap());
            assert_eq!(
                seen(&lan.pair(Permission::Control)),
                json!({"error": "clock_not_set"})
            );
            let key = fs::read(home.path("identity/key.der")).unwrap();
            sleep(Duration::from_millis(300)).await;
            assert_eq!(running.certificate_validity(), first);

            // Then the certificate is made again, without a new start.
            RIGHT.store(true, Ordering::Relaxed);
            until("a normal certificate", || {
                running.certificate_validity() != first
            })
            .await;
            assert!(Arc::ptr_eq(&running, &service(&lan)));
            assert_eq!(fs::read(home.path("identity/key.der")).unwrap(), key);
            assert!(seen(&lan.pair(Permission::Control))["lan"]["pair"].is_object());
        })
        .await;
    });
    assert_eq!(home.said.lines(), ["identity_key_created"]);
}

/// Its number exists while it is saved, but the list does not name it yet.
#[test]
fn unpairs_a_pairing_that_is_still_being_saved() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            let used = grant(&seen(&lan.pair(Permission::Control)));
            let paused = service(&lan).pause_saves();
            let device = Arc::clone(&home);
            let pairing = tokio::spawn(aside(move || {
                request(&device, &redeem_text(&device, &used))
            }));
            until("the number of the pairing", || {
                service(&lan).last_pairing_number() == Ok(1)
            })
            .await;
            assert_eq!(numbers(&lan), [0_u64; 0]);
            let owner = Arc::clone(&lan);
            let removed = tokio::spawn(async move { seen(&owner.unpair("1").await) });
            // The removal waits behind the save of the pairing.
            until("both", || {
                service(&lan).pairing_health().unwrap().waiting == 2
            })
            .await;
            drop(paused);
            assert_eq!(removed.await.unwrap(), removal(Some(1), true, "saved"));
            let (status, body) = pairing.await.unwrap();
            if status == 201 {
                let body: Value = serde_json::from_str(&body).unwrap();
                let token = body["accessToken"].as_str().unwrap();
                assert_eq!(asked(&home, token).await, 401);
            }
            assert_eq!(numbers(&lan), [0_u64; 0]);
        })
        .await;
    });
}

#[test]
fn a_start_without_a_thread_is_tried_again() {
    use super::super::server::NO_THREADS;
    let home = Home::new();
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        NO_THREADS.set(true);
        with_running(&lan, async {
            until_failed(&lan, NO_THREAD).await;
            NO_THREADS.set(false);
            until_running(&lan).await;
        })
        .await;
        let panicked: Result<(), _> = on_a_thread(|| panic!("ends on purpose")).await;
        assert_eq!(panicked, Err(NoAnswer::Panicked));
    });
}

#[test]
fn a_full_disk_is_named_only_while_the_last_save_says_so() {
    let full = crate::lan::StoreError::synthetic_no_space();
    let mut health = PairingHealth {
        unsaved_removal: false,
        save_error: Some(full),
        saving_for: None,
        restart_needed: false,
        waiting: 0,
        clock_behind: false,
        failed_pairing: Some(RedeemError::NotSaved(full)),
    };
    assert_eq!(health_names(&health, 1, false), ["storage_full"]);
    health.save_error = None;
    assert_eq!(health_names(&health, 1, false), ["pairing_failed"]);
}

/// The router gave the computer another address. Only the key counts.
#[test]
fn pairings_stay_valid_at_another_address() {
    let home = Home::new();
    let run = |home: Home, moves: bool, said: &[&str], pairs: bool, token: Option<&str>| {
        let home = Arc::new(Home {
            said: Said::default(),
            ..home
        });
        let paired = block_on(async {
            let lan = home.lan(home.passed(), QUICK);
            with_running(&lan, async {
                until_running(&lan).await;
                assert_eq!(lan.report().unwrap().address, Some(home.origin()));
                let expected = if moves {
                    json!([ADDRESS_CHANGED])
                } else {
                    json!([])
                };
                assert_eq!(health(&lan), expected);
                if let Some(token) = token {
                    assert_eq!(asked(&home, token).await, 200);
                }
                if pairs {
                    return Some(paired_device(&home, &lan, Permission::Control).await);
                }
                None
            })
            .await
        });
        assert_eq!(home.said.lines(), said);
        (Arc::into_inner(home).unwrap(), paired)
    };
    let elsewhere = |home: Home| Home {
        held: TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
        ..home
    };
    let (home, _) = run(home, false, &["identity_key_created"], false, None);
    let key = fs::read(home.path("identity/key.der")).unwrap();
    // Nobody is paired, so nobody has to be told.
    let (home, token) = run(elsewhere(home), false, &[], true, None);
    let token = token.unwrap();
    let (home, _) = run(
        elsewhere(home),
        true,
        &[ADDRESS_CHANGED],
        false,
        Some(&token),
    );
    assert!(home.stored().contains(&home.origin()));
    // Said by one start only.
    let (home, _) = run(home, false, &[], false, Some(&token));
    assert_eq!(fs::read(home.path("identity/key.der")).unwrap(), key);
}

/// Devices still use the old address then, and may go on doing so.
#[test]
fn a_changed_address_is_saved_only_once_its_port_is_free() {
    let home = Arc::new(Home::new());
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = other.local_addr().unwrap();
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            paired_device(&home, &lan, Permission::Control).await;
        })
        .await;
        let lan = home.lan(Source::Address(address), QUICK);
        with_running(&lan, async {
            until_failed(&lan, PORT_IN_USE).await;
            assert!(home.stored().contains(&home.origin()));
            drop(other);
            until_running(&lan).await;
            assert_eq!(health(&lan), json!([ADDRESS_CHANGED]));
            // The note ends with the last device from before the change.
            assert_eq!(
                seen(&lan.unpair("1").await),
                removal(Some(1), true, "saved")
            );
            assert_eq!(health(&lan), json!([]));
        })
        .await;
    });
    let expected = ["identity_key_created", PORT_IN_USE, ADDRESS_CHANGED];
    assert_eq!(home.said.lines(), expected);
}

/// What the owner is told then: rename the folder of the pairings.
#[test]
fn another_key_gets_none_of_the_pairings() {
    let home = Home::new();
    let run = |category: Option<&str>| {
        block_on(async {
            let lan = home.lan(home.passed(), QUICK);
            with_running(&lan, async {
                match category {
                    None => until_running(&lan).await,
                    Some(category) => until_failed(&lan, category).await,
                }
            })
            .await;
        });
    };
    run(None);
    // A new key is made only without any pairings, so hide them meanwhile.
    fs::rename(home.path("pairings"), home.path("pairings-old")).unwrap();
    fs::remove_dir_all(home.path("identity")).unwrap();
    run(None);
    let key = fs::read(home.path("identity/key.der")).unwrap();
    fs::rename(home.path("pairings"), home.path("pairings-new")).unwrap();
    fs::rename(home.path("pairings-old"), home.path("pairings")).unwrap();
    let before = home.stored();
    run(Some("pairing_store_other_identity"));
    assert_eq!(home.stored(), before);
    fs::rename(home.path("pairings"), home.path("pairings-old")).unwrap();
    run(None);
    assert_eq!(fs::read(home.path("identity/key.der")).unwrap(), key);
}

const DAYS: Duration = Duration::from_secs(24 * 60 * 60);

/// A device could not use the code either, by the same check.
#[test]
fn gives_no_code_while_the_clock_is_behind_the_pairings() {
    let home = Home::new();
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            service(&lan).pretend_clock_was_ahead(DAYS * 82);
            assert!(seen(&lan.pair(Permission::Control))["lan"]["pair"].is_object());
            service(&lan).pretend_clock_was_ahead(DAYS * 84);
            let refused = json!({"error": "clock_behind"});
            assert_eq!(seen(&lan.pair(Permission::Control)), refused);
            assert_eq!(seen(&lan.pair(Permission::Read)), refused);
            assert_eq!(health(&lan), json!(["clock_behind"]));
        })
        .await;
    });
}

/// As at a start before the time has come over the network. Here the stored
/// time changes instead of the clock, which a test cannot set.
#[test]
fn keeps_the_pairings_until_the_clock_fits_them() {
    let home = Arc::new(Home::new());
    let file = home.path("pairings/controllers.json");
    let (token, plausible) = block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            let token = paired_device(&home, &lan, Permission::Control).await;
            let plausible = fs::read(&file).unwrap();
            service(&lan).pretend_clock_was_ahead(DAYS * 800);
            // Saves the time, too.
            let _ = lan.unpair("1").await;
            (token, plausible)
        })
        .await
    });
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_failed(&lan, STORED_CLOCK_AHEAD).await;
            let next = home.path("next");
            fs::write(&next, &plausible).unwrap();
            fs::set_permissions(&next, Permissions::from_mode(0o600)).unwrap();
            fs::rename(&next, &file).unwrap();
            until_running(&lan).await;
            assert_eq!(asked(&home, &token).await, 200);
            assert_eq!(numbers(&lan), [1]);
        })
        .await;
    });
    assert!(may_pass(CLOCK_AHEAD));
}

/// Nothing starts again, no connection ends, and the pin stays.
#[test]
fn renews_its_certificate_while_devices_are_connected() {
    const DAY: u64 = 24 * 60 * 60;
    static BEHIND: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(100 * DAY);
    let system = System {
        now: || (SYSTEM.now)().map(|now| now - BEHIND.load(Ordering::SeqCst)),
        ..FREE
    };
    let home = Arc::new(Home::new());
    block_on(async {
        let first = home.lan(home.passed(), QUICK);
        with_running(&first, until_running(&first)).await;
        // One with 150 days left. At the start there seem to be 250, which is enough.
        let key = fs::read(home.path("identity/key.der")).unwrap();
        let pair = rcgen::KeyPair::try_from(key.as_slice()).unwrap();
        let now = i64::try_from((SYSTEM.now)().unwrap()).unwrap();
        let time = |days: i64| {
            let at = x509_parser::time::ASN1Time::from_timestamp(now + days * DAY as i64);
            at.unwrap().to_datetime()
        };
        let mut params = rcgen::CertificateParams::new(["127.0.0.1".to_owned()]).unwrap();
        params.not_before = time(-200);
        params.not_after = time(150);
        let old = params.self_signed(&pair).unwrap().der().to_vec();
        fs::write(home.path("identity/certificate.der"), &old).unwrap();

        let (state, log) = (home.scratch.0.clone(), Log::start(home.said.clone()));
        let lan = Lan::with(home.passed(), state, home.owner, QUICK, system, log);
        let lan = Arc::new(lan);
        with_running(&lan, async {
            until_running(&lan).await;
            let token = paired_device(&home, &lan, Permission::Control).await;
            let running = service(&lan);
            assert!(running.shows_certificate(&old.clone().into()));
            let own = Arc::clone(&home);
            let mut open = aside(move || {
                let mut tls = connect(&own);
                // The handshake is over, and the request is not complete yet.
                tls.write_all(b"GET /v1/capabilities HTTP/1.1\r\n").unwrap();
                tls
            })
            .await;

            // A clock that jumps for a moment changes nothing.
            for _ in 0..5 {
                BEHIND.store(0, Ordering::SeqCst);
                sleep(Duration::from_millis(50)).await;
                BEHIND.store(100 * DAY, Ordering::SeqCst);
                sleep(Duration::from_millis(50)).await;
            }
            assert!(running.shows_certificate(&old.clone().into()));
            // Time goes on, and that is all.
            BEHIND.store(0, Ordering::SeqCst);
            until("the renewal", || {
                !running.shows_certificate(&old.clone().into())
            })
            .await;
            let new = fs::read(home.path("identity/certificate.der")).unwrap();
            assert!(running.shows_certificate(&new.into()));
            assert!(running.certificate_validity().1 > now + 799 * DAY as i64);

            let host = home.address();
            let own = token.clone();
            let answer = aside(move || {
                let rest = format!("Host: {host}\r\nAuthorization: Bearer {own}\r\n\r\n");
                open.write_all(rest.as_bytes()).unwrap();
                let mut answer = String::new();
                open.read_to_string(&mut answer).unwrap();
                answer
            })
            .await;
            assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
            assert_eq!(asked(&home, &token).await, 200);
            assert!(Arc::ptr_eq(&running, &service(&lan)));
            assert_eq!(fs::read(home.path("identity/key.der")).unwrap(), key);
        })
        .await;
    });
    assert_eq!(home.said.lines(), ["identity_key_created"]);
}

/// Home Assistant stops for good if a certificate begins in its future.
#[test]
fn a_clock_that_is_years_ahead_for_a_moment_costs_no_certificate() {
    const DAY: u64 = 24 * 60 * 60;
    static AHEAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let system = System {
        now: || (SYSTEM.now)().map(|now| now + AHEAD.load(Ordering::SeqCst)),
        ..FREE
    };
    let home = Arc::new(Home::new());
    block_on(async {
        let (folder, log) = (home.scratch.0.clone(), Log::start(home.said.clone()));
        let timing = Timing {
            settled: LONG,
            steady: LONG,
            ..QUICK
        };
        let lan = Lan::with(home.passed(), folder, home.owner, timing, system, log);
        let lan = Arc::new(lan);
        with_running(&lan, async {
            until_running(&lan).await;
            let path = home.path("identity/certificate.der");
            let before = fs::read(&path).unwrap();
            // The service notices that its certificate seems to have ended.
            AHEAD.store(900 * DAY, Ordering::SeqCst);
            service(&lan).pretend_certificate_unfit();
            until("a refused start", || {
                home.said
                    .lines()
                    .iter()
                    .filter(|line| *line == CLOCK_WRONG)
                    .count()
                    >= 1
            })
            .await;
            sleep(Duration::from_millis(300)).await;
            assert_ne!(state(&lan), "running");
            assert!(fs::read(&path).unwrap() == before);
            AHEAD.store(0, Ordering::SeqCst);
            until_running(&lan).await;
            assert!(fs::read(&path).unwrap() == before);
        })
        .await;
    });
}

#[test]
fn the_clock_is_steady_as_long_as_it_does_not_jump() {
    let hours = |hours: u64| Duration::from_secs(hours * 3600);
    let mut clock = Clock::default();
    let start = EARLIEST_CLOCK + 1000;
    // Never set yet, and then set: that is no jump.
    assert_eq!(clock.look(5, hours(0)), hours(0));
    assert_eq!(clock.look(start, hours(1)), hours(0));
    assert!(!clock.has_jumped);
    // The time that the computer slept is in both.
    assert_eq!(clock.look(start + 9 * 3600, hours(10)), hours(9));
    // Small corrections do not count.
    assert_eq!(clock.look(start + 9 * 3600 + 1800, hours(10)), hours(9));
    for jump in [90 * 24 * 3600, 0] {
        let now = start + jump + 20 * 3600;
        assert_eq!(clock.look(now, hours(21)), hours(0));
        assert_eq!(clock.look(now + 7200, hours(23)), hours(2));
        assert!(clock.has_jumped);
    }
}

/// The clock was 30 days ahead when the certificate was made, and devices refuse it.
/// The normal look comes far too late for this.
#[test]
fn a_certificate_from_the_future_is_replaced_soon_with_and_without_a_restart() {
    const AHEAD: u64 = 30 * 24 * 60 * 60;
    static WRONG: AtomicBool = AtomicBool::new(true);
    let now = || {
        let ahead = if WRONG.load(Ordering::SeqCst) {
            AHEAD
        } else {
            0
        };
        (SYSTEM.now)().map(|now| now + ahead)
    };
    let timing = || Timing {
        look_at_certificate: LONG * 100,
        steady: LONG * 100,
        settled: Duration::from_secs(3),
        ..QUICK
    };
    for restarts in [false, true] {
        WRONG.store(true, Ordering::SeqCst);
        let home = Arc::new(Home::new());
        let start = || {
            let (folder, log) = (home.scratch.0.clone(), Log::start(home.said.clone()));
            let system = System { now, ..FREE };
            let lan = Lan::with(home.passed(), folder, home.owner, timing(), system, log);
            Arc::new(lan)
        };
        let has_begun = |lan: &Lan| {
            let from = service(lan).certificate_validity().0;
            from <= i64::try_from((SYSTEM.now)().unwrap()).unwrap()
        };
        block_on(async {
            let mut lan = start();
            let check = |lan: Arc<Lan>| async move {
                assert!(!has_begun(&lan));
                let refused = json!({"error": "certificate_renewing"});
                assert_eq!(seen(&lan.pair(Permission::Control)), refused);
                let running = service(&lan);
                until("a certificate for now", || has_begun(&lan)).await;
                assert!(Arc::ptr_eq(&running, &service(&lan)));
                assert!(seen(&lan.pair(Permission::Control))["lan"]["pair"].is_object());
            };
            with_running(&lan, async {
                until_running(&lan).await;
                assert!(!has_begun(&lan));
                WRONG.store(false, Ordering::SeqCst);
                if !restarts {
                    check(Arc::clone(&lan)).await;
                }
            })
            .await;
            if restarts {
                lan = start();
                with_running(&lan, async {
                    until_running(&lan).await;
                    check(Arc::clone(&lan)).await;
                })
                .await;
            }
        });
    }
}

/// The clock was years behind, and jumps forward to the right time. There is no wait,
/// although a jump otherwise means one.
#[test]
fn the_certificate_before_a_wrong_clock_is_used_at_once() {
    const DAY: i64 = 24 * 60 * 60;
    let timing = || Timing {
        settled: LONG * 100,
        ..QUICK
    };
    let home = Arc::new(Home::new());
    block_on(async {
        let first = home.lan(home.passed(), timing());
        with_running(&first, until_running(&first)).await;
        let path = home.path("identity/certificate.der");
        let good = fs::read(&path).unwrap();
        // What was made in between, for a time long ago.
        let key = fs::read(home.path("identity/key.der")).unwrap();
        let pair = rcgen::KeyPair::try_from(key.as_slice()).unwrap();
        let now = i64::try_from((SYSTEM.now)().unwrap()).unwrap();
        let time = |days: i64| {
            let at = x509_parser::time::ASN1Time::from_timestamp(now + days * DAY);
            at.unwrap().to_datetime()
        };
        let mut params = rcgen::CertificateParams::new(["127.0.0.1".to_owned()]).unwrap();
        params.not_before = time(-900);
        params.not_after = time(-100);
        let ended = params.self_signed(&pair).unwrap().der().to_vec();
        let old = home.path("identity/certificate.old");
        for has_earlier in [false, true] {
            fs::write(&path, &ended).unwrap();
            if has_earlier {
                fs::write(&old, &good).unwrap();
                fs::set_permissions(&old, Permissions::from_mode(0o600)).unwrap();
            }
            let lan = home.lan(home.passed(), timing());
            lock(&lan.clock).has_jumped = true;
            with_running(&lan, async {
                if has_earlier {
                    until_running(&lan).await;
                    assert!(service(&lan).shows_certificate(&good.clone().into()));
                } else {
                    until_failed(&lan, CLOCK_WRONG).await;
                    sleep(QUICK.longest_pause * 2).await;
                    assert_ne!(state(&lan), "running");
                }
            })
            .await;
        }
    });
}

/// Installed versions of Home Assistant and the app would take the key of another
/// certificate for a wrong player.
#[test]
fn a_code_never_names_the_owners_own_name() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        lan.web.set("cassist.example.com").unwrap();
        with_running(&lan, async {
            until_running(&lan).await;
            assert_eq!(service(&lan).authorities().len(), 2);
            let answer = seen(&lan.pair(Permission::Control));
            assert_eq!(decoded(&answer)["origin"], home.origin());
            assert!(!answer.to_string().contains("example.com"));
        })
        .await;
    });
}

/// As when the clock was days ahead at the start, and was corrected later.
#[test]
fn starts_again_when_its_certificate_is_no_longer_valid() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            let token = paired_device(&home, &lan, Permission::Control).await;
            let key = fs::read(home.path("identity/key.der")).unwrap();
            // Told at once, and not only when the service notices.
            service(&lan).pretend_certificate_unfit();
            assert_eq!(reason(&lan).as_deref(), Some(CLOCK_WRONG));
            let failed = json!({"error": "lan_failed", "reason": CLOCK_WRONG});
            assert_eq!(seen(&lan.pair(Permission::Control)), failed);
            // Nobody connects, and it starts again all the same.
            until_running(&lan).await;
            assert_eq!(asked(&home, &token).await, 200);
            assert_eq!(numbers(&lan), [1]);
            assert_eq!(fs::read(home.path("identity/key.der")).unwrap(), key);
        })
        .await;
    });
    assert_eq!(home.said.lines(), ["identity_key_created", CLOCK_WRONG]);
}

/// A mistyped address, or one that the computer has only later. Devices still
/// use the old one, so it must not be replaced.
#[test]
fn an_address_of_another_computer_is_not_saved() {
    let home = Arc::new(Home::new());
    // Reserved for documentation, so no computer has it.
    let missing = "192.0.2.77:8443".parse().unwrap();
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            paired_device(&home, &lan, Permission::Control).await;
        })
        .await;
        let before = home.stored();
        let lan = home.lan(Source::Address(missing), QUICK);
        with_running(&lan, until_failed(&lan, ADDRESS_MISSING)).await;
        assert_eq!(home.stored(), before);
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            assert_eq!(health(&lan), json!([]));
        })
        .await;
    });
    let said = home.said.lines();
    assert_eq!(said, ["identity_key_created", ADDRESS_MISSING]);
}

#[test]
fn a_removed_device_stays_removed_at_another_address() {
    let home = Home::new();
    let start = |home: &Arc<Home>| home.lan(home.passed(), QUICK);
    let home = Arc::new(home);
    let tokens = block_on(async {
        let lan = start(&home);
        with_running(&lan, async {
            until_running(&lan).await;
            let removed = paired_device(&home, &lan, Permission::Control).await;
            let kept = paired_device(&home, &lan, Permission::Control).await;
            assert_eq!(
                seen(&lan.unpair("1").await),
                removal(Some(1), true, "saved")
            );
            [removed, kept]
        })
        .await
    });
    let home = Arc::into_inner(home).unwrap();
    let home = Arc::new(Home {
        held: TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
        ..home
    });
    block_on(async {
        let lan = start(&home);
        with_running(&lan, async {
            until_running(&lan).await;
            assert_eq!(asked(&home, &tokens[0]).await, 401);
            assert_eq!(asked(&home, &tokens[1]).await, 200);
            // A device that is paired now knows the new address, so the note
            // does not stay for it.
            paired_device(&home, &lan, Permission::Control).await;
            assert_eq!(numbers(&lan), [3, 2]);
            assert_eq!(health(&lan), json!([ADDRESS_CHANGED]));
            assert_eq!(
                seen(&lan.unpair("2").await),
                removal(Some(2), true, "saved")
            );
            assert_eq!(health(&lan), json!([]));
        })
        .await;
    });
}

/// The id of the user comes from outside, and must not write a line of its own.
#[test]
fn the_log_names_a_user_only_in_the_form_that_an_id_has() {
    let known = "0123456789abcdef0123456789abcdef";
    let home = Home::new();
    let log = Log::start(home.said.clone());
    let long = "a".repeat(65);
    for user in [known, "", "a\nlan_failed", "name", &long] {
        log.setup_code(AccessReason::Lost, user);
    }
    block_on(log.flush());
    let line = |user| format!("setup_code_made: home_assistant, lost, user {user}");
    let expected = [known, "unknown", "unknown", "unknown", "unknown"].map(line);
    assert_eq!(home.said.lines(), expected);
}

/// What the page in Home Assistant can do for an owner who has no other way.
#[test]
fn a_device_can_be_removed_when_every_place_is_taken() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        assert_eq!(lan.devices().err(), Some(AccessTrouble::Starting));
        with_running(&lan, async {
            until_running(&lan).await;
            let token = paired_device(&home, &lan, Permission::Setup).await;
            for _ in 1..MAX_PAIRINGS {
                paired_device(&home, &lan, Permission::Read).await;
            }
            assert_eq!(lan.access().unwrap_err(), AccessTrouble::Full);
            let devices = || lan.devices().ok().unwrap();
            assert_eq!(devices().len(), MAX_PAIRINGS);
            assert!(devices().iter().all(|device| device.last_used.is_none()));
            assert_eq!(asked(&home, &token).await, 200);
            let first = devices().pop().unwrap();
            assert!(first.last_used.is_some() && !first.removed);
            assert_eq!((&*first.name, first.right), ("", Permission::Setup));

            // The disk refuses: it has no access all the same, and stays in the list.
            let obstacle = home.path("pairings/controllers.json.tmp");
            fs::create_dir(&obstacle).unwrap();
            let removal = lan.remove_device(first.id, "ab12").await;
            assert_eq!(removal, Ok(AccessRemoval::NotSaved));
            assert_eq!(asked(&home, &token).await, 401);
            // The oldest one, so it stays the last: the list is in one order, newest first.
            let shown = devices();
            assert_eq!(shown.len(), MAX_PAIRINGS);
            assert!(shown.last().is_some_and(|d| d.id == first.id && d.removed));
            assert!(shown[..MAX_PAIRINGS - 1]
                .iter()
                .all(|device| !device.removed));
            fs::remove_dir(&obstacle).unwrap();
            for expected in [AccessRemoval::Saved, AccessRemoval::Gone] {
                let removal = lan.remove_device(first.id, "ab12").await;
                assert_eq!(removal, Ok(expected));
            }
            assert_eq!(devices().len(), MAX_PAIRINGS - 1);
            assert_eq!(lan.access().unwrap().reason, AccessReason::Lost);
        })
        .await;
    });
    // Once, and without a name.
    let said = home.said.lines();
    let removals = said
        .iter()
        .filter(|line| line.starts_with("device_removed: "));
    let removals: Vec<_> = removals.collect();
    assert_eq!(removals.len(), 1);
    assert!(removals[0].ends_with(", user ab12"), "{removals:?}");
}

/// The disk is full: a removal is not saved, then the service fails, and the next start can
/// not save either. Nobody has to restart the player for that, which would forget who was
/// removed.
#[test]
fn a_full_disk_at_a_new_start_locks_nobody_out_for_good() {
    let home = Arc::new(Home::new());
    block_on(async {
        let lan = home.lan(home.passed(), QUICK);
        with_running(&lan, async {
            until_running(&lan).await;
            let gone = paired_device(&home, &lan, Permission::Setup).await;
            let stays = paired_device(&home, &lan, Permission::Read).await;
            let full = home.path("pairings").join(crate::lan::FULL_DISK);
            fs::write(&full, "").unwrap();
            let id = lan.devices().ok().unwrap().pop().unwrap().id;
            let removal = lan.remove_device(id, "ab12").await;
            assert_eq!(removal, Ok(AccessRemoval::NotSaved));
            service(&lan).fail_soon();
            // The reason is shown meanwhile, and nobody gets in.
            until_failed(&lan, SAVE_UNKNOWN).await;
            assert!(turned_away(&home).await);
            sleep(QUICK.longest_pause * 3).await;
            fs::remove_file(&full).unwrap();
            until_running(&lan).await;
            assert_eq!(asked(&home, &gone).await, 401);
            assert_eq!(asked(&home, &stays).await, 200);
        })
        .await;
    });
    assert_eq!(numbers_on_the_disk(&home), 1);
}

fn numbers_on_the_disk(home: &Home) -> usize {
    home.stored().matches("\"number\":").count()
}

/// Nobody knows yet whether somebody is inside. Until the look has ended, no helper gets
/// its orders, and the player has neither the key nor the pairings.
#[test]
fn the_start_waits_for_a_slow_look_and_opens_nothing_after_it_gave_up() {
    static ENDS: AtomicBool = AtomicBool::new(false);
    static FOUND: AtomicBool = AtomicBool::new(false);
    fn slowly(folder: identity::Unsettled) -> Result<Folder, identity::Error> {
        while !ENDS.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        FOUND.store(true, Ordering::SeqCst);
        folder.settle()
    }
    let slow = System {
        settle: slowly,
        ..FREE
    };
    let (home, other) = (Home::new(), Home::new());
    let device = audio("plughw:0");
    block_on(async {
        // Slower than the two seconds of before, and in time.
        let lan = home.player(&home.runtime.0, slow);
        {
            let mut claim = pin!(lan.claim(&device));
            assert!(timeout(Duration::from_millis(2_500), &mut claim)
                .await
                .is_err());
            assert!(lan.claimed().is_none());
            ENDS.store(true, Ordering::SeqCst);
            drop(claim.await);
        }
        assert_eq!(claim_failure(&lan), None);
        drop(lan);

        // It never ends in time. The music goes on without network control, and what the
        // look finds later changes nothing.
        ENDS.store(false, Ordering::SeqCst);
        FOUND.store(false, Ordering::SeqCst);
        let home = other;
        let lan = Arc::new(home.player(&home.runtime.0, slow));
        let begun = Instant::now();
        let helpers = lan.claim(&device).await;
        assert!(begun.elapsed() >= 2 * CHECK_LIMIT, "{:?}", begun.elapsed());
        assert_eq!(claim_failure(&lan), Some(STATE_NOT_READY));
        let left = Arc::downgrade(&helpers.lifelines);
        with_running(&lan, async {
            until_failed(&lan, STATE_NOT_READY).await;
            ENDS.store(true, Ordering::SeqCst);
            until("the end of the look", || left.strong_count() == 1).await;
            assert!(FOUND.load(Ordering::SeqCst));
            assert_eq!(claim_failure(&lan), Some(STATE_NOT_READY));
            assert!(lan.folder().is_none());
        })
        .await;
        assert!(!home.path("identity/key.der").exists(), "nothing was made");
        assert!(!home.path("pairings/controllers.json").exists());
    });
}
