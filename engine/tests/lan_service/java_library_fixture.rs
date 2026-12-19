// SPDX-License-Identifier: Apache-2.0
use super::*;

#[test]
#[ignore = "synthetic JVM driver, inherited stdin/stdout only"]
fn java_library_fixture() {
    assert_eq!(
        std::env::var("CASSIST_SYNTHETIC_LIBRARY_TEST").as_deref(),
        Ok("1")
    );
    let (upstream, library) = provider_fixture();
    let fixture = setup_with_catalogs(
        "127.0.0.1",
        "127.0.0.1:0",
        Some(SessionCatalog::new(&["syntheticTarget"], &["syntheticSource"]).unwrap()),
        Some(library),
    );
    let owner = session_pair(&fixture, session_acl(true));
    let reader = fixture
        .service
        .issue_grant(
            Permission::Read,
            session_acl(true)
                .with_library_accounts(&["privateAbs", "privateEmby"])
                .unwrap(),
        )
        .unwrap();
    let envelope = serde_json::from_slice(&reader.envelope).unwrap();
    let body = pairing(&envelope, NONCE);
    let receipt = fixture.request(&pair_head(body.len()), &body);
    assert_eq!(receipt.status, 201);
    let reader = receipt.body;
    let reader_id = ControllerId::parse(reader["controllerId"].as_str().unwrap()).unwrap();
    let caps = fixture.request(&cap_head(&owner["accessToken"]), &[]).body;
    let created = request_session(
        &fixture,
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
    let path = created
        .headers
        .lines()
        .find_map(|h| h.strip_prefix("Location: "))
        .unwrap();
    let id = path.rsplit('/').next().unwrap();
    fixture
        .service
        .set_session_read_share(id, reader_id, true)
        .unwrap();
    println!(
        "LIBRARY_FIXTURE {}",
        json!({"origin":format!("https://{}",fixture.address),"pin":leaf_pin(&fixture.leaf),"token":reader["accessToken"],"instance":caps["engineInstance"]})
    );
    io::stdout().flush().unwrap();
    for command in io::stdin().lock().lines() {
        match command.unwrap().as_str() {
            "count" => {
                println!("LIBRARY_COUNT {}", upstream.calls.load(Ordering::SeqCst));
            }
            "changed" => {
                upstream.mode.store(1, Ordering::SeqCst);
                println!("LIBRARY_OK");
            }
            "stall" => {
                upstream.mode.store(3, Ordering::SeqCst);
                println!("LIBRARY_OK");
            }
            "detail-drift" => {
                upstream.mode.store(6, Ordering::SeqCst);
                println!("LIBRARY_OK");
            }
            "detail-stall" => {
                upstream.mode.store(8, Ordering::SeqCst);
                println!("LIBRARY_OK");
            }
            "await-abandoned" => {
                let deadline = Instant::now() + Duration::from_secs(2);
                while upstream.abandoned.load(Ordering::SeqCst) == 0 {
                    assert!(Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(5));
                }
                println!("LIBRARY_OK");
            }
            "normal" => {
                upstream.mode.store(0, Ordering::SeqCst);
                println!("LIBRARY_OK");
            }
            change @ ("podcasts" | "podcast-moved" | "episodes-changed" | "episode-stall") => {
                upstream.mode.store(
                    match change {
                        "podcasts" => 30,
                        "podcast-moved" => 31,
                        "episodes-changed" => 32,
                        "episode-stall" => 36,
                        _ => unreachable!(),
                    },
                    Ordering::SeqCst,
                );
                println!("LIBRARY_OK");
            }
            change @ ("moved-folder" | "foreign-track" | "removed-root" | "changed-tracks"
            | "stall-album" | "stall-track") => {
                upstream.mode.store(
                    match change {
                        "moved-folder" => 14,
                        "foreign-track" => 15,
                        "removed-root" => 16,
                        "changed-tracks" => 17,
                        "stall-album" => 18,
                        "stall-track" => 23,
                        _ => unreachable!(),
                    },
                    Ordering::SeqCst,
                );
                println!("LIBRARY_OK");
            }
            "await-stall" => {
                let deadline = Instant::now() + Duration::from_secs(2);
                while upstream.stalled.load(Ordering::SeqCst) == 0 {
                    assert!(Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(5));
                }
                println!("LIBRARY_OK");
            }
            "enqueue" => {
                let status = request_session(
                    &fixture,
                    &owner,
                    "GET",
                    &format!("{path}/now-playing"),
                    "",
                    "",
                );
                let reply = request_session(
                    &fixture,
                    &owner,
                    "POST",
                    path,
                    &format!(
                        "{}If-Match: {}\r\n",
                        key(1),
                        status.body["controlRevision"].as_str().unwrap()
                    ),
                    r#"{"kind":"enqueue","sourceId":"syntheticSource","beforeEntryId":null}"#,
                );
                assert_eq!(reply.status, 200);
                println!("LIBRARY_OK");
            }
            "revoke" => {
                fixture.service.revoke_controller(reader_id).unwrap();
                println!("LIBRARY_OK");
            }
            "stop" => {
                fixture.service.shutdown().unwrap();
                println!("LIBRARY_OK");
                io::stdout().flush().unwrap();
                return;
            }
            _ => panic!("unexpected synthetic fixture command"),
        }
        io::stdout().flush().unwrap();
    }
    panic!("driver exited without stopping fixture");
}
