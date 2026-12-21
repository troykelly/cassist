// SPDX-License-Identifier: Apache-2.0
use super::*;
use serde::Deserialize;
use std::io::{self, Read};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct NativeFixture {
    port: u16,
    root_der_b64: String,
    environment: String,
    tenant: String,
    registration: String,
    route: String,
    generation: String,
    instance: String,
    lease: String,
    proof: String,
    expires: u64,
}

/// Only the pinned hosted fixture invokes this ignored test by exact name.
/// No production code can construct a connection targeting loopback.
#[tokio::test]
#[ignore = "requires the mandatory native workerd runner's bounded synthetic stdin"]
async fn native_workerd_peer() {
    let mut configuration = Zeroizing::new(Vec::new());
    let len = io::stdin()
        .lock()
        .take(8193)
        .read_to_end(&mut configuration)
        .expect("read bounded fixture input");
    assert!((1..=8192).contains(&len));
    let decoded: NativeFixture =
        serde_json::from_slice(&configuration).expect("valid fixture input");
    drop(configuration);
    let root = URL_SAFE_NO_PAD
        .decode(decoded.root_der_b64.as_bytes())
        .expect("valid fixture root encoding");
    assert!(decoded.port > 1023);
    let (transport, _owner) = Installed::prepare(VerifiedInstallation {
        environment: &decoded.environment,
        tenant: &decoded.tenant,
        registration: &decoded.registration,
        route: &decoded.route,
        generation: &decoded.generation,
        instance: &decoded.instance,
        lease: &decoded.lease,
        proof: Zeroizing::new(decoded.proof),
        expires_ms: decoded.expires,
        endpoint: SocketAddr::from(([127, 0, 0, 1], decoded.port)),
        hostname: "engine.fixture.invalid",
        path: "/rust/engine",
        roots: &[root.as_slice()],
    })
    .expect("accepted fixture installation");
    let result = transport
        .run_with_ready(|| println!("native Rust capabilities peer ready"))
        .await;
    assert_eq!(result, Ok(()), "peer closed cleanly");
    println!("native Rust capabilities peer completed");
}

#[test]
fn local_and_non_approved_address_classes_are_denied() {
    for addr in [
        "127.0.0.1",
        "0.0.0.0",
        "10.1.2.3",
        "100.64.0.2",
        "192.168.0.1",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.2",
        "224.0.0.1",
        "::1",
        "::ffff:127.0.0.1",
        "fe80::1",
        "fc00::1",
        "2001:db8::1",
        "2002::1",
    ] {
        assert!(!public_address(addr.parse().unwrap()));
    }
}

#[test]
fn exact_profile_denies_duplicate_and_extended_upgrade() {
    let mut upgrade = Response::builder()
        .status(101)
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-accept", "fixture")
        .header("sec-websocket-protocol", PROTOCOL)
        .body(())
        .unwrap();
    assert!(strict_response(&upgrade));
    for extra in [
        "sec-websocket-extensions",
        "content-length",
        "transfer-encoding",
        "location",
        "set-cookie",
    ] {
        upgrade
            .headers_mut()
            .insert(extra, HeaderValue::from_static("fixture"));
        assert!(!strict_response(&upgrade));
        upgrade.headers_mut().remove(extra);
    }
    upgrade
        .headers_mut()
        .append("sec-websocket-protocol", HeaderValue::from_static(PROTOCOL));
    assert!(!strict_response(&upgrade));
}
