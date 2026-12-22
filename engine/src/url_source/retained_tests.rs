use super::*;
use std::net::Ipv4Addr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::{rustls::pki_types::PrivatePkcs8KeyDer, TlsAcceptor};

enum Reply {
    Bytes(Vec<u8>),
    Stall(watch::Sender<bool>),
}

struct Fixture {
    listener: TcpListener,
    tls: TlsAcceptor,
    trust: HttpsTrust,
}

impl Fixture {
    async fn new() -> Self {
        let cert = rcgen::generate_simple_self_signed(vec!["retained.invalid".into()]).unwrap();
        let trust = HttpsTrust::from_der(&[cert.cert.der().as_ref()]).unwrap();
        #[allow(deprecated)]
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
        Self {
            listener: TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap(),
            tls: TlsAcceptor::from(Arc::new(config)),
            trust,
        }
    }

    fn url(&self, host: &str) -> String {
        let port = self.listener.local_addr().unwrap().port();
        format!("https://{host}:{port}/fixture.wav")
    }

    fn source(&self) -> FixedHttpsWave {
        self.policy(&self.url("retained.invalid")).unwrap()
    }

    fn policy(&self, url: &str) -> Result<FixedHttpsWave, RetainError> {
        self.policy_reading_for(url, Duration::from_secs(2))
    }

    fn policy_reading_for(&self, url: &str, read: Duration) -> Result<FixedHttpsWave, RetainError> {
        FixedHttpsWave::new(
            url,
            Ipv4Addr::LOCALHOST.into(),
            self.trust.clone(),
            Limits {
                open: Duration::from_secs(2),
                read,
                body_bytes: 4096,
            },
        )
    }

    async fn serve(&self, reply: Reply) {
        tokio::time::timeout(Duration::from_secs(5), self.serve_once(reply))
            .await
            .expect("synthetic HTTPS fixture timed out");
    }

    async fn serve_once(&self, reply: Reply) {
        let (socket, _) = self.listener.accept().await.unwrap();
        let mut socket = self.tls.accept(socket).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            assert!(head.len() < 1024);
            head.push(socket.read_u8().await.unwrap());
        }
        let head = std::str::from_utf8(&head).unwrap().to_ascii_lowercase();
        assert!(head.starts_with("get /fixture.wav http/1.1\r\n"));
        for absent in ["\r\nauthorization:", "\r\ncookie:", "\r\nrange:"] {
            assert!(!head.contains(absent));
        }
        match reply {
            Reply::Bytes(response) => {
                socket.write_all(&response).await.unwrap();
                let _ = socket.shutdown().await;
            }
            Reply::Stall(sent) => {
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 428\r\n\r\nRIFF")
                    .await
                    .unwrap();
                sent.send_replace(true);
                let _ = socket.read_u8().await;
            }
        }
    }
}

fn response(header: &str, bytes: &[u8]) -> Reply {
    let mut wire = header.as_bytes().to_vec();
    wire.extend_from_slice(bytes);
    Reply::Bytes(wire)
}

fn wave_body(channels: u16, frames: u32) -> Vec<u8> {
    let align = 2 * channels;
    let data = frames * u32::from(align);
    let mut body = b"RIFF".to_vec();
    body.extend((36 + data).to_le_bytes());
    body.extend(b"WAVEfmt \x10\0\0\0\x01\0");
    body.extend(channels.to_le_bytes());
    body.extend(48_000_u32.to_le_bytes());
    body.extend((48_000 * u32::from(align)).to_le_bytes());
    body.extend(align.to_le_bytes());
    body.extend(b"\x10\0data");
    body.extend(data.to_le_bytes());
    body.resize(body.len() + data as usize, 0);
    body
}

/// A complete response, valid except for what the caller varies.
fn wave_response(extra: &str, body: &[u8]) -> Reply {
    let header = format!(
        "HTTP/1.1 200 OK\r\n{extra}Content-Length: {}\r\n\r\n",
        body.len()
    );
    response(&header, body)
}

fn valid_wave_response() -> Reply {
    wave_response("", &wave_body(2, 96))
}

fn deadline() -> std::time::Instant {
    std::time::Instant::now() + Duration::from_secs(10)
}

#[tokio::test]
async fn fixed_https_retention_fails_closed_and_reclaims_the_single_slot() {
    let _serial = URL_WAVE_TEST_LOCK.lock().await;
    let fixture = Fixture::new().await;
    for url in [
        "http://retained.invalid/fixture.wav",
        "https://retained.invalid/fixture.wav?x=y",
        "https://synthetic@retained.invalid/fixture.wav",
        "https://192.0.2.1/fixture.wav",
    ] {
        assert!(fixture.policy(url).is_err());
    }
    assert_eq!(
        fixture
            .source()
            .retain(std::time::Instant::now(), std::future::pending())
            .await
            .err(),
        Some(RetainError::Transport(Error::Timeout))
    );
    for (reply, expected) in [
        (
            response(
                "HTTP/1.1 302 Found\r\nLocation: /other.wav\r\nContent-Length: 0\r\n\r\n",
                b"",
            ),
            RetainError::Transport(Error::Response),
        ),
        (
            response("HTTP/1.1 200 OK\r\nContent-Length: 4097\r\n\r\n", b""),
            RetainError::Transport(Error::BodyLimit),
        ),
        (
            response(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
                b"0\r\n\r\n",
            ),
            RetainError::Transport(Error::Response),
        ),
        (
            response("HTTP/1.1 200 OK\r\nContent-Length: 44\r\n\r\n", &[0; 44]),
            RetainError::InvalidWave,
        ),
    ] {
        let ((), result) = tokio::join!(
            fixture.serve(reply),
            fixture.source().retain(deadline(), std::future::pending())
        );
        assert_eq!(result.err(), Some(expected));
    }
    let ((), short) = tokio::join!(
        fixture.serve(response(
            "HTTP/1.1 200 OK\r\nContent-Length: 428\r\n\r\n",
            b"RIFF"
        )),
        fixture.source().retain(deadline(), std::future::pending())
    );
    assert!(short.is_err());
    let (sent, mut observed) = watch::channel(false);
    let ((), cancelled) = tokio::join!(
        fixture.serve(Reply::Stall(sent)),
        fixture.source().retain(deadline(), async {
            let _ = observed.wait_for(|sent| *sent).await;
        })
    );
    assert_eq!(
        cancelled.err(),
        Some(RetainError::Transport(Error::Revoked))
    );
    let ((), held) = tokio::join!(
        fixture.serve(valid_wave_response()),
        fixture.source().retain(deadline(), std::future::pending())
    );
    let held = held.unwrap();
    assert_eq!(
        fixture
            .source()
            .retain(deadline(), std::future::pending())
            .await
            .err(),
        Some(RetainError::Transport(Error::Busy))
    );
    drop(held);
    let ((), again) = tokio::join!(
        fixture.serve(valid_wave_response()),
        fixture.source().retain(deadline(), std::future::pending())
    );
    assert!(again.is_ok());
}

#[tokio::test]
async fn fixed_https_retention_refuses_each_unapproved_response_and_frees_the_slot() {
    let _serial = URL_WAVE_TEST_LOCK.lock().await;
    let fixture = Fixture::new().await;
    let valid = wave_body(2, 96);
    let refused = RetainError::Transport(Error::Response);
    for (reply, expected) in [
        (wave_response("Content-Encoding: gzip\r\n", &valid), refused),
        (wave_response("Content-Length: 428\r\n", &valid), refused),
        (
            wave_response("Content-Range: bytes 0-427/428\r\n", &valid),
            refused,
        ),
        (
            wave_response("", &wave_body(1, 192)),
            RetainError::InvalidWave,
        ),
        (
            wave_response("", &wave_body(2, 95)),
            RetainError::InvalidWave,
        ),
    ] {
        let ((), result) = tokio::join!(
            fixture.serve(reply),
            fixture.source().retain(deadline(), std::future::pending())
        );
        assert_eq!(result.err(), Some(expected));
        assert_eq!(URL_WAVE_SLOT.available_permits(), 1);
    }

    // The pinned address answers, but its certificate names another host.
    let mismatched = fixture.policy(&fixture.url("other.invalid")).unwrap();
    let handshake = tokio::time::timeout(Duration::from_secs(5), async {
        let (socket, _) = fixture.listener.accept().await.unwrap();
        assert!(fixture.tls.accept(socket).await.is_err());
    });
    let (handshake, result) = tokio::join!(
        handshake,
        mismatched.retain(deadline(), std::future::pending())
    );
    handshake.unwrap();
    assert_eq!(result.err(), Some(RetainError::Transport(Error::Transport)));
    assert_eq!(URL_WAVE_SLOT.available_permits(), 1);

    // The per-read limit exceeds the fixture's own bound, so only the overall
    // deadline can end this transfer after its headers and partial body.
    let patient = fixture
        .policy_reading_for(&fixture.url("retained.invalid"), Duration::from_secs(30))
        .unwrap();
    let (sent, observed) = watch::channel(false);
    let ((), expired) = tokio::join!(
        fixture.serve(Reply::Stall(sent)),
        patient.retain(
            std::time::Instant::now() + Duration::from_secs(2),
            std::future::pending()
        )
    );
    assert!(*observed.borrow());
    assert_eq!(expired.err(), Some(RetainError::Transport(Error::Timeout)));
    assert_eq!(URL_WAVE_SLOT.available_permits(), 1);
}
