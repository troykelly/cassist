use super::*;
use crate::{
    lan::{PairingReceipt, Secret},
    session::reservation::HandoffFence,
};
use rustls::pki_types::PrivatePkcs8KeyDer;

fn service() -> LocalService {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    LocalService::start(
        listener,
        &origin,
        certificate.cert.into(),
        PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
    )
    .unwrap()
}

#[test]
fn worker_terminal_is_sticky_and_owner_stop_still_joins() {
    use std::{future::poll_fn, pin::Pin};
    use tokio::io::{duplex, AsyncReadExt};

    let mut service = service();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let (mut writer, mut reader) = duplex(1);
    // Start and cancel an observer before the worker actually exits.
    runtime.block_on(async {
        tokio::select! {
            biased;
            () = service.terminated() => panic!("healthy worker terminated"),
            () = std::future::ready(()) => (),
        }
        assert_eq!(poll_fn(|cx| service.poll_owner_write(Pin::new(&mut writer), cx, &[1])).await.unwrap(), 1);
        // A full buffer returns Pending while release is open. This must
        // not hold the gate while the owned worker goes terminal.
        tokio::select! {
            biased;
            _ = poll_fn(|cx| service.poll_owner_write(Pin::new(&mut writer), cx, &[2])) => panic!("full writer must pend"),
            () = std::future::ready(()) => (),
        }
    });
    service.stop.take().unwrap().send(()).unwrap();
    runtime.block_on(async {
        for _ in 0..2 {
            time::timeout(Duration::from_secs(2), service.terminated())
                .await
                .unwrap();
        }
        assert_eq!(reader.read_u8().await.unwrap(), 1);
        let result = poll_fn(|cx| service.poll_owner_write(Pin::new(&mut writer), cx, &[2])).await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        drop(writer);
        assert_eq!(reader.read(&mut [0]).await.unwrap(), 0);
    });
    assert!(service.issue_grant(Permission::Read, acl()).is_err());
    assert_eq!(
        service.with_owner_release(|| panic!("terminal release must not run")),
        None::<()>
    );
    service.shutdown().unwrap();
}

#[test]
fn worker_terminal_survives_error_and_unwind() {
    for panic in [false, true] {
        let (terminal, mut ended) = watch::channel(());
        let worker = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            worker_main(runtime, terminal, &Mutex::new(true), async move {
                assert!(!panic, "injected worker panic");
                Err(io::Error::other("injected worker failure"))
            })
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            assert!(time::timeout(Duration::from_secs(2), ended.changed())
                .await
                .unwrap()
                .is_err());
        });
        if panic {
            assert!(worker.join().is_err());
        } else {
            assert!(worker.join().unwrap().is_err());
        }
    }
}

#[test]
fn stopped_run_closes_its_queued_listener_connection() {
    use std::{io::Read, net::TcpStream};

    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let deadline = Duration::from_secs(3);
    // No worker has started, and we have not duplicated the listener. The
    // established client belongs to this listener's kernel accept queue.
    let mut queued = TcpStream::connect_timeout(&address, deadline).unwrap();
    queued.set_read_timeout(Some(deadline)).unwrap();
    let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let key = PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into();
    let (identity, tls) = Identity::configure(
        address,
        &format!("https://{address}"),
        certificate.cert.into(),
        &key,
    )
    .unwrap();
    let output_wake = Arc::new(Notify::new());
    let mut authority = ClockSample::now().and_then(LanAuthority::start).unwrap();
    authority.set_output_notify(Arc::clone(&output_wake));
    let state = Arc::new(State {
        identity,
        instance: URL_SAFE_NO_PAD.encode([0; 16]),
        sessions: None,
        library: None,
        local_wave: None,
        local_player: ws::LocalPlayer::Off,
        authority: Mutex::new(authority),
        output_wake,
        app: ws::Registry::default(),
        #[cfg(target_os = "linux")]
        pairings: None,
        #[cfg(target_os = "linux")]
        cards: None,
        #[cfg(target_os = "linux")]
        added: Default::default(),
        #[cfg(target_os = "linux")]
        refused: Default::default(),
        #[cfg(target_os = "linux")]
        open: Default::default(),
        use_interval: USE_INTERVAL,
        fails: false.into(),
        breaks: false.into(),
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .unwrap();
    listener.set_nonblocking(true).unwrap();
    let listener = {
        let _entered = runtime.enter();
        tokio::net::TcpListener::from_std(listener).unwrap()
    };
    let (stop, signal) = oneshot::channel();
    stop.send(()).unwrap();
    // run's biased select checks stop before accept. Exercise its real
    // listener release and keep the runtime alive through the observation.
    let release = Mutex::new(true);
    runtime
        .block_on(run(listener, tls, state, signal, &release))
        .unwrap();
    assert!(!*release.lock().unwrap());
    match queued.read(&mut [0]) {
        Ok(0) => (),
        Err(error) if error.kind() == io::ErrorKind::ConnectionReset => (),
        outcome => panic!("stopped run retained its queued connection: {outcome:?}"),
    }
}

fn acl() -> AccessList {
    AccessList::new(&["target"], &["source"], &["graph"], &[]).unwrap()
}

pub(super) fn pair(service: &LocalService, nonce: u8) -> (GrantId, PairingReceipt) {
    pair_with(service, nonce, acl())
}

pub(super) fn pair_with(
    service: &LocalService,
    nonce: u8,
    acl: AccessList,
) -> (GrantId, PairingReceipt) {
    let grant = service.issue_grant(Permission::Control, acl).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&grant.envelope).unwrap();
    let secret = Secret::parse(json["grant"].as_str().unwrap()).unwrap();
    let nonce = Secret::parse(&URL_SAFE_NO_PAD.encode([nonce; 32])).unwrap();
    let mut authority = service.state.authority().unwrap();
    let pair = authority
        .redeem(ClockSample::now().unwrap(), &secret, &nonce)
        .unwrap();
    (grant.id, pair)
}

pub(super) fn register(
    service: &LocalService,
    pair: &PairingReceipt,
    d: Duration,
    commit: bool,
) -> Arc<HandoffFence> {
    register_for(service, pair, d, Duration::from_secs(60), commit)
}

fn register_for(
    service: &LocalService,
    pair: &PairingReceipt,
    pending: Duration,
    resource: Duration,
    commit: bool,
) -> Arc<HandoffFence> {
    let mut authority = service.state.authority().unwrap();
    let now = ClockSample::now().unwrap();
    let user = authority.authenticate(now, &pair.access_token).unwrap();
    let fence = Arc::new(HandoffFence::default());
    user.register_output(&fence, now.monotonic + pending, now.monotonic + resource)
        .unwrap();
    if commit {
        user.commit_output(&fence, now.monotonic).unwrap();
    }
    fence
}

/// The computer sleeps again and again until every pairing has ended. Each sleep counts for a
/// week at most. Gives the moment of the last one, which the authority has not seen yet.
fn asleep(authority: &mut LanAuthority, now: ClockSample) -> ClockSample {
    let slept = |weeks: u64| ClockSample {
        running: now.running + Duration::from_secs(weeks * 7 * 24 * 60 * 60),
        ..now
    };
    for weeks in 1..=12 {
        authority.maintain(slept(weeks)).unwrap();
    }
    slept(13)
}

#[test]
fn watchdog_keeps_expiry_invalidation_after_request_side_retirement() {
    let service = service();
    let (_, pair) = pair(&service, 41);
    let state = &service.state;
    let bearer = Secret::parse(pair.access_token.expose()).unwrap();
    let socket = ws::Admission::new(state, bearer, false, false, false).unwrap();
    let active = register(&service, &pair, Duration::from_secs(20), true);
    let pending = register(&service, &pair, Duration::from_secs(20), false);
    // Run the worker transition while owning the lock in this fixture so the
    // real ticker cannot consume the deliberately staged expiry first.
    let mut authority = state.authority().unwrap();
    let now = ClockSample::now().unwrap();
    // The computer slept, so no deadline of an output has come.
    let future = asleep(&mut authority, now);
    let passes = state.app.invalidation_passes();
    assert!(!state.maintain_locked(&mut authority, false, Ok(now)));
    assert_eq!(state.app.invalidation_passes(), passes);
    assert!(authority.authenticate(future, &pair.access_token).is_err());
    assert!(pending.is_drained());
    assert!(!active.revoked());
    assert!(!socket.is_invalidated());
    assert!(!state.maintain_locked(&mut authority, false, Ok(future)));
    assert!(socket.is_invalidated());
    assert_eq!(state.app.invalidation_passes(), passes + 1);
    assert!(!state.maintain_locked(&mut authority, false, Ok(future)));
    assert_eq!(state.app.invalidation_passes(), passes + 1);

    // Clock failure still closes committed output regardless of the hints.
    assert!(state.maintain_locked(&mut authority, false, Err(PairingError::Unavailable)));
    assert!(active.is_drained());
}

#[test]
fn expired_bearer_and_lost_authority_get_exact_app_upgrade_refusals() {
    use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt};

    let service = service();
    let (_, pair) = pair(&service, 42);
    let head = format!(
        "GET /v1/app HTTP/1.1\r\nHost: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Protocol: cassist.app.v1\r\nAuthorization: Bearer {}\r\n\r\n",
        service.address,
        pair.access_token.expose()
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    // The real request handler over memory; TLS is covered by lan_service.rs.
    let exchange = || {
        runtime.block_on(async {
            let (mut client, mut server) = duplex(2048);
            client.write_all(head.as_bytes()).await.unwrap();
            let admitted = http::serve(&mut server, &service.state)
                .await
                .unwrap()
                .is_some();
            drop(server);
            let mut response = String::new();
            client.read_to_string(&mut response).await.unwrap();
            (admitted, response)
        })
    };
    let (admitted, response) = exchange();
    assert!(admitted && response.starts_with("HTTP/1.1 101 "));

    // The time that has passed never goes back, so the handler's later real
    // sample cannot revive the credential.
    let mut authority = service.state.authority().unwrap();
    let now = ClockSample::now().unwrap();
    let ended = asleep(&mut authority, now);
    authority.maintain(ended).unwrap();
    drop(authority);

    let shared: serde_json::Value = serde_json::from_str(include_str!(
        "../../../custom_components/cassist/tests/upgrade_denial.json"
    ))
    .unwrap();
    let (admitted, response) = exchange();
    assert!(!admitted);
    assert_eq!(response, shared["response"].as_str().unwrap());

    // A panic while holding the authority makes it unavailable for good. That
    // must not read as a rejected credential.
    let authority = &service.state.authority;
    let poisoned = thread::scope(|scope| {
        scope
            .spawn(|| {
                let _held = authority.lock().unwrap();
                panic!("synthetic authority poison");
            })
            .join()
    });
    assert!(poisoned.is_err());
    let (admitted, response) = exchange();
    assert!(!admitted);
    assert_eq!(response, shared["unavailable"].as_str().unwrap());
}

#[test]
fn real_service_mutations_cancel_pending_but_not_resource_owned_playback() {
    let service = service();
    let (grant, first) = pair(&service, 4);
    let (_, second) = pair(&service, 7);
    let d = Duration::from_secs(20);
    let pending = register(&service, &first, d, false);
    let active = register(&service, &first, d, true);
    let unaffected = register(&service, &second, d, false);
    service
        .replace_binding(first.controller_id, Permission::Control, acl())
        .unwrap();
    assert!(!pending.revoked(), "no-op replacement must not retire");
    assert!(service.revoke_grant(grant).unwrap());
    assert!(pending.is_drained());
    assert!(!unaffected.revoked());
    assert!(!active.revoked());

    let (entered, from_sink) = std::sync::mpsc::sync_channel(0);
    let (resume, until_release) = std::sync::mpsc::sync_channel(0);
    std::thread::scope(|s| {
        let borrowed = &active;
        s.spawn(move || {
            borrowed
                .send_in_fixture(|| {
                    entered.send(()).unwrap();
                    until_release.recv().unwrap();
                })
                .unwrap()
        });
        from_sink.recv().unwrap();

        let other = register(&service, &second, d, false);
        service
            .replace_binding(second.controller_id, Permission::Read, acl())
            .unwrap();
        assert!(other.is_drained());
        assert!(!active.revoked());
        assert_eq!(service.state.retire_output(&active).unwrap(), Some(false));
        assert!(active.revoked());
        assert!(!active.is_drained());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            assert!(tokio::time::timeout(Duration::ZERO, active.drained())
                .await
                .is_err());
            resume.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(1), active.drained())
                .await
                .unwrap();
        });
    });
    assert!(active.send_in_fixture(|| unreachable!()).is_err());
}

#[test]
fn actual_service_one_shot_expiry_and_shutdown_fence() {
    let service = service();
    let (_, controller) = pair(&service, 9);
    let expires = register(&service, &controller, Duration::from_millis(20), false);
    let resource = register_for(
        &service,
        &controller,
        Duration::from_secs(10),
        Duration::from_millis(100),
        true,
    );
    let active = register(&service, &controller, Duration::from_secs(10), true);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(async {
        tokio::time::timeout(Duration::from_millis(400), expires.drained())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), resource.drained())
            .await
            .unwrap();
    });
    assert!(!active.revoked());
    assert!(service.revoke_controller(controller.controller_id).unwrap());
    assert!(!active.revoked());
    service.shutdown().unwrap();
    assert!(active.is_drained());
}

#[test]
fn real_service_revoke_serializes_against_exact_transfer() {
    for nonce in 10..18u8 {
        let service = service();
        let (_, pair) = pair(&service, nonce);
        let controller = pair.controller_id;
        let fence = register(&service, &pair, Duration::from_secs(5), false);
        let rendezvous = std::sync::Barrier::new(2);
        let committed = std::thread::scope(|scope| {
            let sink = &fence;
            let race = &rendezvous;
            let state = &service.state;
            let worker = scope.spawn(move || {
                race.wait();
                let mut authority = state.authority().unwrap();
                let now = ClockSample::now().unwrap();
                authority
                    .authenticate(now, &pair.access_token)
                    .is_ok_and(|user| user.commit_output(sink, now.monotonic).is_ok())
            });
            rendezvous.wait();
            assert!(service.revoke_controller(controller).unwrap());
            worker.join().unwrap()
        });
        assert_eq!(fence.revoked(), !committed);
        service.shutdown().unwrap();
        assert!(fence.is_drained());
    }
}

#[test]
fn invalid_authority_scope_closes_outputs_and_cannot_reopen() {
    let service = service();
    let (_, pair) = pair(&service, 22);
    let active = register(&service, &pair, Duration::from_secs(5), true);
    let mut guard = service.state.authority().unwrap();
    let now = ClockSample::now().unwrap();
    guard.maintain(now.after(1)).unwrap();
    assert!(guard.maintain(now).is_err());
    assert!(active.is_drained());
    let now = now.after(1);
    let user = guard.authenticate(now, &pair.access_token).unwrap();
    assert!(user
        .register_output(
            &Arc::new(HandoffFence::default()),
            now.monotonic + Duration::from_secs(2),
            now.monotonic + Duration::from_secs(2)
        )
        .is_err());
}

/// The revision of a binding that was never replaced.
const FIRST: u64 = 0;

/// One player controller with one identifier. The count goes up
/// when the stored value is dropped, which needs the authority to be unlocked.
struct PlayerFixture {
    service: LocalService,
    pair: PairingReceipt,
    id: player::Identifier,
    dropped: Arc<std::sync::atomic::AtomicUsize>,
}

impl PlayerFixture {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let service = service();
        let (_, pair) = pair_with(&service, 51, AccessList::for_local_player());
        let dropped = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&dropped);
        let state = Arc::downgrade(&service.state);
        let on_drop = move || {
            let Some(state) = state.upgrade() else {
                return;
            };
            // The worker may hold it for a moment, but this thread must not.
            let limit = std::time::Instant::now() + Duration::from_secs(10);
            while state.authority.try_lock().is_err() {
                assert!(std::time::Instant::now() < limit, "authority is locked");
                thread::sleep(Duration::from_millis(1));
            }
            count.fetch_add(1, Ordering::Relaxed);
        };
        let item = player::Entry::new("synthetic", Some(Box::new(on_drop)));
        let authority = service.state.authority().unwrap();
        let (issued, discarded) =
            service
                .state
                .app
                .identifiers()
                .issue(pair.controller_id, FIRST, vec![item]);
        assert!(authority.has_binding(pair.controller_id, FIRST));
        drop(authority);
        drop(discarded);
        Self {
            id: issued.unwrap()[0],
            service,
            pair,
            dropped,
        }
    }

    fn socket(&self) -> ws::Admission<'_> {
        let bearer = Secret::parse(self.pair.access_token.expose()).unwrap();
        ws::Admission::new(&self.service.state, bearer, false, false, false).unwrap()
    }

    fn known(&self) -> bool {
        let identifiers = self.service.state.app.identifiers();
        identifiers
            .resolve(self.pair.controller_id, FIRST, self.id)
            .is_some()
    }

    fn drops(&self) -> usize {
        self.dropped.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The worker's own sweep may have taken the value, and still be at it.
    fn wait_for_drop(&self) {
        let limit = std::time::Instant::now() + Duration::from_secs(20);
        while self.drops() == 0 {
            assert!(std::time::Instant::now() < limit, "never dropped");
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(self.drops(), 1);
    }
}

#[test]
fn player_identifiers_survive_a_reconnect_and_end_with_a_revocation() {
    let fixture = PlayerFixture::new();
    drop(fixture.socket());
    assert!(fixture.known());
    let again = fixture.socket();
    assert!(fixture.known());

    // Another controller's revocation changes nothing.
    let (_, other) = pair(&fixture.service, 52);
    let revoke = |id| fixture.service.revoke_controller(id).unwrap();
    assert!(revoke(other.controller_id));
    assert!(fixture.known() && !again.is_invalidated());
    assert_eq!(fixture.drops(), 0);

    assert!(revoke(fixture.pair.controller_id));
    assert!(again.is_invalidated());
    assert!(!fixture.known());
    fixture.wait_for_drop();
}

#[test]
fn player_identifiers_end_when_the_binding_changes() {
    let fixture = PlayerFixture::new();
    fixture
        .service
        .replace_binding(
            fixture.pair.controller_id,
            Permission::Read,
            AccessList::for_local_player(),
        )
        .unwrap();
    assert!(!fixture.known());
    fixture.wait_for_drop();
}

#[test]
fn player_identifiers_end_when_the_controller_expires() {
    let fixture = PlayerFixture::new();
    let state = &fixture.service.state;
    let mut authority = state.authority().unwrap();
    let now = ClockSample::now().unwrap();
    let expired = asleep(&mut authority, now);
    assert!(fixture.known());
    state.maintain_locked(&mut authority, false, Ok(expired));
    // Forgotten at once, but not dropped under the lock.
    assert!(!fixture.known());
    assert_eq!(fixture.drops(), 0);
    drop(authority);
    state.app.identifiers().sweep();
    fixture.wait_for_drop();
}

fn upgrade_request(service: &LocalService, pair: &PairingReceipt, offer: &str) -> String {
    format!(
        "GET /v1/app HTTP/1.1\r\nHost: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Protocol: cassist.app.v1\r\nAuthorization: Bearer {}\r\n{offer}\r\n",
        service.address,
        pair.access_token.expose()
    )
}

#[test]
fn only_an_exact_player_offer_turns_on_keepalive() {
    use tokio::io::AsyncWriteExt;

    let service = service();
    let (_, pair) = pair_with(&service, 61, AccessList::for_local_player());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .unwrap();
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        for (offer, expected) in [
            ("Cassist-Local-Player: 1\r\n", Some(true)),
            ("", None),
            ("Cassist-Local-Player: 2\r\n", None),
            (
                "Cassist-Local-Player: 1\r\nCassist-Local-Player: 1\r\n",
                None,
            ),
        ] {
            let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (mut server, _) = listener.accept().await.unwrap();
            assert_eq!(keepalive::configured(&server), None);
            let request = upgrade_request(&service, &pair, offer);
            client.write_all(request.as_bytes()).await.unwrap();
            let admission = http::serve(&mut server, &service.state).await.unwrap();
            assert_eq!(admission.unwrap().local_player, expected.is_some());
            assert_eq!(keepalive::configured(&server), expected, "{offer:?}");
        }
    });
}

#[test]
fn a_connection_that_cannot_be_probed_upgrades_without_the_player() {
    use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt};

    let service = service();
    let (_, pair) = pair_with(&service, 62, AccessList::for_local_player());
    let request = upgrade_request(&service, &pair, "Cassist-Local-Player: 1\r\n");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (mut client, mut server) = duplex(2048);
        client.write_all(request.as_bytes()).await.unwrap();
        let admission = http::serve(&mut server, &service.state).await.unwrap();
        assert!(!admission.unwrap().local_player);
        drop(server);
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 101 "));
        assert!(!response.contains("Cassist-"));
    });
}

#[test]
fn a_player_offer_turns_on_keepalive_below_tls() {
    use tokio::io::AsyncWriteExt;

    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let leaf = certificate.cert.der().clone();
    let key = PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into();
    let origin = format!("https://{address}");
    let (identity, tls) = Identity::configure(address, &origin, leaf.clone(), &key).unwrap();
    let service =
        LocalService::start_configured(listener, identity, tls.clone(), None, None, None).unwrap();
    let (_, pair) = pair_with(&service, 63, AccessList::for_local_player());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(leaf).unwrap();
    let client = rustls::ClientConfig::builder_with_provider(tls_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .unwrap();
    runtime.block_on(async {
        // Accepted here and not by the service, to look at the socket itself.
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        for (offer, expected) in [("Cassist-Local-Player: 1\r\n", Some(true)), ("", None)] {
            let socket = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (accepted, _) = listener.accept().await.unwrap();
            let name = rustls::pki_types::ServerName::try_from("127.0.0.1").unwrap();
            let (client, server) =
                tokio::join!(connector.connect(name, socket), tls.accept(accepted));
            let (mut client, mut server) = (client.unwrap(), server.unwrap());
            assert_eq!(keepalive::configured(server.get_ref().0), None);
            let request = upgrade_request(&service, &pair, offer);
            client.write_all(request.as_bytes()).await.unwrap();
            client.flush().await.unwrap();
            let admission = http::serve(&mut server, &service.state).await.unwrap();
            assert_eq!(admission.unwrap().local_player, expected.is_some());
            assert_eq!(keepalive::configured(server.get_ref().0), expected);
        }
    });
}

#[test]
fn a_socket_protects_the_identifiers_of_its_controller_until_it_closes() {
    const ALL: usize = ws::MAX_SOCKETS;
    let service = service();
    let state = &service.state;
    let identifiers = state.app.identifiers();
    let pairs: Vec<_> = (0..=ALL as u8)
        .map(|nonce| pair_with(&service, 64 + nonce, AccessList::for_local_player()).1)
        .collect();
    let issue = |n: usize| {
        let item = player::Entry::new("synthetic", None);
        let (issued, _discarded) = identifiers.issue(pairs[n].controller_id, FIRST, vec![item]);
        issued.unwrap()[0]
    };
    // This also makes the controller the last one used.
    let known = |n: usize, id| {
        identifiers
            .resolve(pairs[n].controller_id, FIRST, id)
            .is_some()
    };
    let ids: Vec<_> = (0..ALL).map(issue).collect();
    let bearer = Secret::parse(pairs[0].access_token.expose()).unwrap();
    let socket = ws::Admission::new(state, bearer, false, false, false).unwrap();

    // The first is the longest unused, but connected. So the second has to go.
    let last = issue(ALL);
    assert!(known(0, ids[0]));
    assert!(!known(1, ids[1]));

    drop(socket);
    assert!((2..ALL).all(|n| known(n, ids[n])) && known(ALL, last));
    issue(1);
    assert!(!known(0, ids[0]));
    assert!(known(2, ids[2]));
}
