use super::*;
use crate::{
    lan::{AccessList, Permission},
    lan_service::{http, PairingHandoff},
};
use rustls::pki_types::PrivatePkcs8KeyDer;
use serde_json::Value;
use std::{
    fs::{self, File, Permissions},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    time::Instant,
};
use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt};

/// One synthetic player: its identity, address and pairing directory. They stay
/// the same when the service restarts.
struct Fixture {
    path: PathBuf,
    listener: TcpListener,
    leaf: CertificateDer<'static>,
    key: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).unwrap();
        let path = std::env::temp_dir().join(format!(
            "cassist-synthetic-service-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();
        let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        Self {
            path,
            listener: TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap(),
            leaf: certificate.cert.into(),
            key: certificate.signing_key.serialize_der(),
        }
    }

    fn directory(&self) -> OwnedFd {
        File::open(&self.path).unwrap().into()
    }

    fn address(&self) -> SocketAddr {
        self.listener.local_addr().unwrap()
    }

    fn key(&self) -> PrivateKeyDer<'static> {
        PrivatePkcs8KeyDer::from(self.key.clone()).into()
    }

    /// Hands over a copy of the bound listener. Binding the port again could
    /// fail while a process that another test starts still holds a copy.
    fn start(&self) -> Result<LocalService, PairingStartError> {
        let address = self.address();
        let origin = format!("https://{address}");
        let (identity, tls) =
            Identity::configure(address, &origin, self.leaf.clone(), &self.key()).unwrap();
        let state = open(identity, self.directory())?;
        LocalService::listen_with_pairings(self.listener.try_clone().unwrap(), state, tls)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn category(result: Result<LocalService, PairingStartError>) -> &'static str {
    match result {
        Err(PairingStartError::Store(error)) => error.category(),
        Err(PairingStartError::Listener(error)) => panic!("not a store error: {error}"),
        Ok(_) => panic!("must not start"),
    }
}

#[test]
fn a_store_failure_keeps_its_category_and_leaves_no_lock() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    assert_eq!(category(fixture.start()), "pairing_store_in_use");
    drop(service);

    fs::set_permissions(&fixture.path, Permissions::from_mode(0o755)).unwrap();
    let address = fixture.address();
    let result = LocalService::bind_with_pairings(
        address,
        &format!("https://{address}"),
        fixture.leaf.clone(),
        fixture.key(),
        fixture.directory(),
    );
    assert_eq!(category(result), "pairing_store_unsafe_directory");
    fs::set_permissions(&fixture.path, Permissions::from_mode(0o700)).unwrap();
    drop(fixture.start().unwrap());
}

#[test]
fn only_a_service_with_a_store_uses_its_instance() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let pairings = service.state.pairings.as_ref().unwrap();
    let instance = URL_SAFE_NO_PAD.encode(pairings.store.instance());
    assert_eq!(service.state.instance, instance);
    drop(service);
    assert_ne!(fixture.start().unwrap().state.instance, instance);

    let address = fixture.address();
    let memory = LocalService::start(
        fixture.listener.try_clone().unwrap(),
        &format!("https://{address}"),
        fixture.leaf.clone(),
        fixture.key(),
    )
    .unwrap();
    assert!(memory.state.pairings.is_none());
}

/// One request through the real handler, over memory instead of TLS.
fn exchange(service: &LocalService, request: &str) -> String {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (mut client, mut server) = duplex(16 * 1024);
        client.write_all(request.as_bytes()).await.unwrap();
        http::serve(&mut server, &service.state).await.unwrap();
        drop(server);
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        response
    })
}

fn status(response: &str) -> u16 {
    response.split(' ').nth(1).unwrap().parse().unwrap()
}

fn body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn issue(service: &LocalService, acl: AccessList) -> PairingHandoff {
    service.issue_grant(Permission::Control, acl).unwrap()
}

fn player(service: &LocalService) -> PairingHandoff {
    issue(service, AccessList::for_local_player())
}

/// A grant whose controller is never stored.
fn narrow(service: &LocalService) -> PairingHandoff {
    let acl = AccessList::new(&["target"], &["source"], &["graph"], &[]).unwrap();
    issue(service, acl)
}

fn redeem_secret(service: &LocalService, grant: &str, nonce: u8) -> String {
    let nonce = URL_SAFE_NO_PAD.encode([nonce; 32]);
    let body = serde_json::json!({"grant": grant, "retryNonce": nonce}).to_string();
    let request = format!(
        "POST /v1/pairing HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        service.address,
        body.len()
    );
    exchange(service, &request)
}

fn redeem_grant(service: &LocalService, grant: &PairingHandoff, nonce: u8) -> String {
    let envelope: Value = serde_json::from_slice(&grant.envelope).unwrap();
    redeem_secret(service, envelope["grant"].as_str().unwrap(), nonce)
}

/// Pairs, and returns the access token.
fn pair(service: &LocalService, grant: &PairingHandoff) -> String {
    let response = redeem_grant(service, grant, 1);
    assert_eq!(status(&response), 201, "{response}");
    body(&response)["accessToken"].as_str().unwrap().to_owned()
}

fn get(service: &LocalService, path: &str, token: &str) -> u16 {
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\n\r\n",
        service.address
    );
    status(&exchange(service, &request))
}

fn upgrade(service: &LocalService, token: &str) -> u16 {
    let request = format!(
        "GET /v1/app HTTP/1.1\r\nHost: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Protocol: cassist.app.v1\r\nAuthorization: Bearer {token}\r\n\r\n",
        service.address
    );
    status(&exchange(service, &request))
}

fn pairings(service: &LocalService) -> &Pairings {
    service.state.pairings.as_ref().unwrap()
}

fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < limit, "timed out: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_stored_token_survives_a_restart_and_no_route_serves_it_yet() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    let token = pair(&service, &grant);
    assert_eq!(pair(&service, &grant), token, "a replay");
    let other = pair(&service, &narrow(&service));
    assert_eq!(get(&service, "/v1/capabilities", &other), 200);
    // Wait for the job to let go of the directory.
    wait_for("slots", || {
        pairings(&service).redeems.available_permits() == REDEEM_SLOTS
    });
    drop(service);

    let service = fixture.start().unwrap();
    // 404 and not 401: the token is valid, but has no right to any of these.
    for path in ["/v1/capabilities", "/v1/sessions", "/v1/providers"] {
        assert_eq!(get(&service, path, &token), 404, "{path}");
        assert_eq!(get(&service, path, &other), 401, "{path}");
    }
    assert_eq!(upgrade(&service, &token), 404);
    assert_eq!(status(&redeem_grant(&service, &grant, 1)), 403);
}

#[test]
fn a_slow_disk_limits_waiting_pairings_and_loses_none() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grants = [player(&service), player(&service), player(&service)];
    let slots = &pairings(&service).redeems;
    let held = pairings(&service).store.hold_disk();
    thread::scope(|scope| {
        let waiting = [&grants[0], &grants[1]].map(|grant| {
            let service = &service;
            scope.spawn(move || redeem_grant(service, grant, 1))
        });
        wait_for("both slots", || slots.available_permits() == 0);
        let refused = redeem_grant(&service, &grants[2], 1);
        assert_eq!(status(&refused), 429);
        assert!(refused.contains("Retry-After: "));
        // None of these needs the disk.
        let invalid = redeem_secret(&service, &URL_SAFE_NO_PAD.encode([9; 32]), 1);
        assert_eq!(status(&invalid), 403);
        let token = pair(&service, &narrow(&service));
        assert_eq!(get(&service, "/v1/capabilities", &token), 200);
        for waiting in waiting {
            let response = waiting.join().unwrap();
            assert_eq!(status(&response), 503);
            assert!(response.contains("Retry-After: "));
        }
    });
    assert_eq!(slots.available_permits(), 0, "the saves still wait");
    drop(held);
    wait_for("the saves", || slots.available_permits() == REDEEM_SLOTS);
    for grant in &grants {
        let token = pair(&service, grant);
        assert_eq!(get(&service, "/v1/capabilities", &token), 404);
    }
}

#[test]
fn a_pairing_that_is_not_saved_is_unavailable_and_keeps_the_grant() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    // A directory under the temporary name makes every save fail.
    let blocker = fixture.path.join("controllers.json.tmp");
    fs::create_dir(&blocker).unwrap();
    assert_eq!(status(&redeem_grant(&service, &grant, 1)), 503);
    fs::remove_dir(&blocker).unwrap();
    pair(&service, &grant);

    let problem = |error: RedeemError| Problem::from(error);
    assert!(matches!(
        problem(RedeemError::ClockBehind),
        Problem::Unavailable
    ));
    assert!(matches!(
        problem(PairingError::Capacity.into()),
        Problem::RateLimited
    ));
    assert!(matches!(
        problem(PairingError::InvalidGrant.into()),
        Problem::InvalidGrant
    ));
}
