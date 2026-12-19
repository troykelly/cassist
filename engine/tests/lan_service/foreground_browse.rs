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

/// Test-only peer driven over anonymous pipes by the JVM qualification runner.
#[test]
#[ignore = "interactive synthetic JVM parent over private stdin/stdout"]
fn java_foreground_browse_fixture() {
    assert_eq!(
        std::env::var("CASSIST_SYNTHETIC_FOREGROUND_BROWSE_TEST").as_deref(),
        Ok("1")
    );
    for fd in ["/proc/self/fd/0", "/proc/self/fd/1"] {
        assert!(std::fs::read_link(fd)
            .unwrap()
            .as_os_str()
            .as_encoded_bytes()
            .starts_with(b"pipe:["));
    }
    let (upstream, _, origin, trust) = super::super::provider_fixture_parts();
    let reservation = reserve();
    let (_, base) = provision(reservation.local_addr().unwrap());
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
    let port = Arc::clone(&reservation.port);
    let mut child = start(&frame, reservation, "JVM scoped browse ready");
    let count = || upstream.calls.load(Ordering::SeqCst);
    let (grant_id, envelope) = issue(&mut child);
    assert_eq!(count(), 0);
    println!("FOREGROUND_BROWSE_ENVELOPE {envelope}");
    io::stdout().flush().unwrap();

    let mut input = io::stdin().lock();
    let arrived = |counter: &std::sync::atomic::AtomicUsize| {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while counter.load(Ordering::SeqCst) == 0 {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    // Fixed script: setup, summary, roots, forged row, children, quiet/arm,
    // revoke a held read, and verify post-revocation silence before release.
    for (expected, calls) in [
        (b'S', 0),
        (b'P', 0),
        (b'R', 1),
        (b'F', 1),
        (b'C', 3),
        (b'A', 3),
        (b'V', 4),
        (b'D', 4),
    ] {
        let mut command = [0];
        if input.read(&mut command).unwrap() == 0 {
            break; // JVM failure: dropping Process still closes/reaps the child.
        }
        assert_eq!(command[0], expected, "unexpected JVM fixture phase");
        match expected {
            b'A' => upstream.mode.store(3, Ordering::SeqCst),
            b'V' => {
                arrived(&upstream.stalled);
                revoke(&mut child, 2, &grant_id);
                arrived(&upstream.abandoned);
            }
            _ => {}
        }
        assert_eq!(count(), calls, "unexpected upstream request count");
        println!("FOREGROUND_BROWSE_OK");
        io::stdout().flush().unwrap();
    }
    child.send(&[0, 1, 4]);
    assert!(child.wait().success());
    let _reusable = port.bind();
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
    let forged = app_call(
        &mut app,
        4,
        "library.children",
        json!({"itemId":"abs-hidden"}),
        5000,
    );
    assert_eq!(forged["type"], "error");
    assert_eq!(count(), 1);
    let children = app_call(
        &mut app,
        5,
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

    // Retire a real in-flight upstream read, not just an idle connection.
    let (_, envelope) = issue(&mut child);
    let body = pairing(&envelope, NONCE);
    let paired = peer.request(&pair_head(body.len()), &body);
    assert_eq!(paired.status, 201);
    let mut inflight = app_connect(&peer, &paired.body["accessToken"]);
    assert_eq!(app_read(&mut inflight)["type"], "hello");
    let providers = app_call(&mut inflight, 1, "library.providers", json!({}), 1000);
    upstream.mode.store(3, Ordering::SeqCst);
    super::super::app_send(
        &mut inflight,
        2,
        "library.roots",
        json!({"providerId":providers["body"]["providers"][0]["id"]}),
        5000,
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while upstream.stalled.load(Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    child.send(&[0, 1, 4]);
    assert!(child.wait().success());
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while upstream.abandoned.load(Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(count(), 4);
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

    let reservation = reserve();
    let (_, base) = provision(reservation.local_addr().unwrap());
    let oversized_root = [b'x'; 129];
    let mut oversize = fields.to_vec();
    oversize[4] = &oversized_root;
    refused(&boot(&base, &oversize), reservation);

    // A declared frame beyond the aggregate limit refuses even with no body.
    let mut child = Process::new();
    child.send(&(27 * 1024u16 + 1).to_be_bytes());
    let mut pipe = child.0.stdout.take().unwrap();
    assert!(!child.wait().success());
    assert_eq!(pipe.read(&mut [0]).unwrap(), 0);

    // EOF before the complete v2 payload cannot result in an acknowledgement.
    let reservation = reserve();
    let (_, base) = provision(reservation.local_addr().unwrap());
    let frame = boot(&base, fields);
    let mut child = Process::new();
    let port = reservation.release();
    child.send(&frame[..frame.len() - 1]);
    drop(child.0.stdin.take());
    let mut pipe = child.0.stdout.take().unwrap();
    assert!(!child.wait().success());
    assert_eq!(pipe.read(&mut [0]).unwrap(), 0);
    let _released = port.bind();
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
