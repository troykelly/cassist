//! Synthetic one-source ingest cost probe (not an HTTP implementation).
use cassist_engine::url_source::{HttpSource, Limits, OriginRule, PrivateHeaders, MAX_READ_BYTES};
use std::{
    net::Ipv4Addr,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const TRIALS: usize = 64;
const LENGTH: usize = 2 * 1024 * 1024;
const HEAD: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2097152\r\n\r\n";
const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: source.invalid\r\nConnection: close\r\n\r\n";

async fn measure(policy: bool) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("http://source.invalid:{}", address.port());
    let grant = HttpSource::authorize(
        &url,
        vec![OriginRule::new(&url, address.ip()).unwrap()],
        None,
        PrivateHeaders::default(),
        Limits {
            open: Duration::from_secs(3),
            read: Duration::from_secs(3),
            body_bytes: LENGTH as u64,
        },
    )
    .unwrap();
    let server = tokio::spawn(async move {
        let mut request_bytes = 0;
        let payload = [0x21; MAX_READ_BYTES];
        for _ in 0..TRIALS {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 256];
            let mut len = 0;
            while !request[..len].ends_with(b"\r\n\r\n") {
                let n = socket.read(&mut request[len..]).await.unwrap();
                assert_ne!(n, 0);
                len += n;
            }
            request_bytes += len;
            socket.write_all(HEAD).await.unwrap();
            for _ in 0..(LENGTH / MAX_READ_BYTES) {
                socket.write_all(&payload).await.unwrap();
            }
        }
        request_bytes
    });
    let start = Instant::now();
    let mut dst = [0; MAX_READ_BYTES];
    for _ in 0..TRIALS {
        let mut received = 0;
        if policy {
            let mut stream = grant.open().await.unwrap();
            loop {
                let n = stream.read(&mut dst).await.unwrap();
                if n == 0 {
                    break;
                }
                received += n;
                assert_eq!(std::hint::black_box(&dst[..n])[0], 0x21);
            }
        } else {
            let mut socket = TcpStream::connect(address).await.unwrap();
            socket.write_all(REQUEST).await.unwrap();
            let mut head = [0; HEAD.len()];
            socket.read_exact(&mut head).await.unwrap();
            assert_eq!(head, HEAD);
            loop {
                let n = socket.read(&mut dst).await.unwrap();
                if n == 0 {
                    break;
                }
                received += n;
                assert_eq!(std::hint::black_box(&dst[..n])[0], 0x21);
            }
        }
        assert_eq!(received, LENGTH);
    }
    println!("policy={policy}, transfers={TRIALS}, payload_bytes={}, wall_ms={:.3}, request_bytes={}, response_head_bytes={}", TRIALS * LENGTH, start.elapsed().as_secs_f64() * 1000.0, server.await.unwrap(), TRIALS * HEAD.len());
}

#[tokio::test]
#[ignore = "constrained ARM64 cost probe; no timing assertions"]
async fn direct_fixture_baseline() {
    measure(false).await;
}

#[tokio::test]
#[ignore = "constrained ARM64 cost probe; no timing assertions"]
async fn bounded_http_ingest() {
    measure(true).await;
}
