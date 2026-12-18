// SPDX-License-Identifier: Apache-2.0
//! Synthetic pipe-controlled real LocalService for the JVM watch interoperability check.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cassist_engine::{
    lan::{AccessList, ControllerId, Permission},
    lan_service::{LocalService, SessionCatalog},
};
use rustls::{pki_types::ServerName, ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::{self, BufRead, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::Arc,
    time::Duration,
};

struct Fixture {
    service: LocalService,
    address: SocketAddr,
    pin: String,
    tls: Arc<ClientConfig>,
}

impl Fixture {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let leaf = cert.der().clone();
        let (_, parsed) = x509_parser::parse_x509_certificate(&leaf).unwrap();
        let pin = URL_SAFE_NO_PAD.encode(Sha256::digest(parsed.public_key().raw));
        let service = LocalService::start_with_catalogs(
            listener,
            &format!("https://{address}"),
            leaf.clone(),
            signing_key.serialize_der().try_into().unwrap(),
            Some(SessionCatalog::new(&["syntheticTarget"], &["syntheticSource"]).unwrap()),
            None,
        )
        .unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(leaf).unwrap();
        #[allow(
            deprecated,
            reason = "match the engine LAN service's classical provider"
        )]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut tls = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        Self {
            service,
            address,
            pin,
            tls: Arc::new(tls),
        }
    }

    // Separate trusted fixture owner; the Java reader never receives this credential.
    fn request(
        &self,
        method: &str,
        path: &str,
        token: Option<&Value>,
        headers: &str,
        body: &str,
        expected: u16,
    ) -> (String, Value) {
        let tcp = TcpStream::connect_timeout(&self.address, Duration::from_secs(2)).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        tcp.set_write_timeout(Some(Duration::from_secs(8))).unwrap();
        let client =
            ClientConnection::new(self.tls.clone(), ServerName::try_from("127.0.0.1").unwrap())
                .unwrap();
        let mut stream = StreamOwned::new(client, tcp);
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\n",
            self.address
        )
        .unwrap();
        if let Some(token) = token {
            write!(
                stream,
                "Authorization: Bearer {}\r\n",
                token.as_str().unwrap()
            )
            .unwrap();
        }
        if !body.is_empty() {
            write!(
                stream,
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            )
            .unwrap();
        }
        write!(stream, "{headers}\r\n{body}").unwrap();
        stream.flush().unwrap();
        let mut response = Vec::new();
        stream.take(128 * 1024).read_to_end(&mut response).unwrap();
        let response = std::str::from_utf8(&response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        let status = head
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        assert_eq!(status, expected, "synthetic owner request failed");
        (head.into(), serde_json::from_str(body).unwrap())
    }

    fn pair(&self, permission: Permission) -> Value {
        let acl = AccessList::new(&["syntheticTarget"], &["syntheticSource"], &[], &[]).unwrap();
        let handoff = self.service.issue_grant(permission, acl).unwrap();
        let envelope: Value = serde_json::from_slice(&handoff.envelope).unwrap();
        self.request("POST", "/v1/pairing", None, "", &json!({"grant":envelope["grant"],"retryNonce":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}).to_string(), 201).1
    }

    fn create(&self, owner: &Value, instance: &str, n: u64) -> String {
        let (head, _) = self.request("POST", "/v1/sessions", Some(&owner["accessToken"]), &format!("Idempotency-Key: 00000000-0000-4000-8000-{n:012x}\r\nEngine-Instance: {instance}\r\n"), r#"{"targetSetId":"syntheticTarget"}"#, 201);
        let path = head
            .lines()
            .find_map(|line| line.strip_prefix("Location: "))
            .unwrap();
        path.rsplit('/').next().unwrap().into()
    }
}

fn frame(marker: &str, payload: Option<Value>) {
    let mut output = io::stdout().lock();
    if let Some(payload) = payload {
        writeln!(output, "{marker} {payload}").unwrap();
    } else {
        writeln!(output, "{marker}").unwrap();
    }
    output.flush().unwrap();
}

#[test]
#[ignore = "synthetic fixture driven by the production JVM watch client"]
fn java_watch_fixture() {
    assert_eq!(
        std::env::var("CASSIST_SYNTHETIC_WATCH_TEST").as_deref(),
        Ok("1")
    );
    let fixture = Fixture::new();
    let owner = fixture.pair(Permission::Control);
    let reader = fixture.pair(Permission::Read);
    let reader_id = ControllerId::parse(reader["controllerId"].as_str().unwrap()).unwrap();
    let (_, capabilities) = fixture.request(
        "GET",
        "/v1/capabilities",
        Some(&owner["accessToken"]),
        "",
        "",
        200,
    );
    let instance = capabilities["engineInstance"].as_str().unwrap();
    let first = fixture.create(&owner, instance, 1);
    fixture
        .service
        .set_session_read_share(&first, reader_id, true)
        .unwrap();
    // All authentication data is synthetic and goes through the inherited anonymous pipe only.
    frame(
        "WATCH_FIXTURE",
        Some(
            json!({"origin":format!("https://{}",fixture.address),"pin":fixture.pin,"token":reader["accessToken"],"first":first,"instance":instance}),
        ),
    );
    let mut hidden = None;
    for command in io::stdin().lock().lines() {
        match command.unwrap().as_str() {
            "hidden-add" => {
                assert!(hidden.is_none());
                hidden = Some(fixture.create(&owner, instance, 2));
            }
            "visible-add" => {
                fixture
                    .service
                    .set_session_read_share(hidden.as_ref().unwrap(), reader_id, true)
                    .unwrap();
            }
            "enqueue" => {
                // The owner must obtain the current CAS revision after changing the share.
                let path = format!("/v1/sessions/{first}");
                let (_, status) = fixture.request(
                    "GET",
                    &format!("{path}/now-playing"),
                    Some(&owner["accessToken"]),
                    "",
                    "",
                    200,
                );
                let current = status["controlRevision"].as_str().unwrap();
                fixture.request("POST", &path, Some(&owner["accessToken"]), &format!("Idempotency-Key: 00000000-0000-4000-8000-000000000003\r\nIf-Match: {current}\r\n"), r#"{"kind":"enqueue","sourceId":"syntheticSource","beforeEntryId":null}"#, 200);
            }
            "revoke" => {
                fixture.service.revoke_controller(reader_id).unwrap();
            }
            "stop" => {
                fixture.service.shutdown().unwrap();
                frame("WATCH_OK", None);
                return;
            }
            _ => panic!("unexpected synthetic owner command"),
        }
        frame("WATCH_OK", None);
    }
    panic!("synthetic driver exited without stopping fixture");
}
