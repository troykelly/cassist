// SPDX-License-Identifier: Apache-2.0
use super::*;

#[test]
#[ignore = "synthetic JVM command driver, inherited stdin/stdout only"]
fn java_commands_fixture() {
    assert_eq!(
        std::env::var("CASSIST_SYNTHETIC_COMMAND_TEST").as_deref(),
        Ok("1")
    );
    let (_upstream, library) = provider_fixture();
    let fixture = setup_with_catalogs(
        "127.0.0.1",
        "127.0.0.1:0",
        Some(SessionCatalog::new(&["syntheticTarget"], &["syntheticSource"]).unwrap()),
        Some(library),
    );
    let owner = session_pair(
        &fixture,
        session_acl(true)
            .with_library_accounts(&["privateAbs", "privateEmby"])
            .unwrap(),
    );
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
    for n in 1..=2 {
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
                key(n),
                status.body["controlRevision"].as_str().unwrap()
            ),
            r#"{"kind":"enqueue","sourceId":"syntheticSource","beforeEntryId":null}"#,
        );
        assert_eq!(reply.status, 200);
    }
    println!(
        "COMMAND_FIXTURE {}",
        json!({"origin":format!("https://{}",fixture.address),"pin":leaf_pin(&fixture.leaf),"token":owner["accessToken"],"instance":caps["engineInstance"],"session":path.rsplit('/').next().unwrap()})
    );
    io::stdout().flush().unwrap();
    assert_eq!(io::stdin().lock().lines().next().unwrap().unwrap(), "stop");
    fixture.service.shutdown().unwrap();
    println!("COMMAND_OK");
}
