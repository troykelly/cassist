use cassist_engine::{
    emby::{Client, Error, Id, PageRequest},
    url_source::{HttpsTrust, OriginRule},
};
use serde_json::{json, Value};
use std::{
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};
use tokio_rustls::{
    rustls::{self, pki_types::PrivatePkcs8KeyDer},
    TlsAcceptor,
};

const LOOP: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const WAIT: Duration = Duration::from_secs(5);

struct Server {
    listener: TcpListener,
    tls: TlsAcceptor,
    trust: HttpsTrust,
    origin: String,
}
impl Server {
    async fn new() -> Self {
        let cert = rcgen::generate_simple_self_signed(vec!["emby.invalid".to_owned()]).unwrap();
        let der = cert.cert.der();
        let trust = HttpsTrust::from_der(&[der.as_ref()]).unwrap();
        let key = PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
        #[allow(deprecated)]
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![der.clone()], key.into())
        .unwrap();
        let listener = TcpListener::bind((LOOP, 0)).await.unwrap();
        let origin = format!(
            "https://emby.invalid:{}",
            listener.local_addr().unwrap().port()
        );
        Self {
            listener,
            tls: TlsAcceptor::from(Arc::new(tls)),
            trust,
            origin,
        }
    }
    fn client(&self) -> Client {
        self.client_with_wait(WAIT)
    }

    fn client_with_wait(&self, wait: Duration) -> Client {
        Client::authorize(
            &format!("{}/synthetic/emby/", self.origin),
            OriginRule::new(&self.origin, LOOP).unwrap(),
            self.trust.clone(),
            Id::new("server-1").unwrap(),
            Id::new("user-1").unwrap(),
            "synthetic-token",
            wait,
        )
        .unwrap()
    }
    async fn response(
        &self,
        path: &str,
        query: &[(&str, &str)],
        authenticated: bool,
        status: &str,
        body: &[u8],
    ) {
        let mut socket = self
            .response_head(path, query, authenticated, status, body.len())
            .await;
        timeout(WAIT, socket.write_all(body))
            .await
            .unwrap()
            .unwrap();
    }

    async fn response_head(
        &self,
        path: &str,
        query: &[(&str, &str)],
        authenticated: bool,
        status: &str,
        length: usize,
    ) -> tokio_rustls::server::TlsStream<tokio::net::TcpStream> {
        let (socket, _) = timeout(WAIT, self.listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut socket = timeout(WAIT, self.tls.accept(socket))
            .await
            .unwrap()
            .unwrap();
        let mut head = Vec::new();
        timeout(WAIT, async {
            while !head.ends_with(b"\r\n\r\n") {
                assert!(head.len() < 8192);
                head.push(socket.read_u8().await.unwrap());
            }
        })
        .await
        .unwrap();
        let head = String::from_utf8(head).unwrap();
        let line = head.lines().next().unwrap();
        let url = url::Url::parse(&format!(
            "{}{}",
            self.origin,
            line.strip_prefix("GET ")
                .unwrap()
                .strip_suffix(" HTTP/1.1")
                .unwrap()
        ))
        .unwrap();
        assert_eq!(url.path(), path);
        let pairs: Vec<_> = url.query_pairs().collect();
        for (k, v) in query {
            assert!(pairs.iter().any(|(key, value)| key == *k && value == *v));
        }
        assert_eq!(
            head.contains("x-emby-token: synthetic-token\r\n"),
            authenticated
        );
        assert!(!head.contains("authorization:"));
        assert!(!head.contains("cookie:"));
        assert!(!line.contains("synthetic-token"));
        timeout(
            WAIT,
            socket.write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        socket
    }
    async fn identity(&self, id: &str) {
        self.response(
            "/synthetic/emby/System/Info/Public",
            &[],
            false,
            "200 OK",
            &serde_json::to_vec(
                &json!({"Id":id,"Version":"synthetic","LocalAddress":"https://ignored.invalid"}),
            )
            .unwrap(),
        )
        .await;
    }
    async fn json(&self, path: &str, query: &[(&str, &str)], body: Value) {
        self.identity("server-1").await;
        self.response(
            path,
            query,
            true,
            "200 OK",
            &serde_json::to_vec(&body).unwrap(),
        )
        .await;
    }
    async fn search_rows(&self, query: &[(&str, &str)], body: Value) {
        self.json(
            VIEWS,
            &[("IncludeExternalContent", "false")],
            page(vec![view()], 1),
        )
        .await;
        self.response(
            ITEMS,
            query,
            true,
            "200 OK",
            &serde_json::to_vec(&body).unwrap(),
        )
        .await;
    }
}
const VIEWS: &str = "/synthetic/emby/Users/user-1/Views";
const ITEMS: &str = "/synthetic/emby/Users/user-1/Items";
fn page(items: Vec<Value>, total: u32) -> Value {
    json!({"Items":items,"TotalRecordCount":total})
}
fn view() -> Value {
    json!({"Id":"lib-1","Name":"Synthetic library","Type":"CollectionFolder","CollectionType":"music","IsFolder":true})
}
fn item(id: &str) -> Value {
    json!({"Id":id,"Type":"Audio","Name":"Example","ParentId":"lib-1","RunTimeTicks":9007199254740993u64,"UserData":{"PlaybackPositionTicks":123,"Played":false}})
}

#[tokio::test]
async fn emby_read_catalogue_keeps_scope_and_exact_ticks() {
    let server = Server::new().await;
    let client = server.client();
    let ((), views) = tokio::join!(
        server.json(
            VIEWS,
            &[("IncludeExternalContent", "false")],
            page(vec![view()], 1)
        ),
        client.libraries()
    );
    let libs = views.unwrap();
    let root = &libs[0].reference;
    let request = PageRequest::new(0, 1).unwrap();
    let ((), first) = tokio::join!(
        server.json(
            ITEMS,
            &[
                ("ParentId", "lib-1"),
                ("StartIndex", "0"),
                ("Limit", "1"),
                ("Recursive", "false")
            ],
            page(vec![item("song-1")], 2)
        ),
        client.children(root, request)
    );
    let first = first.unwrap();
    assert_eq!(first.next_offset, Some(1));
    assert_eq!(first.items[0].runtime_ticks, Some(9007199254740993));
    let metadata = json!({
        "Id": "song-1", "Type": "Audio", "Path": "/not-returned",
        "Chapters": [{"Name":"First","StartPositionTicks":1},
                     {"MarkerType":"IntroStart","StartPositionTicks":2}],
        "MediaSources": [{"Id":"version-1", "DefaultAudioStreamIndex":0,
                          "DirectStreamUrl":"https://ignored.invalid",
                          "MediaStreams":[{"Type":"Audio","Index":0,"Codec":"flac","Path":"/not-returned"},
                                          {"Type":"Subtitle","Index":1}]}],
        "UserData": {"PlaybackPositionTicks":17}
    });
    let ((), detail) = tokio::join!(
        server.json("/synthetic/emby/Users/user-1/Items/song-1", &[], metadata),
        client.detail(&first.items[0].reference)
    );
    let detail = detail.unwrap();
    assert_eq!(detail.chapters[0].start_ticks, 1);
    assert_eq!(detail.chapters.len(), 1);
    assert_eq!(detail.variants[0].audio_tracks[0].index, 0);
    assert_eq!(detail.variants[0].audio_tracks.len(), 1);
    assert_eq!(detail.variants[0].default_audio_index, Some(0));
    assert_eq!(detail.item.resume.unwrap().position_ticks, Some(17));
    assert!(matches!(
        server.client().detail(root).await,
        Err(Error::Scope)
    ));
    let ((), resume) = tokio::join!(
        server.json(
            "/synthetic/emby/Users/user-1/Items/Resume",
            &[("StartIndex", "0"), ("Limit", "1")],
            page(vec![item("song-1")], 1)
        ),
        client.resume(request)
    );
    assert_eq!(resume.unwrap().items.len(), 1);
}

#[tokio::test]
async fn emby_auth_failure_is_not_empty_and_stops_token_reuse() {
    let server = Server::new().await;
    let client = server.client();
    let ((), result) = tokio::join!(server.identity("other-server"), client.libraries());
    assert!(matches!(result, Err(Error::IdentityChanged)));
    assert!(matches!(client.libraries().await, Err(Error::Unauthorized)));
    let client = server.client();
    let ((), result) = tokio::join!(
        async {
            server.identity("server-1").await;
            server
                .response(VIEWS, &[], true, "401 Unauthorized", b"private response")
                .await;
        },
        client.libraries()
    );
    assert!(matches!(result, Err(Error::Unauthorized)));
    assert!(matches!(client.libraries().await, Err(Error::Unauthorized)));
    let client = server.client();
    let ((), result) = tokio::join!(server.json(VIEWS, &[], page(vec![], 0)), client.libraries());
    assert!(result.unwrap().is_empty());
}

#[tokio::test]
async fn emby_page_and_identity_errors_are_bounded() {
    assert!(PageRequest::new(0, 0).is_err());
    assert!(PageRequest::new(u32::MAX, 1).is_err());
    assert!(Id::new("../Resume").is_err());
    let server = Server::new().await;
    let client = server.client();
    let ((), views) = tokio::join!(
        server.json(VIEWS, &[], page(vec![view()], 1)),
        client.libraries()
    );
    let views = views.unwrap();
    let root = &views[0].reference;
    let req = PageRequest::new(0, 2).unwrap();
    for row in [
        json!({"Id":"song-1","Type":"Audio"}),
        json!({"Id":"song-1","Type":"Audio","ParentId":"other"}),
    ] {
        let ((), result) = tokio::join!(
            server.json(ITEMS, &[("Fields", "ParentId")], page(vec![row], 1)),
            client.children(root, req)
        );
        assert!(matches!(result, Err(Error::Malformed)));
    }
    let ((), result) = tokio::join!(
        server.json(ITEMS, &[], page(vec![item("song-1"), item("song-1")], 4)),
        client.children(root, req)
    );
    assert!(matches!(result, Err(Error::Malformed)));
    let ((), result) = tokio::join!(
        server.json(ITEMS, &[], page(vec![], 5)),
        client.children(root, req)
    );
    assert!(matches!(result, Err(Error::CatalogChanged)));
    let ((), result) = tokio::join!(
        server.json(ITEMS, &[], page(vec![item("song-1")], 4)),
        client.collections(root, req)
    );
    assert!(matches!(result, Err(Error::Malformed)));
}

#[tokio::test]
async fn emby_boxset_discovery_and_unavailable_items_are_distinct() {
    let server = Server::new().await;
    let client = server.client();
    let ((), views) = tokio::join!(
        server.json(VIEWS, &[], page(vec![view()], 1)),
        client.libraries()
    );
    let views = views.unwrap();
    let page0 = PageRequest::new(0, 1).unwrap();
    let ((), sets) = tokio::join!(
        server.json(
            ITEMS,
            &[
                ("ParentId", "lib-1"),
                ("IncludeItemTypes", "BoxSet"),
                ("Recursive", "false")
            ],
            page(
                vec![json!({"Type":"BoxSet","Id":"col-1","ParentId":"lib-1"})],
                1
            )
        ),
        client.collections(&views[0].reference, page0)
    );
    let sets = sets.unwrap();
    let set = &sets.items[0].reference;
    assert!(matches!(
        client.children(set, page0).await,
        Err(Error::Unsupported)
    ));
    assert!(timeout(Duration::from_millis(20), server.listener.accept())
        .await
        .is_err());
    let ((), members) = tokio::join!(
        server.json(
            ITEMS,
            &[("ParentId", "lib-1")],
            page(vec![item("song-1")], 2)
        ),
        client.children(&views[0].reference, page0)
    );
    let members = members.unwrap();
    let ((), changed) = tokio::join!(
        server.json(ITEMS, &[("StartIndex", "1")], page(vec![], 0)),
        client.children(
            &views[0].reference,
            PageRequest::new(members.next_offset.unwrap(), 1).unwrap()
        )
    );
    assert!(matches!(changed, Err(Error::CatalogChanged)));
    let item = &members.items[0].reference;
    let route = "/synthetic/emby/Users/user-1/Items/song-1";
    for status in ["403 Forbidden", "404 Not Found"] {
        let ((), result) = tokio::join!(
            async {
                server.identity("server-1").await;
                server
                    .response(route, &[], true, status, b"synthetic reply")
                    .await;
            },
            client.detail(item)
        );
        assert!(matches!(result, Err(Error::Unavailable)));
    }
    let ((), result) = tokio::join!(
        server.json(route, &[], json!({"Id":"different-song","Type":"Audio"})),
        client.detail(item)
    );
    assert!(matches!(result, Err(Error::Malformed)));
}

#[tokio::test]
async fn emby_rejects_redirects_and_oversized_responses() {
    let server = Server::new().await;
    let client = server.client();
    let decoy = Server::new().await;
    let ((), result) = tokio::join!(
        async {
            server.identity("server-1").await;
            let location = format!("302 Found\r\nLocation: {}/decoy", decoy.origin);
            server.response(VIEWS, &[], true, &location, b"").await;
        },
        client.libraries()
    );
    assert!(matches!(result, Err(Error::Redirect)));
    assert!(timeout(Duration::from_millis(20), decoy.listener.accept())
        .await
        .is_err());
    let ((), result) = tokio::join!(
        async {
            server.identity("server-1").await;
            // The client must reject the declared size before reading the
            // body. Do not race a body write against the expected close.
            let mut socket = server
                .response_head(VIEWS, &[], true, "200 OK", 1024 * 1024 + 1)
                .await;
            match timeout(WAIT, socket.read(&mut [0; 1]))
                .await
                .expect("client closes the oversized response")
            {
                Ok(0) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
                    ) => {}
                result => panic!("expected TLS connection teardown, got {result:?}"),
            }
        },
        client.libraries()
    );
    assert!(matches!(
        result,
        Err(Error::Transport(
            cassist_engine::url_source::Error::BodyLimit
        ))
    ));
}

#[tokio::test]
async fn emby_typed_children_validate_logical_relationships() {
    let server = Server::new().await;
    let client = server.client();
    let ((), views) = tokio::join!(
        server.json(VIEWS, &[], page(vec![view()], 1)),
        client.libraries()
    );
    let views = views.unwrap();
    let page2 = PageRequest::new(0, 2).unwrap();
    let ((), roots) = tokio::join!(
        server.json(
            ITEMS,
            &[],
            page(
                vec![
                    json!({"Id":"series-1","Type":"Series","ParentId":"lib-1"}),
                    json!({"Id":"album-1","Type":"MusicAlbum","ParentId":"lib-1"})
                ],
                2
            )
        ),
        client.children(&views[0].reference, page2)
    );
    let roots = roots.unwrap();
    let series = &roots.items[0].reference;
    let album = &roots.items[1].reference;
    let ((), missing_series) = tokio::join!(
        server.json(
            ITEMS,
            &[("Fields", "ParentId")],
            page(
                vec![json!({"Id":"season-1","Type":"Season","ParentId":"series-1"})],
                1
            )
        ),
        client.children(series, page2)
    );
    assert!(matches!(missing_series, Err(Error::Unsupported)));
    let ((), seasons) = tokio::join!(
        server.json(ITEMS, &[("ParentId","series-1"),("IncludeItemTypes","Season")], page(vec![json!({"Id":"season-1","Type":"Season","SeriesId":"series-1","ParentId":"physical-1"})],1)),
        client.children(series, page2)
    );
    let seasons = seasons.unwrap();
    let season = &seasons.items[0].reference;
    let detail_route = "/synthetic/emby/Users/user-1/Items/season-1";
    let ((), contradictory) = tokio::join!(
        server.json(
            detail_route,
            &[],
            json!({"Id":"season-1","Type":"Season","SeriesId":"other"})
        ),
        client.detail(season)
    );
    assert!(matches!(contradictory, Err(Error::Malformed)));
    let ((), missing) = tokio::join!(
        server.json(detail_route, &[], json!({"Id":"season-1","Type":"Season"})),
        client.detail(season)
    );
    assert!(matches!(missing, Err(Error::Unsupported)));
    let ((), wrong_kind) = tokio::join!(
        server.json(
            detail_route,
            &[],
            json!({"Id":"season-1","Type":"Series","SeriesId":"series-1"})
        ),
        client.detail(season)
    );
    assert!(matches!(wrong_kind, Err(Error::Malformed)));
    let ((), detail) = tokio::join!(
        server.json(
            detail_route,
            &[],
            json!({"Id":"season-1","Type":"Season","SeriesId":"series-1"})
        ),
        client.detail(season)
    );
    let detail = detail.unwrap();
    let season = &detail.item.reference;
    let ((), result) = tokio::join!(
        server.json(ITEMS, &[("Fields","ParentId"),("ParentId","season-1"),("IncludeItemTypes","Episode")], page(vec![json!({"Id":"episode-1","Type":"Episode","SeasonId":"season-1","SeriesId":"series-1","ParentId":"physical-1","MediaType":"Video"})], 1)),
        client.children(season, page2)
    );
    let result = result.unwrap();
    assert_eq!(
        result.items[0].season_id.as_ref().unwrap().as_str(),
        "season-1"
    );
    assert_eq!(
        result.items[0].parent_id.as_ref().unwrap().as_str(),
        "physical-1"
    );
    assert_eq!(
        result.items[0].media_type,
        Some(cassist_engine::emby::MediaType::Video)
    );
    for bad in [
        json!({"Id":"bad-1","Type":"Episode","SeasonId":"other","ParentId":"season-1"}),
        json!({"Id":"bad-1","Type":"Movie","SeasonId":"season-1"}),
        json!({"Id":"bad-1","Type":"Episode","SeasonId":"season-1","SeriesId":"other","ParentId":"season-1"}),
    ] {
        let ((), result) = tokio::join!(
            server.json(ITEMS, &[], page(vec![bad], 1)),
            client.children(season, page2)
        );
        assert!(matches!(result, Err(Error::Malformed)));
    }
    for unproven in [
        json!({"Id":"missing-1","Type":"Episode","ParentId":"season-1","SeasonId":"season-1"}),
        json!({"Id":"missing-1","Type":"Episode","ParentId":"season-1","SeriesId":"series-1"}),
    ] {
        let ((), result) = tokio::join!(
            server.json(ITEMS, &[], page(vec![unproven], 1)),
            client.children(season, page2)
        );
        assert!(matches!(result, Err(Error::Unsupported)));
    }
    let ((), result) = tokio::join!(
        server.json(
            ITEMS,
            &[("ParentId", "album-1"), ("IncludeItemTypes", "Audio")],
            page(
                vec![json!({"Id":"song-1","Type":"Audio","AlbumId":"album-1","MediaType":"Audio"})],
                1
            )
        ),
        client.children(album, page2)
    );
    let result = result.unwrap();
    assert_eq!(
        result.items[0].album_id.as_ref().unwrap().as_str(),
        "album-1"
    );
    assert!(result.items[0].parent_id.is_none());
    for bad in [
        json!({"Id":"bad-1","Type":"Audio","AlbumId":"other","ParentId":"album-1"}),
        json!({"Id":"bad-1","Type":"AudioBook","AlbumId":"album-1"}),
        json!({"Id":"bad-1","Type":"Audio","AlbumId":"album-1","MediaType":"Video"}),
    ] {
        let ((), result) = tokio::join!(
            server.json(ITEMS, &[], page(vec![bad], 1)),
            client.children(album, page2)
        );
        assert!(matches!(result, Err(Error::Malformed)));
    }
    let ((), mixed) = tokio::join!(
        server.json(
            ITEMS,
            &[],
            page(
                vec![
                    json!({"Id":"good-1","Type":"Audio","AlbumId":"album-1"}),
                    json!({"Id":"unknown-1","Type":"Audio","ParentId":"album-1"})
                ],
                2
            )
        ),
        client.children(album, page2)
    );
    assert!(matches!(mixed, Err(Error::Unsupported)));
    let ((), empty) = tokio::join!(
        server.json(ITEMS, &[], page(vec![], 0)),
        client.children(album, page2)
    );
    assert!(empty.unwrap().items.is_empty());
}

#[tokio::test]
async fn emby_search_unicode_matches_local_contract() {
    let server = Server::new().await;
    let client = server.client();
    let ((), views) = tokio::join!(
        server.json(VIEWS, &[], page(vec![view()], 1)),
        client.libraries()
    );
    let views = views.unwrap();
    let root = &views[0].reference;
    let request = PageRequest::new(0, 1).unwrap();
    let boundary = "🎵".repeat(128);
    for term in [&boundary[..], "x\u{0085}"] {
        let params = [
            ("SearchTerm", term),
            ("ParentId", "lib-1"),
            ("Recursive", "true"),
        ];
        let ((), result) = tokio::join!(
            server.search_rows(&params, page(vec![], 0)),
            client.search(root, term, request)
        );
        assert!(result.unwrap().items.is_empty());
    }
    for term in [
        "🎵".repeat(129),
        "\u{0085}\u{3000}".to_owned(),
        "x\u{007f}".to_owned(),
        "x\n".to_owned(),
    ] {
        assert!(matches!(
            client.search(root, &term, request).await,
            Err(Error::Input)
        ));
    }
    assert!(timeout(Duration::from_millis(20), server.listener.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn emby_scoped_search_requires_every_nested_hit_to_have_proof() {
    let server = Server::new().await;
    let client = server.client();
    let ((), views) = tokio::join!(
        server.json(VIEWS, &[], page(vec![view()], 1)),
        client.libraries()
    );
    let views = views.unwrap();
    let root = &views[0].reference;
    let request = PageRequest::new(0, 2).unwrap();
    let a = json!({"Id":"song-1","Type":"Audio","ParentId":"folder-1"});
    let b = json!({"Id":"song-2","Type":"Audio","ParentId":"folder-2"});
    let p1 = "/synthetic/emby/Items/song-1/Ancestors";
    let p2 = "/synthetic/emby/Items/song-2/Ancestors";
    let user = &[("UserId", "user-1")];
    let ((), good) = tokio::join!(
        async {
            server
                .search_rows(
                    &[
                        ("SearchTerm", "雪 & ?"),
                        ("Limit", "2"),
                        ("ParentId", "lib-1"),
                    ],
                    page(vec![a.clone()], 2),
                )
                .await;
            server
                .response(
                    p1,
                    user,
                    true,
                    "200 OK",
                    br#"[{"Id":"folder-1"},{"Id":"lib-1","ServerId":"server-1"}]"#,
                )
                .await;
        },
        client.search(root, "雪 & ?", request)
    );
    assert_eq!(good.unwrap().next_offset, Some(1));
    for (proof, expected) in [
        (
            &br#"[{"Id":"folder-2"},{"Id":"other-library"}]"#[..],
            Error::Scope,
        ),
        (
            &br#"[{"Id":"different-parent"},{"Id":"lib-1"}]"#[..],
            Error::Scope,
        ),
        (
            &br#"[{"Id":"folder-2"},{"Id":"lib-1"},{"Id":"folder-2"}]"#[..],
            Error::Malformed,
        ),
        (
            &br#"[{"Id":"folder-2"},{"Id":"lib-1"},{"Id":"song-2"}]"#[..],
            Error::Malformed,
        ),
        (
            &br#"[{"Id":"folder-2"},{"Id":"lib-1","ServerId":"other-server"}]"#[..],
            Error::Malformed,
        ),
    ] {
        let ((), result) = tokio::join!(
            async {
                server
                    .search_rows(&[], page(vec![a.clone(), b.clone()], 2))
                    .await;
                server
                    .response(
                        p1,
                        user,
                        true,
                        "200 OK",
                        br#"[{"Id":"folder-1"},{"Id":"lib-1"}]"#,
                    )
                    .await;
                server.response(p2, user, true, "200 OK", proof).await;
            },
            client.search(root, "song", request)
        );
        assert!(matches!(result,Err(error) if error==expected));
    }
    let oversized = PageRequest::new(0, 9).unwrap();
    assert!(matches!(
        client.search(root, "song", oversized).await,
        Err(Error::Input)
    ));
    assert!(matches!(
        server.client().search(root, "song", request).await,
        Err(Error::Scope)
    ));
    for extra in [b, json!({"Id": false})] {
        let ((), limit) = tokio::join!(
            server.search_rows(&[("Limit", "1")], page(vec![a.clone(), extra], 2)),
            client.search(root, "song", PageRequest::new(0, 1).unwrap())
        );
        assert!(matches!(limit, Err(Error::Limit)));
    }
    assert!(timeout(Duration::from_millis(20), server.listener.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn emby_children_bound_models_without_relaxing_page_validation() {
    let server = Server::new().await;
    let client = server.client();
    let ((), views) = tokio::join!(
        server.json(VIEWS, &[], page(vec![view()], 1)),
        client.libraries()
    );
    let views = views.unwrap();
    let root = &views[0].reference;
    let request = PageRequest::new(0, 1).unwrap();
    for (body, expected) in [
        (
            &br#"{"Items":[{"Id":"song-1","ParentId":"lib-1"},{"Id":false}],"TotalRecordCount":2}"#
                [..],
            Error::Limit,
        ),
        (
            &br#"{"Items":[{"Id":false}],"TotalRecordCount":1}"#[..],
            Error::Malformed,
        ),
        (
            &br#"{"Items":[{"Id":"song-1","ParentId":"lib-1"}],"TotalRecordCount":0}"#[..],
            Error::CatalogChanged,
        ),
        (
            &br#"{"Items":[],"TotalRecordCount":0} false"#[..],
            Error::Malformed,
        ),
        (
            &br#"{"Items":[],"Items":[],"TotalRecordCount":0}"#[..],
            Error::Malformed,
        ),
    ] {
        let ((), result) = tokio::join!(
            async {
                server.identity("server-1").await;
                server
                    .response(ITEMS, &[("Limit", "1")], true, "200 OK", body)
                    .await;
            },
            client.children(root, request)
        );
        assert!(matches!(result, Err(error) if error == expected));
    }
}

#[tokio::test]
async fn emby_scope_proof_rejects_redirect_revocation_and_cancellation() {
    let server = Server::new().await;
    let client = server.client();
    let ((), views) = tokio::join!(
        server.json(VIEWS, &[], page(vec![view()], 1)),
        client.libraries()
    );
    let views = views.unwrap();
    let root = &views[0].reference;
    let request = PageRequest::new(0, 1).unwrap();
    let p = "/synthetic/emby/Items/song-1/Ancestors";
    let user = &[("UserId", "user-1")];
    let mut search = Box::pin(client.search(root, "song", request));
    let mut proof_socket = tokio::select! {
        _ = &mut search => panic!("search completed without its proof"),
        socket = async {
            server.search_rows(&[],page(vec![item("song-1")],1)).await;
            let mut socket = server.response_head(p,user,true,"200 OK",64).await;
            socket.write_all(b"[").await.unwrap();
            assert!(matches!(client.libraries().await,Err(Error::Busy)));
            socket
        } => socket,
    };
    drop(search);
    match timeout(WAIT, proof_socket.read(&mut [0; 1]))
        .await
        .expect("cancelled proof closes")
    {
        Ok(0) => {}
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
            ) => {}
        result => panic!("expected TLS connection teardown, got {result:?}"),
    }
    let decoy = Server::new().await;
    let ((), redirect) = tokio::join!(
        async {
            server.search_rows(&[], page(vec![item("song-1")], 1)).await;
            let location = format!("302 Found\r\nLocation: {}/decoy", decoy.origin);
            server.response(p, user, true, &location, b"").await;
        },
        client.search(root, "song", request)
    );
    assert!(matches!(redirect, Err(Error::Redirect)));
    assert!(timeout(Duration::from_millis(20), decoy.listener.accept())
        .await
        .is_err());
    let ((), revoked) = tokio::join!(
        async {
            server.search_rows(&[], page(vec![item("song-1")], 1)).await;
            server
                .response(p, user, true, "401 Unauthorized", b"")
                .await;
        },
        client.search(root, "song", request)
    );
    assert!(matches!(revoked, Err(Error::Unauthorized)));
    assert!(matches!(
        client.search(root, "song", request).await,
        Err(Error::Unauthorized)
    ));
    assert!(timeout(Duration::from_millis(20), server.listener.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn emby_search_caps_fanout_and_revalidates_nested_scope() {
    let server = Server::new().await;
    let client = server.client();
    let ((), views) = tokio::join!(
        server.json(VIEWS, &[], page(vec![view()], 1)),
        client.libraries()
    );
    let views = views.unwrap();
    let root = &views[0].reference;
    let request = PageRequest::new(0, 8).unwrap();
    let ((), folders) = tokio::join!(
        server.json(
            ITEMS,
            &[],
            page(
                vec![json!({"Id":"folder-1","Type":"Folder","ParentId":"lib-1"})],
                1
            )
        ),
        client.children(root, request)
    );
    let folders = folders.unwrap();
    let folder = &folders.items[0].reference;
    let mut costs = Vec::new();
    for count in [0, 8] {
        let started = std::time::Instant::now();
        let ((), result) = tokio::join!(
            async {
                let rows = (0..count)
                    .map(|i| json!({"Id":format!("hit-{i}"),"Type":"Audio","ParentId":"folder-1"}))
                    .collect();
                server
                    .search_rows(
                        &[("Limit", "8"), ("ParentId", "folder-1")],
                        page(rows, count),
                    )
                    .await;
                if count == 0 {
                    server
                        .response(
                            "/synthetic/emby/Items/folder-1/Ancestors",
                            &[("UserId", "user-1")],
                            true,
                            "200 OK",
                            br#"[{"Id":"lib-1"}]"#,
                        )
                        .await;
                }
                for i in 0..count {
                    server
                        .response(
                            &format!("/synthetic/emby/Items/hit-{i}/Ancestors"),
                            &[("UserId", "user-1")],
                            true,
                            "200 OK",
                            br#"[{"Id":"folder-1"},{"Id":"lib-1"}]"#,
                        )
                        .await;
                }
            },
            client.search(folder, "hit", request)
        );
        assert_eq!(result.unwrap().items.len(), count as usize);
        costs.push(started.elapsed());
        assert!(timeout(Duration::from_millis(20), server.listener.accept())
            .await
            .is_err());
    }
    eprintln!(
        "synthetic nested search: empty (4 GETs) {:?}; full (11 GETs) {:?}",
        costs[0], costs[1]
    );
    let ((), moved) = tokio::join!(
        async {
            server
                .search_rows(
                    &[],
                    page(
                        vec![json!({"Id":"hit-0","Type":"Audio","ParentId":"folder-1"})],
                        1,
                    ),
                )
                .await;
            server
                .response(
                    "/synthetic/emby/Items/hit-0/Ancestors",
                    &[("UserId", "user-1")],
                    true,
                    "200 OK",
                    br#"[{"Id":"folder-1"},{"Id":"other-library"}]"#,
                )
                .await;
        },
        client.search(folder, "hit", request)
    );
    assert!(matches!(moved, Err(Error::Scope)));
    let ((), lost_view) = tokio::join!(
        server.json(VIEWS, &[], page(vec![], 0)),
        client.search(folder, "hit", request)
    );
    assert!(matches!(lost_view, Err(Error::Scope)));
    assert!(timeout(Duration::from_millis(20), server.listener.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn emby_search_shares_one_deadline_across_delayed_hops() {
    let server = Server::new().await;
    let budget = Duration::from_millis(1200);
    let client = server.client_with_wait(budget);
    let ((), views) = tokio::join!(
        server.json(VIEWS, &[], page(vec![view()], 1)),
        client.libraries()
    );
    let views = views.unwrap();
    let scope = &views[0].reference;
    let request = PageRequest::new(0, 1).unwrap();
    let (elapsed, result) = tokio::join!(
        async {
            let mut identity = server
                .response_head(
                    "/synthetic/emby/System/Info/Public",
                    &[],
                    false,
                    "200 OK",
                    br#"{"Id":"server-1"}"#.len(),
                )
                .await;
            tokio::time::sleep(Duration::from_millis(750)).await;
            identity.write_all(br#"{"Id":"server-1"}"#).await.unwrap();
            drop(identity);
            // A healthy authenticated hop that never completes its body. Its own
            // per-hop timer would expire ~750 ms later than the operation deadline.
            let mut pending = server.response_head(VIEWS, &[], true, "200 OK", 64).await;
            let started = tokio::time::Instant::now();
            match timeout(Duration::from_millis(900), pending.read(&mut [0; 1]))
                .await
                .expect("outer deadline closes the pending hop")
            {
                Ok(0) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
                    ) => {}
                result => panic!("expected TLS connection teardown, got {result:?}"),
            }
            started.elapsed()
        },
        client.search(scope, "song", request)
    );
    assert!(matches!(
        result,
        Err(Error::Transport(cassist_engine::url_source::Error::Timeout))
    ));
    assert!(elapsed < budget);
    let ((), again) = tokio::join!(
        server.json(VIEWS, &[], page(vec![view()], 1)),
        client.libraries()
    );
    assert_eq!(again.unwrap().len(), 1);
}
