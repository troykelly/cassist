use cassist_engine::url_source::{
    Error, HttpSource, HttpsTrust, Limits, OriginRule, PrivateHeaders, MAX_READ_BYTES,
};
use std::{
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_rustls::{
    rustls::{self, pki_types::PrivatePkcs8KeyDer},
    TlsAcceptor,
};

const LOOP: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
fn limits(body_bytes: u64) -> Limits {
    Limits {
        open: Duration::from_secs(2),
        read: Duration::from_millis(200),
        body_bytes,
    }
}
fn source(url: &str, origins: Vec<OriginRule>, size: u64) -> HttpSource {
    HttpSource::authorize(url, origins, None, PrivateHeaders::default(), limits(size)).unwrap()
}
async fn listener() -> (TcpListener, String) {
    let socket = TcpListener::bind((LOOP, 0)).await.unwrap();
    let origin = format!(
        "http://source.invalid:{}",
        socket.local_addr().unwrap().port()
    );
    (socket, origin)
}
async fn head<T: AsyncRead + Unpin>(socket: &mut T) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        assert!(bytes.len() < 8192);
        bytes.push(socket.read_u8().await.unwrap());
    }
    String::from_utf8(bytes).unwrap()
}
async fn answer(listener: &TcpListener, message: &[u8]) -> (TcpStream, String) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let request = head(&mut socket).await;
    socket.write_all(message).await.unwrap();
    (socket, request)
}
fn rule(origin: &str) -> OriginRule {
    OriginRule::new(origin, LOOP).unwrap()
}

#[test]
fn rejects_ambiguous_origin_and_unapproved_source() {
    for invalid in [
        "file:///synthetic",
        "http://@source.invalid/",
        "http://name@source.invalid/",
        "http://source.invalid/#x",
        "http:///source.invalid",
        "http://source.invalid\\x",
        "http://source.invalid:0",
        "http://source.invalid/x",
        "http://source.invalid/?q=1",
    ] {
        assert!(OriginRule::new(invalid, LOOP).is_err(), "{invalid}");
    }
    assert!(OriginRule::new("http://127.0.0.2", LOOP).is_err());
    assert!(OriginRule::new("http://source.invalid", "0.0.0.0".parse().unwrap()).is_err());
    assert!(OriginRule::new("http://source.invalid", "169.254.169.254".parse().unwrap()).is_err());
    assert!(PrivateHeaders::new(Some("synthetic\r\nHost: invalid"), None).is_err());
    let result = HttpSource::authorize(
        "http://source.invalid:81/",
        vec![rule("http://source.invalid")],
        None,
        PrivateHeaders::default(),
        limits(10),
    );
    assert!(matches!(result, Err(Error::Denied)));
    let result = HttpSource::authorize(
        "http://source.invalid",
        vec![rule("http://source.invalid")],
        None,
        PrivateHeaders::new(Some("synthetic"), None).unwrap(),
        limits(10),
    );
    assert!(matches!(result, Err(Error::InvalidPolicy)));
}

#[tokio::test]
async fn pinned_relative_redirect_and_short_chunked_reads() {
    let (listener, origin) = listener().await;
    let grant = source(
        &format!("{origin}/start?q=synthetic"),
        vec![rule(&origin)],
        7,
    );
    let server = tokio::spawn(async move {
        let (socket, request) = answer(
            &listener,
            b"HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 1024\r\n\r\n",
        )
        .await;
        assert!(request.starts_with("GET /start?q=synthetic HTTP/1.1\r\n"));
        assert!(request.contains("host: source.invalid:"));
        assert!(request.contains("accept-encoding: identity"));
        drop(socket);
        let (socket, request) = answer(&listener, b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n4\r\ndefg\r\n0\r\n\r\n").await;
        assert!(request.starts_with("GET /next HTTP/1.1\r\n"));
        drop(socket);
    });
    let mut read = grant.open().await.unwrap();
    assert!(matches!(grant.open().await, Err(Error::Busy)));
    let mut received = Vec::new();
    let mut dst = [0; 2];
    loop {
        let n = read.read(&mut dst).await.unwrap();
        if n == 0 {
            break;
        }
        received.extend_from_slice(&dst[..n]);
    }
    assert_eq!(received, b"abcdefg");
    assert_eq!(read.read(&mut dst).await, Ok(0));
    server.await.unwrap();
}

#[tokio::test]
async fn eof_releases_grant_permit_before_reader_is_dropped() {
    let (listener, origin) = listener().await;
    let grant = source(&origin, vec![rule(&origin)], 1);
    let server = tokio::spawn(async move {
        answer(&listener, b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\na").await;
        answer(&listener, b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nb").await;
    });

    let mut first = grant.open().await.unwrap();
    let mut dst = [0];
    assert_eq!(first.read(&mut dst).await, Ok(1));
    assert_eq!(dst, *b"a");
    assert_eq!(first.read(&mut dst).await, Ok(0));

    let mut second = grant.open().await.unwrap();
    assert_eq!(first.read(&mut dst).await, Ok(0));
    assert!(matches!(grant.open().await, Err(Error::Busy)));
    assert_eq!(second.read(&mut dst).await, Ok(1));
    assert_eq!(dst, *b"b");
    assert_eq!(second.read(&mut dst).await, Ok(0));
    server.await.unwrap();
}

#[tokio::test]
async fn denies_redirect_to_unapproved_port_before_connecting() {
    let (from, origin) = listener().await;
    let (to, other) = listener().await;
    let grant = source(&origin, vec![rule(&origin)], 32);
    let target = format!("HTTP/1.1 302 Found\r\nLocation: {other}/\r\nContent-Length: 0\r\n\r\n");
    let server = tokio::spawn(async move {
        answer(&from, target.as_bytes()).await;
    });
    assert!(matches!(grant.open().await, Err(Error::Denied)));
    assert!(timeout(Duration::from_millis(50), to.accept())
        .await
        .is_err());
    server.await.unwrap();
}

#[tokio::test]
async fn rejects_stream_limits_and_truncated_framing_without_publishing_error_bytes() {
    for (message, size, expected) in [
        (
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n0\r\n\r\n"[..],
            3,
            Error::BodyLimit,
        ),
        (
            &b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n"[..],
            4,
            Error::Transport,
        ),
    ] {
        let (listener, origin) = listener().await;
        let grant = source(&origin, vec![rule(&origin)], size);
        let server = tokio::spawn(async move {
            answer(&listener, message).await;
        });
        let mut read = grant.open().await.unwrap();
        let mut dst = [0x55; 8];
        assert_eq!(read.read(&mut dst).await, Err(expected));
        assert_eq!(dst, [0x55; 8]);
        assert_eq!(read.read(&mut dst).await, Err(Error::Closed));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn rejects_response_status_encoding_duplicate_location_and_oversize_headers() {
    let oversized = format!(
        "HTTP/1.1 200 OK\r\nX-Synthetic: {}\r\n\r\n",
        "x".repeat(65536)
    );
    for (message, expected) in [
        (
            "HTTP/1.1 206 Partial Content\r\nContent-Length: 0\r\n\r\n",
            Error::Response,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 0\r\n\r\n",
            Error::Response,
        ),
        (
            "HTTP/1.1 302 Found\r\nLocation: /a\r\nLocation: /b\r\n\r\n",
            Error::Response,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n",
            Error::BodyLimit,
        ),
        ("HTTP/1.1 200 OK\r\n\r\nok", Error::Response),
        (oversized.as_str(), Error::Transport),
    ] {
        let (listener, origin) = listener().await;
        let grant = source(&origin, vec![rule(&origin)], 64);
        let message = message.to_owned();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            head(&mut socket).await;
            let _ = socket.write_all(message.as_bytes()).await;
        });
        let actual = grant.open().await.err();
        assert_eq!(actual, Some(expected), "synthetic response case");
        server.await.unwrap();
    }
}

#[tokio::test]
async fn transfer_encoding_precedence_decodes_one_body_and_never_reuses_socket() {
    // Hyper normalizes Content-Length away when Transfer-Encoding is present
    // per RFC 9112. We consume exactly its one chunked body and close.
    let (listener, origin) = listener().await;
    let grant = source(&origin, vec![rule(&origin)], 2);
    let server = tokio::spawn(async move {
        for (chunk, advertised) in [("2\r\nok", 999), ("3\r\nbad", 0), ("2\r\nok", 0)] {
            let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {advertised}\r\nTransfer-Encoding: \tchunked \t\r\n\r\n{chunk}\r\n0\r\n\r\n");
            let (mut socket, _) = answer(&listener, response.as_bytes()).await;
            assert_eq!(
                timeout(Duration::from_secs(2), socket.read(&mut [0]))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
        }
    });
    for succeeds in [true, false, true] {
        let mut read = grant.open().await.unwrap();
        let mut dst = [0x55; 8];
        if succeeds {
            assert_eq!(read.read(&mut dst).await, Ok(2));
            assert_eq!(&dst[..2], b"ok");
            assert_eq!(read.read(&mut dst).await, Ok(0));
        } else {
            assert_eq!(read.read(&mut dst).await, Err(Error::BodyLimit));
            assert_eq!(dst, [0x55; 8]);
            assert_eq!(read.read(&mut dst).await, Err(Error::Closed));
        }
    }
    server.await.unwrap();
}

#[tokio::test]
async fn normalized_content_length_requires_one_decimal_value_and_checks_its_limit() {
    for (length_fields, expected) in [
        ("Content-Length: \t2 \t\r\n", None),
        ("Content-Length: \t3 \t\r\n", Some(Error::BodyLimit)),
        (
            "Content-Length: 2\r\nContent-Length: 2\r\n",
            Some(Error::Response),
        ),
        (
            "Content-Length: 2\r\nContent-Length: 3\r\n",
            Some(Error::Transport),
        ),
        ("Content-Length: 2, 2\r\n", Some(Error::Response)),
    ] {
        let (listener, origin) = listener().await;
        let grant = source(&origin, vec![rule(&origin)], 2);
        let response = format!("HTTP/1.1 200 OK\r\n{length_fields}\r\nok");
        let server = tokio::spawn(async move {
            answer(&listener, response.as_bytes()).await;
        });
        match (grant.open().await, expected) {
            (Err(actual), Some(expected)) => assert_eq!(actual, expected),
            (Ok(mut read), None) => {
                let mut dst = [0; 8];
                assert_eq!(read.read(&mut dst).await, Ok(2));
                assert_eq!(&dst[..2], b"ok");
                assert_eq!(read.read(&mut dst).await, Ok(0));
            }
            (result, expected) => panic!(
                "unexpected synthetic framing result: {:?}; expected {expected:?}",
                result.err()
            ),
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn timeouts_and_revocation_close_sockets_without_background_ingest() {
    for revoke in [false, true] {
        let (listener, origin) = listener().await;
        let grant = source(&origin, vec![rule(&origin)], 128);
        let server = tokio::spawn(async move {
            let (mut socket, _) =
                answer(&listener, b"HTTP/1.1 200 OK\r\nContent-Length: 128\r\n\r\n").await;
            let mut byte = [0];
            assert_eq!(
                timeout(Duration::from_secs(3), socket.read(&mut byte))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
            if !revoke {
                answer(&listener, b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx").await;
            }
        });
        let mut read = grant.open().await.unwrap();
        assert_eq!(read.read(&mut []).await, Err(Error::InvalidRead));
        assert_eq!(
            read.read(&mut [0; MAX_READ_BYTES + 1]).await,
            Err(Error::InvalidRead)
        );
        let mut dst = [0x55; 8];
        let (result, ()) = tokio::join!(read.read(&mut dst), async {
            if revoke {
                tokio::time::sleep(Duration::from_millis(10)).await;
                grant.revoke();
            }
        });
        assert_eq!(
            result,
            Err(if revoke {
                Error::Revoked
            } else {
                Error::Timeout
            })
        );
        assert_eq!(dst, [0x55; 8]);
        if revoke {
            assert!(matches!(grant.open().await, Err(Error::Revoked)));
        } else {
            let mut reopened = grant.open().await.unwrap();
            assert_eq!(read.read(&mut dst).await, Err(Error::Closed));
            assert_eq!(dst, [0x55; 8]);
            assert_eq!(reopened.read(&mut dst).await, Ok(1));
            assert_eq!(dst[0], b'x');
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn bounded_redirect_count() {
    let (listener, origin) = listener().await;
    let grant = source(&origin, vec![rule(&origin)], 128);
    let server = tokio::spawn(async move {
        for _ in 0..6 {
            answer(
                &listener,
                b"HTTP/1.1 302 Found\r\nLocation: /again\r\nContent-Length: 0\r\n\r\n",
            )
            .await;
        }
    });
    assert!(matches!(grant.open().await, Err(Error::RedirectLimit)));
    server.await.unwrap();
}

#[tokio::test]
async fn open_deadline_and_revocation_cover_stalled_response_headers() {
    for revoke in [false, true] {
        let (listener, origin) = listener().await;
        let grant = HttpSource::authorize(
            &origin,
            vec![rule(&origin)],
            None,
            PrivateHeaders::default(),
            Limits {
                open: Duration::from_millis(150),
                ..limits(10)
            },
        )
        .unwrap();
        let open = grant.open();
        tokio::pin!(open);
        let request_received = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            head(&mut socket).await;
            socket
        };
        let mut server = tokio::select! {
            socket = request_received => socket,
            result = &mut open => panic!("open finished before request: {:?}", result.err()),
        };
        // Write a partial response without polling open. Revocation can now
        // discard unread response bytes, even on an otherwise idle runtime.
        server.write_all(b"HTTP/1.1 200 OK\r\n").await.unwrap();
        if revoke {
            grant.revoke();
        }
        let result = timeout(Duration::from_secs(2), open).await.unwrap();
        assert!(
            matches!(result, Err(error) if error == if revoke { Error::Revoked } else { Error::Timeout })
        );
        // Peer-visible TCP teardown, not an orderly half-close contract. A
        // close with unread input may send RST. Still reject bytes, any other
        // failure, or a socket that remains open until the watchdog expires.
        match timeout(Duration::from_secs(2), server.read(&mut [0; 1]))
            .await
            .unwrap()
        {
            Ok(0) => (),
            Err(error) if error.kind() == ErrorKind::ConnectionReset => (),
            unexpected => panic!("expected peer TCP closure, got {unexpected:?}"),
        }
    }
}

fn tls() -> (TlsAcceptor, HttpsTrust) {
    let cert =
        rcgen::generate_simple_self_signed(vec!["source.invalid".into(), "other.invalid".into()])
            .unwrap();
    let trust = HttpsTrust::from_der(&[cert.cert.der().as_ref()]).unwrap();
    #[allow(deprecated)] // Match the production TLS provider in this fixture.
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
    (TlsAcceptor::from(Arc::new(config)), trust)
}
async fn tls_answer(listener: &TcpListener, acceptor: &TlsAcceptor, message: &[u8]) -> String {
    let (socket, _) = listener.accept().await.unwrap();
    let mut socket = acceptor.accept(socket).await.unwrap();
    let request = head(&mut socket).await;
    socket.write_all(message).await.unwrap();
    socket.shutdown().await.unwrap();
    request
}
#[tokio::test]
async fn tls_validates_name_and_private_fields_never_return_after_cross_origin() {
    let (first, _) = listener().await;
    let (second, _) = listener().await;
    let a = format!(
        "https://source.invalid:{}",
        first.local_addr().unwrap().port()
    );
    let b = format!(
        "https://other.invalid:{}",
        second.local_addr().unwrap().port()
    );
    let (acceptor, trust) = tls();
    let grant = HttpSource::authorize(
        &a,
        vec![rule(&a), rule(&b)],
        Some(trust.clone()),
        PrivateHeaders::new(Some("synthetic-test"), Some("synthetic=marker")).unwrap(),
        limits(32),
    )
    .unwrap();
    let redir = format!("HTTP/1.1 302 Found\r\nLocation: {b}/\r\nContent-Length: 0\r\n\r\n");
    let back = format!("HTTP/1.1 302 Found\r\nLocation: {a}/done\r\nContent-Length: 0\r\n\r\n");
    let server = tokio::spawn(async move {
        let head = tls_answer(
            &first,
            &acceptor,
            b"HTTP/1.1 302 Found\r\nLocation: /same\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
        assert!(head.contains("authorization: synthetic-test"));
        assert!(head.contains("cookie: synthetic=marker"));
        let head = tls_answer(&first, &acceptor, redir.as_bytes()).await;
        assert!(head.contains("authorization: synthetic-test"));
        let head = tls_answer(&second, &acceptor, back.as_bytes()).await;
        assert!(!head.contains("synthetic-test") && !head.contains("synthetic=marker"));
        let head = tls_answer(
            &first,
            &acceptor,
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nSet-Cookie: synthetic=ignored\r\n\r\nok",
        )
        .await;
        assert!(!head.contains("synthetic-test") && !head.contains("synthetic=marker"));
    });
    let mut transfer = grant.open().await.unwrap();
    let mut dst = [0; 8];
    assert_eq!(transfer.read(&mut dst).await, Ok(2));
    assert_eq!(&dst[..2], b"ok");
    assert_eq!(transfer.read(&mut dst).await, Ok(0));
    server.await.unwrap();
    let (listener, _) = listener().await;
    let wrong = format!(
        "https://wrong.invalid:{}",
        listener.local_addr().unwrap().port()
    );
    let (acceptor, _) = tls();
    let grant = HttpSource::authorize(
        &wrong,
        vec![rule(&wrong)],
        Some(trust),
        PrivateHeaders::default(),
        limits(16),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        assert!(acceptor.accept(socket).await.is_err());
    });
    assert!(matches!(grant.open().await, Err(Error::Transport)));
    server.await.unwrap();
}

#[tokio::test]
async fn tls_redirect_never_downgrades_even_to_an_approved_origin() {
    let (secure, _) = listener().await;
    let (plain, plain_origin) = listener().await;
    let origin = format!(
        "https://source.invalid:{}",
        secure.local_addr().unwrap().port()
    );
    let (acceptor, trust) = tls();
    let grant = HttpSource::authorize(
        &origin,
        vec![rule(&origin), rule(&plain_origin)],
        Some(trust),
        PrivateHeaders::default(),
        limits(16),
    )
    .unwrap();
    let response =
        format!("HTTP/1.1 303 See Other\r\nLocation: {plain_origin}/\r\nContent-Length: 0\r\n\r\n");
    let server = tokio::spawn(async move {
        tls_answer(&secure, &acceptor, response.as_bytes()).await;
    });
    assert!(matches!(grant.open().await, Err(Error::Denied)));
    assert!(timeout(Duration::from_millis(50), plain.accept())
        .await
        .is_err());
    server.await.unwrap();
}
