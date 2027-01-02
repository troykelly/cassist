//! `player source` against a synthetic Audiobookshelf server: the real program,
//! real TLS on loopback, and then the real player with what was copied.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig, ServerConnection, StreamOwned};
use std::{collections::HashMap, sync::Arc};

const KEY: &str = "synthetic-key-for-tests";
/// Keeps the connection open after the answer.
const HOLD: &str = "X-Hold: yes\r\n";
/// Waits before the answer, long enough for a pause to come first.
const SLOW: &str = "X-Slow: yes\r\n";
const BOOK: &str = "/shelf/api/items/book-1?expanded=1";

#[derive(Clone)]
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
    scheme: &'static str,
    answers: Arc<Mutex<HashMap<String, Answer>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Shelf {
    fn open() -> Self {
        Self::speaking("https")
    }

    fn speaking(scheme: &'static str) -> Self {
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
            scheme,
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
                let (answers, asked) = (Arc::clone(&answers), Arc::clone(&asked));
                // Others are answered while one connection is held open. A client that
                // does not trust the certificate ends it early.
                std::thread::spawn(move || {
                    if scheme == "http" {
                        let _ = serve(&mut { socket }, &answers, &asked);
                        return;
                    }
                    let mut stream = StreamOwned::new(tls, socket);
                    if serve(&mut stream, &answers, &asked).is_ok() {
                        stream.conn.send_close_notify();
                        let _ = stream.flush();
                    }
                });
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
        self.add_with(fixture, account, key, &["--ca", &self.ca(fixture)])
    }

    /// Its certificate, in a file.
    fn ca(&self, fixture: &Fixture) -> String {
        let ca = fixture.path("ca");
        let text = STANDARD.encode(&self.certificate);
        let pem = format!("-----BEGIN CERTIFICATE-----\n{text}\n-----END CERTIFICATE-----\n");
        fs::write(&ca, pem).unwrap();
        ca.to_str().unwrap().to_owned()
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
            .arg(format!(
                "{}://books.invalid:{}/shelf",
                self.scheme, self.port
            ))
            .arg("--account")
            .arg(fixture.path(account))
            .args(more)
            .stdin(fs::File::open(&input).unwrap());
        texts(command)
    }
}

fn serve(
    stream: &mut (impl Read + Write),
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
    // Without a position of its own, an item has none.
    let plain = path.split("&include=progress").next().unwrap();
    let answers = answers.lock().unwrap();
    let known = answers.get(&path).or(answers.get(plain)).cloned();
    drop(answers);
    let answer = match allowed {
        true => known.unwrap_or(missing),
        false => refused,
    };
    asked.lock().unwrap().push(path);
    if answer.head.contains(SLOW) {
        std::thread::sleep(Duration::from_millis(1_500));
    }
    stream.write_all(answer.head.as_bytes())?;
    stream.write_all(&answer.body)?;
    if answer.head.contains(HOLD) {
        stream.flush()?;
        let _ = stream.read(&mut [0]);
    }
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

/// The copies, complete or not. The file with the lock of the service is none.
fn in_cache(fixture: &Fixture) -> usize {
    let entries = fs::read_dir(fixture.path("cache")).unwrap();
    let names = entries.map(|entry| entry.unwrap().file_name());
    names.filter(|name| name != ".lock").count()
}

fn added(shelf: &Shelf, fixture: &Fixture) {
    let (saved, _, stderr) = shelf.add(fixture, "account", KEY);
    assert!(saved, "{stderr}");
}

#[test]
fn copies_a_book_that_the_player_then_plays_in_order() {
    let shelf = Shelf::open();
    let mut fixture = Fixture::idle();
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
    let (copied, _, stderr) = fetch(&fixture, "book");
    assert!(!copied && stderr.contains("exists already"), "{stderr}");
    fixture.start();
    let (_, stdout, _) = fixture.client(&["list", "book"]);
    assert_eq!(stdout, "book/1 .._.._z.flac\nbook/2 a.flac\n");
    let asked = shelf.asked.lock().unwrap().clone();
    assert!(asked.iter().all(|path| path.starts_with("/shelf/api/")));

    fixture.accept(&["play", "book"]);
    fixture.wait("end of book", |fixture| fixture.status() == stopped());
    assert_eq!(fixture.runs(0), [0..24_000, 0..30_000]);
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
fn copies_wav_originals_with_explicit_wav_mime_types() {
    let shelf = Shelf::open();
    let fixture = Fixture::idle();
    added(&shelf, &fixture);
    // One silent 48 kHz, 16-bit mono PCM frame in a complete WAV.
    let wav = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\0\x77\x01\0\x02\0\x10\0data\x02\0\0\0\0\0";
    for (folder, mime) in [
        ("mpeg", "audio/mpeg"),
        ("wav", "audio/wav"),
        ("x-wav", "audio/x-wav"),
    ] {
        shelf.book(&[("11", "a.wav", mime)]);
        shelf.file("11", answer("200 OK", wav.to_vec()));
        let (copied, _, stderr) = fetch(&fixture, folder);
        assert!(copied, "{mime}: {stderr}");
        assert_eq!(
            fs::read(fixture.path("library").join(folder).join("1 a.wav")).unwrap(),
            wav
        );
    }

    let mut avi = wav.to_vec();
    avi[8..12].copy_from_slice(b"AVI ");
    shelf.book(&[("11", "a.wav", "audio/wav")]);
    shelf.file("11", answer("200 OK", avi));
    let (copied, _, stderr) = fetch(&fixture, "not-wav");
    assert!(!copied && stderr.contains("cannot play"), "{stderr}");
    assert!(!fixture.path("library/not-wav").exists());
    assert_eq!(fs::read_dir(fixture.path("library")).unwrap().count(), 3);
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
    fails("another address");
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
    let mut command = fixture.command();
    let dotted = ["source", "add", "--address", "127.0.0.1", "--url"];
    command.args(dotted).arg("https://books.invalid/a.b");
    command.arg("--account").arg(&account);
    let key = fs::File::open(fixture.path("key")).unwrap();
    let (saved, _, stderr) = texts({
        command.stdin(key);
        command
    });
    assert!(!saved && stderr.contains("after the name"), "{stderr}");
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
    assert!(
        !listed && stderr.contains("A player is running"),
        "{stderr}"
    );
    let mode = fs::metadata(fixture.path("account")).unwrap().mode();
    assert_eq!(mode & 0o7777, 0);
    assert_eq!(shelf.asked.lock().unwrap().len(), asked);
    fixture.assert_undisturbed();
    fixture.signal_server(Signal::SIGTERM);
    let (listed, _, stderr) = source(&fixture, "list", &[]);
    assert!(listed, "{stderr}");
}

/// Such a player cannot limit its decoder, so the file is not opened beside it either.
#[test]
fn does_not_open_the_key_beside_a_player_without_network_control() {
    let shelf = Shelf::open();
    let mut fixture = Fixture::idle();
    added(&shelf, &fixture);
    // This player has no lock for its helpers, so only its own lock can tell.
    let folder = fixture.runtime.join("cassist");
    fs::write(folder.join("helpers"), "").unwrap();
    fixture.start();
    let asked = shelf.asked.lock().unwrap().len();
    // Also while nothing plays.
    let (listed, _, stderr) = source(&fixture, "list", &[]);
    assert!(
        !listed && stderr.contains("A player is running"),
        "{stderr}"
    );
    let mode = fs::metadata(fixture.path("account")).unwrap().mode();
    assert_eq!(mode & 0o7777, 0);
    assert_eq!(shelf.asked.lock().unwrap().len(), asked);
}

/// As a command does that opens the key just when the player starts.
#[test]
fn a_player_waits_for_a_command_that_has_its_lock() {
    let mut fixture = Fixture::idle();
    let folder = fixture.runtime.join("cassist");
    let command = fs::File::open(&folder).unwrap();
    command.try_lock().unwrap();
    fixture.server = Some(fixture.spawn_server("default-children", DEVICE));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!fixture.socket().exists());
    drop(command);
    fixture.wait("server to answer", |fixture| fixture.client(&["status"]).0);
    fixture.play_long_track();
}

/// Wherever it is killed, no lock is left, and the next command shuts the file. That
/// the other signals wait until it is shut is not tested here.
#[test]
fn a_killed_command_keeps_nobody_out() {
    let shelf = Shelf::open();
    let mut fixture = Fixture::idle();
    added(&shelf, &fixture);
    for wait in [0, 1, 2, 3, 5, 8, 13, 21] {
        let mut command = fixture.command();
        command.args(["source", "list", "--account"]);
        command.arg(fixture.path("account"));
        let command = command.stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        std::thread::sleep(Duration::from_millis(wait));
        let _ = child.kill();
        child.wait().unwrap();
        let mode = || fs::metadata(fixture.path("account")).unwrap().mode() & 0o7777;
        assert!(matches!(mode(), 0 | 0o400), "{wait}: {:o}", mode());
        // As if it was killed at the worst moment, which this rarely meets.
        fs::set_permissions(fixture.path("account"), fs::Permissions::from_mode(0o400)).unwrap();
        let (listed, _, stderr) = source(&fixture, "list", &[]);
        assert!(listed, "{wait}: {stderr}");
        assert_eq!(mode(), 0);
    }
    fixture.start();
}

/// The running service, ended with this.
struct Service(Child);

impl Service {
    fn start(fixture: &Fixture, more: &[&str]) -> Self {
        let cache = fixture.path("cache");
        fs::create_dir_all(&cache).unwrap();
        let mut command = fixture.command();
        command.args(["source", "serve", "--account"]);
        command.arg(fixture.path("account")).arg("--cache");
        command.arg(cache).args(more).stdout(Stdio::null());
        let service = Self(command.stderr(Stdio::null()).spawn().unwrap());
        fixture.wait("source service", |fixture| ask(fixture, &["list"]).0);
        service
    }
}

impl Service {
    /// As systemd does it, which takes any other status for a failure.
    fn stop(mut self) {
        kill(
            Pid::from_raw(self.0.id().try_into().unwrap()),
            Signal::SIGTERM,
        )
        .unwrap();
        assert!(self.0.wait().unwrap().success());
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn ask(fixture: &Fixture, args: &[&str]) -> (bool, String, String) {
    let mut command = fixture.command();
    command.arg("source").args(args);
    texts(command)
}

/// A package gives the service a user of its own. Here both are the same user, but each asks the
/// kernel for the one that it was told, and for no other.
#[test]
fn a_service_with_a_user_of_its_own_answers_only_the_one_it_was_told() {
    use std::os::unix::fs::MetadataExt;
    let shelf = Shelf::open();
    let fixture = Fixture::idle();
    added(&shelf, &fixture);
    let folder = fixture.path("meeting");
    fs::create_dir(&folder).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o750)).unwrap();
    fs::create_dir(fixture.path("cache")).unwrap();
    let socket = folder.join("source.sock");
    let own = fs::metadata(&folder).unwrap().uid();
    let start = |user: u32| {
        let mut command = fixture.command();
        command.args(["source", "serve", "--account"]);
        command.arg(fixture.path("account")).arg("--cache");
        command.arg(fixture.path("cache")).arg("--socket");
        command
            .arg(&socket)
            .args(["--engine-user", &user.to_string()]);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        Service(command.spawn().unwrap())
    };
    let ask = |user: Option<u32>| {
        let mut command = fixture.command();
        command.args(["source", "list"]);
        command.env("CASSIST_SOURCE_SOCKET", &socket);
        if let Some(user) = user {
            command.env("CASSIST_SOURCE_USER", user.to_string());
        }
        texts(command)
    };
    let service = start(own);
    fixture.wait("source service", |_| ask(Some(own)).0);
    let made = fs::metadata(&socket).unwrap();
    let group = fs::metadata(&folder).unwrap().gid();
    assert_eq!((made.mode() & 0o777, made.gid()), (0o660, group));
    // Somebody else at the other end, or only half of the two names.
    let (is_listed, _, stderr) = ask(Some(own + 1));
    assert!(
        !is_listed && stderr.contains("No source service"),
        "{stderr}"
    );
    let (is_listed, _, stderr) = ask(None);
    assert!(
        !is_listed && stderr.contains("Set both, or none"),
        "{stderr}"
    );
    // Nobody finds it at the usual place.
    let (is_listed, _, stderr) = self::ask(&fixture, &["list"]);
    assert!(
        !is_listed && stderr.contains("No source service"),
        "{stderr}"
    );
    service.stop();
    // It answers nothing at all to a user that it was not told.
    let service = start(own + 1);
    fixture.wait("socket", |_| {
        fs::metadata(&socket).is_ok_and(|found| found.mode() & 0o777 == 0o660)
    });
    let (is_listed, _, stderr) = ask(Some(own));
    assert!(
        !is_listed && stderr.contains("no usable answer"),
        "{stderr}"
    );
    service.stop();
    // A folder in which others can write is refused.
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o770)).unwrap();
    assert!(!start(own).0.wait().unwrap().success());
}

/// With a wrong name for the other side, there are no books, and nobody else is asked. But the music
/// plays.
#[test]
fn music_plays_without_a_good_name_for_the_service() {
    let shelf = Shelf::open();
    let mut fixture = Fixture::idle();
    added(&shelf, &fixture);
    let cache = fixture.path("cache");
    let option = ["--source-cache", cache.to_str().unwrap()].map(String::from);
    fixture.options.extend(option);
    fixture.track("own.flac", LONG);
    shelf.book(&[("11", "one.flac", "audio/flac")]);
    shelf.file("11", answer("200 OK", format!("fLaC {LONG}")));
    // One runs at the usual place, where a player without these names would find it.
    let _service = Service::start(&fixture, &[]);
    fixture.start();
    let (played, _, stderr) = ask(&fixture, &["play", "book-1"]);
    assert!(played, "{stderr}");
    let copy = fixture.status()["track"].as_str().unwrap().to_owned();
    assert!(copy.starts_with("/source/"));
    fixture.signal_server(Signal::SIGTERM);
    let source = |fixture: &Fixture| fixture.status().get("source").cloned();
    for names in [
        &[
            ("CASSIST_SOURCE_USER", "nobody-has-this-name"),
            ("CASSIST_SOURCE_SOCKET", "/run/x"),
        ][..],
        &[
            ("CASSIST_SOURCE_USER", "65534"),
            ("CASSIST_SOURCE_SOCKET", "/run/x"),
        ],
        &[("CASSIST_SOURCE_USER", "1")],
    ] {
        fixture.environment = names.to_vec();
        fixture.start();
        assert_eq!(source(&fixture), Some(json!("source_user_refused")));
        fixture.accept(&["play", "own.flac"]);
        fixture.wait("music", |fixture| fixture.position() > 0);
        let asked = shelf.asked.lock().unwrap().len();
        // Nor is the copy played that is there, because nobody knows whose it is.
        fixture.refuse(&["play", &copy], "not_found");
        assert!(fixture.status()["track"] == "own.flac");
        for command in [&["list"][..], &["check"], &["play", "book-1"]] {
            let mut asking = fixture.command();
            asking.arg("source").args(command);
            asking.envs(names.iter().copied());
            let (is_good, _, stderr) = texts(asking);
            assert!(!is_good && stderr.contains("CASSIST_SOURCE_"), "{stderr}");
        }
        // Said once, whatever is asked after that.
        assert_eq!(source(&fixture), Some(json!("source_user_refused")));
        let (_, said) = fixture.signal_server(Signal::SIGTERM);
        assert_eq!(said.matches("source_user_refused").count(), 1, "{said}");
        assert_eq!(shelf.asked.lock().unwrap().len(), asked);
    }
    // With good names, the copy is there as before.
    fixture.environment.clear();
    fixture.start();
    assert_eq!(source(&fixture), None);
    fixture.accept(&["play", &copy]);
    fixture.wait("the copy", |fixture| {
        fixture.status()["track"] == copy.as_str()
    });
    // The service itself does not start for a user that is none.
    for user in ["nobody-has-this-name", "nobody", "65534", "root", "0"] {
        let mut command = fixture.command();
        command.args(["source", "serve", "--account"]);
        command
            .arg(fixture.path("account"))
            .arg("--cache")
            .arg(&cache);
        command.args(["--socket", "/run/x", "--engine-user", user]);
        let (is_started, _, stderr) = texts(command);
        assert!(!is_started && stderr.contains("--engine-user"), "{stderr}");
    }
}

/// The player has network control all the time, as with paired devices.
#[test]
fn a_service_copies_for_a_player_with_network_control() {
    let shelf = Shelf::open();
    let (mut fixture, _) = networked();
    fixture.signal_server(Signal::SIGTERM);
    added(&shelf, &fixture);
    let (listed, _, stderr) = ask(&fixture, &["list"]);
    assert!(!listed && stderr.contains("No source service"), "{stderr}");

    let service = Service::start(&fixture, &[]);
    let cache = fixture.path("cache").to_str().unwrap().to_owned();
    fixture.options.extend(["--source-cache".into(), cache]);
    fixture.start();
    let (_, stdout, _) = ask(&fixture, &["list", "lib-1"]);
    assert_eq!(stdout, "book-1  A Book\n");
    let (played, _, stderr) = ask(&fixture, &["play", "book-1"]);
    assert!(!played && stderr.contains("does not have this"), "{stderr}");

    shelf.book(&[
        ("11", "one.wav", "audio/mpeg"),
        ("12", "two.wav", "audio/mpeg"),
    ]);
    // Silence is enough: the decoder here knows only numbers, and plays one frame.
    let mut wave = b"RIFF\0\0\0\0WAVE".to_vec();
    wave.resize(64, 0);
    shelf.file("11", answer("200 OK", wave.clone()));
    shelf.file("12", answer("200 OK", wave));
    for _ in 0..2 {
        let (played, stdout, stderr) = ask(&fixture, &["play", "book-1"]);
        assert!(played && stdout.is_empty(), "{stderr}");
        fixture.wait("end of book", |fixture| {
            fixture.status()["state"] == "stopped"
        });
        assert_eq!(fixture.status()["skippedTracks"], Value::Null);
    }
    // The second time, both files were there already.
    let asked = shelf.asked.lock().unwrap().clone();
    let files = asked.iter().filter(|path| path.contains("/file/"));
    assert_eq!(files.count(), 2);
    let copies = || in_cache(&fixture);
    assert_eq!(copies(), 1);

    // The player goes on without the service, which leaves no way in.
    service.stop();
    let (played, _, stderr) = ask(&fixture, &["play", "book-1"]);
    assert!(!played && stderr.contains("No source service"), "{stderr}");
    assert_eq!(fixture.status()["state"], "stopped");
}

#[test]
fn a_copy_that_nobody_waits_for_is_given_up() {
    let shelf = Shelf::open();
    let fixture = Fixture::idle();
    added(&shelf, &fixture);
    let _service = Service::start(&fixture, &[]);
    let copies = || in_cache(&fixture);
    shelf.book(&[("11", "one.mp3", "audio/mpeg")]);
    // Sends the beginning, and then nothing until the client leaves.
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n{HOLD}\r\n");
    let body = b"ID3 synthetic".to_vec();
    shelf.file("11", Answer { head, body });
    let mut command = fixture.command();
    command.args(["source", "play", "book-1"]);
    let mut waiting = command.stderr(Stdio::null()).spawn().unwrap();
    fixture.wait("copy to begin", |_| copies() == 1);
    let (played, _, stderr) = ask(&fixture, &["play", "book-1"]);
    assert!(!played && stderr.contains("Another copy"), "{stderr}");
    waiting.kill().unwrap();
    waiting.wait().unwrap();
    fixture.wait("copy to be given up", |_| copies() == 0);
    // It still serves others.
    fixture.wait("the server", |fixture| ask(fixture, &["list"]).0);
}

/// With titles that no file could have, and that a device would refuse.
#[test]
fn a_device_browses_the_server_and_plays_a_book() {
    let shelf = Shelf::open();
    let (mut fixture, address) = networked();
    fixture.signal_server(Signal::SIGTERM);
    added(&shelf, &fixture);
    let service = Service::start(&fixture, &[]);
    let cache = fixture.path("cache").to_str().unwrap().to_owned();
    fixture.options.extend(["--source-cache".into(), cache]);
    fixture.track("zebra.flac", LONG);
    fixture.start();
    let japanese = "\u{3042}".repeat(100);
    let book = |id: &str, title: &str| {
        json!({"id": id, "libraryId": "lib-1", "mediaType": "book",
               "media": {"metadata": {"title": title}}})
    };
    shelf.set(
        "/shelf/api/libraries/lib-1/items?limit=100&page=0&minified=1",
        json!({"total": 4, "page": 0, "limit": 100, "results": [
            book("book-1", "Either/Or synthetic"), book("book-2", &japanese),
            book("book-3", "a\tb\u{202e}\n"), book("book-4", "")]}),
    );
    shelf.book(&[
        ("11", "one.flac", "audio/flac"),
        ("12", "two.flac", "audio/flac"),
    ]);

    let mut device = network::paired(&fixture, &address);
    let titles = |list: &Value| -> Vec<(String, String)> {
        let items = list["items"].as_array().unwrap().iter();
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        items
            .map(|item| (text(&item["kind"]), text(&item["title"])))
            .collect()
    };
    let pair = |kind: &str, title: &str| (kind.to_owned(), title.to_owned());
    let mut open = |id: Option<&Value>| {
        let body = id.map_or(json!({}), |id| json!({ "id": id }));
        device.ask("localplayer.browse", &body)
    };
    let root = open(None);
    assert_eq!(
        titles(&root),
        [pair("folder", "Audiobookshelf"), pair("track", "zebra")]
    );
    let server = open(Some(&root["items"][0]["id"]));
    assert_eq!(server["title"], "Audiobookshelf");
    assert_eq!(
        titles(&server),
        [pair("folder", "Stories"), pair("folder", "Talks")]
    );
    let books = open(Some(&server["items"][0]["id"]));
    let short = "\u{3042}".repeat((255 - "i-book-2".len()) / 3);
    assert_eq!(
        titles(&books),
        ["Either-Or synthetic", &short, "a b", "Untitled"].map(|title| pair("folder", title))
    );
    // Not copied yet, but there is something to play.
    let files = open(Some(&books["items"][0]["id"]));
    assert_eq!(files["title"], "Either-Or synthetic");
    assert_eq!(titles(&files), [pair("track", "one"), pair("track", "two")]);

    // A book without audio is an empty folder, and no fault.
    shelf.set(
        "/shelf/api/items/book-4?expanded=1",
        json!({"id": "book-4", "libraryId": "lib-1", "mediaType": "book", "media": {"tracks": []}}),
    );
    let text = open(Some(&books["items"][3]["id"]));
    assert_eq!(text["items"], json!([]));

    // The copy fails, as the server has no such files. That is told once.
    let play = |id: &Value| json!({"kind": "play", "id": id});
    let whole = play(&files["id"]);
    let refusal = |reason: &str| json!({"outcome": "rejected", "reason": reason});
    let mut command = |body: &Value| device.ask("localplayer.command", body);
    assert_eq!(command(&play(&text["id"])), refusal("nothing_playable"));
    assert_eq!(command(&whole), refusal("library_busy"));
    let mut until = |body: &Value, wanted: Value| {
        let limit = Instant::now() + LIMIT;
        loop {
            let reply = command(body);
            if reply == wanted {
                return;
            }
            assert_eq!(reply, refusal("library_busy"));
            assert!(Instant::now() < limit, "still busy");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    until(&whole, refusal("library_io"));
    for ino in ["11", "12"] {
        shelf.file(ino, answer("200 OK", format!("fLaC {LONG}")));
    }
    // It never starts by itself, only when asked again.
    until(&whole, json!({"outcome": "accepted"}));
    device.until("the book", |shown| {
        shown["state"] == "playing" && shown["track"]["title"] == "one"
    });
    assert_eq!(device.shown["queue"]["length"], 2);
    let second = play(&files["items"][1]["id"]);
    let reply = device.ask("localplayer.command", &second);
    assert_eq!(reply, json!({"outcome": "accepted"}));
    device.until("the second file", |shown| {
        shown["track"]["title"] == "two" && shown["queue"].is_null()
    });

    // One more file at the server moves the others, but this is still the same one.
    shelf.book(&[
        ("13", "zero.flac", "audio/flac"),
        ("11", "one.flac", "audio/flac"),
        ("12", "two.flac", "audio/flac"),
    ]);
    shelf.file("13", answer("200 OK", format!("fLaC {LONG}")));
    let mut until = |body: &Value| {
        let limit = Instant::now() + LIMIT;
        while device.ask("localplayer.command", body) != json!({"outcome": "accepted"}) {
            assert!(Instant::now() < limit, "still busy");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    until(&second);
    // The third one by now, which only the owner sees.
    fixture.wait("the same file", |fixture| {
        let status = fixture.status();
        status["track"]
            .as_str()
            .is_some_and(|track| track.ends_with("/3 two.flac"))
    });

    // A copy that hangs keeps only what is not copied yet from being played.
    shelf.set(
        "/shelf/api/items/book-3?expanded=1",
        json!({"id": "book-3", "libraryId": "lib-1", "mediaType": "book",
               "media": {"tracks": [{"ino": "31", "title": "x.mp3", "mimeType": "audio/mpeg"}]}}),
    );
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n{HOLD}\r\n");
    let body = b"ID3 synthetic".to_vec();
    shelf.answer("/shelf/api/items/book-3/file/31", Answer { head, body });
    let third = play(&books["items"][2]["id"]);
    let reply = device.ask("localplayer.command", &third);
    assert_eq!(reply, refusal("library_busy"));
    fixture.wait("the copy that hangs", |fixture| {
        let entries = fs::read_dir(fixture.path("cache")).unwrap();
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            name.to_string_lossy().starts_with(".cassist-incomplete-")
        })
    });
    let reply = device.ask("localplayer.command", &whole);
    assert_eq!(reply, json!({"outcome": "accepted"}));

    // While the server does not answer somebody else, a device is told to wait. That
    // is not its fault, and the files are fine.
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n{HOLD}\r\n");
    let body = b"{".to_vec();
    shelf.answer("/shelf/api/items/slow-1?expanded=1", Answer { head, body });
    let mut slow = fixture.command();
    slow.args(["source", "episodes", "slow-1"]);
    let mut slow = slow.stderr(Stdio::null()).spawn().unwrap();
    fixture.wait("the slow question", |_| {
        let asked = shelf.asked.lock().unwrap();
        asked.iter().any(|path| path.contains("slow-1"))
    });
    let reply = device.ask("localplayer.command", &whole);
    assert_eq!(reply, refusal("library_busy"));
    let reply = device.answer("localplayer.browse", &json!({"id": server["id"]}));
    assert_eq!(reply["code"], "rate_limited", "{reply}");
    slow.kill().unwrap();
    slow.wait().unwrap();
    device.until("the copied book", |shown| shown["queue"]["length"] == 3);

    // The music goes on without the service, and the library can be browsed.
    service.stop();
    let id = json!({"id": server["id"]});
    let refused = device.answer("localplayer.browse", &id);
    assert_eq!(refused["type"], "error", "{refused}");
    assert_eq!(refused["code"], "unavailable");
    assert_eq!(
        device.ask("localplayer.command", &second),
        refusal("library_io")
    );
    let root = device.ask("localplayer.browse", &json!({}));
    assert_eq!(root["items"].as_array().unwrap().len(), 2);
    assert_eq!(fixture.status()["state"], "playing");
}

#[test]
fn a_new_place_needs_the_files_of_the_same_length() {
    let shelf = Shelf::open();
    let mut fixture = Fixture::idle();
    added(&shelf, &fixture);
    let _service = Service::start(&fixture, &[]);
    let cache = fixture.path("cache").to_str().unwrap().to_owned();
    fixture.options.extend(["--source-cache".into(), cache]);
    fixture.start();
    let play = |length: Option<u64>, offset: i64, time: u64, copies: usize, first_ms: u64| {
        fixture.accept(&["stop"]);
        fixture.wait("silence", Fixture::children_gone);
        let before = fixture.heard_frames();
        let duration = offset.max(0) as u64 + length.unwrap_or(7_200);
        shelf.set(
            &format!("{BOOK}&include=progress"),
            json!({"id": "book-1", "libraryId": "lib-1", "mediaType": "book",
                   "media": {"tracks": [{"ino": "10", "title": "one.flac", "mimeType": "audio/flac",
                       "startOffset": offset, "duration": length}]},
                   "userMediaProgress": {"libraryItemId": "book-1", "episodeId": null,
                       "duration": duration, "progress": 0.4, "currentTime": time,
                       "lastUpdate": 1, "isFinished": false}}),
        );
        let (played, _, stderr) = ask(&fixture, &["play", "book-1"]);
        assert!(played, "{stderr}");
        let asked = shelf.asked.lock().unwrap();
        let gets = asked
            .iter()
            .filter(|path| path.ends_with("/file/10"))
            .count();
        assert_eq!(gets, copies);
        drop(asked);
        fixture.wait("content", |fixture| {
            fixture.heard(before).iter().any(Option::is_some)
        });
        let first = fixture.heard(before).into_iter().flatten().next().unwrap();
        assert_eq!(first / 48, first_ms);
    };
    shelf.file("10", answer("200 OK", format!("fLaC {LONG}")));
    play(Some(6_000), 0, 20, 1, 20_000);
    play(Some(6_000), 0, 30, 1, 30_000);
    // Extended in place. The old copy ends before the new position.
    shelf.file("10", answer("200 OK", "fLaC 345600000"));
    play(Some(7_200), 0, 6_500, 2, 6_500_000);
    play(Some(7_200), 1, 6_500, 3, 6_499_000);
    play(None, 1, 6_500, 4, 6_499_000);
    play(None, 1, 6_600, 4, 6_599_000);
    // Zero is a known end, not an unknown length. Invalid timing can still
    // be copied but must not move the player one second too far into it.
    play(Some(0), 1, 6_600, 5, 0);
    play(Some(7_200), -1, 20, 6, 0);
}

/// At the place that the server has, which this never changes.
#[test]
fn a_book_begins_where_the_account_stopped() {
    let shelf = Shelf::open();
    let mut fixture = Fixture::idle();
    added(&shelf, &fixture);
    let _service = Service::start(&fixture, &[]);
    let cache = fixture.path("cache").to_str().unwrap().to_owned();
    fixture.options.extend(["--source-cache".into(), cache]);
    fixture.start();
    // Leave a little extra synthetic PCM in the final file so a wrong near-end
    // resume stays observable instead of racing the end of playback.
    let tracks: Vec<_> = [(0.0, 6_000.0), (6_000.0, 6_000.2), (12_000.2, 5_989.8)]
        .into_iter()
        .enumerate()
        .map(|(index, (start, duration))| {
            json!({"ino": format!("1{index}"), "title": format!("{index}.flac"),
                   "mimeType": "audio/flac", "startOffset": start, "duration": duration})
        })
        .collect();
    for index in 0..3 {
        shelf.file(
            &format!("1{index}"),
            answer("200 OK", format!("fLaC {LONG}")),
        );
    }
    let stopped_at = |time: f64, finished: bool| {
        shelf.set(
            &format!("{BOOK}&include=progress"),
            json!({"id": "book-1", "libraryId": "lib-1", "mediaType": "book",
                   "media": {"tracks": tracks},
                   "userMediaProgress": {"libraryItemId": "book-1", "episodeId": null,
                       "duration": 17_990, "progress": 0.4, "currentTime": time,
                       "lastUpdate": 1, "isFinished": finished}}),
        );
    };
    let play = |more: &[&str]| {
        // Otherwise the end of what played before is taken for the beginning.
        fixture.accept(&["stop"]);
        fixture.wait("silence", Fixture::children_gone);
        let before = fixture.heard_frames();
        let (played, _, stderr) = ask(&fixture, &[&["play"], more, &["book-1"]].concat());
        assert!(played, "{stderr}");
        fixture.wait("content", |fixture| {
            fixture.heard(before).iter().any(Option::is_some)
        });
        let status = fixture.status();
        let first = fixture.heard(before).into_iter().flatten().next().unwrap();
        (status["queuePosition"].as_u64().unwrap(), first / 48)
    };
    stopped_at(7_234.5, false);
    // The second file, and not from its start.
    assert_eq!(play(&[]), (2, 1_234_500));
    assert!(fixture.position() >= 1_234_500);
    assert_eq!(play(&["--from-start"]), (1, 0));
    // The next one begins at its start.
    assert_eq!(play(&[]), (2, 1_234_500));
    fixture.accept(&["next"]);
    fixture.wait("the third file", |fixture| {
        let status = fixture.status();
        status["queuePosition"] == 3 && status["renderedPositionMs"].as_u64() < Some(1_000_000)
    });
    stopped_at(7_234.5, true);
    assert_eq!(play(&[]), (1, 0));
    stopped_at(17_990.0, false);
    assert_eq!(play(&[]), (1, 0));
    let asked = shelf.asked.lock().unwrap().clone();
    assert!(asked.iter().all(|path| !path.contains("/me/")));
}

/// Only if the owner says so, and only within the own network.
#[test]
fn a_server_without_encryption_needs_a_word_of_the_owner() {
    const ALLOW: &str = "--allow-plain-http";
    let shelf = Shelf::speaking("http");
    let fixture = Fixture::idle();
    let account = fixture.path("account");
    let (saved, _, stderr) = shelf.add_with(&fixture, "account", KEY, &[]);
    assert!(!saved && stderr.contains(ALLOW), "{stderr}");
    assert!(stderr.contains("anybody in your network can read the API key"));
    // An address of nobody, outside every private network.
    let (saved, _, stderr) = {
        let mut command = fixture.command();
        command.args(["source", "add", ALLOW, "--address", "192.0.2.1", "--url"]);
        command.arg("http://books.invalid").arg("--account");
        let key = fs::File::open(fixture.path("key")).unwrap();
        command.arg(&account).stdin(key);
        texts(command)
    };
    assert!(!saved && stderr.contains("not private"), "{stderr}");
    assert!(shelf.asked.lock().unwrap().is_empty() && !account.exists());

    const WARNING: &str = "Without encryption, anybody in your network can read the API key";
    // The key is sent before the server can refuse it, so the warning comes first.
    let (saved, _, stderr) = shelf.add_with(&fixture, "account", "wrong", &[ALLOW]);
    assert!(!saved && stderr.starts_with(WARNING), "{stderr}");
    assert!(stderr.contains("refused the API key"), "{stderr}");
    let (saved, _, stderr) = shelf.add_with(&fixture, "account", KEY, &[ALLOW]);
    assert!(saved && stderr.starts_with(WARNING), "{stderr}");
    shelf.book(&[("11", "one.flac", "audio/flac")]);
    shelf.file("11", answer("200 OK", "fLaC 24000"));
    let (copied, _, stderr) = fetch(&fixture, "book");
    assert!(copied, "{stderr}");
    // Where the server sends it, there is no encryption either.
    let away = format!("http://127.0.0.1:{}/shelf/other", shelf.port);
    let head = format!("HTTP/1.1 302 Found\r\nLocation: {away}\r\nContent-Length: 0\r\n\r\n");
    shelf.file(
        "11",
        Answer {
            head,
            body: Vec::new(),
        },
    );
    let (copied, _, stderr) = fetch(&fixture, "again");
    assert!(!copied && stderr.contains("another address"), "{stderr}");
    let asked = shelf.asked.lock().unwrap().clone();
    assert!(!asked.iter().any(|path| path == "/shelf/other"));
    let file = fixture.path("library/book/1 one.flac");
    assert_eq!(fs::read_to_string(file).unwrap(), "fLaC 24000");

    // Not a way round a certificate, and never a second try after one.
    let shelf = Shelf::open();
    let (saved, _, stderr) = shelf.add_with(&fixture, "other", KEY, &[ALLOW]);
    assert!(!saved && stderr.contains("only for an address"), "{stderr}");
    assert!(shelf.asked.lock().unwrap().is_empty());
}

/// Music does not depend on books, and a cache is made to be emptied.
#[test]
fn music_plays_without_the_folder_of_the_copies() {
    let shelf = Shelf::open();
    let mut fixture = Fixture::idle();
    added(&shelf, &fixture);
    shelf.book(&[("11", "one.flac", "audio/flac")]);
    shelf.file("11", answer("200 OK", format!("fLaC {LONG}")));
    let cache = fixture.path("cache");
    let option = ["--source-cache", cache.to_str().unwrap()].map(String::from);
    fixture.options.extend(option);
    fixture.track("own.flac", LONG);
    fixture.start();
    let missing = |fixture: &Fixture| fixture.status().get("sourceCache").cloned();
    let playing = |fixture: &Fixture, name: &str| {
        fixture.wait(name, |fixture| {
            let status = fixture.status();
            let track = status["track"].as_str().unwrap_or_default().to_owned();
            status["state"] == "playing"
                && track.ends_with(name)
                && status["renderedPositionMs"].as_u64() > Some(0)
        });
    };
    assert_eq!(missing(&fixture), Some(json!("unavailable")));
    fixture.accept(&["play", "own.flac"]);
    playing(&fixture, "own.flac");
    let (_, said) = fixture.signal_server(Signal::SIGTERM);
    assert!(said.contains("source_cache_unavailable"), "{said}");

    // With it, books play. Without it again, the player and its music go on.
    let service = Service::start(&fixture, &[]);
    fixture.start();
    assert_eq!(missing(&fixture), None);
    let (played, _, stderr) = ask(&fixture, &["play", "book-1"]);
    assert!(played, "{stderr}");
    playing(&fixture, "one.flac");
    service.stop();
    fs::remove_dir_all(&cache).unwrap();
    fixture.accept(&["play", "own.flac"]);
    playing(&fixture, "own.flac");
    let name = "0".repeat(32);
    let book = ["play", &format!("/source/{name}")];
    fixture.refuse(&book, "not_found");
    assert_eq!(missing(&fixture), Some(json!("unavailable")));
    playing(&fixture, "own.flac");
}

/// For programs that start and watch the service.
#[test]
fn tells_when_it_is_ready_and_how_the_server_is() {
    let shelf = Shelf::open();
    let fixture = Fixture::idle();
    let code = |mut command: Command| {
        let output = command.output().unwrap();
        for text in [output.stdout, output.stderr] {
            let text = String::from_utf8(text).unwrap();
            assert!(!text.contains(KEY) && !text.contains("ories"), "{text}");
        }
        output.status.code().unwrap()
    };
    let add = |key: &str, port: u16| {
        fs::write(fixture.path("key"), format!("{key}\n")).unwrap();
        let mut command = fixture.command();
        command.args(["source", "add", "--address", "127.0.0.1", "--ca"]);
        command.arg(shelf.ca(&fixture)).arg("--account");
        command.arg(fixture.path("account")).arg("--url");
        command.arg(format!("https://books.invalid:{port}/shelf"));
        command.stdin(fs::File::open(fixture.path("key")).unwrap());
        code(command)
    };
    let check = || {
        let mut command = fixture.command();
        command.args(["source", "check"]);
        code(command)
    };
    assert_eq!(add("wrong", shelf.port), 10);
    // Nobody listens there.
    let nobody = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = nobody.local_addr().unwrap().port();
    drop(nobody);
    assert_eq!(add(KEY, port), 11);
    assert_eq!(add(KEY, shelf.port), 0);
    let asked = shelf.asked.lock().unwrap().len();
    assert_eq!(add(KEY, shelf.port), 13);
    assert_eq!(shelf.asked.lock().unwrap().len(), asked);

    assert_eq!(check(), 12);
    let ready = std::os::unix::net::UnixDatagram::bind(fixture.path("notify")).unwrap();
    ready.set_read_timeout(Some(LIMIT)).unwrap();
    fs::create_dir(fixture.path("cache")).unwrap();
    let serve = |notify: &str| {
        let mut command = fixture.command();
        command.args(["source", "serve", "--account"]);
        command.arg(fixture.path("account")).arg("--cache");
        command.arg(fixture.path("cache")).stdout(Stdio::null());
        command.env("NOTIFY_SOCKET", fixture.path(notify));
        Service(command.stderr(Stdio::null()).spawn().unwrap())
    };
    // Whoever cannot be told is no reason not to serve.
    let service = serve("nobody");
    fixture.wait("the service", |_| check() == 0);
    service.stop();
    let _service = serve("notify");
    let mut said = [0; 64];
    let length = ready.recv(&mut said).unwrap();
    assert_eq!(&said[..length], b"READY=1");
    // At once: from then on, it answers, and does not need the file any more.
    assert_eq!(check(), 0);
    let libraries = "/shelf/api/libraries";
    shelf.answer(libraries, answer("401 Unauthorized", ""));
    assert_eq!(check(), 10);
    shelf.answer(libraries, answer("503 Service Unavailable", ""));
    assert_eq!(check(), 11);
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n{HOLD}\r\n");
    let body = b"{".to_vec();
    shelf.answer(libraries, Answer { head, body });
    assert_eq!(check(), 11);
}

/// The first press is enough, unless somebody wishes otherwise meanwhile.
#[test]
fn a_book_starts_by_itself_when_its_copy_is_ready() {
    let shelf = Shelf::open();
    let (mut fixture, address) = networked();
    fixture.signal_server(Signal::SIGTERM);
    added(&shelf, &fixture);
    let _service = Service::start(&fixture, &[]);
    let cache = fixture.path("cache").to_str().unwrap().to_owned();
    fixture.options.extend(["--source-cache".into(), cache]);
    fixture.track("own.flac", LONG);
    fixture.start();
    let hangs = |bytes: usize| {
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {bytes}\r\n{HOLD}\r\n");
        Answer {
            head,
            body: b"fLaC 1".to_vec(),
        }
    };
    let sound = || answer("200 OK", format!("fLaC {LONG}"));
    shelf.book(&[("11", "one.flac", "audio/flac")]);
    shelf.file("11", hangs(5_000));

    let offer = "Cassist-Player-Preparing: 1\r\n";
    let mut device = network::paired_with(&fixture, &address, offer);
    assert_eq!(device.shown["preparing"], Value::Null);
    let mut items = |id: Option<&Value>| {
        let body = id.map_or(json!({}), |id| json!({ "id": id }));
        device.ask("localplayer.browse", &body)["items"].take()
    };
    let root = items(None);
    let own = json!({"kind": "play", "id": root[1]["id"]});
    let libraries = items(Some(&root[0]["id"]));
    let books = items(Some(&libraries[0]["id"]));
    let book = json!({"kind": "play", "id": books[0]["id"]});
    let accepted = json!({"outcome": "accepted"});
    let command =
        |device: &mut network::Device, body: &Value| device.ask("localplayer.command", body);
    let kind = |kind: &str| json!({ "kind": kind });
    let state = |state: &'static str| move |shown: &Value| shown["preparing"]["state"] == state;

    // Its own music goes on while the book is copied.
    assert_eq!(command(&mut device, &own), accepted);
    assert_eq!(command(&mut device, &book), accepted);
    device.until("a copy", state("copying"));
    let preparing = &device.shown["preparing"];
    assert_eq!(preparing["title"], "A Book");
    assert_eq!(preparing["id"], books[0]["id"]);
    assert_eq!(preparing["error"], Value::Null);
    device.until("the own file", |shown| shown["track"]["title"] == "own");
    fixture.wait("the copy", |_| {
        let asked = shelf.asked.lock().unwrap();
        asked.iter().any(|path| path.ends_with("/file/11"))
    });

    // A pause, and pressed again. The copy is not begun anew.
    assert_eq!(command(&mut device, &kind("pause")), accepted);
    device.until("no start by itself", state("held"));
    assert_eq!(command(&mut device, &book), accepted);
    device.until("a start by itself", state("copying"));
    let asked = shelf.asked.lock().unwrap().clone();
    let files = asked.iter().filter(|path| path.ends_with("/file/11"));
    assert_eq!(files.count(), 1);

    // Only the waiting ends, and with it the copy.
    let cancel = kind("cancelPreparing");
    assert_eq!(command(&mut device, &cancel), accepted);
    device.until("nothing to wait for", |shown| shown["preparing"].is_null());
    assert_eq!(device.shown["track"]["title"], "own");
    fixture.wait("the end of the copy", |fixture| in_cache(fixture) == 0);
    let none = json!({"outcome": "rejected", "reason": "not_active"});
    assert_eq!(command(&mut device, &cancel), none);

    // A failure stays until somebody plays or stops something.
    shelf.file("11", answer("404 Not Found", ""));
    assert_eq!(command(&mut device, &book), accepted);
    device.until("a failure", state("failed"));
    assert_eq!(device.shown["preparing"]["error"], "source_unavailable");
    // It can be put away, and the music stays as it is.
    assert_eq!(command(&mut device, &cancel), accepted);
    device.until("no failure", |shown| shown["preparing"].is_null());
    assert_eq!(device.shown["track"]["title"], "own");
    assert_eq!(device.shown["state"], "paused");

    // One press, and the music comes, although somebody paused before. Nobody sends
    // anything more.
    shelf.file("11", sound());
    assert_eq!(command(&mut device, &book), accepted);
    device.until("the book", |shown| {
        shown["state"] == "playing"
            && shown["track"]["title"] == "one"
            && shown["preparing"].is_null()
    });
    assert_eq!(device.shown["queue"]["length"], 1);
}

/// Nobody may take the moment before the music for the end of it. The device keeps every
/// snapshot that it gets.
///
/// Not in the gate: it takes 22 seconds, and mostly passes without what
/// `preparing::Starting` does, because the moment is so short. The guard is the library
/// test `no_moment_between_the_waiting_and_the_track_looks_idle`, which holds the player
/// still in that moment. After a change there, run this several times on one processor:
/// `taskset -c 0 cargo test --test local_player a_book_that_starts -- --ignored`
#[test]
#[ignore = "slow, and only a chance to see a short moment: see its comment"]
fn a_book_that_starts_never_looks_stopped_in_between() {
    let shelf = Shelf::open();
    let (mut fixture, address) = networked();
    fixture.signal_server(Signal::SIGTERM);
    added(&shelf, &fixture);
    let _service = Service::start(&fixture, &[]);
    let cache = fixture.path("cache").to_str().unwrap().to_owned();
    fixture.options.extend(["--source-cache".into(), cache]);
    fixture.track("own.flac", LONG);
    fixture.start();
    shelf.book(&[("10", "0.flac", "audio/flac")]);

    let offer = "Cassist-Player-Preparing: 1\r\n";
    let mut device = network::paired_with(&fixture, &address, offer);
    let mut items = |id: Option<&Value>| {
        let body = id.map_or(json!({}), |id| json!({ "id": id }));
        device.ask("localplayer.browse", &body)["items"].take()
    };
    let root = items(None);
    let libraries = items(Some(&root[0]["id"]));
    let books = items(Some(&libraries[0]["id"]));
    let play = |id: &Value| json!({"kind": "play", "id": id});
    let (own, book) = (play(&root[1]["id"]), play(&books[0]["id"]));
    let kind = |kind: &str| json!({ "kind": kind });
    let accepted = json!({"outcome": "accepted"});
    let state = |state: &'static str| move |shown: &Value| shown["preparing"]["state"] == state;
    let body = format!("fLaC {LONG}");
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{SLOW}\r\n",
        body.len()
    );
    for round in 0..6 {
        // Other files each time, so there is no copy yet.
        let (ino, title) = (format!("1{round}"), format!("{round}.flac"));
        shelf.book(&[(&ino, &title, "audio/flac")]);
        let (head, body) = (head.clone(), body.clone().into_bytes());
        shelf.file(&ino, Answer { head, body });
        let title = title.trim_end_matches(".flac").to_owned();
        let (by_itself, beside_music) = (round % 2 == 0, round >= 4);
        let mut command = |body: &Value| {
            assert_eq!(device.ask("localplayer.command", body), accepted, "{body}");
        };
        command(&kind("stop"));
        if beside_music {
            command(&own);
        }
        command(&book);
        device.until("a copy", state("copying"));
        if !by_itself {
            let _ = device.ask("localplayer.command", &kind("pause"));
            device.until("a copy that starts nothing", state("ready"));
            // At most one event comes in a second. The next one must not have to wait, or
            // it leaves out what was in between.
            std::thread::sleep(Duration::from_millis(1_200));
        }
        let from = device.seen.len() - 1;
        if !by_itself {
            assert_eq!(device.ask("localplayer.command", &book), accepted);
        }
        device.until("the book", |shown| shown["track"]["title"] == title);
        assert_eq!(device.shown["state"], "playing");
        assert_eq!(device.shown["preparing"], Value::Null);
        for shown in &device.seen[from..] {
            let idle = shown["state"] == "stopped" && shown["preparing"].is_null();
            assert!(!idle, "round {round}: {shown}");
        }
        // A real end is told, too.
        assert_eq!(device.ask("localplayer.command", &kind("stop")), accepted);
        device.until("the end", |shown| {
            shown["state"] == "stopped" && shown["preparing"].is_null()
        });
    }
}

/// Many clients show only a title, and a file is often called just by its number.
#[test]
fn a_device_sees_which_book_plays() {
    let shelf = Shelf::open();
    let (mut fixture, address) = networked();
    fixture.signal_server(Signal::SIGTERM);
    added(&shelf, &fixture);
    let _service = Service::start(&fixture, &[]);
    let cache = fixture.path("cache").to_str().unwrap().to_owned();
    fixture.options.extend(["--source-cache".into(), cache]);
    fixture.track("own.flac", LONG);
    fixture.start();
    shelf.set(
        BOOK,
        json!({"id": "book-1", "libraryId": "lib-1", "mediaType": "book",
               "media": {"metadata": {"title": "Either/Or"}, "tracks": [
                   {"ino": "11", "title": "01.flac", "mimeType": "audio/flac"},
                   {"ino": "12", "title": "02.flac", "mimeType": "audio/flac"}]}}),
    );
    for ino in ["11", "12"] {
        shelf.file(ino, answer("200 OK", format!("fLaC {LONG}")));
    }
    let offer = "Cassist-Player-Tags: 1\r\n";
    let mut device = network::paired_with(&fixture, &address, offer);
    let (played, _, stderr) = ask(&fixture, &["play", "book-1"]);
    assert!(played, "{stderr}");
    let named = |title: &str| json!({"title": title, "artist": null, "album": "Either-Or"});
    device.until("the first file", |shown| {
        shown["tags"] == named("Either-Or: 01")
    });
    assert_eq!(device.shown["track"]["title"], "01");
    fixture.accept(&["next"]);
    device.until("the second file", |shown| {
        shown["tags"] == named("Either-Or: 02")
    });
    assert_eq!(fixture.status()["title"], "Either-Or: 02");
    // A file of it that repeats is opened only once, and still has its name each time.
    shelf.set(
        BOOK,
        json!({"id": "book-1", "libraryId": "lib-1", "mediaType": "book",
               "media": {"metadata": {"title": "Short"}, "tracks": [
                   {"ino": "21", "title": "a.flac", "mimeType": "audio/flac"},
                   {"ino": "22", "title": "b.flac", "mimeType": "audio/flac"}]}}),
    );
    shelf.file("21", answer("200 OK", "fLaC 48000"));
    shelf.file("22", answer("200 OK", "fLaC 48000"));
    let mut items = |id: Option<&Value>| {
        let body = id.map_or(json!({}), |id| json!({ "id": id }));
        device.ask("localplayer.browse", &body)["items"].take()
    };
    let server = items(None)[0]["id"].clone();
    let library = items(Some(&server))[1]["id"].clone();
    let book = items(Some(&library))[0]["id"].clone();
    let file = items(Some(&book))[1]["id"].clone();
    fixture.accept(&["repeat", "one"]);
    let play = json!({"kind": "play", "id": file});
    let limit = Instant::now() + LIMIT;
    while device.ask("localplayer.command", &play) != json!({"outcome": "accepted"}) {
        assert!(Instant::now() < limit, "still busy");
        std::thread::sleep(Duration::from_millis(100));
    }
    let short = json!({"title": "Short: b", "artist": null, "album": "Short"});
    let mut rounds = Vec::new();
    while rounds.len() < 3 {
        device.until("another round", |shown| {
            shown["tags"] == short && !rounds.contains(&shown["track"]["trackInstance"])
        });
        rounds.push(device.shown["track"]["trackInstance"].clone());
    }
    fixture.accept(&["repeat", "off"]);
    // Nothing of it stays for other music.
    fixture.accept(&["play", "own.flac"]);
    device.until("other music", |shown| shown["track"]["title"] == "own");
    assert_eq!(device.shown["tags"], Value::Null);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(fixture.status().get("title"), None);
}

/// The server is there first, and then away.
#[test]
fn a_copied_book_plays_without_the_server() {
    let shelf = Shelf::open();
    let (mut fixture, address) = networked();
    fixture.signal_server(Signal::SIGTERM);
    added(&shelf, &fixture);
    let _service = Service::start(&fixture, &[]);
    let cache = fixture.path("cache").to_str().unwrap().to_owned();
    fixture.options.extend(["--source-cache".into(), cache]);
    fixture.start();
    shelf.set(
        BOOK,
        json!({"id": "book-1", "libraryId": "lib-1", "mediaType": "book",
               "media": {"metadata": {"title": "Either/Or"}, "tracks": [
                   {"ino": "11", "title": "one.flac", "mimeType": "audio/flac"},
                   {"ino": "12", "title": "two.flac", "mimeType": "audio/flac"}]}}),
    );
    for ino in ["11", "12"] {
        shelf.file(ino, answer("200 OK", format!("fLaC {LONG}")));
    }
    let mut device = network::paired(&fixture, &address);
    let list = |device: &mut network::Device, id: &Value| {
        device.ask("localplayer.browse", &json!({ "id": id }))["items"].take()
    };
    let titles = |items: &Value| -> Vec<String> {
        let items = items.as_array().unwrap().iter();
        items
            .map(|item| item["title"].as_str().unwrap().to_owned())
            .collect()
    };
    let play = |id: &Value| json!({"kind": "play", "id": id});
    let accepted = json!({"outcome": "accepted"});
    let root = device.ask("localplayer.browse", &json!({}));
    let server = root["items"][0]["id"].clone();
    // Nothing is copied yet, so there is no folder for it.
    let libraries = list(&mut device, &server);
    assert_eq!(titles(&libraries), ["Stories", "Talks"]);
    let books = list(&mut device, &libraries[0]["id"]);
    let (copied, _, stderr) = ask(&fixture, &["play", "book-1"]);
    assert!(copied, "{stderr}");
    fixture.accept(&["stop"]);
    fixture.wait("silence", Fixture::children_gone);
    // Restore the old cache name for this item and these files. Its label is
    // unchanged by the upgrade. A legacy cache requires no migration.
    let cache = fixture.path("cache");
    let copy = fs::read_dir(&cache)
        .unwrap()
        .map(|entry| entry.unwrap())
        .find(|entry| entry.file_type().unwrap().is_dir())
        .unwrap();
    let legacy = cache.join("841ea219b0765a045a3a72ac7af03b5b");
    if copy.path() != legacy {
        fs::rename(copy.path(), &legacy).unwrap();
    }
    let there = list(&mut device, &server);
    assert_eq!(titles(&there), ["Already copied", "Stories", "Talks"]);

    // The server now has a place in the second file, but the legacy name does
    // not certify its timing. It still plays, without that new place.
    let earlier = list(&mut device, &there[0]["id"]);
    shelf.set(
        &format!("{BOOK}&include=progress"),
        json!({"id": "book-1", "libraryId": "lib-1", "mediaType": "book",
               "media": {"metadata": {"title": "New edition"}, "tracks": [
                   {"ino": "11", "title": "one.flac", "mimeType": "audio/flac", "startOffset": 0, "duration": 6000},
                   {"ino": "12", "title": "two.flac", "mimeType": "audio/flac", "startOffset": 6000, "duration": 6000}]},
               "userMediaProgress": {"libraryItemId": "book-1", "episodeId": null,
                   "duration": 12000, "progress": 0.6, "currentTime": 7200,
                   "lastUpdate": 1, "isFinished": false}}),
    );
    fixture.accept(&["stop"]);
    fixture.wait("silence", Fixture::children_gone);
    let before = fixture.heard_frames();
    assert_eq!(
        device.ask("localplayer.command", &play(&earlier[0]["id"])),
        accepted
    );
    fixture.wait("the old copy", |fixture| {
        fixture.heard(before).iter().any(Option::is_some)
    });
    assert_eq!(fixture.status()["queuePosition"], 1);
    assert_eq!(fixture.heard(before).into_iter().flatten().next(), Some(0));

    // The new copy and the named legacy copy can coexist. Give them distinct
    // use times even on a filesystem with coarse timestamps.
    fs::File::open(&legacy)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
        .unwrap();
    let (copied, _, stderr) = ask(&fixture, &["play", "book-1"]);
    assert!(copied, "{stderr}");
    assert_eq!(fixture.status()["queuePosition"], 2);

    // From now on, it has no answer for anybody.
    for known in shelf.answers.lock().unwrap().values_mut() {
        *known = answer("503 Service Unavailable", "");
    }
    let away = list(&mut device, &server);
    assert_eq!(titles(&away), ["Already copied"]);
    let copies = list(&mut device, &away[0]["id"]);
    assert_eq!(titles(&copies), ["New edition", "Either-Or"]);
    let files = list(&mut device, &copies[1]["id"]);
    assert_eq!(titles(&files), ["one", "two"]);
    let reply = device.ask("localplayer.command", &play(&files[1]["id"]));
    assert_eq!(reply, accepted);
    device.until("one file", |shown| {
        shown["track"]["title"] == "two" && shown["queue"].is_null()
    });
    let reply = device.ask("localplayer.command", &play(&copies[1]["id"]));
    assert_eq!(reply, accepted);
    device.until("all of it", |shown| {
        shown["track"]["title"] == "one" && shown["queue"]["length"] == 2
    });
    assert_eq!(books[0]["title"], "A Book");
}

/// Whatever the service does, or if there is none: the player plays, answers, and stays well.
#[test]
fn a_faulty_service_never_disturbs_the_player() {
    use std::os::unix::net::UnixListener;
    let (mut fixture, address) = networked();
    fixture.signal_server(Signal::SIGTERM);
    fs::create_dir(fixture.path("cache")).unwrap();
    let cache = fixture.path("cache").to_str().unwrap().to_owned();
    fixture.options.extend(["--source-cache".into(), cache]);
    fixture.track("own.flac", LONG);
    let folder = fixture.runtime.join("cassist/source");
    fs::create_dir_all(&folder).unwrap();
    let socket = folder.join("source.sock");
    fixture.start();
    let mut device = network::paired_with(&fixture, &address, "Cassist-Player-Preparing: 1\r\n");
    let root = device.ask("localplayer.browse", &json!({}));
    let [server, own] = [0, 1].map(|index| root["items"][index]["id"].clone());
    let accepted = json!({"outcome": "accepted"});
    let play = json!({"kind": "play", "id": own});
    assert_eq!(device.ask("localplayer.command", &play), accepted);
    fixture.wait("music", |fixture| fixture.position() > 0);
    let well = fixture.status();

    // What it sends to each that asks. The first keeps everybody waiting.
    let faults: [Option<&[u8]>; 4] = [
        None,
        Some(b""),
        Some(b"{\"rows\":{\"rows\":["),
        Some(b"something else\n"),
    ];
    let mut asked = 0;
    for fault in faults.map(Some).into_iter().chain([None]) {
        let _ = fs::remove_file(&socket);
        let connections = Arc::new(Mutex::new(Vec::new()));
        if let Some(fault) = fault {
            let listener = UnixListener::bind(&socket).unwrap();
            let kept = Arc::clone(&connections);
            // Ends with the test process.
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let _ = stream.read(&mut [0; 4096]);
                    if let Some(answer) = fault {
                        let _ = stream.write_all(answer);
                    }
                    // Only the one that hangs stays open.
                    let open = fault.is_none().then_some(stream);
                    kept.lock().unwrap().push(open);
                }
            });
        }
        let before = fixture.position();
        let began = Instant::now();
        let reply = device.answer("localplayer.browse", &json!({ "id": server }));
        // A device gives up after 5 seconds, and the busy test machine needs some more.
        assert!(began.elapsed() < Duration::from_secs(8), "{fault:?}");
        assert_eq!(reply["code"], "unavailable", "{fault:?}: {reply}");
        asked += connections.lock().unwrap().len();
        assert_eq!(connections.lock().unwrap().is_empty(), fault.is_none());
        fixture.wait("more music", |fixture| fixture.position() > before);
        let status = fixture.status();
        assert_eq!(status["state"], "playing");
        assert_eq!(
            status.as_object().unwrap().keys().collect::<Vec<_>>(),
            well.as_object().unwrap().keys().collect::<Vec<_>>(),
            "{fault:?}"
        );
    }
    assert!(asked >= 4);
    // It has ended nothing for good.
    assert_eq!(device.ask("localplayer.command", &play), accepted);
}

/// After an update that failed, the player goes back and the service does not.
#[test]
fn a_newer_service_is_told_from_a_broken_one() {
    use std::os::unix::net::UnixListener;
    let (mut fixture, address) = networked();
    fixture.signal_server(Signal::SIGTERM);
    fs::create_dir(fixture.path("cache")).unwrap();
    let cache = fixture.path("cache").to_str().unwrap().to_owned();
    fixture.options.extend(["--source-cache".into(), cache]);
    fixture.track("own.flac", LONG);
    let folder = fixture.runtime.join("cassist/source");
    fs::create_dir_all(&folder).unwrap();
    let listener = UnixListener::bind(folder.join("source.sock")).unwrap();
    // Ends with the test process.
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = [0; 4096];
            let length = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..length]).into_owned();
            let answer = if request.contains("\"browse\"") {
                // With fields that nobody knows yet.
                r#"{"rows":{"rows":[{"name":"b-1","title":"New","directory":true,"later":1}],"truncated":false,"later":2}}"#
            } else if request.contains("\"ready\"") {
                r#"{"missing":{}}"#
            } else {
                "{\"waiting\":{}}\n{\"later\":{}}"
            };
            let _ = writeln!(stream, "{answer}");
        }
    });
    fixture.start();
    let mut device = network::paired_with(&fixture, &address, "Cassist-Player-Preparing: 1\r\n");
    let root = device.ask("localplayer.browse", &json!({}));
    let [server, own] = [0, 1].map(|index| root["items"][index]["id"].clone());
    let accepted = json!({"outcome": "accepted"});
    let play = |id: &Value| json!({"kind": "play", "id": id});
    assert_eq!(device.ask("localplayer.command", &play(&own)), accepted);
    fixture.wait("music", |fixture| fixture.position() > 0);

    let books = device.ask("localplayer.browse", &json!({ "id": server }));
    assert_eq!(books["items"][0]["title"], "New");
    assert_eq!(fixture.status().get("source"), None);
    let book = play(&books["items"][0]["id"]);
    assert_eq!(device.ask("localplayer.command", &book), accepted);
    device.until("a failure", |shown| shown["preparing"]["state"] == "failed");
    // A word that no device knows would cost it the whole picture.
    assert_eq!(device.shown["preparing"]["error"], "source_unavailable");
    let status = fixture.status();
    assert_eq!(status["source"], "source_other_version");
    assert_eq!(status["state"], "playing");
    let before = fixture.position();
    fixture.wait("more music", |fixture| fixture.position() > before);

    // It is what the last answer was, and not for ever.
    device.ask("localplayer.browse", &json!({ "id": server }));
    assert_eq!(fixture.status().get("source"), None);
}
