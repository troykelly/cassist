use cassist_engine::{
    abs_progress::{Error as ProgressError, Position},
    audiobookshelf::{BookFilter, BookSort, Client, Error, Flush, Id, PatchStatus, Target},
    url_source::{Error as Transport, HttpSource, HttpsTrust, Limits, OriginRule, PrivateHeaders},
    Config, Input, Programme,
};
use serde_json::{json, Value};
use std::{
    net::{IpAddr, Ipv4Addr},
    num::{NonZeroU32, NonZeroUsize},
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
const RATE: NonZeroU32 = NonZeroU32::new(10).unwrap();
const WAIT: Duration = Duration::from_secs(3);
const ITEM_PATH: &str = "/synthetic/api/items/book-1?expanded=1&include=progress";
const PATCH_PATH: &str = "/synthetic/api/me/progress/book-1";

fn id(value: &str) -> Id {
    Id::new(value).unwrap()
}
fn book() -> Target {
    Target::book(id("book-1"))
}
fn programme() -> Programme {
    Programme::new(
        Config {
            sample_rate: RATE,
            channels: NonZeroUsize::MIN,
            max_block_frames: NonZeroUsize::new(30).unwrap(),
            history_blocks: NonZeroUsize::new(4).unwrap(),
            max_receivers: NonZeroUsize::MIN,
        },
        1000,
    )
    .unwrap()
}
fn snapshot(progress: Value) -> Value {
    json!({"id":"book-1","libraryId":"lib-1","mediaType":"book","media":{
        "tracks":[{"ino":"1","title":"One","startOffset":0,"duration":1,"contentUrl":"https://invalid.invalid/not-used"},
                  {"ino":"2","title":"Two","startOffset":1,"duration":2}],
        "chapters":[{"id":7,"title":"Across tracks","start":0.5,"end":1.5}]},
        "userMediaProgress":progress})
}
fn remote(time: f64, fraction: f64, stamp: u64, finished: bool) -> Value {
    json!({"libraryItemId":"book-1","episodeId":null,"duration":3.0,"progress":fraction,"currentTime":time,"lastUpdate":stamp,"isFinished":finished})
}

struct Server {
    listener: TcpListener,
    tls: TlsAcceptor,
    trust: HttpsTrust,
}
async fn setup(wait: Duration) -> (Server, Client) {
    let cert = rcgen::generate_simple_self_signed(vec!["abs.invalid".to_string()]).unwrap();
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
        "https://abs.invalid:{}",
        listener.local_addr().unwrap().port()
    );
    let client = Client::authorize(
        &format!("{origin}/synthetic/"),
        OriginRule::new(&origin, LOOP).unwrap(),
        trust.clone(),
        "synthetic-only",
        wait,
    )
    .unwrap();
    (
        Server {
            listener,
            tls: TlsAcceptor::from(Arc::new(tls)),
            trust,
        },
        client,
    )
}

impl Server {
    async fn receive(
        &self,
        method: &str,
        path: &str,
    ) -> (
        tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
        Vec<u8>,
    ) {
        let (socket, _) = timeout(WAIT, self.listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut socket = self.tls.accept(socket).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            assert!(head.len() < 4096);
            head.push(socket.read_u8().await.unwrap());
        }
        let head = String::from_utf8(head).unwrap();
        assert!(head.starts_with(&format!("{method} {path} HTTP/1.1\r\n")));
        assert!(head.contains("authorization: Bearer synthetic-only\r\n"));
        assert!(!head.contains("cookie:"));
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .map(|v| v.parse().unwrap())
            .unwrap_or(0);
        assert!(length <= 512);
        let mut body = vec![0; length];
        socket.read_exact(&mut body).await.unwrap();
        (socket, body)
    }
    async fn answer(&self, method: &str, path: &str, status: &str, body: &[u8]) -> Vec<u8> {
        let (mut socket, request) = self.receive(method, path).await;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        socket.write_all(body).await.unwrap();
        request
    }
    async fn json(&self, path: &str, body: Value) {
        self.answer("GET", path, "200 OK", &serde_json::to_vec(&body).unwrap())
            .await;
    }
    async fn no_request(&self) {
        assert!(timeout(Duration::from_millis(40), self.listener.accept())
            .await
            .is_err());
    }
}

fn browse_fixture(genre: &str) -> Value {
    json!({"results":[{"id":"book-1","libraryId":"lib-1","mediaType":"book","addedAt":55,
        "media":{"metadata":{"title":"A Synthetic Book","titleIgnorePrefix":"Synthetic Book, A",
        "authorName":"Example Author","narratorName":"Do not, split", "genres":[genre, genre,""],
        "publishedYear":"2023","publisher":"Example Press","language":"English"}},"path":"/ignored"}],
        "total":2,"page":"0","limit":"1","sortBy":"media.metadata.publishedYear","sortDesc":true,
        "filterBy":"genres.Kys=","mediaType":"book","minified":true,"collapseseries":false})
}

#[tokio::test]
async fn native_book_page_is_scoped_and_categories_are_observed() {
    let (server, client) = setup(WAIT).await;
    let path = "/synthetic/api/libraries/lib-1/items?limit=1&page=0&minified=1&sort=media.metadata.publishedYear&desc=1&filter=genres.Kys%3D";
    let worker = tokio::spawn(async move {
        server.json(path, browse_fixture("++")).await;
        let mut wrong = browse_fixture("not matched");
        server.json(path, wrong.clone()).await;
        wrong = browse_fixture("++");
        wrong["filterBy"] = Value::Null;
        server.json(path, wrong).await;
        let mut wrong = browse_fixture("++");
        wrong["results"][0]["libraryId"] = json!("lib-2");
        server.json(path, wrong).await;
        server
            .answer("GET", path, "403 Forbidden", b"ignored response data")
            .await;
        server.no_request().await;
    });
    let library = id("lib-1");
    let browse = || {
        client.book_page(
            &library,
            0,
            1,
            BookSort::PublishedYear,
            true,
            Some(BookFilter::Genre("++")),
        )
    };
    let page = browse().await.unwrap();
    assert_eq!((page.total, page.next_page), (2, Some(1)));
    let categories = page.observed_categories();
    assert_eq!(categories.genres.into_iter().collect::<Vec<_>>(), ["++"]);
    assert_eq!(
        categories.publication_years.into_iter().collect::<Vec<_>>(),
        [2023]
    );
    assert_eq!(
        categories
            .publication_decades
            .into_iter()
            .collect::<Vec<_>>(),
        [2020]
    );
    assert_eq!(page.rows[0].added_at_ms, Some(55));
    for error in [
        Error::Malformed,
        Error::Malformed,
        Error::Malformed,
        Error::Forbidden,
    ] {
        assert_eq!(browse().await.err(), Some(error));
    }
    assert_eq!(
        client
            .book_page(
                &library,
                0,
                1,
                BookSort::Title,
                false,
                Some(BookFilter::Genre("\n"))
            )
            .await
            .err(),
        Some(Error::Page)
    );
    worker.await.unwrap();
}

#[tokio::test]
async fn exact_book_relationships_require_matching_item_and_library() {
    let (server, client) = setup(WAIT).await;
    let worker = tokio::spawn(async move {
        let path = "/synthetic/api/items/book-1?expanded=1";
        let mut body = json!({"id":"book-1","libraryId":"lib-1","mediaType":"book","media":{
            "metadata":{"authors":[{"id":"author-1","name":"Example Author"}],"series":[],"narrators":["Narrator, One"]}}});
        server.json(path, body.clone()).await;
        body["libraryId"] = json!("lib-2");
        server.json(path, body).await;
        server.no_request().await;
    });
    let relationships = client
        .book_relationships(&id("lib-1"), &id("book-1"))
        .await
        .unwrap();
    assert_eq!(relationships.authors[0].id.as_str(), "author-1");
    assert_eq!(relationships.narrators, ["Narrator, One"]);
    assert_eq!(
        client
            .book_relationships(&id("lib-1"), &id("book-1"))
            .await
            .err(),
        Some(Error::Malformed)
    );
    worker.await.unwrap();
}

#[tokio::test]
#[ignore = "synthetic timing probe; run optimized and in isolation"]
async fn abs_browse_cost_probe() {
    const REQUESTS: u32 = 100;
    const BASE: &str = "/synthetic/api/libraries/lib-1/items?limit=1&page=0&minified=1";
    const NATIVE: &str = "/synthetic/api/libraries/lib-1/items?limit=1&page=0&minified=1&sort=media.metadata.publishedYear&desc=1&filter=genres.Kys%3D";
    let (server, client) = setup(WAIT).await;
    let body = serde_json::to_vec(&browse_fixture("++")).unwrap();
    let bytes = body.len();
    let worker = tokio::spawn(async move {
        for _ in 0..REQUESTS {
            for path in [BASE, NATIVE] {
                server.answer("GET", path, "200 OK", &body).await;
            }
        }
    });
    let id = id("lib-1");
    let mut base = Duration::ZERO;
    let mut native = Duration::ZERO;
    for _ in 0..REQUESTS {
        let start = std::time::Instant::now();
        std::hint::black_box(client.items(&id, 0, 1).await.unwrap());
        base += start.elapsed();
        let start = std::time::Instant::now();
        let page = client
            .book_page(
                &id,
                0,
                1,
                BookSort::PublishedYear,
                true,
                Some(BookFilter::Genre("++")),
            )
            .await
            .unwrap();
        std::hint::black_box(page.observed_categories());
        native += start.elapsed();
    }
    worker.await.unwrap();
    eprintln!("{REQUESTS} pairs, same {bytes}-byte JSON, {} extra query bytes; mean base {:?}, native plus observed categories {:?}", NATIVE.len()-BASE.len(), base/REQUESTS, native/REQUESTS);
}

#[tokio::test]
async fn typed_browse_pages_offsets_and_media() {
    let (server, client) = setup(WAIT).await;
    let worker = tokio::spawn(async move {
        server
            .json(
                "/synthetic/api/libraries",
                json!({"libraries":[{"id":"lib-1","name":"Fiction","mediaType":"book"}]}),
            )
            .await;
        let item = |id| json!({"id":id,"libraryId":"lib-1","mediaType":"book","media":{"metadata":{"title":"Synthetic"}}});
        server
            .json(
                "/synthetic/api/libraries/lib-1/items?limit=1&page=0&minified=1",
                json!({"results":[item("book-1")],"total":2,"limit":"1","page":"0"}),
            )
            .await;
        server
            .json(
                "/synthetic/api/libraries/lib-1/items?limit=1&page=1&minified=1",
                json!({"results":[item("book-2")],"total":2,"limit":1,"page":1}),
            )
            .await;
        server.json(ITEM_PATH, snapshot(Value::Null)).await;
        server
            .answer(
                "GET",
                "/synthetic/api/items/book-1/file/2",
                "200 OK",
                b"synthetic media",
            )
            .await;
        let (mut socket, _) = server
            .receive("GET", "/synthetic/api/items/book-1/file/1")
            .await;
        socket
            .write_all(b"HTTP/1.1 302 Found\r\nLocation: /forbidden\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        server.no_request().await;
    });
    let libs = client.libraries().await.unwrap();
    assert_eq!(libs[0].id.as_str(), "lib-1");
    let first = client.items(&libs[0].id, 0, 1).await.unwrap();
    assert_eq!(first.items[0].id.as_str(), "book-1");
    assert_eq!(first.next_page, Some(1));
    let last = client.items(&libs[0].id, 1, 1).await.unwrap();
    assert_eq!(last.items[0].id.as_str(), "book-2");
    assert_eq!(last.next_page, None);
    assert!(matches!(
        client.items(&libs[0].id, 0, 0).await,
        Err(Error::Page)
    ));
    let selection = client.select(book(), RATE).await.unwrap();
    assert_eq!(selection.chapters()[0].id, 7);
    assert_eq!(selection.tracks()[1].id.as_str(), "2");
    let coordinate = selection
        .coordinates(Position::Chapter {
            index: 0,
            offset: 6,
        })
        .unwrap();
    assert_eq!(coordinate.item_frame, 11);
    assert_eq!(coordinate.track, (1, 1));
    assert_eq!(
        coordinate,
        selection
            .coordinates(Position::Track {
                index: 1,
                offset: 1
            })
            .unwrap()
    );
    let limits = || Limits {
        open: WAIT,
        read: WAIT,
        body_bytes: 32,
    };
    let source = selection.track_source(1, limits()).unwrap();
    let mut stream = source.open().await.unwrap();
    let mut bytes = Vec::new();
    loop {
        let mut chunk = [0; 8];
        let n = stream.read(&mut chunk).await.unwrap();
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
    assert_eq!(bytes, b"synthetic media");
    let other = selection.track_source(0, limits()).unwrap();
    assert!(matches!(other.open().await, Err(Transport::RedirectLimit)));
    worker.await.unwrap();
}

#[tokio::test]
async fn failures_are_not_absence_and_malformed_metadata_is_rejected() {
    let (server, client) = setup(WAIT).await;
    let worker = tokio::spawn(async move {
        for code in [
            "401 Unauthorized",
            "403 Forbidden",
            "404 Not Found",
            "429 Too Many Requests",
            "503 Unavailable",
        ] {
            server
                .answer("GET", ITEM_PATH, code, b"synthetic error")
                .await;
        }
        let mut missing = snapshot(Value::Null);
        missing.as_object_mut().unwrap().remove("userMediaProgress");
        server.json(ITEM_PATH, missing).await;
        let mut wrong = snapshot(Value::Null);
        wrong["media"]["tracks"][1]["startOffset"] = json!(1.5);
        server.json(ITEM_PATH, wrong).await;
        let mut wrong = snapshot(Value::Null);
        wrong["isMissing"] = json!(true);
        server.json(ITEM_PATH, wrong).await;
        let (mut socket, _) = server.receive("GET", ITEM_PATH).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2097153\r\n\r\n")
            .await
            .unwrap();
        drop(socket);
        let (mut socket, _) = server.receive("GET", ITEM_PATH).await;
        socket
            .write_all(b"HTTP/1.1 302 Found\r\nLocation: /outside\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        server.no_request().await;
    });
    for expected in [
        Error::Unauthorized,
        Error::Forbidden,
        Error::NotFound,
        Error::RateLimited,
        Error::Response(503),
        Error::Malformed,
        Error::Progress(cassist_engine::abs_progress::Error::Layout),
        Error::Unplayable,
        Error::Transport(Transport::BodyLimit),
        Error::Redirect,
    ] {
        assert_eq!(client.select(book(), RATE).await.err(), Some(expected));
    }
    worker.await.unwrap();
    for invalid in ["..", "a/b", "a%2fb", "a?x", "a\\b", "", "a\r\n"] {
        assert!(Id::new(invalid).is_err());
    }
}

#[tokio::test]
async fn finished_book_rejects_resume_and_seek_even_before_the_last_frame() {
    let (server, client) = setup(WAIT).await;
    let worker = tokio::spawn(async move {
        let initial = snapshot(remote(1.3, 13.0 / 30.0, 1, true));
        server.json(ITEM_PATH, initial.clone()).await;
        server.json(ITEM_PATH, initial).await; // unchanged preflight
        server.no_request().await;
    });
    let mut selection = client.select(book(), RATE).await.unwrap();
    let mut playback = selection.progress().unwrap();
    let mut p = programme();
    let checkpoint = playback.checkpoint();
    assert_eq!(checkpoint.frame, 13);
    assert!(checkpoint.finished);
    assert_eq!(
        playback.resume(&mut p),
        Err(Error::Progress(ProgressError::Finished))
    );
    assert_eq!(
        playback.seek(&mut p, Position::Item(5)),
        Err(Error::Progress(ProgressError::Finished))
    );
    assert_eq!(playback.checkpoint(), checkpoint);
    assert_eq!(playback.flush().await, Ok(Flush::Idle));
    worker.await.unwrap();
}

#[tokio::test]
async fn pause_writes_only_presentation_and_conflicting_remote_wins() {
    let (server, client) = setup(WAIT).await;
    let worker = tokio::spawn(async move {
        let initial = snapshot(remote(1.0, 1.0 / 3.0, 1, false));
        server.json(ITEM_PATH, initial.clone()).await;
        server.json(ITEM_PATH, initial.clone()).await; // idle after seek
        server.json(ITEM_PATH, initial).await;
        let payload = server.answer("PATCH", PATCH_PATH, "200 OK", b"OK").await;
        assert_eq!(
            serde_json::from_slice::<Value>(&payload).unwrap(),
            json!({"currentTime":1.3,"duration":3.0,"progress":13.0/30.0,"markAsFinishedTimeRemaining":0})
        );
        server
            .json(ITEM_PATH, snapshot(remote(1.3, 13.0 / 30.0, 2, false)))
            .await;
        server
            .json(ITEM_PATH, snapshot(remote(0.2, 2.0 / 30.0, 3, false)))
            .await;
        server.no_request().await;
    });
    let mut selection = client.select(book(), RATE).await.unwrap();
    let mut playback = selection.progress().unwrap();
    assert_eq!(playback.checkpoint().frame, 10);
    let mut p = programme();
    let group = p.arm(NonZeroUsize::MIN).unwrap();
    let epoch = playback.resume(&mut p).unwrap();
    let rendered = p
        .render(
            Some(Input {
                epoch,
                start_frame: 10,
                samples: &[1.0; 3],
            }),
            &mut [0.0; 3],
        )
        .unwrap();
    assert_eq!(playback.flush().await, Ok(Flush::Idle));
    p.presented(group, 0, rendered).unwrap();
    playback.pause(&p).unwrap();
    assert_eq!(
        playback.flush().await,
        Ok(Flush::Converged(PatchStatus::Accepted))
    );
    assert!(matches!(
        playback.flush().await,
        Ok(Flush::Conflict(Some(_)))
    ));
    assert!(playback.resume(&mut p).is_err());
    worker.await.unwrap();
}

#[tokio::test]
async fn readback_failure_never_replays_patch_and_finish_is_explicit() {
    let (server, client) = setup(WAIT).await;
    let worker = tokio::spawn(async move {
        let initial = snapshot(remote(2.8, 28.0 / 30.0, 1, false));
        server.json(ITEM_PATH, initial.clone()).await;
        server.json(ITEM_PATH, initial).await;
        let payload = server
            .answer("PATCH", PATCH_PATH, "503 Unavailable", b"?")
            .await;
        assert_eq!(
            serde_json::from_slice::<Value>(&payload).unwrap(),
            json!({"currentTime":3.0,"duration":3.0,"progress":1.0,"markAsFinishedTimeRemaining":0,"isFinished":true})
        );
        server
            .answer("GET", ITEM_PATH, "401 Unauthorized", b"?")
            .await;
        server
            .json(ITEM_PATH, snapshot(remote(3.0, 1.0, 2, true)))
            .await;
        server.no_request().await;
    });
    let mut selection = client.select(book(), RATE).await.unwrap();
    let mut playback = selection.progress().unwrap();
    let mut p = programme();
    let group = p.arm(NonZeroUsize::MIN).unwrap();
    let epoch = playback.resume(&mut p).unwrap();
    let frames = p
        .render(
            Some(Input {
                epoch,
                start_frame: 28,
                samples: &[1.0; 2],
            }),
            &mut [0.0; 2],
        )
        .unwrap();
    p.presented(group, 0, frames).unwrap();
    playback.observe(&p).unwrap();
    assert!(playback.checkpoint().finished);
    assert_eq!(playback.flush().await, Err(Error::Unauthorized));
    assert_eq!(
        playback.flush().await,
        Ok(Flush::Converged(PatchStatus::Failed(Error::Response(503))))
    );
    worker.await.unwrap();
}

#[tokio::test]
async fn podcast_episode_identity_and_delete_are_checked() {
    let (server, client) = setup(WAIT).await;
    let item = json!({"id":"podcast-1","libraryId":"lib-1","mediaType":"podcast","media":{"episodes":[{"id":"episode-1","title":"Synthetic","audioTrack":{"ino":"9","startOffset":0,"duration":5},"chapters":[]}]},"userMediaProgress":null});
    let worker = tokio::spawn(async move {
        server
            .json("/synthetic/api/items/podcast-1?expanded=1", item.clone())
            .await;
        server
            .json(
                "/synthetic/api/items/podcast-1?expanded=1&include=progress&episode=episode-1",
                item.clone(),
            )
            .await;
        let mut removed = item;
        removed["media"]["episodes"] = json!([]);
        server
            .json(
                "/synthetic/api/items/podcast-1?expanded=1&include=progress&episode=episode-1",
                removed,
            )
            .await;
        server.no_request().await;
    });
    let episodes = client.episodes(&id("podcast-1")).await.unwrap();
    let target = Target::episode(id("podcast-1"), episodes[0].id.clone());
    let mut selection = client.select(target, RATE).await.unwrap();
    assert_eq!(selection.tracks()[0].id.as_str(), "9");
    let mut playback = selection.progress().unwrap();
    assert_eq!(playback.flush().await, Err(Error::NotFound));
    assert_eq!(playback.flush().await, Err(Error::SelectionChanged));
    worker.await.unwrap();
}

#[tokio::test]
async fn cancelled_patch_keeps_uncertain_state_and_only_reads_back() {
    let (server, client) = setup(WAIT).await;
    let (started, begin) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(async move {
        let initial = snapshot(Value::Null);
        server.json(ITEM_PATH, initial.clone()).await;
        server.json(ITEM_PATH, initial).await;
        let (mut stalled, payload) = server.receive("PATCH", PATCH_PATH).await;
        assert_eq!(
            serde_json::from_slice::<Value>(&payload).unwrap()["currentTime"],
            json!(0.3)
        );
        started.send(()).unwrap();
        // Dropping the driver closes the socket without a TLS close-notify.
        // The peer can see a truncated TLS stream or a TCP reset, depending
        // on how the OS closes it. A byte, other error or timeout must fail.
        let closed = timeout(WAIT, stalled.read_u8()).await.unwrap().unwrap_err();
        assert!(
            matches!(
                closed.kind(),
                std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
            ),
            "unexpected cancellation error kind: {:?}",
            closed.kind()
        );
        server
            .json(ITEM_PATH, snapshot(remote(0.3, 0.1, 1, false)))
            .await;
        server
            .json(ITEM_PATH, snapshot(remote(0.3, 0.1, 1, false)))
            .await;
        server.no_request().await;
    });
    let mut selection = client.select(book(), RATE).await.unwrap();
    let mut playback = selection.progress().unwrap();
    let mut p = programme();
    let group = p.arm(NonZeroUsize::MIN).unwrap();
    let epoch = playback.resume(&mut p).unwrap();
    let frames = p
        .render(
            Some(Input {
                epoch,
                start_frame: 0,
                samples: &[1.0; 3],
            }),
            &mut [0.0; 3],
        )
        .unwrap();
    p.presented(group, 0, frames).unwrap();
    playback.observe(&p).unwrap();
    tokio::select! {
        result = playback.flush() => panic!("finished before cancellation: {result:?}"),
        started = begin => started.unwrap(),
    }
    assert_eq!(
        playback.flush().await,
        Ok(Flush::Converged(PatchStatus::OutcomeUnknown))
    );
    assert_eq!(playback.flush().await, Err(Error::SelectionChanged));
    drop(playback);
    let mut second = client.select(book(), RATE).await.unwrap();
    assert_eq!(second.progress().err(), Some(Error::WriteUncertain));
    worker.await.unwrap();
}

/// Compare the existing pinned HTTP GET byte path to authenticated ABS
/// selection using the same synthetic TLS server, response and connection count.
#[tokio::test]
#[ignore = "synthetic timing probe; run optimized and in isolation"]
async fn abs_adapter_cost_probe() {
    const REQUESTS: u32 = 100;
    use std::time::Instant;
    let (server, client) = setup(WAIT).await;
    let body = serde_json::to_vec(&snapshot(remote(0.3, 0.1, 1, false))).unwrap();
    let body_bytes = body.len();
    let origin = format!(
        "https://abs.invalid:{}",
        server.listener.local_addr().unwrap().port()
    );
    let baseline = HttpSource::authorize(
        &format!("{origin}{ITEM_PATH}"),
        vec![OriginRule::new(&origin, LOOP).unwrap()],
        Some(server.trust.clone()),
        PrivateHeaders::new(Some("Bearer synthetic-only"), None).unwrap(),
        Limits {
            open: WAIT,
            read: WAIT,
            body_bytes: 4096,
        },
    )
    .unwrap();
    let mut plain = Vec::new();
    let mut typed = Vec::new();
    let worker = tokio::spawn(async move {
        for _ in 0..6 * REQUESTS {
            server.answer("GET", ITEM_PATH, "200 OK", &body).await;
        }
    });
    for first in [false, true, false] {
        for mode in [first, !first] {
            let started = Instant::now();
            for _ in 0..REQUESTS {
                if mode {
                    let mut selection = client.select(book(), RATE).await.unwrap();
                    assert_eq!(selection.tracks().len(), 2);
                    assert_eq!(selection.progress().unwrap().checkpoint().frame, 3);
                } else {
                    let mut source = baseline.open().await.unwrap();
                    let mut output = [0; 4096];
                    let mut len = 0;
                    loop {
                        let n = source.read(&mut output[len..]).await.unwrap();
                        if n == 0 {
                            break;
                        }
                        len += n;
                    }
                    assert_eq!(len, body_bytes);
                    std::hint::black_box(&output[..len]);
                }
            }
            let value = started.elapsed().as_secs_f64() * 1_000_000.0 / f64::from(REQUESTS);
            if mode {
                typed.push(value);
            } else {
                plain.push(value);
            }
        }
    }
    worker.await.unwrap();
    eprintln!("ABS 100 GETs/cell, pinned TLS bytes -> parsed selection, us/request: {plain:?} -> {typed:?}");
}
