use super::*;
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::{rustls, TlsAcceptor};

// Tests sharing process-wide ACTIVE must not race with one another.
static TEST_SLOT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
        let mut socket = self.accept(route, fields).await;
        let body = serde_json::to_vec(&body).unwrap();
        write_reply(&mut socket, "200 OK", "", body.len(), &body).await;
    }
    async fn accept(&self, route: &str, fields: &[(&str, &str)]) -> Socket {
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
            assert!(!header.contains("\r\nauthorization:"));
            assert!(!header.contains("\r\ncookie:"));
            assert!(!header.contains("\r\nrange:"));
            socket
        })
        .await
        .unwrap()
    }
    async fn accept_audio(&self) -> Socket {
        self.accept(
            "/emby/Audio/song/stream",
            &[
                ("Static", "true"),
                ("MediaSourceId", "variant"),
                ("AudioStreamIndex", "0"),
            ],
        )
        .await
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

// Check the adapter error directly: both errors become unavailable on the LAN.
#[tokio::test]
async fn physical_music_children_rejects_excess_before_decoding_the_row() {
    use crate::emby::{PageRequest, PhysicalMusic};

    let server = Server::new().await;
    let client = server.client();
    let folder = json!({"Id":"folder","Type":"Folder","ParentId":"root-id","IsFolder":true});
    let child: wire::Entry = serde_json::from_value(folder.clone()).unwrap();
    let path =
        PhysicalMusic::from_root(&target(&client).root, &child.project(&client.scope)).unwrap();
    let page = PageRequest::new(0, 1).unwrap();
    let album = json!({"Id":"album","Type":"MusicAlbum","ParentId":"folder"});
    let bad = json!({"Id":false});
    for (items, expected) in [
        (json!([bad]), Error::Malformed),
        (json!([album, bad]), Error::Limit),
    ] {
        let ((), result) = tokio::join!(
            async {
                server.identity().await;
                server.views(true).await;
                server
                    .reply(
                        "/emby/Users/user/Items/folder",
                        &[
                            ("Fields", "ParentId"),
                            ("EnableImages", "false"),
                            ("EnableUserData", "false"),
                        ],
                        folder.clone(),
                    )
                    .await;
                server
                    .reply(
                        "/emby/Users/user/Items",
                        &[
                            ("ParentId", "folder"),
                            ("Recursive", "false"),
                            ("StartIndex", "0"),
                            ("Limit", "1"),
                            ("Fields", "ParentId"),
                            ("EnableImages", "false"),
                            ("EnableUserData", "false"),
                            ("GroupItemsIntoCollections", "false"),
                            ("SortBy", "SortName"),
                            ("SortOrder", "Ascending"),
                            ("IncludeItemTypes", "MusicAlbum"),
                        ],
                        json!({"Items":items,"TotalRecordCount":2}),
                    )
                    .await;
            },
            client.physical_music_children(&path, page)
        );
        assert_eq!(result.err(), Some(expected));
        server.assert_idle().await;
    }
}

type Socket = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;

async fn write_reply(
    socket: &mut Socket,
    status: &str,
    headers: &str,
    declared: usize,
    body: &[u8],
) {
    socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {declared}\r\nConnection: close\r\n{headers}\r\n").as_bytes()).await.unwrap();
    socket.write_all(body).await.unwrap();
    socket.shutdown().await.unwrap();
}

#[tokio::test]
async fn original_audio_metadata_three_reads_and_fresh_revalidation() {
    let _test = TEST_SLOT.lock().await;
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

fn target(client: &Client) -> DirectAudio {
    DirectAudio {
        root: ItemRef {
            scope: client.scope.clone(),
            id: Id::new("root-id").unwrap(),
            kind: ItemKind::CollectionFolder,
            container: true,
            search_root: Some(Arc::new(Id::new("root-id").unwrap())),
            verified_series: None,
        },
        item: ItemRef {
            scope: client.scope.clone(),
            id: Id::new("song").unwrap(),
            kind: ItemKind::Audio,
            container: false,
            search_root: None,
            verified_series: None,
        },
    }
}

fn selection(client: &Client, metadata: Value) -> Selection {
    let target = target(client);
    let fields = serde_json::from_value::<OriginalDetail>(metadata)
        .unwrap()
        .validate(client, &target)
        .unwrap();
    let variant = fields.variant.clone();
    let stream = fields.stream;
    Selection::new(Observation { target, fields }, &variant, stream).unwrap()
}

fn wave(frames: u32) -> Vec<u8> {
    let bytes = frames * 4;
    let mut wave = Vec::with_capacity(44 + bytes as usize);
    wave.extend(b"RIFF");
    wave.extend((36 + bytes).to_le_bytes());
    wave.extend(b"WAVEfmt ");
    for value in [16_u32, 0x0002_0001, 48_000, 192_000, 0x0010_0004] {
        wave.extend(value.to_le_bytes());
    }
    wave.extend(b"data");
    wave.extend(bytes.to_le_bytes());
    wave.extend([16_384_i16, -32_768].into_iter().flat_map(i16::to_le_bytes));
    wave.resize(40 + bytes as usize, 0);
    wave.extend([-16_384_i16, 8_192].into_iter().flat_map(i16::to_le_bytes));
    wave
}

fn check_pcm(wave: &LocalWave) {
    use crate::{Config, Programme};
    use std::num::{NonZeroU32, NonZeroUsize};

    let mut isolated = Programme::new(
        Config {
            sample_rate: NonZeroU32::new(48_000).unwrap(),
            channels: NonZeroUsize::new(2).unwrap(),
            max_block_frames: NonZeroUsize::new(1).unwrap(),
            history_blocks: NonZeroUsize::new(2).unwrap(),
            max_receivers: NonZeroUsize::new(1).unwrap(),
        },
        0,
    )
    .unwrap();
    let selected = wave.select(&mut isolated, 0).unwrap();
    let mut samples = [0.; 2];
    assert_eq!(
        selected.read(0, &mut samples).unwrap().unwrap().samples,
        &[0.5, -1.]
    );
    assert_eq!(
        selected
            .read(wave.frames() - 1, &mut samples)
            .unwrap()
            .unwrap()
            .samples,
        &[-0.5, 0.25]
    );
    assert!(selected
        .read(wave.frames(), &mut samples)
        .unwrap()
        .is_none());
}

async fn audio(server: &Server, body: &[u8]) {
    write_reply(
        &mut server.accept_audio().await,
        "200 OK",
        "Content-Type: audio/wav\r\n",
        body.len(),
        body,
    )
    .await;
}

#[tokio::test]
async fn original_transfer_exact_seven_gets_and_pcm() {
    let _test = TEST_SLOT.lock().await;
    let server = Server::new().await;
    let client = server.client();
    let body = wave(960_000);
    let mut meta = original();
    meta["RunTimeTicks"] = json!(200_000_000);
    meta["MediaSources"][0]["RunTimeTicks"] = json!(200_000_000);
    meta["MediaSources"][0]["Size"] = json!(body.len());
    let target = target(&client);
    let (fields, ()) = tokio::join!(
        client.original_fields(&target),
        server.observation(meta.clone())
    );
    let selected = Selection::new(
        Observation {
            target,
            fields: fields.unwrap(),
        },
        &Id::new("variant").unwrap(),
        0,
    )
    .unwrap();
    let (result, ()) = tokio::join!(
        client.prepare_selected_original(selected, Instant::now() + BUDGET, std::future::pending()),
        async {
            server.observation(meta.clone()).await;
            audio(&server, &body).await;
            server.observation(meta.clone()).await;
        }
    );
    let lease = result.unwrap().retain(&client).unwrap();
    let other = server.client();
    assert_eq!(
        other
            .prepare_selected_original(
                selection(&other, meta.clone()),
                Instant::now() + BUDGET,
                std::future::pending()
            )
            .await
            .err(),
        Some(Error::Busy)
    );
    server.assert_idle().await;
    let (first, ()) = tokio::join!(
        lease.check(&client, Instant::now() + BUDGET, std::future::pending()),
        server.observation(meta.clone())
    );
    let first = first.unwrap();
    check_pcm(first.wave(&client).unwrap());
    let (second, ()) = tokio::join!(
        lease.check(&client, Instant::now() + BUDGET, std::future::pending()),
        server.observation(meta)
    );
    let second = second.unwrap();
    assert!(std::ptr::eq(
        first.wave(&client).unwrap(),
        second.wave(&client).unwrap()
    ));
    check_pcm(second.wave(&client).unwrap());
    drop(lease);
    assert!(ACTIVE.try_acquire().is_err());
    drop(first);
    assert!(ACTIVE.try_acquire().is_err());
    drop(second);
    assert!(ACTIVE.try_acquire().is_ok());
    server.assert_idle().await;
}

#[tokio::test]
async fn original_transfer_rejects_framing_decode_and_post_body_revocation() {
    let _test = TEST_SLOT.lock().await;
    let server = Server::new().await;
    let client = server.client();
    let body = wave(48_000);
    let mut wrong_frames = body.clone();
    // Keep same length and a valid RIFF: convert last 16 bytes into one
    // ancillary chunk, leaving four fewer decoded frames than observed.
    let short_data = (192_000_u32 - 16).to_le_bytes();
    wrong_frames[40..44].copy_from_slice(&short_data);
    let end = wrong_frames.len();
    wrong_frames[end - 16..end - 8].copy_from_slice(b"JUNK\x08\0\0\0");
    let mime = "Content-Type: audio/wav\r\n";
    for (status, headers, length, data, error) in [
        (
            "302 Found",
            "Location: /synthetic-redirect\r\n",
            0,
            &[][..],
            Error::Redirect,
        ),
        ("206 Partial Content", mime, 0, &[], Error::Response(206)),
        (
            "200 OK",
            mime,
            body.len() + 2,
            &[],
            Error::Transport(url_source::Error::Response),
        ),
        (
            "200 OK",
            "Content-Type: audio/wav\r\nContent-Encoding: gzip\r\n",
            body.len(),
            &[],
            Error::Transport(url_source::Error::Response),
        ),
        (
            "200 OK",
            "Content-Type: audio/wav\r\nContent-Range: bytes 0-1/2\r\n",
            body.len(),
            &[],
            Error::Transport(url_source::Error::Response),
        ),
        (
            "200 OK",
            "Content-Type: audio/wav\r\nTransfer-Encoding: chunked\r\n",
            body.len(),
            &[],
            Error::Transport(url_source::Error::Response),
        ),
        (
            "200 OK",
            mime,
            body.len(),
            &body[..44],
            Error::Transport(url_source::Error::Transport),
        ),
        ("200 OK", mime, body.len(), &wrong_frames, Error::Malformed),
    ] {
        let (result, ()) = tokio::join!(
            client.prepare_selected_original(
                selection(&client, original()),
                Instant::now() + BUDGET,
                std::future::pending()
            ),
            async {
                server.observation(original()).await;
                write_reply(
                    &mut server.accept_audio().await,
                    status,
                    headers,
                    length,
                    data,
                )
                .await;
            }
        );
        assert_eq!(result.err(), Some(error), "{status} {headers} {length}");
        server.assert_idle().await;
    }
    let (result, ()) = tokio::join!(
        client.prepare_selected_original(
            selection(&client, original()),
            Instant::now() + BUDGET,
            std::future::pending()
        ),
        async {
            server.observation(original()).await;
            audio(&server, &body).await;
            server.identity().await;
            server.views(false).await;
        }
    );
    assert_eq!(result.err(), Some(Error::Scope));
    server.assert_idle().await;

    let (result, ()) = tokio::join!(
        client.prepare_selected_original(
            selection(&client, original()),
            Instant::now() + BUDGET,
            std::future::pending()
        ),
        async {
            server.observation(original()).await;
            audio(&server, &body).await;
            let mut changed = original();
            changed["Etag"] = json!("revision-2");
            server.observation(changed).await;
        }
    );
    assert_eq!(result.err(), Some(Error::CatalogChanged));
    server.assert_idle().await;
}

#[tokio::test]
async fn original_transfer_cancels_mid_body_and_uses_absolute_deadline() {
    let _test = TEST_SLOT.lock().await;
    let server = Server::new().await;
    let client = server.client();
    let other = server.client();
    let (cancel, revoked) = tokio::sync::oneshot::channel();
    let (result, ()) = tokio::join!(
        client.prepare_selected_original(
            selection(&client, original()),
            Instant::now() + BUDGET,
            async {
                let _ = revoked.await;
            }
        ),
        async {
            server.observation(original()).await;
            let mut socket = server.accept_audio().await;
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 192044\r\nContent-Type: audio/wav\r\n\r\nRIF").await.unwrap();
            assert_eq!(
                other
                    .prepare_selected_original(
                        selection(&other, original()),
                        Instant::now() + BUDGET,
                        std::future::pending()
                    )
                    .await
                    .err(),
                Some(Error::Busy)
            );
            cancel.send(()).unwrap();
            let eof = tokio::time::timeout(Duration::from_secs(1), socket.read_u8())
                .await
                .unwrap();
            assert!(eof.is_err());
        }
    );
    assert_eq!(
        result.err(),
        Some(Error::Transport(url_source::Error::Revoked))
    );
    server.assert_idle().await;

    let deadline = Instant::now() + Duration::from_millis(350);
    let (result, ()) = tokio::join!(
        client.prepare_selected_original(
            selection(&client, original()),
            deadline,
            std::future::pending()
        ),
        async {
            server.observation(original()).await;
            audio(&server, &wave(48_000)).await;
            let mut socket = server.accept("/emby/System/Info/Public", &[]).await;
            let eof = tokio::time::timeout(Duration::from_secs(1), socket.read_u8())
                .await
                .unwrap();
            assert!(eof.is_err());
        }
    );
    assert_eq!(
        result.err(),
        Some(Error::Transport(url_source::Error::Timeout))
    );
    assert!(Instant::now() >= deadline);
    server.assert_idle().await;
}

#[tokio::test]
async fn original_selection_rejects_foreign_and_stale_before_body() {
    let _test = TEST_SLOT.lock().await;
    let server = Server::new().await;
    let client = server.client();
    let other = server.client();
    let selected = selection(&client, original());
    assert_eq!(
        Selection::new(selected.0, &Id::new("different-variant").unwrap(), 1).err(),
        Some(Error::Scope)
    );
    let selected = selection(&client, original());
    let variant = selected.0.fields.variant.clone();
    assert_eq!(
        Selection::new(selected.0, &variant, 42).err(),
        Some(Error::Scope)
    );
    assert_eq!(
        other
            .prepare_selected_original(
                selection(&client, original()),
                Instant::now() + BUDGET,
                std::future::pending()
            )
            .await
            .err(),
        Some(Error::Scope)
    );
    server.assert_idle().await;
    let mut changed = original();
    changed["Etag"] = json!("revision-2");
    let (result, ()) = tokio::join!(
        client.prepare_selected_original(
            selection(&client, original()),
            Instant::now() + BUDGET,
            std::future::pending()
        ),
        server.observation(changed)
    );
    assert_eq!(result.err(), Some(Error::CatalogChanged));
    server.assert_idle().await;
}

#[tokio::test]
async fn original_lease_retires_on_failure_or_drop_without_refetch() {
    let _test = TEST_SLOT.lock().await;
    let server = Server::new().await;
    let client = server.client();
    let other = server.client();
    let timeout = Error::Transport(url_source::Error::Timeout);
    let cancelled = Error::Transport(url_source::Error::Revoked);
    for failure in [
        Error::CatalogChanged,
        Error::Scope,
        timeout,
        cancelled,
        Error::Unavailable,
        Error::Unauthorized,
    ] {
        let (result, ()) = tokio::join!(
            client.prepare_selected_original(
                selection(&client, original()),
                Instant::now() + BUDGET,
                std::future::pending()
            ),
            async {
                server.observation(original()).await;
                audio(&server, &wave(48_000)).await;
                server.observation(original()).await;
            }
        );
        let lease = result.unwrap().retain(&client).unwrap();
        assert!(ACTIVE.try_acquire().is_err());
        let (previous, ()) = tokio::join!(
            lease.check(&client, Instant::now() + BUDGET, std::future::pending()),
            server.observation(original())
        );
        let previous = previous.unwrap();
        let deadline = if failure == timeout {
            Instant::now()
        } else {
            Instant::now() + BUDGET
        };
        let (result, ()) = tokio::join!(
            lease.check(
                if failure == Error::Scope {
                    &other
                } else {
                    &client
                },
                deadline,
                async {
                    if failure != cancelled {
                        std::future::pending::<()>().await;
                    }
                }
            ),
            async {
                if failure == Error::CatalogChanged {
                    let mut changed = original();
                    changed["Etag"] = json!("revision-2");
                    server.observation(changed).await;
                } else if matches!(failure, Error::Unauthorized | Error::Unavailable) {
                    server.identity().await;
                    let mut socket = server
                        .accept(
                            "/emby/Users/user/Views",
                            &[("IncludeExternalContent", "false")],
                        )
                        .await;
                    let status = if failure == Error::Unauthorized {
                        "401 Unauthorized"
                    } else {
                        "403 Forbidden"
                    };
                    write_reply(&mut socket, status, "", 0, &[]).await;
                }
            }
        );
        assert_eq!(result.err(), Some(failure));
        if matches!(failure, Error::Scope) || failure == timeout || failure == cancelled {
            // Foreign and failed transient attempts cannot invalidate the legitimate
            // owner's snapshot; a new attempt needs all three reads again.
            assert!(previous.check_live(&client).is_ok());
            let (pin, ()) = tokio::join!(
                lease.check(&client, Instant::now() + BUDGET, std::future::pending()),
                server.observation(original())
            );
            check_pcm(pin.unwrap().wave(&client).unwrap());
        } else {
            assert!(previous.check_live(&client).is_err());
            assert!(lease
                .check(&client, Instant::now() + BUDGET, std::future::pending())
                .await
                .is_err());
        }
        assert!(ACTIVE.try_acquire().is_err());
        drop(lease);
        assert!(ACTIVE.try_acquire().is_err());
        drop(previous);
        assert!(ACTIVE.try_acquire().is_ok());
        server.assert_idle().await;
    }
    assert_eq!(client.enter().err(), Some(Error::Unauthorized));

    let (result, ()) = tokio::join!(
        other.prepare_selected_original(
            selection(&other, original()),
            Instant::now() + BUDGET,
            std::future::pending()
        ),
        async {
            server.observation(original()).await;
            audio(&server, &wave(48_000)).await;
            server.observation(original()).await;
        }
    );
    let lease = result.unwrap().retain(&other).unwrap();
    assert!(ACTIVE.try_acquire().is_err());
    let (pin, ()) = tokio::join!(
        lease.check(&other, Instant::now() + BUDGET, std::future::pending()),
        server.observation(original())
    );
    let pin = pin.unwrap();
    let (in_flight, ()) = tokio::join!(
        lease.check(&other, Instant::now() + BUDGET, std::future::pending()),
        async {
            server.identity().await;
            server.views(true).await;
            let mut socket = server
                .accept(
                    "/emby/Users/user/Items/song",
                    &[("EnableImages", "false"), ("EnableUserData", "false")],
                )
                .await;
            lease.retire();
            let response = serde_json::to_vec(&original()).unwrap();
            write_reply(&mut socket, "200 OK", "", response.len(), &response).await;
        }
    );
    assert_eq!(in_flight.err(), Some(Error::CatalogChanged));
    assert_eq!(pin.check_live(&other), Err(Error::CatalogChanged));
    assert_eq!(pin.wave(&other).err(), Some(Error::CatalogChanged));
    assert_eq!(
        lease
            .check(&other, Instant::now() + BUDGET, std::future::pending())
            .await
            .err(),
        Some(Error::CatalogChanged)
    );
    drop(lease);
    assert!(ACTIVE.try_acquire().is_err());
    drop(pin);
    assert!(ACTIVE.try_acquire().is_ok());
    server.assert_idle().await;
}
