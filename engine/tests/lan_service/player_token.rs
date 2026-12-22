// SPDX-License-Identifier: Apache-2.0
//! What a controller with only the `local_player` right gets, and that every
//! other controller still gets exactly the same bytes as before.
use super::*;

const LAST_REQUEST: u32 = 100;

/// Sessions and a provider library exist, so nothing is missing by accident.
fn full_fixture() -> (Upstream, Fixture) {
    let (upstream, library) = provider_fixture();
    let catalog = SessionCatalog::new(&["syntheticTarget"], &["syntheticSource"]).unwrap();
    let fixture = setup_with_catalogs("127.0.0.1", "127.0.0.1:0", Some(catalog), Some(library));
    (upstream, fixture)
}

fn raw(f: &Fixture, head: &str) -> String {
    let mut tls = f.peer("127.0.0.1", &leaf_pin(&f.leaf)).unwrap();
    String::from_utf8(f.exchange_raw("127.0.0.1", head, b"", &mut tls)).unwrap()
}

/// Everything up to the first frame.
fn raw_upgrade(f: &Fixture, token: &Value, headers: &str) -> (String, AppClient) {
    use tokio_tungstenite::tungstenite::{protocol::Role, WebSocket};
    let mut tls = f.peer("127.0.0.1", &leaf_pin(&f.leaf)).unwrap();
    let mut head = app_head(token).replace("@host", &f.address.to_string());
    head.insert_str(head.len() - 2, headers);
    tls.write_all(head.as_bytes()).unwrap();
    tls.flush().unwrap();
    let mut reply = Vec::new();
    while !reply.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        tls.read_exact(&mut byte).unwrap();
        reply.push(byte[0]);
    }
    let client = WebSocket::from_raw_socket(tls, Role::Client, None);
    (String::from_utf8(reply).unwrap(), client)
}

fn text(client: &mut AppClient) -> String {
    client.read().unwrap().into_text().unwrap().to_string()
}

fn capabilities(instance: &str, queue: &str, library: &str, targets: &str) -> String {
    format!(
        r#"{{"engineInstance":"{instance}","permission":"control","features":{{"sessionControl":"unsupported","queueEditing":"{queue}","seek":"unsupported","presentationEvidence":"unsupported","graphEditing":"unsupported"{library}}},"targetSetIds":[{targets}],"graphIds":[],"maxSessions":32,"maxQueueEntries":128}}"#
    )
}

fn ok(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nCache-Control: no-store\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

const UPGRADED: &str = "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\
    Upgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\
    Sec-WebSocket-Protocol: cassist.app.v1\r\n";

const NOT_FOUND: &str = "HTTP/1.1 404 Not Found\r\nConnection: close\r\n\
    Cache-Control: no-store\r\nContent-Type: application/problem+json\r\n\
    Content-Length: 63\r\n\r\n\
    {\"type\":\"/problems/not_found\",\"title\":\"Not found\",\"status\":404}";

#[test]
fn a_player_token_gets_its_capabilities_and_not_found_on_every_other_route() {
    let (upstream, f) = full_fixture();
    let player = session_pair(&f, AccessList::for_local_player());
    let instance = player["engineInstance"].as_str().unwrap();
    assert_eq!(
        raw(&f, &cap_head(&player["accessToken"])),
        ok(&capabilities(instance, "unsupported", "", ""))
    );

    // A session that exists, so that its routes have something to hide.
    let owner = session_pair(&f, session_acl(true));
    let start = format!("{}Engine-Instance: {instance}\r\n", key(1));
    let create = r#"{"targetSetId":"syntheticTarget"}"#;
    let created = request_session(&f, &owner, "POST", "/v1/sessions", &start, create);
    assert_eq!(created.status, 201);
    let session = format!(
        "/v1/sessions/{}",
        created.body["sessionId"].as_str().unwrap()
    );
    // The right is checked before the revision, so any valid form will do.
    let opaque = "A".repeat(24);
    let edit = format!("{}If-Match: \"{opaque}\"\r\n", key(2));
    let command = r#"{"kind":"enqueue","sourceId":"syntheticSource","beforeEntryId":null}"#;
    let routes: [(&str, String, &str, &str); 12] = [
        ("GET", "/v1/sessions".into(), "", ""),
        ("POST", "/v1/sessions".into(), &start, create),
        ("GET", session.clone(), "", ""),
        ("POST", session.clone(), &edit, command),
        ("DELETE", session.clone(), &edit, ""),
        ("GET", format!("{session}/now-playing"), "", ""),
        ("GET", format!("{session}/changes"), "", ""),
        ("GET", "/v1/providers".into(), "", ""),
        ("GET", format!("/v1/providers/{opaque}/libraries"), "", ""),
        (
            "GET",
            format!("/v1/library/items/{opaque}/children"),
            "",
            "",
        ),
        ("GET", "/v1/graphs/syntheticGraph".into(), "", ""),
        ("POST", "/v1/admin/revoke".into(), "", ""),
    ];
    for (method, path, headers, body) in &routes {
        request_session(&f, &player, method, path, headers, body).problem(
            404,
            "not_found",
            "Not found",
        );
    }
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        request_session(&f, &owner, "GET", &session, "", "").status,
        200
    );
}

#[test]
fn a_player_socket_answers_only_capabilities() {
    let (upstream, full) = full_fixture();
    // The same bytes with sessions and a library as without.
    for f in [full, setup("127.0.0.1", "127.0.0.1:0")] {
        only_capabilities(&f);
    }
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 0);
}

fn only_capabilities(f: &Fixture) {
    let player = session_pair(f, AccessList::for_local_player());
    let instance = player["engineInstance"].as_str().unwrap();
    let headers = "Cassist-Session-Watch: 1\r\nCassist-Session-Commands: 1\r\n\
                   Cassist-Library-Audio-Detail: 1\r\nCassist-Local-Wave: 1\r\n";
    let (reply, mut client) = raw_upgrade(f, &player["accessToken"], headers);
    // This echo means only that the engine knows the header.
    assert_eq!(reply, format!("{UPGRADED}Cassist-Local-Wave: 1\r\n\r\n"));
    assert_eq!(app_read(&mut client)["maxInFlight"], 1);
    app_send(&mut client, 1, "engine.capabilities", json!({}), 5000);
    let body: Value = serde_json::from_str(&capabilities(instance, "unsupported", "", "")).unwrap();
    assert_eq!(
        app_read(&mut client),
        json!({"type":"result","id":1,"body":body})
    );
    let opaque = "A".repeat(24);
    let command = json!({"sessionId":"A".repeat(22),"ifMatch":"x","idempotencyKey":"x",
        "command":{"kind":"enqueue","sourceId":"syntheticSource","beforeEntryId":null}});
    let operations = [
        (
            "session.watch",
            json!({"scope":"list"}),
            "capability_unsupported",
        ),
        ("session.command", command, "capability_unsupported"),
        ("localwave.metadata.v1", json!({}), "not_found"),
        ("library.providers", json!({}), "not_found"),
        ("library.roots", json!({"providerId":opaque}), "not_found"),
        ("library.children", json!({"itemId":opaque}), "not_found"),
    ];
    for (id, (op, body, code)) in (2..).zip(operations) {
        assert_eq!(
            app_call(&mut client, id, op, body, 5000),
            json!({"type":"error","id":id,"code":code}),
            "{op}"
        );
    }
    // The refusals left the socket usable.
    let last = app_call(
        &mut client,
        LAST_REQUEST,
        "engine.capabilities",
        json!({}),
        5000,
    );
    assert_eq!(last["type"], "result");
}

#[test]
fn only_an_exact_local_player_offer_is_echoed() {
    let (_upstream, f) = full_fixture();
    let player = session_pair(&f, AccessList::for_local_player());
    let other = session_pair(&f, session_acl(true));
    let one = "Cassist-Local-Player: 1\r\n";
    for pair in [&player, &other] {
        for offer in [
            String::new(),
            one.to_owned(),
            one.repeat(2),
            "cassist-local-player: 01\r\n".to_owned(),
            "Cassist-Local-Player: \r\n".to_owned(),
        ] {
            // A malformed or repeated offer does not fail the upgrade either.
            // The slot of the last socket is free only just after it has closed.
            let limit = Instant::now() + Duration::from_secs(10);
            let (reply, mut client) = loop {
                let upgraded = raw_upgrade(&f, &pair["accessToken"], &offer);
                if !upgraded.0.starts_with("HTTP/1.1 429 ") {
                    break upgraded;
                }
                assert!(Instant::now() < limit, "the slot stays taken");
                thread::sleep(Duration::from_millis(20));
            };
            // Whether or not the controller has the right. This engine has no player,
            // but on Linux it could have one.
            let negotiated = offer == one && cfg!(target_os = "linux");
            let echo = if negotiated { one } else { "" };
            assert_eq!(reply, format!("{UPGRADED}{echo}\r\n"), "{offer:?}");
            let (places, answers) = if negotiated {
                (4, ["not_found", "not_found", "invalid_request"])
            } else {
                (1, ["capability_unsupported"; 3])
            };
            assert_eq!(app_read(&mut client)["maxInFlight"], places);
            let operations = [
                "localplayer.watch",
                "localplayer.browse",
                "localplayer.command",
            ];
            for (id, (op, code)) in (1..).zip(operations.into_iter().zip(answers)) {
                assert_eq!(
                    app_call(&mut client, id, op, json!({}), 5000),
                    json!({"type":"error","id":id,"code":code})
                );
            }
            client.close(None).unwrap();
            while client.read().is_ok() {}
        }
    }
}

#[test]
fn a_revoked_player_loses_its_socket_and_its_token() {
    let (_upstream, f) = full_fixture();
    let player = session_pair(&f, AccessList::for_local_player());
    let token = &player["accessToken"];
    let mut client = app_connect(&f, token);
    assert_eq!(app_read(&mut client)["type"], "hello");
    assert_eq!(f.request(&app_head(token), b"").status, 429);
    let id = ControllerId::parse(player["controllerId"].as_str().unwrap()).unwrap();
    assert!(f.service.revoke_controller(id).unwrap());
    assert!(client.read().is_err());
    assert_eq!(f.request(&cap_head(token), b"").status, 401);
    assert_eq!(f.request(&app_head(token), b"").status, 401);
}

#[test]
fn every_other_token_gets_the_same_bytes_as_before() {
    let (_upstream, f) = full_fixture();
    let list = AccessList::new(&["syntheticTarget"], &["syntheticSource"], &[], &[])
        .unwrap()
        .with_library_accounts(&["privateAbs"])
        .unwrap();
    let empty = AccessList::new(&[], &[], &[], &[]).unwrap();
    for (list, queue, library, targets) in [
        (list, "available", "available", r#""syntheticTarget""#),
        (empty, "unavailable", "unavailable", ""),
    ] {
        let pair = session_pair(&f, list);
        let token = &pair["accessToken"];
        let instance = pair["engineInstance"].as_str().unwrap();
        let library = format!(r#","providerLibrary":"{library}""#);
        let expected = capabilities(instance, queue, &library, targets);
        assert_eq!(raw(&f, &cap_head(token)), ok(&expected));
        let other = cap_head(token).replace("/v1/capabilities", "/v1/unknown");
        assert_eq!(raw(&f, &other), NOT_FOUND);

        let (reply, mut client) = raw_upgrade(&f, token, "");
        assert_eq!(reply, format!("{UPGRADED}\r\n"));
        let hello = text(&mut client);
        let connection: Value = serde_json::from_str(&hello).unwrap();
        let connection = connection["connectionId"].as_str().unwrap();
        assert_eq!(
            hello,
            format!(
                r#"{{"type":"hello","version":1,"engineInstance":"{instance}","connectionId":"{connection}","binding":"direct_tls","maxInFlight":1}}"#
            )
        );
        app_send(&mut client, 1, "engine.capabilities", json!({}), 5000);
        // The socket reply sorts its keys, because it goes through a `Value`.
        let body: Value = serde_json::from_str(&expected).unwrap();
        assert_eq!(
            text(&mut client),
            format!(r#"{{"type":"result","id":1,"body":{body}}}"#)
        );
        app_send(
            &mut client,
            2,
            "session.watch",
            json!({"scope":"list"}),
            5000,
        );
        assert_eq!(
            text(&mut client),
            r#"{"type":"error","id":2,"code":"capability_unsupported"}"#
        );
        drop(client);
    }
}
