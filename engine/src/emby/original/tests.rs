use super::*;
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::{rustls, TlsAcceptor};

fn original() -> Value {
    json!({"Id":"song", "ServerId":"server", "ParentId":"root-id", "Type":"Audio", "MediaType":"Audio", "LocationType":"FileSystem", "IsFolder":false, "Etag":"revision-1", "RunTimeTicks":10000000,
        "MediaSources":[{"Id":"variant", "Container":"wav", "Protocol":"File", "Type":"Default", "Size":192044, "RunTimeTicks":10000000, "IsRemote":false, "SupportsDirectStream":true,"RequiresOpening":false,"RequiresClosing":false,"IsInfiniteStream":false,"DefaultAudioStreamIndex":0,"DefaultSubtitleStreamIndex":-1,"Path":"/synthetic/not-a-grant.wav","DirectStreamUrl":"https://synthetic.invalid/ignored", "MediaStreams":[{"Type":"Audio","Index":0,"Codec":"pcm_s16le","Channels":2,"SampleRate":48000,"IsDefault":true}]}]})
}

struct Server {
    listener: TcpListener,
    tls: TlsAcceptor,
    origin: String,
    trust: HttpsTrust,
}
impl Server {
    async fn new() -> Self {
        let cert = rcgen::generate_simple_self_signed(vec!["original.invalid".into()]).unwrap();
        let der = cert.cert.der();
        let trust = HttpsTrust::from_der(&[der.as_ref()]).unwrap();
        #[allow(deprecated)]
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![der.clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let origin = format!(
            "https://original.invalid:{}",
            listener.local_addr().unwrap().port()
        );
        Self {
            listener,
            tls: TlsAcceptor::from(Arc::new(config)),
            origin,
            trust,
        }
    }
    fn client(&self) -> Client {
        Client::authorize(
            &format!("{}/emby/", self.origin),
            OriginRule::new(&self.origin, IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap(),
            self.trust.clone(),
            Id::new("server").unwrap(),
            Id::new("user").unwrap(),
            "synthetic-token",
            Duration::from_secs(2),
        )
        .unwrap()
    }
    async fn reply(&self, route: &str, fields: &[(&str, &str)], body: Value) {
        tokio::time::timeout(Duration::from_secs(3), async {
            let (socket, _) = self.listener.accept().await.unwrap();
            let mut socket = self.tls.accept(socket).await.unwrap();
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                assert!(header.len() < 8192);
                header.push(socket.read_u8().await.unwrap());
            }
            let header = std::str::from_utf8(&header).unwrap();
            let path = header
                .lines()
                .next()
                .unwrap()
                .strip_prefix("GET ")
                .unwrap()
                .strip_suffix(" HTTP/1.1")
                .unwrap();
            let url = Url::parse(&format!("{}{path}", self.origin)).unwrap();
            assert_eq!(url.path(), route);
            for (name, value) in fields {
                assert!(url.query_pairs().any(|(k, v)| k == *name && v == *value));
            }
            assert_eq!(url.query_pairs().count(), fields.len());
            assert_eq!(
                header.contains("x-emby-token: synthetic-token\r\n"),
                route != "/emby/System/Info/Public"
            );
            let body = serde_json::to_vec(&body).unwrap();
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            socket.write_all(&body).await.unwrap();
            socket.shutdown().await.unwrap();
        })
        .await
        .unwrap();
    }
    async fn identity(&self) {
        self.reply("/emby/System/Info/Public", &[], json!({"Id":"server"}))
            .await;
    }
    async fn assert_idle(&self) {
        assert!(
            tokio::time::timeout(Duration::from_millis(20), self.listener.accept())
                .await
                .is_err()
        );
    }
    async fn views(&self, allowed: bool) {
        let items = if allowed {
            json!([{"Id":"root-id","Type":"CollectionFolder","Name":"Music"}])
        } else {
            json!([])
        };
        self.reply(
            "/emby/Users/user/Views",
            &[("IncludeExternalContent", "false")],
            json!({"Items":items,"TotalRecordCount":items.as_array().unwrap().len()}),
        )
        .await;
    }
    async fn observation(&self, body: Value) {
        self.identity().await;
        self.views(true).await;
        self.reply(
            "/emby/Users/user/Items/song",
            &[("EnableImages", "false"), ("EnableUserData", "false")],
            body,
        )
        .await;
    }
}

#[tokio::test]
async fn original_audio_metadata_three_reads_and_fresh_revalidation() {
    let server = Server::new().await;
    let client = server.client();
    let root = Library {
        reference: ItemRef {
            scope: client.scope.clone(),
            id: Id::new("root-id").unwrap(),
            kind: ItemKind::CollectionFolder,
            container: true,
            search_root: Some(Arc::new(Id::new("root-id").unwrap())),
            verified_series: None,
        },
        name: None,
        collection_type: None,
    };
    let item = Item {
        reference: ItemRef {
            scope: client.scope.clone(),
            id: Id::new("song").unwrap(),
            kind: ItemKind::Audio,
            container: false,
            search_root: None,
            verified_series: None,
        },
        name: None,
        media_type: Some(MediaType::Audio),
        parent_id: Some(Id::new("root-id").unwrap()),
        series_id: None,
        season_id: None,
        album_id: None,
        runtime_ticks: None,
        supports_resume: None,
        resume: None,
    };
    let (observed, ()) = tokio::join!(
        client.inspect_original_audio(&root, &item),
        server.observation(original())
    );
    let observed = observed.unwrap();
    assert_eq!(observed.fields.bytes, 192044);
    server.assert_idle().await;
    let (again, ()) = tokio::join!(
        client.revalidate_original_audio(&observed),
        server.observation(original())
    );
    assert!(again.is_ok());
    let mut drift = original();
    drift["Etag"] = json!("revision-2");
    let (again, ()) = tokio::join!(
        client.revalidate_original_audio(&observed),
        server.observation(drift)
    );
    assert_eq!(again, Err(Error::CatalogChanged));
    let mut different_variant = original();
    different_variant["MediaSources"][0]["Id"] = json!("variant-2");
    let (again, ()) = tokio::join!(
        client.revalidate_original_audio(&observed),
        server.observation(different_variant)
    );
    assert_eq!(again, Err(Error::CatalogChanged));
    let mut move_item = original();
    move_item["ParentId"] = json!("foreign-root");
    let (again, ()) = tokio::join!(
        client.revalidate_original_audio(&observed),
        server.observation(move_item)
    );
    assert_eq!(again, Err(Error::Scope));
    let (again, ()) = tokio::join!(client.revalidate_original_audio(&observed), async {
        server.identity().await;
        server.views(false).await;
    });
    assert_eq!(again, Err(Error::Scope));
    let other = server.client();
    assert_eq!(
        other.revalidate_original_audio(&observed).await,
        Err(Error::Scope)
    );
    server.assert_idle().await;
    // The global admission rejects contention before provider I/O.
    let guard = ACTIVE.try_acquire().unwrap();
    assert_eq!(
        client.revalidate_original_audio(&observed).await,
        Err(Error::Busy)
    );
    drop(guard);
    server.assert_idle().await;
    let (again, ()) = tokio::join!(
        client.revalidate_original_audio(&observed),
        server.observation(original())
    );
    assert!(again.is_ok());
    let (again, ()) = tokio::join!(
        client.revalidate_original_audio(&observed),
        server.reply(
            "/emby/System/Info/Public",
            &[],
            json!({"Id":"untrusted-server"})
        )
    );
    assert_eq!(again, Err(Error::IdentityChanged));
    assert_eq!(
        client.revalidate_original_audio(&observed).await,
        Err(Error::Unauthorized)
    );
    server.assert_idle().await;
}

#[tokio::test]
async fn original_audio_metadata_rejects_non_original_shapes() {
    let server = Server::new().await;
    let client = server.client();
    let root = ItemRef {
        scope: client.scope.clone(),
        id: Id::new("root-id").unwrap(),
        kind: ItemKind::CollectionFolder,
        container: true,
        search_root: Some(Arc::new(Id::new("root-id").unwrap())),
        verified_series: None,
    };
    let target = DirectAudio {
        root,
        item: ItemRef {
            scope: client.scope.clone(),
            id: Id::new("song").unwrap(),
            kind: ItemKind::Audio,
            container: false,
            search_root: None,
            verified_series: None,
        },
    };
    let check = |body: Value| -> Result<OriginalFields, Error> {
        serde_json::from_value::<OriginalDetail>(body)
            .map_err(|_| Error::Malformed)?
            .validate(&client, &target)
    };
    assert!(check(original()).is_ok());
    for (field, value) in [
        ("Protocol", json!("Http")),
        ("Type", json!("Alternate")),
        ("Container", json!("mp3")),
        ("IsRemote", json!(true)),
        ("HasMixedProtocols", json!(true)),
        ("SupportsDirectStream", json!(false)),
        ("RequiresOpening", json!(true)),
        ("RequiresClosing", json!(true)),
        ("OpenToken", json!("synthetic-ignored-token")),
        ("LiveStreamId", json!("synthetic-live-id")),
        ("IsInfiniteStream", json!(true)),
        ("DefaultAudioStreamIndex", json!(2)),
        ("DefaultSubtitleStreamIndex", json!(1)),
        ("Size", json!(4 * 1024 * 1024 + 1)),
        ("RunTimeTicks", json!(200000001i64)),
    ] {
        let mut body = original();
        body["MediaSources"][0][field] = value;
        assert!(check(body).is_err(), "{field}");
    }
    for (field, value) in [
        ("Type", json!("Subtitle")),
        ("Codec", json!("mp3")),
        ("Channels", json!(3)),
        ("SampleRate", json!(44100)),
        ("IsDefault", json!(false)),
        ("IsExternal", json!(true)),
        ("IsExternalUrl", json!(true)),
    ] {
        let mut body = original();
        body["MediaSources"][0]["MediaStreams"][0][field] = value;
        assert!(check(body).is_err(), "{field}");
    }
    for field in [
        "Etag",
        "ServerId",
        "MediaType",
        "LocationType",
        "RunTimeTicks",
        "IsFolder",
    ] {
        let mut body = original();
        body.as_object_mut().unwrap().remove(field);
        assert!(check(body).is_err(), "{field}");
    }
    let mut body = original();
    let duplicate = body["MediaSources"][0].clone();
    body["MediaSources"].as_array_mut().unwrap().push(duplicate);
    assert!(check(body).is_err());
    let mut body = original();
    let duplicate = body["MediaSources"][0]["MediaStreams"][0].clone();
    body["MediaSources"][0]["MediaStreams"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    assert!(check(body).is_err());
}
