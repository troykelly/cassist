// SPDX-License-Identifier: Apache-2.0
use super::*;
use serde::Deserialize;
use std::io::{self, Read};
use tokio::{
    io::{duplex, AsyncReadExt, AsyncWriteExt, DuplexStream},
    task::JoinHandle,
};
use tokio_tungstenite::tungstenite::protocol::Role;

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

/// One served leg over an in-memory transport below the real write fence.
struct Leg {
    peer: DuplexStream,
    owner: Owner,
    task: JoinHandle<Result<(), Error>>,
}

fn leg(capacity: usize, lifetime: Duration) -> Leg {
    let (stream, peer) = duplex(capacity);
    let wall = wall_ms().unwrap();
    let fence = Fence::new(wall, wall + 60_000).unwrap();
    let expires = Instant::now() + lifetime;
    let owner = Owner(Arc::clone(&fence));
    let task = tokio::spawn(async move {
        let budget = Arc::new(WriteBudget::new(expires, expires, None));
        let guarded = FencedIo::new(stream, Arc::clone(&fence), Arc::clone(&budget));
        let config = WebSocketConfig::default().write_buffer_size(0);
        let mut ws =
            WebSocketStream::from_raw_socket(BoundedRead::new(guarded), Role::Client, Some(config))
                .await;
        ws.get_mut().message_mode();
        let binding = Binding::new(
            "synthetic_route_a",
            "synthetic_generation_a",
            "synthetic_node",
            "1_synthetic_lease_a",
        )
        .unwrap();
        serve(&mut ws, &fence, &binding, &budget, expires).await
    });
    Leg { peer, owner, task }
}

impl Leg {
    fn frame(id: u32, millis: u16) -> Vec<u8> {
        let text = format!(
            r#"{{"v":1,"type":"private-read","route":"synthetic_route_a","generation":"synthetic_generation_a","instance":"synthetic_node","lease":"1_synthetic_lease_a","id":{id},"op":"engine.capabilities","timeoutMs":{millis}}}"#
        );
        let mut frame = vec![0x81, 126];
        frame.extend_from_slice(&u16::try_from(text.len()).unwrap().to_be_bytes());
        frame.extend_from_slice(text.as_bytes());
        frame
    }

    async fn read(&mut self, id: u32, millis: u16) {
        self.peer.write_all(&Self::frame(id, millis)).await.unwrap();
    }

    /// The deadline runs from the first byte, so a pause inside the frame
    /// always outlasts a 1 ms read, however fast or slow this machine is.
    async fn expired_read(&mut self, id: u32) {
        let frame = Self::frame(id, 1);
        self.peer.write_all(&frame[..1]).await.unwrap();
        time::sleep(Duration::from_millis(20)).await;
        // The leg may already have ended, for example after a revocation.
        let _ = self.peer.write_all(&frame[1..]).await;
    }

    /// Read exactly one whole masked client frame and return its ticket.
    async fn ticket(&mut self) -> u64 {
        let mut head = [0; 8];
        self.peer.read_exact(&mut head).await.unwrap();
        self.rest(head).await
    }

    async fn rest(&mut self, head: [u8; 8]) -> u64 {
        assert_eq!(head[..2], [0x81, 0x80 | 126]);
        let mut body = vec![0; usize::from(u16::from_be_bytes([head[2], head[3]]))];
        self.peer.read_exact(&mut body).await.unwrap();
        for (index, byte) in body.iter_mut().enumerate() {
            *byte ^= head[4 + index % 4];
        }
        let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["type"], "private-result");
        reply["id"].as_u64().unwrap()
    }

    /// The leg ended as stated, and wrote nothing more before it did.
    async fn ended(mut self, error: Error) {
        assert_eq!(self.task.await.unwrap(), Err(error));
        let mut rest = Vec::new();
        self.peer.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
    }
}

const LIFETIME: Duration = Duration::from_secs(30);

#[tokio::test]
async fn an_expired_read_is_dropped_and_the_next_app_is_served() {
    let mut leg = leg(4096, LIFETIME);
    leg.expired_read(1).await;
    leg.read(2, 5000).await;
    assert_eq!(leg.ticket().await, 2);
    for id in 3..8 {
        leg.expired_read(id).await;
    }
    leg.read(8, 5000).await;
    assert_eq!(leg.ticket().await, 8);
    // An expired ticket was spent, not returned.
    leg.expired_read(9).await;
    leg.read(9, 5000).await;
    leg.ended(Error::Protocol).await;
}

#[tokio::test]
async fn revocation_and_grant_expiry_still_end_the_leg_of_a_late_read() {
    let mut revoked = leg(4096, LIFETIME);
    revoked.expired_read(1).await;
    revoked.owner.revoke();
    revoked.expired_read(2).await;
    revoked.ended(Error::Ended).await;

    let mut expired = leg(4096, Duration::from_millis(5));
    expired.expired_read(1).await;
    expired.ended(Error::Ended).await;
}

#[tokio::test]
async fn a_committed_frame_outlives_its_read_but_is_never_left_partial() {
    // Only 64 bytes fit, so the reply is stuck halfway when its read expires.
    let mut slow = leg(64, LIFETIME);
    slow.read(1, 1000).await;
    let mut head = [0; 8];
    slow.peer.read_exact(&mut head).await.unwrap();
    time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(slow.rest(head).await, 1);
    slow.read(2, 5000).await;
    assert_eq!(slow.ticket().await, 2);

    // A frame that cannot be completed ends the leg; no second frame starts.
    let mut stuck = leg(64, Duration::from_millis(1000));
    stuck.read(1, 5000).await;
    assert!(stuck.task.await.unwrap().is_err());
    let mut partial = Vec::new();
    stuck.peer.read_to_end(&mut partial).await.unwrap();
    assert_eq!(partial.len(), 64);
}
