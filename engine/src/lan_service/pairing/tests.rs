use super::*;
use crate::{
    lan::{AccessList, Permission, Secret},
    lan_service::{
        http, keepalive,
        player::{orders::Slot, remote::PlayerLink},
        ws, PairingHandoff,
    },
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
pub(in crate::lan_service) struct Fixture {
    pub(in crate::lan_service) path: PathBuf,
    pub(in crate::lan_service) listener: TcpListener,
    pub(in crate::lan_service) leaf: CertificateDer<'static>,
    key: Vec<u8>,
}

impl Fixture {
    pub(in crate::lan_service) fn new() -> Self {
        Self::below(&std::env::temp_dir())
    }

    /// For a test in which a save has only about a second. On a busy disk, a single one can
    /// take longer. In memory, it waits only for what the test itself holds.
    fn in_memory() -> Self {
        Self::below(std::path::Path::new("/dev/shm"))
    }

    fn below(parent: &std::path::Path) -> Self {
        let params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        Self::with(&params, parent)
    }

    /// Its certificate is valid for ten days, and ended a year ago or begins in a year.
    pub(in crate::lan_service) fn dated(is_ended: bool) -> Self {
        let now = i64::try_from(ClockSample::now().unwrap().unix_seconds).unwrap();
        let begins = now + if is_ended { -375 } else { 365 } * 24 * 60 * 60;
        let time = |at| {
            let at = x509_parser::time::ASN1Time::from_timestamp(at).unwrap();
            at.to_datetime()
        };
        let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        params.not_before = time(begins);
        params.not_after = time(begins + 10 * 24 * 60 * 60);
        Self::with(&params, &std::env::temp_dir())
    }

    fn with(params: &rcgen::CertificateParams, parent: &std::path::Path) -> Self {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).unwrap();
        let path = parent.join(format!(
            "cassist-synthetic-service-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        Self {
            path,
            listener: TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap(),
            leaf: certificate.into(),
            key: key.serialize_der(),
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

    /// Without a listener.
    pub(in crate::lan_service) fn state(&self) -> State {
        let address = self.address();
        let origin = format!("https://{address}");
        let (identity, _) =
            Identity::configure(address, &origin, self.leaf.clone(), &self.key()).unwrap();
        open_at(
            identity,
            &origin,
            self.directory(),
            given(None),
            &Arc::default(),
        )
        .unwrap()
    }

    /// Hands over a copy of the bound listener. Binding the port again could
    /// fail while a process that another test starts still holds a copy.
    pub(in crate::lan_service) fn start(&self) -> Result<LocalService, PairingStartError> {
        self.start_after(&Arc::default())
    }

    /// In the process of an earlier service, whose removals these are.
    fn start_after(&self, removals: &Arc<Removals>) -> Result<LocalService, PairingStartError> {
        let address = self.address();
        let origin = format!("https://{address}");
        let (identity, tls) =
            Identity::configure(address, &origin, self.leaf.clone(), &self.key()).unwrap();
        let state = open(identity, self.directory(), given(None), removals)?;
        LocalService::listen_with_pairings(self.listener.try_clone().unwrap(), state, tls)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Longer than any save here takes.
const LONG: Duration = Duration::from_secs(20);

/// Opens the pairing directory again, as the owner does after a revocation.
fn reopen(fixture: &Fixture) -> impl FnOnce() -> io::Result<OwnedFd> + Send + 'static {
    let path = fixture.path.clone();
    move || File::open(path).map(OwnedFd::from)
}

/// A result arrives just before its slot is free again.
fn wait_for_revoke_slots(service: &LocalService) {
    wait_for("revocation slots", || {
        pairings(service).revokes.available_permits() == REVOKE_SLOTS
    });
}

fn revoke(service: &LocalService, fixture: &Fixture, id: GrantId) -> (bool, RevocationSave) {
    let revocation = service.revoke_grant_saved(id, reopen(fixture)).unwrap();
    (revocation.found, revocation.wait(LONG).unwrap())
}

/// Whether the stored file names this grant.
fn stores(fixture: &Fixture, id: GrantId) -> bool {
    fs::read_to_string(fixture.path.join("controllers.json"))
        .unwrap()
        .contains(&id.wire())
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
    service.shutdown().unwrap();

    fs::set_permissions(&fixture.path, Permissions::from_mode(0o755)).unwrap();
    let address = fixture.address();
    let result = LocalService::bind_with_pairings(
        address,
        &format!("https://{address}"),
        fixture.leaf.clone(),
        fixture.key(),
        fixture.directory(),
        None,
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
    service.shutdown().unwrap();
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
pub(in crate::lan_service) fn exchange(service: &LocalService, request: &str) -> String {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (mut client, mut server) = duplex(32 * 1024);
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

/// The dates of the certificate refuse nobody. What else can go wrong still does.
#[test]
fn a_certificate_with_wrong_dates_refuses_no_device() {
    for is_ended in [true, false] {
        let fixture = Fixture::dated(is_ended);
        let service = fixture.start().unwrap();
        let token = pair(&service, &player(&service));
        assert_eq!(get(&service, "/v1/capabilities", &token), 200);
        assert_eq!(upgrade(&service, &token), 101);
        // The regular maintenance ends no connection either.
        let bearer = Secret::parse(&token).unwrap();
        let socket = ws::Admission::new(&service.state, bearer, false, false, false).unwrap();
        service.state.maintain_authority(true);
        assert!(!socket.is_invalidated());
        service.state.count_open_connections(|| service.state.now());
        assert!(!socket.is_invalidated());
        // Each device has one connection at a time.
        drop(socket);
        assert_eq!(upgrade(&service, &token), 101);
        let unknown = URL_SAFE_NO_PAD.encode([7; 32]);
        assert_eq!(get(&service, "/v1/capabilities", &unknown), 401);
        service.shutdown().unwrap();
        // After a new start, too.
        let service = fixture.start().unwrap();
        assert_eq!(upgrade(&service, &token), 101);
        // A clock that cannot be read ends every connection, as before.
        let bearer = Secret::parse(&token).unwrap();
        let socket = ws::Admission::new(&service.state, bearer, false, false, false).unwrap();
        {
            let mut authority = service.state.authority().unwrap();
            let failed = Err(PairingError::Unavailable);
            service.state.maintain_locked(&mut authority, false, failed);
        }
        assert!(socket.is_invalidated());
        drop(socket);
        // So does an authority in which a thread has failed.
        let bearer = Secret::parse(&token).unwrap();
        let socket = ws::Admission::new(&service.state, bearer, false, false, false).unwrap();
        panic_holding(|| service.state.authority.lock().unwrap());
        service.state.maintain_authority(false);
        assert!(socket.is_invalidated());
        assert_eq!(upgrade(&service, &token), 503);
    }
}

fn body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn issue(service: &LocalService, acl: AccessList) -> PairingHandoff {
    service.issue_grant(Permission::Control, acl).unwrap()
}

pub(in crate::lan_service) fn player(service: &LocalService) -> PairingHandoff {
    issue(service, AccessList::for_local_player())
}

/// A grant whose controller is never stored.
fn narrow(service: &LocalService) -> PairingHandoff {
    let acl = AccessList::new(&["target"], &["source"], &["graph"], &[]).unwrap();
    issue(service, acl)
}

pub(in crate::lan_service) fn redeem_request(
    service: &LocalService,
    grant: &str,
    nonce: u8,
) -> String {
    let nonce = URL_SAFE_NO_PAD.encode([nonce; 32]);
    let body = serde_json::json!({"grant": grant, "retryNonce": nonce}).to_string();
    format!(
        "POST /v1/pairing HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        service.address,
        body.len()
    )
}

fn redeem_secret(service: &LocalService, grant: &str, nonce: u8) -> String {
    exchange(service, &redeem_request(service, grant, nonce))
}

fn redeem_grant(service: &LocalService, grant: &PairingHandoff, nonce: u8) -> String {
    redeem_secret(service, &secret(grant), nonce)
}

/// Pairs, and returns the access token.
pub(in crate::lan_service) fn pair(service: &LocalService, grant: &PairingHandoff) -> String {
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

pub(in crate::lan_service) fn upgrade_request(service: &LocalService, token: &str) -> String {
    format!(
        "GET /v1/app HTTP/1.1\r\nHost: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Protocol: cassist.app.v1\r\nAuthorization: Bearer {token}\r\n\r\n",
        service.address
    )
}

fn upgrade(service: &LocalService, token: &str) -> u16 {
    status(&exchange(service, &upgrade_request(service, token)))
}

fn pairings(service: &LocalService) -> &Pairings {
    service.state.pairings.as_ref().unwrap()
}

fn parts(error: &io::Error) -> &PairingShutdownError {
    error.get_ref().unwrap().downcast_ref().unwrap()
}

pub(in crate::lan_service) fn secret(grant: &PairingHandoff) -> String {
    let envelope: Value = serde_json::from_slice(&grant.envelope).unwrap();
    envelope["grant"].as_str().unwrap().to_owned()
}

/// Starts or joins the save of a pairing, as the handler does, without a wait.
fn start_save(
    state: &Arc<State>,
    grant: &PairingHandoff,
    nonce: u8,
) -> Result<watch::Receiver<SaveResult>, Problem> {
    let request = PairingRequest {
        grant: Secret::parse(&secret(grant)).unwrap(),
        retry_nonce: Secret::parse(&URL_SAFE_NO_PAD.encode([nonce; 32])).unwrap(),
        introduction: crate::lan::Introduction::default(),
        browser: None,
    };
    start_or_join(state, &Arc::new(request), None)
}

/// Another thread panics while it holds what `hold` returns.
fn panic_holding<T>(hold: impl FnOnce() -> T + Send) {
    thread::scope(|scope| {
        let panicked = scope.spawn(|| {
            let _held = hold();
            panic!("synthetic panic");
        });
        assert!(panicked.join().is_err());
    });
}

fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < limit, "timed out: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_stored_token_survives_a_restart_and_opens_only_the_app_socket() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    let token = pair(&service, &grant);
    assert_eq!(pair(&service, &grant), token, "a replay");
    let other = pair(&service, &narrow(&service));
    assert_eq!(get(&service, "/v1/capabilities", &other), 200);
    service.shutdown().unwrap();

    let service = fixture.start().unwrap();
    // 404 and not 401: the token is valid, but has no right to the others.
    for (path, expected) in [
        ("/v1/capabilities", 200),
        ("/v1/sessions", 404),
        ("/v1/providers", 404),
    ] {
        assert_eq!(get(&service, path, &token), expected, "{path}");
        assert_eq!(get(&service, path, &other), 401, "{path}");
    }
    assert_eq!(upgrade(&service, &token), 101);
    assert_eq!(upgrade(&service, &other), 401);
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
        assert_eq!(get(&service, "/v1/capabilities", &token), 200);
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
        problem(PairingError::Capacity.into()),
        Problem::RateLimited
    ));
    assert!(matches!(
        problem(PairingError::InvalidGrant.into()),
        Problem::InvalidGrant
    ));
}

#[test]
fn a_revocation_reports_whether_it_was_saved_and_where() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    let token = pair(&service, &grant);
    let blocker = fixture.path.join("controllers.json.tmp");
    fs::create_dir(&blocker).unwrap();
    let (found, save) = revoke(&service, &fixture, grant.id);
    let RevocationSave::NotSaved(Some(error)) = save else {
        panic!("{save:?}");
    };
    assert!(found);
    assert_eq!(error.category(), "pairing_save_failed");
    assert_eq!(get(&service, "/v1/capabilities", &token), 401);
    assert!(stores(&fixture, grant.id));
    fs::remove_dir(&blocker).unwrap();
    let repeated = revoke(&service, &fixture, grant.id);
    assert_eq!(repeated, (false, RevocationSave::Saved));
    assert!(!stores(&fixture, grant.id));

    wait_for_revoke_slots(&service);
    let elsewhere = Fixture::new();
    let replaced = (false, RevocationSave::DirectoryReplaced);
    assert_eq!(revoke(&service, &elsewhere, grant.id), replaced);
    let missing = service.revoke_grant_saved(grant.id, || Err(io::ErrorKind::NotFound.into()));
    let save = missing.unwrap().wait(LONG).unwrap();
    assert_eq!(save, RevocationSave::DirectoryReplaced);
}

#[test]
fn a_revocation_closes_sockets_while_the_disk_hangs() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let [first, second, last] = [(); 3].map(|()| narrow(&service));
    let stored = player(&service);
    let tokens = [&first, &second, &last].map(|grant| pair(&service, grant));
    let stored_token = pair(&service, &stored);
    let socket = |token: &str| {
        let bearer = Secret::parse(token).unwrap();
        ws::Admission::new(&service.state, bearer, false, false, false).unwrap()
    };
    let slots = &pairings(&service).revokes;
    wait_for("the redemption", || {
        pairings(&service).redeems.available_permits() == REDEEM_SLOTS
    });
    let held = pairings(&service).store.hold_disk();
    let waiting = service
        .revoke_grant_saved(first.id, reopen(&fixture))
        .unwrap();
    let open = socket(&tokens[1]);
    let player_socket = socket(&stored_token);
    let also_waiting = service
        .revoke_grant_saved(second.id, reopen(&fixture))
        .unwrap();
    assert!(open.is_invalidated());
    assert_eq!(slots.available_permits(), 0);
    drop(open);
    assert!(!player_socket.is_invalidated());

    // No slot is left. Only the save is missing.
    let open = socket(&tokens[2]);
    for (id, token) in [(last.id, &tokens[2]), (stored.id, &stored_token)] {
        let not_saved = (true, RevocationSave::NotSaved(None));
        assert_eq!(revoke(&service, &fixture, id), not_saved);
        assert_eq!(get(&service, "/v1/capabilities", token), 401);
    }
    assert!(open.is_invalidated());
    assert!(player_socket.is_invalidated());
    assert!(service.paired_controllers().unwrap().is_empty());
    let waiting = waiting.wait(Duration::ZERO).unwrap_err();
    assert!(waiting.found);

    drop(held);
    for waiting in [waiting, also_waiting] {
        assert_eq!(waiting.wait(LONG).unwrap(), RevocationSave::Saved);
    }
    wait_for("a free slot", || slots.available_permits() > 0);
    let repeated = revoke(&service, &fixture, stored.id);
    assert_eq!(repeated, (false, RevocationSave::Saved));
    assert!(!stores(&fixture, stored.id));
}

#[test]
fn a_late_pairing_is_listed_recoverable_and_revocable() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    let held = pairings(&service).store.hold_disk();
    assert_eq!(status(&redeem_grant(&service, &grant, 1)), 503);
    assert!(service.paired_controllers().unwrap().is_empty());
    drop(held);
    wait_for("the late pairing", || {
        !service.paired_controllers().unwrap().is_empty()
    });
    let list = service.paired_controllers().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].grant_id, grant.id);
    let token = pair(&service, &grant);
    assert_eq!(get(&service, "/v1/capabilities", &token), 200);
    let revoked = revoke(&service, &fixture, grant.id);
    assert_eq!(revoked, (true, RevocationSave::Saved));
    assert!(service.paired_controllers().unwrap().is_empty());
    assert_eq!(get(&service, "/v1/capabilities", &token), 401);
}

#[test]
fn a_grant_revoked_while_its_pairing_waits_leaves_no_controller() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    let held = pairings(&service).store.hold_disk();
    thread::scope(|scope| {
        let redeeming = scope.spawn(|| redeem_grant(&service, &grant, 1));
        wait_for("the redemption", || {
            pairings(&service).redeems.available_permits() < REDEEM_SLOTS
        });
        let revocation = service
            .revoke_grant_saved(grant.id, reopen(&fixture))
            .unwrap();
        assert!(revocation.found);
        drop(held);
        assert_eq!(revocation.wait(LONG).unwrap(), RevocationSave::Saved);
        // 503 only if this machine is so slow that the client's wait ended.
        assert!(matches!(status(&redeeming.join().unwrap()), 403 | 503));
    });
    wait_for("the redemption", || {
        pairings(&service).redeems.available_permits() == REDEEM_SLOTS
    });
    assert!(service.paired_controllers().unwrap().is_empty());
    assert!(!stores(&fixture, grant.id));
    assert_eq!(status(&redeem_grant(&service, &grant, 1)), 403);
}

#[test]
fn the_list_shows_when_and_how_each_controller_was_paired() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let before = ClockSample::now().unwrap().unix_seconds;
    let control = player(&service);
    pair(&service, &control);
    let read = service
        .issue_grant(Permission::Read, AccessList::for_local_player())
        .unwrap();
    pair(&service, &read);
    pair(&service, &narrow(&service)); // Not stored, so not listed.
    let after = ClockSample::now().unwrap().unix_seconds;
    let list = service.paired_controllers().unwrap();
    let days = |c: &PairedController| c.ends_after_seconds.div_ceil(24 * 60 * 60);
    assert!(list.iter().all(|c| days(c) == 90));
    let shown: Vec<_> = list.iter().map(|c| (c.grant_id, c.permission)).collect();
    let expected = [
        (read.id, Permission::Read),
        (control.id, Permission::Control),
    ];
    assert_eq!(shown, expected, "newest first");
    let numbers: Vec<_> = list.iter().map(|c| c.number).collect();
    assert_eq!(numbers, [2, 1], "only stored controllers have one");
    assert!(list.iter().all(|c| c.name.is_empty()));
    for controller in &list {
        assert!((before..=after).contains(&controller.paired_at_unix_seconds));
        assert_eq!(controller.last_used_at_unix_seconds, None);
        assert_eq!(controller.no_access, None);
    }
    service.shutdown().unwrap();
    let service = fixture.start().unwrap();
    let listed = || {
        let mut again = service.paired_controllers().unwrap();
        // Some seconds may have passed.
        for (now, before) in again.iter_mut().zip(&list) {
            assert!(before.ends_after_seconds - now.ends_after_seconds < 60);
            now.ends_after_seconds = before.ends_after_seconds;
        }
        again
    };
    assert_eq!(listed(), list);

    let id = list[1].controller_id;
    let revocation = service.revoke_controller_saved(id, reopen(&fixture));
    let save = revocation.unwrap().wait(LONG).unwrap();
    assert_eq!(save, RevocationSave::Saved);
    assert_eq!(listed(), list[..1]);
}

/// Leaves a revocation that is in effect, but not saved.
fn unsaved_revocation(service: &LocalService, fixture: &Fixture) -> GrantId {
    let grant = player(service);
    pair(service, &grant);
    let blocker = fixture.path.join("controllers.json.tmp");
    fs::create_dir(&blocker).unwrap();
    let (_, save) = revoke(service, fixture, grant.id);
    assert!(matches!(save, RevocationSave::NotSaved(Some(_))));
    fs::remove_dir(&blocker).unwrap();
    assert!(stores(fixture, grant.id));
    grant.id
}

#[test]
fn the_keeper_retries_an_unsaved_revocation() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let id = unsaved_revocation(&service, &fixture);
    // The service's own keeper does the same, but only after a minute.
    let keeper = Keeper::start(&service.state, Duration::from_millis(10)).unwrap();
    wait_for("the retry", || !stores(&fixture, id));
    drop(keeper);
}

#[test]
fn only_a_shutdown_makes_a_last_save() {
    for shutdown in [true, false] {
        let fixture = Fixture::new();
        let service = fixture.start().unwrap();
        let id = unsaved_revocation(&service, &fixture);
        if shutdown {
            service.shutdown().unwrap();
            assert!(!stores(&fixture, id));
            // Free at once, without any wait here.
            fixture.start().unwrap().shutdown().unwrap();
        } else {
            drop(service);
            wait_for("a free directory", || fixture.start().is_ok());
            assert!(stores(&fixture, id));
        }
    }
}

#[test]
fn a_shutdown_ends_in_time_while_the_disk_hangs() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let state = Arc::clone(&service.state);
    let held = state.pairings.as_ref().unwrap().store.hold_disk();
    let begin = Instant::now();
    let error = service.shutdown().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    let parts = parts(&error);
    assert!(parts.service.is_none());
    assert_eq!(parts.save, Some(ShutdownSaveError::NotConfirmed));
    assert!(parts.directory_in_use);
    // The player has ten seconds.
    assert!(begin.elapsed() < Duration::from_secs(8));
    assert_eq!(category(fixture.start()), "pairing_store_in_use");
    drop(held);
    drop(state);
    wait_for("a free directory", || fixture.start().is_ok());
}

#[test]
fn a_retry_joins_the_save_of_its_grant() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let state = &service.state;
    let grants = [player(&service), player(&service), player(&service)];
    let slots = &pairings(&service).redeems;
    let held = pairings(&service).store.hold_disk();
    let first = start_save(state, &grants[0], 1).unwrap();
    let retry = start_save(state, &grants[0], 1).unwrap();
    let wrong_nonce = start_save(state, &grants[0], 2).unwrap();
    assert_eq!(slots.available_permits(), REDEEM_SLOTS - 1);
    let other = start_save(state, &grants[1], 1).unwrap();
    assert_eq!(slots.available_permits(), 0);
    assert!(matches!(
        start_save(state, &grants[2], 1),
        Err(Problem::RateLimited)
    ));
    // Still possible when every slot is taken.
    drop(start_save(state, &grants[0], 1).unwrap());
    drop(held);
    wait_for("the saves", || slots.available_permits() == REDEEM_SLOTS);
    for result in [first, retry, wrong_nonce, other] {
        assert_eq!(*result.borrow(), Some(Ok(())));
    }
    assert_eq!(status(&redeem_grant(&service, &grants[0], 2)), 403);
    pair(&service, &grants[0]);
    pair(&service, &grants[2]);
}

#[test]
fn revocations_are_saved_while_all_pairing_slots_wait() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let old = player(&service);
    pair(&service, &old);
    let grants = [player(&service), player(&service)];
    let slots = &pairings(&service).redeems;
    wait_for("the redemption", || {
        slots.available_permits() == REDEEM_SLOTS
    });
    let held = pairings(&service).store.hold_disk();
    let saves = grants
        .each_ref()
        .map(|grant| start_save(&service.state, grant, 1).unwrap());
    assert_eq!(slots.available_permits(), 0);
    let revocation = service
        .revoke_grant_saved(old.id, reopen(&fixture))
        .unwrap();
    // It has a place of its own, so it waits instead of giving up.
    let revocation = revocation.wait(Duration::ZERO).unwrap_err();
    drop(held);
    assert_eq!(revocation.wait(LONG).unwrap(), RevocationSave::Saved);
    wait_for("the saves", || slots.available_permits() == REDEEM_SLOTS);
    for save in saves {
        assert_eq!(*save.borrow(), Some(Ok(())));
    }
    assert!(!stores(&fixture, old.id));
}

#[test]
fn a_revocation_between_the_save_and_the_reply_withholds_the_token() {
    use std::future::Future;
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    let request = redeem_request(&service, &secret(&grant), 1);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let response = runtime.block_on(async {
        let (mut client, mut server) = duplex(32 * 1024);
        client.write_all(request.as_bytes()).await.unwrap();
        {
            let mut serve = std::pin::pin!(http::serve(&mut server, &service.state));
            let waits = std::future::poll_fn(|cx| {
                // The disk hangs for as long as this first step takes.
                let _held = pairings(&service).store.hold_disk();
                std::task::Poll::Ready(serve.as_mut().poll(cx).is_pending())
            });
            assert!(waits.await);
            // The handler does not run meanwhile, as this blocks its thread.
            wait_for("the save", || {
                !service.paired_controllers().unwrap().is_empty()
            });
            let revoked = revoke(&service, &fixture, grant.id);
            assert_eq!(revoked, (true, RevocationSave::Saved));
            serve.await.unwrap();
        }
        drop(server);
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        response
    });
    assert_eq!(status(&response), 403);
    assert!(!response.contains("accessToken"));
}

#[test]
fn the_directory_is_opened_again_only_after_the_save() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    pair(&service, &grant);
    let (tell, seen) = mpsc::channel();
    let open = reopen(&fixture);
    let (file, id) = (fixture.path.join("controllers.json"), grant.id.wire());
    let revocation = service.revoke_grant_saved(grant.id, move || {
        let stored = fs::read_to_string(file)?.contains(&id);
        tell.send(stored).unwrap();
        open()
    });
    let save = revocation.unwrap().wait(LONG).unwrap();
    assert_eq!(save, RevocationSave::Saved);
    assert_eq!(seen.try_recv(), Ok(false));
}

#[test]
fn a_revoked_controller_loses_its_socket_while_the_disk_hangs() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    pair(&service, &player(&service));
    let response = body(&redeem_grant(&service, &player(&service), 1));
    let id = ControllerId::parse(response["controllerId"].as_str().unwrap()).unwrap();
    let bearer = Secret::parse(response["accessToken"].as_str().unwrap()).unwrap();
    let socket = ws::Admission::new(&service.state, bearer, false, false, false).unwrap();
    let held = pairings(&service).store.hold_disk();
    let revocation = service
        .revoke_controller_saved(id, reopen(&fixture))
        .unwrap();
    assert!(revocation.found);
    assert!(socket.is_invalidated());
    drop(held);
    assert_eq!(revocation.wait(LONG).unwrap(), RevocationSave::Saved);
    assert_eq!(service.paired_controllers().unwrap().len(), 1);
}

/// A `Held` is all that the player keeps of this service for a call.
#[test]
fn a_command_that_the_player_still_has_does_not_keep_the_directory() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    pair(&service, &player(&service));
    let id = service.paired_controllers().unwrap()[0].controller_id;
    let orders = service.state.app.controllers().get(id);
    let command = orders.open(Slot::Command, orders.number()).ok().unwrap();
    drop(orders);
    service.shutdown().unwrap();
    let again = fixture.start().unwrap();
    assert_eq!(again.paired_controllers().unwrap().len(), 1);
    drop(command);
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;

/// An app socket over real TLS that offers the player extension.
async fn player_socket(service: &LocalService, fixture: &Fixture, token: &str) -> Socket {
    player_socket_at(service.address, service, fixture, token).await
}

async fn connect_tls(
    address: SocketAddr,
    fixture: &Fixture,
) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(fixture.leaf.clone()).unwrap();
    let mut config =
        rustls::ClientConfig::builder_with_provider(crate::lan_service::tls_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let name = rustls::pki_types::ServerName::try_from("127.0.0.1").unwrap();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    connector.connect(name, socket).await.unwrap()
}

/// `address` can be that of a listener in the test itself.
async fn player_socket_at(
    address: SocketAddr,
    service: &LocalService,
    fixture: &Fixture,
    token: &str,
) -> Socket {
    let mut tls = connect_tls(address, fixture).await;
    let request = format!(
        "GET /v1/app HTTP/1.1\r\nHost: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Protocol: cassist.app.v1\r\nCassist-Local-Player: 1\r\n\
         Authorization: Bearer {token}\r\n\r\n",
        service.address
    );
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(tls.read_u8().await.unwrap());
    }
    let head = String::from_utf8(head).unwrap();
    assert!(head.starts_with("HTTP/1.1 101 "));
    assert_eq!(head.matches("\r\nCassist-Local-Player: 1\r\n").count(), 1);
    let role = tokio_tungstenite::tungstenite::protocol::Role::Client;
    let mut socket = Socket::from_raw_socket(tls, role, None).await;
    assert_eq!(answer(&mut socket).await["maxInFlight"], 4);
    socket
}

async fn say(socket: &mut Socket, message: Value) {
    use futures_util::SinkExt as _;
    let message = tokio_tungstenite::tungstenite::Message::Text(message.to_string().into());
    socket.send(message).await.unwrap();
}

async fn ask(socket: &mut Socket, id: u32, op: &str, body: Value) {
    let request =
        serde_json::json!({"type":"request","id":id,"op":op,"timeoutMs":5000,"body":body});
    say(socket, request).await;
}

async fn command(socket: &mut Socket, id: u32, kind: &str) {
    let body = serde_json::json!({"kind":kind});
    ask(socket, id, "localplayer.command", body).await;
}

async fn answer(socket: &mut Socket) -> Value {
    use futures_util::StreamExt as _;
    let message = socket.next().await.unwrap().unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

/// Registers a watch, acknowledges it and gives its first snapshot.
async fn start_watch(socket: &mut Socket, id: u32) -> Value {
    ask(socket, id, "localplayer.watch", serde_json::json!({})).await;
    let mut reply = answer(socket).await;
    assert_eq!(reply["id"], id);
    let watch = &reply["body"]["watchId"];
    let ack = serde_json::json!({"type":"watchAck","watchId":watch,"sequence":0});
    say(socket, ack).await;
    reply["body"]["snapshot"].take()
}

/// Reads and acknowledges until all of these have come: the outcome of a command,
/// and an event with a state. They may come in either order.
async fn outcome_and_state(socket: &mut Socket, id: u32, state: &str) -> Value {
    outcome_and_snapshot(socket, id, |snapshot| snapshot["state"] == state).await
}

async fn outcome_and_snapshot(
    socket: &mut Socket,
    id: u32,
    matches: impl Fn(&Value) -> bool,
) -> Value {
    let (mut accepted, mut shown) = (false, None);
    loop {
        let message = answer(socket).await;
        if message["type"] == "watchEvent" {
            let (watch, sequence) = (&message["watchId"], &message["sequence"]);
            let ack = serde_json::json!({"type":"watchAck","watchId":watch,"sequence":sequence});
            say(socket, ack).await;
            if shown.is_none() && matches(&message["snapshot"]) {
                shown = Some(message["snapshot"].clone());
            }
        } else {
            let outcome = serde_json::json!({"outcome":"accepted"});
            let expected = serde_json::json!({"type":"result","id":id,"body":outcome});
            assert_eq!(message, expected);
            accepted = true;
        }
        if accepted {
            if let Some(shown) = shown.take() {
                return shown;
            }
        }
    }
}

/// A real player with one file, and the runtime that belongs to it.
pub(in crate::lan_service) struct RealPlayer {
    fixture: crate::local_player::fixture::Fixture,
    runtime: tokio::runtime::Runtime,
    link: PlayerLink,
}

impl RealPlayer {
    pub(in crate::lan_service) fn new() -> Self {
        let fixture = crate::local_player::fixture::Fixture::new();
        fixture.file("synthetic.flac");
        Self::with_fixture(fixture)
    }

    fn with_fixture(fixture: crate::local_player::fixture::Fixture) -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let link = PlayerLink::new(fixture.player(), runtime.handle().clone());
        Self {
            fixture,
            runtime,
            link,
        }
    }

    /// As the process with the player does it.
    pub(in crate::lan_service) fn start(
        &self,
        fixture: &Fixture,
    ) -> Result<LocalService, PairingStartError> {
        LocalService::start_with_pairings(
            fixture.listener.try_clone().unwrap(),
            &format!("https://{}", fixture.address()),
            fixture.leaf.clone(),
            fixture.key(),
            fixture.directory(),
            Some(&self.link),
        )
    }

    fn run<T>(&self, steps: impl std::future::Future<Output = T>) -> T {
        self.runtime
            .block_on(async { timeout(LONG, steps).await.unwrap() })
    }
}

#[test]
fn only_a_service_with_a_player_offers_it() {
    let real = RealPlayer::new();
    let fixture = Fixture::new();
    let without = fixture.start().unwrap();
    assert!(!without.offers_player());
    without.shutdown().unwrap();
    let with = real.start(&fixture).unwrap();
    assert!(with.offers_player());
    with.shutdown().unwrap();
}

/// Its tools do not exist, so the play is carried out and then fails.
#[test]
fn a_device_plays_stops_and_sees_the_end_of_the_real_player() {
    let real = RealPlayer::new();
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let token = pair(&service, &player(&service));
    real.run(async {
        let mut socket = player_socket(&service, &fixture, &token).await;
        assert_eq!(start_watch(&mut socket, 1).await["state"], "stopped");
        ask(&mut socket, 2, "localplayer.browse", serde_json::json!({})).await;
        let list = answer(&mut socket).await;
        let item = &list["body"]["items"][0];
        assert_eq!(item["title"], "synthetic");

        let play = serde_json::json!({"kind":"play","id":item["id"]});
        ask(&mut socket, 3, "localplayer.command", play).await;
        let failed = outcome_and_state(&mut socket, 3, "failed").await;
        assert_eq!(failed["track"]["title"], "synthetic");
        assert!(failed["error"].is_string());

        command(&mut socket, 4, "stop").await;
        let stopped = outcome_and_state(&mut socket, 4, "stopped").await;
        assert_eq!(stopped["track"], Value::Null);

        // Every other command also reaches the player, which plays nothing now.
        for (id, kind) in (5..).zip(["pause", "resume", "next", "previous"]) {
            command(&mut socket, id, kind).await;
            assert_eq!(answer(&mut socket).await["body"]["reason"], "not_active");
        }
        let seek = serde_json::json!({"kind":"seek","positionMs":0,"trackInstance":1});
        ask(&mut socket, 9, "localplayer.command", seek).await;
        assert_eq!(answer(&mut socket).await["body"]["reason"], "not_active");

        real.fixture.end();
        let end = answer(&mut socket).await;
        assert_eq!(end["type"], "watchEnd");
        assert_eq!(end["code"], "unavailable");
        command(&mut socket, 10, "stop").await;
        assert_eq!(answer(&mut socket).await["code"], "unavailable");
    });
    service.shutdown().unwrap();
}

#[test]
fn revoking_a_paired_watch_does_not_stop_the_other_controllers_music() {
    use futures_util::StreamExt as _;
    use serde_json::json;

    let library = crate::local_player::fixture::Fixture::silent();
    library.file("synthetic.flac");
    let real = RealPlayer::with_fixture(library);
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let first = pair(&service, &player(&service));
    let id = service.paired_controllers().unwrap()[0].controller_id;
    let second = pair(&service, &player(&service));
    real.run(async {
        let mut a = player_socket(&service, &fixture, &first).await;
        assert_eq!(start_watch(&mut a, 1).await["state"], "stopped");
        ask(&mut a, 2, "localplayer.browse", json!({})).await;
        let list = answer(&mut a).await;
        let item = &list["body"]["items"][0];
        assert_eq!(item["title"], "synthetic");
        let play = json!({"kind":"play","id":item["id"]});
        ask(&mut a, 3, "localplayer.command", play).await;
        let playing = outcome_and_state(&mut a, 3, "playing").await;
        let instance = playing["track"]["trackInstance"].as_u64().unwrap();

        // A revoked watch gets no final event, not even a watchEnd.
        assert!(service.revoke_controller(id).unwrap());
        assert!(matches!(a.next().await, None | Some(Err(_))));

        let mut b = player_socket(&service, &fixture, &second).await;
        let current = start_watch(&mut b, 1).await;
        assert_eq!(current["state"], "playing");
        assert_eq!(current["track"]["title"], "synthetic");
        assert_eq!(current["track"]["trackInstance"], instance);
        command(&mut b, 2, "pause").await;
        let paused = outcome_and_state(&mut b, 2, "paused").await;
        assert_eq!(paused["track"]["trackInstance"], instance);
        command(&mut b, 3, "stop").await;
        outcome_and_state(&mut b, 3, "stopped").await;
    });
    service.shutdown().unwrap();
    real.fixture.end();
}

#[test]
fn stop_clears_real_skip_history_over_a_paired_socket() {
    use serde_json::json;

    let real =
        RealPlayer::with_fixture(crate::local_player::fixture::Fixture::silent_after_bad_file());
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let token = pair(&service, &player(&service));
    real.run(async {
        let mut socket = player_socket(&service, &fixture, &token).await;
        assert_eq!(start_watch(&mut socket, 1).await["state"], "stopped");
        ask(&mut socket, 2, "localplayer.browse", json!({})).await;
        let list = answer(&mut socket).await;
        let album = &list["body"]["items"][0];
        assert_eq!(album["title"], "album");
        ask(
            &mut socket,
            3,
            "localplayer.command",
            json!({"kind":"play","id":album["id"]}),
        )
        .await;
        let playing = outcome_and_snapshot(&mut socket, 3, |s| {
            s["state"] == "playing" && s["queue"]["position"] == 2 && s["skipped"]["count"] == 1
        })
        .await;
        let skip = json!({"count":1,"lastTitle":"01-bad","lastError":"decoder_failed"});
        assert_eq!(playing["skipped"], skip);
        assert_eq!(playing["queue"]["length"], 2);
        assert_eq!(playing["track"]["title"], "02-good");
        let instance = playing["track"]["trackInstance"].as_u64().unwrap();

        command(&mut socket, 4, "pause").await;
        let paused = outcome_and_state(&mut socket, 4, "paused").await;
        assert_eq!(paused["track"]["trackInstance"], instance);
        assert_eq!(paused["queue"], playing["queue"]);
        assert_eq!(paused["skipped"], skip);

        command(&mut socket, 5, "stop").await;
        // Select by state only: filtering for cleared fields could hide a bad publication.
        let stopped = outcome_and_state(&mut socket, 5, "stopped").await;
        for key in ["track", "queue", "skipped"] {
            assert_eq!(stopped.get(key), Some(&Value::Null), "{key}");
        }
    });
    service.shutdown().unwrap();
    real.fixture.end();
}

#[test]
fn a_reconnected_paired_socket_sees_the_current_paused_track() {
    use futures_util::StreamExt as _;
    use serde_json::json;
    use tokio_tungstenite::tungstenite::Message;

    let player_fixture = crate::local_player::fixture::Fixture::silent();
    player_fixture.file("album/01-first.flac");
    player_fixture.file("album/02-second.flac");
    let real = RealPlayer::with_fixture(player_fixture);
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let token = pair(&service, &player(&service));
    real.run(async {
        let watch_op = "localplayer.watch";
        let op = "localplayer.command";
        let seek = |ms, instance| json!({"kind":"seek","positionMs":ms,"trackInstance":instance});
        let mut socket = player_socket(&service, &fixture, &token).await;
        ask(&mut socket, 1, watch_op, json!({})).await;
        let first = answer(&mut socket).await;
        assert_eq!(first["type"], "result");
        assert_eq!(first["id"], 1);
        let original = first["body"]["watchId"].as_str().unwrap();
        assert_eq!(first["body"]["sequence"], 0);
        assert_eq!(first["body"]["snapshot"]["state"], "stopped");
        say(
            &mut socket,
            json!({"type":"watchAck","watchId":original,"sequence":0}),
        )
        .await;
        ask(&mut socket, 2, "localplayer.browse", json!({})).await;
        let list = answer(&mut socket).await;
        let album = &list["body"]["items"][0];
        assert_eq!(album["title"], "album");
        ask(&mut socket, 3, op, json!({"kind":"play","id":album["id"]})).await;
        outcome_and_state(&mut socket, 3, "playing").await;
        command(&mut socket, 4, "pause").await;
        outcome_and_state(&mut socket, 4, "paused").await;
        command(&mut socket, 5, "next").await;
        let second = outcome_and_snapshot(&mut socket, 5, |s| s["queue"]["position"] == 2).await;
        let instance = second["track"]["trackInstance"].as_u64().unwrap();
        ask(&mut socket, 6, op, seek(4_321, instance)).await;
        let before =
            outcome_and_snapshot(&mut socket, 6, |s| s["track"]["positionMs"] == 4_321).await;
        assert_eq!(before["state"], "paused");
        socket.close(None).await.unwrap();
        assert!(matches!(socket.next().await, Some(Ok(Message::Close(_)))));
        drop(socket);

        // The socket changes; the paired service and the player do not.
        let mut socket = player_socket(&service, &fixture, &token).await;
        ask(&mut socket, 1, watch_op, json!({})).await;
        let reply = answer(&mut socket).await;
        assert_eq!(reply["type"], "result");
        assert_eq!(reply["id"], 1);
        let body = &reply["body"];
        let watch = body["watchId"].as_str().unwrap();
        assert_ne!(watch, original);
        assert_eq!(body["sequence"], 0);
        let snapshot = &body["snapshot"];
        assert_eq!(snapshot["state"], "paused");
        assert_eq!(snapshot["controlAllowed"], true);
        assert_eq!(snapshot["queue"]["position"], 2);
        assert_eq!(snapshot["queue"]["length"], 2);
        assert_eq!(snapshot["track"]["title"], "02-second");
        assert_eq!(snapshot["track"]["positionMs"], 4_321);
        let recovered = snapshot["track"]["trackInstance"].as_u64().unwrap();
        assert_eq!(recovered, instance);
        say(
            &mut socket,
            json!({"type":"watchAck","watchId":watch,"sequence":0}),
        )
        .await;

        ask(&mut socket, 2, op, seek(1_234, recovered)).await;
        let (mut accepted, mut changed) = (false, false);
        while !accepted || !changed {
            let message = answer(&mut socket).await;
            if message["type"] == "watchEvent" {
                assert!(!changed);
                assert_eq!(message["watchId"], watch);
                assert_eq!(message["sequence"], 1);
                let shown = &message["snapshot"];
                assert_eq!(shown["state"], "paused");
                assert_eq!(shown["queue"], snapshot["queue"]);
                assert_eq!(shown["track"]["trackInstance"], recovered);
                assert_eq!(shown["track"]["positionMs"], 1_234);
                say(
                    &mut socket,
                    json!({"type":"watchAck","watchId":watch,"sequence":1}),
                )
                .await;
                changed = true;
            } else {
                assert!(!accepted);
                assert_eq!(
                    message,
                    json!({"type":"result","id":2,"body":{"outcome":"accepted"}})
                );
                accepted = true;
            }
        }
        command(&mut socket, 3, "stop").await;
        outcome_and_state(&mut socket, 3, "stopped").await;
    });
    service.shutdown().unwrap();
    real.fixture.end();
}

#[test]
fn previous_uses_the_paused_position_over_a_paired_socket() {
    let player_fixture = crate::local_player::fixture::Fixture::silent();
    for file in ["one", "two", "three"] {
        player_fixture.file(&format!("album/{file}.flac"));
    }
    let real = RealPlayer::with_fixture(player_fixture);
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let token = pair(&service, &player(&service));
    real.run(async {
        let mut socket = player_socket(&service, &fixture, &token).await;
        assert_eq!(start_watch(&mut socket, 1).await["state"], "stopped");
        ask(&mut socket, 2, "localplayer.browse", serde_json::json!({})).await;
        let list = answer(&mut socket).await;
        let album = &list["body"]["items"][0];
        assert_eq!(album["title"], "album");
        let op = "localplayer.command";
        let seek = |ms: u64, instance: u64| {
            serde_json::json!({"kind":"seek","positionMs":ms,"trackInstance":instance})
        };
        let instance = |snapshot: &Value| snapshot["track"]["trackInstance"].as_u64().unwrap();
        let paused_at = |snapshot: &Value, position, ms| {
            assert_eq!(snapshot["state"], "paused");
            assert_eq!(snapshot["queue"]["position"], position);
            assert_eq!(snapshot["track"]["positionMs"], ms);
        };
        ask(&mut socket, 3, op, serde_json::json!({"kind":"play","id":album["id"]})).await;
        outcome_and_state(&mut socket, 3, "playing").await;
        command(&mut socket, 4, "pause").await;
        outcome_and_state(&mut socket, 4, "paused").await;
        command(&mut socket, 5, "next").await;
        let second = outcome_and_snapshot(&mut socket, 5, |s| s["queue"]["position"] == 2).await;
        paused_at(&second, 2, 0);
        let old = instance(&second);

        ask(&mut socket, 6, op, seek(3_001, old)).await;
        let sought = outcome_and_snapshot(&mut socket, 6, |s| s["track"]["positionMs"] == 3_001).await;
        paused_at(&sought, 2, 3_001);
        assert_eq!(instance(&sought), old);
        command(&mut socket, 7, "previous").await;
        let restarted = outcome_and_snapshot(&mut socket, 7, |s| {
            s["track"]["trackInstance"].as_u64().is_some_and(|n| n > old)
        }).await;
        paused_at(&restarted, 2, 0);
        let current = instance(&restarted);

        ask(&mut socket, 8, op, seek(4_000, old)).await;
        assert_eq!(answer(&mut socket).await, serde_json::json!({
            "type":"result", "id":8, "body":{"outcome":"rejected", "reason":"stale_track"}
        }));
        let after_rejection = real.fixture.player().snapshot().unwrap().track.unwrap();
        assert_eq!((after_rejection.instance, after_rejection.position_ms), (current, 0));

        for (id, ms) in [(9, 4_000), (10, 3_000)] {
            ask(&mut socket, id, op, seek(ms, current)).await;
            let sought = outcome_and_snapshot(&mut socket, id, |s| s["track"]["positionMs"] == ms).await;
            paused_at(&sought, 2, ms);
            assert_eq!(instance(&sought), current);
        }
        command(&mut socket, 11, "previous").await;
        let earlier = outcome_and_snapshot(&mut socket, 11, |s| {
            s["track"]["trackInstance"].as_u64().is_some_and(|n| n > current)
        }).await;
        paused_at(&earlier, 1, 0);
        command(&mut socket, 12, "stop").await;
        outcome_and_state(&mut socket, 12, "stopped").await;
    });
    service.shutdown().unwrap();
    real.fixture.end();
}

#[test]
fn a_paired_device_recovers_the_track_after_losing_the_next_reply() {
    use futures_util::StreamExt as _;
    use serde_json::json;
    use tokio_tungstenite::tungstenite::Message;

    let player_fixture = crate::local_player::fixture::Fixture::silent();
    for file in ["01-first", "02-second", "03-third"] {
        player_fixture.file(&format!("album/{file}.flac"));
    }
    let real = RealPlayer::with_fixture(player_fixture);
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let token = pair(&service, &player(&service));
    let controller = service.paired_controllers().unwrap()[0].controller_id;
    let orders = real.link.linked().controllers().get(controller);
    let paused_at = |snapshot: &Value, position, title| {
        assert_eq!(snapshot["state"], "paused");
        assert_eq!(snapshot["queue"]["position"], position);
        assert_eq!(snapshot["queue"]["length"], 3);
        assert_eq!(snapshot["track"]["title"], title);
        snapshot["track"]["trackInstance"].as_u64().unwrap()
    };

    let first = real.run(async {
        let mut setup = player_socket(&service, &fixture, &token).await;
        assert_eq!(start_watch(&mut setup, 1).await["state"], "stopped");
        ask(&mut setup, 2, "localplayer.browse", json!({})).await;
        let list = answer(&mut setup).await;
        let album = &list["body"]["items"][0];
        assert_eq!(album["title"], "album");
        ask(
            &mut setup,
            3,
            "localplayer.command",
            json!({"kind":"play","id":album["id"]}),
        )
        .await;
        outcome_and_state(&mut setup, 3, "playing").await;
        command(&mut setup, 4, "pause").await;
        let paused = outcome_and_state(&mut setup, 4, "paused").await;
        let first = paused_at(&paused, 1, "01-first");
        setup.close(None).await.unwrap();
        while !matches!(setup.next().await.unwrap().unwrap(), Message::Close(_)) {}
        first
    });

    let hold = real.fixture.hold();
    real.run(async {
        let mut old = player_socket(&service, &fixture, &token).await;
        assert!(!orders.is_open(Slot::Command));
        command(&mut old, 1, "next").await;
        // No watch on this socket. This reply follows handover, not completion.
        ask(&mut old, 2, "engine.capabilities", json!({})).await;
        let capabilities = answer(&mut old).await;
        assert_eq!(capabilities["type"], "result");
        assert_eq!(capabilities["id"], 2);
        assert!(orders.is_open(Slot::Command));
        old.close(None).await.unwrap();
        assert!(matches!(old.next().await, Some(Ok(Message::Close(_)))));
        drop(old);
        assert!(orders.is_open(Slot::Command));

        // The original command is still with the player after reconnect.
        let mut current = player_socket(&service, &fixture, &token).await;
        assert!(orders.is_open(Slot::Command));
        ask(&mut current, 1, "localplayer.watch", json!({})).await;
        let reply = answer(&mut current).await;
        assert_eq!(reply["type"], "result");
        assert_eq!(reply["id"], 1);
        let watch = &reply["body"]["watchId"];
        assert!(watch.is_string());
        assert_eq!(reply["body"]["sequence"], 0);
        assert_eq!(paused_at(&reply["body"]["snapshot"], 1, "01-first"), first);
        say(
            &mut current,
            json!({"type":"watchAck","watchId":watch,"sequence":0}),
        )
        .await;
        assert!(orders.is_open(Slot::Command));
        drop(hold);
        while orders.is_open(Slot::Command) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        // Reconcile from the new watch, without sending Next again.
        loop {
            let event = answer(&mut current).await;
            assert_eq!(event["type"], "watchEvent");
            assert_eq!(&event["watchId"], watch);
            let sequence = event["sequence"].as_u64().unwrap();
            say(
                &mut current,
                json!({"type":"watchAck","watchId":watch,"sequence":sequence}),
            )
            .await;
            let snapshot = &event["snapshot"];
            if snapshot["track"]["trackInstance"] != first {
                assert!(paused_at(snapshot, 2, "02-second") > first);
                break;
            }
        }
    });
    service.shutdown().unwrap();
    real.fixture.end();
}

#[test]
fn a_service_that_starts_again_still_knows_the_command_without_an_answer() {
    let real = RealPlayer::new();
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let token = pair(&service, &player(&service));
    let id = service.paired_controllers().unwrap()[0].controller_id;
    let hold = real.fixture.hold();
    real.run(async {
        let mut socket = player_socket(&service, &fixture, &token).await;
        command(&mut socket, 1, "pause").await;
        // Its answer comes after the pause was handed over.
        ask(&mut socket, 2, "engine.capabilities", serde_json::json!({})).await;
        assert_eq!(answer(&mut socket).await["id"], 2);
    });
    service.shutdown().unwrap();

    let service = real.start(&fixture).unwrap();
    real.run(async {
        let mut socket = player_socket(&service, &fixture, &token).await;
        command(&mut socket, 1, "resume").await;
        assert_eq!(answer(&mut socket).await["code"], "rate_limited");
        drop(hold);
        let orders = real.link.linked().controllers().get(id);
        while orders.is_open(Slot::Command) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        command(&mut socket, 2, "resume").await;
        assert_eq!(answer(&mut socket).await["body"]["reason"], "not_active");
    });
    service.shutdown().unwrap();
}

/// Whoever drops such a future may hold the authority: that takes only the order
/// book, which comes after it in the lock order.
#[test]
fn a_call_that_never_began_may_be_dropped_with_the_authority_locked() {
    let real = RealPlayer::new();
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    pair(&service, &player(&service));
    let id = service.paired_controllers().unwrap()[0].controller_id;
    let orders = real.link.linked().controllers().get(id);
    let call = |slot| orders.open(slot, orders.number()).ok().unwrap().into();
    let root = real.link.linked().player().root();
    let browsing = real
        .link
        .linked()
        .player()
        .browse(&root, call(Slot::Browse));
    let preparing = real
        .link
        .linked()
        .player()
        .prepare(&root, call(Slot::Play), false);
    let authority = service.state.authority().unwrap();
    drop(browsing);
    drop(preparing);
    drop(authority);
    assert!(!orders.is_open(Slot::Browse) && !orders.is_open(Slot::Play));
    service.shutdown().unwrap();
}

#[test]
fn every_device_that_can_be_paired_can_be_connected() {
    let real = RealPlayer::new();
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let tokens: Vec<_> = (1..crate::lan::MAX_PAIRINGS)
        .map(|_| pair(&service, &player(&service)))
        .collect();
    let grant = player(&service);
    real.run(async {
        let mut sockets = Vec::new();
        for token in &tokens {
            sockets.push(player_socket(&service, &fixture, token).await);
        }
        // The last one pairs while all others are connected.
        let mut tls = connect_tls(service.address, &fixture).await;
        let request = redeem_request(&service, &secret(&grant), 1);
        tls.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        tls.read_to_string(&mut response).await.unwrap();
        assert_eq!(status(&response), 201);
        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        let token = body["accessToken"].as_str().unwrap();
        sockets.push(player_socket(&service, &fixture, token).await);
        assert_eq!(sockets.len(), crate::lan::MAX_PAIRINGS);
    });
    service.shutdown().unwrap();
}

/// A guest who was removed must not keep the places of a paired device, also if he was
/// connected at that moment.
#[test]
fn the_address_of_a_device_is_forgotten_when_it_is_removed() {
    let real = RealPlayer::new();
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let is_known = || {
        let now = tokio::time::Instant::now();
        service.state.places().is_known(service.address.ip(), now)
    };
    for is_connected in [false, true] {
        let handoff = player(&service);
        let id = handoff.id;
        assert!(!is_known());
        // Over the real listener, as `pair` has no address.
        let token = real.run(async {
            let mut tls = connect_tls(service.address, &fixture).await;
            let request = redeem_request(&service, &secret(&handoff), 1);
            tls.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            tls.read_to_string(&mut response).await.unwrap();
            assert_eq!(status(&response), 201, "{response}");
            body(&response)["accessToken"].as_str().unwrap().to_owned()
        });
        assert!(is_known());
        real.run(async {
            let mut socket = None;
            if is_connected {
                socket = Some(player_socket(&service, &fixture, &token).await);
            }
            let directory = fixture.directory();
            let revoked = service.revoke_grant_saved(id, move || Ok(directory));
            assert!(revoked.unwrap().found);
            assert!(!is_known());
            // Its socket ends now, which must not bring the address back.
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(socket);
            tokio::time::sleep(Duration::from_millis(300)).await;
        });
        assert!(!is_known());
    }
    service.shutdown().unwrap();
}

/// The code comes just before the end of the time for a request, and the disk is slow. The
/// client still gets its answer, and does not have to guess whether the code was used.
#[test]
fn a_late_pairing_on_a_slow_disk_gets_its_answer() {
    let real = RealPlayer::new();
    let fixture = Fixture::in_memory();
    let service = real.start(&fixture).unwrap();
    let grant = player(&service);
    let request = redeem_request(&service, &secret(&grant), 1);
    let (head, body) = request.split_at(request.len() - 8);
    real.run(async {
        let mut tls = connect_tls(service.address, &fixture).await;
        tls.write_all(head.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_secs(4)).await;
        let held = service.hang_disk();
        tls.write_all(body.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        drop(held);
        let mut response = String::new();
        tls.read_to_string(&mut response).await.unwrap();
        assert_eq!(status(&response), 201, "{response}");
    });
    service.shutdown().unwrap();
}

/// The same for a browser. Its address is known from then on, so that a flood does not keep
/// it out.
#[test]
fn a_late_browser_on_a_slow_disk_gets_its_answer_and_is_known() {
    let real = RealPlayer::new();
    let fixture = Fixture::in_memory();
    let service = real.start(&fixture).unwrap();
    let code = service.issue_browser_code(Permission::Control, false);
    let code = code.unwrap_or_else(|error| panic!("{error:?}")).code;
    let nonce = URL_SAFE_NO_PAD.encode([1; 32]);
    let body = serde_json::json!({"code": *code, "retryNonce": nonce}).to_string();
    let host = service.local_addr();
    let request = format!(
        "POST /v1/browser/pair HTTP/1.1\r\nHost: {host}\r\nOrigin: https://{host}\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let (head, body) = request.split_at(request.len() - 8);
    let is_known = || {
        let places = service.state.places();
        places.is_known(host.ip(), tokio::time::Instant::now())
    };
    assert!(!is_known());
    real.run(async {
        let mut tls = connect_tls(service.address, &fixture).await;
        tls.write_all(head.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_secs(4)).await;
        let held = service.hang_disk();
        tls.write_all(body.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        drop(held);
        let mut response = String::new();
        tls.read_to_string(&mut response).await.unwrap();
        assert_eq!(status(&response), 200, "{response}");
    });
    assert!(is_known());
    service.shutdown().unwrap();
}

/// Prints what connections cost in this process, which holds both of their ends. Not
/// part of the normal run, because other tests in the same process would disturb it:
///
/// `cargo test -p cassist-engine --lib -- memory_of_connections --ignored --nocapture`
#[test]
#[ignore = "a measurement, to be run alone"]
fn memory_of_connections() {
    fn kept() -> usize {
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|line| line.starts_with("RssAnon:"));
        let number = line.unwrap().split_whitespace().nth(1).unwrap();
        number.parse::<usize>().unwrap() * 1024
    }
    let real = RealPlayer::new();
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let tokens: Vec<_> = (0..crate::lan::MAX_PAIRINGS)
        .map(|_| pair(&service, &player(&service)))
        .collect();
    real.run(async {
        // So that everything that is made only once is there.
        drop(player_socket(&service, &fixture, &tokens[0]).await);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let before = kept();
        let mut sockets = Vec::new();
        for token in &tokens {
            sockets.push(player_socket(&service, &fixture, token).await);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let each = kept().saturating_sub(before) / sockets.len();
        eprintln!("app socket, both ends: {each} bytes each");

        // Silent ones, all from this computer, so counted as strangers for once.
        service.state.places().is_here = |_, _| false;
        let before = kept();
        let mut silent = Vec::new();
        for n in 0..64_u8 {
            let socket = tokio::net::TcpSocket::new_v4().unwrap();
            let own = SocketAddr::from(([127, 0, 1, n + 1], 0));
            socket.bind(own).unwrap();
            silent.push(socket.connect(service.address).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let each = kept().saturating_sub(before) / silent.len();
        eprintln!("silent connection, both ends: {each} bytes each");
    });
    service.shutdown().unwrap();
}

/// The kernel's timer of the service's own socket: its kind, and hundredths of a
/// second until it ends. Kind 2 is that of keepalive.
fn kernel_timer(service: &LocalService, client: SocketAddr) -> (u8, u32) {
    let table = fs::read_to_string("/proc/net/tcp").unwrap();
    let port = |address: &str| u16::from_str_radix(address.rsplit(':').next().unwrap(), 16);
    let found = table.lines().skip(1).find_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        let ours =
            port(fields[1]) == Ok(service.address.port()) && port(fields[2]) == Ok(client.port());
        ours.then(|| {
            let (kind, left) = fields[5].split_once(':').unwrap();
            let number = |text| u32::from_str_radix(text, 16).unwrap();
            (number(kind) as u8, number(left))
        })
    });
    found.expect("the service's end of the connection")
}

/// On the very socket that the service accepted, with the real times.
#[test]
fn the_kernel_probes_a_connection_before_its_watch_can_be_silent() {
    let real = RealPlayer::new();
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let token = pair(&service, &player(&service));
    let other = pair(&service, &player(&service));
    real.run(async {
        let mut socket = player_socket(&service, &fixture, &token).await;
        let client = socket.get_ref().get_ref().0.local_addr().unwrap();
        // Before any watch. Data on its way has a timer of another kind.
        let (kind, left) = loop {
            let timer = kernel_timer(&service, client);
            if timer.0 != 1 {
                break timer;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(kind, 2);
        assert!((1..=1_500).contains(&left), "{left}");
        assert_eq!(start_watch(&mut socket, 1).await["state"], "stopped");

        // Without the offer there are neither probes nor a player watch.
        let mut tls = connect_tls(service.address, &fixture).await;
        let request = upgrade_request(&service, &other);
        tls.write_all(request.as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(tls.read_u8().await.unwrap());
        }
        let role = tokio_tungstenite::tungstenite::protocol::Role::Client;
        let mut plain = Socket::from_raw_socket(tls, role, None).await;
        assert_eq!(answer(&mut plain).await["maxInFlight"], 1);
        ask(&mut plain, 1, "localplayer.watch", serde_json::json!({})).await;
        assert_eq!(answer(&mut plain).await["code"], "capability_unsupported");
        let client = plain.get_ref().get_ref().0.local_addr().unwrap();
        while kernel_timer(&service, client).0 == 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(kernel_timer(&service, client).0, 0);
    });
    service.shutdown().unwrap();
}

/// From now on nothing from this end of a loopback connection arrives, and no
/// answer returns, as if the other host had lost its power. Needs no privilege.
/// Devices that are down come first, so that nothing leaves this host if possible.
fn cut_off(socket: &socket2::Socket) {
    let mut devices: Vec<_> = fs::read_dir("/sys/class/net")
        .unwrap()
        .map(|device| device.unwrap())
        .filter(|device| device.file_name() != "lo")
        .collect();
    devices.sort_by_key(|device| {
        let state = fs::read_to_string(device.path().join("operstate"));
        state.is_ok_and(|state| state.trim() != "down")
    });
    let cut = devices.iter().any(|device| {
        let name = device.file_name();
        let name = std::os::unix::ffi::OsStrExt::as_bytes(name.as_os_str());
        socket.bind_device(Some(name)).is_ok()
    });
    assert!(cut, "this test needs a network device other than loopback");
}

/// Only the times are shorter than the real ones, which the test before this
/// checks: probes after 1 second and an end after 3, not 15 and 30.
#[test]
fn a_client_that_vanished_loses_its_connection_despite_its_watch() {
    let real = RealPlayer::new();
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let token = pair(&service, &player(&service));
    let id = service.paired_controllers().unwrap()[0].controller_id;
    let origin = format!("https://{}", service.address);
    let (_, tls) = Identity::configure(
        service.address,
        &origin,
        fixture.leaf.clone(),
        &fixture.key(),
    )
    .unwrap();
    real.run(async {
        // Accepted here and not by the service, to set the shorter times.
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        // The same without probes, to show that only they notice.
        let _unprobed_client = tokio::net::TcpStream::connect(address).await.unwrap();
        let (unprobed, _) = listener.accept().await.unwrap();
        let (give, engine_end) = tokio::sync::oneshot::channel();
        let serve = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = tls.accept(socket).await.unwrap();
            let admission = http::serve(&mut stream, &service.state).await.unwrap();
            let socket = stream.get_ref().0;
            assert_eq!(keepalive::configured(socket), Some(true));
            let short = Duration::from_secs(1);
            let socket = socket2::SockRef::from(socket);
            socket.set_tcp_user_timeout(Some(3 * short)).unwrap();
            let probes = socket2::TcpKeepalive::new()
                .with_time(short)
                .with_interval(short);
            socket.set_tcp_keepalive(&probes).unwrap();
            give.send(socket.try_clone().unwrap()).unwrap();
            ws::serve(stream, &service.state, admission.unwrap()).await;
            Instant::now()
        };
        let vanish = async {
            let mut socket = player_socket_at(address, &service, &fixture, &token).await;
            start_watch(&mut socket, 1).await;
            // The answer shows that the acknowledgement has arrived.
            ask(&mut socket, 2, "engine.capabilities", serde_json::json!({})).await;
            assert_eq!(answer(&mut socket).await["id"], 2);
            // Probes keep a client that is there, for longer than the limit.
            tokio::time::sleep(Duration::from_secs(4)).await;
            ask(&mut socket, 3, "engine.capabilities", serde_json::json!({})).await;
            assert_eq!(answer(&mut socket).await["id"], 3);
            // Let the kernel acknowledge that. Only probes are left then.
            tokio::time::sleep(Duration::from_millis(500)).await;
            cut_off(&engine_end.await.unwrap());
            let unprobed = socket2::SockRef::from(&unprobed);
            unprobed
                .set_tcp_user_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            cut_off(&unprobed.try_clone().unwrap());
            (Instant::now(), socket)
        };
        let (ended, (vanished, _socket)) = tokio::join!(serve, vanish);
        let took = ended.duration_since(vanished);
        // Neither at once nor by the idle limit, which is 60 seconds.
        assert!(took > Duration::from_secs(1), "{took:?}");
        assert!(took < Duration::from_secs(10), "{took:?}");
        // The other one has had the same time, and some more.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(unprobed.take_error().unwrap().is_none());
    });
    // The device can connect again, and have a watch.
    let bearer = Secret::parse(&token).unwrap();
    assert!(ws::Admission::new(&service.state, bearer, false, false, false).is_ok());
    let watches = service.state.app.watches();
    let all: Vec<_> = std::iter::from_fn(|| watches.open(id, 0)).collect();
    assert_eq!(all.len(), 4);
    drop(all);
    service.shutdown().unwrap();
}

/// Neither the storage nor the player answers.
#[test]
fn a_shutdown_does_not_wait_for_the_real_player_or_its_storage() {
    let real = RealPlayer::new();
    let fixture = Fixture::new();
    let service = real.start(&fixture).unwrap();
    let token = pair(&service, &player(&service));
    let hang = real.fixture.hang_storage();
    let hold = real.fixture.hold();
    let socket = real.run(async {
        let mut socket = player_socket(&service, &fixture, &token).await;
        assert_eq!(start_watch(&mut socket, 1).await["state"], "stopped");
        ask(&mut socket, 2, "localplayer.browse", serde_json::json!({})).await;
        command(&mut socket, 3, "pause").await;
        // Its answer comes after both have begun.
        ask(&mut socket, 4, "engine.capabilities", serde_json::json!({})).await;
        assert_eq!(answer(&mut socket).await["id"], 4);
        socket
    });
    let begin = Instant::now();
    service.shutdown().unwrap();
    // Less than what a shutdown gives work that keeps the directory.
    assert!(begin.elapsed() < STOP_WAIT);
    // The directory is free, although both calls still wait.
    fixture.start().unwrap().shutdown().unwrap();
    drop(hold);
    drop(hang);
    drop(socket);
}

#[test]
fn a_shutdown_waits_for_a_pairing_that_is_being_saved() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    let state = Arc::clone(&service.state);
    let (tell, holding) = mpsc::channel();
    let slow_disk = thread::spawn(move || {
        let held = state.pairings.as_ref().unwrap().store.hold_disk();
        tell.send(()).unwrap();
        thread::sleep(Duration::from_millis(300));
        drop(held);
    });
    holding.recv().unwrap();
    drop(start_save(&service.state, &grant, 1).unwrap());
    service.shutdown().unwrap();
    slow_disk.join().unwrap();
    let list = fixture.start().unwrap().paired_controllers().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].grant_id, grant.id);
}

#[test]
fn a_failed_authority_loses_no_stored_pairing_and_refuses_no_token() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    let token = pair(&service, &grant);
    let next = player(&service);
    panic_holding(|| service.state.authority.lock().unwrap());
    // 503 and never 401 or 403: the client keeps its credential.
    assert_eq!(get(&service, "/v1/capabilities", &token), 503);
    assert_eq!(status(&redeem_grant(&service, &next, 1)), 503);
    assert!(service.paired_controllers().is_err());
    let revocation = service.revoke_grant_saved(grant.id, reopen(&fixture));
    assert_eq!(revocation.err(), Some(PairingError::Unavailable));
    let error = service.shutdown().unwrap_err();
    let parts = parts(&error);
    let Some(ShutdownSaveError::Failed(save)) = parts.save else {
        panic!("{parts:?}");
    };
    assert_eq!(save.category(), "pairing_authority_unavailable");
    assert!(!parts.directory_in_use, "a restart is possible at once");
    let service = fixture.start().unwrap();
    assert_eq!(get(&service, "/v1/capabilities", &token), 200);
}

#[test]
fn a_shutdown_keeps_the_errors_of_the_service_and_of_the_save() {
    let fixture = Fixture::new();
    let mut service = fixture.start().unwrap();
    let id = unsaved_revocation(&service, &fixture);
    service.join().unwrap();
    let blocker = fixture.path.join("controllers.json.tmp");
    fs::create_dir(&blocker).unwrap();
    let keeper = service.pairing_keeper.take().unwrap();
    let failed = Err(io::ErrorKind::BrokenPipe.into());
    let error = keeper.stop(&service.state, failed).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    let parts = parts(&error);
    assert!(parts.service.is_some());
    assert!(matches!(parts.save, Some(ShutdownSaveError::Failed(_))));
    assert!(!parts.directory_in_use);
    assert_eq!(
        error.to_string(),
        "local service shutdown incomplete: service failed; pairing_save_failed;"
    );
    assert!(stores(&fixture, id));
}

/// A process that another test starts holds copies of all descriptors for a
/// moment. The store gives up its lock itself, so that such a copy keeps none.
#[test]
fn a_copied_descriptor_keeps_no_directory_lock() {
    use nix::fcntl::{Flock, FlockArg};
    let fixture = Fixture::new();
    let lock = || {
        let directory = File::open(&fixture.path).unwrap();
        Flock::lock(directory, FlockArg::LockExclusiveNonblock).map_err(|(_, error)| error)
    };
    let held = lock().unwrap();
    let copy = held.try_clone().unwrap();
    assert!(lock().is_err());
    drop(held);
    drop(lock().unwrap());
    drop(copy);
}

const HEALTHY: PairingHealth = PairingHealth {
    unsaved_removal: false,
    save_error: None,
    saving_for: None,
    restart_needed: false,
    waiting: 0,
    was_off_since: None,
    failed_pairing: None,
};

/// The health once no save runs any more.
pub(in crate::lan_service) fn settled(service: &LocalService) -> PairingHealth {
    wait_for("all saves", || {
        service.pairing_health().unwrap().waiting == 0
    });
    service.pairing_health().unwrap()
}

#[test]
fn the_owner_sees_an_unsaved_revocation_until_it_is_saved() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    assert_eq!(service.pairing_health().unwrap(), HEALTHY);
    let id = unsaved_revocation(&service, &fixture);
    let health = settled(&service);
    assert!(health.unsaved_removal);
    let error = health.save_error.unwrap();
    assert_eq!(error.category(), "pairing_save_failed");

    // Also while the save that should end this still runs.
    let held = pairings(&service).store.hold_disk();
    let repeated = service.revoke_grant_saved(id, reopen(&fixture)).unwrap();
    let health = service.pairing_health().unwrap();
    assert!(health.unsaved_removal);
    assert_eq!(health.waiting, 1);
    drop(held);
    assert_eq!(repeated.wait(LONG).unwrap(), RevocationSave::Saved);
    assert_eq!(settled(&service), HEALTHY);
}

#[test]
fn the_owner_sees_why_the_last_pairing_failed() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let failure = || {
        let health = settled(&service);
        health.failed_pairing.map(|error| error.category())
    };
    let grant = player(&service);
    let blocker = fixture.path.join("controllers.json.tmp");
    fs::create_dir(&blocker).unwrap();
    assert_eq!(status(&redeem_grant(&service, &grant, 1)), 503);
    fs::remove_dir(&blocker).unwrap();
    assert_eq!(failure(), Some("pairing_save_failed"));
    pair(&service, &grant);
    assert_eq!(settled(&service), HEALTHY);

    for _ in 1..32 {
        pair(&service, &player(&service));
        settled(&service);
    }
    let one_more = player(&service);
    assert_eq!(status(&redeem_grant(&service, &one_more, 1)), 429);
    assert_eq!(failure(), Some("pairing_no_place"));
    let revoked = revoke(&service, &fixture, grant.id);
    assert_eq!(revoked, (true, RevocationSave::Saved));
    pair(&service, &one_more);
    assert_eq!(failure(), None);
}

#[test]
fn the_owner_sees_that_only_a_restart_helps() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    pair(&service, &grant);
    settled(&service);
    panic_holding(|| pairings(&service).store.hold_disk());
    assert!(service.pairing_health().unwrap().restart_needed);
    let (found, save) = revoke(&service, &fixture, grant.id);
    assert!(found && matches!(save, RevocationSave::NotSaved(Some(_))));
    let health = settled(&service);
    assert!(health.restart_needed && health.unsaved_removal);
    let error = service.shutdown().unwrap_err();
    assert!(!parts(&error).directory_in_use);
    // The restart brings the controller back. The owner can revoke it again.
    let service = fixture.start().unwrap();
    assert_eq!(service.pairing_health().unwrap(), HEALTHY);
    let revoked = revoke(&service, &fixture, grant.id);
    assert_eq!(revoked, (true, RevocationSave::Saved));
}

#[test]
fn a_grant_revoked_during_its_save_is_no_failed_pairing() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    let held = pairings(&service).store.hold_disk();
    let save = start_save(&service.state, &grant, 1).unwrap();
    let revocation = service.revoke_grant_saved(grant.id, reopen(&fixture));
    drop(held);
    let revocation = revocation.unwrap();
    assert!(revocation.found);
    assert_eq!(revocation.wait(LONG).unwrap(), RevocationSave::Saved);
    // The owner did this, so there is nothing to report.
    assert_eq!(settled(&service), HEALTHY);
    let refused = Err(PairingError::InvalidGrant.into());
    assert_eq!(*save.borrow(), Some(refused));
}

/// Shuts down while a revocation, already saved, opens its directory again.
/// `release` gets the sender that lets it go on.
fn shutdown_while_reopening(
    fixture: &Fixture,
    release: impl FnOnce(mpsc::Sender<()>),
) -> io::Result<()> {
    let service = fixture.start().unwrap();
    let grant = player(&service);
    pair(&service, &grant);
    let open = reopen(fixture);
    let (tell, reopening) = mpsc::channel();
    let (go_on, wait) = mpsc::channel::<()>();
    let revocation = service.revoke_grant_saved(grant.id, move || {
        tell.send(()).unwrap();
        let _ = wait.recv();
        open()
    });
    assert!(revocation.unwrap().found);
    reopening.recv_timeout(LONG).unwrap();
    // A pairing that is being saved at the same time is not lost.
    drop(start_save(&service.state, &player(&service), 1).unwrap());
    release(go_on);
    service.shutdown()
}

#[test]
fn a_shutdown_waits_until_a_revocation_has_checked_its_directory() {
    let fixture = Fixture::new();
    let mut slow = None;
    let ended = shutdown_while_reopening(&fixture, |go_on| {
        slow = Some(thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            drop(go_on);
        }));
    });
    ended.unwrap();
    // Free at once, without any wait here.
    let service = fixture.start().unwrap();
    assert_eq!(service.paired_controllers().unwrap().len(), 1);
    slow.unwrap().join().unwrap();
}

#[test]
fn a_shutdown_can_save_and_still_leave_the_directory_in_use() {
    let fixture = Fixture::new();
    let mut held = None;
    let error = shutdown_while_reopening(&fixture, |go_on| held = Some(go_on)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    let parts = parts(&error);
    assert!(parts.service.is_none());
    assert_eq!(parts.save, None);
    assert!(parts.directory_in_use);
    assert_eq!(category(fixture.start()), "pairing_store_in_use");
    drop(held);
    wait_for("a free directory", || {
        let service = fixture.start().ok();
        service.is_some_and(|s| s.paired_controllers().unwrap().len() == 1)
    });
}

#[test]
fn a_removal_that_is_no_longer_listed_can_be_saved_again() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let id = unsaved_revocation(&service, &fixture);
    assert!(service.paired_controllers().unwrap().is_empty());
    let again = service.save_pairings(reopen(&fixture)).unwrap();
    assert!(!again.found);
    assert_eq!(again.wait(LONG).unwrap(), RevocationSave::Saved);
    assert!(!stores(&fixture, id));
    assert_eq!(settled(&service), HEALTHY);
}

#[test]
fn the_owner_sees_how_long_a_save_runs_unless_it_broke() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    service.state.authority().unwrap().pretend_to_save();
    assert!(service.pairing_health().unwrap().saving_for.is_some());
    // A save that panicked never ends, but it does not run either.
    panic_holding(|| pairings(&service).store.hold_disk());
    let health = service.pairing_health().unwrap();
    assert!(health.restart_needed);
    assert_eq!(health.saving_for, None);
}

#[test]
fn a_directory_check_that_hangs_shows_as_waiting_without_a_save() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    pair(&service, &grant);
    assert_eq!(settled(&service), HEALTHY);
    let open = reopen(&fixture);
    let (tell, reopening) = mpsc::channel();
    let (go_on, wait) = mpsc::channel::<()>();
    let revocation = service.revoke_grant_saved(grant.id, move || {
        tell.send(()).unwrap();
        let _ = wait.recv();
        open()
    });
    reopening.recv_timeout(LONG).unwrap();
    let hanging = PairingHealth {
        waiting: 1,
        ..HEALTHY
    };
    assert_eq!(service.pairing_health().unwrap(), hanging);
    drop(go_on);
    let save = revocation.unwrap().wait(LONG).unwrap();
    assert_eq!(save, RevocationSave::Saved);
    assert_eq!(settled(&service), HEALTHY);
}

/// The status of one request over real TLS.
fn status_over_tls(fixture: &Fixture) -> u16 {
    use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
    use std::io::{Read, Write};
    let mut roots = RootCertStore::empty();
    roots.add(fixture.leaf.clone()).unwrap();
    let mut config = ClientConfig::builder_with_provider(crate::lan_service::tls_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let name = rustls::pki_types::ServerName::try_from("127.0.0.1").unwrap();
    let client = ClientConnection::new(Arc::new(config), name).unwrap();
    let socket = std::net::TcpStream::connect(fixture.address()).unwrap();
    socket.set_read_timeout(Some(LONG)).unwrap();
    let mut tls = StreamOwned::new(client, socket);
    let host = fixture.address();
    write!(tls, "GET /v1/capabilities HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let mut response = String::new();
    tls.read_to_string(&mut response).unwrap();
    status(&response)
}

/// The fixture keeps the original listener, as systemd does.
#[test]
fn a_passed_listener_serves_again_after_a_shutdown() {
    let fixture = Fixture::new();
    let start = |listener: TcpListener, origin: String| {
        LocalService::start_with_pairings(
            listener,
            &origin,
            fixture.leaf.clone(),
            fixture.key(),
            fixture.directory(),
            None,
        )
    };
    let origin = format!("https://{}", fixture.address());
    for _ in 0..2 {
        let copy = fixture.listener.try_clone().unwrap();
        let service = start(copy, origin.clone()).unwrap();
        assert_eq!(service.local_addr(), fixture.address());
        assert_eq!(status_over_tls(&fixture), 401);
        service.shutdown().unwrap();
    }

    let everywhere = TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = everywhere.local_addr().unwrap().port();
    let result = start(everywhere, format!("https://127.0.0.1:{port}"));
    assert!(matches!(result, Err(PairingStartError::Listener(_))));
    let copy = fixture.listener.try_clone().unwrap();
    let result = start(copy, format!("https://127.0.0.1:{port}"));
    assert!(matches!(result, Err(PairingStartError::Listener(_))));
}

#[test]
fn a_silent_connection_counts_as_a_use_until_it_is_told_to_close() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let grant = player(&service);
    let bearer = Secret::parse(&pair(&service, &grant)).unwrap();
    let socket = ws::Admission::new(&service.state, bearer, false, false, false).unwrap();
    // How much of its life is gone since its last use.
    let left = || service.paired_controllers().unwrap()[0].ends_after_seconds;
    let now = ClockSample::now().unwrap();
    let later = |days: u64| now.after(days * 24 * 60 * 60);
    service
        .state
        .count_open_connections(|| Err(PairingError::Unavailable));
    let full = crate::lan::CREDENTIAL_SECS;
    assert!(left() <= full);
    service.state.count_open_connections(|| Ok(later(10)));
    assert_eq!(left(), full);

    service.state.app.invalidate(|_, _| true);
    service.state.count_open_connections(|| Ok(later(20)));
    // A connection that closes is no use.
    assert_eq!(left(), full - 10 * 24 * 60 * 60);
    drop(socket);
}

/// A client forgets its pairing after a 401, so only a token that is really not
/// valid may get one.
#[test]
fn a_valid_token_never_gets_a_401_while_the_player_has_a_problem() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let token = pair(&service, &player(&service));
    assert_eq!(upgrade(&service, &token), 101);
    let unknown = Secret::parse(&URL_SAFE_NO_PAD.encode([7; 32])).unwrap();
    assert_eq!(upgrade(&service, unknown.expose()), 401);

    // The disk hangs.
    let held = pairings(&service).store.hold_disk();
    assert_ne!(upgrade(&service, &token), 401);
    drop(held);
    // A thread failed while it changed the pairings.
    panic_holding(|| service.state.authority.lock().unwrap());
    assert_eq!(upgrade(&service, &token), 503);
    assert_eq!(upgrade(&service, unknown.expose()), 503);
}

/// The running service does it by itself, for a client that says nothing.
#[test]
fn the_service_counts_open_connections_by_itself() {
    let fixture = Fixture::new();
    let address = fixture.address();
    let origin = format!("https://{address}");
    let (identity, tls) =
        Identity::configure(address, &origin, fixture.leaf.clone(), &fixture.key()).unwrap();
    let mut state = open(identity, fixture.directory(), given(None), &Arc::default()).unwrap();
    Arc::get_mut(&mut state).unwrap().use_interval = Duration::from_millis(20);
    let listener = fixture.listener.try_clone().unwrap();
    let service = LocalService::listen_with_pairings(listener, state, tls).unwrap();

    let bearer = Secret::parse(&pair(&service, &player(&service))).unwrap();
    let socket = ws::Admission::new(&service.state, bearer, false, false, false).unwrap();
    let left = || service.paired_controllers().unwrap()[0].ends_after_seconds;
    service.pretend_to_sleep(Duration::from_secs(5 * 24 * 60 * 60));
    wait_for("a use of the open connection", || {
        left() == crate::lan::CREDENTIAL_SECS
    });
    drop(socket);
}

/// The keeper looks only once a minute. The first clock that is believed must not wait for that.
#[test]
fn the_first_clock_that_is_believed_is_saved_at_once() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    static IS_SET: AtomicBool = AtomicBool::new(false);
    let now = || {
        IS_SET
            .load(SeqCst)
            .then(crate::clock::system_clock)
            .flatten()
    };
    let fixture = Fixture::new();
    let address = fixture.address();
    let origin = format!("https://{address}");
    let time = Time::with(Duration::ZERO, now, crate::clock::running);
    let (leaf, web) = (fixture.leaf.clone(), Arc::default());
    let (identity, tls) =
        Identity::configure_with(address, &origin, leaf, &fixture.key(), web, time).unwrap();
    let state = open(identity, fixture.directory(), given(None), &Arc::default()).unwrap();
    let listener = fixture.listener.try_clone().unwrap();
    let service = LocalService::listen_with_pairings(listener, state, tls).unwrap();
    let stored = || fs::read_to_string(fixture.path.join("controllers.json")).unwrap();
    assert!(stored().contains("\"clock\":null"));
    let begin = Instant::now();
    IS_SET.store(true, SeqCst);
    wait_for("the date on the disk", || {
        !stored().contains("\"clock\":null")
    });
    assert!(begin.elapsed() < KEEP_INTERVAL / 2);
    service.shutdown().unwrap();
}

/// Another thread that uses the authority must never make a count look like a clock
/// that goes back, because that closes every output.
#[test]
fn counting_beside_other_work_never_looks_like_a_broken_clock() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let bearer = Secret::parse(&pair(&service, &player(&service))).unwrap();
    let fence = Arc::new(crate::session::reservation::HandoffFence::default());
    {
        let mut authority = service.state.authority().unwrap();
        let now = ClockSample::now().unwrap();
        let later = now.monotonic + Duration::from_secs(3_600);
        let user = authority.authenticate(now, &bearer).unwrap();
        user.register_output(&fence, later, later).unwrap();
    }
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                let mut authority = service.state.authority().unwrap();
                authority.maintain(ClockSample::now().unwrap()).unwrap();
            }
        });
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end && !fence.revoked() {
            service.state.count_open_connections(ClockSample::now);
        }
        done.store(true, Ordering::Relaxed);
    });
    assert!(!fence.revoked(), "an output was closed");
}

/// A client may repeat a 429 as often as it likes, and keeps its code.
#[test]
fn a_429_never_hides_that_the_code_was_used() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let used = player(&service);
    pair(&service, &used);
    settled(&service);
    let browser = service
        .issue_browser_code(Permission::Control, false)
        .ok()
        .unwrap();
    let host = service.address;
    let enter = || {
        let nonce = URL_SAFE_NO_PAD.encode([1; 32]);
        let code: &str = &browser.code;
        let body = serde_json::json!({"code": code, "retryNonce": nonce}).to_string();
        let length = body.len();
        exchange(
            &service,
            &format!(
                "POST /v1/browser/pair HTTP/1.1\r\nHost: {host}\r\nOrigin: https://{host}\r\n\
                 Content-Length: {length}\r\n\r\n{body}"
            ),
        )
    };
    let waiting = player(&service);
    let slow = [player(&service), player(&service)];
    let held = pairings(&service).store.hold_disk();
    let saves = slow
        .each_ref()
        .map(|grant| start_save(&service.state, grant, 1).unwrap());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    // As if its save had ended between the look of the caller and this.
    let again = |grant: &PairingHandoff| {
        let request = Arc::new(PairingRequest {
            grant: Secret::parse(&secret(grant)).unwrap(),
            retry_nonce: Secret::parse(&URL_SAFE_NO_PAD.encode([1; 32])).unwrap(),
            introduction: crate::lan::Introduction::default(),
            browser: None,
        });
        runtime.block_on(redeem(&service.state, &request))
    };
    assert!(again(&used).is_ok(), "the caller then finds the receipt");
    assert!(matches!(again(&waiting), Err(Problem::RateLimited)));
    for _ in 0..3 {
        assert_eq!(status(&redeem_grant(&service, &waiting, 1)), 429);
        assert_eq!(status(&enter()), 429);
    }
    drop(held);
    wait_for("the saves", || {
        saves.iter().all(|save| save.borrow().is_some())
            && pairings(&service).redeems.available_permits() == REDEEM_SLOTS
    });
    pair(&service, &waiting);
    settled(&service);
    assert_eq!(status(&enter()), 200);
}

/// The thread of a pairing that has failed lives a moment longer than its result. A new
/// try in that moment is a new one, and is not told of the old failure.
#[test]
fn a_new_try_never_gets_the_result_of_one_that_has_ended() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    *pairings(&service).stays.lock().unwrap() = Duration::from_millis(200);
    // The old thread still holds its slot, so it can be too much for a moment. That is true.
    let again = |ask: &dyn Fn() -> String| loop {
        let answer = ask();
        if status(&answer) != 429 {
            break answer;
        }
        thread::sleep(Duration::from_millis(20));
    };

    let grant = player(&service);
    let blocker = fixture.path.join("controllers.json.tmp");
    fs::create_dir(&blocker).unwrap();
    assert_eq!(status(&redeem_grant(&service, &grant, 1)), 503);
    fs::remove_dir(&blocker).unwrap();
    let answer = again(&|| redeem_grant(&service, &grant, 1));
    assert_eq!(status(&answer), 201, "{answer}");

    *pairings(&service).stays.lock().unwrap() = Duration::ZERO;
    for _ in 1..crate::lan::MAX_PAIRINGS {
        settled(&service);
        pair(&service, &player(&service));
    }
    settled(&service);
    *pairings(&service).stays.lock().unwrap() = Duration::from_millis(200);
    let code = service.issue_browser_code(Permission::Control, false);
    let code = code.ok().unwrap().code;
    let host = service.address;
    let enter = || {
        let nonce = URL_SAFE_NO_PAD.encode([1; 32]);
        let code: &str = &code;
        let body = serde_json::json!({"code": code, "retryNonce": nonce}).to_string();
        let length = body.len();
        exchange(
            &service,
            &format!(
                "POST /v1/browser/pair HTTP/1.1\r\nHost: {host}\r\nOrigin: https://{host}\r\n\
                 Content-Length: {length}\r\n\r\n{body}"
            ),
        )
    };
    assert_eq!(status(&enter()), 409, "every place is taken");
    assert!(service.revoke_grant(grant.id).unwrap());
    let answer = again(&enter);
    assert_eq!(status(&answer), 200, "{answer}");
}

/// Two others are being saved. A right code waits for its turn, and is not turned away.
#[test]
fn a_right_code_waits_for_its_turn_at_the_disk() {
    let fixture = Fixture::in_memory();
    let service = fixture.start().unwrap();
    let grants = [player(&service), player(&service), player(&service)];
    let slots = &pairings(&service).redeems;
    let held = pairings(&service).store.hold_disk();
    let first = [&grants[0], &grants[1]].map(|grant| start_save(&service.state, grant, 1).unwrap());
    assert_eq!(slots.available_permits(), 0);
    thread::scope(|scope| {
        let third = scope.spawn(|| redeem_grant(&service, &grants[2], 1));
        thread::sleep(PLACE_WAIT / 4);
        assert!(!third.is_finished());
        drop(held);
        let answer = third.join().unwrap();
        assert_eq!(status(&answer), 201, "{answer}");
    });
    wait_for("the saves", || {
        first.iter().all(|save| *save.borrow() == Some(Ok(())))
    });
}

fn request_for(grant: &PairingHandoff) -> Arc<PairingRequest> {
    Arc::new(PairingRequest {
        grant: Secret::parse(&secret(grant)).unwrap(),
        retry_nonce: Secret::parse(&URL_SAFE_NO_PAD.encode([1; 32])).unwrap(),
        introduction: crate::lan::Introduction::default(),
        browser: None,
    })
}

/// How often the runtime had to look at it: waiting must cost nothing.
async fn counted<T>(work: impl std::future::Future<Output = T>) -> (T, u64) {
    let mut work = std::pin::pin!(work);
    let mut polls = 0;
    let result = std::future::poll_fn(|cx| {
        polls += 1;
        work.as_mut().poll(cx)
    })
    .await;
    (result, polls)
}

fn small_runtime() -> tokio::runtime::Runtime {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    runtime.enable_time().build().unwrap()
}

/// More right codes than places: each gets its turn, in the order in which they came, and
/// none hands its place on.
#[test]
fn right_codes_wait_in_order_and_cost_nothing_meanwhile() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let requests = [(); 3].map(|()| request_for(&player(&service)));
    let slots = &pairings(&service).redeems;
    // One stays taken all the time.
    let _taken = Arc::clone(slots).try_acquire_owned().unwrap();
    let first = Arc::clone(slots).try_acquire_owned().unwrap();
    let begun = Instant::now();
    let results = small_runtime().block_on(async {
        let free = async {
            tokio::time::sleep(PLACE_WAIT / 10).await;
            drop(first);
        };
        let [a, b, c] = requests
            .each_ref()
            .map(|request| counted(redeem(&service.state, request)));
        let (a, b, c, ()) = tokio::join!(a, b, c, free);
        [a, b, c]
    });
    assert!(begun.elapsed() < PLACE_WAIT, "{:?}", begun.elapsed());
    for (result, polls) in results {
        assert!(result.is_ok(), "{result:?}");
        assert!(polls < 20, "{polls}");
    }
    let list = service.paired_controllers().unwrap();
    assert_eq!(list.len(), 3);
}

/// Somebody else used the same code while this one waited, for example its own first try.
/// A 429 would say that the code was not used.
#[test]
fn a_code_that_was_used_while_it_waited_gets_no_429() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let (used, unused) = (
        request_for(&player(&service)),
        request_for(&player(&service)),
    );
    let slots = &pairings(&service).redeems;
    let _taken = [(); REDEEM_SLOTS].map(|()| Arc::clone(slots).try_acquire_owned().unwrap());
    let (result, still) = small_runtime().block_on(async {
        let other = async {
            tokio::time::sleep(PLACE_WAIT / 10).await;
            let store = &pairings(&service).store;
            let authority = &service.state.authority;
            let paired = store.redeem(
                authority,
                ClockSample::now,
                &used.grant,
                &used.retry_nonce,
                &used.introduction,
                None,
            );
            assert!(paired.is_ok());
        };
        let both = tokio::join!(
            redeem(&service.state, &used),
            redeem(&service.state, &unused),
            other
        );
        (both.0, both.1)
    });
    assert!(
        result.is_ok(),
        "the caller then finds the receipt: {result:?}"
    );
    assert!(matches!(still, Err(Problem::RateLimited)));
    assert_eq!(service.paired_controllers().unwrap().len(), 1);
}

/// However a service ends, its owner starts the next one from the disk. Nobody stays locked
/// out by that, and nobody who was removed gets in, although the disk could not be written.
#[test]
fn a_removed_device_stays_out_however_the_service_ends() {
    let end_by = |service: &LocalService, way: &str| match way {
        // A thread fails while it changes the pairings.
        "pairings" => panic_holding(|| service.state.authority.lock().unwrap()),
        // The service itself fails, for example its listener.
        "service" => service.fail_soon(),
        // Its owner stops it, for example because the clock was changed.
        _ => {}
    };
    for way in ["pairings", "service", "owner"] {
        let (fixture, removals) = (Fixture::new(), Arc::default());
        let service = fixture.start_after(&removals).unwrap();
        let (gone, stays) = (player(&service), player(&service));
        let tokens = [&gone, &stays].map(|grant| pair(&service, grant));
        settled(&service);
        let blocker = fixture.path.join("controllers.json.tmp");
        fs::create_dir(&blocker).unwrap();
        let (found, save) = revoke(&service, &fixture, gone.id);
        assert!(found && matches!(save, RevocationSave::NotSaved(Some(_))));
        settled(&service);
        end_by(&service, way);
        if way == "pairings" {
            assert_eq!(upgrade(&service, &tokens[1]), 503);
        }
        if way != "owner" {
            wait_for("the end of the service", || service.is_terminated());
        }
        assert!(service.shutdown().is_err(), "{way}");
        fs::remove_dir(&blocker).unwrap();
        assert!(stores(&fixture, gone.id), "{way}: a test of nothing");

        let service = fixture.start_after(&removals).unwrap();
        assert_eq!(upgrade(&service, &tokens[0]), 401, "{way}");
        assert_eq!(upgrade(&service, &tokens[1]), 101, "{way}");
        assert!(!stores(&fixture, gone.id), "{way}");
        service.shutdown().unwrap();
    }
}

/// A request that panics ends the service too, with whatever it had locked.
#[test]
fn a_service_that_a_request_broke_starts_again_without_the_removed_device() {
    let (fixture, removals) = (Fixture::new(), Arc::default());
    let service = fixture.start_after(&removals).unwrap();
    let (gone, stays) = (player(&service), player(&service));
    let tokens = [&gone, &stays].map(|grant| pair(&service, grant));
    settled(&service);
    let blocker = fixture.path.join("controllers.json.tmp");
    fs::create_dir(&blocker).unwrap();
    let _ = revoke(&service, &fixture, gone.id);
    settled(&service);
    service
        .state
        .breaks
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(service.address).unwrap();
    wait_for("the end of the service", || service.is_terminated());
    assert!(service.shutdown().is_err());
    fs::remove_dir(&blocker).unwrap();
    let service = fixture.start_after(&removals).unwrap();
    assert_eq!(upgrade(&service, &tokens[0]), 401);
    assert_eq!(upgrade(&service, &tokens[1]), 101);
}
