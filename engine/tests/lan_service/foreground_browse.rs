// SPDX-License-Identifier: Apache-2.0
use super::*;
use std::sync::atomic::Ordering;

fn boot(base: &[u8], fields: &[&[u8]]) -> Zeroizing<Vec<u8>> {
    let mut payload = Zeroizing::new(base[2..].to_vec());
    payload[0] = 2;
    for field in fields {
        pack(&mut payload, field);
    }
    let mut frame = Zeroizing::new(Vec::new());
    pack(&mut frame, &payload);
    frame
}

#[test]
fn foreground_v2_scoped_browse_through_real_child() {
    let (upstream, _, origin, trust) = super::super::provider_fixture_parts();
    let reservation = reserve();
    let (peer, base) = provision(reservation.local_addr().unwrap());
    let frame = boot(
        &base,
        &[
            origin.as_bytes(),
            b"127.0.0.1",
            trust.as_ref(),
            b"synthetic-abs",
            b"abs-root",
        ],
    );
    let mut child = start(&frame, reservation, "scoped browse ready");
    let count = || upstream.calls.load(Ordering::SeqCst);
    assert_eq!(count(), 0);
    let (_, envelope) = issue(&mut child);
    assert_eq!(envelope["spkiSha256"], leaf_pin(&peer.leaf));
    let body = pairing(&envelope, NONCE);
    let paired = peer.request(&pair_head(body.len()), &body);
    assert_eq!(paired.status, 201);
    assert_eq!(paired.body["permission"], "read");
    let token = &paired.body["accessToken"];
    let mut app = app_connect(&peer, token);
    assert_eq!(app_read(&mut app)["type"], "hello");
    let cap = app_call(&mut app, 1, "engine.capabilities", json!({}), 1000);
    assert_eq!(cap["body"]["features"]["providerLibrary"], "available");
    assert_eq!(cap["body"]["features"]["queueEditing"], "unsupported");
    assert_eq!(cap["body"]["targetSetIds"], json!([]));
    let providers = app_call(&mut app, 2, "library.providers", json!({}), 1000);
    let providers = providers["body"]["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["kind"], "audiobookshelf");
    assert_eq!(count(), 0);

    let roots = app_call(
        &mut app,
        3,
        "library.roots",
        json!({"providerId":providers[0]["id"]}),
        5000,
    );
    let roots = roots["body"]["items"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0]["title"], "Fiction");
    assert_eq!(roots[0]["children"], "available");
    assert_eq!(count(), 1);
    let children = app_call(
        &mut app,
        4,
        "library.children",
        json!({"itemId":roots[0]["id"]}),
        5000,
    );
    let items = children["body"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 32);
    assert!(items.iter().all(|row| row["title"] == "Story"));
    assert_eq!(count(), 3);

    revoke(
        &mut child,
        3,
        paired.body["controllerId"].as_str().unwrap().as_bytes(),
    );
    assert_eq!(peer.request(&cap_head(token), &[]).status, 401);
    child.send(&[0, 1, 4]);
    assert!(child.wait().success());
    assert_eq!(count(), 3);
}

#[test]
fn foreground_v2_refuses_malformed_bootstrap() {
    let (trust, _) = keypair("fixture.invalid");
    let fields: &[&[u8]] = &[
        b"https://fixture.invalid",
        b"127.0.0.1",
        trust.as_ref(),
        b"synthetic-abs",
        b"abs-root",
    ];
    for (index, invalid) in [
        (0, b"http://fixture.invalid".as_slice()),
        (0, b"https://fixture.invalid/api"),
        (0, b"https://fixture.invalid@other.invalid"),
        (0, b"https://127.0.0.2"), // address does not match configured IP
        (1, b"0.0.0.0"),
        (2, b"invalid DER"),
        (3, b"two words"),
        (4, b"../other-root"),
    ] {
        let reservation = reserve();
        let (_, base) = provision(reservation.local_addr().unwrap());
        let mut bad = fields.to_vec();
        bad[index] = invalid;
        refused(&boot(&base, &bad), reservation);
    }
    let reservation = reserve();
    let (_, base) = provision(reservation.local_addr().unwrap());
    refused(&boot(&base, &fields[..4]), reservation);
    let reservation = reserve();
    let (_, base) = provision(reservation.local_addr().unwrap());
    let mut trailing = fields.to_vec();
    trailing.push(b"unexpected");
    refused(&boot(&base, &trailing), reservation);
}

fn refused(frame: &[u8], reservation: Reservation) {
    let mut child = Process::new();
    child.send_boot(frame, reservation);
    let port = Arc::clone(child.1.port.as_ref().unwrap());
    let mut pipe = child.0.stdout.take().unwrap();
    assert!(!child.wait().success());
    assert_eq!(pipe.read(&mut [0]).unwrap(), 0);
    let _released = port.bind();
}
