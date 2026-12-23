//! `player source` against a synthetic Audiobookshelf server: the real program,
//! real TLS on loopback, and then the real player with what was copied.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig, ServerConnection, StreamOwned};
use std::{collections::HashMap, sync::Arc};

const KEY: &str = "synthetic-key-for-tests";
const BOOK: &str = "/shelf/api/items/book-1?expanded=1";

struct Answer {
    head: String,
    body: Vec<u8>,
}

fn answer(status: &str, body: impl Into<Vec<u8>>) -> Answer {
    let body = body.into();
    let length = body.len();
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n\r\n");
    Answer { head, body }
}

/// Knows only the paths it was given, and only for the right key.
struct Shelf {
    port: u16,
    certificate: Vec<u8>,
    answers: Arc<Mutex<HashMap<String, Answer>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Shelf {
    fn open() -> Self {
        let made = rcgen::generate_simple_self_signed(vec!["books.invalid".into()]).unwrap();
        let key = PrivatePkcs8KeyDer::from(made.signing_key.serialize_der());
        #[allow(deprecated)]
        let config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![made.cert.der().clone()], key.into());
        let config = Arc::new(config.unwrap());
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let shelf = Self {
            port: listener.local_addr().unwrap().port(),
            certificate: made.cert.der().to_vec(),
            answers: Arc::default(),
            asked: Arc::default(),
        };
        let (answers, asked) = (Arc::clone(&shelf.answers), Arc::clone(&shelf.asked));
        // Ends with the test process.
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let socket = socket.unwrap();
                socket.set_read_timeout(Some(LIMIT)).unwrap();
                let tls = ServerConnection::new(Arc::clone(&config)).unwrap();
                // A client that does not trust the certificate ends it early.
                let _ = serve(StreamOwned::new(tls, socket), &answers, &asked);
            }
        });
        shelf.set(
            "/shelf/api/libraries",
            json!({"libraries": [
                {"id": "lib-1", "name": "Sto\u{1b}ries", "mediaType": "book"},
                {"id": "lib-2", "name": "Talks", "mediaType": "podcast"}]}),
        );
        shelf.set(
            "/shelf/api/libraries/lib-1/items?limit=100&page=0&minified=1",
            json!({"total": 1, "page": 0, "limit": 100, "results": [
                {"id": "book-1", "libraryId": "lib-1", "mediaType": "book",
                 "media": {"metadata": {"title": "A Book"}}}]}),
        );
        shelf
    }

    fn set(&self, path: &str, body: Value) {
        self.answer(path, answer("200 OK", body.to_string()));
    }

    fn answer(&self, path: &str, answer: Answer) {
        self.answers.lock().unwrap().insert(path.into(), answer);
    }

    /// Without usable lengths, chapters or progress, none of which matter here.
    fn book(&self, files: &[(&str, &str, &str)]) {
        let tracks: Vec<_> = files
            .iter()
            .map(|(ino, title, mime)| {
                json!({"ino": ino, "title": title, "mimeType": mime, "duration": null,
                       "contentUrl": "https://elsewhere.invalid/"})
            })
            .collect();
        self.set(
            BOOK,
            json!({"id": "book-1", "libraryId": "lib-1", "mediaType": "book",
                   "media": {"tracks": tracks}}),
        );
    }

    fn file(&self, ino: &str, answer: Answer) {
        self.answer(&format!("/shelf/api/items/book-1/file/{ino}"), answer);
    }

    fn add(&self, fixture: &Fixture, account: &str, key: &str) -> (bool, String, String) {
        let ca = fixture.path("ca");
        let text = STANDARD.encode(&self.certificate);
        let pem = format!("-----BEGIN CERTIFICATE-----\n{text}\n-----END CERTIFICATE-----\n");
        fs::write(&ca, pem).unwrap();
        let ca = ca.to_str().unwrap();
        self.add_with(fixture, account, key, &["--ca", ca])
    }

    fn add_with(
        &self,
        fixture: &Fixture,
        account: &str,
        key: &str,
        more: &[&str],
    ) -> (bool, String, String) {
        let input = fixture.path("key");
        fs::write(&input, format!("{key}\n")).unwrap();
        let mut command = fixture.command();
        command
            .args(["source", "add", "--address", "127.0.0.1", "--url"])
            .arg(format!("https://books.invalid:{}/shelf", self.port))
            .arg("--account")
            .arg(fixture.path(account))
            .args(more)
            .stdin(fs::File::open(&input).unwrap());
        texts(command)
    }
}

fn serve(
    mut stream: StreamOwned<ServerConnection, TcpStream>,
    answers: &Mutex<HashMap<String, Answer>>,
    asked: &Mutex<Vec<String>>,
) -> std::io::Result<()> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    let path = head.split(' ').nth(1).unwrap().to_owned();
    let allowed = head.contains(&format!("authorization: Bearer {KEY}\r\n"));
    let missing = answer("404 Not Found", "");
    let refused = answer("401 Unauthorized", "");
    let answers = answers.lock().unwrap();
    let answer = match allowed {
        true => answers.get(&path).unwrap_or(&missing),
        false => &refused,
    };
    asked.lock().unwrap().push(path);
    stream.write_all(answer.head.as_bytes())?;
    stream.write_all(&answer.body)?;
    stream.conn.send_close_notify();
    stream.flush()
}

fn texts(mut command: Command) -> (bool, String, String) {
    let output = command.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    let (stdout, stderr) = (text(output.stdout), text(output.stderr));
    assert!(!stdout.contains(KEY) && !stderr.contains(KEY));
    (output.status.success(), stdout, stderr)
}

fn source(fixture: &Fixture, command: &str, more: &[&str]) -> (bool, String, String) {
    let mut program = fixture.command();
    program
        .args(["source", command, "--account"])
        .arg(fixture.path("account"))
        .args(more);
    texts(program)
}

fn fetch(fixture: &Fixture, folder: &str) -> (bool, String, String) {
    let folder = fixture.path("library").join(folder);
    source(
        fixture,
        "fetch",
        &["--into", folder.to_str().unwrap(), "book-1"],
    )
}

fn added(shelf: &Shelf, fixture: &Fixture) {
    let (saved, _, stderr) = shelf.add(fixture, "account", KEY);
    assert!(saved, "{stderr}");
}

#[test]
fn copies_a_book_that_the_player_then_plays_in_order() {
    let shelf = Shelf::open();
    let fixture = Fixture::started();
    added(&shelf, &fixture);
    let account = fixture.path("account");
    let mode = || fs::metadata(&account).unwrap().mode() & 0o7777;
    assert_eq!(mode(), 0);

    let (listed, stdout, _) = source(&fixture, "list", &[]);
    assert!(listed);
    assert_eq!(stdout, "lib-1  books  Stories\nlib-2  podcasts  Talks\n");
    assert_eq!(mode(), 0);
    let (_, stdout, _) = source(&fixture, "list", &["lib-1"]);
    assert_eq!(stdout, "book-1  A Book\n");

    // The names would sort the other way round, and one tries to get out.
    shelf.book(&[
        ("11", "../../z.flac", "audio/flac"),
        ("12", "a.flac", "audio/flac"),
    ]);
    shelf.file("11", answer("200 OK", "fLaC 24000"));
    shelf.file("12", answer("200 OK", "fLaC 30000"));
    let (copied, _, stderr) = fetch(&fixture, "book");
    assert!(copied, "{stderr}");
    let (_, stdout, _) = fixture.client(&["list", "book"]);
    assert_eq!(stdout, "book/1 .._.._z.flac\nbook/2 a.flac\n");
    let asked = shelf.asked.lock().unwrap().clone();
    assert!(asked.iter().all(|path| path.starts_with("/shelf/api/")));

    fixture.accept(&["play", "book"]);
    fixture.wait("end of book", |fixture| fixture.status() == stopped());
    assert_eq!(fixture.runs(0), [0..24_000, 0..30_000]);

    let (copied, _, stderr) = fetch(&fixture, "book");
    assert!(!copied && stderr.contains("exists already"), "{stderr}");
}

#[test]
fn copies_one_episode() {
    let shelf = Shelf::open();
    let fixture = Fixture::idle();
    added(&shelf, &fixture);
    let episode = |id: &str, ino: &str| {
        json!({"id": id, "title": format!("Talk {id}"), "audioTrack":
            {"ino": ino, "title": "file.mp3", "mimeType": "audio/mpeg", "startOffset": 0, "duration": 1}})
    };
    shelf.set(
        "/shelf/api/items/show-1?expanded=1",
        json!({"id": "show-1", "libraryId": "lib-2", "mediaType": "podcast",
               "media": {"episodes": [episode("e1", "21"), episode("e2", "22")]}}),
    );
    shelf.answer(
        "/shelf/api/items/show-1/file/22",
        answer("200 OK", "ID3 synthetic"),
    );
    let (_, stdout, _) = source(&fixture, "episodes", &["show-1"]);
    assert_eq!(stdout, "e1  Talk e1\ne2  Talk e2\n");
    let folder = fixture.path("library/talk");
    let into = ["--into", folder.to_str().unwrap(), "show-1"];
    let (copied, _, stderr) = source(&fixture, "fetch", &[&into[..], &["e2"]].concat());
    assert!(copied, "{stderr}");
    assert_eq!(
        fs::read_to_string(folder.join("1 Talk e2.mp3")).unwrap(),
        "ID3 synthetic"
    );
    // A podcast is not a book.
    fs::remove_dir_all(&folder).unwrap();
    let (copied, _, stderr) = source(&fixture, "fetch", &into);
    assert!(!copied && stderr.contains("not a book"), "{stderr}");
    assert!(!folder.exists());
}

#[test]
fn a_failed_copy_leaves_nothing() {
    let shelf = Shelf::open();
    let fixture = Fixture::idle();
    added(&shelf, &fixture);
    let fails = |expected: &str| {
        let (copied, stdout, stderr) = fetch(&fixture, "book");
        assert!(!copied && stdout.is_empty());
        assert!(stderr.contains(expected), "{stderr}");
        let left = fs::read_dir(fixture.path("library")).unwrap().count();
        assert_eq!(left, 0, "{expected}");
    };
    fails("does not have this");
    shelf.book(&[]);
    fails("no audio files");
    shelf.book(&[("11", "a.flac", "audio/flac"), ("12", "b.ogg", "audio/ogg")]);
    fails("cannot play");
    // The first file is fine each time.
    shelf.file("11", answer("200 OK", "fLaC 24000"));
    shelf.book(&[
        ("11", "a.flac", "audio/flac"),
        ("12", "b.mp3", "audio/mpeg"),
    ]);
    fails("did not send a file");
    shelf.file("12", answer("200 OK", "<html>Please log in</html>"));
    fails("cannot play");
    let cut = "HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n\r\n";
    shelf.file(
        "12",
        Answer {
            head: cut.into(),
            body: b"ID3 synthetic".to_vec(),
        },
    );
    fails("connection broke");
    let away = "HTTP/1.1 302 Found\r\nLocation: /shelf/api/items/book-1/file/11\r\n\
                Content-Length: 0\r\n\r\n";
    shelf.file(
        "12",
        Answer {
            head: away.into(),
            body: Vec::new(),
        },
    );
    fails("did not send a file");
}

#[test]
fn saves_no_account_that_does_not_work() {
    let shelf = Shelf::open();
    let fixture = Fixture::idle();
    let account = fixture.path("account");
    let (saved, _, stderr) = shelf.add(&fixture, "account", "wrong");
    assert!(!saved && stderr.contains("refused the API key"), "{stderr}");
    // Without `--ca`, only the certificates of this computer count.
    let (saved, _, stderr) = shelf.add_with(&fixture, "account", KEY, &[]);
    assert!(!saved, "{stderr}");
    let asked = shelf.asked.lock().unwrap().len();
    let http = [
        "source",
        "add",
        "--url",
        "http://books.invalid",
        "--account",
    ];
    let mut command = fixture.command();
    command.args(http).arg(&account);
    let (saved, _, stderr) = texts(command);
    assert!(!saved && stderr.contains("https://"), "{stderr}");
    assert_eq!(shelf.asked.lock().unwrap().len(), asked);
    assert!(!account.exists());

    // An existing file is never replaced.
    added(&shelf, &fixture);
    let (saved, _, stderr) = shelf.add(&fixture, "account", KEY);
    assert!(!saved && stderr.contains("exists already"), "{stderr}");
    assert!(source(&fixture, "list", &[]).0);
}

/// Its decoder has limits, which keep it from the key only while the file is shut.
#[test]
fn does_not_open_the_key_while_a_limited_decoder_can_run() {
    let shelf = Shelf::open();
    let (mut fixture, _) = networked();
    fixture.play_long_track();
    added(&shelf, &fixture);
    let asked = shelf.asked.lock().unwrap().len();
    let (listed, _, stderr) = source(&fixture, "list", &[]);
    assert!(!listed && stderr.contains("network control"), "{stderr}");
    let mode = fs::metadata(fixture.path("account")).unwrap().mode();
    assert_eq!(mode & 0o7777, 0);
    assert_eq!(shelf.asked.lock().unwrap().len(), asked);
    fixture.assert_undisturbed();
    fixture.signal_server(Signal::SIGTERM);
    let (listed, _, stderr) = source(&fixture, "list", &[]);
    assert!(listed, "{stderr}");
}
