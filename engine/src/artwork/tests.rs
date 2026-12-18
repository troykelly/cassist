use super::*;
use crate::audiobookshelf::Id;
use std::net::{IpAddr, Ipv4Addr};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::{
    rustls::{self, pki_types::PrivatePkcs8KeyDer},
    TlsAcceptor,
};

fn png(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut encoder = png::Encoder::new(&mut output, width, height);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(pixels).unwrap();
    writer.finish().unwrap();
    output
}
fn principal(value: u8) -> ControllerId {
    ControllerId::parse(&URL_SAFE_NO_PAD.encode([value; 16])).unwrap()
}
fn allow(_: &Binding) -> Result<(), Error> {
    Ok(())
}

struct Server {
    listener: TcpListener,
    tls: TlsAcceptor,
    origin: String,
    trust: HttpsTrust,
}
impl Server {
    async fn new() -> Self {
        let cert = rcgen::generate_simple_self_signed(vec!["art.invalid".into()]).unwrap();
        let der = cert.cert.der();
        let trust = HttpsTrust::from_der(&[der]).unwrap();
        #[allow(deprecated)]
        let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![der.clone()],
            PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let origin = format!(
            "https://art.invalid:{}",
            listener.local_addr().unwrap().port()
        );
        Self {
            listener,
            tls: TlsAcceptor::from(Arc::new(cfg)),
            origin,
            trust,
        }
    }
    fn account(&self, permitted: bool) -> Arc<Account> {
        Arc::new(
            Account::audiobookshelf(
                &format!("{}/base/", self.origin),
                OriginRule::new(&self.origin, IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap(),
                self.trust.clone(),
                PrivateHeaders::new(Some("Bearer synthetic"), None).unwrap(),
                permitted,
            )
            .unwrap(),
        )
    }
    async fn request(&self) -> tokio_rustls::server::TlsStream<tokio::net::TcpStream> {
        let (tcp, _) = self.listener.accept().await.unwrap();
        let mut tls = self.tls.accept(tcp).await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            assert!(request.len() < 4096);
            request.push(tls.read_u8().await.unwrap());
        }
        let request = String::from_utf8(request).unwrap();
        assert!(request.starts_with("GET /base/api/items/book-1/cover HTTP/1.1\r\n"));
        assert!(request.contains("accept: image/png, image/jpeg\r\n"));
        assert!(request.contains("authorization: Bearer synthetic\r\n"));
        tls
    }
    async fn reply(&self, head: &str, body: &[u8]) {
        let mut tls = self.request().await;
        tls.write_all(head.as_bytes()).await.unwrap();
        tls.write_all(body).await.unwrap();
        let _ = tls.shutdown().await;
    }
}
fn good_head(len: usize) -> String {
    format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {len}\r\n\r\n")
}
fn grant(service: &Service, account: Arc<Account>, controller: ControllerId) -> ArtworkId {
    service
        .register(
            Binding::new(controller, account, Id::new("book-1").unwrap()),
            allow,
        )
        .unwrap()
}

#[tokio::test]
async fn trusted_route_handoff_checks_original_binding_and_live_authority() {
    let server = Server::new().await;
    let service = Service::new();
    let account = server.account(true);
    let one = principal(1);
    let id = grant(&service, account.clone(), one);
    assert_eq!(id.wire(), grant(&service, account.clone(), one).wire());
    assert_eq!(ArtworkId::parse(&id.wire()).unwrap().wire(), id.wire());
    assert_eq!(ArtworkId::parse("/arbitrary").err(), Some(Error::NotFound));
    assert_eq!(
        service
            .prepare(principal(2), id, |_| panic!("foreign callback"))
            .await
            .err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        service
            .register(
                Binding::new(one, server.account(false), Id::new("book-1").unwrap()),
                |_| panic!("rights disabled")
            )
            .err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        service
            .prepare(one, id, |_| Err(Error::Unauthenticated))
            .await
            .err(),
        Some(Error::Unauthenticated)
    );
    let body = png(200, 150, &vec![100; 200 * 150 * 4]);
    let head = good_head(body.len());
    let (prepared, _) = tokio::join!(
        service.prepare(one, id, |binding| {
            assert!(Arc::ptr_eq(binding.account(), &account));
            assert_eq!(binding.item().as_str(), "book-1");
            assert!(binding.controller() == one);
            Ok(())
        }),
        server.reply(&head, &body)
    );
    let prepared = prepared.unwrap();
    assert_eq!(
        service.prepare(one, id, allow).await.err(),
        Some(Error::Busy)
    );
    prepared
        .commit(one, |_, bytes| {
            let reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
            assert_eq!((reader.info().width, reader.info().height), (120, 90));
            assert!(bytes.len() <= MAX_OUTPUT);
            Ok(())
        })
        .unwrap();
    let (pending, _) = tokio::join!(service.prepare(one, id, allow), server.reply(&head, &body));
    assert_eq!(
        pending
            .unwrap()
            .commit(one, |_, _| Err::<(), _>(Error::NotFound)),
        Err(Error::NotFound)
    );
    let (pending, _) = tokio::join!(service.prepare(one, id, allow), server.reply(&head, &body));
    service.revoke(id).unwrap();
    assert_eq!(
        pending
            .unwrap()
            .commit::<()>(one, |_, _| panic!("revoked response")),
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn upstream_failures_concealed_without_redirect_or_body() {
    let server = Server::new().await;
    let service = Service::new();
    let one = principal(1);
    let id = grant(&service, server.account(true), one);
    let oversize = good_head(MAX_ENCODED + 1);
    for head in [
        "HTTP/1.1 302 Found\r\nLocation: https://elsewhere.invalid/\r\nContent-Length: 50\r\n\r\n", &oversize,
        "HTTP/1.1 200 OK\r\nContent-Type: image/webp\r\nContent-Length: 50\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Type: image/png\r\nContent-Length: 50\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Encoding: gzip\r\nContent-Length: 50\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n\r\n",
    ] {
        let (result, _) = tokio::join!(service.prepare(one, id, allow), server.reply(head, &[]));
        assert_eq!(result.err(), Some(Error::NotFound));
    }
}

#[tokio::test]
async fn jpeg_transport_never_passes_original_or_mismatched_type() {
    let server = Server::new().await;
    let service = Service::new();
    let one = principal(1);
    let id = grant(&service, server.account(true), one);
    let body = include_bytes!("fixtures/color.jpg");
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let (result, _) = tokio::join!(service.prepare(one, id, allow), server.reply(&head, body));
    result
        .unwrap()
        .commit(one, |_, bytes| {
            assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
            assert!(bytes.len() <= MAX_OUTPUT);
            Ok(())
        })
        .unwrap();
    let head = good_head(body.len());
    let (result, _) = tokio::join!(service.prepare(one, id, allow), server.reply(&head, body));
    assert_eq!(result.err(), Some(Error::NotFound));
}

#[tokio::test]
async fn cancellation_drops_network_and_recovers_slot() {
    let server = Server::new().await;
    let service = Service::new();
    let one = principal(1);
    let id = grant(&service, server.account(true), one);
    let mut pending = Box::pin(service.prepare(one, id, allow));
    let mut tls = tokio::select! {
        socket = server.request() => socket,
        _ = &mut pending => panic!("response finished before upstream replied"),
    };
    assert_eq!(
        service.prepare(one, id, allow).await.err(),
        Some(Error::Busy)
    );
    drop(pending);
    let got = tokio::time::timeout(Duration::from_millis(250), tls.read_u8())
        .await
        .unwrap();
    assert!(got.is_err());
    let body = png(1, 1, &[42; 4]);
    let head = good_head(body.len());
    let (fresh, _) = tokio::join!(service.prepare(one, id, allow), server.reply(&head, &body));
    assert!(fresh.is_ok());
}

#[tokio::test]
async fn revocation_during_network_conceals_upstream_outcome() {
    let server = Server::new().await;
    let service = Service::new();
    let one = principal(1);
    let id = grant(&service, server.account(true), one);
    let (result, _) = tokio::join!(service.prepare(one, id, allow), async {
        let mut tls = server.request().await;
        service.revoke(id).unwrap();
        tls.write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        let _ = tls.shutdown().await;
    });
    assert_eq!(result.err(), Some(Error::NotFound));
}

#[test]
fn rejects_crc_animation_trailing_bytes_and_pixel_expansion() {
    let body = png(40, 40, &vec![42; 6400]);
    assert!(normalize(&body).is_ok());
    let mut bad = body.clone();
    bad[0] ^= 1;
    assert_eq!(normalize(&bad), Err(Error::NotFound));
    let mut bad = body.clone();
    bad[29] ^= 1; // Header CRC only; static preflight does not validate it.
    assert_eq!(normalize(&bad), Err(Error::NotFound));
    let mut bad = body.clone();
    bad[37..41].copy_from_slice(b"acTL");
    assert_eq!(normalize(&bad), Err(Error::NotFound));
    let mut bad = body.clone();
    bad.push(0);
    assert_eq!(normalize(&bad), Err(Error::NotFound));
    let mut bad = body.clone();
    bad[16..20].copy_from_slice(&1025u32.to_be_bytes());
    assert_eq!(static_png(&bad), Err(Error::NotFound));
    let mut bad = body.clone();
    bad[16..24].copy_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1]);
    assert_eq!(static_png(&bad), Err(Error::NotFound)); // More pixels than advertised.
    assert_eq!(normalize(&body[..body.len() - 1]), Err(Error::NotFound));
    assert_eq!(normalize(&vec![0; MAX_ENCODED + 1]), Err(Error::NotFound));
    assert!(BoundedOutput(vec![0; MAX_OUTPUT]).write_all(&[0]).is_err());
}

#[test]
#[ignore = "manual release timing probe; not an audio deadline test"]
fn maximum_resolution_cost_probe() {
    let fixture = png(MAX_AXIS, MAX_AXIS, &vec![42; MAX_DECODED]);
    let mut samples = Vec::new();
    let mut output = 0;
    for _ in 0..30 {
        let start = std::time::Instant::now();
        output = normalize(std::hint::black_box(&fixture)).unwrap().len();
        samples.push(start.elapsed());
    }
    samples.sort_unstable();
    eprintln!(
        "input={} output={output} median={:?} observed_max={:?}",
        fixture.len(),
        samples[15],
        samples[29]
    );
}
